use std::num::NonZeroUsize;

use bytes::Bytes;
use object_store::{MultipartUpload, WriteMultipart};
use tokio::runtime::Handle;

use crate::error::{Operation, StorageError};
use crate::key::ObjectKey;

/// Parts that upload at the same time; a writer holds at most this many parts plus the one it fills.
const PARTS_IN_FLIGHT: usize = 4;

/// The size of the parts of a multipart upload. S3 requires at least 5 MiB for every part but the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartSize(usize);

impl PartSize {
    pub const DEFAULT: Self = Self(8 * 1024 * 1024);

    pub fn new(bytes: NonZeroUsize) -> Self {
        Self(bytes.get())
    }

    pub fn bytes(self) -> usize {
        self.0
    }
}

impl Default for PartSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A multipart upload of one object.
///
/// Nothing is visible at the key before [`ObjectWriter::complete`]. [`ObjectWriter::abort`]
/// removes what was uploaded. After a failed `write` the upload is aborted: every further
/// `write` and `complete` fails and `abort` is a no-op, so a gap in the data can never be
/// completed. A writer dropped without completing or aborting is aborted on the tokio runtime
/// that is current at the drop, without waiting for the result: the object never becomes
/// visible, but on S3 the uploaded parts stay (and cost storage) when the abort fails, no
/// runtime is running, or the process ends first.
/// Configure the bucket to expire incomplete multipart uploads as the safety net.
#[derive(Debug)]
pub struct ObjectWriter {
    key: ObjectKey,
    upload: Option<WriteMultipart>,
    written: u64,
}

impl ObjectWriter {
    pub(crate) fn new(
        key: ObjectKey,
        upload: Box<dyn MultipartUpload>,
        part_size: PartSize,
    ) -> Self {
        Self {
            key,
            upload: Some(WriteMultipart::new_with_chunk_size(
                upload,
                part_size.bytes(),
            )),
            written: 0,
        }
    }

    /// Appends a chunk. Waits until fewer than this many parts are uploading before taking the
    /// next chunk, so a fast producer cannot fill the memory.
    pub async fn write(&mut self, chunk: Bytes) -> Result<(), StorageError> {
        let len = chunk.len() as u64;
        let Some(upload) = self.upload.as_mut() else {
            return Err(self.failed());
        };
        if let Err(source) = upload.wait_for_capacity(PARTS_IN_FLIGHT).await {
            self.discard().await;
            return Err(StorageError::backend(Operation::Write, &self.key, source));
        }
        upload.put(chunk);
        self.written += len;
        Ok(())
    }

    /// Makes the object visible and returns its size.
    pub async fn complete(mut self) -> Result<u64, StorageError> {
        let upload = self.upload.take().ok_or_else(|| self.failed())?;
        upload
            .finish()
            .await
            .map_err(|source| StorageError::backend(Operation::Complete, &self.key, source))?;
        Ok(self.written)
    }

    /// Discards the upload; no object exists at the key afterwards.
    pub async fn abort(mut self) -> Result<(), StorageError> {
        let Some(upload) = self.upload.take() else {
            return Ok(());
        };
        upload
            .abort()
            .await
            .map_err(|source| StorageError::backend(Operation::Abort, &self.key, source))
    }

    fn failed(&self) -> StorageError {
        StorageError::UploadFailed {
            key: self.key.clone(),
        }
    }

    async fn discard(&mut self) {
        let Some(upload) = self.upload.take() else {
            return;
        };
        if let Err(source) = upload.abort().await {
            tracing::warn!(key = %self.key, error = %source, "cannot abort a failed upload");
        }
    }
}

impl Drop for ObjectWriter {
    fn drop(&mut self) {
        let Some(upload) = self.upload.take() else {
            return;
        };
        let Ok(runtime) = Handle::try_current() else {
            tracing::warn!(key = %self.key, "no runtime to abort the upload of a dropped writer; its parts stay in the store");
            return;
        };
        let key = self.key.clone();
        runtime.spawn(async move {
            if let Err(source) = upload.abort().await {
                tracing::warn!(%key, error = %source, "cannot abort the upload of a dropped writer");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use object_store::memory::InMemory;
    use object_store::path::Path;
    use object_store::{ObjectStoreExt, PutPayload, PutResult, UploadPart};

    use super::*;

    /// Loses the first part and passes the others on, as a store does that fails one request.
    #[derive(Debug)]
    struct LosesFirstPart {
        inner: Box<dyn MultipartUpload>,
        parts: usize,
    }

    #[async_trait::async_trait]
    impl MultipartUpload for LosesFirstPart {
        fn put_part(&mut self, data: PutPayload) -> UploadPart {
            self.parts += 1;
            if self.parts > 1 {
                return self.inner.put_part(data);
            }
            async {
                Err(object_store::Error::Generic {
                    store: "test",
                    source: "connection lost".into(),
                })
            }
            .boxed()
        }

        async fn complete(&mut self) -> object_store::Result<PutResult> {
            self.inner.complete().await
        }

        async fn abort(&mut self) -> object_store::Result<()> {
            self.inner.abort().await
        }
    }

    #[tokio::test]
    async fn a_writer_that_lost_a_part_cannot_complete_a_gapped_object() {
        let store = InMemory::new();
        let key = ObjectKey::new("object").unwrap();
        let upload = store.put_multipart(&key.path()).await.unwrap();
        let mut writer = ObjectWriter::new(
            key.clone(),
            Box::new(LosesFirstPart {
                inner: upload,
                parts: 0,
            }),
            PartSize::new(NonZeroUsize::MIN),
        );

        // A caller that ignores the error and keeps writing
        let mut failure = None;
        for _ in 0..20 {
            if let Err(error) = writer.write(Bytes::from_static(b"x")).await {
                failure.get_or_insert(error);
            }
        }
        let completed = writer.complete().await;

        assert!(
            matches!(
                failure,
                Some(StorageError::Backend {
                    operation: Operation::Write,
                    ..
                })
            ),
            "{failure:?}"
        );
        assert!(matches!(completed, Err(StorageError::UploadFailed { .. })));
        assert!(store.head(&Path::from("object")).await.is_err());
    }
}
