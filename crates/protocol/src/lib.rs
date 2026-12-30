//! The formats of the Nix binary cache protocol: Nix base32, hashes, store
//! paths, narinfo, `nix-cache-info`, keys and signatures.
//!
//! The crate does no I/O. With the feature `test-support` it also writes NAR
//! files, for tests that need a seeded store path.

mod cache_info;
mod compression;
mod encoding;
mod error;
mod hash;
mod keys;
#[cfg(any(test, feature = "test-support"))]
pub mod nar;
mod narinfo;
mod nix32;
mod serde_impls;
mod sizes;
mod store_path;

pub use cache_info::{NixCacheInfo, Priority};
pub use compression::Compression;
pub use error::Error;
pub use hash::{FileHash, FileRole, NarHash, NarRole, RoleHash, Sha256Hash};
pub use keys::{PublicKey, SecretKey, Signature};
pub use narinfo::{ContentAddress, NarInfo};
pub use nix32::Nix32;
pub use sizes::{FileSize, NarSize};
pub use store_path::{STORE_DIR, StorePath, StorePathHash, StorePathName};
