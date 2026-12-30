use std::net::IpAddr;

use chrono::TimeDelta;
use speichr_settings::{Auth, Secret};
use url::Url;

use crate::Error;

/// The longest login: 30 days.
const MAX_SESSION_HOURS: u64 = 30 * 24;

/// The OIDC provider and the client registered there.
#[derive(Debug, Clone)]
pub struct Provider {
    /// As configured: the provider's `issuer` must equal it exactly, a parsed URL would differ
    /// (a trailing slash)
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Secret,
}

/// The checked `auth` settings.
#[derive(Debug, Clone)]
pub struct LoginConfig {
    /// `None` while `auth.enabled` is false
    pub provider: Option<Provider>,
    /// The server as the browser reaches it, without a path
    pub public_url: Option<Url>,
    pub session: TimeDelta,
    pub admins: Vec<String>,
    /// Every request without a session is this admin; only with a loopback listen address
    pub dev_user: Option<String>,
}

impl LoginConfig {
    /// Checks the settings; the error names the setting and the value that is invalid.
    pub fn from_settings(settings: &Auth, listen: IpAddr) -> Result<Self, Error> {
        let session = session_length(settings.session_hours.0)?;
        let public_url = settings
            .public_url
            .as_deref()
            .map(parse_public_url)
            .transpose()?;
        let dev_user = settings
            .dev_user
            .as_deref()
            .map(|name| dev_user(name, listen))
            .transpose()?;
        let provider = if settings.enabled {
            if public_url.is_none() {
                return Err(missing("auth.public_url"));
            }
            Some(provider(settings)?)
        } else {
            None
        };
        Ok(Self {
            provider,
            public_url,
            session,
            admins: settings.admins.clone(),
            dev_user,
        })
    }

    /// Cookies are `Secure` only when the browser reaches the server over HTTPS.
    pub(crate) fn secure_cookies(&self) -> bool {
        self.public_url
            .as_ref()
            .is_some_and(|url| url.scheme() == "https")
    }
}

fn missing(key: &'static str) -> Error {
    Error::SettingMissing {
        key,
        reason: "it is required when auth.enabled is true",
    }
}

fn session_length(hours: u64) -> Result<TimeDelta, Error> {
    i64::try_from(hours)
        .ok()
        .filter(|hours| (1..=MAX_SESSION_HOURS as i64).contains(hours))
        .map(TimeDelta::hours)
        .ok_or_else(|| {
            Error::setting(
                "auth.session_hours",
                hours,
                format!("it must be between 1 and {MAX_SESSION_HOURS}"),
            )
        })
}

fn provider(settings: &Auth) -> Result<Provider, Error> {
    let issuer = settings
        .issuer
        .as_deref()
        .ok_or_else(|| missing("auth.issuer"))?;
    let client_id = settings
        .client_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| missing("auth.client_id"))?;
    let client_secret = settings
        .client_secret
        .clone()
        .filter(|secret| !secret.expose().is_empty())
        .ok_or_else(|| missing("auth.client_secret"))?;
    Ok(Provider {
        issuer: parse_issuer(issuer)?,
        client_id: client_id.to_string(),
        client_secret,
    })
}

/// An `https` URL, or an `http` URL of the local host (a provider on the same machine, tests).
fn parse_issuer(value: &str) -> Result<String, Error> {
    let invalid = |reason: String| Error::setting("auth.issuer", value, reason);
    let url = Url::parse(value).map_err(|e| invalid(e.to_string()))?;
    let allowed = match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => is_loopback(&url),
        _ => false,
    };
    if !allowed {
        return Err(invalid(
            "expected an https URL with a host (http only for the local host)".to_string(),
        ));
    }
    Ok(value.to_string())
}

/// The origin of the server: scheme, host and port, no path, query or fragment.
fn parse_public_url(value: &str) -> Result<Url, Error> {
    let invalid = |reason: String| Error::setting("auth.public_url", value, reason);
    let url = Url::parse(value).map_err(|e| invalid(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid(
            "expected an http or https URL with a host".to_string(),
        ));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(
            "it must be the server's origin, without a path, query or fragment".to_string(),
        ));
    }
    Ok(url)
}

fn dev_user(name: &str, listen: IpAddr) -> Result<String, Error> {
    if name.is_empty() {
        return Err(Error::setting(
            "auth.dev_user",
            name,
            "it must not be empty",
        ));
    }
    if !listen.is_loopback() {
        return Err(Error::setting(
            "auth.dev_user",
            name,
            format!(
                "it lets everyone in, so local.address must be a loopback address, not {listen}"
            ),
        ));
    }
    Ok(name.to_string())
}

pub(crate) fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}
