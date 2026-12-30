use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{Error, STORE_DIR};

/// The body of `/nix-cache-info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NixCacheInfo {
    pub want_mass_query: bool,
    pub priority: Priority,
}

/// The `Priority` of a cache: lower values are asked first, cache.nixos.org uses 40.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Priority(u32);

impl Priority {
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

impl FromStr for Priority {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        input
            .parse()
            .map(Self)
            .map_err(|e| Error::new("priority", input, e.to_string()))
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for NixCacheInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "StoreDir: {STORE_DIR}")?;
        writeln!(f, "WantMassQuery: {}", u8::from(self.want_mass_query))?;
        writeln!(f, "Priority: {}", self.priority)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_the_lines_nix_reads() {
        let info = NixCacheInfo {
            want_mass_query: true,
            priority: Priority::new(30),
        };
        assert_eq!(
            info.to_string(),
            "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 30\n"
        );
    }
}
