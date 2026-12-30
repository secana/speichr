//! `PUT /api/v1/uploads/<basename>`: the NAR of one announced path.
//!
//! The NAR streams through zstd into a storage writer. Its bytes are counted and hashed on the
//! way in (`NarHash`, `NarSize`) and on the way out (`FileHash`, `FileSize`), and the upload is
//! rejected as soon as it is longer than the intent says. Only a NAR that matches the intent is
//! completed, and the row, signed with the server's key, appears in one transaction that also
//! removes the intent and the pending record. Everything else leaves no object, no row and no
//! pending record behind; the intent stays, so the device may try again.
//!
//! The work runs in a task of its own: a client that disconnects ends its body with an error,
//! which the task answers with the cleanup, and a handler that is dropped cannot leave a write
//! unfinished.

use std::time::Duration;

use async_compression::Level;
use async_compression::tokio::write::ZstdEncoder;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use speichr_db::{DbError, Origin, PendingObject, StoreHash, StorePathRecord, UploadIntent};
use speichr_protocol::{Compression, FileHash, FileSize, NarHash, NarInfo, Sha256Hash, StorePath};
use speichr_storage::{ObjectKey, ObjectWriter, StorageError};
use tokio::io::AsyncWriteExt;
use tracing::{error, info, warn};

use crate::body::{BodyError, next_chunk};
use crate::failure::Failure;
use crate::metrics::UploadResult;
use crate::narinfo::{Placement, RecordError, nar_url, record_from_narinfo};
use crate::object_write::{self, new_object_key};
use crate::{AppState, AuthenticatedDevice};

pub(crate) async fn put(
    State(state): State<AppState>,
    device: AuthenticatedDevice,
    Path(basename): Path<String>,
    body: Body,
) -> Result<Response, Failure> {
    let outcome = start(&state, &device, &basename, body).await;
    // The upload itself counts its result, with the reason it failed; the rest is counted here
    match &outcome {
        Ok(Started::AlreadyStored) => {
            state
                .metrics()
                .upload(&device.name, UploadResult::AlreadyStored);
        }
        Err(Failure::Internal) => state.metrics().upload(&device.name, UploadResult::Failed),
        Err(_) => state.metrics().upload(&device.name, UploadResult::Refused),
        Ok(Started::Ran(_)) => {}
    }
    let outcome = match outcome? {
        Started::AlreadyStored => Outcome::AlreadyStored,
        Started::Ran(ran) => ran?,
    };
    Ok(match outcome {
        Outcome::Created => StatusCode::CREATED,
        Outcome::AlreadyStored => StatusCode::OK,
    }
    .into_response())
}

enum Started {
    /// The path was stored before the request; the body is not read
    AlreadyStored,
    /// The upload ran, and counted its result
    Ran(Result<Outcome, Failure>),
}

/// Checks the request and runs the upload. An `Err` is a failure that the upload did not
/// count.
async fn start(
    state: &AppState,
    device: &AuthenticatedDevice,
    basename: &str,
    body: Body,
) -> Result<Started, Failure> {
    let path: StorePath = basename
        .parse()
        .map_err(|e: speichr_protocol::Error| Failure::BadRequest(e.to_string()))?;
    let hash = StoreHash::from(&path);
    if state.db().get_object(&hash).await?.is_some() {
        return Ok(Started::AlreadyStored);
    }
    let intent = intent_of(state, &path, &hash).await?;
    let job = Upload {
        state: state.clone(),
        device: device.clone(),
        path,
        intent,
    };
    match tokio::spawn(job.run(body)).await {
        Ok(ran) => Ok(Started::Ran(ran)),
        // The task panicked: it counted nothing, the caller counts the failure
        Err(error) => Err(Failure::internal(&error)),
    }
}

/// The intent the NAR is checked against.
async fn intent_of(
    state: &AppState,
    path: &StorePath,
    hash: &StoreHash,
) -> Result<UploadIntent, Failure> {
    let intent = state.db().get_upload_intent(hash).await?.ok_or_else(|| {
        Failure::Conflict(format!(
            "no upload of {path} was announced: ask uploads/missing first"
        ))
    })?;
    if intent.name != *path.name() {
        return Err(Failure::Conflict(format!(
            "{path} was announced as {}-{}: upload it under that name",
            hash, intent.name
        )));
    }
    Ok(intent)
}

enum Outcome {
    Created,
    /// Another upload of the path was committed first
    AlreadyStored,
}

