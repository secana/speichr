use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use speichr_entity::{admin_token, user_account};

use crate::auth::{User, UserId};
use crate::{Database, DbError, TokenHash, TokenLabel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdminTokenId(i64);

impl AdminTokenId {
    pub const fn from_raw(id: i64) -> Self {
        Self(id)
    }

    pub const fn raw(self) -> i64 {
        self.0
    }
}

impl fmt::Display for AdminTokenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The text is not the id of an admin token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is no admin token id: a number is expected")]
pub struct InvalidAdminTokenId(String);

impl FromStr for AdminTokenId {
    type Err = InvalidAdminTokenId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse()
            .map(Self)
            .map_err(|_| InvalidAdminTokenId(s.to_string()))
    }
}

/// An admin token to add to a user.
#[derive(Debug, Clone, Copy)]
pub struct NewAdminToken<'a> {
    pub user: UserId,
    pub label: Option<&'a TokenLabel>,
    pub token_hash: &'a TokenHash,
    pub created_at: DateTime<Utc>,
}

/// The token a request presented and the admin that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminTokenOwner {
    pub token: AdminTokenId,
    pub user: User,
}

/// An admin token. The token and its hash are not part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminTokenInfo {
    pub id: AdminTokenId,
    pub user: UserId,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl From<admin_token::Model> for AdminTokenInfo {
    fn from(model: admin_token::Model) -> Self {
        Self {
            id: AdminTokenId(model.id),
            user: UserId(model.user_id),
            label: model.label,
            created_at: model.created_at,
            last_used_at: model.last_used_at,
            revoked_at: model.revoked_at,
        }
    }
}

impl Database {
    pub async fn add_admin_token(
        &self,
        token: &NewAdminToken<'_>,
    ) -> Result<AdminTokenId, DbError> {
        let row = admin_token::ActiveModel {
            user_id: Set(token.user.0),
            label: Set(token.label.map(|label| label.as_str().to_string())),
            token_hash: Set(token.token_hash.to_hex()),
            created_at: Set(token.created_at),
            ..Default::default()
        };
        let model = row.insert(&self.con).await.map_err(|e| {
            DbError::query("add an admin token to the user", &token.user.to_string(), e)
        })?;
        Ok(AdminTokenId(model.id))
    }

    /// The owner of this token, unless the token is revoked or the owner is no admin (any more).
    pub async fn find_admin_by_token(
        &self,
        token_hash: &TokenHash,
    ) -> Result<Option<AdminTokenOwner>, DbError> {
        let found = admin_token::Entity::find()
            .find_also_related(user_account::Entity)
            .filter(admin_token::Column::TokenHash.eq(token_hash.to_hex()))
            .filter(admin_token::Column::RevokedAt.is_null())
            .filter(user_account::Column::Admin.eq(true))
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("look up the owner of", "an admin token", e))?;
        let Some((token, Some(user))) = found else {
            return Ok(None);
        };
        Ok(Some(AdminTokenOwner {
            token: AdminTokenId(token.id),
            user: User::from_model(user)?,
        }))
    }

    /// The admin tokens of a user, revoked ones included, by creation, then id.
    pub async fn admin_tokens_of(&self, user: UserId) -> Result<Vec<AdminTokenInfo>, DbError> {
        Ok(admin_token::Entity::find()
            .filter(admin_token::Column::UserId.eq(user.0))
            .order_by_asc(admin_token::Column::CreatedAt)
            .order_by_asc(admin_token::Column::Id)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("list the admin tokens of user", &user.to_string(), e))?
            .into_iter()
            .map(AdminTokenInfo::from)
            .collect())
    }

    /// Every admin token with its owner's id, by creation, then id.
    pub async fn all_admin_tokens(&self) -> Result<Vec<AdminTokenInfo>, DbError> {
        Ok(admin_token::Entity::find()
            .order_by_asc(admin_token::Column::CreatedAt)
            .order_by_asc(admin_token::Column::Id)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("list", "the admin tokens", e))?
            .into_iter()
            .map(AdminTokenInfo::from)
            .collect())
    }

    /// Revokes the token of `user`. Fails with [`DbError::UnknownAdminToken`] when there is no
    /// such token or it belongs to another user, and with [`DbError::AdminTokenRevoked`].
    pub async fn revoke_admin_token(
        &self,
        user: UserId,
        id: AdminTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let query_error = |e| DbError::query("revoke the admin token", &id.to_string(), e);
        let updated = admin_token::Entity::update_many()
            .col_expr(admin_token::Column::RevokedAt, Expr::value(now))
            .filter(admin_token::Column::Id.eq(id.0))
            .filter(admin_token::Column::UserId.eq(user.0))
            .filter(admin_token::Column::RevokedAt.is_null())
            .exec(&self.con)
            .await
            .map_err(query_error)?;
        if updated.rows_affected > 0 {
            return Ok(());
        }
        match admin_token::Entity::find_by_id(id.0)
            .one(&self.con)
            .await
            .map_err(query_error)?
        {
            Some(token) if token.user_id == user.0 => Err(DbError::AdminTokenRevoked { id }),
            _ => Err(DbError::UnknownAdminToken { id }),
        }
    }

    /// Revokes the token whoever owns it, for the CLI. Fails like [`Self::revoke_admin_token`].
    pub async fn revoke_admin_token_by_id(
        &self,
        id: AdminTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let owner = admin_token::Entity::find_by_id(id.0)
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("read the admin token", &id.to_string(), e))?
            .ok_or(DbError::UnknownAdminToken { id })?;
        self.revoke_admin_token(UserId(owner.user_id), id, now)
            .await
    }

    /// Revokes every active token of `user` and returns their number.
    pub async fn revoke_admin_tokens_of(
        &self,
        user: UserId,
        now: DateTime<Utc>,
    ) -> Result<u64, DbError> {
        let updated = admin_token::Entity::update_many()
            .col_expr(admin_token::Column::RevokedAt, Expr::value(now))
            .filter(admin_token::Column::UserId.eq(user.0))
            .filter(admin_token::Column::RevokedAt.is_null())
            .exec(&self.con)
            .await
            .map_err(|e| {
                DbError::query("revoke the admin tokens of user", &user.0.to_string(), e)
            })?;
        Ok(updated.rows_affected)
    }

    /// Records the time of the last request with the token.
    pub async fn touch_admin_token(
        &self,
        id: AdminTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        admin_token::Entity::update_many()
            .col_expr(admin_token::Column::LastUsedAt, Expr::value(now))
            .filter(admin_token::Column::Id.eq(id.0))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("record the use of the admin token", &id.to_string(), e))?;
        Ok(())
    }
}
