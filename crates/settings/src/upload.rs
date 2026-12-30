use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use crate::types::{ByteSize, PathCount, Seconds, ZstdLevel};

/// The 8 GiB that a single NAR may have by default.
const DEFAULT_MAX_NAR_SIZE: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "upload")]
pub struct Upload {
    #[arg(help = "Largest NAR an upload may have, in bytes; a larger upload is rejected")]
    pub max_nar_size: ByteSize,

    #[arg(help = "zstd compression level of uploaded NARs, 1 to 19")]
    pub zstd_level: ZstdLevel,

    #[arg(help = "Most store paths one request to uploads/missing or pushes may carry")]
    pub max_batch_paths: PathCount,

    #[arg(help = "Longest wait for the next data of an upload before it is ended, in seconds")]
    pub idle_timeout_seconds: Seconds,
}

impl Default for Upload {
    fn default() -> Self {
        Self {
            max_nar_size: ByteSize(DEFAULT_MAX_NAR_SIZE),
            zstd_level: ZstdLevel(3),
            max_batch_paths: PathCount(1000),
            idle_timeout_seconds: Seconds(120),
        }
    }
}
