//! The first request for the NAR of an upstream path: one fetch per path streams the NAR from
//! the upstream to the client and into the storage at the same time, and commits it only when
//! the decompressed NAR matches the signed `NarHash` and `NarSize`. `FileHash` and `FileSize` of
//! the narinfo are not signed and only inform: the real values of the stored file go into the
//! row. Concurrent requests wait for that fetch.
//!
//! The fetch runs in its own task, so a client that disconnects does not cancel it. The client
//! never receives the last chunk before the check: a NAR that fails it ends as an incomplete
//! body, never as a complete one.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use reqwest::Url;
use sha2::{Digest, Sha256};
use speichr_db::{DbError, PendingObject, StoreHash, StorePathRecord};
use speichr_protocol::{Compression, FileHash, FileSize, NarHash, Sha256Hash};
use speichr_settings::ByteSize;
use speichr_storage::{ObjectKey, ObjectWriter, StorageError};
use tokio::sync::{mpsc, watch};
use tracing::warn;

use crate::AppState;
use crate::failure::Failure;
use crate::metrics::NarFetch;
use crate::nar_decode::{NarCheck, NarTooLong};
use crate::narinfo::RecordError;
use crate::object_write;
use crate::upstream::{NarDownload, UpstreamError};

/// Chunks that wait for a slow client before the fetch waits for it.
const CLIENT_BUFFER: usize = 4;

/// What a client of the fetch receives: the NAR in chunks, or the error that ends it.
pub(crate) type ClientStream = mpsc::Receiver<Result<Bytes, io::Error>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The object is committed and the row names it
    Stored,
    Failed,
}

/// What a request that starts the fetch does with the bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Delivery {
    /// Streams them to the client as they arrive
    Stream,
    /// Waits for the fetch like every other request, then reads the stored object (a `Range`
    /// request, which needs the object)
    Wait,
}

/// How a request takes part in the fetch of a NAR.
pub(crate) enum Joined {
    /// This request started the fetch and streams its bytes
    Leader(ClientStream),
    /// A fetch is running; wait for its outcome, then read the stored object
    Follower(watch::Receiver<Option<Outcome>>),
}

type Flights = Arc<Mutex<HashMap<StoreHash, Arc<watch::Sender<Option<Outcome>>>>>>;

/// The running fetches, one per store hash.
#[derive(Debug, Clone, Default)]
pub(crate) struct NarFetches {
    flights: Flights,
}

impl NarFetches {
    /// Joins the fetch of the NAR of `record` or starts it. With [`Delivery::Stream`] the request
    /// that starts the fetch streams the bytes; every other request waits.
    ///
    /// The fetch task is spawned right after the registration, so a request that goes away
    /// cannot leave the registration behind with nobody to finish it.
    pub(crate) fn join_or_start(
        &self,
        state: &AppState,
        record: &StorePathRecord,
        delivery: Delivery,
    ) -> Result<Joined, Failure> {
        let source = NarSource::from_record(record, state.upstreams().compressed_margin())?;
        let flight = match self.begin(&record.hash) {
            Begin::Running(follower) => return Ok(Joined::Follower(follower)),
            Begin::Started(flight) => flight,
        };
        let (client, joined) = match delivery {
            Delivery::Stream => {
                let (client, stream) = mpsc::channel(CLIENT_BUFFER);
                (Some(client), Joined::Leader(stream))
            }
            Delivery::Wait => (None, Joined::Follower(flight.sender.subscribe())),
        };
        tokio::spawn(
            Fetch {
                state: state.clone(),
                source,
                flight,
                client,
            }
            .run(),
        );
        Ok(joined)
    }

    fn begin(&self, hash: &StoreHash) -> Begin {
        let mut flights = lock(&self.flights);
        if let Some(running) = flights.get(hash) {
            return Begin::Running(running.subscribe());
        }
        let (sender, _) = watch::channel(None);
        let sender = Arc::new(sender);
        flights.insert(hash.clone(), Arc::clone(&sender));
        Begin::Started(Flight {
            hash: hash.clone(),
            flights: Arc::clone(&self.flights),
            sender,
            published: false,
        })
    }

