use std::net::SocketAddr;

use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "metrics")]
pub struct Metrics {
    #[arg(help = "Serve Prometheus metrics")]
    pub enabled: bool,

    #[arg(help = "Separate listen address of the metrics; unset, the main port serves them")]
    pub address: Option<SocketAddr>,
}
