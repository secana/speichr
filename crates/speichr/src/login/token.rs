//! `POST /auth/token`: the login with an admin token, for a server without an identity provider.
//! The session belongs to the owner of the token and ends when the token is revoked.

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use serde::Deserialize;
use tracing::{error, info, warn};

use super::routes::{SessionSource, session_cookie, start_session};
use super::session::{Rejection, token_owner};
use crate::AppState;

#[derive(Deserialize)]
pub(super) struct TokenLogin {
    token: String,
}

pub(super) async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<TokenLogin>, JsonRejection>,
) -> Response {
    match start(&state, &headers, body).await {
        Ok(id) => {
            let set = session_cookie(state.login(), &id);
            (
                StatusCode::NO_CONTENT,
                AppendHeaders([(header::SET_COOKIE, set)]),
            )
                .into_response()
        }
        Err(rejection) => rejection.into_response(),
    }
}

/// Checks the request and starts the session; returns its id, or why there is none.
async fn start(
    state: &AppState,
    headers: &HeaderMap,
    body: Result<Json<TokenLogin>, JsonRejection>,
) -> Result<String, Rejection> {
    let login = state.login();
    if !login.offers_token_login() {
        return Err(Rejection::ProviderLogin);
    }
    if !login.same_origin(headers) {
        warn!("refused a login with an admin token from another origin");
        return Err(Rejection::ForeignOrigin);
    }
    // The rejection could quote the body, which holds the token
    let Ok(Json(TokenLogin { token })) = body else {
        return Err(Rejection::MalformedTokenLogin);
    };
    let owner = token_owner(state, &token)
        .await
        .map_err(|rejection| match rejection {
            Rejection::Unauthorized => {
                warn!("refused a login with an invalid admin token");
                Rejection::InvalidToken
            }
            rejection => rejection,
        })?;
    let source = SessionSource::AdminToken(owner.token);
    let id = start_session(state, owner.user.id, source)
        .await
        .map_err(|error| {
            error!(%error, "cannot start the session of an admin token");
            Rejection::Internal
        })?;
    info!(user = %owner.user.name, token = %owner.token, "logged in with an admin token");
    Ok(id)
}