    /// How many requests wait for the running fetch of `hash`.
    #[cfg(feature = "test-support")]
    pub(crate) fn waiting(&self, hash: &StoreHash) -> usize {
        lock(&self.flights)
            .get(hash)
            .map_or(0, |sender| sender.receiver_count())
    }
}

fn lock(
    flights: &Flights,
) -> MutexGuard<'_, HashMap<StoreHash, Arc<watch::Sender<Option<Outcome>>>>> {
    // The map is consistent after every single operation, even if a holder panicked
    flights.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Begin {
    Running(watch::Receiver<Option<Outcome>>),
    Started(Flight),
}

/// The registration of a running fetch. It publishes the outcome and leaves the registry when
/// the fetch ends, also when its task panics (`Failed`).
struct Flight {
    hash: StoreHash,
    flights: Flights,
    sender: Arc<watch::Sender<Option<Outcome>>>,
    published: bool,
}

impl Flight {
    fn publish(&mut self, outcome: Outcome) {
        if self.published {
            return;
        }
        self.published = true;
        lock(&self.flights).remove(&self.hash);
        self.sender.send_replace(Some(outcome));
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.publish(Outcome::Failed);
    }
}

/// Waits for the outcome of a fetch; a fetch that vanished failed.
pub(crate) async fn outcome(mut follower: watch::Receiver<Option<Outcome>>) -> Outcome {
    match follower.wait_for(Option::is_some).await {
        Ok(outcome) => outcome.unwrap_or(Outcome::Failed),
        Err(_) => Outcome::Failed,
    }
}

/// What the row says about the NAR to fetch.
struct NarSource {
    hash: StoreHash,
    url: Url,
    compression: Compression,
    /// Signed
    nar_hash: NarHash,
    /// Signed
    nar_size: u64,
    /// Not signed: only compared with the real values
    file_hash: FileHash,
    file_size: u64,
    /// Room for framing and incompressible data on top of `NarSize` in the bound of the
    /// compressed file
    compressed_margin: ByteSize,
}

impl NarSource {
    /// The most bytes the compressed file may have: `NarSize` plus a quarter and the margin for
    /// incompressible data and framing (a compressor expands its input by well under a quarter,
    /// and a megabyte covers headers). The `FileSize` of the narinfo is not signed and does not
    /// raise it. The decompressed NAR is bounded by `NarSize` itself, so this only stops a file
    /// that never ends.
    fn file_limit(&self) -> u64 {
        self.nar_size
            .saturating_add(self.nar_size / 4)
            .saturating_add(self.compressed_margin.0)
    }

