use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

use crate::Error;

/// The `NarSize` of a narinfo: bytes of the uncompressed NAR. A NAR is never empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NarSize(NonZeroU64);

impl NarSize {
    pub const fn new(bytes: u64) -> Option<Self> {
        match NonZeroU64::new(bytes) {
            Some(size) => Some(Self(size)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl FromStr for NarSize {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let bytes: u64 = input
            .parse()
            .map_err(|e| Error::new("NarSize", input, format!("{e}")))?;
        Self::new(bytes).ok_or_else(|| Error::new("NarSize", input, "a NAR is never empty"))
    }
}

impl fmt::Display for NarSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The `FileSize` of a narinfo: bytes of the file as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileSize(u64);

impl FileSize {
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl FromStr for FileSize {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        input
            .parse()
            .map(Self)
            .map_err(|e| Error::new("FileSize", input, format!("{e}")))
    }
}

impl fmt::Display for FileSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
