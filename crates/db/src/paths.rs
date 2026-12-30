use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroUsize;

use chrono::SubsecRound;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use speichr_entity::{path_reference, store_path};
use speichr_protocol::{FileHash, FileSize, StorePath};

use crate::{
    DEFAULT_LOOKUP_CHUNK, Database, DbError, DeviceId, InvalidRecord, Origin, StoreHash,
    StorePathRecord, StoredBytes, StoredObject, StoredTotals,
};

/// Reference rows per insert: three bound parameters each.
const REFERENCE_INSERT_CHUNK: usize = 1000;

impl Database {
    /// Inserts the path and its references in one transaction. Fails with
    /// [`DbError::AlreadyExists`] if the hash is stored, leaving it unchanged.
    pub async fn insert_path(&self, path: &StorePathRecord) -> Result<(), DbError> {
        let hash = path.hash.as_str();
        path.check().map_err(|source| DbError::InvalidPath {
            hash: hash.to_string(),
            source,
        })?;
        let txn = self
            .con
            .begin()
            .await
            .map_err(|e| DbError::query("insert the store path", hash, e))?;
        let inserted = insert_path_rows(&txn, path, None).await;
        finish(txn, inserted, "insert the store path", hash).await
    }

    /// The path with its references, sorted, or `None` if it is not stored.
    pub async fn get_path(&self, hash: &StoreHash) -> Result<Option<StorePathRecord>, DbError> {
        // One left join, not a second query for the references: a narinfo is the most frequent
        // read of the server, and almost all of its cost is the query
        let mut found = store_path::Entity::find()
            .filter(store_path::Column::Hash.eq(hash.as_str()))
            .find_with_related(path_reference::Entity)
            .order_by_asc(path_reference::Column::ReferenceHash)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("read the store path", hash.as_str(), e))?;
        let Some((model, references)) = found.pop() else {
            return Ok(None);
        };
        record_from_rows(model, &references).map(Some)
    }

    /// The origin, compression and object key of the path, or `None` if it is not stored. One query,
    /// without the references.
    pub async fn get_object(&self, hash: &StoreHash) -> Result<Option<StoredObject>, DbError> {
        let row: Option<(String, String, Option<String>)> = store_path::Entity::find()
            .select_only()
            .column(store_path::Column::Origin)
            .column(store_path::Column::Compression)
            .column(store_path::Column::ObjectKey)
            .filter(store_path::Column::Hash.eq(hash.as_str()))
            .into_tuple()
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("read the object of the store path", hash.as_str(), e))?;
        row.map(|(origin, compression, object_key)| {
            Ok(StoredObject {
                origin: Origin::parse(&origin).ok_or(DbError::InvalidOrigin { value: origin })?,
                compression,
                object_key,
            })
        })
        .transpose()
    }

    /// The hashes of `hashes` that are stored, in as few queries as the chunk
    /// size of [`DEFAULT_LOOKUP_CHUNK`] allows.
    pub async fn existing_hashes(
        &self,
        hashes: &[StoreHash],
    ) -> Result<HashSet<StoreHash>, DbError> {
        self.existing_hashes_in_chunks(hashes, DEFAULT_LOOKUP_CHUNK)
            .await
    }

    /// Like [`Database::existing_hashes`] with `chunk` hashes per query.
    pub async fn existing_hashes_in_chunks(
        &self,
        hashes: &[StoreHash],
        chunk: NonZeroUsize,
    ) -> Result<HashSet<StoreHash>, DbError> {
        let mut existing = HashSet::new();
        for part in hashes.chunks(chunk.get()) {
            let found: Vec<String> = store_path::Entity::find()
                .select_only()
                .column(store_path::Column::Hash)
                .filter(store_path::Column::Hash.is_in(part.iter().map(StoreHash::as_str)))
                .into_tuple()
                .all(&self.con)
                .await
                .map_err(|e| {
                    DbError::query("look up", &format!("{} store path hashes", part.len()), e)
                })?;
            for hash in found {
                existing.insert(parse_stored_hash(&hash, &hash, "hash")?);
            }
        }
        Ok(existing)
    }

    /// The sum of `file_size` of the paths that have an object key, per origin.
    pub async fn stored_bytes(&self) -> Result<StoredBytes, DbError> {
        Ok(self.stored_totals().await?.bytes)
    }

    /// The bytes and the number of the paths that have an object key, per origin, in one query.
    pub async fn stored_totals(&self) -> Result<StoredTotals, DbError> {
        let sums: Vec<(String, i64, i64)> = store_path::Entity::find()
            .select_only()
            .column(store_path::Column::Origin)
            .column_as(
                Expr::expr(Func::cast_as(
                    Func::coalesce([
                        Expr::col(store_path::Column::FileSize).sum(),
                        Expr::value(0),
                    ]),
                    Alias::new("bigint"),
                )),
                "bytes",
            )
            .column_as(Expr::col(store_path::Column::Hash).count(), "paths")
            .filter(store_path::Column::ObjectKey.is_not_null())
            .group_by(store_path::Column::Origin)
            .into_tuple()
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("sum the stored bytes of", "every origin", e))?;

        let mut totals = StoredTotals::default();
        for (origin, bytes, paths) in sums {
            match Origin::parse(&origin) {
                Some(Origin::Own) => {
                    totals.bytes.own = bytes;
                    totals.paths.own = paths;
                }
                Some(Origin::Upstream) => {
                    totals.bytes.upstream = bytes;
                    totals.paths.upstream = paths;
                }
                None => {
                    return Err(DbError::InvalidOrigin { value: origin });
                }
            }
        }
        Ok(totals)
    }

    /// Names the stored object of an upstream path and records the hash and size of the file as
    /// stored, in one statement. The narinfo of an upstream copy may state a stale `FileHash` and
    /// `FileSize` (they are not signed); the row then holds the real values.
    pub async fn commit_fetched_object(
        &self,
        hash: &StoreHash,
        object_key: &str,
        file_hash: &FileHash,
        file_size: FileSize,
    ) -> Result<(), DbError> {
        let operation = "commit the fetched object of";
        let file_size = i64::try_from(file_size.get()).map_err(|_| DbError::InvalidPath {
            hash: hash.to_string(),
            source: InvalidRecord::SizeTooLarge {
                field: "file_size",
                value: file_size.get(),
            },
        })?;
        let updated = store_path::Entity::update_many()
            .col_expr(store_path::Column::ObjectKey, Expr::value(object_key))
            .col_expr(
                store_path::Column::FileHash,
                Expr::value(file_hash.to_string()),
            )
            .col_expr(store_path::Column::FileSize, Expr::value(file_size))
            .filter(store_path::Column::Hash.eq(hash.as_str()))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query(operation, hash.as_str(), e))?;
        if updated.rows_affected == 0 {
            return Err(DbError::NotFound {
                operation,
                hash: hash.to_string(),
            });
        }
        Ok(())
    }

    /// Sets the object key of the path, or clears it with `None`.
    pub async fn set_object_key(
        &self,
        hash: &StoreHash,
        object_key: Option<&str>,
    ) -> Result<(), DbError> {
        let operation = "set the object key of";
        let updated = store_path::Entity::update_many()
            .col_expr(store_path::Column::ObjectKey, Expr::value(object_key))
            .filter(store_path::Column::Hash.eq(hash.as_str()))
            .exec(&self.con)
            .await
            .map_err(|e| DbError::query(operation, hash.as_str(), e))?;
        if updated.rows_affected == 0 {
            return Err(DbError::NotFound {
                operation,
                hash: hash.to_string(),
            });
        }
        Ok(())
    }
}

