//! The tables of pull-through: writes that are not committed (`pending_object`) and the
//! negative answers of the upstreams (`upstream_miss`).

use std::num::NonZeroUsize;

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use speichr_entity::{pending_object, upstream_miss};

use crate::{Database, DbError, PendingObject, StoreHash};

impl Database {
    /// Records that an object is about to be written for `hash`. Written before the object, so
    /// that the garbage collection finds every unfinished write.
    pub async fn insert_pending_object(&self, pending: &PendingObject) -> Result<(), DbError> {
        pending_object::ActiveModel {
            object_key: Set(pending.object_key.clone()),
            store_hash: Set(pending.hash.to_string()),
            created_at: Set(pending.created_at.trunc_subsecs(6)),
        }
        .insert(&self.con)
        .await
        .map_err(|e| DbError::query("insert the pending object", &pending.object_key, e))?;
        Ok(())
    }

    /// Removes the record of a write that was committed or discarded; a missing one is not an
    /// error.
    pub async fn remove_pending_object(&self, object_key: &str) -> Result<(), DbError> {
        pending_object::Entity::delete_by_id(object_key)
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("remove the pending object", object_key, e))?;
        Ok(())
    }

    /// One page of the writes that started before `cutoff`, in the order of their object keys,
    /// after `after` (the key that ended the previous page).
    pub async fn pending_objects_page(
        &self,
        cutoff: DateTime<Utc>,
        after: Option<&str>,
        limit: NonZeroUsize,
    ) -> Result<Vec<PendingObject>, DbError> {
        let mut select = pending_object::Entity::find()
            .filter(pending_object::Column::CreatedAt.lt(cutoff))
            .order_by_asc(pending_object::Column::ObjectKey)
            .limit(limit.get() as u64);
        if let Some(after) = after {
            select = select.filter(pending_object::Column::ObjectKey.gt(after));
        }
        let rows = select
            .all(&self.con)
            .await
            .map_err(|e| pending_error(cutoff, e))?;
        rows.into_iter().map(pending_from_row).collect()
    }

    /// Records that the upstreams did not have `hash` at `checked_at`, replacing an older record.
    pub async fn record_miss(
        &self,
        hash: &StoreHash,
        checked_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let row = upstream_miss::ActiveModel {
            store_hash: Set(hash.to_string()),
            checked_at: Set(checked_at.trunc_subsecs(6)),
        };
        upstream_miss::Entity::insert(row)
            .on_conflict(
                OnConflict::column(upstream_miss::Column::StoreHash)
                    .update_column(upstream_miss::Column::CheckedAt)
                    .to_owned(),
            )
            .exec_without_returning(&self.con)
            .await
            .map_err(|e| DbError::query("record the upstream miss of", hash.as_str(), e))?;
        Ok(())
    }

    /// True when a miss of `hash` was recorded after `since`.
    pub async fn miss_checked_since(
        &self,
        hash: &StoreHash,
        since: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let count = upstream_miss::Entity::find()
            .filter(upstream_miss::Column::StoreHash.eq(hash.as_str()))
            .filter(upstream_miss::Column::CheckedAt.gt(since))
            .count(&self.con)
            .await
            .map_err(|e| DbError::query("look up the upstream miss of", hash.as_str(), e))?;
        Ok(count > 0)
    }

    /// Deletes the misses checked before `cutoff`, which no request reads any more once they
    /// are older than the negative TTL; returns how many. The garbage collection calls it.
    pub async fn delete_misses_checked_before(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<u64, DbError> {
        let deleted = upstream_miss::Entity::delete_many()
            .filter(upstream_miss::Column::CheckedAt.lt(cutoff))
            .exec(&self.con)
            .await
            .map_err(|e| {
                DbError::query(
                    "delete the upstream misses checked before",
                    &cutoff.to_rfc3339(),
                    e,
                )
            })?;
        Ok(deleted.rows_affected)
    }

    /// Forgets the miss of `hash`; a missing one is not an error.
    pub async fn delete_miss(&self, hash: &StoreHash) -> Result<(), DbError> {
        upstream_miss::Entity::delete_by_id(hash.as_str())
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("delete the upstream miss of", hash.as_str(), e))?;
        Ok(())
    }
}

fn pending_error(cutoff: DateTime<Utc>, source: sea_orm::DbErr) -> DbError {
    DbError::query(
        "list the pending objects older than",
        &cutoff.to_rfc3339(),
        source,
    )
}

fn pending_from_row(row: pending_object::Model) -> Result<PendingObject, DbError> {
    let hash = row.store_hash.parse().map_err(|_| DbError::InvalidStored {
        hash: row.store_hash.clone(),
        column: "store_hash",
        value: row.store_hash.clone(),
    })?;
    Ok(PendingObject {
        object_key: row.object_key,
        hash,
        created_at: row.created_at,
    })
}
