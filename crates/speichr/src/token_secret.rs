//! The text of a bearer token: a prefix and the unpadded base64url of 32 random bytes. The
//! prefixes are chosen so that no token of one kind has the shape of another: the encoded part
//! has a fixed length and the alphabet of base64url contains `_`, so `speichr_admin_` followed by
//! 43 characters is no `speichr_` followed by 43 characters.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use speichr_db::TokenHash;
use zeroize::Zeroizing;

use crate::Error;

const RANDOM_BYTES: usize = 32;
/// The unpadded base64url of 32 bytes
pub(crate) const ENCODED_LEN: usize = 43;

/// The secret text of a token, wiped from memory when dropped.
pub(crate) struct TokenText(Zeroizing<String>);

impl TokenText {
    pub(crate) fn generate(prefix: &str) -> Result<Self, Error> {
        let mut bytes = Zeroizing::new([0u8; RANDOM_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(Error::TokenGenerate)?;
        let mut text = Zeroizing::new(String::with_capacity(prefix.len() + ENCODED_LEN));
        text.push_str(prefix);
        URL_SAFE_NO_PAD.encode_string(bytes.as_ref(), &mut text);
        Ok(Self(text))
    }

    /// Checks the shape of a presented token, so a malformed one needs no lookup.
    pub(crate) fn parse(prefix: &str, presented: &str) -> Option<Self> {
        let encoded = presented.strip_prefix(prefix)?;
        if encoded.len() != ENCODED_LEN {
            return None;
        }
        let mut decoded = Zeroizing::new([0u8; RANDOM_BYTES + 1]);
        let len = URL_SAFE_NO_PAD
            .decode_slice(encoded, decoded.as_mut())
            .ok()?;
        (len == RANDOM_BYTES).then(|| Self(Zeroizing::new(presented.to_string())))
    }

    pub(crate) fn hash(&self) -> TokenHash {
        TokenHash::from_bytes(Sha256::digest(self.0.as_bytes()).into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}
