use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};

const MAX_NAME_LEN: usize = 64;
const MAX_LABEL_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{0}` is not a device name: 1 to 64 characters of letters, digits, `.`, `_` and `-` are expected"
)]
pub struct InvalidDeviceName(String);

impl InvalidDeviceName {
    fn new(input: impl Into<String>) -> Self {
        Self(input.into())
    }
}

/// The name of a pushing device: 1 to 64 characters of `[A-Za-z0-9._-]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceName(String);

impl DeviceName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for DeviceName {
    type Err = InvalidDeviceName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = (1..=MAX_NAME_LEN).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if valid {
            Ok(Self(s.to_string()))
        } else {
            Err(InvalidDeviceName::new(s))
        }
    }
}

impl fmt::Display for DeviceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the token label must have 1 to {MAX_LABEL_CHARS} characters without control characters")]
pub struct InvalidTokenLabel;

/// The label of a token: 1 to 64 characters, none of them a control character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenLabel(String);

impl TokenLabel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for TokenLabel {
    type Err = InvalidTokenLabel;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid =
            (1..=MAX_LABEL_CHARS).contains(&s.chars().count()) && !s.chars().any(char::is_control);
        if valid {
            Ok(Self(s.to_string()))
        } else {
            Err(InvalidTokenLabel)
        }
    }
}

impl fmt::Display for TokenLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-256 of a device token, the only form of the token that is stored.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn to_hex(&self) -> String {
        crate::types::to_hex(&self.0)
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId(pub(super) i64);

impl DeviceId {
    pub const fn from_raw(id: i64) -> Self {
        Self(id)
    }

    pub const fn raw(self) -> i64 {
        self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The hashes of the tokens of a new device: always a `read` token, a `write` token on request.
#[derive(Debug)]
pub struct NewDeviceTokens {
    pub read: TokenHash,
    pub write: Option<TokenHash>,
}

/// The ids of a device that was added and of its tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedDevice {
    pub device: DeviceId,
    pub read: TokenId,
    pub write: Option<TokenId>,
}

/// A pushing device. The token and its hash are not part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    pub name: DeviceName,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenId(pub(super) i64);

impl TokenId {
    pub const fn from_raw(id: i64) -> Self {
        Self(id)
    }

    pub const fn raw(self) -> i64 {
        self.0
    }
}

impl fmt::Display for TokenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a token may do: `Write` is for the upload API, `Read` for the cache routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenScope {
    Read,
    Write,
}

impl TokenScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a token scope: `read` or `write` is expected")]
pub struct InvalidTokenScope(String);

impl FromStr for TokenScope {
    type Err = InvalidTokenScope;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read" => Ok(Self::Read),
            "write" => Ok(Self::Write),
            other => Err(InvalidTokenScope(other.to_string())),
        }
    }
}

impl fmt::Display for TokenScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The token a request presented and the device it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenOwner {
    pub device: DeviceId,
    pub name: DeviceName,
    pub token: TokenId,
    pub scope: TokenScope,
}

/// A token to add to a device.
#[derive(Debug, Clone, Copy)]
pub struct NewToken<'a> {
    pub device: DeviceId,
    pub scope: TokenScope,
    pub label: Option<&'a str>,
    pub token_hash: &'a TokenHash,
    pub created_at: DateTime<Utc>,
}

/// A token of a device. The token and its hash are not part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTokenInfo {
    pub id: TokenId,
    pub scope: TokenScope,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}
