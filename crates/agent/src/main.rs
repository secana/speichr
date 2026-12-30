use std::process::ExitCode;

use clap::Parser;
use speichr_agent::cli::{Cli, Command, ConfigAction};
use speichr_agent::daemon::PassedSockets;
use speichr_agent::settings::{self, AgentSettings, SettingsFile};
use speichr_agent::{commands, daemon, hook};

fn main() -> ExitCode {
    let cli = Cli::parse();
    if matches!(cli.command, Command::Hook) {
        return run_hook(&cli);
    }
    // Before the runtime starts threads: see `PassedSockets`
    let passed = PassedSockets::from_env();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("cannot start the async runtime: {error}")),
    };
    match runtime.block_on(run(&cli, passed)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("speichr-agent: {message}");
    ExitCode::FAILURE
}

/// A failing hook fails the build that Nix runs it for, so this always succeeds.
fn run_hook(cli: &Cli) -> ExitCode {
    // The warning of the hook replaces the message of a panic
    std::panic::set_hook(Box::new(|_| {}));
    match cli.resolve() {
        Ok(resolved) => hook::run(
            &resolved.settings.socket_path,
            std::env::var("OUT_PATHS").ok().as_deref(),
            hook::Timeouts::default(),
        ),
        Err(error) => eprintln!("speichr-agent hook: not queued: {error}"),
    }
    ExitCode::SUCCESS
}

async fn run(cli: &Cli, passed: PassedSockets) -> Result<(), String> {
    let resolved = cli.resolve().map_err(|e| e.to_string())?;
    let settings: &AgentSettings = &resolved.settings;
    match &cli.command {
        // Handled in `main` before the runtime exists: the hook must stay small and quick
        Command::Hook => Ok(()),
        Command::Daemon => daemon::run(settings, passed)
            .await
            .map_err(|e| e.to_string()),
        Command::Status => {
            let report = commands::status(settings)
                .await
                .map_err(|e| e.to_string())?;
            print!("{report}");
            Ok(())
        }
        Command::Push { paths, wait } => {
            let count = commands::push(settings, paths, *wait)
                .await
                .map_err(|e| e.to_string())?;
            let state = if *wait { "uploaded" } else { "queued" };
            println!("{count} path(s) {state}");
            Ok(())
        }
        Command::Config {
            action: ConfigAction::Show,
        } => {
            match &resolved.settings_file {
                SettingsFile::Read(file) => println!("# config file: {file}"),
                SettingsFile::Missing(file) => println!("# config file: {file}, not found"),
                SettingsFile::None => println!("# config file: none"),
            }
            print!(
                "{}",
                settings::render(&resolved.prov).map_err(|e| e.to_string())?
            );
            Ok(())
        }
    }
}
