//! `/auth/login`, `/auth/callback`, `/auth/token` and `/auth/logout`.

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{AppendHeaders, Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use speichr_db::{AdminTokenId, LoginIdentity, NewSession, SessionHash, UserId};
use tracing::{error, warn};

use super::oidc::{Identity, Oidc, OidcError};
use super::{LOGIN_COOKIE, Login, cookie, random_token, token};
use crate::{AppState, Error};

/// Names `name-2` to `name-1000` are tried when a user name is taken.
const MAX_NAME_ATTEMPTS: u32 = 1000;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/token", post(token::login))
        .route("/auth/logout", post(logout))
}

#[derive(Deserialize)]
struct LoginParams {
    next: Option<String>,
}

/// Where the login goes after it: a path of this server. Everything else, also what a browser
/// could read as another host (`//host`, `/\host`), is the start page.
fn safe_next(next: Option<String>) -> String {
    next.filter(|next| {
        next.is_ascii()
            && next.starts_with('/')
            && !next.starts_with("//")
            && !next.contains('\\')
            && !next.chars().any(char::is_control)
    })
    .unwrap_or_else(|| "/".to_string())
}

/// The login page of the UI, where an admin token logs in.
fn token_login_page(next: &str) -> Redirect {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("next", next)
        .finish();
    Redirect::to(&format!("/login?{query}"))
}

async fn login(State(state): State<AppState>, Query(params): Query<LoginParams>) -> Response {
    let login = state.login();
    let next = safe_next(params.next);
    let Some(oidc) = &login.oidc else {
        return token_login_page(&next).into_response();
    };
    let (url, pending) = match oidc.start(next).await {
        Ok(started) => started,
        Err(error) => {
            warn!(%error, "cannot start the login");
            return failure_page(
                StatusCode::BAD_GATEWAY,
                "The identity provider is not reachable.",
                None,
            );
        }
    };
    let value = match random_token() {
        Ok(value) => value,
        Err(error) => {
            error!(%error, "cannot generate the login cookie");
            return failure_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server could not start the login.",
                None,
            );
        }
    };
    login
        .pending
        .insert(SessionHash::of(&value), pending, state.clock().now());
    let set = cookie::set(
        LOGIN_COOKIE,
        &value,
        login.login_cookie_attributes(),
        super::pending::LOGIN_TIMEOUT.num_seconds(),
    );
    (
        AppendHeaders([(header::SET_COOKIE, set)]),
        Redirect::to(url.as_str()),
    )
        .into_response()
}

#[derive(Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Why a callback did not log the user in.
enum CallbackFailure {
    /// The provider ended the login with an error; the text comes from the query
    Provider(String),
    NoLogin,
    Incomplete,
    WrongState,
    /// The provider's answer is wrong (code, token) or it cannot be asked
    Answer(OidcError),
    SignIn(Error),
}

impl CallbackFailure {
    /// Logs the failure and returns the status and the fixed text of the page.
    fn report(&self) -> (StatusCode, &'static str) {
        const NOT_HERE: &str = "The login was not started in this browser or took too long.";
        match self {
            Self::Provider(shown) => {
                warn!(provider_error = ?shown, "the identity provider ended the login with an error");
                (
                    StatusCode::BAD_REQUEST,
                    "The identity provider did not log you in.",
                )
            }
            Self::NoLogin => {
                warn!(
                    "the callback has no login in progress: no login cookie, or the login expired"
                );
                (StatusCode::BAD_REQUEST, NOT_HERE)
            }
            Self::Incomplete => {
                warn!("the callback has no code or no state");
                (StatusCode::BAD_REQUEST, "The login answer is incomplete.")
            }
            Self::WrongState => {
                warn!("the state of the callback does not belong to the login");
                (StatusCode::BAD_REQUEST, NOT_HERE)
            }
            Self::Answer(error) => {
                warn!(%error, "cannot finish the login");
                (
                    StatusCode::BAD_GATEWAY,
                    "The identity provider's answer could not be used.",
                )
            }
            Self::SignIn(error) => {
                error!(%error, "cannot sign the user in");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The server could not log you in.",
                )
            }
        }
    }
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Response {
    let login = state.login();
    let Some(oidc) = &login.oidc else {
        return token_login_page("/").into_response();
    };
    let clear_login = cookie::clear(LOGIN_COOKIE, login.login_cookie_attributes());
    let (session, next) = match finish_callback(&state, oidc, &headers, params).await {
        Ok(done) => done,
        Err(failure) => {
            let (status, text) = failure.report();
            return failure_page(status, text, Some(clear_login));
        }
    };
    let set_session = session_cookie(login, &session);
    (
        AppendHeaders([
            (header::SET_COOKIE, set_session),
            (header::SET_COOKIE, clear_login),
        ]),
        Redirect::to(&next),
    )
        .into_response()
}

