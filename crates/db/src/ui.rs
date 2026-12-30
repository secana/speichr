//! The reads of the web UI: recent pushes, push counts per device, the search of paths and the
//! detail of one path. Each query is one statement of sea-query, so it runs the same on SQLite
//! and PostgreSQL.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{
    Expr, ExprTrait, Func, JoinType, LikeExpr, Order, Query, SelectStatement,
};
use sea_orm::{ConnectionTrait, QueryResult};
use speichr_entity::{device, path_reference, push, store_path};
use speichr_protocol::StorePath;

use crate::paths::parse_stored_hash;
use crate::{Database, DbError, DeviceId, DeviceName, Origin, StoreHash, StorePathRecord};

/// A push of a root by a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentPush {
    pub device: DeviceName,
    pub root: StorePath,
    pub pushed_at: DateTime<Utc>,
    /// `None` for a push recorded before uploads were counted
    pub uploaded: Option<PushUploads>,
}

/// The paths of a push's closure that its device uploaded and no earlier push brought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushUploads {
    pub paths: u64,
    /// Uncompressed NAR bytes, as the device sent them
    pub nar_bytes: u64,
}

/// The pushes of one device that the garbage collection has not removed yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushStats {
    pub count: u64,
    pub last_push_at: DateTime<Utc>,
}

/// What a search of paths asks for.
#[derive(Debug, Clone, Copy)]
pub struct PathSearch<'a> {
    /// A case-insensitive substring of the name or a prefix of the hash; empty matches all
    pub text: &'a str,
    pub origin: Option<Origin>,
    /// Only hashes after this one: the paging key
    pub after: Option<&'a StoreHash>,
    pub limit: usize,
}

/// A row of the path list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSummary {
    pub path: StorePath,
    pub origin: Origin,
    pub nar_size: i64,
    pub file_size: Option<i64>,
    pub stored: bool,
    pub created_at: DateTime<Utc>,
    pub last_access_at: DateTime<Utc>,
}

/// A reference of a path and what the database has of the referenced path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceStatus {
    pub path: StorePath,
    /// A row exists, with or without an object
    pub known: bool,
    /// The row has an object key, like [`PathSummary::stored`]
    pub stored: bool,
}

/// A push with the path as its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPush {
    pub device: DeviceName,
    pub pushed_at: DateTime<Utc>,
}

/// A path with what the detail page shows next to its narinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathDetail {
    pub record: StorePathRecord,
    /// In the order of `record.references`, without the path itself
    pub references: Vec<ReferenceStatus>,
    /// Known paths that refer to the path, sorted by name, without the path itself
    pub referrers: Vec<StorePath>,
    /// Newest first
    pub pushes: Vec<PathPush>,
}

impl Database {
    /// The latest `limit` pushes, newest first, with the device name and the name of the root.
    /// A push whose root the garbage collection deleted is not listed.
    pub async fn recent_pushes(&self, limit: usize) -> Result<Vec<RecentPush>, DbError> {
        let operation = "list the recent pushes";
        let mut query = Query::select();
        query
            .column((device::Entity, device::Column::Name))
            .column((push::Entity, push::Column::RootHash))
            .column((store_path::Entity, store_path::Column::Name))
            .column((push::Entity, push::Column::PushedAt))
            .column((push::Entity, push::Column::UploadedPaths))
            .column((push::Entity, push::Column::UploadedNarBytes))
            .from(push::Entity)
            .join(
                JoinType::InnerJoin,
                device::Entity,
                Expr::col((device::Entity, device::Column::Id))
                    .equals((push::Entity, push::Column::DeviceId)),
            )
            .join(
                JoinType::InnerJoin,
                store_path::Entity,
                Expr::col((store_path::Entity, store_path::Column::Hash))
                    .equals((push::Entity, push::Column::RootHash)),
            )
            .order_by((push::Entity, push::Column::PushedAt), Order::Desc)
            .order_by((push::Entity, push::Column::Id), Order::Desc)
            .limit(limit as u64);
        let rows = self.rows(&query, operation, "the latest pushes").await?;
        rows.iter()
            .map(|row| {
                let read = |e| DbError::query(operation, "a push", e);
                let hash: String = row.try_get_by_index(1).map_err(read)?;
                let name: String = row.try_get_by_index(2).map_err(read)?;
                Ok(RecentPush {
                    device: device_name(row.try_get_by_index(0).map_err(read)?)?,
                    root: stored_store_path(&hash, &name)?,
                    pushed_at: row.try_get_by_index(3).map_err(read)?,
                    uploaded: push_uploads(
                        &hash,
                        row.try_get_by_index(4).map_err(read)?,
                        row.try_get_by_index(5).map_err(read)?,
                    )?,
                })
            })
            .collect()
    }

