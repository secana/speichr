//! The read-only API of the web UI below `/api/v1/ui/`. It needs the session of an admin (the
//! login of the web UI) and answers only `GET`. Times are RFC 3339 UTC, sizes are bytes. Errors are
//! [`ErrorBody`] with the status 400, 401, 403, 404 or 500.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use speichr_protocol::StorePath;

pub use crate::admin::TokenScope;

/// `GET`: the [`Me`] of the session; any logged-in user may ask, `401` without a session.
pub const ME: &str = "/api/v1/ui/me";
/// `GET`: an [`Overview`].
pub const OVERVIEW: &str = "/api/v1/ui/overview";
/// `GET`: a [`Devices`] list.
pub const DEVICES: &str = "/api/v1/ui/devices";
/// `GET`: a [`DeviceDetail`]; `400` for an id that is no number, `404` for an unknown one.
pub const DEVICE: &str = "/api/v1/ui/devices/{id}";
/// `GET ?q=&origin=&after=&limit=`: a [`PathPage`].
pub const PATHS: &str = "/api/v1/ui/paths";
/// `GET PATHS/<hash>`: a [`PathDetail`].
pub const PATH: &str = "/api/v1/ui/paths/{hash}";

/// The longest `q` of a search, in characters.
pub const MAX_QUERY_CHARS: usize = 200;
/// The `limit` of a search that names none.
pub const DEFAULT_LIMIT: usize = 50;
/// The largest `limit` of a search.
pub const MAX_LIMIT: usize = 200;
/// The pushes of the overview.
pub const RECENT_PUSHES: usize = 20;
/// The referrers of a path that the detail lists.
pub const MAX_REFERRERS: usize = 100;

/// The body of every error answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

/// Who is logged in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub name: String,
    pub display_name: Option<String>,
    pub admin: bool,
    /// False for `auth.dev_user`, which has no stored account and so no admin tokens
    pub has_account: bool,
    /// True for an admin token or a session made with one: such a caller creates no admin tokens
    pub by_token: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Own,
    Upstream,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub version: String,
    pub started_at: DateTime<Utc>,
    pub store: Store,
    /// The start of the first run of the server that counted; the totals cover every run since
    pub counted_since: DateTime<Utc>,
    pub requests: Requests,
    /// The latest pushes, newest first
    pub recent_pushes: Vec<RecentPush>,
    /// The last run that did not fail, also of an earlier run of the server; `null` before the
    /// first one
    pub last_gc: Option<DateTime<Utc>>,
    pub last_budget_check: Option<DateTime<Utc>>,
    /// Whether narinfo and NAR answer a request without a read token
    pub anonymous_reads: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Store {
    pub own: StoreTotals,
    pub upstream: StoreTotals,
    pub upstream_budget_bytes: u64,
    pub own_budget_bytes: u64,
}

/// The paths with an object and the bytes of their files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreTotals {
    pub paths: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requests {
    pub narinfo: NarinfoRequests,
    pub nar: NarRequests,
    pub nar_served_bytes: ServedBytes,
    /// Narinfo requests that came with a valid read token
    pub authenticated_narinfo: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarinfoRequests {
    pub own: u64,
    pub upstream_copy: u64,
    pub fetched: u64,
    pub miss: u64,
    pub error: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarRequests {
    pub stored: u64,
    pub fetched: u64,
    pub not_found: u64,
    pub error: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedBytes {
    pub own: u64,
    pub upstream: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentPush {
    pub device: String,
    pub store_path: StorePath,
    pub pushed_at: DateTime<Utc>,
    /// What the device uploaded for this push; `None` for a push recorded before uploads were
    /// counted
    pub uploaded: Option<PushUploads>,
}

/// The paths of a push's closure that its device uploaded and no earlier push of it brought.
/// Zero paths: the server had the whole closure, the push only recorded the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushUploads {
    pub paths: u64,
    /// Uncompressed NAR bytes, as the device sent them
    pub nar_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Devices {
    /// As [`Overview::counted_since`]: the start of [`Device::activity`]
    pub counted_since: DateTime<Utc>,
    pub devices: Vec<Device>,
}

/// A row of the device table; never the token or its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// From the pushes that the garbage collection has not removed yet
    pub last_push_at: Option<DateTime<Utc>>,
    pub pushes: u64,
    pub activity: DeviceActivity,
}

/// A device with its tokens; never a secret or a hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceDetail {
    #[serde(flatten)]
    pub device: Device,
    /// Sorted by `created_at`, then `id`
    pub tokens: Vec<TokenInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    pub id: i64,
    pub scope: TokenScope,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// What a device of this name did since [`Overview::counted_since`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceActivity {
    pub uploads: Uploads,
    pub upload_nar_bytes: u64,
    pub pushes: Pushes,
    /// Reads with a read token of the device
    pub downloads: Downloads,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Downloads {
    pub narinfo: u64,
    pub nar: u64,
    pub nar_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Uploads {
    pub stored: u64,
    pub already_stored: u64,
    pub refused: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Pushes {
    pub accepted: u64,
    pub refused: u64,
    pub failed: u64,
}

/// One page of a search, sorted by hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathPage {
    pub paths: Vec<PathSummary>,
    /// The last hash of the page when more paths follow, to pass as `after`
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSummary {
    pub store_path: StorePath,
    pub origin: Origin,
    pub nar_size: u64,
    pub file_size: Option<u64>,
    /// The object is stored; an upstream path without it is a narinfo only
    pub stored: bool,
    pub created_at: DateTime<Utc>,
    pub last_access_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathDetail {
    pub store_path: StorePath,
    pub origin: Origin,
    /// The object is stored, as in [`PathSummary::stored`]
    pub stored: bool,
    pub nar_hash: String,
    pub nar_size: u64,
    pub file_hash: Option<String>,
    pub file_size: Option<u64>,
    pub compression: String,
    pub deriver: Option<StorePath>,
    pub ca: Option<String>,
    pub signatures: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub last_access_at: DateTime<Utc>,
    /// The paths this one refers to, without itself
    pub references: Vec<Reference>,
    /// Known paths that refer to this one, without itself, at most [`MAX_REFERRERS`], sorted by
    /// name
    pub referrers: Vec<Referrer>,
    /// The pushes with this path as the root, newest first
    pub pushes: Vec<PathPush>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub store_path: StorePath,
    /// Speichr has a row for the path: its page exists
    pub known: bool,
    /// The row has an object, as in [`PathSummary::stored`]; false for a narinfo only and for a
    /// path that is not known
    pub stored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Referrer {
    pub store_path: StorePath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathPush {
    pub device: String,
    pub pushed_at: DateTime<Utc>,
}
