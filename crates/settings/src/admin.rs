use provcfg::{ClapArgs, Configurable, Secret};
use serde::{Deserialize, Serialize};

/// How the CLI reaches the admin API of the running server (`speichr device`).
#[derive(Debug, Default, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "admin")]
pub struct Admin {
    #[arg(
        help = "URL of the running server for `speichr device`; defaults to auth.public_url, else http://127.0.0.1:<local.port>"
    )]
    pub server_url: Option<String>,

    // Secrets have no flag: a command line is visible to other users
    #[configurable(secret)]
    #[arg(skip)]
    pub token: Option<Secret>,
}
