use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

use crate::compile_time_config;
use crate::types::Port;

const DEFAULT_DATA_DIR: &str = "./data";

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "local")]
pub struct Local {
    #[arg(help = "Directory for the database, the stored objects and the signing key")]
    pub data_dir: PathBuf,

    #[arg(help = "IP address to listen on")]
    pub address: IpAddr,

    #[arg(short = 'p', help = "Port to listen on")]
    pub port: Port,
}

impl Default for Local {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from(
                compile_time_config::SPEICHR_COMPTIME__DATA_DIR.unwrap_or(DEFAULT_DATA_DIR),
            ),
            address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: Port(8080),
        }
    }
}
