//! One push: compute the closure of the roots, upload what the server lacks, record the roots.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::{StreamExt, TryStreamExt};
use speichr_api::PathInfo;
use speichr_protocol::StorePath;

use crate::nix::{self, NixError};
use crate::server_client::{ClientError, ServerClient};

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error(transparent)]
    Nix(#[from] NixError),
    #[error(transparent)]
    Server(#[from] ClientError),
}

impl PushError {
    /// Whether another attempt would fail the same way.
    pub const fn is_permanent(&self) -> bool {
        match self {
            Self::Server(error) => error.is_permanent(),
            Self::Nix(NixError::InvalidPath(_)) => true,
            Self::Nix(_) => false,
        }
    }

    /// The server does not accept the token.
    pub const fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Server(ClientError::Unauthorized))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UploadLimits {
    /// NARs that are uploaded at the same time
    pub parallelism: usize,
    /// Paths per request to the server
    pub batch_size: usize,
}

#[derive(Debug)]
pub struct Uploader {
    client: ServerClient,
    parallelism: usize,
    /// Paths per request: the configured size, or the smaller one that the server accepted
    batch_size: AtomicUsize,
}

impl Uploader {
    pub const fn new(client: ServerClient, limits: UploadLimits) -> Self {
        Self {
            client,
            parallelism: limits.parallelism,
            batch_size: AtomicUsize::new(limits.batch_size),
        }
    }

    /// Makes the server hold the closure of `roots` and records the roots. A push that the
    /// server finds incomplete (a path was collected meanwhile) checks and uploads once more.
    ///
    /// When the server refuses a request because it carries more paths than its limit, the batch
    /// size is halved and the work repeated, down to one path per request. The smaller size is
    /// kept for the later calls, as the limit of the server does not change.
    pub async fn push(&self, roots: &[StorePath]) -> Result<(), PushError> {
        let closure = nix::closure(roots).await?;
        loop {
            let batch_size = self.batch_size.load(Ordering::Relaxed);
            match self.push_in_batches(roots, &closure, batch_size).await {
                Err(PushError::Server(ClientError::BatchTooLarge { .. })) if batch_size > 1 => {
                    let smaller = batch_size.div_ceil(2);
                    self.batch_size.store(smaller, Ordering::Relaxed);
                    tracing::warn!(
                        batch_size = smaller,
                        "the server limits the paths per request"
                    );
                }
                result => return result,
            }
        }
    }

    async fn push_in_batches(
        &self,
        roots: &[StorePath],
        closure: &[PathInfo],
        batch_size: usize,
    ) -> Result<(), PushError> {
        self.upload_missing(closure, batch_size).await?;
        match self.record(roots, batch_size).await {
            Err(ClientError::Incomplete(_)) => {
                self.upload_missing(closure, batch_size).await?;
                Ok(self.record(roots, batch_size).await?)
            }
            result => Ok(result?),
        }
    }

    async fn record(&self, roots: &[StorePath], batch_size: usize) -> Result<(), ClientError> {
        for batch in roots.chunks(batch_size) {
            self.client.push(batch).await?;
        }
        Ok(())
    }

    async fn upload_missing(
        &self,
        closure: &[PathInfo],
        batch_size: usize,
    ) -> Result<(), PushError> {
        for batch in closure.chunks(batch_size) {
            let wanted = self.client.missing(batch).await?;
            futures::stream::iter(wanted)
                .map(|path| async move { self.upload_one(&path).await })
                .buffer_unordered(self.parallelism)
                .try_collect::<()>()
                .await?;
        }
        Ok(())
    }

    async fn upload_one(&self, path: &StorePath) -> Result<(), PushError> {
        Ok(self.client.upload(path, nix::dump(path)?).await?)
    }
}