/// Why an upload ended before it was committed.
#[derive(Debug, thiserror::Error)]
enum UploadError {
    #[error("the body of the upload of {path} ended with an error: {source}")]
    Interrupted {
        path: StorePath,
        source: axum::Error,
    },
    #[error("the upload of {path} sent no data for {timeout:?}")]
    Stalled { path: StorePath, timeout: Duration },
    #[error("the NAR of {path} has more than the {expected} bytes it was announced with")]
    TooLong { path: StorePath, expected: u64 },
    #[error("the NAR of {path} has {actual} bytes, it was announced with {expected}")]
    SizeMismatch {
        path: StorePath,
        expected: u64,
        actual: u64,
    },
    #[error("the NAR of {path} has the hash {actual}, it was announced with {expected}")]
    HashMismatch {
        path: StorePath,
        expected: NarHash,
        actual: NarHash,
    },
    #[error("cannot compress the NAR of {path}: {source}")]
    Compress {
        path: StorePath,
        source: std::io::Error,
    },
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Record(#[from] RecordError),
}

impl UploadError {
    /// A device that breaks off or stalls did not send a refused upload: it failed.
    const fn result(&self) -> UploadResult {
        match self {
            Self::TooLong { .. } | Self::SizeMismatch { .. } | Self::HashMismatch { .. } => {
                UploadResult::Refused
            }
            Self::Interrupted { .. }
            | Self::Stalled { .. }
            | Self::Compress { .. }
            | Self::Storage(_)
            | Self::Database(_)
            | Self::Record(_) => UploadResult::Failed,
        }
    }

    fn into_failure(self) -> Failure {
        match self {
            Self::Interrupted { .. } => {
                warn!(error = %self, "an upload was interrupted");
                Failure::BrokenBody(self.to_string())
            }
            Self::Stalled { .. } => {
                warn!(error = %self, "an upload stalled");
                Failure::RequestTimeout(self.to_string())
            }
            Self::TooLong { .. } | Self::SizeMismatch { .. } | Self::HashMismatch { .. } => {
                warn!(error = %self, "an upload was rejected");
                Failure::Unprocessable(self.to_string())
            }
            Self::Compress { .. } | Self::Storage(_) | Self::Database(_) | Self::Record(_) => {
                Failure::internal(&self)
            }
        }
    }
}

/// What the stream of a NAR measured.
struct Measured {
    file_hash: FileHash,
    file_size: u64,
}

struct Upload {
    state: AppState,
    /// The sender, which need not be the device of the intent: a later announcement replaces it.
    device: AuthenticatedDevice,
    path: StorePath,
    intent: UploadIntent,
}

impl Upload {
    async fn run(self, body: Body) -> Result<Outcome, Failure> {
        let written = self.write(body).await;
        self.count(&written);
        written.map_err(UploadError::into_failure)
    }

    fn count(&self, written: &Result<Outcome, UploadError>) {
        let metrics = self.state.metrics();
        let result = match written {
            Ok(Outcome::Created) => {
                metrics.upload_nar_bytes(&self.device.name, self.intent.nar_size.get());
                UploadResult::Stored
            }
            Ok(Outcome::AlreadyStored) => UploadResult::AlreadyStored,
            Err(error) => error.result(),
        };
        metrics.upload(&self.device.name, result);
    }

