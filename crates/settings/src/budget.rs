use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use crate::types::{ByteSize, Days, Percent, Seconds};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "budget")]
pub struct Budget {
    #[arg(
        help = "Most bytes the NAR files of upstream copies may use; the least recently used are evicted when they pass start_percent of it. A plain number of bytes, at least 1"
    )]
    pub upstream_max_bytes: ByteSize,

    #[arg(
        help = "Most bytes the NAR files of own builds may use; the roots pushed longest ago go, with what only they need, when they pass start_percent of it. A plain number of bytes, at least 1"
    )]
    pub own_max_bytes: ByteSize,

    #[arg(help = "Share of a limit, in percent, above which the check starts deleting")]
    pub start_percent: Percent,

    #[arg(
        help = "Share of a limit, in percent, down to which the check deletes; at most start_percent"
    )]
    pub target_percent: Percent,

    #[arg(
        help = "How often the sizes of the upstream copies and the own builds are checked, in seconds"
    )]
    pub check_interval_seconds: Seconds,

    #[arg(help = "How often the access times are written to the database, in seconds")]
    pub access_flush_seconds: Seconds,

    #[arg(
        help = "Days after which an upstream narinfo without a stored NAR that nobody asked for is deleted"
    )]
    pub narinfo_retention_days: Days,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            upstream_max_bytes: ByteSize(20 * 1024 * 1024 * 1024),
            own_max_bytes: ByteSize(20 * 1024 * 1024 * 1024),
            start_percent: Percent(90),
            target_percent: Percent(80),
            check_interval_seconds: Seconds(60),
            access_flush_seconds: Seconds(60),
            narinfo_retention_days: Days(90),
        }
    }
}
