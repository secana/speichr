//! The read-only API of the web UI below `/api/v1/ui/` (types in [`speichr_api::ui`]). It needs the
//! session of an admin and answers `GET` only; `me` needs any session. Errors are JSON:
//! [`ErrorBody`].

use std::collections::HashSet;

use axum::Json;
use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use speichr_api::ui::{
    self, DEFAULT_LIMIT, DeviceActivity, Devices, Downloads, ErrorBody, MAX_LIMIT, MAX_QUERY_CHARS,
    MAX_REFERRERS, Me, NarRequests, NarinfoRequests, Overview, PathPage, Pushes, RECENT_PUSHES,
    Requests, ServedBytes, Store, StoreTotals, Uploads,
};
use speichr_db::{
    Device, DeviceId, DeviceName, DeviceTokenInfo, PathDetail, PathSearch, PathSummary, PushStats,
    StoreHash, StorePathRecord, TokenScope,
};
use speichr_protocol::StorePath;
use tracing::error;

use crate::login::{self, LoggedIn};
use crate::metrics::{NarResult, NarinfoResult, PushResult, UploadResult};
use crate::statistics::Totals;
use crate::{AnonymousReads, AppState};

/// Every route of `admin_routes` is behind the admin check, which is a layer: a route added
/// there is guarded without its handler asking. `me` answers any logged-in user.
pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    let admin_routes = Router::new()
        .route(ui::OVERVIEW, get(overview))
        .route(ui::DEVICES, get(devices))
        .route(ui::DEVICE, get(device))
        .route(ui::PATHS, get(paths))
        .route(ui::PATH, get(path))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            login::require_admin,
        ));
    admin_routes.route(ui::ME, get(me))
}

async fn me(LoggedIn(account): LoggedIn) -> Json<Me> {
    Json(Me {
        name: account.name,
        display_name: account.display_name,
        admin: account.admin,
        has_account: account.id.is_some(),
        by_token: account.token.is_some(),
    })
}

/// Why a UI request is not answered.
pub(crate) enum UiError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    Internal,
}

impl<E: std::error::Error> From<E> for UiError {
    fn from(error: E) -> Self {
        error!(%error, "cannot answer the request of the UI");
        Self::Internal
    }
}

impl IntoResponse for UiError {
    fn into_response(self) -> Response {
        let (status, text) = match self {
            Self::BadRequest(text) => (StatusCode::BAD_REQUEST, text),
            Self::Forbidden(text) => (StatusCode::FORBIDDEN, text),
            Self::NotFound(text) => (StatusCode::NOT_FOUND, text),
            Self::Conflict(text) => (StatusCode::CONFLICT, text),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server could not answer the request".to_string(),
            ),
        };
        (status, Json(ErrorBody { error: text })).into_response()
    }
}

async fn overview(State(state): State<AppState>) -> Result<Json<Overview>, UiError> {
    let stored = state.db().stored_totals().await?;
    let recent = state.db().recent_pushes(RECENT_PUSHES).await?;
    let metrics = state.metrics();
    let totals = state.totals();
    let devices = state.db().list_devices().await?;
    Ok(Json(Overview {
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at: metrics.started_at().unwrap_or_default(),
        counted_since: totals.counted_since(),
        store: Store {
            own: StoreTotals {
                paths: unsigned(stored.paths.own),
                bytes: unsigned(stored.bytes.own),
            },
            upstream: StoreTotals {
                paths: unsigned(stored.paths.upstream),
                bytes: unsigned(stored.bytes.upstream),
            },
            upstream_budget_bytes: unsigned(state.budget().upstream_max_bytes),
            own_budget_bytes: unsigned(state.budget().own_max_bytes),
        },
        requests: requests(&totals, &devices),
        recent_pushes: recent
            .into_iter()
            .map(|push| ui::RecentPush {
                device: push.device.to_string(),
                store_path: push.root,
                pushed_at: push.pushed_at,
                uploaded: push.uploaded.map(|uploaded| ui::PushUploads {
                    paths: uploaded.paths,
                    nar_bytes: uploaded.nar_bytes,
                }),
            })
            .collect(),
        last_gc: metrics.last_gc_success(),
        last_budget_check: metrics.last_budget_success(),
        anonymous_reads: state.anonymous_reads() == AnonymousReads::Allowed,
    }))
}

