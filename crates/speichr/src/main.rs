use std::io::{self, Write as _};
use std::process::ExitCode;

use clap::Parser;
use speichr::cli::{Cli, Command, ConfigAction, DeviceAction, KeyAction, TokenAction, UserAction};
use speichr::{
    AdminToken, Error, device_admin::AdminClient, gc, init_logging, serve, signing, user_admin,
};
use speichr_db::{AdminChange, AdminTokenId, DeviceName, UserName};
use speichr_settings::{Settings, render_config};

#[tokio::main]
async fn main() -> ExitCode {
    match run(&Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: &Cli) -> Result<(), Error> {
    let resolved = cli.resolve()?;
    match cli.command {
        None | Some(Command::Serve) => {
            init_logging(&resolved.settings.log);
            serve(&resolved.settings).await
        }
        Some(Command::Config {
            action: ConfigAction::Show,
        }) => {
            print!("{}", render_config(&resolved.prov)?);
            Ok(())
        }
        Some(Command::Key {
            action: KeyAction::Public,
        }) => {
            println!(
                "{}",
                signing::load_existing(&resolved.settings)?.public_key()
            );
            Ok(())
        }
        Some(Command::Device { ref action }) => run_device(action, &resolved.settings).await,
        Some(Command::User { ref action }) => run_user(action, &resolved.settings).await,
        Some(Command::Gc { dry_run }) => {
            let mode = if dry_run {
                gc::Mode::DryRun
            } else {
                gc::Mode::Delete
            };
            init_logging(&resolved.settings.log);
            print!(
                "{}",
                gc::run_with_settings(&resolved.settings, mode)
                    .await?
                    .render()
            );
            Ok(())
        }
    }
}

async fn run_device(action: &DeviceAction, settings: &Settings) -> Result<(), Error> {
    let client = AdminClient::from_settings(settings)?;
    match action {
        DeviceAction::Add { name, write } => {
            let tokens = client.add(name, *write).await?;
            print_token(name, &tokens)?;
            if *write {
                eprintln!("The tokens of {name} are shown only once; store them now.");
            } else {
                eprintln!("The token of {name} is shown only once; store it now.");
            }
        }
        DeviceAction::Rotate { name } => {
            let token = client.rotate(name).await?;
            print_token(name, &token)?;
            eprintln!("The new token of {name} is shown only once; store it now.");
        }
        DeviceAction::List => print!("{}", client.list().await?),
        DeviceAction::Revoke { name } => {
            client.revoke(name).await?;
            eprintln!("Revoked {name}.");
        }
    }
    Ok(())
}

async fn run_user(action: &UserAction, settings: &Settings) -> Result<(), Error> {
    match action {
        UserAction::List => print!("{}", user_admin::list(settings).await?),
        UserAction::Grant { name } => match user_admin::grant(settings, name).await? {
            AdminChange::Changed => eprintln!("{name} is an admin now."),
            AdminChange::Unchanged => eprintln!("{name} was an admin already."),
        },
        UserAction::Revoke { name, force } => {
            let revoked = user_admin::revoke(settings, name, *force).await?;
            let cleaned = revoked.sessions > 0 || revoked.tokens > 0;
            match revoked.change {
                AdminChange::Unchanged if !cleaned => eprintln!("{name} was no admin."),
                AdminChange::Unchanged => eprintln!(
                    "{name} was no admin; finished the cleanup: {} session(s) ended, {} admin \
                     token(s) revoked.",
                    revoked.sessions, revoked.tokens
                ),
                AdminChange::Changed => eprintln!(
                    "{name} is no admin anymore; {} session(s) ended, {} admin token(s) revoked.",
                    revoked.sessions, revoked.tokens
                ),
            }
        }
        UserAction::AddService { name } => {
            user_admin::add_service(settings, name).await?;
            eprintln!(
                "Added the service user {name}; create its token with `speichr user token create {name}`."
            );
        }
        UserAction::Token { action } => run_token(action, settings).await?,
    }
    Ok(())
}

async fn run_token(action: &TokenAction, settings: &Settings) -> Result<(), Error> {
    match action {
        TokenAction::Create { user, label } => {
            let (id, token) = user_admin::create_token(settings, user, label.as_ref()).await?;
            print_admin_token(id, user, &token)?;
            eprintln!("The admin token of {user} is shown only once; store it now.");
        }
        TokenAction::List { user } => print!(
            "{}",
            user_admin::list_tokens(settings, user.as_ref()).await?
        ),
        TokenAction::Revoke { id } => {
            user_admin::revoke_token(settings, *id).await?;
            eprintln!("Revoked the admin token {id}.");
        }
    }
    Ok(())
}

/// Prints the admin token to stdout. The token exists by now, so a failure says what to do.
fn print_admin_token(id: AdminTokenId, owner: &UserName, token: &AdminToken) -> Result<(), Error> {
    let mut out = io::stdout().lock();
    writeln!(out, "{}", token.expose())
        .and_then(|()| out.flush())
        .map_err(|source| Error::AdminTokenOutput {
            id,
            name: owner.to_string(),
            source,
        })
}

/// Prints the token to stdout. The device exists by now, so a failure says what to do.
fn print_token(name: &DeviceName, token: &str) -> Result<(), Error> {
    let mut out = io::stdout().lock();
    writeln!(out, "{token}")
        .and_then(|()| out.flush())
        .map_err(|source| Error::TokenOutput {
            name: name.to_string(),
            source,
        })
}
