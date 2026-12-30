use std::path::Path;

use provcfg::sources::EnvSource;
use provcfg::{ClapArgs, Config, Configurable};
use serde::{Deserialize, Serialize};

use crate::admin::{Admin, AdminArgs, AdminPartial, AdminProv};
use crate::auth::{Auth, AuthArgs, AuthPartial, AuthProv};
use crate::budget::{Budget, BudgetArgs, BudgetPartial, BudgetProv};
use crate::cache::{Cache, CacheArgs, CachePartial, CacheProv};
use crate::gc::{Gc, GcArgs, GcPartial, GcProv};
use crate::local::{Local, LocalArgs, LocalPartial, LocalProv};
use crate::log::{Log, LogArgs, LogPartial, LogProv};
use crate::metrics::{Metrics, MetricsArgs, MetricsPartial, MetricsProv};
use crate::postgresql::{Postgresql, PostgresqlArgs, PostgresqlPartial, PostgresqlProv};
use crate::s3::{S3, S3Args, S3Partial, S3Prov};
use crate::signing::{Signing, SigningArgs, SigningPartial, SigningProv};
use crate::upload::{Upload, UploadArgs, UploadPartial, UploadProv};
use crate::upstream::{Upstream, UpstreamArgs, UpstreamPartial, UpstreamProv};

const ENV_PREFIX: &str = "SPEICHR";

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("cannot read the configuration file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("cannot render the setting `{key}`: {source}")]
    Render {
        key: String,
        source: toml::ser::Error,
    },
    #[error(transparent)]
    Provcfg(#[from] provcfg::Error),
}

/// The configuration values. Where each value comes from is in the companion
/// [`SettingsProv`], which [`build_prov`] builds.
#[derive(Debug, Default, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
pub struct Settings {
    #[configurable(nested)]
    pub local: Local,
    #[configurable(nested)]
    pub log: Log,
    #[configurable(nested)]
    pub cache: Cache,
    #[configurable(nested)]
    pub signing: Signing,
    #[configurable(nested)]
    pub upstream: Upstream,
    #[configurable(nested)]
    pub upload: Upload,
    #[configurable(nested)]
    pub budget: Budget,
    #[configurable(nested)]
    pub gc: Gc,
    #[configurable(nested)]
    pub s3: S3,
    #[configurable(nested)]
    pub postgresql: Postgresql,
    #[configurable(nested)]
    pub metrics: Metrics,
    #[configurable(nested)]
    pub auth: Auth,
    #[configurable(nested)]
    pub admin: Admin,
}

/// Layers the sources, later ones override earlier ones: built-in defaults,
/// the TOML file, `SPEICHR_*` environment variables, CLI flags. A key that is
/// not a setting fails, so a typo does not silently keep the default.
pub fn build_prov(
    config_file: Option<&Path>,
    cli: Option<SettingsPartial>,
) -> Result<SettingsProv, SettingsError> {
    let mut config = Config::new().deny_unknown_keys();
    if let Some(path) = config_file {
        let content = std::fs::read_to_string(path).map_err(|source| SettingsError::Read {
            path: path.display().to_string(),
            source,
        })?;
        config = config.add_toml_str(path.display().to_string(), content);
    }
    config = config.add_source(EnvSource::new("env", ENV_PREFIX).without_vars(is_no_setting));
    if let Some(partial) = cli {
        config = config.add_cli(partial);
    }
    Ok(config.build::<SettingsProv>()?)
}

/// Whether a variable, given without the prefix, is no setting: the path of the
/// config file, a build-time value of packages, or a variable of
/// `speichr-agent`, which can run on the same machine.
fn is_no_setting(name: &str) -> bool {
    name == "CONFIG_FILE" || name.starts_with("COMPTIME__") || name.starts_with("AGENT_")
}
