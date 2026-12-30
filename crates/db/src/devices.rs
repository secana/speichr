use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set, SqlErr, TransactionTrait,
    sea_query::{Alias, Expr, ExprTrait, JoinType, Order, Query, SimpleExpr},
};
use speichr_entity::{device, device_token};

use crate::{Database, DbError};

mod types;

pub use types::{
    AddedDevice, Device, DeviceId, DeviceName, DeviceTokenInfo, InvalidDeviceName,
    InvalidTokenLabel, InvalidTokenScope, NewDeviceTokens, NewToken, TokenHash, TokenId,
    TokenLabel, TokenOwner, TokenScope,
};

fn device_name(name: String) -> Result<DeviceName, DbError> {
    name.parse()
        .map_err(|_| DbError::InvalidDeviceInDb { name })
}

fn token_scope(value: String) -> Result<TokenScope, DbError> {
    value
        .parse()
        .map_err(|_| DbError::InvalidScopeInDb { value })
}

impl Database {
    /// Adds a device with a `read` token and, if given, a `write` token, and returns the ids.
    /// Fails with [`DbError::DeviceExists`] if the name is taken.
    pub async fn add_device(
        &self,
        name: &DeviceName,
        tokens: &NewDeviceTokens,
        now: DateTime<Utc>,
    ) -> Result<AddedDevice, DbError> {
        const OPERATION: &str = "add the device";
        let txn = self
            .con
            .begin()
            .await
            .map_err(|e| DbError::query(OPERATION, name.as_str(), e))?;
        let row = device::ActiveModel {
            name: Set(name.to_string()),
            created_at: Set(now),
            ..Default::default()
        };
        let model = row
            .insert(&txn)
            .await
            .map_err(|e| unique_or_query(e, OPERATION, name))?;
        let device = DeviceId(model.id);
        let insert = |scope, token_hash| insert_new_token(&txn, device, scope, token_hash, now);
        let read = insert(TokenScope::Read, &tokens.read)
            .await
            .map_err(|e| unique_or_query(e, OPERATION, name))?;
        let write = match &tokens.write {
            Some(hash) => Some(
                insert(TokenScope::Write, hash)
                    .await
                    .map_err(|e| unique_or_query(e, OPERATION, name))?,
            ),
            None => None,
        };
        txn.commit()
            .await
            .map_err(|e| DbError::query(OPERATION, name.as_str(), e))?;
        Ok(AddedDevice {
            device,
            read,
            write,
        })
    }

    /// The device that owns this token with the scope of the token, unless the token or the
    /// device is revoked.
    pub async fn find_device_by_token(
        &self,
        token_hash: &TokenHash,
    ) -> Result<Option<TokenOwner>, DbError> {
        const OPERATION: &str = "look up the device of";
        let query = Query::select()
            .expr_as(
                Expr::col((device::Entity, device::Column::Id)),
                Alias::new("device_id"),
            )
            .column((device::Entity, device::Column::Name))
            .expr_as(
                Expr::col((device_token::Entity, device_token::Column::Id)),
                Alias::new("token_id"),
            )
            .column((device_token::Entity, device_token::Column::Scope))
            .from(device_token::Entity)
            .join(
                JoinType::InnerJoin,
                device::Entity,
                Expr::col((device::Entity, device::Column::Id))
                    .equals((device_token::Entity, device_token::Column::DeviceId)),
            )
            .and_where(
                Expr::col((device_token::Entity, device_token::Column::TokenHash))
                    .eq(token_hash.to_hex()),
            )
            .and_where(Expr::col((device_token::Entity, device_token::Column::RevokedAt)).is_null())
            .and_where(Expr::col((device::Entity, device::Column::RevokedAt)).is_null())
            .to_owned();
        let read = |e| DbError::query(OPERATION, "a token", e);
        let Some(row) = self.con.query_one(&query).await.map_err(read)? else {
            return Ok(None);
        };
        Ok(Some(TokenOwner {
            device: DeviceId(row.try_get("", "device_id").map_err(read)?),
            name: device_name(row.try_get("", "name").map_err(read)?)?,
            token: TokenId(row.try_get("", "token_id").map_err(read)?),
            scope: token_scope(row.try_get("", "scope").map_err(read)?)?,
        }))
    }

