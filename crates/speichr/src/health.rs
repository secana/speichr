use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use speichr_storage::ObjectKey;
use tracing::warn;

use crate::AppState;

/// A prefix that holds no objects: listing it fails only when the storage does not answer or
/// its S3 bucket is missing (`Storage::check`).
const STORAGE_PROBE_KEY: &str = "health-probe";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/health/live", get(|| async { "ok" }))
        .route("/health/ready", get(ready))
}

async fn ready(State(state): State<AppState>) -> Result<&'static str, (StatusCode, &'static str)> {
    if let Err(error) = state.db().ping().await {
        warn!(%error, "not ready: the database does not answer");
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "the database does not answer",
        ));
    }
    let key = ObjectKey::new(STORAGE_PROBE_KEY).expect("the probe key is a valid object key");
    if let Err(error) = state.storage().check(&key).await {
        warn!(%error, "not ready: the storage does not answer");
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "the storage does not answer",
        ));
    }
    Ok("ok")
}
