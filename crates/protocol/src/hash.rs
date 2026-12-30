use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use crate::encoding::decode_base64_array;
use crate::{Error, Nix32};

const BYTES: usize = 32;
const WHAT: &str = "sha256 hash";
const NIX32_LEN: usize = Nix32::encoded_len(BYTES);

/// Marks a [`RoleHash`] as the hash of the uncompressed NAR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NarRole {}

/// Marks a [`RoleHash`] as the hash of the file as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRole {}

/// The `NarHash` of a narinfo: sha256 of the uncompressed NAR.
pub type NarHash = RoleHash<NarRole>;
/// The `FileHash` of a narinfo: sha256 of the file as served.
pub type FileHash = RoleHash<FileRole>;

/// A sha256 hash with a role `R`, so that two roles cannot be swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoleHash<R>(Sha256Hash, PhantomData<R>);

impl<R> RoleHash<R> {
    pub const fn new(hash: Sha256Hash) -> Self {
        Self(hash, PhantomData)
    }

    pub const fn sha256(&self) -> &Sha256Hash {
        &self.0
    }
}

impl<R> FromStr for RoleHash<R> {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        input.parse().map(Self::new)
    }
}

impl<R> fmt::Display for RoleHash<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A sha256 hash.
///
/// Parsing accepts `sha256:<nix32>`, `sha256:<hex>` and the SRI form
/// `sha256-<base64>`. `Display` writes `sha256:<nix32>` as narinfo does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256Hash([u8; BYTES]);

impl Sha256Hash {
    pub const fn from_bytes(bytes: [u8; BYTES]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; BYTES] {
        &self.0
    }
}

impl FromStr for Sha256Hash {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let fail = |reason: String| Error::new(WHAT, input, reason);
        if let Some(sri) = input.strip_prefix("sha256-") {
            return decode_base64_array(sri)
                .map(|bytes| Self(*bytes))
                .map_err(fail);
        }
        let digest = input
            .strip_prefix("sha256:")
            .ok_or_else(|| fail("expected the prefix `sha256:` or `sha256-`".into()))?;
        match digest.len() {
            NIX32_LEN => Nix32::decode_array(digest).map(Self),
            len if len == BYTES * 2 => decode_hex(digest).map(Self),
            len => Err(Error::new(
                WHAT,
                digest,
                format!(
                    "length is {len}, expected {NIX32_LEN} (Nix base32) or {} (hex)",
                    BYTES * 2
                ),
            )),
        }
        .map_err(|e| fail(e.reason().into()))
    }
}

impl fmt::Display for Sha256Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha256:{}", Nix32::encode(&self.0))
    }
}

fn decode_hex(input: &str) -> Result<[u8; BYTES], Error> {
    let mut out = [0u8; BYTES];
    for (byte, pair) in out.iter_mut().zip(input.as_bytes().chunks(2)) {
        let digit = |c: u8| {
            char::from(c)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        let (Some(high), Some(low)) = (digit(pair[0]), digit(pair[1])) else {
            return Err(Error::new(WHAT, input, "not a hexadecimal digit"));
        };
        *byte = high << 4 | low;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIX32: &str = "sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73";
    const HEX: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const SRI: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

    #[test]
    fn nix32_hex_and_sri_parse_to_the_same_hash_and_display_as_nix32() {
        for (name, text) in [("nix32", NIX32), ("hex", HEX), ("sri", SRI)] {
            let hash: Sha256Hash = text.parse().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(hash.to_string(), NIX32, "{name}");
        }
    }

    #[test]
    fn rejects_garbage_and_names_it() {
        let cases = [
            (
                "no prefix",
                "0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
            ),
            (
                "other algorithm",
                "sha512:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
            ),
            ("wrong length", "sha256:0mdqa9w1"),
            (
                "bad nix32 character",
                "sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9ce3",
            ),
            (
                "bad hex digit",
                "sha256:g3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            ("bad base64", "sha256-!!!!"),
            (
                "short base64",
                "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZ",
            ),
        ];
        for (name, input) in cases {
            let err = input.parse::<Sha256Hash>().unwrap_err();
            assert!(err.to_string().contains(input), "{name}: {err}");
        }
    }
}
