use std::ops::{Range, RangeFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::{
    ClientOptions, GetOptions, GetRange, ObjectMeta as StoreMeta, ObjectStore, ObjectStoreExt,
};
use speichr_settings::S3;

use crate::error::{Operation, StorageError};
use crate::key::ObjectKey;
use crate::writer::{ObjectWriter, PartSize};

/// S3 rejects every part but the last below this size.
const S3_MIN_PART_SIZE: usize = 5 * 1024 * 1024;

/// A byte range of an object. The end is exclusive and may lie beyond the object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    Bounded { start: u64, end: u64 },
    From { start: u64 },
}

impl From<Range<u64>> for ByteRange {
    fn from(range: Range<u64>) -> Self {
        Self::Bounded {
            start: range.start,
            end: range.end,
        }
    }
}

impl From<RangeFrom<u64>> for ByteRange {
    fn from(range: RangeFrom<u64>) -> Self {
        Self::From { start: range.start }
    }
}

impl ByteRange {
    fn start(self) -> u64 {
        match self {
            Self::Bounded { start, .. } | Self::From { start } => start,
        }
    }

    fn is_empty(self) -> bool {
        matches!(self, Self::Bounded { start, end } if start >= end)
    }

    fn to_get_range(self) -> GetRange {
        match self {
            Self::Bounded { start, end } => GetRange::Bounded(start..end),
            Self::From { start } => GetRange::Offset(start),
        }
    }
}

/// What `head` knows about an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectMeta {
    pub size: u64,
}

/// An object found by `list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEntry {
    pub key: ObjectKey,
    pub size: u64,
}

/// The result of `get`: the bytes of `range`, out of an object of `size` bytes in total.
pub struct StoredObject {
    pub size: u64,
    pub range: Range<u64>,
    pub stream: BoxStream<'static, Result<Bytes, StorageError>>,
}

/// Objects by key on the local disk, in S3 or in memory (tests). The backends differ only in
/// how the store is built, so this is one type over `object_store`, not a trait with one
/// implementation per backend: tests run the same code on `InMemory` and the real backends.
#[derive(Debug, Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    part_size: PartSize,
    /// The root directory of the local disk backend, which reads through its own fast path.
    local: Option<PathBuf>,
    /// True for the S3 backend: reads are coalesced into larger chunks.
    s3: bool,
}

impl Storage {
    pub fn in_memory(part_size: PartSize) -> Self {
        Self::new(Arc::new(InMemory::new()), part_size, None, false)
    }

    /// Stores below `dir`, which is created when missing.
    pub fn local(dir: &Path, part_size: PartSize) -> Result<Self, StorageError> {
        let setup = |source: Box<dyn std::error::Error + Send + Sync>| StorageError::Setup {
            target: dir.display().to_string(),
            source,
        };
        std::fs::create_dir_all(dir).map_err(|source| setup(Box::new(source)))?;
        // fsync: the narinfo is committed right after `complete`, so a power loss must not
        // leave it pointing at a truncated object
        let store = LocalFileSystem::new_with_prefix(dir)
            .map_err(|source| setup(Box::new(source)))?
            .with_fsync(true)
            .with_automatic_cleanup(true);
        let root = dir
            .canonicalize()
            .map_err(|source| setup(Box::new(source)))?;
        Ok(Self::new(Arc::new(store), part_size, Some(root), false))
    }

    /// Stores in the bucket of `settings`, with path style addressing (rustfs, `MinIO`).
    pub fn s3(settings: &S3, part_size: PartSize) -> Result<Self, StorageError> {
        let setup = |source: Box<dyn std::error::Error + Send + Sync>| StorageError::Setup {
            target: format!("s3 bucket {}", settings.bucket),
            source,
        };
        let (Some(access_key), Some(secret_key)) = (&settings.access_key, &settings.secret_key)
        else {
            return Err(setup(
                "s3.access_key and s3.secret_key must both be set".into(),
            ));
        };
        if part_size.bytes() < S3_MIN_PART_SIZE {
            return Err(setup(
                format!(
                    "the part size {} is below the S3 minimum of {S3_MIN_PART_SIZE} bytes",
                    part_size.bytes()
                )
                .into(),
            ));
        }
        // No timeout for a whole request: it would cut the transfer of a large NAR to a slow
        // client. The read timeout ends a transfer that stalls.
        let options = ClientOptions::new()
            .with_connect_timeout(Duration::from_secs(settings.connect_timeout_seconds.0))
            .with_timeout_disabled()
            .with_read_timeout(Duration::from_secs(settings.read_timeout_seconds.0))
            // HTTP/1, the `object_store` default: measured against rustfs, HTTP/2 cuts the body
            // into 16 KiB frames (its default frame size) and reads slower, which is why
            // `object_store` defaults to HTTP/1 (arrow-rs#5194). Allowing HTTP/2 also changes
            // nothing for an endpoint without TLS, where ALPN never happens.
            .with_allow_http(settings.allow_http);
        let mut builder = AmazonS3Builder::new()
            .with_bucket_name(&settings.bucket)
            .with_virtual_hosted_style_request(false)
            .with_access_key_id(access_key)
            .with_secret_access_key(secret_key.expose())
            .with_unsigned_payload(settings.unsigned_payload)
            .with_client_options(options);
        if let Some(endpoint) = &settings.endpoint {
            builder = builder.with_endpoint(endpoint);
        }
        if let Some(region) = &settings.region {
            builder = builder.with_region(region);
        }
        let store = builder.build().map_err(|source| setup(Box::new(source)))?;
        Ok(Self::new(Arc::new(store), part_size, None, true))
    }

