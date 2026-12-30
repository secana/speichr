//! The queries of the garbage collection of own builds: the mark (which own paths no live root
//! reaches) and the counts and deletes of what else piles up.

use std::num::NonZeroUsize;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func, Order, Query, SelectStatement, WithClause};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter};
use speichr_entity::{push, store_path, upload_intent, upstream_miss};

use crate::paths::parse_stored_hash;
use crate::uploads::{REACH, REACH_ID, closure_cte};
use crate::{Database, DbError, Origin, StoreHash};

/// One page of [`Database::unkept_own_paths`].
#[derive(Debug, Clone)]
pub struct PathScan {
    /// Roots pushed after this time are live
    pub live_since: DateTime<Utc>,
    /// Own paths created or accessed after this time, and everything they refer to, are kept
    /// whatever the roots say
    pub kept_since: DateTime<Utc>,
    /// The last hash of the previous page; the page starts after it
    pub after: Option<StoreHash>,
    pub limit: NonZeroUsize,
}

/// An own path that the garbage collection may delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcPath {
    pub hash: StoreHash,
    pub name: String,
    pub object_key: Option<String>,
    /// The bytes of the object, 0 without one
    pub file_size: i64,
}

impl Database {
    /// The own paths, in the order of their hashes and after `scan.after`, that neither a live
    /// root nor the grace keeps. The kept paths are the closure over the references, walking
    /// through upstream paths too, of the stored roots pushed after `scan.live_since` and of
    /// the own paths created or accessed after `scan.kept_since`. Upstream paths are never
    /// listed.
    pub async fn unkept_own_paths(&self, scan: &PathScan) -> Result<Vec<GcPath>, DbError> {
        let query = WithClause::new()
            .recursive(true)
            .cte(closure_cte(kept_seed(scan.live_since, scan.kept_since)))
            .to_owned()
            .query(unkept_query(scan));
        let rows = self.con.query_all(&query).await.map_err(|e| {
            DbError::query(
                "list the own paths no live root reaches since",
                &scan.live_since.to_rfc3339(),
                e,
            )
        })?;
        let read = |e| DbError::query("read the own paths no live root reaches", "the rows", e);
        rows.iter()
            .map(|row| {
                let hash: String = row.try_get_by_index(0).map_err(read)?;
                Ok(GcPath {
                    hash: parse_stored_hash(&hash, &hash, "hash")?,
                    name: row.try_get_by_index(1).map_err(read)?,
                    object_key: row.try_get_by_index(2).map_err(read)?,
                    file_size: row
                        .try_get_by_index::<Option<i64>>(3)
                        .map_err(read)?
                        .unwrap_or(0),
                })
            })
            .collect()
    }

    /// The bytes of the objects of the own paths that the roots pushed after `live_since` and
    /// the own paths created or accessed after `kept_since` keep: what would stay of the own
    /// builds after a collection with these times.
    pub async fn kept_own_bytes(
        &self,
        live_since: DateTime<Utc>,
        kept_since: DateTime<Utc>,
    ) -> Result<i64, DbError> {
        let reached = Query::select()
            .expr(Expr::val(1))
            .from(Alias::new(REACH))
            .and_where(
                Expr::col((Alias::new(REACH), Alias::new(REACH_ID)))
                    .equals((store_path::Entity, store_path::Column::Id)),
            )
            .to_owned();
        let sum = Query::select()
            .expr(Func::cast_as(
                Func::coalesce([
                    Expr::col(store_path::Column::FileSize).sum(),
                    Expr::value(0),
                ]),
                Alias::new("bigint"),
            ))
            .from(store_path::Entity)
            .and_where(Expr::col(store_path::Column::Origin).eq(Origin::Own.as_str()))
            .and_where(Expr::col(store_path::Column::ObjectKey).is_not_null())
            .and_where(Expr::exists(reached))
            .to_owned();
        let query = WithClause::new()
            .recursive(true)
            .cte(closure_cte(kept_seed(live_since, kept_since)))
            .to_owned()
            .query(sum);
        let key = format!(
            "{} (grace since {})",
            live_since.to_rfc3339(),
            kept_since.to_rfc3339()
        );
        let error = |e| {
            DbError::query(
                "sum the kept bytes of the own paths for the roots pushed after",
                &key,
                e,
            )
        };
        let row = self.con.query_one(&query).await.map_err(error)?;
        // An aggregate without GROUP BY always returns one row
        let Some(row) = row else { return Ok(0) };
        row.try_get_by_index(0).map_err(error)
    }

    /// The latest push time of each root whose latest push is at or before `until`, oldest
    /// first, each time once.
    pub async fn latest_push_times_until(
        &self,
        until: DateTime<Utc>,
    ) -> Result<Vec<DateTime<Utc>>, DbError> {
        let latest = Alias::new("latest");
        let query = Query::select()
            .expr_as(Expr::col(push::Column::PushedAt).max(), latest.clone())
            .from(push::Entity)
            .group_by_col(push::Column::RootHash)
            .and_having(Expr::col(push::Column::PushedAt).max().lte(until))
            .order_by(latest, Order::Asc)
            .to_owned();
        let error = |e| {
            DbError::query(
                "list the latest push of each root up to",
                &until.to_rfc3339(),
                e,
            )
        };
        let rows = self.con.query_all(&query).await.map_err(error)?;
        let mut times: Vec<DateTime<Utc>> = rows
            .iter()
            .map(|row| row.try_get_by_index(0))
            .collect::<Result<_, _>>()
            .map_err(error)?;
        times.dedup();
        Ok(times)
    }

