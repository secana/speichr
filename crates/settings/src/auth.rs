use provcfg::{ClapArgs, Configurable, Secret};
use serde::{Deserialize, Serialize};

use crate::types::Hours;

/// The login of the web UI with an OIDC provider. Without one an admin token logs in, and
/// `dev_user` on a loopback address needs no login.
#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "auth")]
pub struct Auth {
    #[arg(help = "Log in to the web UI with an OIDC provider instead of an admin token")]
    pub enabled: bool,

    #[arg(
        help = "URL of the server in the browser, e.g. https://cache.example.org: redirect URI of the login, secure cookies and the origin of changing requests"
    )]
    pub public_url: Option<String>,

    #[arg(
        help = "Issuer of the OIDC provider, e.g. https://auth.example.org/application/o/speichr/"
    )]
    pub issuer: Option<String>,

    #[arg(help = "Client id at the OIDC provider")]
    pub client_id: Option<String>,

    // Secrets have no flag: a command line is visible to other users
    #[configurable(secret)]
    #[arg(skip)]
    pub client_secret: Option<Secret>,

    #[configurable(env_list)]
    #[arg(
        value_delimiter = ',',
        help = "User names of the provider that become admin at their login while there is no admin"
    )]
    pub admins: Vec<String>,

    #[arg(help = "Hours a login lasts, 1 to 720")]
    pub session_hours: Hours,

    #[arg(
        help = "Every UI request without a session is this admin; for development only, refused unless the server listens on a loopback address"
    )]
    pub dev_user: Option<String>,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            enabled: false,
            public_url: None,
            issuer: None,
            client_id: None,
            client_secret: None,
            admins: Vec::new(),
            session_hours: Hours(24),
            dev_user: None,
        }
    }
}
