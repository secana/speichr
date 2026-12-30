use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use crate::Error;
use crate::encoding::{base64_len, decode_base64_array, encode_base64, encode_secret_base64_into};

const PUBLIC_KEY_BYTES: usize = 32;
const KEYPAIR_BYTES: usize = 64;
const SIGNATURE_BYTES: usize = 64;

fn check_name(what: &'static str, shown: &str, name: &str) -> Result<(), Error> {
    let unusable = |c: char| c.is_whitespace() || c.is_control() || c == ':';
    if name.is_empty() || name.chars().any(unusable) {
        return Err(Error::new(
            what,
            shown,
            "the name must be non-empty and free of white space and `:`",
        ));
    }
    Ok(())
}

/// Splits `<name>:<base64>` and decodes the base64 part into `N` bytes.
/// `shown` is what an error says about the input.
fn parse_named<const N: usize>(
    what: &'static str,
    shown: &str,
    input: &str,
) -> Result<(String, Zeroizing<[u8; N]>), Error> {
    let fail = |reason: &str| Error::new(what, shown, reason);
    let (name, encoded) = input
        .split_once(':')
        .ok_or_else(|| fail("expected `<name>:<base64>`"))?;
    check_name(what, shown, name)?;
    let bytes = decode_base64_array(encoded).map_err(|reason| fail(&reason))?;
    Ok((name.to_owned(), bytes))
}

/// A trusted key, `<name>:<base64 of the 32 byte ed25519 public key>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    name: String,
    key: VerifyingKey,
}

impl PublicKey {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// True when `signature` is by a key of this name and signs `message`.
    pub fn verifies(&self, message: &[u8], signature: &Signature) -> bool {
        signature.name == self.name
            && self
                .key
                .verify_strict(message, &signature.signature)
                .is_ok()
    }
}

impl FromStr for PublicKey {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let (name, bytes) = parse_named::<PUBLIC_KEY_BYTES>("public key", input, input.trim())?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|e| {
            Error::new("public key", input, format!("not a valid ed25519 key: {e}"))
        })?;
        Ok(Self { name, key })
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, encode_base64(self.key.as_bytes()))
    }
}

/// A signing key as `nix key generate-secret` writes it:
/// `<name>:<base64 of the 32 byte seed followed by the 32 byte public key>`.
#[derive(Clone)]
pub struct SecretKey {
    name: String,
    key: SigningKey,
}

impl SecretKey {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The public key to hand to clients, as `nix key convert-secret-to-public`.
    pub fn public_key(&self) -> PublicKey {
        PublicKey {
            name: self.name.clone(),
            key: self.key.verifying_key(),
        }
    }