/// Ends the transaction: it is applied when `result` is `Ok`, else rolled back and the error
/// returned.
pub(crate) async fn finish(
    txn: DatabaseTransaction,
    result: Result<(), DbError>,
    operation: &'static str,
    key: &str,
) -> Result<(), DbError> {
    match result {
        Ok(()) => txn
            .commit()
            .await
            .map_err(|e| DbError::query(operation, key, e)),
        Err(e) => {
            // An explicit rollback frees SQLite's write lock right away
            if let Err(rollback) = txn.rollback().await {
                tracing::warn!("cannot roll back the transaction to {operation} {key}: {rollback}");
            }
            Err(e)
        }
    }
}

/// Inserts the row and its references; `uploaded_by` is the device of an upload.
pub(crate) async fn insert_path_rows(
    txn: &impl ConnectionTrait,
    path: &StorePathRecord,
    uploaded_by: Option<DeviceId>,
) -> Result<(), DbError> {
    let hash = path.hash.as_str();
    let row = store_path_row(path, uploaded_by)
        .insert(txn)
        .await
        .map_err(|e| insert_error(hash, e))?;

    // One row per referenced hash; a path without a stored target still has its name
    let references: BTreeMap<String, &StorePath> = path
        .references
        .iter()
        .map(|reference| (reference.hash().to_string(), reference))
        .collect();
    let mut references = references.into_iter().peekable();
    while references.peek().is_some() {
        let rows = references
            .by_ref()
            .take(REFERENCE_INSERT_CHUNK)
            .map(|(hash, reference)| path_reference::ActiveModel {
                path_id: Set(row.id),
                reference_hash: Set(hash),
                reference_name: Set(reference.name().to_string()),
            });
        path_reference::Entity::insert_many(rows)
            .exec(txn)
            .await
            .map_err(|e| DbError::query("insert the references of", hash, e))?;
    }
    Ok(())
}

