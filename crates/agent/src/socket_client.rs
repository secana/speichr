//! The side of the commands `status` and `push` of the daemon's socket.

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::wire::{Request, Response};

#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    #[error(
        "cannot connect to the daemon at {path}: {source} (is `speichr-agent daemon` running?)"
    )]
    Connect { path: String, source: io::Error },
    #[error("the connection to the daemon at {path} failed: {source}")]
    Io { path: String, source: io::Error },
    #[error("the daemon at {path} closed the connection without an answer")]
    Closed { path: String },
    #[error("the daemon at {path} sent an answer that is not valid: {source}")]
    Invalid {
        path: String,
        source: serde_json::Error,
    },
    #[error("the daemon refused the request: {0}")]
    Refused(String),
    #[error("the daemon answered with something else than expected: {0:?}")]
    Unexpected(Response),
}

pub struct SocketClient {
    path: PathBuf,
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl SocketClient {
    pub async fn connect(path: &Path) -> Result<Self, SocketError> {
        let stream = UnixStream::connect(path)
            .await
            .map_err(|source| SocketError::Connect {
                path: path.display().to_string(),
                source,
            })?;
        let (reader, writer) = stream.into_split();
        Ok(Self {
            path: path.to_path_buf(),
            reader: BufReader::new(reader),
            writer,
        })
    }

    /// Sends the request and returns the answer; an `Error` answer is an `Err`.
    pub async fn call(&mut self, request: &Request) -> Result<Response, SocketError> {
        let io_error = |source| SocketError::Io {
            path: self.path.display().to_string(),
            source,
        };
        let mut line = serde_json::to_vec(request).map_err(|source| SocketError::Invalid {
            path: self.path.display().to_string(),
            source,
        })?;
        line.push(b'\n');
        self.writer.write_all(&line).await.map_err(io_error)?;
        let mut answer = String::new();
        let read = self
            .reader
            .read_line(&mut answer)
            .await
            .map_err(|source| SocketError::Io {
                path: self.path.display().to_string(),
                source,
            })?;
        if read == 0 {
            return Err(SocketError::Closed {
                path: self.path.display().to_string(),
            });
        }
        match serde_json::from_str(&answer) {
            Ok(Response::Error(message)) => Err(SocketError::Refused(message)),
            Ok(response) => Ok(response),
            Err(source) => Err(SocketError::Invalid {
                path: self.path.display().to_string(),
                source,
            }),
        }
    }
}