    fn from_record(
        record: &StorePathRecord,
        compressed_margin: ByteSize,
    ) -> Result<Self, RecordError> {
        let bad =
            |field, reason: &dyn std::fmt::Display| RecordError::new(&record.hash, field, reason);
        let url = record
            .upstream_url
            .as_deref()
            .ok_or_else(|| bad("upstream_url", &"unset"))?
            .parse()
            .map_err(|e| bad("upstream_url", &e))?;
        let compression = record
            .compression
            .parse()
            .map_err(|e| bad("compression", &e))?;
        let nar_hash = record.nar_hash.parse().map_err(|e| bad("nar_hash", &e))?;
        let nar_size = u64::try_from(record.nar_size).map_err(|e| bad("nar_size", &e))?;
        let file_hash = record
            .file_hash
            .as_deref()
            .ok_or_else(|| bad("file_hash", &"unset"))?
            .parse()
            .map_err(|e| bad("file_hash", &e))?;
        let file_size = record
            .file_size
            .and_then(|size| u64::try_from(size).ok())
            .ok_or_else(|| bad("file_size", &"unset or negative"))?;
        Ok(Self {
            hash: record.hash.clone(),
            url,
            compression,
            nar_hash,
            nar_size,
            file_hash,
            file_size,
            compressed_margin,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum FetchError {
    #[error(transparent)]
    Upstream(#[from] UpstreamError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(
        "the file of {hash} is longer than {limit} bytes, the bound derived from the NarSize of its narinfo"
    )]
    FileTooLong { hash: StoreHash, limit: u64 },
    #[error("the NAR of {hash} is longer than the NarSize {expected} of its narinfo")]
    NarTooLong { hash: StoreHash, expected: u64 },
    #[error("cannot decompress the {compression} file of {hash}: {source}")]
    Decompress {
        hash: StoreHash,
        compression: Compression,
        source: io::Error,
    },
    #[error("the NAR of {hash} has {actual} bytes, the NarSize of its narinfo is {expected}")]
    SizeMismatch {
        hash: StoreHash,
        expected: u64,
        actual: u64,
    },
    #[error("the NAR of {hash} does not match the NarHash {expected} of its narinfo")]
    HashMismatch { hash: StoreHash, expected: NarHash },
}

/// A NAR that passed the check: the last chunk the client does not have yet, and the real hash
/// and size of the file as stored.
struct Checked {
    last: Option<Bytes>,
    file_hash: FileHash,
    file_size: u64,
}

struct Fetch {
    state: AppState,
    source: NarSource,
    flight: Flight,
    /// The client that started the fetch; `None` once it is gone
    client: Option<mpsc::Sender<Result<Bytes, io::Error>>>,
}

impl Fetch {
    async fn run(mut self) {
        if let Err(error) = self.fetch().await {
            warn!(hash = %self.source.hash, %error, "cannot fetch the NAR from the upstream");
            self.flight.publish(Outcome::Failed);
            self.send(Err(io::Error::other(error.to_string()))).await;
        }
    }

    /// Fetches and commits the NAR, and publishes the outcome as soon as the object is stored,
    /// before the last chunk goes to the client.
    async fn fetch(&mut self) -> Result<(), FetchError> {
        // A fetch that finished just before this one registered has stored the object. The
        // client that started this fetch finds it through the row.
        let stored = self.state.db().get_object(&self.source.hash).await?;
        if stored.is_some_and(|stored| stored.object_key.is_some()) {
            self.flight.publish(Outcome::Stored);
            return Ok(());
        }
        let started = tokio::time::Instant::now();
        let fetched = self.download_and_commit().await;
        let result = if fetched.is_ok() {
            NarFetch::Ok
        } else {
            NarFetch::Error
        };
        self.state.metrics().upstream_nar(result, started.elapsed());
        if let Some(last) = fetched? {
            self.send(Ok(last)).await;
        }
        Ok(())
    }

    /// Downloads the NAR into the storage and commits it, and publishes the outcome as soon as
    /// the object is stored. Returns the last chunk, which the client does not have yet.
    async fn download_and_commit(&mut self) -> Result<Option<Bytes>, FetchError> {
        let mut download = self.state.upstreams().fetch_nar(&self.source.url).await?;
        let key = object_write::new_object_key();
        self.state
            .db()
            .insert_pending_object(&PendingObject {
                object_key: key.to_string(),
                hash: self.source.hash.clone(),
                created_at: self.state.clock().now(),
            })
            .await?;
        let mut writer = match self.state.storage().put(&key).await {
            Ok(writer) => writer,
            Err(error) => {
                object_write::forget_pending(&self.state, &key).await;
                return Err(error.into());
            }
        };
        match self.copy(&mut download, &mut writer).await {
            Ok(checked) => {
                self.commit(writer, &key, &checked).await?;
                self.flight.publish(Outcome::Stored);
                Ok(checked.last)
            }
            Err(error) => {
                object_write::discard(&self.state, writer, &key).await;
                Err(error)
            }
        }
    }

    /// Copies the download into the writer and to the client, and checks the decompressed NAR
    /// against the signed `NarHash` and `NarSize`. The last chunk is held back from the client
    /// until the check.
    async fn copy(
        &mut self,
        download: &mut NarDownload,
        writer: &mut ObjectWriter,
    ) -> Result<Checked, FetchError> {
        let hash = self.source.hash.clone();
        let compression = self.source.compression;
        let limit = self.source.file_limit();
        let mut check = NarCheck::start(compression, self.source.nar_size);
        let mut sha = Sha256::new();
        let mut size = 0u64;
        let mut held: Option<Bytes> = None;
        let nar_size = self.source.nar_size;
        let decompress = |error: io::Error| {
            if NarTooLong::caused(&error) {
                FetchError::NarTooLong {
                    hash: hash.clone(),
                    expected: nar_size,
                }
            } else {
                FetchError::Decompress {
                    hash: hash.clone(),
                    compression,
                    source: error,
                }
            }
        };
        while let Some(chunk) = download.next_chunk().await? {
            size += chunk.len() as u64;
            if size > limit {
                return Err(FetchError::FileTooLong {
                    hash: hash.clone(),
                    limit,
                });
            }
            sha.update(&chunk);
            check.feed(chunk.clone()).await.map_err(decompress)?;
            writer.write(chunk.clone()).await?;
            if let Some(previous) = held.replace(chunk) {
                self.send(Ok(previous)).await;
            }
        }
        let nar = check.finish().await.map_err(decompress)?;
        if nar.size != self.source.nar_size {
            return Err(FetchError::SizeMismatch {
                hash: hash.clone(),
                expected: self.source.nar_size,
                actual: nar.size,
            });
        }
        if nar.hash != self.source.nar_hash {
            return Err(FetchError::HashMismatch {
                hash: hash.clone(),
                expected: self.source.nar_hash,
            });
        }
        let file_hash = FileHash::new(Sha256Hash::from_bytes(sha.finalize().into()));
        self.warn_if_file_info_is_stale(&file_hash, size);
        Ok(Checked {
            last: held,
            file_hash,
            file_size: size,
        })
    }

    /// `FileHash` and `FileSize` are not signed, and some upstream narinfos describe an older
    /// file than the one served; the real values replace them, so only a warning is due.
    fn warn_if_file_info_is_stale(&self, actual_hash: &FileHash, actual_size: u64) {
        if *actual_hash == self.source.file_hash && actual_size == self.source.file_size {
            return;
        }
        warn!(
            hash = %self.source.hash,
            narinfo_file_size = self.source.file_size,
            actual_file_size = actual_size,
            narinfo_file_hash = %self.source.file_hash,
            actual_file_hash = %actual_hash,
            "the narinfo of the upstream describes another file than it serves; the NAR matches \
             its NarHash, so the real FileHash and FileSize are stored"
        );
    }

    /// Makes the object visible and names it in the row. When this fails the pending record
    /// stays, so that the garbage collection removes the object.
    async fn commit(
        &self,
        writer: ObjectWriter,
        key: &ObjectKey,
        checked: &Checked,
    ) -> Result<(), FetchError> {
        writer.complete().await?;
        self.state
            .db()
            .commit_fetched_object(
                &self.source.hash,
                key.as_str(),
                &checked.file_hash,
                FileSize::new(checked.file_size),
            )
            .await?;
        object_write::forget_pending(&self.state, key).await;
        Ok(())
    }

    /// Hands an item to the client. A client that is gone, or that does not take the item
    /// within the client stall timeout (half the read timeout), is dropped; the fetch goes on
    /// without it.
    async fn send(&mut self, item: Result<Bytes, io::Error>) {
        let Some(client) = &self.client else { return };
        let timeout = self.state.upstreams().client_stall_timeout();
        if !matches!(
            tokio::time::timeout(timeout, client.send(item)).await,
            Ok(Ok(()))
        ) {
            self.client = None;
        }
    }
}
