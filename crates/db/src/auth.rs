use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    Set, SqlErr, sea_query::Expr,
};
use sha2::{Digest, Sha256};
use speichr_entity::{admin_token, session, user_account};

use crate::types::to_hex;
use crate::{AdminTokenId, Database, DbError};

/// Longest user name in bytes: the column holds 255, which leaves room for the `-N` suffix of a
/// taken name.
const MAX_NAME_LEN: usize = 200;
/// The name of a user whose provider name and subject hold nothing usable.
const FALLBACK_NAME: &str = "user";
/// The issuer of service users: no OIDC provider can log in as one.
const SERVICE_ISSUER: &str = "speichr";
const SERVICE_SUBJECT_PREFIX: &str = "service:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UserId(pub(crate) i64);

impl UserId {
    pub const fn raw(self) -> i64 {
        self.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a user name: 1 to 200 bytes without control characters are expected")]
pub struct InvalidUserName(String);

/// The name of a user: 1 to 200 bytes, no control characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserName(String);

impl UserName {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A name made from any text: control characters are dropped and the rest is cut to fit.
    /// Text without a usable character gives `user`.
    pub fn sanitized(text: &str) -> Self {
        let mut name = String::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            if name.len() + c.len_utf8() > MAX_NAME_LEN {
                break;
            }
            name.push(c);
        }
        if name.is_empty() {
            name.push_str(FALLBACK_NAME);
        }
        Self(name)
    }
}

impl FromStr for UserName {
    type Err = InvalidUserName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = (1..=MAX_NAME_LEN).contains(&s.len()) && !s.chars().any(char::is_control);
        if valid {
            Ok(Self(s.to_string()))
        } else {
            Err(InvalidUserName(s.to_string()))
        }
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-256 of a session id as 64 lowercase hex characters, the only form of the id
/// that is stored.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SessionHash(String);

impl SessionHash {
    pub fn of(id: &str) -> Self {
        Self(to_hex(&Sha256::digest(id.as_bytes())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionHash(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: UserId,
    pub name: UserName,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub admin: bool,
    /// Made with [`Database::add_service_user`]; it has admin tokens and no login at a provider
    pub service: bool,
    pub created_at: DateTime<Utc>,
    pub last_login_at: DateTime<Utc>,
}

impl User {
    pub(crate) fn from_model(model: user_account::Model) -> Result<Self, DbError> {
        let name = model
            .name
            .parse()
            .map_err(|_| DbError::InvalidUserInDb { name: model.name })?;
        Ok(Self {
            id: UserId(model.id),
            name,
            display_name: model.display_name,
            email: model.email,
            admin: model.admin,
            service: model.issuer == SERVICE_ISSUER,
            created_at: model.created_at,
            last_login_at: model.last_login_at,
        })
    }
}

/// What the OIDC provider says about the user who logs in.
#[derive(Debug, Clone, Copy)]
pub struct LoginIdentity<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub name: &'a UserName,
    pub display_name: Option<&'a str>,
    pub email: Option<&'a str>,
    /// The provider could not be asked for the whole profile: a missing display name or email
    /// keeps the stored one
    pub partial: bool,
}

#[derive(Clone, Copy)]
pub struct NewSession<'a> {
    pub hash: &'a SessionHash,
    pub user: UserId,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub id_token: Option<&'a str>,
    /// The admin token of a login without an identity provider; the session ends with it
    pub admin_token: Option<AdminTokenId>,
}

impl fmt::Debug for NewSession<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSession")
            .field("hash", self.hash)
            .field("user", &self.user)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub user: User,
    pub expires_at: DateTime<Utc>,
    pub id_token: Option<String>,
    /// The admin token the session was made with
    pub admin_token: Option<AdminTokenId>,
}

impl fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRecord")
            .field("user", &self.user)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Result of [`Database::set_admin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminChange {
    Changed,
    Unchanged,
}

impl Database {
    /// Logs the user in: an existing user (by issuer and subject) gets display name, email and
    /// last login updated and keeps the name it was first given; a new user is created, with
    /// `name-2`, `name-3`, ... when the name is taken.
    ///
    /// Gives up with [`DbError::NoFreeUserName`] after `max_name_attempts` names.
    pub async fn login(
        &self,
        identity: &LoginIdentity<'_>,
        now: DateTime<Utc>,
        max_name_attempts: u32,
    ) -> Result<User, DbError> {
        const OPERATION: &str = "log in the user";
        for attempt in 1..=max_name_attempts {
            if let Some(user) = self.update_login(identity, now).await? {
                return Ok(user);
            }
            let name = candidate_name(identity.name.as_str(), attempt);
            let row = user_account::ActiveModel {
                issuer: Set(identity.issuer.to_string()),
                subject: Set(identity.subject.to_string()),
                name: Set(name),
                display_name: Set(identity.display_name.map(str::to_string)),
                email: Set(identity.email.map(str::to_string)),
                admin: Set(false),
                created_at: Set(now),
                last_login_at: Set(now),
                ..Default::default()
            };
            match row.insert(&self.con).await {
                Ok(model) => return User::from_model(model),
                // Name taken, or the same identity logged in concurrently: the next round
                // finds the identity or tries the next name
                Err(e) if is_unique_violation(&e) => {}
                Err(e) => return Err(DbError::query(OPERATION, identity.name.as_str(), e)),
            }
        }
        Err(DbError::NoFreeUserName {
            name: identity.name.to_string(),
            limit: max_name_attempts,
        })
    }

    /// Adds an admin that is not from the provider, owner of admin tokens for scripts. Fails with
    /// [`DbError::ServiceUserExists`] when a user has the name; a service user never gets a
    /// `-N` suffix, so the name is the one that was asked for.
    pub async fn add_service_user(
        &self,
        name: &UserName,
        now: DateTime<Utc>,
    ) -> Result<User, DbError> {
        const OPERATION: &str = "add the service user";
        let row = user_account::ActiveModel {
            issuer: Set(SERVICE_ISSUER.to_string()),
            subject: Set(format!("{SERVICE_SUBJECT_PREFIX}{name}")),
            name: Set(name.to_string()),
            display_name: Set(None),
            email: Set(None),
            admin: Set(true),
            created_at: Set(now),
            last_login_at: Set(now),
            ..Default::default()
        };
        match row.insert(&self.con).await {
            Ok(model) => User::from_model(model),
            Err(e) if is_unique_violation(&e) => Err(DbError::ServiceUserExists {
                name: name.to_string(),
            }),
            Err(e) => Err(DbError::query(OPERATION, name.as_str(), e)),
        }
    }

    async fn update_login(
        &self,
        identity: &LoginIdentity<'_>,
        now: DateTime<Utc>,
    ) -> Result<Option<User>, DbError> {
        const OPERATION: &str = "log in the user";
        let found = user_account::Entity::find()
            .filter(user_account::Column::Issuer.eq(identity.issuer))
            .filter(user_account::Column::Subject.eq(identity.subject))
            .one(&self.con)
            .await
            .map_err(|e| DbError::query(OPERATION, identity.name.as_str(), e))?;
        let Some(found) = found else {
            return Ok(None);
        };
        let mut row: user_account::ActiveModel = found.into();
        if identity.display_name.is_some() || !identity.partial {
            row.display_name = Set(identity.display_name.map(str::to_string));
        }
        if identity.email.is_some() || !identity.partial {
            row.email = Set(identity.email.map(str::to_string));
        }
        row.last_login_at = Set(now);
        let model = row
            .update(&self.con)
            .await
            .map_err(|e| DbError::query(OPERATION, identity.name.as_str(), e))?;
        User::from_model(model).map(Some)
    }

    /// The number of admins that are people; service users do not count, so they neither
    /// block the first admin from the settings nor stand in for the last admin.
    pub async fn person_admin_count(&self) -> Result<u64, DbError> {
        user_account::Entity::find()
            .filter(user_account::Column::Admin.eq(true))
            .filter(user_account::Column::Issuer.ne(SERVICE_ISSUER))
            .count(&self.con)
            .await
            .map_err(|e| DbError::query("count", "the admins", e))
    }

    /// Sets the admin flag of the user with this name. Fails with [`DbError::UnknownUser`]
    /// when there is none.
    pub async fn set_admin(&self, name: &UserName, admin: bool) -> Result<AdminChange, DbError> {
        const OPERATION: &str = "change the admin flag of the user";
        let updated = user_account::Entity::update_many()
            .col_expr(user_account::Column::Admin, Expr::value(admin))
            .filter(user_account::Column::Name.eq(name.as_str()))
            .filter(user_account::Column::Admin.ne(admin))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query(OPERATION, name.as_str(), e))?;
        if updated.rows_affected > 0 {
            return Ok(AdminChange::Changed);
        }
        let exists = user_account::Entity::find()
            .filter(user_account::Column::Name.eq(name.as_str()))
            .count(&self.con)
            .await
            .map_err(|e| DbError::query(OPERATION, name.as_str(), e))?
            > 0;
        if exists {
            Ok(AdminChange::Unchanged)
        } else {
            Err(DbError::UnknownUser {
                name: name.to_string(),
            })
        }
    }

    /// The user with this name, if there is one.
    pub async fn user_by_name(&self, name: &UserName) -> Result<Option<User>, DbError> {
        user_account::Entity::find()
            .filter(user_account::Column::Name.eq(name.as_str()))
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("look up the user", name.as_str(), e))?
            .map(User::from_model)
            .transpose()
    }

    /// Every user, sorted by name.
    pub async fn list_users(&self) -> Result<Vec<User>, DbError> {
        let users = user_account::Entity::find()
            .order_by_asc(user_account::Column::Name)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("list", "the users", e))?;
        users.into_iter().map(User::from_model).collect()
    }

    pub async fn create_session(&self, session: &NewSession<'_>) -> Result<(), DbError> {
        let row = session::ActiveModel {
            id_hash: Set(session.hash.as_str().to_string()),
            user_id: Set(session.user.0),
            created_at: Set(session.created_at),
            expires_at: Set(session.expires_at),
            id_token: Set(session.id_token.map(str::to_string)),
            admin_token_id: Set(session.admin_token.map(AdminTokenId::raw)),
        };
        row.insert(&self.con).await.map_err(|e| {
            DbError::query("create the session of user", &session.user.0.to_string(), e)
        })?;
        Ok(())
    }

    /// The session with this hash and its user, unless it expired (`expires_at <= now`) or was
    /// made with an admin token that is revoked by now.
    pub async fn session(
        &self,
        hash: &SessionHash,
        now: DateTime<Utc>,
    ) -> Result<Option<SessionRecord>, DbError> {
        let found = session::Entity::find()
            .find_also_related(user_account::Entity)
            .filter(session::Column::IdHash.eq(hash.as_str()))
            .filter(session::Column::ExpiresAt.gt(now))
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("look up", "the session", e))?;
        let Some((session, Some(user))) = found else {
            return Ok(None);
        };
        let admin_token = session.admin_token_id.map(AdminTokenId::from_raw);
        if let Some(token) = admin_token
            && !self.is_admin_token_active(token).await?
        {
            return Ok(None);
        }
        Ok(Some(SessionRecord {
            user: User::from_model(user)?,
            expires_at: session.expires_at,
            id_token: session.id_token,
            admin_token,
        }))
    }

    async fn is_admin_token_active(&self, id: AdminTokenId) -> Result<bool, DbError> {
        let active = admin_token::Entity::find_by_id(id.raw())
            .filter(admin_token::Column::RevokedAt.is_null())
            .count(&self.con)
            .await
            .map_err(|e| DbError::query("look up the admin token", &id.to_string(), e))?;
        Ok(active > 0)
    }

    /// Deletes the session; a missing one is fine.
    pub async fn delete_session(&self, hash: &SessionHash) -> Result<(), DbError> {
        session::Entity::delete_by_id(hash.as_str())
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("delete", "the session", e))?;
        Ok(())
    }

    /// Deletes the sessions with `expires_at <= now` and returns their number.
    pub async fn delete_expired_sessions(&self, now: DateTime<Utc>) -> Result<u64, DbError> {
        let deleted = session::Entity::delete_many()
            .filter(session::Column::ExpiresAt.lte(now))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("delete", "the expired sessions", e))?;
        Ok(deleted.rows_affected)
    }

    /// Deletes every session of the user and returns their number.
    pub async fn delete_sessions_of(&self, user: UserId) -> Result<u64, DbError> {
        let deleted = session::Entity::delete_many()
            .filter(session::Column::UserId.eq(user.0))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("delete the sessions of user", &user.0.to_string(), e))?;
        Ok(deleted.rows_affected)
    }
}

fn candidate_name(name: &str, attempt: u32) -> String {
    if attempt == 1 {
        name.to_string()
    } else {
        format!("{name}-{attempt}")
    }
}

pub(crate) fn is_unique_violation(error: &DbErr) -> bool {
    matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_)))
}