    /// Every device, revoked ones included, sorted by name and then by creation. The last use
    /// of a device is the latest use of its tokens.
    pub async fn list_devices(&self) -> Result<Vec<Device>, DbError> {
        let query = device_select()
            .order_by((device::Entity, device::Column::Name), Order::Asc)
            .order_by((device::Entity, device::Column::CreatedAt), Order::Asc)
            .order_by((device::Entity, device::Column::Id), Order::Asc)
            .to_owned();
        self.con
            .query_all(&query)
            .await
            .map_err(|e| DbError::query("list", "the devices", e))?
            .iter()
            .map(|row| device_from_row(row, "list", "the devices"))
            .collect()
    }

    /// The device with this id, revoked or not.
    pub async fn device(&self, id: DeviceId) -> Result<Option<Device>, DbError> {
        let query = device_select()
            .and_where(Expr::col((device::Entity, device::Column::Id)).eq(id.raw()))
            .to_owned();
        self.con
            .query_one(&query)
            .await
            .map_err(|e| DbError::query("read the device", &id.to_string(), e))?
            .as_ref()
            .map(|row| device_from_row(row, "read the device", &id.to_string()))
            .transpose()
    }

    /// Revokes the device with this id, and with it every token. Fails with
    /// [`DbError::UnknownDevice`] or [`DbError::DeviceRevoked`].
    pub async fn revoke_device_by_id(
        &self,
        id: DeviceId,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let query_error = |e| DbError::query("revoke the device", &id.to_string(), e);
        let txn = self.con.begin().await.map_err(query_error)?;
        let filter = Expr::col(device::Column::Id).eq(id.raw());
        if !revoke_active_device(&txn, filter, now)
            .await
            .map_err(query_error)?
        {
            return Err(why_device_not_active(&txn, id).await);
        }
        txn.commit().await.map_err(query_error)
    }

    /// Adds a token to the device if it is active. The transaction starts with a write that
    /// locks the device row, so a concurrent revoke of the device either comes first (this
    /// fails) or waits until the token exists and then revokes it too. Fails with
    /// [`DbError::UnknownDevice`] or [`DbError::DeviceRevoked`].
    pub async fn add_token_to_active_device(
        &self,
        token: &NewToken<'_>,
    ) -> Result<TokenId, DbError> {
        let query_error =
            |e| DbError::query("add a token to the device", &token.device.to_string(), e);
        let txn = self.con.begin().await.map_err(query_error)?;
        let locked = device::Entity::update_many()
            .col_expr(device::Column::Id, Expr::col(device::Column::Id))
            .filter(device::Column::Id.eq(token.device.raw()))
            .filter(device::Column::RevokedAt.is_null())
            .exec(&txn)
            .await
            .map_err(query_error)?;
        if locked.rows_affected == 0 {
            return Err(why_device_not_active(&txn, token.device).await);
        }
        let id = insert_token(&txn, token).await.map_err(query_error)?;
        txn.commit().await.map_err(query_error)?;
        Ok(id)
    }

