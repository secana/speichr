use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::settings::{
    AgentSettings, AgentSettingsArgs, AgentSettingsPartial, AgentSettingsProv, ConfigFile,
    SettingsError, SettingsFile, load,
};

#[derive(Parser)]
#[command(name = "speichr-agent", version, about)]
pub struct Cli {
    /// Path to the configuration file; default `SPEICHR_AGENT_CONFIG_FILE`, else the file compiled in
    #[arg(id = "config", short = 'c', long = "config", global = true)]
    pub config_file: Option<PathBuf>,

    /// Setting flags. They go before the subcommand: `speichr-agent --server-url ... status`
    #[command(flatten)]
    pub settings: AgentSettingsArgs,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the daemon that uploads built paths to the server
    Daemon,
    /// Post-build hook of Nix: queue the built paths (`OUT_PATHS`) for upload; never fails
    Hook,
    /// Queue store paths for upload with their closure
    Push {
        /// Store paths, or links to them such as `result`
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Wait until every path is uploaded; exit non-zero if one failed for good
        #[arg(long)]
        wait: bool,
    },
    /// Show the queue of the daemon and check the token against the server
    Status,
    /// Configuration commands
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Print every value with the source that set it
    Show,
}

pub struct Resolved {
    pub settings: AgentSettings,
    pub prov: AgentSettingsProv,
    pub settings_file: SettingsFile,
}

impl Cli {
    /// The settings from the defaults, the config file, the environment and the flags.
    pub fn resolve(&self) -> Result<Resolved, SettingsError> {
        let config_file = ConfigFile::choose(self.config_file.as_deref());
        let loaded = load(
            config_file,
            Some(AgentSettingsPartial::from(&self.settings)),
        )?;
        Ok(Resolved {
            settings: AgentSettings::from(&loaded.prov),
            prov: loaded.prov,
            settings_file: loaded.file,
        })
    }
}