    fn new(
        store: Arc<dyn ObjectStore>,
        part_size: PartSize,
        local: Option<PathBuf>,
        s3: bool,
    ) -> Self {
        Self {
            store,
            part_size,
            local,
            s3,
        }
    }

    /// Reads an object or a range of it. A missing object is [`StorageError::NotFound`].
    pub async fn get(
        &self,
        key: &ObjectKey,
        range: Option<ByteRange>,
    ) -> Result<StoredObject, StorageError> {
        if range.is_some_and(ByteRange::is_empty) {
            return Err(StorageError::EmptyRange { key: key.clone() });
        }

        // Fast path for local disk: read with large chunks, batched per blocking task.
        if let Some(root) = &self.local {
            return Self::get_local(root, key, range).await;
        }

        let options = GetOptions {
            range: range.map(ByteRange::to_get_range),
            ..GetOptions::default()
        };
        let result = match self.store.get_opts(&key.path(), options).await {
            Ok(result) => result,
            Err(source) => return Err(self.get_error(key, range, source).await),
        };
        let size = result.meta.size;
        let range = result.range.clone();
        let stream_key = key.clone();
        let stream = result
            .into_stream()
            .map_err(move |source| StorageError::backend(Operation::Read, &stream_key, source))
            .boxed();
        // S3 returns network-sized chunks that vary wildly (36 B to 192 KiB).
        // Coalesce them into larger chunks to reduce per-chunk overhead in
        // the HTTP response body.
        let stream = if self.s3 {
            crate::coalesce::coalesce(stream, crate::coalesce::TARGET_CHUNK_SIZE)
        } else {
            stream
        };
        Ok(StoredObject {
            size,
            range,
            stream,
        })
    }

    /// Reads from the local disk using the fast path with large chunks. The file is opened and
    /// its range resolved on a blocking thread, so the runtime thread never waits for the disk.
    async fn get_local(
        root: &Path,
        key: &ObjectKey,
        range: Option<ByteRange>,
    ) -> Result<StoredObject, StorageError> {
        let opened = crate::local_read::open(root.join(key.as_str()), key, range).await?;
        let size = opened.size;
        let range = opened.range.clone();
        Ok(StoredObject {
            size,
            range,
            stream: crate::local_read::read_file(opened, key.clone()),
        })
    }

    async fn get_error(
        &self,
        key: &ObjectKey,
        range: Option<ByteRange>,
        source: object_store::Error,
    ) -> StorageError {
        if matches!(source, object_store::Error::NotFound { .. }) {
            return StorageError::NotFound { key: key.clone() };
        }
        // The backends report an unsatisfiable range in different ways: ask for the size.
        if let Some(range) = range
            && let Ok(Some(meta)) = self.head(key).await
            && range.start() >= meta.size
        {
            return StorageError::RangeNotSatisfiable {
                key: key.clone(),
                start: range.start(),
                size: meta.size,
            };
        }
        StorageError::backend(Operation::Get, key, source)
    }

    pub async fn head(&self, key: &ObjectKey) -> Result<Option<ObjectMeta>, StorageError> {
        match self.store.head(&key.path()).await {
            Ok(meta) => Ok(Some(ObjectMeta { size: meta.size })),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(source) => Err(StorageError::backend(Operation::Head, key, source)),
        }
    }

    /// Starts a multipart upload; the object appears at `key` when the writer completes.
    pub async fn put(&self, key: &ObjectKey) -> Result<ObjectWriter, StorageError> {
        let upload = self
            .store
            .put_multipart(&key.path())
            .await
            .map_err(|source| StorageError::backend(Operation::Put, key, source))?;
        Ok(ObjectWriter::new(key.clone(), upload, self.part_size))
    }

    /// Deletes an object; a missing object is not an error.
    pub async fn delete(&self, key: &ObjectKey) -> Result<(), StorageError> {
        match self.store.delete(&key.path()).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(source) => Err(StorageError::backend(Operation::Delete, key, source)),
        }
    }

    /// Fails when the storage does not answer or its S3 bucket does not exist. A `head` cannot
    /// tell: S3 answers it for a key in a missing bucket like for a missing object, but refuses
    /// a listing. A missing local directory lists as empty and passes: the next write creates
    /// it again.
    pub async fn check(&self, probe: &ObjectKey) -> Result<(), StorageError> {
        self.store
            .list_with_delimiter(Some(&probe.path()))
            .await
            .map(|_| ())
            .map_err(|source| StorageError::List {
                prefix: probe.to_string(),
                source,
            })
    }

    /// The objects below `prefix` (a whole segment, not a string prefix), or all without one.
    pub fn list(
        &self,
        prefix: Option<&ObjectKey>,
    ) -> BoxStream<'static, Result<ObjectEntry, StorageError>> {
        let described = prefix.map_or_else(|| "the root".to_owned(), ToString::to_string);
        self.store
            .list(prefix.map(ObjectKey::path).as_ref())
            .map(move |listed| match listed {
                Ok(meta) => entry(&meta),
                Err(source) => Err(StorageError::List {
                    prefix: described.clone(),
                    source,
                }),
            })
            .boxed()
    }
}

fn entry(meta: &StoreMeta) -> Result<ObjectEntry, StorageError> {
    let name = meta.location.to_string();
    let key = ObjectKey::new(name).map_err(|source| StorageError::ForeignName { source })?;
    Ok(ObjectEntry {
        key,
        size: meta.size,
    })
}
