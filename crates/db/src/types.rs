use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use speichr_protocol::{StorePath, StorePathHash};

const HASH_LEN: usize = 32;
/// `sha256:` hashes are 52 Nix base32 characters.
const SHA256_NIX32_LEN: usize = 52;
const NIX_BASE32: &str = "0123456789abcdfghijklmnpqrsvwxyz";

fn is_nix_base32(s: &str) -> bool {
    s.chars().all(|c| NIX_BASE32.contains(c))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a store path hash: 32 characters of Nix base32 are expected")]
pub struct InvalidStoreHash(String);

/// The 32 character hash part of a store path, in Nix base32.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StoreHash(String);

impl StoreHash {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&StorePath> for StoreHash {
    fn from(path: &StorePath) -> Self {
        Self::from(*path.hash())
    }
}

impl From<StorePathHash> for StoreHash {
    fn from(hash: StorePathHash) -> Self {
        Self(hash.to_string())
    }
}

impl FromStr for StoreHash {
    type Err = InvalidStoreHash;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == HASH_LEN && is_nix_base32(s) {
            Ok(Self(s.to_string()))
        } else {
            Err(InvalidStoreHash(s.to_string()))
        }
    }
}

impl fmt::Display for StoreHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a path comes from: built by a machine that pushes to this cache, or
/// copied from an upstream cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    Own,
    Upstream,
}

impl Origin {
    pub const ALL: [Self; 2] = [Self::Own, Self::Upstream];

    /// The name in the database, the metrics and the UI API.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Upstream => "upstream",
        }
    }

    /// The origin named `s`, `None` for an unknown name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "own" => Some(Self::Own),
            "upstream" => Some(Self::Upstream),
            _ => None,
        }
    }
}

/// A store path with the narinfo fields the cache serves. `nar_hash` is
/// `sha256:<nix base32>`; so is `file_hash` if set. Hashes, sizes and keys are
/// plain values here, checked by `insert_path`. References are store paths: the narinfo
/// prints their names, and the referenced path need not be stored. Timestamps
/// are stored with microsecond precision (PostgreSQL's), so a read returns them
/// truncated to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePathRecord {
    pub hash: StoreHash,
    pub name: String,
    pub origin: Origin,
    pub nar_hash: String,
    pub nar_size: i64,
    pub compression: String,
    pub file_hash: Option<String>,
    pub file_size: Option<i64>,
    pub deriver: Option<String>,
    pub ca: Option<String>,
    pub signatures: Vec<String>,
    /// Set once the NAR is stored; an upstream path starts without it.
    pub object_key: Option<String>,
    /// Where an upstream NAR is fetched from.
    pub upstream_url: Option<String>,
    pub references: Vec<StorePath>,
    pub created_at: DateTime<Utc>,
    pub last_access_at: DateTime<Utc>,
}

/// Where the NAR of a path lies: how it is compressed and its key in the storage, unset
/// while the object is not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub origin: Origin,
    pub compression: String,
    pub object_key: Option<String>,
}

/// A write to the storage that is not committed yet: the object it creates and the path it is
/// for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingObject {
    pub object_key: String,
    pub hash: StoreHash,
    pub created_at: DateTime<Utc>,
}

/// An upstream copy that can be evicted: its object and the bytes it frees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionCandidate {
    pub hash: StoreHash,
    pub object_key: String,
    pub file_size: i64,
}

/// The bytes of the stored objects (`file_size` of the paths with an object
/// key) per origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoredBytes {
    pub own: i64,
    pub upstream: i64,
}

/// The number of the stored paths (with an object key) per origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoredPaths {
    pub own: i64,
    pub upstream: i64,
}

/// What the database stores, per origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoredTotals {
    pub bytes: StoredBytes,
    pub paths: StoredPaths,
}

/// Why `insert_path` refuses a record. Text fields with a line break are named
/// by their field only; hash values are printed escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRecord {
    #[error("{field} {value:?} is not `sha256:` followed by 52 characters of Nix base32")]
    Sha256 { field: &'static str, value: String },
    #[error("{field} {value} is negative")]
    NegativeSize { field: &'static str, value: i64 },
    #[error("{field} {value} does not fit the database")]
    SizeTooLarge { field: &'static str, value: u64 },
    #[error("{field} contains a line break")]
    LineBreak { field: &'static str },
    #[error("a signature is empty")]
    EmptySignature,
}

impl StorePathRecord {
    /// Refuses malformed hashes, negative sizes, empty signatures and text that
    /// cannot be written on one narinfo line.
    pub(crate) fn check(&self) -> Result<(), InvalidRecord> {
        check_sha256("nar_hash", &self.nar_hash)?;
        if let Some(file_hash) = &self.file_hash {
            check_sha256("file_hash", file_hash)?;
        }
        check_size("nar_size", self.nar_size)?;
        if let Some(file_size) = self.file_size {
            check_size("file_size", file_size)?;
        }
        check_single_line("name", &self.name)?;
        check_single_line("compression", &self.compression)?;
        check_optional_single_line("deriver", self.deriver.as_deref())?;
        check_optional_single_line("ca", self.ca.as_deref())?;
        check_optional_single_line("object_key", self.object_key.as_deref())?;
        check_optional_single_line("upstream_url", self.upstream_url.as_deref())?;
        // Signatures are stored one per line
        for signature in &self.signatures {
            if signature.is_empty() {
                return Err(InvalidRecord::EmptySignature);
            }
            check_single_line("signatures", signature)?;
        }
        Ok(())
    }
}

fn check_sha256(field: &'static str, value: &str) -> Result<(), InvalidRecord> {
    let valid = value
        .strip_prefix("sha256:")
        .is_some_and(|nix32| nix32.len() == SHA256_NIX32_LEN && is_nix_base32(nix32));
    if valid {
        Ok(())
    } else {
        Err(InvalidRecord::Sha256 {
            field,
            value: value.to_string(),
        })
    }
}

fn check_size(field: &'static str, value: i64) -> Result<(), InvalidRecord> {
    if value < 0 {
        return Err(InvalidRecord::NegativeSize { field, value });
    }
    Ok(())
}

fn check_single_line(field: &'static str, value: &str) -> Result<(), InvalidRecord> {
    if value.contains(['\n', '\r']) {
        return Err(InvalidRecord::LineBreak { field });
    }
    Ok(())
}

fn check_optional_single_line(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), InvalidRecord> {
    value.map_or(Ok(()), |value| check_single_line(field, value))
}

/// Lowercase hex of the bytes.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, b| {
            // Writing to a String cannot fail
            let _ = write!(hex, "{b:02x}");
            hex
        })
}