    /// Deletes the row of an own path; its references go with it (`ON DELETE CASCADE`). False
    /// when there is none (another run was faster) or the path is an upstream copy.
    pub async fn delete_own_path(&self, hash: &StoreHash) -> Result<bool, DbError> {
        let deleted = store_path::Entity::delete_many()
            .filter(store_path::Column::Hash.eq(hash.as_str()))
            .filter(store_path::Column::Origin.eq(Origin::Own.as_str()))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query("delete the own store path", hash.as_str(), e))?;
        Ok(deleted.rows_affected > 0)
    }

    /// True when a stored path names the object.
    pub async fn object_key_in_use(&self, object_key: &str) -> Result<bool, DbError> {
        let count = store_path::Entity::find()
            .filter(store_path::Column::ObjectKey.eq(object_key))
            .count(&self.con)
            .await
            .map_err(|e| DbError::query("look up the store paths of the object", object_key, e))?;
        Ok(count > 0)
    }

    pub async fn count_upload_intents_before(&self, cutoff: DateTime<Utc>) -> Result<u64, DbError> {
        upload_intent::Entity::find()
            .filter(upload_intent::Column::CreatedAt.lt(cutoff))
            .count(&self.con)
            .await
            .map_err(|e| intents_error(cutoff, e))
    }

    /// Deletes the upload intents created before `cutoff`; returns how many.
    pub async fn delete_upload_intents_before(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<u64, DbError> {
        let deleted = upload_intent::Entity::delete_many()
            .filter(upload_intent::Column::CreatedAt.lt(cutoff))
            .exec(&self.con)
            .await
            .map_err(|e| intents_error(cutoff, e))?;
        Ok(deleted.rows_affected)
    }

    pub async fn count_pushes_at_or_before(&self, cutoff: DateTime<Utc>) -> Result<u64, DbError> {
        push::Entity::find()
            .filter(push::Column::PushedAt.lte(cutoff))
            .count(&self.con)
            .await
            .map_err(|e| pushes_error(cutoff, e))
    }

    /// Deletes the pushes at or before `cutoff`; returns how many.
    pub async fn delete_pushes_at_or_before(&self, cutoff: DateTime<Utc>) -> Result<u64, DbError> {
        let deleted = push::Entity::delete_many()
            .filter(push::Column::PushedAt.lte(cutoff))
            .exec(&self.con)
            .await
            .map_err(|e| pushes_error(cutoff, e))?;
        Ok(deleted.rows_affected)
    }

    pub async fn count_misses_checked_before(&self, cutoff: DateTime<Utc>) -> Result<u64, DbError> {
        upstream_miss::Entity::find()
            .filter(upstream_miss::Column::CheckedAt.lt(cutoff))
            .count(&self.con)
            .await
            .map_err(|e| {
                DbError::query(
                    "count the upstream misses checked before",
                    &cutoff.to_rfc3339(),
                    e,
                )
            })
    }
}

fn intents_error(cutoff: DateTime<Utc>, source: sea_orm::DbErr) -> DbError {
    DbError::query(
        "count or delete the upload intents created before",
        &cutoff.to_rfc3339(),
        source,
    )
}

fn pushes_error(cutoff: DateTime<Utc>, source: sea_orm::DbErr) -> DbError {
    DbError::query(
        "count or delete the pushes up to",
        &cutoff.to_rfc3339(),
        source,
    )
}

/// The ids the closure of the kept paths starts from: the stored roots pushed after
/// `live_since` and the own paths created or accessed after `kept_since`.
fn kept_seed(live_since: DateTime<Utc>, kept_since: DateTime<Utc>) -> SelectStatement {
    let live_roots = Query::select()
        .column(push::Column::RootHash)
        .from(push::Entity)
        .and_where(Expr::col(push::Column::PushedAt).gt(live_since))
        .to_owned();
    let in_grace = Expr::col(store_path::Column::Origin)
        .eq(Origin::Own.as_str())
        .and(
            Expr::col(store_path::Column::CreatedAt)
                .gt(kept_since)
                .or(Expr::col(store_path::Column::LastAccessAt).gt(kept_since)),
        );
    Query::select()
        .column(store_path::Column::Id)
        .from(store_path::Entity)
        .and_where(
            Expr::col(store_path::Column::Hash)
                .in_subquery(live_roots)
                .or(in_grace),
        )
        .to_owned()
}

/// The own paths outside `reach`, one page.
fn unkept_query(scan: &PathScan) -> SelectStatement {
    let reached = Query::select()
        .expr(Expr::val(1))
        .from(Alias::new(REACH))
        .and_where(
            Expr::col((Alias::new(REACH), Alias::new(REACH_ID)))
                .equals((store_path::Entity, store_path::Column::Id)),
        )
        .to_owned();
    let mut query = Query::select()
        .columns([
            store_path::Column::Hash,
            store_path::Column::Name,
            store_path::Column::ObjectKey,
            store_path::Column::FileSize,
        ])
        .from(store_path::Entity)
        .and_where(Expr::col(store_path::Column::Origin).eq(Origin::Own.as_str()))
        .and_where(Expr::exists(reached).not())
        .order_by(store_path::Column::Hash, Order::Asc)
        .limit(scan.limit.get() as u64)
        .to_owned();
    if let Some(after) = &scan.after {
        query.and_where(Expr::col(store_path::Column::Hash).gt(after.as_str()));
    }
    query
}
