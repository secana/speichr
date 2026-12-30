//! The admin API below `/api/v1/admin/`: it changes devices and their tokens and lists and issues
//! the admin tokens of the caller. Every request needs an admin: the session of one (with the
//! origin of the UI on a `POST`) or an admin token; errors are [`ErrorBody`](crate::ui::ErrorBody)
//! with the status 400, 401, 403, 404, 409 or 500. The answers that carry a token secret
//! are `201` with `Cache-Control: no-store`.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// `POST` a [`CreateDevice`]: answered with a [`CreatedDevice`].
pub const DEVICES: &str = "/api/v1/admin/devices";
/// `POST`, no body: revokes the device and all its tokens, `204`.
pub const DEVICE_REVOKE: &str = "/api/v1/admin/devices/{id}/revoke";
/// `POST` a [`CreateToken`]: answered with an [`IssuedToken`].
pub const DEVICE_TOKENS: &str = "/api/v1/admin/devices/{id}/tokens";
/// `POST`, no body: replaces the token by a new one of the same device, scope and label,
/// answered with an [`IssuedToken`].
pub const TOKEN_ROTATE: &str = "/api/v1/admin/tokens/{id}/rotate";
/// `POST`, no body: revokes the token, `204`.
pub const TOKEN_REVOKE: &str = "/api/v1/admin/tokens/{id}/revoke";

/// `GET`: the admin tokens of the caller as [`AdminTokens`]. `POST` a [`CreateAdminToken`]:
/// answered with an [`IssuedAdminToken`].
pub const ADMIN_TOKENS: &str = "/api/v1/admin/admin-tokens";
/// `POST`, no body: revokes an admin token of the caller, `204`; a token of another user is `404`.
pub const ADMIN_TOKEN_REVOKE: &str = "/api/v1/admin/admin-tokens/{id}/revoke";

/// What a token may do: `write` is for the upload API, `read` for the cache routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenScope {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDevice {
    pub name: String,
    /// Also issue a `write` token; a device always gets a `read` token
    #[serde(default)]
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRef {
    pub id: i64,
    pub name: String,
}

/// The answer of a new device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedDevice {
    pub device: DeviceRef,
    /// The `read` token first, then the `write` token if it was requested
    pub tokens: Vec<IssuedToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateToken {
    pub scope: TokenScope,
    /// `null` or empty means none, else 1 to 64 characters without control characters
    pub label: Option<String>,
}

/// A new token with its secret, which is shown this once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedToken {
    pub id: i64,
    pub scope: TokenScope,
    pub label: Option<String>,
    pub secret: String,
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedToken")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("label", &self.label)
            .field("secret", &"..")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAdminToken {
    /// `null` or empty means none, else 1 to 64 characters without control characters
    pub label: Option<String>,
}

/// A new admin token with its secret, which is shown this once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedAdminToken {
    pub id: i64,
    pub label: Option<String>,
    pub secret: String,
}

impl fmt::Debug for IssuedAdminToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedAdminToken")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("secret", &"..")
            .finish()
    }
}

/// An admin token of the caller, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminTokenInfo {
    pub id: i64,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminTokens {
    /// Sorted by `created_at`, then `id`
    pub tokens: Vec<AdminTokenInfo>,
}
