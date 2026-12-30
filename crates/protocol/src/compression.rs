use std::fmt;
use std::str::FromStr;

use crate::Error;

/// The `Compression` field of a narinfo, spelled as Nix writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compression {
    None,
    Xz,
    Zstd,
    Bzip2,
    Br,
}

impl Compression {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
            Self::Bzip2 => "bzip2",
            Self::Br => "br",
        }
    }
}

impl FromStr for Compression {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        match input {
            "none" => Ok(Self::None),
            "xz" => Ok(Self::Xz),
            "zstd" => Ok(Self::Zstd),
            "bzip2" => Ok(Self::Bzip2),
            "br" => Ok(Self::Br),
            _ => Err(Error::new(
                "compression",
                input,
                "expected none, xz, zstd, bzip2 or br",
            )),
        }
    }
}

impl fmt::Display for Compression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