fn insert_error(hash: &str, error: sea_orm::DbErr) -> DbError {
    match error.sql_err() {
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_)) => DbError::AlreadyExists {
            hash: hash.to_string(),
        },
        _ => DbError::query("insert the store path", hash, error),
    }
}

fn store_path_row(
    path: &StorePathRecord,
    uploaded_by: Option<DeviceId>,
) -> store_path::ActiveModel {
    store_path::ActiveModel {
        id: sea_orm::NotSet,
        hash: Set(path.hash.to_string()),
        name: Set(path.name.clone()),
        origin: Set(path.origin.as_str().to_string()),
        nar_hash: Set(path.nar_hash.clone()),
        nar_size: Set(path.nar_size),
        compression: Set(path.compression.clone()),
        file_hash: Set(path.file_hash.clone()),
        file_size: Set(path.file_size),
        deriver: Set(path.deriver.clone()),
        ca: Set(path.ca.clone()),
        signatures: Set(path.signatures.join("\n")),
        object_key: Set(path.object_key.clone()),
        upstream_url: Set(path.upstream_url.clone()),
        created_at: Set(path.created_at.trunc_subsecs(6)),
        last_access_at: Set(path.last_access_at.trunc_subsecs(6)),
        uploaded_by: Set(uploaded_by.map(DeviceId::raw)),
        push_id: Set(None),
    }
}

fn record_from_rows(
    model: store_path::Model,
    references: &[path_reference::Model],
) -> Result<StorePathRecord, DbError> {
    let hash = parse_stored_hash(&model.hash, &model.hash, "hash")?;
    let origin = Origin::parse(&model.origin).ok_or_else(|| DbError::InvalidStored {
        hash: model.hash.clone(),
        column: "origin",
        value: model.origin.clone(),
    })?;
    let references = references
        .iter()
        .map(|r| parse_stored_reference(r, &model.hash))
        .collect::<Result<_, _>>()?;
    Ok(StorePathRecord {
        hash,
        name: model.name,
        origin,
        nar_hash: model.nar_hash,
        nar_size: model.nar_size,
        compression: model.compression,
        file_hash: model.file_hash,
        file_size: model.file_size,
        deriver: model.deriver,
        ca: model.ca,
        signatures: model.signatures.lines().map(str::to_string).collect(),
        object_key: model.object_key,
        upstream_url: model.upstream_url,
        references,
        created_at: model.created_at,
        last_access_at: model.last_access_at,
    })
}

pub(crate) fn parse_stored_hash(
    value: &str,
    path_hash: &str,
    column: &'static str,
) -> Result<StoreHash, DbError> {
    value.parse().map_err(|_| DbError::InvalidStored {
        hash: path_hash.to_string(),
        column,
        value: value.to_string(),
    })
}

fn parse_stored_reference(
    reference: &path_reference::Model,
    path_hash: &str,
) -> Result<StorePath, DbError> {
    let basename = format!("{}-{}", reference.reference_hash, reference.reference_name);
    basename.parse().map_err(|_| DbError::InvalidStored {
        hash: path_hash.to_string(),
        column: "reference_name",
        value: basename,
    })
}