    /// The number of pushes and the time of the latest one per device with at least one push.
    pub async fn push_stats(&self) -> Result<HashMap<DeviceId, PushStats>, DbError> {
        let operation = "count the pushes per device";
        let mut query = Query::select();
        query
            .column(push::Column::DeviceId)
            .expr(Expr::col(push::Column::Id).count())
            .expr(Expr::col(push::Column::PushedAt).max())
            .from(push::Entity)
            .group_by_col(push::Column::DeviceId);
        let rows = self.rows(&query, operation, "every device").await?;
        rows.iter()
            .map(|row| {
                let read = |e| DbError::query(operation, "a device", e);
                let device: i64 = row.try_get_by_index(0).map_err(read)?;
                let count: i64 = row.try_get_by_index(1).map_err(read)?;
                Ok((
                    DeviceId::from_raw(device),
                    PushStats {
                        count: u64::try_from(count).unwrap_or_default(),
                        last_push_at: row.try_get_by_index(2).map_err(read)?,
                    },
                ))
            })
            .collect()
    }

    /// The push count and latest push of one device; `None` without a push.
    pub async fn push_stats_of(&self, device: DeviceId) -> Result<Option<PushStats>, DbError> {
        let operation = "count the pushes of";
        let mut query = Query::select();
        query
            .expr(Expr::col(push::Column::Id).count())
            .expr(Expr::col(push::Column::PushedAt).max())
            .from(push::Entity)
            .and_where(Expr::col(push::Column::DeviceId).eq(device.raw()));
        let target = format!("the device {device}");
        let rows = self.rows(&query, operation, &target).await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let read = |e| DbError::query(operation, &target, e);
        let count: i64 = row.try_get_by_index(0).map_err(read)?;
        let last: Option<DateTime<Utc>> = row.try_get_by_index(1).map_err(read)?;
        Ok(last.map(|last_push_at| PushStats {
            count: u64::try_from(count).unwrap_or_default(),
            last_push_at,
        }))
    }

    /// Up to `search.limit` paths that match, sorted by hash.
    pub async fn search_paths(&self, search: &PathSearch<'_>) -> Result<Vec<PathSummary>, DbError> {
        let operation = "search the store paths for";
        let mut query = Query::select();
        query
            .columns([
                store_path::Column::Hash,
                store_path::Column::Name,
                store_path::Column::Origin,
                store_path::Column::NarSize,
                store_path::Column::FileSize,
                store_path::Column::ObjectKey,
                store_path::Column::CreatedAt,
                store_path::Column::LastAccessAt,
            ])
            .from(store_path::Entity)
            .order_by(store_path::Column::Hash, Order::Asc)
            .limit(search.limit as u64);
        if let Some(after) = search.after {
            query.and_where(Expr::col(store_path::Column::Hash).gt(after.as_str()));
        }
        if let Some(origin) = search.origin {
            query.and_where(Expr::col(store_path::Column::Origin).eq(origin.as_str()));
        }
        if !search.text.is_empty() {
            let escaped = escape_like(&search.text.to_ascii_lowercase());
            query.cond_where(
                Expr::expr(Func::lower(Expr::col(store_path::Column::Name)))
                    .like(LikeExpr::new(format!("%{escaped}%")).escape(LIKE_ESCAPE))
                    .or(Expr::col(store_path::Column::Hash)
                        .like(LikeExpr::new(format!("{escaped}%")).escape(LIKE_ESCAPE))),
            );
        }
        let rows = self.rows(&query, operation, search.text).await?;
        rows.iter().map(read_summary).collect()
    }

