//! The tables of the upload API: what a device announced (`upload_intent`), the roots it pushed
//! (`push`), the closure check of a push, and the batched writes of the upload filter.

use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroUsize;

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::sea_query::{
    Alias, CommonTableExpression, Expr, ExprTrait, Func, OnConflict, Query, SelectStatement,
    UnionType, WithClause,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    TransactionTrait,
};
use speichr_entity::{
    path_reference, pending_object, push, store_path, upload_intent, upstream_miss,
};
use speichr_protocol::{ContentAddress, NarHash, NarSize, StorePath, StorePathName};

use crate::paths::{finish, insert_path_rows, parse_stored_hash};
use crate::{
    DEFAULT_LOOKUP_CHUNK, Database, DbError, DeviceId, InvalidRecord, StoreHash, StorePathRecord,
};

const RECORD_PUSHES: &str = "record the pushes of";

/// Rows per insert of a batch: at most nine bound parameters each.
const INSERT_CHUNK: NonZeroUsize = NonZeroUsize::new(1000).expect("1000 is not zero");

/// What a device announced for a path that it is about to upload: the PUT is checked against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadIntent {
    pub hash: StoreHash,
    pub name: StorePathName,
    pub device: DeviceId,
    pub nar_hash: NarHash,
    pub nar_size: NarSize,
    pub references: Vec<StorePath>,
    pub deriver: Option<StorePath>,
    pub ca: Option<ContentAddress>,
    pub created_at: DateTime<Utc>,
}

/// A root path that a device pushed with a complete closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Push {
    pub device: DeviceId,
    pub root: StoreHash,
    pub pushed_at: DateTime<Utc>,
}

impl UploadIntent {
    fn row(&self) -> Result<upload_intent::ActiveModel, DbError> {
        let nar_size = i64::try_from(self.nar_size.get()).map_err(|_| DbError::InvalidIntent {
            hash: self.hash.to_string(),
            source: InvalidRecord::SizeTooLarge {
                field: "nar_size",
                value: self.nar_size.get(),
            },
        })?;
        let references: Vec<String> = self.references.iter().map(StorePath::basename).collect();
        Ok(upload_intent::ActiveModel {
            store_hash: Set(self.hash.to_string()),
            name: Set(self.name.to_string()),
            device_id: Set(self.device.raw()),
            nar_hash: Set(self.nar_hash.to_string()),
            nar_size: Set(nar_size),
            references: Set(references.join("\n")),
            deriver: Set(self.deriver.as_ref().map(StorePath::basename)),
            ca: Set(self.ca.as_ref().map(ToString::to_string)),
            created_at: Set(self.created_at.trunc_subsecs(6)),
        })
    }

    fn from_model(model: &upload_intent::Model) -> Result<Self, DbError> {
        let stored = |column, value: &str| DbError::InvalidStored {
            hash: model.store_hash.clone(),
            column,
            value: value.to_string(),
        };
        let parse = |column, value: &str| {
            value
                .parse::<StorePath>()
                .map_err(|_| stored(column, value))
        };
        let references = model
            .references
            .lines()
            .map(|line| parse("references", line))
            .collect::<Result<_, _>>()?;
        let nar_size = u64::try_from(model.nar_size)
            .ok()
            .and_then(NarSize::new)
            .ok_or_else(|| stored("nar_size", &model.nar_size.to_string()))?;
        Ok(Self {
            hash: parse_stored_hash(&model.store_hash, &model.store_hash, "store_hash")?,
            name: model
                .name
                .parse()
                .map_err(|_| stored("name", &model.name))?,
            references,
            device: DeviceId::from_raw(model.device_id),
            nar_hash: model
                .nar_hash
                .parse()
                .map_err(|_| stored("nar_hash", &model.nar_hash))?,
            nar_size,
            deriver: model
                .deriver
                .as_deref()
                .map(|deriver| parse("deriver", deriver))
                .transpose()?,
            ca: model
                .ca
                .as_deref()
                .map(|ca| ca.parse().map_err(|_| stored("ca", ca)))
                .transpose()?,
            created_at: model.created_at,
        })
    }
}