    /// A new key from the system's random number generator.
    pub fn generate(name: &str) -> Result<Self, Error> {
        check_name("key name", name, name)?;
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(seed.as_mut())
            .map_err(|e| Error::without_input("secret key", format!("no random bytes: {e}")))?;
        Ok(Self {
            name: name.to_owned(),
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// The key as `nix key generate-secret` writes it, for a key file. It
    /// contains the secret: keep it out of logs and error messages.
    pub fn to_nix_string(&self) -> Zeroizing<String> {
        let keypair = Zeroizing::new(self.key.to_keypair_bytes());
        // The capacity holds the whole text, so nothing is copied while it grows.
        let mut text = Zeroizing::new(String::with_capacity(
            self.name.len() + 1 + base64_len(KEYPAIR_BYTES),
        ));
        text.push_str(&self.name);
        text.push(':');
        encode_secret_base64_into(keypair.as_ref(), &mut text);
        text
    }

    pub fn sign(&self, message: &[u8]) -> Signature {
        Signature {
            name: self.name.clone(),
            signature: self.key.sign(message),
        }
    }
}

impl FromStr for SecretKey {
    type Err = Error;

    /// Surrounding white space, such as the newline of a key file, is ignored.
    /// Errors never contain the key text.
    fn from_str(input: &str) -> Result<Self, Error> {
        const WHAT: &str = "secret key";
        let (name, bytes) = parse_named::<KEYPAIR_BYTES>(WHAT, "<redacted>", input.trim())?;
        let key = SigningKey::from_keypair_bytes(&bytes).map_err(|_| {
            Error::new(
                WHAT,
                format!("{name}:<redacted>"),
                "the embedded public key does not match the secret key",
            )
        })?;
        Ok(Self { name, key })
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretKey")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A signature, `<key name>:<base64 of the 64 byte ed25519 signature>`, as in
/// the `Sig` field of a narinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    name: String,
    signature: ed25519_dalek::Signature,
}

impl Signature {
    /// The name of the key that made the signature.
    pub fn key_name(&self) -> &str {
        &self.name
    }
}

impl FromStr for Signature {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let (name, bytes) = parse_named::<SIGNATURE_BYTES>("signature", input, input)?;
        Ok(Self {
            name,
            signature: ed25519_dalek::Signature::from_bytes(&bytes),
        })
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}",
            self.name,
            encode_base64(&self.signature.to_bytes())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

    #[test]
    fn a_public_key_round_trips() {
        let key: PublicKey = PUBLIC.parse().unwrap();
        assert_eq!(key.name(), "cache.nixos.org-1");
        assert_eq!(key.to_string(), PUBLIC);
    }

    #[test]
    fn rejects_malformed_keys_and_signatures() {
        let short = "k:AAAA";
        let cases = [
            ("no colon", "cache.nixos.org-1"),
            (
                "empty name",
                ":6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
            ),
            (
                "white space in the name",
                "a b:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
            ),
            ("bad base64", "k:!!!"),
            ("wrong length", short),
        ];
        for (name, input) in cases {
            assert!(input.parse::<PublicKey>().is_err(), "public key, {name}");
            assert!(input.parse::<Signature>().is_err(), "signature, {name}");
        }
    }

    #[test]
    fn secret_key_errors_carry_no_part_of_the_key() {
        let mismatched = format!("k:{}", encode_base64(&[7u8; KEYPAIR_BYTES]));
        let cases = [
            ("bad base64", "k:AAAA!AAA", "not valid base64"),
            ("wrong length", "k:AAAA", "decodes to 3 bytes, expected 64"),
            (
                "mismatched public key",
                mismatched.as_str(),
                "the embedded public key does not match the secret key",
            ),
        ];
        for (name, text, reason) in cases {
            let err = text.parse::<SecretKey>().unwrap_err();
            assert_eq!(err.reason(), reason, "{name}");
            assert!(!err.to_string().contains(&text[2..]), "{name}: {err}");
        }
    }

    #[test]
    fn a_generated_key_round_trips_through_its_text_and_signs() {
        let generated = SecretKey::generate("speichr-1").unwrap();
        let reread: SecretKey = generated.to_nix_string().parse().unwrap();
        assert_eq!(reread.name(), "speichr-1");
        assert_eq!(reread.public_key(), generated.public_key());
        let signature = reread.sign(b"message");
        assert!(generated.public_key().verifies(b"message", &signature));
        assert_ne!(
            SecretKey::generate("speichr-1").unwrap().public_key(),
            generated.public_key()
        );
    }

    #[test]
    fn a_key_name_that_would_break_the_key_text_is_rejected() {
        for name in ["", "a b", "a:b"] {
            assert!(SecretKey::generate(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn a_public_key_file_with_a_trailing_newline_parses() {
        assert!(format!("{PUBLIC}\n").parse::<PublicKey>().is_ok());
    }

    #[test]
    fn the_debug_output_of_a_secret_key_has_no_key_text() {
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let text = format!("k:{}", encode_base64(&key.to_keypair_bytes()));
        let parsed: SecretKey = text.parse().unwrap();
        assert!(!format!("{parsed:?}").contains(&text[2..]));
    }
}
