use axum::body::Body;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use speichr_api::{DeviceInfo, UPLOADS, UPLOADS_MISSING};

use crate::body::{BodyError, next_chunk};
use crate::failure::Failure;
use crate::{AppState, AuthenticatedDevice, pushes, upload, upload_filter};

/// The routes below `/api/v1/` that need a device token.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(speichr_api::DEVICE, get(device))
        .route(UPLOADS_MISSING, post(upload_filter::missing))
        .route(&format!("{UPLOADS}/{{basename}}"), put(upload::put))
        .route(speichr_api::PUSHES, post(pushes::push))
}

/// Tells the agent which device its token belongs to.
async fn device(device: AuthenticatedDevice) -> Json<DeviceInfo> {
    Json(DeviceInfo {
        name: device.name.to_string(),
    })
}

/// The JSON body of a request, read up to `upload.max_batch_paths` times `bytes_per_path` bytes,
/// with the idle timeout between chunks. What is wrong with it is named in the answer.
pub(crate) async fn read_json<T: DeserializeOwned>(
    state: &AppState,
    body: Body,
) -> Result<T, Failure> {
    let config = state.upload();
    let limit = config.max_batch_paths.saturating_mul(config.bytes_per_path);
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = next_chunk(&mut stream, config.idle_timeout)
        .await
        .map_err(|error| {
            let reason = format!("the body could not be read: {error}");
            match error {
                BodyError::Stalled(_) => Failure::RequestTimeout(reason),
                BodyError::Broken(_) => Failure::BrokenBody(reason),
            }
        })?
    {
        if bytes.len() + chunk.len() > limit {
            return Err(Failure::TooLarge(format!(
                "a request {} {} paths of at most {} bytes of JSON each",
                speichr_api::BATCH_LIMIT_PHRASE,
                config.max_batch_paths,
                config.bytes_per_path
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| Failure::BadRequest(format!("invalid request body: {error}")))
}
