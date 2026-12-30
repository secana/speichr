//! The `speichr user` commands. They use the configured database like the server does, also
//! while the server runs. People appear after their first login.

use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use speichr_db::{
    AdminChange, AdminTokenId, AdminTokenInfo, Database, DbError, NewAdminToken, TokenLabel, User,
    UserName,
};
use speichr_settings::Settings;

use crate::{AdminToken, Clock, Error, SystemClock};

/// What [`revoke`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revoked {
    pub change: AdminChange,
    /// Sessions that ended with the change
    pub sessions: u64,
    /// Admin tokens that were revoked with the change
    pub tokens: u64,
}

/// The users as aligned text, one line each, sorted by name.
pub async fn list(settings: &Settings) -> Result<String, Error> {
    let db = Database::connect(settings).await?;
    Ok(render_table(&db.list_users().await?))
}

/// Makes the user an admin.
pub async fn grant(settings: &Settings, name: &UserName) -> Result<AdminChange, Error> {
    let db = Database::connect(settings).await?;
    db.set_admin(name, true).await.map_err(unknown_user)
}

/// Removes the admin flag, deletes the sessions and revokes the admin tokens of the user, so it
/// takes effect at once; a later grant does not bring the tokens back. A rerun finishes a cleanup
/// that failed halfway. The last admin that is a
/// person is kept unless `force`.
pub async fn revoke(settings: &Settings, name: &UserName, force: bool) -> Result<Revoked, Error> {
    let db = Database::connect(settings).await?;
    let user = db
        .user_by_name(name)
        .await?
        .ok_or_else(|| Error::UnknownUser {
            name: name.to_string(),
        })?;
    if user.admin && !user.service && !force && db.person_admin_count().await? <= 1 {
        return Err(Error::LastAdmin {
            name: name.to_string(),
        });
    }
    // The cleanup also runs when the user was no admin already, so a rerun after a failure finishes it
    let change = db.set_admin(name, false).await.map_err(unknown_user)?;
    let sessions = db.delete_sessions_of(user.id).await?;
    let tokens = db
        .revoke_admin_tokens_of(user.id, SystemClock.now())
        .await?;
    Ok(Revoked {
        change,
        sessions,
        tokens,
    })
}

/// Adds a service user: an admin that is not from the provider.
pub async fn add_service(settings: &Settings, name: &UserName) -> Result<User, Error> {
    let db = Database::connect(settings).await?;
    Ok(db.add_service_user(name, SystemClock.now()).await?)
}

/// Creates an admin token for the admin `owner` and returns it with its id; the secret exists
/// nowhere else.
pub async fn create_token(
    settings: &Settings,
    owner: &UserName,
    label: Option<&TokenLabel>,
) -> Result<(AdminTokenId, AdminToken), Error> {
    let db = Database::connect(settings).await?;
    let user = db
        .user_by_name(owner)
        .await?
        .ok_or_else(|| Error::UnknownTokenOwner {
            name: owner.to_string(),
        })?;
    if !user.admin {
        return Err(Error::TokenOwnerNotAdmin {
            name: owner.to_string(),
        });
    }
    let token = AdminToken::generate()?;
    let id = db
        .add_admin_token(&NewAdminToken {
            user: user.id,
            label,
            token_hash: &token.hash(),
            created_at: SystemClock.now(),
        })
        .await?;
    Ok((id, token))
}

/// The admin tokens of `owner`, or of every user, as aligned text, never with a token or its hash.
pub async fn list_tokens(settings: &Settings, owner: Option<&UserName>) -> Result<String, Error> {
    let db = Database::connect(settings).await?;
    let users = db.list_users().await?;
    let tokens = match owner {
        Some(name) => {
            let user = users
                .iter()
                .find(|user| &user.name == name)
                .ok_or_else(|| Error::UnknownTokenOwner {
                    name: name.to_string(),
                })?;
            db.admin_tokens_of(user.id).await?
        }
        None => db.all_admin_tokens().await?,
    };
    Ok(render_tokens(&tokens, &users))
}

/// Revokes the admin token with this id.
pub async fn revoke_token(settings: &Settings, id: AdminTokenId) -> Result<(), Error> {
    let db = Database::connect(settings).await?;
    db.revoke_admin_token_by_id(id, SystemClock.now()).await?;
    Ok(())
}

fn unknown_user(error: DbError) -> Error {
    match error {
        DbError::UnknownUser { name } => Error::UnknownUser { name },
        other => other.into(),
    }
}

const HEADER: [&str; 6] = [
    "NAME",
    "DISPLAY NAME",
    "ADMIN",
    "CREATED",
    "LAST LOGIN",
    "TYPE",
];

fn render_table(users: &[User]) -> String {
    let rows = users.iter().map(|user| {
        [
            user.name.to_string(),
            user.display_name.clone().unwrap_or_else(|| "-".into()),
            if user.admin { "yes" } else { "no" }.into(),
            time(user.created_at),
            if user.service {
                "-".into()
            } else {
                time(user.last_login_at)
            },
            if user.service { "service" } else { "person" }.into(),
        ]
    });
    render(&HEADER, rows)
}

fn render_tokens(tokens: &[AdminTokenInfo], users: &[User]) -> String {
    let rows = tokens.iter().map(|token| {
        let owner = users
            .iter()
            .find(|user| user.id == token.user)
            .map_or_else(|| "?".to_string(), |user| user.name.to_string());
        [
            token.id.to_string(),
            owner,
            token.label.clone().unwrap_or_else(|| "-".into()),
            time(token.created_at),
            token.last_used_at.map_or_else(|| "never".into(), time),
            token.revoked_at.map_or_else(|| "-".into(), time),
        ]
    });
    render(
        &["ID", "USER", "LABEL", "CREATED", "LAST USED", "REVOKED"],
        rows,
    )
}

/// Aligned columns of the header and the rows, as text.
fn render<const N: usize>(header: &[&str; N], rows: impl Iterator<Item = [String; N]>) -> String {
    let rows: Vec<[String; N]> = rows.collect();
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .chain([header[column].len()])
            .max()
            .unwrap_or_default()
    });
    let mut out = String::new();
    write_row(&mut out, &header.map(String::from), &widths);
    for row in &rows {
        write_row(&mut out, row, &widths);
    }
    out
}

fn write_row<const N: usize>(out: &mut String, cells: &[String; N], widths: &[usize; N]) {
    let line = cells
        .iter()
        .zip(widths)
        .map(|(cell, width)| format!("{cell:<width$}"))
        .collect::<Vec<_>>()
        .join("  ");
    // Writing to a String cannot fail
    let _ = writeln!(out, "{}", line.trim_end());
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
