use provcfg::{ClapArgs, Configurable, Secret};
use serde::{Deserialize, Serialize};

use crate::types::Port;

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "postgresql")]
pub struct Postgresql {
    #[arg(help = "Use PostgreSQL instead of SQLite")]
    pub enabled: bool,

    #[arg(help = "Host name or address of the database server")]
    pub address: String,

    #[arg(help = "Port of the database server")]
    pub port: Port,

    #[arg(help = "Database name")]
    pub db: String,

    #[arg(help = "User of the database")]
    pub user: String,

    // Secrets have no flag: a command line is visible to other users
    #[configurable(secret)]
    #[arg(skip)]
    pub pwd: Option<Secret>,
}

impl Default for Postgresql {
    fn default() -> Self {
        Self {
            enabled: false,
            address: "localhost".to_string(),
            port: Port(5432),
            db: "speichr".to_string(),
            user: "speichr".to_string(),
            pwd: None,
        }
    }
}
