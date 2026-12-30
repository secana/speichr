use std::io;
use std::net::SocketAddr;

use speichr_db::{AdminTokenId, DbError};
use speichr_settings::SettingsError;
use speichr_storage::StorageError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read the configuration: {0}")]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("cannot read the signing key file {path}: {source}")]
    SigningKeyRead { path: String, source: io::Error },
    #[error("the signing key file {path} is not a Nix secret key: {source}")]
    SigningKeyInvalid {
        path: String,
        source: speichr_protocol::Error,
    },
    #[error("cannot generate the signing key `{name}`: {source}")]
    SigningKeyGenerate {
        name: String,
        source: speichr_protocol::Error,
    },
    #[error("cannot write the signing key file {path}: {source}")]
    SigningKeyWrite { path: String, source: io::Error },
    #[error(
        "no signing key exists yet: the key file {path} is missing; the server generates it on its first start"
    )]
    NoSigningKey { path: String },
    #[error("the configured signing key file {path} does not exist")]
    SigningKeyFileMissing { path: String },
    #[error(
        "cannot add the device {name}: an active device named {name} exists already; add or rotate its tokens on its device page in the web UI (`speichr device rotate {name}` replaces its write token)"
    )]
    DeviceExists { name: String },
    #[error(
        "cannot change the admin flag of the user {name}: no such user; the person must log in once first"
    )]
    UnknownUser { name: String },
    #[error(
        "cannot revoke the admin rights of {name}: {name} is the last admin, and without an admin nobody can use the UI; run `speichr user grant <name>` first or add --force"
    )]
    LastAdmin { name: String },
    #[error("cannot use the admin tokens of {name}: no such user; a person must log in once first")]
    UnknownTokenOwner { name: String },
    #[error(
        "cannot create an admin token for {name}: {name} is no admin, so the token would not work; run `speichr user grant {name}` first"
    )]
    TokenOwnerNotAdmin { name: String },
    #[error("cannot revoke the device {name}: no active device of this name")]
    NoActiveDevice { name: String },
    #[error(
        "cannot rotate the token of the device {name}: no active device of this name; run `speichr device add {name}` to add it again"
    )]
    NoDeviceToRotate { name: String },
    #[error(
        "cannot rotate the token of the device {name}: it has no write token; add a write token in the web UI (device page, Add token)"
    )]
    NoWriteTokenToRotate { name: String },
    #[error(
        "cannot rotate the token of the device {name}: it has {count} active write tokens; rotate the one you mean in the web UI"
    )]
    SeveralWriteTokens { name: String, count: usize },
    #[error("cannot set up the HTTP client of the admin API: {0}")]
    AdminClient(reqwest::Error),
    #[error("cannot reach the admin API at {url}: {reason}")]
    AdminRequest { url: String, reason: String },
    #[error("the admin API at {url} answered {status}: {message}")]
    AdminApi {
        url: String,
        status: u16,
        message: String,
    },
    #[error("cannot generate a device token: {0}")]
    TokenGenerate(getrandom::Error),
    #[error(
        "cannot print the token of the device {name}: {source}; the device exists, so add or rotate its tokens on its device page in the web UI (`speichr device rotate {name}` replaces its write token)"
    )]
    TokenOutput { name: String, source: io::Error },
    #[error(
        "cannot print the admin token {id} of {name}: {source}; it exists but is lost, so revoke it with `speichr user token revoke {id}` and run `speichr user token create {name}` for a new one"
    )]
    AdminTokenOutput {
        id: AdminTokenId,
        name: String,
        source: io::Error,
    },
    #[error("invalid upstream.urls entry `{value}`: {reason}")]
    UpstreamUrl { value: String, reason: String },
    #[error("invalid upstream.public_keys entry `{value}`: {source}")]
    UpstreamKey {
        value: String,
        source: speichr_protocol::Error,
    },
    #[error("invalid {key} `{value}`: {reason}")]
    Setting {
        key: &'static str,
        value: String,
        reason: String,
    },
    #[error("{key} is not set: {reason}")]
    SettingMissing {
        key: &'static str,
        reason: &'static str,
    },
    #[error("cannot set up the HTTP client of the upstreams: {0}")]
    UpstreamClient(reqwest::Error),
    #[error("cannot set up the HTTP client of the login: {0}")]
    LoginClient(reqwest::Error),
    #[error("cannot listen on {address}: {source}")]
    Bind {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("the server failed: {0}")]
    Serve(io::Error),
    #[error("the metrics listener on {address} failed: {source}")]
    ServeMetrics {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("cannot wait for the shutdown signals: {0}")]
    Signals(io::Error),
}

impl Error {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass literals and fresh strings"
    )]
    pub(crate) fn setting(
        key: &'static str,
        value: impl ToString,
        reason: impl Into<String>,
    ) -> Self {
        Self::Setting {
            key,
            value: value.to_string(),
            reason: reason.into(),
        }
    }
}

/// The error and its causes. reqwest's own message leaves out the cause, which holds the
/// reason of a refused redirect or of a connection failure.
pub(crate) fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text.push_str(": ");
        text.push_str(&error.to_string());
        cause = error.source();
    }
    text
}
