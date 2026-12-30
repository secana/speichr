use std::fmt;

use speichr_db::TokenHash;

use crate::Error;
use crate::token_secret::{ENCODED_LEN, TokenText};

const PREFIX: &str = "speichr_admin_";

/// The secret of an admin token: `speichr_admin_` and the base64url (no padding) of 32 random
/// bytes. Only its SHA-256 is stored. Neither `Debug` nor `Display` show it; [`expose`] is the
/// one way to read it.
///
/// [`expose`]: AdminToken::expose
pub struct AdminToken(TokenText);

/// A presented token that cannot be an admin token. The text names no part of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an admin token: `{PREFIX}` and {ENCODED_LEN} URL-safe base64 characters are expected")]
pub struct InvalidAdminToken;

impl AdminToken {
    pub fn generate() -> Result<Self, Error> {
        TokenText::generate(PREFIX).map(Self)
    }

    /// Checks the shape of a presented token, so a malformed one needs no lookup.
    pub fn parse(presented: &str) -> Result<Self, InvalidAdminToken> {
        TokenText::parse(PREFIX, presented)
            .map(Self)
            .ok_or(InvalidAdminToken)
    }

    pub fn hash(&self) -> TokenHash {
        self.0.hash()
    }

    /// The token text, to give it to its owner once.
    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for AdminToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminToken(..)")
    }
}

impl fmt::Display for AdminToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[admin token]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceToken;

    #[test]
    fn a_device_token_and_an_admin_token_are_never_taken_for_each_other() {
        let device = DeviceToken::generate().unwrap();
        let admin = AdminToken::generate().unwrap();

        assert!(AdminToken::parse(device.expose()).is_err());
        assert!(DeviceToken::parse(admin.expose()).is_err());
        assert!(AdminToken::parse(admin.expose()).is_ok());
        assert!(DeviceToken::parse(device.expose()).is_ok());
    }
}
