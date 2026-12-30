//! The JSON bodies and routes of the upload API under `/api/v1/`, shared by the server and the
//! agent. Every call carries a device token as `Authorization: Bearer <token>`.
//!
//! The flow of a push: [`MissingRequest`] to learn which paths the server lacks, one `PUT` of
//! the NAR per path, then [`PushRequest`] to record the roots once their closure is complete.

pub mod admin;
pub mod ui;

use serde::{Deserialize, Serialize};
use speichr_protocol::{ContentAddress, NarHash, NarSize, StorePath};

/// `GET`: the device of the token.
pub const DEVICE: &str = "/api/v1/device";
/// `POST` a [`MissingRequest`], answered with a [`MissingResponse`].
pub const UPLOADS_MISSING: &str = "/api/v1/uploads/missing";
/// `PUT` of the uncompressed NAR to `UPLOADS/<store-path-basename>`.
pub const UPLOADS: &str = "/api/v1/uploads";
/// `POST` a [`PushRequest`]; a conflict carries a [`PushConflict`].
pub const PUSHES: &str = "/api/v1/pushes";
/// The `Content-Type` of an uploaded NAR.
pub const NAR_CONTENT_TYPE: &str = "application/x-nix-nar";

/// The words that the `413` of `uploads/missing` and `pushes` carries when a request has more
/// paths than `upload.max_batch_paths`, so that a client can tell it from a NAR that is too large.
pub const BATCH_LIMIT_PHRASE: &str = "may carry at most";

/// The path of the `PUT` that uploads the NAR of `path`.
pub fn upload_path(path: &StorePath) -> String {
    format!("{UPLOADS}/{}", path.basename())
}

/// The answer of `GET /api/v1/device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: String,
}

/// What the agent knows about a path it wants to upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathInfo {
    pub store_path: StorePath,
    pub nar_hash: NarHash,
    pub nar_size: NarSize,
    #[serde(default)]
    pub references: Vec<StorePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deriver: Option<StorePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<ContentAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingRequest {
    pub paths: Vec<PathInfo>,
}

/// The paths to upload, in the order of the request. The server expects exactly one `PUT` for
/// each of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingResponse {
    pub upload: Vec<StorePath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRequest {
    pub roots: Vec<StorePath>,
}

/// The answer `409` to a push: the paths of the closure that the server does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushConflict {
    pub missing: Vec<StorePath>,
}
