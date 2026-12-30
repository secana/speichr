//! The settings of the agent: defaults, one TOML file, `SPEICHR_AGENT_*` variables and flags, in
//! this order. They live in this crate and not in `speichr-settings` because the agent has a
//! file and a prefix of its own and no section structure; the value types come from the server's
//! settings crate.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use provcfg::sources::EnvSource;
use provcfg::{Category, ClapArgs, Config, Configurable, Provenance, erased_serde};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use speichr_settings::{PathCount, RequestLimit, Seconds};
use url::Host;

const ENV_PREFIX: &str = "SPEICHR_AGENT";
/// The variable that names the settings file; it is not a setting.
const CONFIG_FILE_VARIABLE: &str = "SPEICHR_AGENT_CONFIG_FILE";
/// The most paths per request the server accepts with its default `upload.max_batch_paths`.
const MAX_BATCH_SIZE: u32 = 1000;
/// The settings file that packages compile in; used when neither `-c` nor the variable names one.
const BUILD_TIME_CONFIG_FILE: Option<&str> = option_env!("SPEICHR_AGENT_COMPTIME__CONFIG_FILE");

/// Where the path of the settings file came from.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ConfigOrigin {
    Flag,
    Variable,
    /// Compiled in: a missing file is not an error, the agent runs on its defaults.
    BuildTime,
}

/// The settings file and how it was chosen.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ConfigFile {
    pub path: PathBuf,
    pub origin: ConfigOrigin,
}

impl ConfigFile {
    /// The flag, else `SPEICHR_AGENT_CONFIG_FILE`, else the file compiled in.
    pub fn choose(flag: Option<&Path>) -> Option<Self> {
        let named = |path: PathBuf, origin| Self { path, origin };
        flag.map(|path| named(path.to_path_buf(), ConfigOrigin::Flag))
            .or_else(|| {
                std::env::var_os(CONFIG_FILE_VARIABLE)
                    .map(|path| named(PathBuf::from(path), ConfigOrigin::Variable))
            })
            .or_else(|| {
                BUILD_TIME_CONFIG_FILE
                    .map(|path| named(PathBuf::from(path), ConfigOrigin::BuildTime))
            })
    }
}

