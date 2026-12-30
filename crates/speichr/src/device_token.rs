use std::fmt;

use speichr_db::TokenHash;

use crate::Error;
use crate::token_secret::{ENCODED_LEN, TokenText};

const PREFIX: &str = "speichr_";

/// The secret of a pushing device: `speichr_` and the base64url (no padding) of 32 random
/// bytes. Only its SHA-256 is stored. Neither `Debug` nor `Display` show it; [`expose`] is
/// the one way to read it.
///
/// [`expose`]: DeviceToken::expose
pub struct DeviceToken(TokenText);

/// A presented token that cannot be a device token. The text names no part of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a device token: `{PREFIX}` and {ENCODED_LEN} URL-safe base64 characters are expected")]
pub struct InvalidToken;

impl DeviceToken {
    pub fn generate() -> Result<Self, Error> {
        TokenText::generate(PREFIX).map(Self)
    }

    /// Checks the shape of a presented token, so a malformed one needs no lookup.
    pub fn parse(presented: &str) -> Result<Self, InvalidToken> {
        TokenText::parse(PREFIX, presented)
            .map(Self)
            .ok_or(InvalidToken)
    }

    pub fn hash(&self) -> TokenHash {
        self.0.hash()
    }

    /// The token text, to give it to its device once.
    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceToken(..)")
    }
}

impl fmt::Display for DeviceToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[device token]")
    }
}
