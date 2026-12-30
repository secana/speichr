use std::path::PathBuf;

use clap::{Parser, Subcommand};
use speichr_db::{AdminTokenId, DeviceName, TokenLabel, UserName};
use speichr_settings::{
    Settings, SettingsArgs, SettingsPartial, SettingsProv, build_prov, compile_time_config,
};

use crate::Error;

#[derive(Parser)]
#[command(name = "speichr", version, about)]
pub struct Cli {
    /// Path to the configuration file; default `SPEICHR_CONFIG_FILE`
    #[arg(id = "config", short = 'c', long = "config", global = true)]
    pub config_file: Option<PathBuf>,

    /// Setting flags. They go before the subcommand: `speichr --local-port 9000 serve`
    #[command(flatten)]
    pub settings: SettingsArgs,

    /// Without a subcommand, speichr serves
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start the server (the default)
    Serve,
    /// Configuration commands
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Signing key commands
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Manage the devices that may push, through the admin API of the running server (needs an admin
    /// token: `[admin] token` or `SPEICHR_ADMIN__TOKEN`)
    Device {
        #[command(subcommand)]
        action: DeviceAction,
    },
    /// Manage the admins of the web UI, with the configured database
    User {
        #[command(subcommand)]
        action: UserAction,
    },
    /// Collect the own builds that no root pushed within the retention reaches, once, with the
    /// configured database and storage; also while the server runs
    Gc {
        /// Delete nothing; list the paths that would go and count the rest
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
pub enum DeviceAction {
    /// Add a device and print its read token as `read <secret>`, and with --write its write token
    /// as `write <secret>`; the secrets are shown only once and the name must not belong to an
    /// active device
    Add {
        name: DeviceName,
        /// Also issue a write token, which the upload API needs; the read token is for the cache
        #[arg(long)]
        write: bool,
    },
    /// List the devices with their times; never tokens
    List,
    /// Replace the write token of an active device by a new one, printed once; the old token
    /// stops working. A device without a write token is refused (add one in the web UI), and a
    /// revoked device cannot be rotated: add the name again
    Rotate { name: DeviceName },
    /// Revoke the active device of that name
    Revoke { name: DeviceName },
}

#[derive(Subcommand)]
pub enum UserAction {
    /// List the users who logged in at least once, with their admin flag and times
    List,
    /// Make the user an admin; the person must have logged in once
    Grant { name: UserName },
    /// Remove the admin flag, end the sessions and revoke the admin tokens of the user, which takes
    /// effect at once
    Revoke {
        name: UserName,
        /// Also revoke the last admin
        #[arg(long)]
        force: bool,
    },
    /// Add an admin that is not from the identity provider, to own admin tokens
    AddService { name: UserName },
    /// Manage admin tokens, with the configured database
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
}

#[derive(Subcommand)]
pub enum TokenAction {
    /// Create an admin token for an admin and print it, which is shown only once
    Create {
        user: UserName,
        /// A note to tell the token apart, 1 to 64 characters
        #[arg(long)]
        label: Option<TokenLabel>,
    },
    /// List the admin tokens of one user or of all, never the tokens themselves
    List { user: Option<UserName> },
    /// Revoke the admin token with this id (see `list`)
    Revoke { id: AdminTokenId },
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Print every value with the source that set it; secrets are masked
    Show,
}

#[derive(Subcommand)]
pub enum KeyAction {
    /// Print the public key of the signing key, for `trusted-public-keys`; fails when no key
    /// exists yet
    Public,
}

pub struct Resolved {
    pub settings: Settings,
    pub prov: SettingsProv,
}

impl Cli {
    /// The settings from the defaults, the config file, the environment and
    /// the flags, in this order.
    pub fn resolve(&self) -> Result<Resolved, Error> {
        let prov = build_prov(
            self.config_file().as_deref(),
            Some(SettingsPartial::from(&self.settings)),
        )?;
        Ok(Resolved {
            settings: Settings::from(&prov),
            prov,
        })
    }

    /// The flag, else `SPEICHR_CONFIG_FILE`, else the file compiled in.
    fn config_file(&self) -> Option<PathBuf> {
        self.config_file
            .clone()
            .or_else(|| std::env::var_os("SPEICHR_CONFIG_FILE").map(PathBuf::from))
            .or_else(|| compile_time_config::SPEICHR_COMPTIME__CONFIG_FILE.map(PathBuf::from))
    }
}
