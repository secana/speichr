//! `POST /api/v1/pushes`: roots whose closure is complete on the server.
//!
//! A push is accepted only when every root is stored and every path that the roots reach
//! through the stored paths' references is stored too, own or upstream. A push that is not
//! complete is refused with the paths that are missing and records nothing. The records are the
//! roots of the garbage collection.

use std::collections::HashSet;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use speichr_api::{PushConflict, PushRequest};
use speichr_db::StoreHash;
use speichr_protocol::StorePath;

use crate::api::read_json;
use crate::failure::Failure;
use crate::metrics::PushResult;
use crate::{AppState, AuthenticatedDevice};

pub(crate) async fn push(
    State(state): State<AppState>,
    device: AuthenticatedDevice,
    body: Body,
) -> Result<Response, Failure> {
    let pushed = record_push(&state, &device, body).await;
    match &pushed {
        Ok(Pushed::Accepted) => state.metrics().push(&device.name, PushResult::Accepted),
        Err(Failure::Internal | Failure::RequestTimeout(_) | Failure::BrokenBody(_)) => {
            state.metrics().push(&device.name, PushResult::Failed);
        }
        Ok(Pushed::Incomplete(_)) | Err(_) => {
            state.metrics().push(&device.name, PushResult::Refused);
        }
    }
    Ok(match pushed? {
        Pushed::Accepted => StatusCode::NO_CONTENT.into_response(),
        Pushed::Incomplete(missing) => {
            (StatusCode::CONFLICT, Json(PushConflict { missing })).into_response()
        }
    })
}

enum Pushed {
    Accepted,
    /// Paths of the closure that the server does not have
    Incomplete(Vec<StorePath>),
}

async fn record_push(
    state: &AppState,
    device: &AuthenticatedDevice,
    body: Body,
) -> Result<Pushed, Failure> {
    let request: PushRequest = read_json(state, body).await?;
    let roots = distinct(state, request.roots)?;
    let hashes: Vec<StoreHash> = roots.iter().map(StoreHash::from).collect();

    let stored = state.db().existing_hashes(&hashes).await?;
    let mut missing: Vec<StorePath> = roots
        .iter()
        .filter(|root| !stored.contains(&StoreHash::from(*root)))
        .cloned()
        .collect();
    let stored_roots: Vec<StoreHash> = hashes
        .iter()
        .filter(|hash| stored.contains(hash))
        .cloned()
        .collect();
    missing.extend(state.db().missing_in_closure(&stored_roots).await?);
    let missing = distinct_paths(missing);
    if !missing.is_empty() {
        return Ok(Pushed::Incomplete(missing));
    }
    state
        .db()
        .record_pushes(device.id, &hashes, state.clock().now())
        .await?;
    Ok(Pushed::Accepted)
}

/// The roots, each once, in the order of the request; at least one and at most the limit.
fn distinct(state: &AppState, roots: Vec<StorePath>) -> Result<Vec<StorePath>, Failure> {
    let limit = state.upload().max_batch_paths;
    if roots.is_empty() {
        return Err(Failure::BadRequest("a push needs at least one root".into()));
    }
    if roots.len() > limit {
        return Err(Failure::TooLarge(format!(
            "a push {} {limit} roots, this one has {}",
            speichr_api::BATCH_LIMIT_PHRASE,
            roots.len()
        )));
    }
    Ok(distinct_paths(roots))
}

/// Each store hash once, in the order given.
fn distinct_paths(paths: Vec<StorePath>) -> Vec<StorePath> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(StoreHash::from(path)))
        .collect()
}