impl std::fmt::Display for ConfigFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let origin = match self.origin {
            ConfigOrigin::Flag => "-c/--config",
            ConfigOrigin::Variable => CONFIG_FILE_VARIABLE,
            ConfigOrigin::BuildTime => "built-in default",
        };
        write!(f, "{} ({origin})", self.path.display())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("cannot read the configuration file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("the setting `{name}` is required for this command")]
    Missing { name: &'static str },
    #[error("the setting `{name}` is invalid: {problem}")]
    Invalid { name: &'static str, problem: String },
    #[error("cannot render the setting `{key}`: {source}")]
    Render {
        key: String,
        source: toml::ser::Error,
    },
    #[error(transparent)]
    Provcfg(#[from] provcfg::Error),
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
pub struct AgentSettings {
    #[arg(help = "URL of the speichr server, for example https://cache.example.org")]
    pub server_url: Option<String>,

    #[arg(help = "File with the device token (see `speichr device add`)")]
    pub token_file: Option<PathBuf>,

    #[arg(help = "Unix socket of the daemon, which the hook and the commands connect to")]
    pub socket_path: PathBuf,

    #[arg(help = "Directory of the queue database")]
    pub state_dir: PathBuf,

    #[arg(help = "Directory for the GC roots of the queued paths")]
    pub gcroots_dir: PathBuf,

    #[arg(help = "Most NARs that are uploaded at the same time")]
    pub parallelism: RequestLimit,

    #[arg(help = "Most store paths per request to the server, 1 to 1000")]
    pub batch_size: PathCount,

    #[arg(help = "Wait after the first failed attempt, in seconds; it doubles per attempt")]
    pub backoff_initial_seconds: Seconds,

    #[arg(help = "Longest wait between two attempts, in seconds")]
    pub backoff_max_seconds: Seconds,

    #[arg(help = "Timeout of a request that is not an upload, in seconds")]
    pub request_timeout_seconds: Seconds,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            server_url: None,
            token_file: None,
            socket_path: PathBuf::from(if cfg!(target_os = "linux") {
                "/run/speichr-agent/agent.sock"
            } else {
                "/var/run/speichr-agent.sock"
            }),
            state_dir: PathBuf::from("/var/lib/speichr-agent"),
            gcroots_dir: PathBuf::from("/nix/var/nix/gcroots/speichr-agent"),
            parallelism: RequestLimit(4),
            batch_size: PathCount(500),
            backoff_initial_seconds: Seconds(5),
            backoff_max_seconds: Seconds(600),
            request_timeout_seconds: Seconds(60),
        }
    }
}

impl AgentSettings {
    /// The server URL, which `daemon` and `status` need. Fails naming the setting.
    pub fn server_url(&self) -> Result<Url, SettingsError> {
        let text = self
            .server_url
            .as_deref()
            .ok_or(SettingsError::Missing { name: "server_url" })?;
        let invalid = |problem: String| SettingsError::Invalid {
            name: "server_url",
            problem,
        };
        let url = Url::parse(text).map_err(|e| invalid(format!("`{text}`: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
            return Err(invalid(format!("`{text}` is not an http or https URL")));
        }
        if url.scheme() == "http" && !is_loopback(&url) {
            return Err(invalid(format!(
                "`{text}` would send the device token unencrypted; use https (http is for a loopback host)"
            )));
        }
        Ok(url)
    }

    /// The token file, which `daemon` and `status` need.
    pub fn token_file(&self) -> Result<&Path, SettingsError> {
        self.token_file
            .as_deref()
            .ok_or(SettingsError::Missing { name: "token_file" })
    }

    pub const fn request_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_seconds.0)
    }

    /// Fails on the first value that cannot work, naming the setting.
    pub fn validate(&self) -> Result<(), SettingsError> {
        let invalid = |name: &'static str, problem: &str| SettingsError::Invalid {
            name,
            problem: problem.to_string(),
        };
        if self.parallelism.0 == 0 {
            return Err(invalid("parallelism", "must be at least 1"));
        }
        if !(1..=MAX_BATCH_SIZE).contains(&self.batch_size.0) {
            return Err(invalid(
                "batch_size",
                &format!(
                    "{} is outside 1 to {MAX_BATCH_SIZE}, the server's default limit",
                    self.batch_size
                ),
            ));
        }
        if self.backoff_initial_seconds.0 == 0 {
            return Err(invalid("backoff_initial_seconds", "must be at least 1"));
        }
        if self.backoff_max_seconds.0 < self.backoff_initial_seconds.0 {
            return Err(invalid(
                "backoff_max_seconds",
                &format!(
                    "{} is below backoff_initial_seconds ({})",
                    self.backoff_max_seconds, self.backoff_initial_seconds
                ),
            ));
        }
        if self.request_timeout_seconds.0 == 0 {
            return Err(invalid("request_timeout_seconds", "must be at least 1"));
        }
        Ok(())
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// Layers the sources, later ones override earlier ones: the defaults, the TOML file,
/// `SPEICHR_AGENT_*` variables and the flags. Unknown keys fail, naming the key and its source.
/// A missing file fails, except the one compiled in.
pub fn load(
    config_file: Option<ConfigFile>,
    cli: Option<AgentSettingsPartial>,
) -> Result<Loaded, SettingsError> {
    let mut config = Config::new().deny_unknown_keys();
    let settings_file = match config_file {
        None => SettingsFile::None,
        Some(file) => match read_config_file(&file)? {
            Some(content) => {
                config = config.add_toml_str(file.path.display().to_string(), content);
                SettingsFile::Read(file)
            }
            None => SettingsFile::Missing(file),
        },
    };
    config = config.add_source(EnvSource::new("env", ENV_PREFIX).without_vars(is_no_setting));
    if let Some(partial) = cli {
        config = config.add_cli(partial);
    }
    Ok(Loaded {
        prov: config.build::<AgentSettingsProv>()?,
        file: settings_file,
    })
}

/// Whether a variable, given without the prefix, is no setting: the path of the settings file or a
/// build-time value.
fn is_no_setting(name: &str) -> bool {
    name == "CONFIG_FILE" || name.starts_with("COMPTIME__")
}

/// The layered settings and what became of the settings file.
pub struct Loaded {
    pub prov: AgentSettingsProv,
    pub file: SettingsFile,
}

/// The settings file of a run.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum SettingsFile {
    /// No file was chosen
    None,
    Read(ConfigFile),
    /// The built-in default does not exist
    Missing(ConfigFile),
}

fn read_config_file(file: &ConfigFile) -> Result<Option<String>, SettingsError> {
    match std::fs::read_to_string(&file.path) {
        Ok(content) => Ok(Some(content)),
        Err(source)
            if source.kind() == std::io::ErrorKind::NotFound
                && file.origin == ConfigOrigin::BuildTime =>
        {
            Ok(None)
        }
        Err(source) => Err(SettingsError::Read {
            path: file.path.display().to_string(),
            source,
        }),
    }
}

/// Every value as TOML with the source that set it, as `speichr-agent config show` prints it.
/// Unset optional values are left out.
pub fn render(prov: &AgentSettingsProv) -> Result<String, SettingsError> {
    let mut out = String::new();
    let mut failure = None;
    prov.walk_leaves("", &mut |key, value, category, _| {
        if failure.is_some() {
            return;
        }
        match shown_value(value) {
            Ok(Some(shown)) => {
                let _ = writeln!(out, "{key} = {shown} # source: {}", source_label(category));
            }
            Ok(None) => {}
            Err(source) => {
                failure = Some(SettingsError::Render {
                    key: key.to_string(),
                    source,
                });
            }
        }
    });
    failure.map_or(Ok(out), Err)
}

fn shown_value(value: &dyn erased_serde::Serialize) -> Result<Option<String>, toml::ser::Error> {
    #[derive(Serialize)]
    struct Leaf<'a> {
        value: Erased<'a>,
    }

    struct Erased<'a>(&'a dyn erased_serde::Serialize);

    impl Serialize for Erased<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            erased_serde::serialize(self.0, serializer)
        }
    }

    // TOML has no null: a table leaves an unset field out
    let mut table = toml::Table::try_from(Leaf {
        value: Erased(value),
    })?;
    Ok(table.remove("value").map(|value| value.to_string()))
}

fn source_label(category: Category) -> &'static str {
    match category {
        Category::File => "toml",
        other => other.as_str(),
    }
}
