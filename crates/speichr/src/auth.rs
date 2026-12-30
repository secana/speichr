use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use speichr_db::{DeviceId, DeviceName, TokenId, TokenOwner, TokenScope};
use tracing::{error, warn};

use crate::{AppState, DeviceToken};

/// A token writes its last use at most this often.
const LAST_USE_INTERVAL: TimeDelta = TimeDelta::seconds(60);

/// The device that sent a valid `Authorization: Bearer <token>`. Extracting it is what protects
/// a route of `/api/v1/`.
#[derive(Debug, Clone)]
pub struct AuthenticatedDevice {
    pub id: DeviceId,
    pub name: DeviceName,
}

/// Why a request is not authenticated. Every credential problem gets the same answer, so it
/// reveals nothing about which tokens exist; only a valid token of the wrong scope is told apart.
pub enum AuthRejection {
    Unauthorized,
    ReadOnlyToken,
    Internal,
}

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
                "unauthorized",
            )
                .into_response(),
            Self::ReadOnlyToken => {
                (StatusCode::FORBIDDEN, "this token may only read").into_response()
            }
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
}

impl FromRequestParts<AppState> for AuthenticatedDevice {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers).ok_or(AuthRejection::Unauthorized)?;
        let owner = state
            .token_owner(&token.hash())
            .await
            .map_err(|error| {
                error!(%error, "cannot look up the device token");
                AuthRejection::Internal
            })?
            .ok_or(AuthRejection::Unauthorized)?;
        if owner.scope != TokenScope::Write {
            return Err(AuthRejection::ReadOnlyToken);
        }
        record_use(state, &owner).await;
        Ok(Self {
            id: owner.device,
            name: owner.name,
        })
    }
}

/// Writes the use of the token unless it wrote within the last minute. A failed write is
/// logged and does not fail the request.
pub(crate) async fn record_use(state: &AppState, owner: &TokenOwner) {
    let now = state.clock().now();
    if state.last_uses().is_due(owner.token, now)
        && let Err(error) = state.db().touch_token(owner.token, now).await
    {
        warn!(%error, device = %owner.name, "cannot record the use of the token");
    }
}

/// The text after `Bearer` in the `Authorization` header, if the header has the scheme.
pub(crate) fn bearer_value(headers: &HeaderMap) -> Option<&str> {
    scheme_credentials(headers, "bearer")
}

/// The credentials of the `Authorization` header when its scheme is `scheme` (any case).
pub(crate) fn scheme_credentials<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (found, credentials) = value.split_once(' ')?;
    found.eq_ignore_ascii_case(scheme).then_some(credentials)
}

fn bearer_token(headers: &HeaderMap) -> Option<DeviceToken> {
    DeviceToken::parse(bearer_value(headers)?).ok()
}

/// When each token last wrote its use to the database, so a burst of requests writes once.
#[derive(Debug)]
pub(crate) struct LastUseWrites<Id = TokenId>(Mutex<HashMap<Id, DateTime<Utc>>>);

impl<Id> Default for LastUseWrites<Id> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<Id: Hash + Eq> LastUseWrites<Id> {
    /// True, and remembers `now`, when the token has not written for a minute. A clock that went
    /// back counts as due, or the token would not write until the clock catches up.
    pub(crate) fn is_due(&self, id: Id, now: DateTime<Utc>) -> bool {
        let mut writes = self.lock();
        if writes
            .get(&id)
            .is_some_and(|last| (TimeDelta::zero()..LAST_USE_INTERVAL).contains(&(now - *last)))
        {
            return false;
        }
        writes.insert(id, now);
        true
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Id, DateTime<Utc>>> {
        // The map holds plain timestamps, valid even if a holder panicked
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
