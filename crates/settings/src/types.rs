use std::fmt;
use std::num::ParseIntError;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

macro_rules! numeric_newtype {
    ($(#[$meta:meta])* $name:ident($inner:ty)) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(transparent)]
        pub struct $name(pub $inner);

        impl FromStr for $name {
            type Err = ParseIntError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.parse().map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

numeric_newtype!(
    /// A TCP port.
    Port(u16)
);
numeric_newtype!(
    /// A duration in whole seconds.
    Seconds(u64)
);
numeric_newtype!(
    /// A duration in whole hours.
    Hours(u64)
);
numeric_newtype!(
    /// A duration in whole days.
    Days(u64)
);
numeric_newtype!(
    /// A size in bytes, written as a plain integer.
    ByteSize(u64)
);
numeric_newtype!(
    /// A share of a limit in whole percent.
    Percent(u8)
);
numeric_newtype!(
    /// A number of requests that may run at the same time.
    RequestLimit(u32)
);
numeric_newtype!(
    /// A number of store paths.
    PathCount(u32)
);
numeric_newtype!(
    /// A zstd compression level.
    ZstdLevel(u8)
);
