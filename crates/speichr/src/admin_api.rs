//! The admin API below `/api/v1/admin/` (types in [`speichr_api::admin`]): it adds and revokes
//! devices, issues, rotates and revokes their tokens, and lists, issues and revokes the admin
//! tokens of the caller. All routes `POST` except the list of the admin tokens. A new secret
//! leaves the server only in a `201` answer with `Cache-Control: no-store`; it is never logged.
//! A handler that revokes or rotates a token or revokes a device removes the entries of the token
//! cache (`AppState::token_cache`) after the database change: nothing else changes tokens.

use axum::Extension;
use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use speichr_api::admin::{
    self, AdminTokenInfo, AdminTokens, CreateAdminToken, CreateDevice, CreateToken, CreatedDevice,
    DeviceRef, IssuedAdminToken, IssuedToken, TokenScope as ApiScope,
};
use speichr_db::{
    AdminTokenId, DbError, DeviceId, DeviceName, NewAdminToken, NewDeviceTokens, NewToken, TokenId,
    TokenLabel, UserId,
};
use tracing::{Instrument as _, error, info};

use crate::login::{self, AdminCaller};
use crate::ui_api::{UiError, api_scope, db_scope, parse_device_id, parse_id};
use crate::{AdminToken, AppState, DeviceToken};

/// Every route is behind the admin check of `login::require_admin_change`, which is a layer: a
/// route added here is guarded without its handler asking.
pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route(admin::DEVICES, post(create_device))
        .route(admin::DEVICE_REVOKE, post(revoke_device))
        .route(admin::DEVICE_TOKENS, post(create_token))
        .route(admin::TOKEN_ROTATE, post(rotate_token))
        .route(admin::TOKEN_REVOKE, post(revoke_token))
        .route(
            admin::ADMIN_TOKENS,
            get(list_admin_tokens).post(create_admin_token),
        )
        .route(admin::ADMIN_TOKEN_REVOKE, post(revoke_admin_token))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            login::require_admin_change,
        ))
}

