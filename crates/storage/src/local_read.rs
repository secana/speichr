//! Fast local file reading with large chunks and few blocking task dispatches.
//!
//! `object_store`'s local backend reads files in 8 KiB chunks, dispatching a
//! `spawn_blocking` task and allocating a fresh buffer for every chunk. This module
//! opens the file once on a blocking thread, keeps the handle for the life of the
//! stream and reads one large chunk per blocking task.

use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;

use crate::error::{Operation, StorageError};
use crate::key::ObjectKey;
use crate::storage::ByteRange;

/// The chunk size of a local read, and the most a reader holds at once: 256 KiB. Measured on a
/// warm page cache, this reads 10 GiB/s alone and 24 GiB/s with 32 readers, far beyond any disk
/// or network, so a larger chunk would only cost memory per reader
/// (`crates/speichr/examples/read_bench.rs`).
const CHUNK_SIZE: usize = 256 * 1024;

/// An open file and the range of it to read, resolved against the size it had when it was
/// opened. The handle is held for the life of the stream, so the bytes stay readable while
/// another task deletes the object.
pub(crate) struct OpenFile {
    file: std::fs::File,
    pub(crate) size: u64,
    pub(crate) range: Range<u64>,
}

/// Opens the file of `key` and resolves `range` against its size, on a blocking thread.
///
/// A missing file and a directory are [`StorageError::NotFound`], like on the other backends.
pub(crate) async fn open(
    path: PathBuf,
    key: &ObjectKey,
    range: Option<ByteRange>,
) -> Result<OpenFile, StorageError> {
    let opened = {
        let key = key.clone();
        tokio::task::spawn_blocking(move || open_and_seek(&path, &key, range)).await
    };
    opened.map_err(|source| task_failed(Operation::Get, key, &source))?
}

/// Streams the range of `opened`, one chunk of [`CHUNK_SIZE`] per blocking task.
pub(crate) fn read_file(
    opened: OpenFile,
    key: ObjectKey,
) -> BoxStream<'static, Result<Bytes, StorageError>> {
    futures::stream::try_unfold(
        State {
            file: opened.file,
            key,
            offset: opened.range.start,
            end: opened.range.end,
        },
        |state| async move {
            if state.offset >= state.end {
                return Ok(None);
            }
            let key = state.key.clone();
            let (chunk, next) = tokio::task::spawn_blocking(move || state.read_chunk())
                .await
                .map_err(|source| task_failed(Operation::Read, &key, &source))??;
            Ok(Some((chunk, next)))
        },
    )
    .boxed()
}

fn open_and_seek(
    path: &Path,
    key: &ObjectKey,
    range: Option<ByteRange>,
) -> Result<OpenFile, StorageError> {
    let mut file = std::fs::File::open(path).map_err(|source| open_error(key, source))?;
    let metadata = file
        .metadata()
        .map_err(|source| StorageError::io(Operation::Get, key, source))?;
    // A directory is no object: the other backends report the key as missing.
    if !metadata.is_file() {
        return Err(StorageError::NotFound { key: key.clone() });
    }
    let size = metadata.len();
    let range = resolve(key, range, size)?;
    if range.start > 0 {
        file.seek(SeekFrom::Start(range.start))
            .map_err(|source| StorageError::io(Operation::Get, key, source))?;
    }
    Ok(OpenFile { file, size, range })
}

fn open_error(key: &ObjectKey, source: std::io::Error) -> StorageError {
    if source.kind() == std::io::ErrorKind::NotFound {
        return StorageError::NotFound { key: key.clone() };
    }
    StorageError::io(Operation::Get, key, source)
}

/// Resolves the requested range against `size`. Without a range the whole object is read,
/// also when it is empty; a range must start inside the object, also when it is empty.
fn resolve(
    key: &ObjectKey,
    range: Option<ByteRange>,
    size: u64,
) -> Result<Range<u64>, StorageError> {
    let Some(range) = range else {
        return Ok(0..size);
    };
    let (start, end) = match range {
        ByteRange::Bounded { start, end } => (start, end.min(size)),
        ByteRange::From { start } => (start, size),
    };
    if start >= size {
        return Err(StorageError::RangeNotSatisfiable {
            key: key.clone(),
            start,
            size,
        });
    }
    if start >= end {
        return Err(StorageError::EmptyRange { key: key.clone() });
    }
    Ok(start..end)
}

fn task_failed(
    operation: Operation,
    key: &ObjectKey,
    source: &tokio::task::JoinError,
) -> StorageError {
    StorageError::io(
        operation,
        key,
        std::io::Error::other(format!("the blocking read task failed: {source}")),
    )
}

struct State {
    file: std::fs::File,
    key: ObjectKey,
    offset: u64,
    end: u64,
}

impl State {
    /// Reads the next chunk in one blocking call and returns it with the next state.
    fn read_chunk(mut self) -> Result<(Bytes, Self), StorageError> {
        let remaining = self.end - self.offset;
        let to_read = usize::try_from(remaining.min(CHUNK_SIZE as u64)).unwrap_or(CHUNK_SIZE);
        let mut buffer = vec![0u8; to_read];
        let read = self
            .file
            .read(&mut buffer)
            .map_err(|source| StorageError::io(Operation::Read, &self.key, source))?;
        if read == 0 {
            // The file ended before its size: it shrank while it was read. Failing here is what
            // keeps the stream from asking for the same offset forever.
            return Err(StorageError::io(
                Operation::Read,
                &self.key,
                std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "the object ends at {} bytes, before the expected {}",
                        self.offset, self.end
                    ),
                ),
            ));
        }
        buffer.truncate(read);
        self.offset += read as u64;
        Ok((Bytes::from(buffer), self))
    }
}
