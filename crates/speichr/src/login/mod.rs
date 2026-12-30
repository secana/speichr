//! The login of the web UI: OIDC with an identity provider, or an admin token when no provider is
//! configured (`auth.enabled = false`), sessions in the database and the `admin` flag. The cache
//! routes, the upload API and `/metrics` never need a session.
//!
//! Browser flow with a provider: `GET /auth/login` sends the browser to the provider and sets the
//! login cookie, `GET /auth/callback` checks it, verifies the ID token, logs the user in and sets
//! the session cookie. Without one, `GET /auth/login` leads to the login page of the UI, which
//! sends the token to `POST /auth/token`. The cookie holds a random id; the database holds only
//! its SHA-256.

mod config;
mod cookie;
mod oidc;
mod pending;
mod routes;
mod session;
mod token;

use axum::http::{HeaderMap, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::TimeDelta;
use url::Url;

pub(crate) use config::is_loopback;
pub use config::{LoginConfig, Provider};
use cookie::Attributes;
use oidc::Oidc;
use pending::PendingLogins;
pub(crate) use routes::routes;
pub(crate) use session::{AdminCaller, LoggedIn, require_admin, require_admin_change};

use crate::{AppState, Error};

/// The cookie of a login in progress.
const LOGIN_COOKIE: &str = "speichr_login";
const LOGIN_COOKIE_PATH: &str = "/auth/";
/// The session cookie over plain HTTP (development, tests).
const SESSION_COOKIE: &str = "speichr_session";
/// The session cookie over HTTPS: the `__Host-` prefix makes the browser refuse one that a
/// sibling subdomain sets for the parent domain, which could plant someone else's session.
const HOST_SESSION_COOKIE: &str = "__Host-speichr_session";
/// Random bytes of a login cookie and of a session id.
const TOKEN_BYTES: usize = 32;

/// The login of an [`AppState`]: its settings, the provider and the logins in progress.
pub struct Login {
    config: LoginConfig,
    oidc: Option<Oidc>,
    pending: PendingLogins,
}

impl Login {
    pub(crate) fn new(config: LoginConfig) -> Result<Self, Error> {
        let oidc = match (&config.provider, &config.public_url) {
            (Some(provider), Some(public_url)) => Some(Oidc::new(provider.clone(), public_url)?),
            _ => None,
        };
        Ok(Self {
            config,
            oidc,
            pending: PendingLogins::default(),
        })
    }

    /// Whether an admin token logs in to the UI: only without an identity provider.
    pub(crate) fn offers_token_login(&self) -> bool {
        self.config.provider.is_none()
    }

    pub(crate) fn session_cookie_name(&self) -> &'static str {
        if self.config.secure_cookies() {
            HOST_SESSION_COOKIE
        } else {
            SESSION_COOKIE
        }
    }

    pub(crate) fn session_length(&self) -> TimeDelta {
        self.config.session
    }

    fn session_cookie_attributes(&self) -> Attributes<'static> {
        Attributes {
            path: "/",
            secure: self.config.secure_cookies(),
        }
    }

    fn login_cookie_attributes(&self) -> Attributes<'static> {
        Attributes {
            path: LOGIN_COOKIE_PATH,
            secure: self.config.secure_cookies(),
        }
    }

    /// Whether a request that changes something comes from the UI's own origin: its `Origin` is
    /// the origin of `auth.public_url` (with `dev_user` and no `public_url`, a loopback one), or
    /// it has none and the browser says `Sec-Fetch-Site: same-origin`. Without both settings the
    /// browser's `Sec-Fetch-Site` decides, and where it sends none (plain HTTP) the `Origin` must
    /// name the `Host` of the request. Every route that changes something with a session must pass
    /// this.
    pub(crate) fn same_origin(&self, headers: &HeaderMap) -> bool {
        let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let fetch_site = header("sec-fetch-site");
        let Some(origin) = header(header::ORIGIN.as_str()) else {
            return fetch_site == Some("same-origin");
        };
        match &self.config.public_url {
            Some(public_url) => origin == public_url.origin().ascii_serialization(),
            None if self.config.dev_user.is_some() => {
                Url::parse(origin).is_ok_and(|origin| is_loopback(&origin))
            }
            None => match fetch_site {
                Some(site) => site == "same-origin",
                None => header(header::HOST.as_str())
                    .is_some_and(|host| origin.split_once("://").is_some_and(|(_, o)| o == host)),
            },
        }
    }
}

/// 32 random bytes as base64url, for the login cookie and the session id.
fn random_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Deletes the expired sessions and returns how many there were. The server runs it every few
/// minutes.
pub async fn delete_expired(state: &AppState) -> Result<u64, Error> {
    Ok(state
        .db()
        .delete_expired_sessions(state.clock().now())
        .await?)
}
