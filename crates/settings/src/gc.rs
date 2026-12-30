use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use crate::types::{Days, Hours};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "gc")]
pub struct Gc {
    #[arg(help = "Run the garbage collection of own builds on a schedule inside the server")]
    pub enabled: bool,

    #[arg(
        help = "Days after the last push of a root path before it, and the paths only it needs, are deleted"
    )]
    pub retention_days: Days,

    #[arg(
        help = "Hours that a new or just checked own path is kept, and that an unfinished upload may take before its leftovers are deleted"
    )]
    pub grace_hours: Hours,

    #[arg(help = "Hours between two collections; the first one runs one interval after the start")]
    pub interval_hours: Hours,
}

impl Default for Gc {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: Days(30),
            grace_hours: Hours(6),
            interval_hours: Hours(24),
        }
    }
}