/// Checks the callback, logs the user in and returns the session id and where to go next.
async fn finish_callback(
    state: &AppState,
    oidc: &Oidc,
    headers: &HeaderMap,
    params: CallbackParams,
) -> Result<(String, String), CallbackFailure> {
    let login = state.login();
    let now = state.clock().now();
    // The login is taken even when the provider reports an error: it is used once
    let pending = cookie::read(headers, LOGIN_COOKIE)
        .and_then(|value| login.pending.take(&SessionHash::of(value), now));
    if let Some(error) = params.error {
        // The text comes from the query: escaped and short
        return Err(CallbackFailure::Provider(error.chars().take(100).collect()));
    }
    let pending = pending.ok_or(CallbackFailure::NoLogin)?;
    let (Some(code), Some(sent_state)) = (params.code, params.state) else {
        return Err(CallbackFailure::Incomplete);
    };
    let next = pending.next.clone();
    let identity =
        oidc.finish(pending, code, &sent_state, now)
            .await
            .map_err(|error| match error {
                OidcError::State => CallbackFailure::WrongState,
                error => CallbackFailure::Answer(error),
            })?;
    let session = sign_in(state, identity, now)
        .await
        .map_err(CallbackFailure::SignIn)?;
    Ok((session, next))
}

/// Logs the user in, makes them admin if `auth.admins` names them while there is no admin, and
/// starts the session. Returns the session id for the cookie.
///
/// `auth.admins` are the provider's user names: the stored name can differ (`alice-2` when
/// another user has `alice`), so only the provider's counts. Once there is an admin, admins are
/// not made from this list anymore. The check and the promotion are not one step: two listed
/// names that log in at the same moment may both become admin, which the operator trusts both
/// of anyway.
async fn sign_in(
    state: &AppState,
    identity: Identity,
    now: DateTime<Utc>,
) -> Result<String, Error> {
    let login = state.login();
    let db = state.db();
    let first_admin = login
        .config
        .admins
        .iter()
        .any(|admin| admin == identity.name.as_str())
        && db.person_admin_count().await? == 0;
    let user = db
        .login(
            &LoginIdentity {
                issuer: &identity.issuer,
                subject: &identity.subject,
                name: &identity.name,
                display_name: identity.display_name.as_deref(),
                email: identity.email.as_deref(),
                partial: identity.partial,
            },
            now,
            MAX_NAME_ATTEMPTS,
        )
        .await?;
    if first_admin && !user.admin {
        db.set_admin(&user.name, true).await?;
    }
    start_session(state, user.id, SessionSource::Provider(&identity.id_token)).await
}

/// What a session is made from.
pub(super) enum SessionSource<'a> {
    /// The ID token of the provider
    Provider(&'a str),
    AdminToken(AdminTokenId),
}

/// Stores a new session of the user and returns its id for the cookie.
pub(super) async fn start_session(
    state: &AppState,
    user: UserId,
    source: SessionSource<'_>,
) -> Result<String, Error> {
    let now = state.clock().now();
    let id = random_token().map_err(Error::TokenGenerate)?;
    let (id_token, admin_token) = match source {
        SessionSource::Provider(id_token) => (Some(id_token), None),
        SessionSource::AdminToken(token) => (None, Some(token)),
    };
    state
        .db()
        .create_session(&NewSession {
            hash: &SessionHash::of(&id),
            user,
            created_at: now,
            expires_at: now + state.login().session_length(),
            id_token,
            admin_token,
        })
        .await?;
    Ok(id)
}

/// The `Set-Cookie` value of a new session.
pub(super) fn session_cookie(login: &Login, id: &str) -> HeaderValue {
    cookie::set(
        login.session_cookie_name(),
        id,
        login.session_cookie_attributes(),
        login.session_length().num_seconds(),
    )
}

#[derive(Serialize)]
struct LogoutAnswer {
    redirect: Option<String>,
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let login = state.login();
    if !login.same_origin(&headers) {
        warn!("refused a logout from another origin");
        return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
    }
    let Some(id) = cookie::read(&headers, login.session_cookie_name()) else {
        return Json(LogoutAnswer { redirect: None }).into_response();
    };
    let hash = SessionHash::of(id);
    let id_token = match state.db().session(&hash, state.clock().now()).await {
        Ok(found) => found.and_then(|record| record.id_token),
        Err(error) => {
            // The session is deleted below anyway; only the hint for the provider is lost
            warn!(%error, "cannot read the session for the logout");
            None
        }
    };
    if let Err(error) = state.db().delete_session(&hash).await {
        error!(%error, "cannot delete the session");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "the server could not log you out",
        )
            .into_response();
    }
    let redirect = match &login.oidc {
        Some(oidc) => oidc.logout_url(id_token.as_deref()).await.map(String::from),
        None => None,
    };
    let clear = cookie::clear(
        login.session_cookie_name(),
        login.session_cookie_attributes(),
    );
    (
        AppendHeaders([(header::SET_COOKIE, clear)]),
        Json(LogoutAnswer { redirect }),
    )
        .into_response()
}

/// A short page for a browser whose login failed. The text is fixed: nothing of the request
/// goes into it.
fn failure_page(status: StatusCode, text: &str, clear_cookie: Option<HeaderValue>) -> Response {
    let page = Html(format!(
        "<!doctype html><title>Login failed</title><p>{text}</p><p><a href=\"/auth/login\">Try again</a></p>"
    ));
    match clear_cookie {
        Some(clear) => (status, AppendHeaders([(header::SET_COOKIE, clear)]), page).into_response(),
        None => (status, page).into_response(),
    }
}
