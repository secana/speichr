use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use speichr_protocol::Priority;

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "cache")]
pub struct Cache {
    #[arg(help = "Priority in /nix-cache-info; Nix asks caches with a lower value first")]
    pub priority: Priority,
    #[arg(help = "Refuse narinfo, NAR and /metrics on the main port without a valid read token")]
    pub require_read_token: bool,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            priority: Priority::new(40),
            require_read_token: false,
        }
    }
}