impl Database {
    /// Stores the intents, each replacing an older intent for the same path.
    pub async fn put_upload_intents(&self, intents: &[UploadIntent]) -> Result<(), DbError> {
        self.put_upload_intents_in_chunks(intents, INSERT_CHUNK)
            .await
    }

    /// Like [`Database::put_upload_intents`] with `chunk` rows per query.
    pub async fn put_upload_intents_in_chunks(
        &self,
        intents: &[UploadIntent],
        chunk: NonZeroUsize,
    ) -> Result<(), DbError> {
        for part in intents.chunks(chunk.get()) {
            let rows = part
                .iter()
                .map(UploadIntent::row)
                .collect::<Result<Vec<_>, _>>()?;
            upload_intent::Entity::insert_many(rows)
                .on_conflict(
                    OnConflict::column(upload_intent::Column::StoreHash)
                        .update_columns([
                            upload_intent::Column::Name,
                            upload_intent::Column::DeviceId,
                            upload_intent::Column::NarHash,
                            upload_intent::Column::NarSize,
                            upload_intent::Column::References,
                            upload_intent::Column::Deriver,
                            upload_intent::Column::Ca,
                            upload_intent::Column::CreatedAt,
                        ])
                        .to_owned(),
                )
                .exec_without_returning(&self.con)
                .await
                .map_err(|e| {
                    DbError::query(
                        "store the upload intents of",
                        &format!("{} store paths", part.len()),
                        e,
                    )
                })?;
        }
        Ok(())
    }

    pub async fn get_upload_intent(
        &self,
        hash: &StoreHash,
    ) -> Result<Option<UploadIntent>, DbError> {
        upload_intent::Entity::find_by_id(hash.as_str())
            .one(&self.con)
            .await
            .map_err(|e| DbError::query("read the upload intent of", hash.as_str(), e))?
            .map(|model| UploadIntent::from_model(&model))
            .transpose()
    }

    /// Records that the upstreams did not have the paths at `checked_at`, replacing older records.
    pub async fn record_misses(
        &self,
        hashes: &[StoreHash],
        checked_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        for chunk in hashes.chunks(INSERT_CHUNK.get()) {
            let rows = chunk.iter().map(|hash| upstream_miss::ActiveModel {
                store_hash: Set(hash.to_string()),
                checked_at: Set(checked_at.trunc_subsecs(6)),
            });
            upstream_miss::Entity::insert_many(rows)
                .on_conflict(
                    OnConflict::column(upstream_miss::Column::StoreHash)
                        .update_column(upstream_miss::Column::CheckedAt)
                        .to_owned(),
                )
                .exec_without_returning(&self.con)
                .await
                .map_err(|e| {
                    DbError::query(
                        "record the upstream misses of",
                        &format!("{} store paths", chunk.len()),
                        e,
                    )
                })?;
        }
        Ok(())
    }

    /// The hashes among `hashes` with a miss recorded after `since`.
    pub async fn fresh_misses(
        &self,
        hashes: &[StoreHash],
        since: DateTime<Utc>,
    ) -> Result<HashSet<StoreHash>, DbError> {
        let mut fresh = HashSet::new();
        for chunk in hashes.chunks(DEFAULT_LOOKUP_CHUNK.get()) {
            let found: Vec<String> = upstream_miss::Entity::find()
                .select_only()
                .column(upstream_miss::Column::StoreHash)
                .filter(upstream_miss::Column::StoreHash.is_in(chunk.iter().map(StoreHash::as_str)))
                .filter(upstream_miss::Column::CheckedAt.gt(since))
                .into_tuple()
                .all(&self.con)
                .await
                .map_err(|e| {
                    DbError::query(
                        "look up the upstream misses of",
                        &format!("{} store paths", chunk.len()),
                        e,
                    )
                })?;
            for hash in found {
                fresh.insert(parse_stored_hash(&hash, &hash, "store_hash")?);
            }
        }
        Ok(fresh)
    }