    /// Revokes one token. Fails with [`DbError::UnknownToken`] or [`DbError::TokenRevoked`].
    pub async fn revoke_token(&self, token: TokenId, now: DateTime<Utc>) -> Result<(), DbError> {
        let updated = device_token::Entity::update_many()
            .col_expr(device_token::Column::RevokedAt, Expr::value(now))
            .filter(device_token::Column::Id.eq(token.0))
            .filter(device_token::Column::RevokedAt.is_null())
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("revoke the token", &token.to_string(), e))?;
        if updated.rows_affected == 0 {
            return Err(why_token_not_active(&self.con, token).await);
        }
        Ok(())
    }

    /// Replaces an active token of an active device by a new one with the same device, scope
    /// and label, in one transaction. Fails with [`DbError::UnknownToken`],
    /// [`DbError::TokenRevoked`] or [`DbError::DeviceRevoked`].
    pub async fn rotate_token(
        &self,
        token: TokenId,
        token_hash: &TokenHash,
        now: DateTime<Utc>,
    ) -> Result<DeviceTokenInfo, DbError> {
        let query_error = |e| DbError::query("rotate the token", &token.to_string(), e);
        let txn = self.con.begin().await.map_err(query_error)?;
        // The first statement writes: it locks the active device of the token. SQLite takes the
        // write lock before it reads, PostgreSQL the row lock that a revoke of the device waits
        // for.
        let owner = Query::select()
            .column(device_token::Column::DeviceId)
            .from(device_token::Entity)
            .and_where(Expr::col(device_token::Column::Id).eq(token.0))
            .to_owned();
        let locked = device::Entity::update_many()
            .col_expr(device::Column::Id, Expr::col(device::Column::Id))
            .filter(device::Column::Id.in_subquery(owner))
            .filter(device::Column::RevokedAt.is_null())
            .exec(&txn)
            .await
            .map_err(query_error)?;
        if locked.rows_affected == 0 {
            return Err(why_token_not_active(&txn, token).await);
        }
        let revoked = device_token::Entity::update_many()
            .col_expr(device_token::Column::RevokedAt, Expr::value(now))
            .filter(device_token::Column::Id.eq(token.0))
            .filter(device_token::Column::RevokedAt.is_null())
            .exec_with_returning(&txn)
            .await
            .map_err(query_error)?;
        let Some(old) = revoked.into_iter().next() else {
            return Err(why_token_not_active(&txn, token).await);
        };
        let scope = token_scope(old.scope)?;
        let id = insert_token(
            &txn,
            &NewToken {
                device: DeviceId(old.device_id),
                scope,
                label: old.label.as_deref(),
                token_hash,
                created_at: now,
            },
        )
        .await
        .map_err(query_error)?;
        txn.commit().await.map_err(query_error)?;
        Ok(DeviceTokenInfo {
            id,
            scope,
            label: old.label,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        })
    }

    /// The tokens of a device, revoked ones included, by creation, then id.
    pub async fn tokens_of(&self, device: DeviceId) -> Result<Vec<DeviceTokenInfo>, DbError> {
        device_token::Entity::find()
            .filter(device_token::Column::DeviceId.eq(device.raw()))
            .order_by_asc(device_token::Column::CreatedAt)
            .order_by_asc(device_token::Column::Id)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("list the tokens of the device", &device.to_string(), e))?
            .into_iter()
            .map(|token| {
                Ok(DeviceTokenInfo {
                    id: TokenId(token.id),
                    scope: token_scope(token.scope)?,
                    label: token.label,
                    created_at: token.created_at,
                    last_used_at: token.last_used_at,
                    revoked_at: token.revoked_at,
                })
            })
            .collect()
    }

    /// Records the time of the last request with the token.
    pub async fn touch_token(&self, token: TokenId, now: DateTime<Utc>) -> Result<(), DbError> {
        device_token::Entity::update_many()
            .col_expr(device_token::Column::LastUsedAt, Expr::value(now))
            .filter(device_token::Column::Id.eq(token.0))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("record the use of the token", &token.to_string(), e))?;
        Ok(())
    }
}

async fn insert_new_token(
    con: &impl ConnectionTrait,
    device: DeviceId,
    scope: TokenScope,
    token_hash: &TokenHash,
    created_at: DateTime<Utc>,
) -> Result<TokenId, DbErr> {
    let token = NewToken {
        device,
        scope,
        label: None,
        token_hash,
        created_at,
    };
    insert_token(con, &token).await
}

