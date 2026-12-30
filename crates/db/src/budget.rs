//! The queries of the size budget: access times in batches, the paths to evict and the
//! narinfos nobody asks for any more.

use std::num::NonZeroUsize;

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Query};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use speichr_entity::{pending_object, store_path};

use crate::paths::parse_stored_hash;
use crate::{Database, DbError, EvictionCandidate, Origin, StoreHash};

/// Paths per `UPDATE` of the access times: three bound parameters each, below the limit of
/// SQLite (32766) and PostgreSQL (65535).
const TOUCH_CHUNK: NonZeroUsize = NonZeroUsize::new(1000).expect("1000 is not zero");

impl Database {
    /// Moves `last_access_at` of each path forward to its time; an older time is ignored, so a
    /// slow flush cannot undo a newer one. Uses as few statements as the chunk size of 1000
    /// paths allows. A path that is not stored is skipped.
    pub async fn touch_paths(&self, touches: &[(StoreHash, DateTime<Utc>)]) -> Result<(), DbError> {
        self.touch_paths_in_chunks(touches, TOUCH_CHUNK).await
    }

    /// Like [`Database::touch_paths`] with `chunk` paths per statement.
    pub async fn touch_paths_in_chunks(
        &self,
        touches: &[(StoreHash, DateTime<Utc>)],
        chunk: NonZeroUsize,
    ) -> Result<(), DbError> {
        for part in touches.chunks(chunk.get()) {
            let mut times = CaseStatement::new();
            for (hash, at) in part {
                let at = at.trunc_subsecs(6);
                // Only forward: a slower flush must not overwrite a newer time
                times = times.case(
                    Expr::col(store_path::Column::Hash)
                        .eq(hash.as_str())
                        .and(Expr::col(store_path::Column::LastAccessAt).lt(at)),
                    Expr::value(at),
                );
            }
            let times = times.finally(Expr::col(store_path::Column::LastAccessAt));
            store_path::Entity::update_many()
                .col_expr(store_path::Column::LastAccessAt, times.into())
                .filter(store_path::Column::Hash.is_in(part.iter().map(|(hash, _)| hash.as_str())))
                .exec(&self.con)
                .await
                .map_err(|e| {
                    DbError::query(
                        "set the access time of",
                        &format!("{} store paths", part.len()),
                        e,
                    )
                })?;
        }
        Ok(())
    }

    /// Up to `limit` upstream paths that have an object, least recently used first (ties by
    /// hash), after skipping the first `skip`. Own paths and paths without an object are never
    /// listed.
    pub async fn upstream_eviction_candidates(
        &self,
        limit: NonZeroUsize,
        skip: usize,
    ) -> Result<Vec<EvictionCandidate>, DbError> {
        let operation = "list the eviction candidates of";
        let rows: Vec<(String, String, Option<i64>)> = store_path::Entity::find()
            .select_only()
            .column(store_path::Column::Hash)
            .column(store_path::Column::ObjectKey)
            .column(store_path::Column::FileSize)
            .filter(store_path::Column::Origin.eq(Origin::Upstream.as_str()))
            .filter(store_path::Column::ObjectKey.is_not_null())
            .order_by_asc(store_path::Column::LastAccessAt)
            .order_by_asc(store_path::Column::Hash)
            .limit(limit.get() as u64)
            .offset(skip as u64)
            .into_tuple()
            .all(&self.con)
            .await
            .map_err(|e| DbError::query(operation, "the upstream paths", e))?;
        rows.into_iter()
            .map(|(hash, object_key, file_size)| {
                Ok(EvictionCandidate {
                    hash: parse_stored_hash(&hash, &hash, "hash")?,
                    object_key,
                    file_size: file_size.unwrap_or(0),
                })
            })
            .collect()
    }

    /// Deletes the upstream paths without an object that were last accessed before `cutoff`
    /// and have no write in flight (`pending_object`); returns how many. Their references go
    /// with them (`ON DELETE CASCADE`). Own paths and paths with an object stay.
    pub async fn delete_upstream_paths_unused_since(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<u64, DbError> {
        let in_flight = Query::select()
            .column(pending_object::Column::StoreHash)
            .from(pending_object::Entity)
            .to_owned();
        let deleted = store_path::Entity::delete_many()
            .filter(store_path::Column::Origin.eq(Origin::Upstream.as_str()))
            .filter(store_path::Column::ObjectKey.is_null())
            .filter(store_path::Column::LastAccessAt.lt(cutoff))
            .filter(store_path::Column::Hash.not_in_subquery(in_flight))
            .exec(&self.con)
            .await
            .map_err(|e| {
                DbError::query(
                    "delete the upstream paths without an object unused since",
                    &cutoff.to_rfc3339(),
                    e,
                )
            })?;
        Ok(deleted.rows_affected)
    }
}
