use std::fmt;

/// A value that does not follow the Nix format it was parsed as, or a key that
/// could not be generated ([`crate::SecretKey::generate`] without random bytes).
///
/// The message names the format and, if there is one, the input. Errors of secret keys never
/// carry the key text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    what: &'static str,
    input: Option<String>,
    reason: String,
}

impl Error {
    pub(crate) fn new(
        what: &'static str,
        input: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            what,
            input: Some(input.into()),
            reason: reason.into(),
        }
    }

    /// An error for a value that is absent, so there is no input to show.
    pub(crate) fn without_input(what: &'static str, reason: impl Into<String>) -> Self {
        Self {
            what,
            input: None,
            reason: reason.into(),
        }
    }

    /// Why the input was rejected.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.input {
            None => write!(f, "invalid {}: {}", self.what, self.reason),
            Some(input) => write!(f, "invalid {} {input:?}: {}", self.what, self.reason),
        }
    }
}

impl std::error::Error for Error {}