fn requests(totals: &Totals<'_>, devices: &[Device]) -> Requests {
    let narinfo = |result| totals.narinfo_requests_with(result);
    let nar = |result| totals.nar_requests_with(result);
    Requests {
        narinfo: NarinfoRequests {
            own: narinfo(NarinfoResult::Own),
            upstream_copy: narinfo(NarinfoResult::UpstreamCopy),
            fetched: narinfo(NarinfoResult::Fetched),
            miss: narinfo(NarinfoResult::Miss),
            error: narinfo(NarinfoResult::Error),
        },
        nar: NarRequests {
            stored: nar(NarResult::Stored),
            fetched: nar(NarResult::Fetched),
            not_found: nar(NarResult::NotFound),
            error: nar(NarResult::Error),
        },
        nar_served_bytes: ServedBytes {
            own: totals.nar_bytes_served(speichr_db::Origin::Own),
            upstream: totals.nar_bytes_served(speichr_db::Origin::Upstream),
        },
        // The device table keeps every device that ever read, revoked ones included
        // (a name that was added again after a revocation counts once)
        authenticated_narinfo: devices
            .iter()
            .map(|device| &device.name)
            .collect::<HashSet<_>>()
            .into_iter()
            .map(|name| totals.device_narinfo_requests_of(name))
            .sum(),
    }
}

async fn devices(State(state): State<AppState>) -> Result<Json<Devices>, UiError> {
    let devices = state.db().list_devices().await?;
    let push_stats = state.db().push_stats().await?;
    let totals = state.totals();
    let devices = devices
        .into_iter()
        .map(|device| {
            let row = push_stats.get(&device.id).copied();
            device_row(&totals, &device, row)
        })
        .collect();
    Ok(Json(Devices {
        counted_since: totals.counted_since(),
        devices,
    }))
}

fn device_row(totals: &Totals<'_>, device: &Device, stats: Option<PushStats>) -> ui::Device {
    let uploads = |result| totals.uploads_of(&device.name, result);
    let pushes = |result| totals.pushes_of(&device.name, result);
    ui::Device {
        id: device.id.raw(),
        activity: DeviceActivity {
            uploads: Uploads {
                stored: uploads(UploadResult::Stored),
                already_stored: uploads(UploadResult::AlreadyStored),
                refused: uploads(UploadResult::Refused),
                failed: uploads(UploadResult::Failed),
            },
            upload_nar_bytes: totals.upload_nar_bytes_of(&device.name),
            pushes: Pushes {
                accepted: pushes(PushResult::Accepted),
                refused: pushes(PushResult::Refused),
                failed: pushes(PushResult::Failed),
            },
            downloads: downloads(totals, &device.name),
        },
        name: device.name.to_string(),
        created_at: device.created_at,
        last_used_at: device.last_used_at,
        revoked_at: device.revoked_at,
        last_push_at: stats.map(|stats| stats.last_push_at),
        pushes: stats.map_or(0, |stats| stats.count),
    }
}

fn downloads(totals: &Totals<'_>, device: &DeviceName) -> Downloads {
    Downloads {
        narinfo: totals.device_narinfo_requests_of(device),
        nar: totals.device_nar_requests_of(device),
        nar_bytes: totals.device_nar_bytes_served_of(device),
    }
}

async fn device(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ui::DeviceDetail>, UiError> {
    let id = parse_device_id(&id)?;
    let device = state
        .db()
        .device(id)
        .await?
        .ok_or_else(|| UiError::NotFound(format!("no device with the id {id}")))?;
    let tokens = state.db().tokens_of(id).await?;
    let push_stats = state.db().push_stats_of(id).await?;
    Ok(Json(ui::DeviceDetail {
        device: device_row(&state.totals(), &device, push_stats),
        tokens: tokens.into_iter().map(token_info).collect(),
    }))
}

fn token_info(token: DeviceTokenInfo) -> ui::TokenInfo {
    ui::TokenInfo {
        id: token.id.raw(),
        scope: api_scope(token.scope),
        label: token.label,
        created_at: token.created_at,
        last_used_at: token.last_used_at,
        revoked_at: token.revoked_at,
    }
}

pub(crate) const fn api_scope(scope: TokenScope) -> ui::TokenScope {
    match scope {
        TokenScope::Read => ui::TokenScope::Read,
        TokenScope::Write => ui::TokenScope::Write,
    }
}

pub(crate) const fn db_scope(scope: ui::TokenScope) -> TokenScope {
    match scope {
        ui::TokenScope::Read => TokenScope::Read,
        ui::TokenScope::Write => TokenScope::Write,
    }
}

/// An id in a path; one that is no number is a `400`.
pub(crate) fn parse_device_id(text: &str) -> Result<DeviceId, UiError> {
    parse_id(text).map(DeviceId::from_raw)
}

pub(crate) fn parse_id(text: &str) -> Result<i64, UiError> {
    text.parse()
        .map_err(|_| UiError::BadRequest(format!("`{text}` is not an id")))
}

#[derive(Deserialize)]
struct PathsParams {
    q: Option<String>,
    origin: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
}

/// The validated parameters of a search.
struct Search {
    text: String,
    origin: Option<speichr_db::Origin>,
    after: Option<StoreHash>,
    limit: usize,
}

impl TryFrom<PathsParams> for Search {
    type Error = UiError;

    fn try_from(params: PathsParams) -> Result<Self, UiError> {
        let text = params.q.unwrap_or_default();
        if text.chars().count() > MAX_QUERY_CHARS {
            return Err(UiError::BadRequest(format!(
                "q has more than {MAX_QUERY_CHARS} characters"
            )));
        }
        let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(UiError::BadRequest(format!(
                "limit {limit} is not between 1 and {MAX_LIMIT}"
            )));
        }
        let origin = params
            .origin
            .map(|origin| {
                speichr_db::Origin::parse(&origin).ok_or_else(|| {
                    UiError::BadRequest(format!("origin `{origin}` is not `own` or `upstream`"))
                })
            })
            .transpose()?;
        let after = params
            .after
            .map(|after| parse_hash(&after))
            .transpose()
            .map_err(|error| UiError::BadRequest(format!("after: {error}")))?;
        Ok(Self {
            text,
            origin,
            after,
            limit,
        })
    }
}

