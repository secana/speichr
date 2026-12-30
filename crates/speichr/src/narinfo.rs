//! The one place that converts between the rows of the database and the narinfo of the
//! protocol, and that maps a compression to the extension of the NAR URL.
//!
//! A client sees the stable URL `nar/<hash>.nar<extension>`, never the object key.

use std::fmt;

use chrono::{DateTime, Utc};
use speichr_db::Origin;
use speichr_db::{StoreHash, StorePathRecord};
use speichr_protocol::{Compression, FileSize, NarInfo, NarSize, StorePath};

/// A stored value that is not valid in a narinfo.
#[derive(Debug, thiserror::Error)]
#[error("the store path {hash} has an invalid {field}: {reason}")]
pub(crate) struct RecordError {
    hash: String,
    field: &'static str,
    reason: String,
}

impl RecordError {
    pub(crate) fn new(hash: &StoreHash, field: &'static str, reason: impl fmt::Display) -> Self {
        Self {
            hash: hash.to_string(),
            field,
            reason: reason.to_string(),
        }
    }
}

/// The extension of the NAR file served for a compression: `""`, `.xz`, `.zst`, `.bz2`, `.br`.
pub(crate) const fn nar_extension(compression: Compression) -> &'static str {
    match compression {
        Compression::None => "",
        Compression::Xz => ".xz",
        Compression::Zstd => ".zst",
        Compression::Bzip2 => ".bz2",
        Compression::Br => ".br",
    }
}

/// The stable URL of a NAR relative to the cache: `nar/<hash>.nar<extension>`.
pub(crate) fn nar_url(hash: impl fmt::Display, compression: Compression) -> String {
    format!("nar/{hash}.nar{}", nar_extension(compression))
}

/// The narinfo of a stored path, with the stable URL and the signatures as stored.
pub(crate) fn narinfo_from_record(record: &StorePathRecord) -> Result<NarInfo, RecordError> {
    let bad = |field, reason: &dyn fmt::Display| RecordError::new(&record.hash, field, reason);
    let store_path: StorePath = format!("{}-{}", record.hash, record.name)
        .parse()
        .map_err(|e| bad("name", &e))?;
    let compression: Compression = record
        .compression
        .parse()
        .map_err(|e| bad("compression", &e))?;
    let nar_size = u64::try_from(record.nar_size)
        .ok()
        .and_then(NarSize::new)
        .ok_or_else(|| bad("nar_size", &record.nar_size))?;
    Ok(NarInfo {
        url: nar_url(&record.hash, compression),
        compression,
        file_hash: optional(record, "file_hash", record.file_hash.as_deref(), str::parse)?,
        file_size: optional(record, "file_size", record.file_size, |size| {
            u64::try_from(size).map(FileSize::new)
        })?,
        nar_hash: record.nar_hash.parse().map_err(|e| bad("nar_hash", &e))?,
        nar_size,
        references: record.references.clone(),
        deriver: optional(record, "deriver", record.deriver.as_deref(), str::parse)?,
        signatures: record
            .signatures
            .iter()
            .map(|signature| signature.parse())
            .collect::<Result<_, _>>()
            .map_err(|e| bad("signatures", &e))?,
        ca: optional(record, "ca", record.ca.as_deref(), str::parse)?,
        store_path,
    })
}

/// Converts a stored value that may be unset; a value that does not convert names the path
/// and the field.
fn optional<S, T, E: fmt::Display>(
    record: &StorePathRecord,
    field: &'static str,
    value: Option<S>,
    convert: impl FnOnce(S) -> Result<T, E>,
) -> Result<Option<T>, RecordError> {
    value
        .map(convert)
        .transpose()
        .map_err(|e| RecordError::new(&record.hash, field, e))
}

/// Where a path comes from and where its NAR lies.
pub(crate) struct Placement {
    pub(crate) origin: Origin,
    pub(crate) object_key: Option<String>,
    pub(crate) upstream_url: Option<String>,
    /// Both `created_at` and `last_access_at` of the new row
    pub(crate) now: DateTime<Utc>,
}

/// The row of a path from its narinfo. The `URL` of the narinfo is not stored: clients get the
/// stable URL.
pub(crate) fn record_from_narinfo(
    info: &NarInfo,
    placement: Placement,
) -> Result<StorePathRecord, RecordError> {
    let hash = StoreHash::from(*info.store_path.hash());
    let size =
        |field, bytes: u64| i64::try_from(bytes).map_err(|e| RecordError::new(&hash, field, e));
    Ok(StorePathRecord {
        name: info.store_path.name().to_string(),
        origin: placement.origin,
        nar_hash: info.nar_hash.to_string(),
        nar_size: size("nar_size", info.nar_size.get())?,
        compression: info.compression.to_string(),
        file_hash: info.file_hash.map(|hash| hash.to_string()),
        file_size: info
            .file_size
            .map(|bytes| size("file_size", bytes.get()))
            .transpose()?,
        deriver: info.deriver.as_ref().map(StorePath::basename),
        ca: info.ca.as_ref().map(ToString::to_string),
        signatures: info.signatures.iter().map(ToString::to_string).collect(),
        object_key: placement.object_key,
        upstream_url: placement.upstream_url,
        references: info.references.clone(),
        created_at: placement.now,
        last_access_at: placement.now,
        hash,
    })
}