    async fn write(&self, body: Body) -> Result<Outcome, UploadError> {
        let key = new_object_key();
        self.state
            .db()
            .insert_pending_object(&PendingObject {
                object_key: key.to_string(),
                hash: self.intent.hash.clone(),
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
        let committed = match self.stream(body, &mut writer).await {
            Ok(measured) => self.finish(writer, &key, &measured).await,
            Err(error) => {
                object_write::discard(&self.state, writer, &key).await;
                Err(error)
            }
        };
        if let Ok(Outcome::Created) = committed {
            info!(path = %self.path, "stored an uploaded NAR");
        }
        committed
    }

    /// Compresses the body into the writer and checks it against the intent.
    async fn stream(&self, body: Body, writer: &mut ObjectWriter) -> Result<Measured, UploadError> {
        let expected = self.intent.nar_size.get();
        let idle = self.state.upload().idle_timeout;
        let level = Level::Precise(self.state.upload().zstd_level);
        let mut encoder = ZstdEncoder::with_quality(Vec::new(), level);
        let mut nar = Tally::default();
        let mut file = Tally::default();
        let mut stream = body.into_data_stream();
        while let Some(chunk) =
            next_chunk(&mut stream, idle)
                .await
                .map_err(|error| match error {
                    BodyError::Stalled(timeout) => UploadError::Stalled {
                        path: self.path.clone(),
                        timeout,
                    },
                    BodyError::Broken(source) => UploadError::Interrupted {
                        path: self.path.clone(),
                        source,
                    },
                })?
        {
            if nar.size + chunk.len() as u64 > expected {
                return Err(UploadError::TooLong {
                    path: self.path.clone(),
                    expected,
                });
            }
            nar.add(&chunk);
            self.compress(encoder.write_all(&chunk).await)?;
            drain(&mut encoder, &mut file, writer).await?;
        }
        self.compress(encoder.shutdown().await)?;
        drain(&mut encoder, &mut file, writer).await?;
        self.check(&nar, expected)?;
        Ok(Measured {
            file_hash: FileHash::new(file.hash()),
            file_size: file.size,
        })
    }

    fn compress(&self, written: std::io::Result<()>) -> Result<(), UploadError> {
        written.map_err(|source| UploadError::Compress {
            path: self.path.clone(),
            source,
        })
    }

    fn check(&self, nar: &Tally, expected: u64) -> Result<(), UploadError> {
        if nar.size != expected {
            return Err(UploadError::SizeMismatch {
                path: self.path.clone(),
                expected,
                actual: nar.size,
            });
        }
        let actual = NarHash::new(nar.hash());
        if actual != self.intent.nar_hash {
            return Err(UploadError::HashMismatch {
                path: self.path.clone(),
                expected: self.intent.nar_hash,
                actual,
            });
        }
        Ok(())
    }

    /// Makes the object visible and stores the signed row. A row that exists already means that
    /// another upload of the path won: this one's object is deleted.
    async fn finish(
        &self,
        writer: ObjectWriter,
        key: &ObjectKey,
        measured: &Measured,
    ) -> Result<Outcome, UploadError> {
        let record = match self.signed_record(key, measured) {
            Ok(record) => record,
            Err(error) => {
                object_write::discard(&self.state, writer, key).await;
                return Err(error);
            }
        };
        // From here on a failure leaves the pending record, so that the garbage collection
        // removes the object
        writer.complete().await?;
        match self
            .state
            .db()
            .commit_upload(&record, key.as_str(), self.device.id)
            .await
        {
            Ok(()) => Ok(Outcome::Created),
            Err(DbError::AlreadyExists { .. }) => {
                self.delete_lost_object(key).await;
                Ok(Outcome::AlreadyStored)
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn delete_lost_object(&self, key: &ObjectKey) {
        match self.state.storage().delete(key).await {
            Ok(()) => object_write::forget_pending(&self.state, key).await,
            Err(error) => {
                error!(%key, %error, "cannot delete the object of a lost upload race; its pending record stays");
            }
        }
    }

    fn signed_record(
        &self,
        key: &ObjectKey,
        measured: &Measured,
    ) -> Result<StorePathRecord, UploadError> {
        let intent = &self.intent;
        let mut info = NarInfo {
            url: nar_url(&intent.hash, Compression::Zstd),
            compression: Compression::Zstd,
            file_hash: Some(measured.file_hash),
            file_size: Some(FileSize::new(measured.file_size)),
            nar_hash: intent.nar_hash,
            nar_size: intent.nar_size,
            references: intent.references.clone(),
            deriver: intent.deriver.clone(),
            signatures: Vec::new(),
            ca: intent.ca.clone(),
            store_path: self.path.clone(),
        };
        info.sign(self.state.signing_key());
        Ok(record_from_narinfo(
            &info,
            Placement {
                origin: Origin::Own,
                object_key: Some(key.to_string()),
                upstream_url: None,
                now: self.state.clock().now(),
            },
        )?)
    }
}

/// The count and the SHA-256 of a stream of bytes.
#[derive(Default)]
struct Tally {
    size: u64,
    sha: Sha256,
}

impl Tally {
    fn add(&mut self, chunk: &[u8]) {
        self.size += chunk.len() as u64;
        self.sha.update(chunk);
    }

    fn hash(&self) -> Sha256Hash {
        Sha256Hash::from_bytes(self.sha.clone().finalize().into())
    }
}

/// Moves what the encoder has produced to the writer, counting and hashing it.
async fn drain(
    encoder: &mut ZstdEncoder<Vec<u8>>,
    file: &mut Tally,
    writer: &mut ObjectWriter,
) -> Result<(), UploadError> {
    let compressed = std::mem::take(encoder.get_mut());
    if compressed.is_empty() {
        return Ok(());
    }
    file.add(&compressed);
    writer.write(Bytes::from(compressed)).await?;
    Ok(())
}