    /// The path with its references, up to `max_referrers` referrers and its pushes, or `None`
    /// if it is not known. Four queries: the path, what the referenced paths have, the
    /// referrers, the pushes.
    pub async fn path_detail(
        &self,
        hash: &StoreHash,
        max_referrers: usize,
    ) -> Result<Option<PathDetail>, DbError> {
        let Some(record) = self.get_path(hash).await? else {
            return Ok(None);
        };
        let others: Vec<&StorePath> = record
            .references
            .iter()
            .filter(|path| StoreHash::from(*path) != *hash)
            .collect();
        let hashes: Vec<StoreHash> = others.iter().map(|path| StoreHash::from(*path)).collect();
        let has_object = self.object_presence(&hashes).await?;
        let references = others
            .into_iter()
            .map(|path| {
                let object = has_object.get(&StoreHash::from(path)).copied();
                ReferenceStatus {
                    path: path.clone(),
                    known: object.is_some(),
                    stored: object == Some(true),
                }
            })
            .collect();
        Ok(Some(PathDetail {
            references,
            referrers: self.referrers(hash, max_referrers).await?,
            pushes: self.pushes_of(hash).await?,
            record,
        }))
    }

    /// For each hash that has a row: whether the row has an object key.
    async fn object_presence(
        &self,
        hashes: &[StoreHash],
    ) -> Result<HashMap<StoreHash, bool>, DbError> {
        if hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let operation = "look up the objects of";
        let mut query = Query::select();
        query
            .columns([store_path::Column::Hash, store_path::Column::ObjectKey])
            .from(store_path::Entity)
            .and_where(
                Expr::col(store_path::Column::Hash).is_in(hashes.iter().map(StoreHash::as_str)),
            );
        let rows = self
            .rows(&query, operation, &format!("{} store paths", hashes.len()))
            .await?;
        rows.iter()
            .map(|row| {
                let read = |e| DbError::query(operation, "a store path", e);
                let hash: String = row.try_get_by_index(0).map_err(read)?;
                let object_key: Option<String> = row.try_get_by_index(1).map_err(read)?;
                Ok((
                    parse_stored_hash(&hash, &hash, "hash")?,
                    object_key.is_some(),
                ))
            })
            .collect()
    }

    async fn referrers(&self, hash: &StoreHash, max: usize) -> Result<Vec<StorePath>, DbError> {
        let operation = "list the referrers of";
        let mut query = Query::select();
        query
            .column((store_path::Entity, store_path::Column::Hash))
            .column((store_path::Entity, store_path::Column::Name))
            .from(path_reference::Entity)
            .join(
                JoinType::InnerJoin,
                store_path::Entity,
                Expr::col((store_path::Entity, store_path::Column::Id))
                    .equals((path_reference::Entity, path_reference::Column::PathId)),
            )
            .and_where(
                Expr::col((
                    path_reference::Entity,
                    path_reference::Column::ReferenceHash,
                ))
                .eq(hash.as_str()),
            )
            .and_where(Expr::col((store_path::Entity, store_path::Column::Hash)).ne(hash.as_str()))
            .order_by((store_path::Entity, store_path::Column::Name), Order::Asc)
            .order_by((store_path::Entity, store_path::Column::Hash), Order::Asc)
            .limit(max as u64);
        let rows = self.rows(&query, operation, hash.as_str()).await?;
        rows.iter()
            .map(|row| {
                let read = |e| DbError::query(operation, hash.as_str(), e);
                let referrer: String = row.try_get_by_index(0).map_err(read)?;
                let name: String = row.try_get_by_index(1).map_err(read)?;
                stored_store_path(&referrer, &name)
            })
            .collect()
    }

