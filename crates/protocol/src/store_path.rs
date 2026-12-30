use std::fmt;
use std::str::FromStr;

use crate::{Error, Nix32};

/// The only store directory speichr serves.
pub const STORE_DIR: &str = "/nix/store";

const HASH_BYTES: usize = 20;
const HASH_CHARS: usize = Nix32::encoded_len(HASH_BYTES);
const MAX_NAME_LEN: usize = 211;

/// The 20 byte hash part of a store path, written as 32 Nix base32 characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StorePathHash([u8; HASH_BYTES]);

impl StorePathHash {
    pub const fn from_bytes(bytes: [u8; HASH_BYTES]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; HASH_BYTES] {
        &self.0
    }
}

impl FromStr for StorePathHash {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        Nix32::decode_array(input).map(Self)
    }
}

impl fmt::Display for StorePathHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&Nix32::encode(&self.0))
    }
}

/// The name part of a store path, with Nix's rules for its characters and length.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorePathName(String);

impl StorePathName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for StorePathName {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let reject = |reason: String| Err(Error::new("store path name", input, reason));
        if input.is_empty() {
            return reject("the name is empty".into());
        }
        if input.len() > MAX_NAME_LEN {
            return reject(format!(
                "the name is {} characters long, the limit is {MAX_NAME_LEN}",
                input.len()
            ));
        }
        if let Some(c) = input.chars().find(|&c| !is_name_char(c)) {
            return reject(format!("character {c:?} is not allowed"));
        }
        if starts_with_dot_segment(input) {
            return reject("the name must not be `.` or `..`, or start with `.-` or `..-`".into());
        }
        Ok(Self(input.to_owned()))
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "+-._?=".contains(c)
}

/// Nix rejects `.` and `..` and what looks like them followed by a dash.
fn starts_with_dot_segment(name: &str) -> bool {
    matches!(name, "." | "..") || name.starts_with(".-") || name.starts_with("..-")
}

impl fmt::Display for StorePathName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A path `/nix/store/<hash>-<name>`.
///
/// Parsing accepts the full path and the basename `<hash>-<name>`. `Display`
/// writes the full path, [`StorePath::basename`] the basename.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorePath {
    hash: StorePathHash,
    name: StorePathName,
}

impl StorePath {
    pub const fn new(hash: StorePathHash, name: StorePathName) -> Self {
        Self { hash, name }
    }

    pub const fn hash(&self) -> &StorePathHash {
        &self.hash
    }

    pub const fn name(&self) -> &StorePathName {
        &self.name
    }

    /// `<hash>-<name>`, as narinfo writes references and the deriver.
    pub fn basename(&self) -> String {
        format!("{}-{}", self.hash, self.name)
    }
}

impl FromStr for StorePath {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let fail = |reason: String| Error::new("store path", input, reason);
        let basename = match input.strip_prefix(STORE_DIR) {
            Some(rest) => rest
                .strip_prefix('/')
                .ok_or_else(|| fail(format!("expected `{STORE_DIR}/<hash>-<name>`")))?,
            None if input.contains('/') => {
                return Err(fail(format!("the store directory is not {STORE_DIR}")));
            }
            None => input,
        };
        let (hash, name) = basename
            .split_at_checked(HASH_CHARS)
            .ok_or_else(|| fail("the hash part is too short".into()))?;
        let name = name
            .strip_prefix('-')
            .ok_or_else(|| fail("the hash is not followed by `-`".into()))?;
        let hash = hash.parse().map_err(|e: Error| fail(e.reason().into()))?;
        let name = name.parse().map_err(|e: Error| fail(e.reason().into()))?;
        Ok(Self { hash, name })
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{STORE_DIR}/{}-{}", self.hash, self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g";

    #[test]
    fn parses_the_full_path_and_the_basename_of_a_store_path() {
        let full = format!("/nix/store/{HASH}-gh-2.106.0");
        let basename = format!("{HASH}-gh-2.106.0");
        let from_full: StorePath = full.parse().unwrap();
        let from_basename: StorePath = basename.parse().unwrap();
        assert_eq!(from_full, from_basename);
        assert_eq!(from_full.to_string(), full);
        assert_eq!(from_full.basename(), basename);
        assert_eq!(from_full.name().as_str(), "gh-2.106.0");
        assert_eq!(from_full.hash().to_string(), HASH);
    }

    #[test]
    fn validates_store_paths() {
        let long_name = "a".repeat(MAX_NAME_LEN + 1);
        let longest_name = "a".repeat(MAX_NAME_LEN);
        let cases: Vec<(&str, String, bool)> = vec![
            ("valid", format!("/nix/store/{HASH}-gh-2.106.0"), true),
            ("all name characters", format!("{HASH}-aZ09+-._?="), true),
            ("longest name", format!("{HASH}-{longest_name}"), true),
            ("dot in the middle", format!("{HASH}-a.b"), true),
            ("leading dot with a name", format!("{HASH}-.hidden"), true),
            ("bad character", format!("{HASH}-a b"), false),
            ("slash in the name", format!("{HASH}-a/b"), false),
            ("only a dot", format!("{HASH}-."), false),
            ("two dots", format!("{HASH}-.."), false),
            ("dot dash", format!("{HASH}-.-x"), false),
            ("name too long", format!("{HASH}-{long_name}"), false),
            ("empty name", format!("{HASH}-"), false),
            ("missing dash", format!("{HASH}x"), false),
            (
                "hash too short",
                "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0-gh".into(),
                false,
            ),
            (
                "bad hash character",
                "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0e-gh".into(),
                false,
            ),
            ("wrong store dir", format!("/other/store/{HASH}-gh"), false),
            (
                "store dir prefix only",
                format!("/nix/storex/{HASH}-gh"),
                false,
            ),
            ("empty", String::new(), false),
        ];
        for (name, input, valid) in cases {
            let result = input.parse::<StorePath>();
            assert_eq!(result.is_ok(), valid, "{name}: {input:?} gave {result:?}");
            if let Err(err) = result {
                assert!(
                    err.to_string().contains(&format!("{input:?}")),
                    "{name}: {err}"
                );
            }
        }
    }
}
