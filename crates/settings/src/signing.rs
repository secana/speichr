use std::path::PathBuf;

use provcfg::{ClapArgs, Configurable};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "signing")]
pub struct Signing {
    #[arg(
        help = "File with the secret signing key, as `nix key generate-secret` writes it; unset means `signing.key` in the data directory"
    )]
    pub key_file: Option<PathBuf>,

    #[arg(help = "Name of the key that is generated when the key file does not exist")]
    pub key_name: String,
}

impl Default for Signing {
    fn default() -> Self {
        Self {
            key_file: None,
            key_name: "speichr-1".to_string(),
        }
    }
}
