//! The two commands of Nix that the agent runs: `nix path-info` for the closure of a root and
//! `nix-store --dump` for the NAR of a path.
//!
//! Supported is the JSON of Nix 2.35 with `--json-format 1`: an object keyed by the full store
//! path, with `narHash` (SRI), `narSize`, `references` (full paths), `deriver` and `ca`. Other
//! fields are ignored. The array form of older versions is not supported.

use std::collections::HashMap;
use std::io;
use std::process::Stdio;

use bytes::{Bytes, BytesMut};
use futures::Stream;
use serde::Deserialize;
use speichr_api::PathInfo;
use speichr_protocol::{ContentAddress, NarHash, NarSize, StorePath};
use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::task::JoinHandle;

const CHUNK_BYTES: usize = 64 * 1024;
/// How much of the error output of `nix-store` goes into an error.
const STDERR_BYTES: usize = 2048;

#[derive(Debug, thiserror::Error)]
pub enum NixError {
    #[error("cannot run `{command}`: {source} (is it on the PATH of the daemon?)")]
    Spawn {
        command: &'static str,
        source: io::Error,
    },
    /// `nix path-info` does not know the path: it is not in the store.
    #[error("the path is not in the store: {0}")]
    InvalidPath(String),
    #[error("`nix path-info` failed: {0}")]
    PathInfo(String),
    #[error("cannot read the output of `nix path-info`: {0}")]
    Parse(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NixPathInfo {
    nar_hash: NarHash,
    nar_size: NarSize,
    #[serde(default)]
    references: Vec<StorePath>,
    deriver: Option<StorePath>,
    ca: Option<ContentAddress>,
}

/// Parses the output of `nix path-info --json --json-format 1`, sorted by store path.
pub fn parse_path_info(json: &[u8]) -> Result<Vec<PathInfo>, NixError> {
    let entries: HashMap<StorePath, NixPathInfo> =
        serde_json::from_slice(json).map_err(|e| NixError::Parse(e.to_string()))?;
    let mut paths: Vec<PathInfo> = entries
        .into_iter()
        .map(|(store_path, info)| PathInfo {
            store_path,
            nar_hash: info.nar_hash,
            nar_size: info.nar_size,
            references: info.references,
            deriver: info.deriver,
            ca: info.ca,
        })
        .collect();
    paths.sort_by_key(|info| info.store_path.to_string());
    Ok(paths)
}

/// The roots and everything they refer to.
pub async fn closure(roots: &[StorePath]) -> Result<Vec<PathInfo>, NixError> {
    let output = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command",
            "path-info",
            "--json",
            "--json-format",
            "1",
            "--recursive",
        ])
        .args(roots.iter().map(ToString::to_string))
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|source| NixError::Spawn {
            command: "nix",
            source,
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.contains("is not valid") {
            NixError::InvalidPath(stderr)
        } else {
            NixError::PathInfo(format!("{}: {stderr}", output.status))
        });
    }
    parse_path_info(&output.stdout)
}

/// The NAR of `path` as written by `nix-store --dump`, in chunks. The stream ends with an error
/// when the command fails, so a short NAR is never taken for a complete one. Dropping the stream
/// stops the command.
pub fn dump(path: &StorePath) -> Result<impl Stream<Item = io::Result<Bytes>> + use<>, NixError> {
    let mut child = Command::new("nix-store")
        .arg("--dump")
        .arg(path.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| NixError::Spawn {
            command: "nix-store",
            source,
        })?;
    let stdout = child.stdout.take().map(BufReader::new);
    let stderr = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(read_stderr(stderr)));
    let state = Dump {
        child,
        stdout,
        stderr,
        path: path.to_string(),
    };
    Ok(futures::stream::unfold(Some(state), next_chunk))
}

struct Dump {
    child: Child,
    stdout: Option<BufReader<ChildStdout>>,
    /// The beginning of what the command wrote to stderr, read while it runs
    stderr: Option<JoinHandle<String>>,
    path: String,
}

/// Reads stderr to its end, so that a command that writes a lot never blocks on a full pipe,
/// and keeps the first [`STDERR_BYTES`] bytes.
async fn read_stderr(mut stderr: ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) => break,
            Err(error) => {
                kept.extend_from_slice(format!("(cannot read further: {error})").as_bytes());
                break;
            }
            Ok(read) => {
                let room = STDERR_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

async fn next_chunk(state: Option<Dump>) -> Option<(io::Result<Bytes>, Option<Dump>)> {
    let mut state = state?;
    let mut buffer = BytesMut::with_capacity(CHUNK_BYTES);
    let read = match state.stdout.as_mut() {
        Some(stdout) => stdout.read_buf(&mut buffer).await,
        None => Ok(0),
    };
    match read {
        Ok(0) => finish(state).await.map(|error| (Err(error), None)),
        Ok(_) => Some((Ok(buffer.freeze()), Some(state))),
        Err(error) => Some((Err(error), None)),
    }
}

/// The error of a failed command, `None` when it succeeded.
async fn finish(mut state: Dump) -> Option<io::Error> {
    let status = match state.child.wait().await {
        Ok(status) => status,
        Err(error) => return Some(error),
    };
    if status.success() {
        return None;
    }
    let message = match state.stderr.take() {
        Some(reader) => reader
            .await
            .unwrap_or_else(|error| format!("(cannot read stderr: {error})")),
        None => String::new(),
    };
    Some(io::Error::other(format!(
        "`nix-store --dump {}` failed: {status}: {}",
        state.path,
        message.trim()
    )))
}
