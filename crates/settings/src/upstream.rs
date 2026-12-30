use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use crate::types::{RequestLimit, Seconds};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "upstream")]
pub struct Upstream {
    #[configurable(env_list)]
    #[arg(
        value_delimiter = ',',
        help = "Base URLs of the upstream caches, asked in this order for a path speichr does not have; empty disables pull-through"
    )]
    pub urls: Vec<String>,

    #[configurable(env_list)]
    #[arg(
        value_delimiter = ',',
        help = "Public keys (`<name>:<base64>`) whose signature makes an upstream narinfo acceptable"
    )]
    pub public_keys: Vec<String>,

    #[arg(help = "Timeout to connect to an upstream, in seconds")]
    pub connect_timeout_seconds: Seconds,

    // The limit of one wait, not of a whole transfer: a download of any size may last as long as
    // data keeps arriving within this time.
    #[arg(help = "Longest wait for an upstream to answer or to send the next data, in seconds")]
    pub read_timeout_seconds: Seconds,

    #[arg(
        help = "Most narinfo requests, and separately most NAR downloads, to the upstreams at the same time"
    )]
    pub max_concurrent_requests: RequestLimit,

    #[arg(help = "How long an upstream answer `not found` is remembered, in seconds")]
    pub negative_ttl_seconds: Seconds,
}

impl Default for Upstream {
    fn default() -> Self {
        Self {
            urls: vec!["https://cache.nixos.org".to_string()],
            public_keys: vec![
                "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=".to_string(),
            ],
            connect_timeout_seconds: Seconds(5),
            read_timeout_seconds: Seconds(60),
            max_concurrent_requests: RequestLimit(32),
            negative_ttl_seconds: Seconds(300),
        }
    }
}