/// A `201` with a secret in the body.
fn issued(body: impl serde::Serialize) -> Response {
    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

fn json_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, UiError> {
    body.map(|Json(body)| body)
        .map_err(|rejection| UiError::BadRequest(rejection.body_text()))
}

/// The database errors that the caller can fix get their status, the others are logged.
fn failure(error: DbError) -> UiError {
    match error {
        DbError::UnknownDevice { .. }
        | DbError::UnknownToken { .. }
        | DbError::UnknownAdminToken { .. } => UiError::NotFound(error.to_string()),
        DbError::DeviceExists { .. }
        | DbError::DeviceRevoked { .. }
        | DbError::TokenRevoked { .. }
        | DbError::AdminTokenRevoked { .. } => UiError::Conflict(error.to_string()),
        other => {
            error!(error = %other, "cannot change the devices");
            UiError::Internal
        }
    }
}

fn new_token() -> Result<DeviceToken, UiError> {
    Ok(DeviceToken::generate()?)
}

fn label_of(label: Option<String>) -> Result<Option<TokenLabel>, UiError> {
    label
        .filter(|label| !label.is_empty())
        .map(|label| label.parse::<TokenLabel>())
        .transpose()
        .map_err(|error| UiError::BadRequest(error.to_string()))
}

async fn create_device(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    body: Result<Json<CreateDevice>, JsonRejection>,
) -> Result<Response, UiError> {
    let request = json_body(body)?;
    let name = request
        .name
        .parse::<DeviceName>()
        .map_err(|error| UiError::BadRequest(error.to_string()))?;
    let read = new_token()?;
    let write = request.write.then(new_token).transpose()?;
    let hashes = NewDeviceTokens {
        read: read.hash(),
        write: write.as_ref().map(DeviceToken::hash),
    };
    let stored = name.clone();
    let added = spawned_change(
        &state,
        move |state| async move {
            state
                .db()
                .add_device(&stored, &hashes, state.clock().now())
                .await
        },
        move |added| {
            info!(
                admin = %caller,
                action = "add device",
                device = %added.device,
                read_token = %added.read,
                write_token = ?added.write.map(TokenId::raw),
                "admin change"
            );
        },
    )
    .await?;
    state.metrics().create_device_series(&name);
    let issued_token = |id: TokenId, scope, token: &DeviceToken| IssuedToken {
        id: id.raw(),
        scope,
        label: None,
        secret: token.expose().to_string(),
    };
    let mut tokens = vec![issued_token(added.read, ApiScope::Read, &read)];
    if let (Some(id), Some(token)) = (added.write, &write) {
        tokens.push(issued_token(id, ApiScope::Write, token));
    }
    Ok(issued(CreatedDevice {
        device: DeviceRef {
            id: added.device.raw(),
            name: name.to_string(),
        },
        tokens,
    }))
}

/// Runs the database change and then the removal of the token cache entries in one spawned task,
/// so both finish when the client goes away and drops the handler. The entries go also after a
/// failed change: the cache then holds nothing the database does not. The audit line is written
/// in the task too, once the change succeeded, so a disconnected client does not lose it.
async fn changed_and_forgotten<T, Change, Fut>(
    state: &AppState,
    change: Change,
    forget: impl FnOnce(&AppState) + Send + 'static,
    audit: impl FnOnce(&T) + Send + 'static,
) -> Result<T, UiError>
where
    T: Send + 'static,
    Change: FnOnce(AppState) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, DbError>> + Send,
{
    let state = state.clone();
    // The task keeps the request span, so its audit line carries the method and URI
    let task = tokio::spawn(
        async move {
            let changed = change(state.clone()).await;
            forget(&state);
            if let Ok(value) = &changed {
                audit(value);
            }
            changed
        }
        .in_current_span(),
    );
    task.await?.map_err(failure)
}

/// [`changed_and_forgotten`] for a change that leaves the token cache as it is: a new device or
/// token, or an admin token, which the cache never holds.
async fn spawned_change<T, Change, Fut>(
    state: &AppState,
    change: Change,
    audit: impl FnOnce(&T) + Send + 'static,
) -> Result<T, UiError>
where
    T: Send + 'static,
    Change: FnOnce(AppState) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, DbError>> + Send,
{
    changed_and_forgotten(state, change, |_| {}, audit).await
}

async fn revoke_device(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    Path(id): Path<String>,
) -> Result<StatusCode, UiError> {
    let id = parse_device_id(&id)?;
    changed_and_forgotten(
        &state,
        move |state| async move {
            state
                .db()
                .revoke_device_by_id(id, state.clock().now())
                .await
        },
        move |state| state.token_cache().forget_device(id),
        move |()| info!(admin = %caller, action = "revoke device", device = %id, "admin change"),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_token(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    Path(id): Path<String>,
    body: Result<Json<CreateToken>, JsonRejection>,
) -> Result<Response, UiError> {
    let device: DeviceId = parse_device_id(&id)?;
    let request = json_body(body)?;
    let label = label_of(request.label)?;
    let token = new_token()?;
    let hash = token.hash();
    let scope = db_scope(request.scope);
    let stored_label = label.clone();
    let created = spawned_change(
        &state,
        move |state| async move {
            state
                .db()
                .add_token_to_active_device(&NewToken {
                    device,
                    scope,
                    label: stored_label.as_ref().map(TokenLabel::as_str),
                    token_hash: &hash,
                    created_at: state.clock().now(),
                })
                .await
        },
        move |created| {
            info!(
                admin = %caller,
                action = "add token",
                device = %device,
                token = %created,
                "admin change"
            );
        },
    )
    .await?;
    Ok(issued(IssuedToken {
        id: created.raw(),
        scope: api_scope(scope),
        label: label.map(|label| label.to_string()),
        secret: token.expose().to_string(),
    }))
}

async fn rotate_token(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    Path(id): Path<String>,
) -> Result<Response, UiError> {
    let old = TokenId::from_raw(parse_id(&id)?);
    let token = new_token()?;
    let hash = token.hash();
    let created = changed_and_forgotten(
        &state,
        move |state| async move {
            state
                .db()
                .rotate_token(old, &hash, state.clock().now())
                .await
        },
        move |state| state.token_cache().forget_token(old),
        move |created| {
            info!(
                admin = %caller,
                action = "rotate token",
                token = %old,
                new_token = %created.id,
                "admin change"
            );
        },
    )
    .await?;
    Ok(issued(IssuedToken {
        id: created.id.raw(),
        scope: api_scope(created.scope),
        label: created.label,
        secret: token.expose().to_string(),
    }))
}

async fn revoke_token(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    Path(id): Path<String>,
) -> Result<StatusCode, UiError> {
    let id = TokenId::from_raw(parse_id(&id)?);
    changed_and_forgotten(
        &state,
        move |state| async move { state.db().revoke_token(id, state.clock().now()).await },
        move |state| state.token_cache().forget_token(id),
        move |()| info!(admin = %caller, action = "revoke token", token = %id, "admin change"),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The stored user of the caller, whose admin tokens the request manages. The development user
/// has no account, so no tokens.
fn own_user(caller: &AdminCaller) -> Result<UserId, UiError> {
    caller.user_id().ok_or_else(|| {
        UiError::BadRequest("this user has no stored account and so no admin tokens".to_string())
    })
}

async fn list_admin_tokens(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
) -> Result<Json<AdminTokens>, UiError> {
    let tokens = state
        .db()
        .admin_tokens_of(own_user(&caller)?)
        .await
        .map_err(failure)?;
    Ok(Json(AdminTokens {
        tokens: tokens
            .into_iter()
            .map(|token| AdminTokenInfo {
                id: token.id.raw(),
                label: token.label,
                created_at: token.created_at,
                last_used_at: token.last_used_at,
                revoked_at: token.revoked_at,
            })
            .collect(),
    }))
}

async fn create_admin_token(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    body: Result<Json<CreateAdminToken>, JsonRejection>,
) -> Result<Response, UiError> {
    if caller.is_by_token() {
        return Err(UiError::Forbidden(
            "admin tokens are created with a login or speichr user token create".to_string(),
        ));
    }
    let user = own_user(&caller)?;
    let label = label_of(json_body(body)?.label)?;
    let token = AdminToken::generate()?;
    let hash = token.hash();
    let stored_label = label.clone();
    let id = spawned_change(
        &state,
        move |state| async move {
            state
                .db()
                .add_admin_token(&NewAdminToken {
                    user,
                    label: stored_label.as_ref(),
                    token_hash: &hash,
                    created_at: state.clock().now(),
                })
                .await
        },
        move |id| info!(admin = %caller, action = "add admin token", token = %id, "admin change"),
    )
    .await?;
    Ok(issued(IssuedAdminToken {
        id: id.raw(),
        label: label.map(|label| label.to_string()),
        secret: token.expose().to_string(),
    }))
}

async fn revoke_admin_token(
    State(state): State<AppState>,
    Extension(caller): Extension<AdminCaller>,
    Path(id): Path<String>,
) -> Result<StatusCode, UiError> {
    let user = own_user(&caller)?;
    let id = AdminTokenId::from_raw(parse_id(&id)?);
    spawned_change(
        &state,
        move |state| async move {
            state
                .db()
                .revoke_admin_token(user, id, state.clock().now())
                .await
        },
        move |()| info!(admin = %caller, action = "revoke admin token", token = %id, "admin change"),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