    /// Stores the path of a finished upload by `uploaded_by` and forgets its intent and its pending object in one
    /// transaction. Fails with [`DbError::AlreadyExists`], changing nothing, when the path is
    /// stored already.
    pub async fn commit_upload(
        &self,
        path: &StorePathRecord,
        pending_object_key: &str,
        uploaded_by: DeviceId,
    ) -> Result<(), DbError> {
        const OPERATION: &str = "store the uploaded path";
        let hash = path.hash.as_str();
        path.check().map_err(|source| DbError::InvalidPath {
            hash: hash.to_string(),
            source,
        })?;
        let txn = self
            .con
            .begin()
            .await
            .map_err(|e| DbError::query(OPERATION, hash, e))?;
        let stored = async {
            insert_path_rows(&txn, path, Some(uploaded_by)).await?;
            upload_intent::Entity::delete_by_id(hash)
                .exec(&txn)
                .await
                .map_err(|e| DbError::query("delete the upload intent of", hash, e))?;
            pending_object::Entity::delete_by_id(pending_object_key)
                .exec(&txn)
                .await
                .map_err(|e| DbError::query("remove the pending object", pending_object_key, e))?;
            Ok(())
        }
        .await;
        finish(txn, stored, OPERATION, hash).await
    }

    /// The paths that the stored paths among `roots` refer to, directly or through other stored
    /// paths, and that are not stored, sorted by hash. A root that is not stored is not part of
    /// the answer.
    pub async fn missing_in_closure(&self, roots: &[StoreHash]) -> Result<Vec<StorePath>, DbError> {
        let mut missing = BTreeSet::new();
        for chunk in roots.chunks(DEFAULT_LOOKUP_CHUNK.get()) {
            missing.extend(self.missing_below(chunk).await?);
        }
        missing
            .into_iter()
            .map(|(hash, name)| {
                let basename = format!("{hash}-{name}");
                basename.parse().map_err(|_| DbError::InvalidStored {
                    hash,
                    column: "reference_name",
                    value: basename,
                })
            })
            .collect()
    }

    /// The references of the stored paths reachable from `roots` that no stored path has.
    async fn missing_below(&self, roots: &[StoreHash]) -> Result<Vec<(String, String)>, DbError> {
        let query = WithClause::new()
            .recursive(true)
            .cte(closure_cte(stored_roots(roots)))
            .to_owned()
            .query(missing_references_query());
        let rows = self.con.query_all(&query).await.map_err(|e| {
            DbError::query(
                "list the missing paths of the closure of",
                &format!("{} root paths", roots.len()),
                e,
            )
        })?;
        let read = |e| DbError::query("read the missing paths of the closure of", "the roots", e);
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get_by_index::<String>(0).map_err(read)?,
                    row.try_get_by_index::<String>(1).map_err(read)?,
                ))
            })
            .collect()
    }

    /// Records one push of each root by the device at `now`, all or none. Each push claims the
    /// own paths of its root's closure that the device uploaded and no push claimed before, in
    /// the order of `roots`, and keeps their number and NAR bytes.
    pub async fn record_pushes(
        &self,
        device: DeviceId,
        roots: &[StoreHash],
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let key = format!("{} root paths", roots.len());
        let txn = self
            .con
            .begin()
            .await
            .map_err(|e| DbError::query(RECORD_PUSHES, &key, e))?;
        let recorded = async {
            let rest = record_claiming_pushes(&txn, device, roots, now).await?;
            record_plain_pushes(&txn, device, rest, now).await
        }
        .await;
        finish(txn, recorded, RECORD_PUSHES, &key).await
    }

    /// The pushes after `since`, oldest first.
    pub async fn pushes_since(&self, since: DateTime<Utc>) -> Result<Vec<Push>, DbError> {
        let rows = push::Entity::find()
            .filter(push::Column::PushedAt.gt(since))
            .order_by_asc(push::Column::Id)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("list the pushes after", &since.to_rfc3339(), e))?;
        rows.into_iter()
            .map(|row| {
                Ok(Push {
                    device: DeviceId::from_raw(row.device_id),
                    root: parse_stored_hash(&row.root_hash, &row.root_hash, "root_hash")?,
                    pushed_at: row.pushed_at,
                })
            })
            .collect()
    }
}

