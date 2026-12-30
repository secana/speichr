//! The calls of the agent to the upload API of the server.

use std::fmt;
use std::io;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use reqwest::{Body, Client, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use speichr_api::{
    BATCH_LIMIT_PHRASE, DEVICE, DeviceInfo, MissingRequest, MissingResponse, NAR_CONTENT_TYPE,
    PUSHES, PathInfo, PushConflict, PushRequest, UPLOADS_MISSING, upload_path,
};
use speichr_protocol::StorePath;
use tokio::sync::watch;

use crate::settings::{AgentSettings, SettingsError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 4;

/// A device token. `Debug` and `Display` hide it.
#[derive(Clone)]
pub struct Token(String);

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("cannot read the token file {path}: {source}")]
    Read { path: String, source: io::Error },
    #[error("the token file {path} must hold the token on one line without spaces")]
    Malformed { path: String },
}

impl Token {
    /// Reads the token from its file. Errors name the path, never the content.
    pub fn read(path: &Path) -> Result<Self, TokenError> {
        let text = std::fs::read_to_string(path).map_err(|source| TokenError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let token = text.trim();
        if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(TokenError::Malformed {
                path: path.display().to_string(),
            });
        }
        Ok(Self(token.to_string()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(********)")
    }
}

/// Why a client cannot be built from the settings.
#[derive(Debug, thiserror::Error)]
pub enum ClientSetupError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Token(#[from] TokenError),
    #[error("cannot build the HTTP client: {0}")]
    Http(#[from] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server does not accept the token.
    #[error("the server rejected the device token (401)")]
    Unauthorized,
    /// A push whose closure is not complete on the server.
    #[error("the server lacks {} path(s) of the closure", .0.missing.len())]
    Incomplete(PushConflict),
    /// The request carries more paths than the server's `upload.max_batch_paths`; a smaller
    /// batch may pass.
    #[error("{action} was refused with {status}: {text}")]
    BatchTooLarge {
        action: &'static str,
        status: StatusCode,
        text: String,
    },
    /// The server refuses the request for good: another try would get the same answer.
    #[error("{action} was refused with {status}: {text}")]
    Refused {
        action: &'static str,
        status: StatusCode,
        text: String,
    },
    #[error("{action} failed with {status}: {text}")]
    Failed {
        action: &'static str,
        status: StatusCode,
        text: String,
    },
    #[error("{action} failed: {detail}")]
    Transport {
        action: &'static str,
        detail: String,
    },
}

impl ClientError {
    /// Whether another attempt would fail the same way.
    pub const fn is_permanent(&self) -> bool {
        matches!(self, Self::Refused { .. } | Self::BatchTooLarge { .. })
    }
}

#[derive(Debug, Clone)]
pub struct ServerClient {
    http: Client,
    upload_http: Client,
    base: String,
    token: Token,
    timeout: Duration,
}

impl ServerClient {
    /// `request_timeout_seconds` bounds every request but the upload of a NAR, which takes as
    /// long as it takes.
    pub fn from_settings(settings: &AgentSettings) -> Result<Self, ClientSetupError> {
        let base = settings.server_url()?;
        let token = Token::read(settings.token_file()?)?;
        let timeout = settings.request_timeout();
        let builder = || Client::builder().connect_timeout(CONNECT_TIMEOUT);
        Ok(Self {
            // Every small request has a total timeout of its own. An upload has none, because it
            // takes as long as the NAR is large: a dead peer is found by TCP keepalive (about two
            // minutes), a server that stops answering by the wait after the last byte, see
            // `upload`.
            http: builder().build()?,
            upload_http: builder()
                .tcp_keepalive(KEEPALIVE_IDLE)
                .tcp_keepalive_interval(KEEPALIVE_INTERVAL)
                .tcp_keepalive_retries(KEEPALIVE_RETRIES)
                .build()?,
            base: base.as_str().trim_end_matches('/').to_string(),
            token,
            timeout,
        })
    }

    fn request(&self, method: reqwest::Method, route: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{route}", self.base))
            .bearer_auth(&self.token.0)
    }

    /// The device of the token; the way to find out that the token is valid.
    pub async fn device(&self) -> Result<DeviceInfo, ClientError> {
        let request = self
            .request(reqwest::Method::GET, DEVICE)
            .timeout(self.timeout);
        let response = self.send("asking for the device", request).await?;
        read_json("asking for the device", response).await
    }

    /// The paths of `paths` that the server wants uploaded.
    pub async fn missing(&self, paths: &[PathInfo]) -> Result<Vec<StorePath>, ClientError> {
        let body = MissingRequest {
            paths: paths.to_vec(),
        };
        let response = self
            .post_json("asking which paths are missing", UPLOADS_MISSING, &body)
            .await?;
        let answer: MissingResponse = read_json("asking which paths are missing", response).await?;
        Ok(answer.upload)
    }

    /// The same client with another timeout for the small requests and for the answer to an
    /// upload, for tests.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sends the NAR of `path`, streamed. The server answers after it has checked the NAR, so
    /// the wait for the answer is bounded only from the moment the last chunk was handed over:
    /// by then the server should answer within the request timeout.
    pub async fn upload(
        &self,
        path: &StorePath,
        nar: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    ) -> Result<(), ClientError> {
        const ACTION: &str = "uploading a NAR";
        let (sent, mut all_sent) = watch::channel(false);
        let end = futures::stream::once(async move { sent.send_replace(true) })
            .filter_map(|_| async { None::<io::Result<Bytes>> });
        let request = self
            .upload_http
            .put(format!("{}{}", self.base, upload_path(path)))
            .bearer_auth(&self.token.0)
            .header(reqwest::header::CONTENT_TYPE, NAR_CONTENT_TYPE)
            .body(Body::wrap_stream(nar.chain(end)));
        let silence = async {
            if all_sent.wait_for(|sent| *sent).await.is_err() {
                // The body ended with an error; the request reports it
                return std::future::pending().await;
            }
            tokio::time::sleep(self.timeout).await;
        };
        tokio::select! {
            result = self.send(ACTION, request) => result.map(drop),
            () = silence => Err(ClientError::Transport {
                action: ACTION,
                detail: format!(
                    "the server did not answer within {:?} after the whole NAR was sent",
                    self.timeout
                ),
            }),
        }
    }

    /// Records the roots on the server. `Incomplete` carries what the server still lacks.
    pub async fn push(&self, roots: &[StorePath]) -> Result<(), ClientError> {
        let body = PushRequest {
            roots: roots.to_vec(),
        };
        let action = "recording the push";
        let request = self
            .request(reqwest::Method::POST, PUSHES)
            .timeout(self.timeout)
            .json(&body);
        match self.send(action, request).await {
            Ok(_) => Ok(()),
            Err(ClientError::Failed { status, text, .. }) if status == StatusCode::CONFLICT => {
                let conflict = serde_json::from_str(&text).map_err(|_| ClientError::Failed {
                    action,
                    status,
                    text: text.clone(),
                })?;
                Err(ClientError::Incomplete(conflict))
            }
            Err(error) => Err(error),
        }
    }

    async fn post_json(
        &self,
        action: &'static str,
        route: &str,
        body: &impl Serialize,
    ) -> Result<Response, ClientError> {
        let request = self
            .request(reqwest::Method::POST, route)
            .timeout(self.timeout)
            .json(body);
        self.send(action, request).await
    }

    async fn send(
        &self,
        action: &'static str,
        request: RequestBuilder,
    ) -> Result<Response, ClientError> {
        let response = request
            .send()
            .await
            .map_err(|source| transport(action, &source))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(ClientError::Unauthorized);
        }
        let text = match response.text().await {
            Ok(text) => text.trim().to_string(),
            Err(error) => format!("(cannot read the answer: {error})"),
        };
        Err(if is_batch_limit(status, &text) {
            ClientError::BatchTooLarge {
                action,
                status,
                text,
            }
        } else if is_refusal(status) {
            ClientError::Refused {
                action,
                status,
                text,
            }
        } else {
            ClientError::Failed {
                action,
                status,
                text,
            }
        })
    }
}

/// The 413 of `uploads/missing` and `pushes` for more paths than `upload.max_batch_paths`; the
/// 413 of a NAR above `max_nar_size` is not.
fn is_batch_limit(status: StatusCode, text: &str) -> bool {
    status == StatusCode::PAYLOAD_TOO_LARGE && text.contains(BATCH_LIMIT_PHRASE)
}

/// Answers for which a new attempt of the same request is useless: the request is malformed,
/// too large or does not match the announced NAR. Timeouts, rate limits, a missing intent (409)
/// and server errors are retried.
fn is_refusal(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY
    )
}

async fn read_json<T: DeserializeOwned>(
    action: &'static str,
    response: Response,
) -> Result<T, ClientError> {
    response
        .json()
        .await
        .map_err(|source| transport(action, &source))
}

/// Reqwest keeps the cause (a refused connection, a failed NAR stream) in the source chain, which
/// its `Display` leaves out.
fn transport(action: &'static str, error: &reqwest::Error) -> ClientError {
    let mut detail = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        detail.push_str(": ");
        detail.push_str(&cause.to_string());
        source = cause.source();
    }
    ClientError::Transport { action, detail }
}
