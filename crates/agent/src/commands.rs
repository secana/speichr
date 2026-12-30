//! The commands `status` and `push`, which talk to the daemon.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use speichr_protocol::StorePath;

use crate::server_client::{ClientError, ClientSetupError, ServerClient};
use crate::settings::{AgentSettings, SettingsError};
use crate::socket_client::{SocketClient, SocketError};
use crate::wire::{Outcome, Request, Response, StatusReport};

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Socket(#[from] SocketError),
    #[error(transparent)]
    Client(#[from] ClientSetupError),
    #[error("the server cannot be reached with the token: {0}")]
    Server(#[from] ClientError),
    #[error("`{path}` is not a store path: {reason}")]
    NotAStorePath { path: String, reason: String },
    #[error("{} path(s) were not uploaded:\n{}", .0.len(), .0.join("\n"))]
    NotUploaded(Vec<String>),
}

/// The state of the queue from the daemon and the device of the token from the server. Returns
/// the report to print; fails when the daemon cannot be reached or the server rejects the token.
pub async fn status(settings: &AgentSettings) -> Result<String, CommandError> {
    let mut socket = SocketClient::connect(&settings.socket_path).await?;
    let report = match socket.call(&Request::Status).await? {
        Response::Status(report) => report,
        other => return Err(SocketError::Unexpected(other).into()),
    };
    let mut text = describe(&report);
    let device = ServerClient::from_settings(settings)?.device().await?;
    let _ = writeln!(text, "device: {}", device.name);
    Ok(text)
}

fn describe(report: &StatusReport) -> String {
    let mut text = format!("queue: {} path(s)", report.queue_length);
    if let Some(oldest) = report.oldest_enqueued_at {
        let _ = write!(text, ", oldest since {}", oldest.to_rfc3339());
    }
    text.push('\n');
    let _ = match report.last_success_at {
        Some(at) => writeln!(text, "last success: {}", at.to_rfc3339()),
        None => writeln!(text, "last success: none"),
    };
    let _ = match &report.last_error {
        Some(error) => writeln!(
            text,
            "last error: {} {}",
            error.at.to_rfc3339(),
            error.message
        ),
        None => writeln!(text, "last error: none"),
    };
    text
}

/// Queues the paths at the daemon; with `wait`, answers when each is uploaded or failed for
/// good and fails if one failed. Symlinks such as `result` are resolved first.
pub async fn push(
    settings: &AgentSettings,
    paths: &[PathBuf],
    wait: bool,
) -> Result<usize, CommandError> {
    let roots = paths
        .iter()
        .map(|path| store_path(path))
        .collect::<Result<Vec<_>, _>>()?;
    let mut socket = SocketClient::connect(&settings.socket_path).await?;
    socket.call(&Request::Enqueue(roots.clone())).await?;
    if !wait {
        return Ok(roots.len());
    }
    let outcomes = match socket.call(&Request::Wait(roots)).await? {
        Response::Waited(outcomes) => outcomes,
        other => return Err(SocketError::Unexpected(other).into()),
    };
    let failed: Vec<String> = outcomes
        .into_iter()
        .filter_map(|root| match root.outcome {
            Outcome::Failed(reason) => Some(format!("{}: {reason}", root.path)),
            Outcome::Uploaded => None,
        })
        .collect();
    if failed.is_empty() {
        Ok(paths.len())
    } else {
        Err(CommandError::NotUploaded(failed))
    }
}

fn store_path(path: &Path) -> Result<StorePath, CommandError> {
    let shown = path.display().to_string();
    let resolved = std::fs::canonicalize(path).map_err(|e| CommandError::NotAStorePath {
        path: shown.clone(),
        reason: e.to_string(),
    })?;
    resolved
        .to_str()
        .ok_or_else(|| CommandError::NotAStorePath {
            path: shown.clone(),
            reason: "the path is not valid UTF-8".to_string(),
        })?
        .parse()
        .map_err(|e: speichr_protocol::Error| CommandError::NotAStorePath {
            path: shown,
            reason: e.to_string(),
        })
}