/// A push that brought nothing; a claim writes its counts afterwards.
fn push_row(device: DeviceId, root: &StoreHash, now: DateTime<Utc>) -> push::ActiveModel {
    push::ActiveModel {
        id: sea_orm::NotSet,
        device_id: Set(device.raw()),
        root_hash: Set(root.to_string()),
        pushed_at: Set(now.trunc_subsecs(6)),
        uploaded_paths: Set(Some(0)),
        uploaded_nar_bytes: Set(Some(0)),
    }
}

/// Pushes that bring nothing: the device has no unclaimed uploads left.
async fn record_plain_pushes(
    txn: &impl ConnectionTrait,
    device: DeviceId,
    roots: &[StoreHash],
    now: DateTime<Utc>,
) -> Result<(), DbError> {
    for chunk in roots.chunks(INSERT_CHUNK.get()) {
        let rows = chunk.iter().map(|root| push_row(device, root, now));
        push::Entity::insert_many(rows)
            .exec_without_returning(txn)
            .await
            .map_err(|e| {
                DbError::query(RECORD_PUSHES, &format!("{} root paths", roots.len()), e)
            })?;
    }
    Ok(())
}

/// One push per root, each claiming the unclaimed uploads of the device in its closure, while
/// there are any; returns the roots left, which bring nothing. Each check follows the write of a
/// push row, as SQLite needs a transaction that reads and writes to start with a write.
async fn record_claiming_pushes<'a>(
    txn: &impl ConnectionTrait,
    device: DeviceId,
    roots: &'a [StoreHash],
    now: DateTime<Utc>,
) -> Result<&'a [StoreHash], DbError> {
    let mut rest = roots;
    while let Some((root, tail)) = rest.split_first() {
        let push_id = push::Entity::insert(push_row(device, root, now))
            .exec(txn)
            .await
            .map_err(|e| DbError::query(RECORD_PUSHES, root.as_str(), e))?
            .last_insert_id;
        rest = tail;
        if !has_unclaimed_uploads(txn, device).await? {
            break;
        }
        if claim_uploads(txn, device, root, push_id).await? > 0 {
            count_claimed(txn, root, push_id).await?;
        }
    }
    Ok(rest)
}

async fn has_unclaimed_uploads(
    txn: &impl ConnectionTrait,
    device: DeviceId,
) -> Result<bool, DbError> {
    let found = store_path::Entity::find()
        .select_only()
        .column(store_path::Column::Id)
        .filter(store_path::Column::UploadedBy.eq(device.raw()))
        .filter(store_path::Column::PushId.is_null())
        .into_tuple::<i64>()
        .one(txn)
        .await
        .map_err(|e| {
            DbError::query(
                "look for unclaimed uploads of device",
                &device.raw().to_string(),
                e,
            )
        })?;
    Ok(found.is_some())
}

/// Marks the unclaimed uploads of `device` in the closure of `root` as brought by the push and
/// returns how many.
async fn claim_uploads(
    txn: &impl ConnectionTrait,
    device: DeviceId,
    root: &StoreHash,
    push_id: i64,
) -> Result<u64, DbError> {
    let reached = Query::select()
        .column(Alias::new(REACH_ID))
        .from(Alias::new(REACH))
        .to_owned();
    let claim = Query::update()
        .table(store_path::Entity)
        .value(store_path::Column::PushId, push_id)
        .and_where(Expr::col(store_path::Column::UploadedBy).eq(device.raw()))
        .and_where(Expr::col(store_path::Column::PushId).is_null())
        .and_where(Expr::col(store_path::Column::Id).in_subquery(reached))
        .to_owned();
    let query = WithClause::new()
        .recursive(true)
        .cte(closure_cte(stored_roots(std::slice::from_ref(root))))
        .to_owned()
        .query(claim);
    let claimed = txn
        .execute(&query)
        .await
        .map_err(|e| DbError::query("claim the uploads for the push of", root.as_str(), e))?;
    Ok(claimed.rows_affected())
}

