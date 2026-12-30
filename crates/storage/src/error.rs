use std::error::Error as StdError;
use std::fmt;

use crate::key::{ObjectKey, ObjectKeyError};

/// What the storage was doing when it failed, for the error message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Get,
    Read,
    Head,
    Put,
    Write,
    Complete,
    Abort,
    Delete,
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Get => "get",
            Self::Read => "read",
            Self::Head => "head",
            Self::Put => "start writing",
            Self::Write => "write to",
            Self::Complete => "complete",
            Self::Abort => "abort",
            Self::Delete => "delete",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("object {key} not found")]
    NotFound { key: ObjectKey },
    #[error("the range of {key} starts at {start}, beyond its size {size}")]
    RangeNotSatisfiable {
        key: ObjectKey,
        start: u64,
        size: u64,
    },
    #[error("the range of {key} is empty")]
    EmptyRange { key: ObjectKey },
    #[error("cannot {operation} object {key}: {source}")]
    Backend {
        operation: Operation,
        key: ObjectKey,
        source: object_store::Error,
    },
    #[error("cannot {operation} object {key}: {source}")]
    Io {
        operation: Operation,
        key: ObjectKey,
        source: std::io::Error,
    },
    #[error("cannot list objects below {prefix}: {source}")]
    List {
        prefix: String,
        source: object_store::Error,
    },
    #[error("the storage lists a name that is not an object key: {source}")]
    ForeignName { source: ObjectKeyError },
    #[error("the upload of {key} failed earlier; the writer no longer accepts data")]
    UploadFailed { key: ObjectKey },
    #[error("cannot set up the storage {target}: {source}")]
    Setup {
        target: String,
        source: Box<dyn StdError + Send + Sync>,
    },
}

impl StorageError {
    pub(crate) fn backend(
        operation: Operation,
        key: &ObjectKey,
        source: object_store::Error,
    ) -> Self {
        Self::Backend {
            operation,
            key: key.clone(),
            source,
        }
    }

    pub(crate) fn io(operation: Operation, key: &ObjectKey, source: std::io::Error) -> Self {
        Self::Io {
            operation,
            key: key.clone(),
            source,
        }
    }
}
