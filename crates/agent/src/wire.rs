//! The protocol of the daemon's socket: one JSON document per line, one answer line per request.
//! The hook sends `{"enqueue":["/nix/store/..."]}` and reads `{"queued":1}`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use speichr_protocol::StorePath;

/// The longest line a client may send. A request holds at most a few thousand store paths.
pub const MAX_LINE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Queue the paths for upload.
    Enqueue(Vec<StorePath>),
    /// The state of the queue.
    Status,
    /// Answers when every path is uploaded or failed for good.
    Wait(Vec<StorePath>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    /// The number of paths taken into the queue.
    Queued(usize),
    Status(StatusReport),
    Waited(Vec<RootOutcome>),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReport {
    pub queue_length: u64,
    pub oldest_enqueued_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub last_error: Option<LastError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastError {
    pub at: DateTime<Utc>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootOutcome {
    pub path: StorePath,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Uploaded,
    /// The path cannot be uploaded and is not retried; the text says why.
    Failed(String),
}