/// Writes the number and NAR bytes of the paths the push claimed into its row.
async fn count_claimed(
    txn: &impl ConnectionTrait,
    root: &StoreHash,
    push_id: i64,
) -> Result<(), DbError> {
    let claimed = |value: Expr| {
        let select = Query::select()
            .expr(value)
            .from(store_path::Entity)
            .and_where(Expr::col(store_path::Column::PushId).eq(push_id))
            .to_owned();
        Expr::SubQuery(None, Box::new(select.into()))
    };
    let count = Query::update()
        .table(push::Entity)
        .value(
            push::Column::UploadedPaths,
            claimed(Expr::col(store_path::Column::Id).count()),
        )
        .value(
            push::Column::UploadedNarBytes,
            claimed(
                Func::coalesce([Expr::col(store_path::Column::NarSize).sum(), Expr::val(0)]).into(),
            ),
        )
        .and_where(Expr::col(push::Column::Id).eq(push_id))
        .to_owned();
    txn.execute(&count)
        .await
        .map_err(|e| DbError::query("count the uploads of the push of", root.as_str(), e))?;
    Ok(())
}

pub(crate) const REACH: &str = "reach";
pub(crate) const REACH_ID: &str = "id";

/// The ids of the stored paths among `roots`.
fn stored_roots(roots: &[StoreHash]) -> SelectStatement {
    Query::select()
        .column(store_path::Column::Id)
        .from(store_path::Entity)
        .and_where(Expr::col(store_path::Column::Hash).is_in(roots.iter().map(StoreHash::as_str)))
        .to_owned()
}

/// `reach (id)`: the ids of `seed` and of the stored paths they refer to, directly or through
/// other stored paths. Shared with the garbage collection, whose seed is the live roots.
pub(crate) fn closure_cte(mut seed: SelectStatement) -> CommonTableExpression {
    let step = Query::select()
        .column((store_path::Entity, store_path::Column::Id))
        .from(Alias::new(REACH))
        .inner_join(
            path_reference::Entity,
            Expr::col((path_reference::Entity, path_reference::Column::PathId))
                .equals((Alias::new(REACH), Alias::new(REACH_ID))),
        )
        .inner_join(
            store_path::Entity,
            Expr::col((store_path::Entity, store_path::Column::Hash)).equals((
                path_reference::Entity,
                path_reference::Column::ReferenceHash,
            )),
        )
        .to_owned();
    CommonTableExpression::new()
        .table_name(Alias::new(REACH))
        .columns([Alias::new(REACH_ID)])
        .query(seed.union(UnionType::Distinct, step).to_owned())
        .to_owned()
}

/// The references of the paths of `reach` that no stored path has, as hash and name.
fn missing_references_query() -> SelectStatement {
    let reached = Query::select()
        .column(Alias::new(REACH_ID))
        .from(Alias::new(REACH))
        .to_owned();
    Query::select()
        .distinct()
        .column((
            path_reference::Entity,
            path_reference::Column::ReferenceHash,
        ))
        .column((
            path_reference::Entity,
            path_reference::Column::ReferenceName,
        ))
        .from(path_reference::Entity)
        .left_join(
            store_path::Entity,
            Expr::col((store_path::Entity, store_path::Column::Hash)).equals((
                path_reference::Entity,
                path_reference::Column::ReferenceHash,
            )),
        )
        .and_where(
            Expr::col((path_reference::Entity, path_reference::Column::PathId))
                .in_subquery(reached),
        )
        .and_where(Expr::col((store_path::Entity, store_path::Column::Id)).is_null())
        .to_owned()
}