async fn insert_token(con: &impl ConnectionTrait, token: &NewToken<'_>) -> Result<TokenId, DbErr> {
    let row = device_token::ActiveModel {
        device_id: Set(token.device.raw()),
        scope: Set(token.scope.as_str().to_string()),
        label: Set(token.label.map(str::to_string)),
        token_hash: Set(token.token_hash.to_hex()),
        created_at: Set(token.created_at),
        ..Default::default()
    };
    Ok(TokenId(row.insert(con).await?.id))
}

fn unique_or_query(error: DbErr, operation: &'static str, name: &DeviceName) -> DbError {
    if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) {
        DbError::DeviceExists {
            operation,
            name: name.to_string(),
        }
    } else {
        DbError::query(operation, name.as_str(), error)
    }
}

fn device_select() -> sea_orm::sea_query::SelectStatement {
    let last_use = Query::select()
        .expr(Expr::col(device_token::Column::LastUsedAt).max())
        .from(device_token::Entity)
        .and_where(
            Expr::col((device_token::Entity, device_token::Column::DeviceId))
                .equals((device::Entity, device::Column::Id)),
        )
        .to_owned();
    Query::select()
        .column(device::Column::Id)
        .column(device::Column::Name)
        .column(device::Column::CreatedAt)
        .column(device::Column::RevokedAt)
        .expr_as(
            SimpleExpr::SubQuery(None, Box::new(last_use.into())),
            Alias::new("last_used_at"),
        )
        .from(device::Entity)
        .to_owned()
}

fn device_from_row(
    row: &sea_orm::QueryResult,
    operation: &'static str,
    key: &str,
) -> Result<Device, DbError> {
    let read = |e| DbError::query(operation, key, e);
    Ok(Device {
        id: DeviceId(row.try_get("", "id").map_err(read)?),
        name: device_name(row.try_get("", "name").map_err(read)?)?,
        created_at: row.try_get("", "created_at").map_err(read)?,
        revoked_at: row.try_get("", "revoked_at").map_err(read)?,
        last_used_at: row.try_get("", "last_used_at").map_err(read)?,
    })
}

/// Revokes the active devices that match `filter` and their active tokens; whether a device
/// was revoked. The device row is updated first: it takes the write lock on SQLite and the row
/// lock on PostgreSQL that `add_token_to_active_device` and `rotate_token` also take, so a token
/// is never added to a device that is revoked.
async fn revoke_active_device(
    con: &impl ConnectionTrait,
    filter: SimpleExpr,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let revoked = device::Entity::update_many()
        .col_expr(device::Column::RevokedAt, Expr::value(now))
        .filter(filter)
        .filter(device::Column::RevokedAt.is_null())
        .exec_with_returning(con)
        .await?;
    if revoked.is_empty() {
        return Ok(false);
    }
    device_token::Entity::update_many()
        .col_expr(device_token::Column::RevokedAt, Expr::value(now))
        .filter(device_token::Column::DeviceId.is_in(revoked.iter().map(|device| device.id)))
        .filter(device_token::Column::RevokedAt.is_null())
        .exec(con)
        .await?;
    Ok(true)
}

/// The error for a device that an update did not find active.
async fn why_device_not_active(con: &impl ConnectionTrait, id: DeviceId) -> DbError {
    match device::Entity::find_by_id(id.raw()).one(con).await {
        Ok(None) => DbError::UnknownDevice { id },
        Ok(Some(_)) => DbError::DeviceRevoked { id },
        Err(e) => DbError::query("read the device", &id.to_string(), e),
    }
}

/// The error for a token that an update did not find active, or whose device is revoked.
async fn why_token_not_active(con: &impl ConnectionTrait, id: TokenId) -> DbError {
    match device_token::Entity::find_by_id(id.0).one(con).await {
        Ok(None) => DbError::UnknownToken { id },
        Ok(Some(token)) if token.revoked_at.is_some() => DbError::TokenRevoked { id },
        Ok(Some(token)) => DbError::DeviceRevoked {
            id: DeviceId(token.device_id),
        },
        Err(e) => DbError::query("read the token", &id.to_string(), e),
    }
}
