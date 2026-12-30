//! `POST /api/v1/uploads/missing`: which of the announced paths the device has to upload.
//!
//! A path that is stored (own or upstream) is not requested, and its last access is touched so
//! that the garbage collection leaves it alone until the push that follows. For the rest the
//! upstreams decide: a path an upstream has is stored as an upstream path and not requested,
//! whatever the device built (Nix would substitute the upstream copy anyway). An upstream that
//! cannot be asked, or whose narinfo cannot be stored, never blocks a push: the path is
//! requested, which costs space at worst.

use std::collections::HashSet;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use chrono::{DateTime, Utc};
use speichr_api::{MissingRequest, MissingResponse, PathInfo};
use speichr_db::{StoreHash, UploadIntent};
use speichr_protocol::StorePath;
use tracing::warn;

use crate::api::read_json;
use crate::failure::Failure;
use crate::pull_through::{self, StoreError, lookup_narinfo};
use crate::upstream::Lookup;
use crate::{AppState, AuthenticatedDevice};

pub(crate) async fn missing(
    State(state): State<AppState>,
    device: AuthenticatedDevice,
    body: Body,
) -> Result<Json<MissingResponse>, Failure> {
    let request: MissingRequest = read_json(&state, body).await?;
    let announced = check(&state, request.paths)?;
    let hashes: Vec<StoreHash> = announced
        .iter()
        .map(|path| StoreHash::from(&path.store_path))
        .collect();
    let now = state.clock().now();

    let stored = state.db().existing_hashes(&hashes).await?;
    let present: Vec<(StoreHash, _)> = hashes
        .iter()
        .filter(|hash| stored.contains(*hash))
        .map(|hash| (hash.clone(), now))
        .collect();
    state.db().touch_paths(&present).await?;

    let unknown: Vec<&PathInfo> = announced
        .iter()
        .filter(|path| !stored.contains(&StoreHash::from(&path.store_path)))
        .collect();
    let requested = ask_upstreams(&state, unknown, now).await?;
    check_sizes(&state, &requested)?;

    let intents: Vec<UploadIntent> = requested
        .iter()
        .map(|path| intent(path, &device, now))
        .collect();
    state.db().put_upload_intents(&intents).await?;
    Ok(Json(MissingResponse {
        upload: requested
            .into_iter()
            .map(|path| path.store_path.clone())
            .collect(),
    }))
}

/// The announced paths, each once, in the order of the request. Refuses a request with more
/// paths than allowed and a deriver that is not a `.drv`.
fn check(state: &AppState, paths: Vec<PathInfo>) -> Result<Vec<PathInfo>, Failure> {
    let config = state.upload();
    if paths.len() > config.max_batch_paths {
        return Err(Failure::TooLarge(format!(
            "a request {} {} paths, this one has {}",
            speichr_api::BATCH_LIMIT_PHRASE,
            config.max_batch_paths,
            paths.len()
        )));
    }
    let mut seen = HashSet::new();
    let mut checked = Vec::with_capacity(paths.len());
    for info in paths {
        if let Some(deriver) = info.deriver.as_ref().filter(|deriver| !is_drv(deriver)) {
            return Err(Failure::BadRequest(format!(
                "the deriver {deriver} of {} is not a .drv",
                info.store_path
            )));
        }
        if seen.insert(StoreHash::from(&info.store_path)) {
            checked.push(info);
        }
    }
    Ok(checked)
}

// Store path names are case sensitive: `.DRV` is not a derivation
fn is_drv(path: &StorePath) -> bool {
    path.name().as_str().strip_suffix(".drv").is_some()
}

/// Refuses a path whose NAR is above the maximum size. Only paths that the device has to upload
/// count: a closure may hold a large path that the server has already.
fn check_sizes(state: &AppState, requested: &[&PathInfo]) -> Result<(), Failure> {
    let max = state.upload().max_nar_size;
    match requested.iter().find(|info| info.nar_size.get() > max) {
        Some(info) => Err(Failure::TooLarge(format!(
            "the NAR of {} has {} bytes, the limit is {max}",
            info.store_path, info.nar_size
        ))),
        None => Ok(()),
    }
}

/// What the upstreams say about a path that is not stored.
enum Verdict {
    /// An upstream has it, and it is stored now
    Present,
    /// Every upstream answered `not found`
    Absent,
    /// The upstreams could not be asked, or what they sent cannot be stored
    Unknown,
}

/// The paths of `unknown` that the device has to upload. Paths that an upstream has are stored;
/// paths that no upstream has are remembered as misses.
async fn ask_upstreams<'a>(
    state: &AppState,
    unknown: Vec<&'a PathInfo>,
    now: DateTime<Utc>,
) -> Result<Vec<&'a PathInfo>, Failure> {
    if !state.upstreams().enabled() {
        return Ok(unknown);
    }
    let hashes: Vec<StoreHash> = unknown
        .iter()
        .map(|path| StoreHash::from(&path.store_path))
        .collect();
    let fresh = state
        .db()
        .fresh_misses(&hashes, now - state.upstreams().negative_ttl())
        .await?;
    let (known_misses, to_ask): (Vec<&PathInfo>, Vec<&PathInfo>) = unknown
        .iter()
        .copied()
        .partition(|path| fresh.contains(&StoreHash::from(&path.store_path)));

    // The narinfo semaphore of the upstreams bounds how many requests run at once
    let verdicts = futures::future::join_all(to_ask.iter().map(|path| lookup(state, path))).await;
    let mut requested: HashSet<StoreHash> = known_misses
        .iter()
        .map(|path| StoreHash::from(&path.store_path))
        .collect();
    let mut new_misses = Vec::new();
    for (path, verdict) in to_ask.iter().zip(verdicts) {
        let hash = StoreHash::from(&path.store_path);
        match verdict? {
            Verdict::Present => {}
            Verdict::Absent => {
                new_misses.push(hash.clone());
                requested.insert(hash);
            }
            Verdict::Unknown => {
                requested.insert(hash);
            }
        }
    }
    state.db().record_misses(&new_misses, now).await?;
    Ok(unknown
        .into_iter()
        .filter(|path| requested.contains(&StoreHash::from(&path.store_path)))
        .collect())
}

async fn lookup(state: &AppState, path: &PathInfo) -> Result<Verdict, Failure> {
    let hash = StoreHash::from(&path.store_path);
    match lookup_narinfo(state, &hash).await {
        Ok(Lookup::Found(found)) => match pull_through::store(state, &hash, &found).await {
            Ok(Some(_)) => Ok(Verdict::Present),
            // The row that another request stored is gone again
            Ok(None) => Ok(Verdict::Unknown),
            Err(StoreError::Record(error)) => {
                warn!(%error, "cannot store the narinfo of an upstream; the path is requested");
                Ok(Verdict::Unknown)
            }
            Err(error @ StoreError::Database(_)) => Err(error.into()),
        },
        Ok(Lookup::Missing) => Ok(Verdict::Absent),
        // Already logged with the upstream and the reason
        Err(_) => Ok(Verdict::Unknown),
    }
}

fn intent(info: &PathInfo, device: &AuthenticatedDevice, now: DateTime<Utc>) -> UploadIntent {
    UploadIntent {
        hash: StoreHash::from(&info.store_path),
        name: info.store_path.name().clone(),
        device: device.id,
        nar_hash: info.nar_hash,
        nar_size: info.nar_size,
        references: info.references.clone(),
        deriver: info.deriver.clone(),
        ca: info.ca.clone(),
        created_at: now,
    }
}