async fn paths(
    State(state): State<AppState>,
    params: Result<Query<PathsParams>, QueryRejection>,
) -> Result<Json<PathPage>, UiError> {
    let Query(params) = params.map_err(|rejection| UiError::BadRequest(rejection.body_text()))?;
    let search = Search::try_from(params)?;
    // One more than the page, to know whether another page follows
    let mut found = state
        .db()
        .search_paths(&PathSearch {
            text: &search.text,
            origin: search.origin,
            after: search.after.as_ref(),
            limit: search.limit + 1,
        })
        .await?;
    let more = found.len() > search.limit;
    found.truncate(search.limit);
    let next = more
        .then(|| found.last().map(|row| row.path.hash().to_string()))
        .flatten();
    Ok(Json(PathPage {
        paths: found.into_iter().map(summary).collect(),
        next,
    }))
}

fn summary(row: PathSummary) -> ui::PathSummary {
    ui::PathSummary {
        store_path: row.path,
        origin: ui_origin(row.origin),
        nar_size: unsigned(row.nar_size),
        file_size: row.file_size.map(unsigned),
        stored: row.stored,
        created_at: row.created_at,
        last_access_at: row.last_access_at,
    }
}

async fn path(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<ui::PathDetail>, UiError> {
    let hash = parse_hash(&hash).map_err(UiError::BadRequest)?;
    let detail = state
        .db()
        .path_detail(&hash, MAX_REFERRERS)
        .await?
        .ok_or_else(|| UiError::NotFound(format!("{hash} is not known")))?;
    Ok(Json(detail_body(detail)?))
}

fn detail_body(detail: PathDetail) -> Result<ui::PathDetail, UiError> {
    let PathDetail {
        record,
        references,
        referrers,
        pushes,
    } = detail;
    let StorePathRecord {
        hash,
        name,
        origin,
        nar_hash,
        nar_size,
        compression,
        file_hash,
        file_size,
        deriver,
        ca,
        signatures,
        object_key,
        created_at,
        last_access_at,
        ..
    } = record;
    let store_path = format!("{hash}-{name}").parse::<StorePath>()?;
    let deriver = deriver
        .map(|deriver| deriver.parse::<StorePath>())
        .transpose()?;
    Ok(ui::PathDetail {
        store_path,
        origin: ui_origin(origin),
        stored: object_key.is_some(),
        nar_hash,
        nar_size: unsigned(nar_size),
        file_hash,
        file_size: file_size.map(unsigned),
        compression,
        deriver,
        ca,
        signatures,
        created_at,
        last_access_at,
        references: references
            .into_iter()
            .map(|reference| ui::Reference {
                store_path: reference.path,
                known: reference.known,
                stored: reference.stored,
            })
            .collect(),
        referrers: referrers
            .into_iter()
            .map(|store_path| ui::Referrer { store_path })
            .collect(),
        pushes: pushes
            .into_iter()
            .map(|push| ui::PathPush {
                device: push.device.to_string(),
                pushed_at: push.pushed_at,
            })
            .collect(),
    })
}

fn parse_hash(text: &str) -> Result<StoreHash, String> {
    text.parse()
        .map_err(|error: speichr_db::InvalidStoreHash| error.to_string())
}

/// Sizes are never negative in the database; a bad value would be shown as 0.
fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or_default()
}

const fn ui_origin(origin: speichr_db::Origin) -> ui::Origin {
    match origin {
        speichr_db::Origin::Own => ui::Origin::Own,
        speichr_db::Origin::Upstream => ui::Origin::Upstream,
    }
}