    async fn pushes_of(&self, hash: &StoreHash) -> Result<Vec<PathPush>, DbError> {
        let operation = "list the pushes of";
        let mut query = Query::select();
        query
            .column((device::Entity, device::Column::Name))
            .column((push::Entity, push::Column::PushedAt))
            .from(push::Entity)
            .join(
                JoinType::InnerJoin,
                device::Entity,
                Expr::col((device::Entity, device::Column::Id))
                    .equals((push::Entity, push::Column::DeviceId)),
            )
            .and_where(Expr::col((push::Entity, push::Column::RootHash)).eq(hash.as_str()))
            .order_by((push::Entity, push::Column::PushedAt), Order::Desc)
            .order_by((push::Entity, push::Column::Id), Order::Desc);
        let rows = self.rows(&query, operation, hash.as_str()).await?;
        rows.iter()
            .map(|row| {
                let read = |e| DbError::query(operation, hash.as_str(), e);
                Ok(PathPush {
                    device: device_name(row.try_get_by_index(0).map_err(read)?)?,
                    pushed_at: row.try_get_by_index(1).map_err(read)?,
                })
            })
            .collect()
    }

    async fn rows(
        &self,
        query: &SelectStatement,
        operation: &'static str,
        key: &str,
    ) -> Result<Vec<QueryResult>, DbError> {
        self.con
            .query_all(query)
            .await
            .map_err(|e| DbError::query(operation, key, e))
    }
}

const LIKE_ESCAPE: char = '\\';

/// `text` with `%`, `_` and the escape character itself made literal in a `LIKE` pattern.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | LIKE_ESCAPE) {
            escaped.push(LIKE_ESCAPE);
        }
        escaped.push(c);
    }
    escaped
}

fn device_name(name: String) -> Result<DeviceName, DbError> {
    name.parse()
        .map_err(|_| DbError::InvalidDeviceInDb { name })
}

fn stored_store_path(hash: &str, name: &str) -> Result<StorePath, DbError> {
    let basename = format!("{hash}-{name}");
    basename.parse().map_err(|_| DbError::InvalidStored {
        hash: hash.to_string(),
        column: "name",
        value: basename,
    })
}

fn read_summary(row: &QueryResult) -> Result<PathSummary, DbError> {
    let read = |e| DbError::query("read a found store path of", "the search", e);
    let hash: String = row.try_get_by_index(0).map_err(read)?;
    let name: String = row.try_get_by_index(1).map_err(read)?;
    let origin: String = row.try_get_by_index(2).map_err(read)?;
    let object_key: Option<String> = row.try_get_by_index(5).map_err(read)?;
    Ok(PathSummary {
        path: stored_store_path(&hash, &name)?,
        origin: Origin::parse(&origin).ok_or(DbError::InvalidOrigin { value: origin })?,
        nar_size: row.try_get_by_index(3).map_err(read)?,
        file_size: row.try_get_by_index(4).map_err(read)?,
        stored: object_key.is_some(),
        created_at: row.try_get_by_index(6).map_err(read)?,
        last_access_at: row.try_get_by_index(7).map_err(read)?,
    })
}

/// The counts of a push row, both or neither.
fn push_uploads(
    root: &str,
    paths: Option<i64>,
    nar_bytes: Option<i64>,
) -> Result<Option<PushUploads>, DbError> {
    let (Some(paths), Some(nar_bytes)) = (paths, nar_bytes) else {
        return Ok(None);
    };
    let count = |column, value: i64| {
        u64::try_from(value).map_err(|_| DbError::InvalidStored {
            hash: root.to_string(),
            column,
            value: value.to_string(),
        })
    };
    Ok(Some(PushUploads {
        paths: count("uploaded_paths", paths)?,
        nar_bytes: count("uploaded_nar_bytes", nar_bytes)?,
    }))
}
