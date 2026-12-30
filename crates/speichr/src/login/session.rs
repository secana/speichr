//! Who a request of the UI is: the session of its cookie, or the development user.

use std::fmt;

use axum::Json;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use speichr_api::ui::ErrorBody;
use speichr_db::{AdminTokenId, AdminTokenOwner, SessionHash, User, UserId};
use tracing::{error, warn};
use url::Url;

use super::cookie;
use crate::auth::bearer_value;
use crate::{AdminToken, AppState};

/// The shown name of the development user.
const DEV_DISPLAY_NAME: &str = "Development user";

/// A logged-in user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// None for the development user, who is not stored
    pub id: Option<UserId>,
    pub name: String,
    pub display_name: Option<String>,
    pub admin: bool,
    /// The admin token that the request or its session came with
    pub token: Option<AdminTokenId>,
}

impl Account {
    fn of(user: User, token: Option<AdminTokenId>) -> Self {
        Self {
            id: Some(user.id),
            name: user.name.to_string(),
            display_name: user.display_name,
            admin: user.admin,
            token,
        }
    }
}

/// Why a request has no [`Account`] that may go on.
#[derive(Debug)]
pub(crate) enum Rejection {
    /// No session, or an expired one
    Unauthorized,
    /// Logged in, but not an admin
    Forbidden,
    /// A change that does not come from the origin of the UI
    ForeignOrigin,
    /// A login with something that is not a valid admin token
    InvalidToken,
    /// A login with an admin token whose body is malformed
    MalformedTokenLogin,
    /// A login with an admin token while there is an identity provider
    ProviderLogin,
    Internal,
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        let (status, text) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "login required"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "this needs an admin"),
            Self::ForeignOrigin => (
                StatusCode::FORBIDDEN,
                "this request does not come from the origin of the UI",
            ),
            Self::InvalidToken => (
                StatusCode::UNAUTHORIZED,
                "this is not a valid admin token of an admin",
            ),
            Self::MalformedTokenLogin => (
                StatusCode::BAD_REQUEST,
                "expected a JSON body with the field token",
            ),
            Self::ProviderLogin => (
                StatusCode::FORBIDDEN,
                "this server logs in with its identity provider",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server could not check the login",
            ),
        };
        let error = text.to_string();
        (status, Json(ErrorBody { error })).into_response()
    }
}

/// The owner of the admin token in the `Authorization: Bearer` header, `None`
/// without such a header. A bearer header decides alone: a token that is malformed, unknown,
/// revoked or of an owner who is no admin (any more) is `Unauthorized`; a device token is
/// malformed here. It needs no configured login.
async fn token_account(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<Account>, Rejection> {
    let Some(presented) = bearer_value(headers) else {
        return Ok(None);
    };
    let owner = token_owner(state, presented).await?;
    Ok(Some(Account::of(owner.user, Some(owner.token))))
}

/// The admin that owns the presented token; a token that is malformed, unknown, revoked or of an
/// owner who is no admin (any more) is `Unauthorized`. Records the use of the token.
pub(super) async fn token_owner(
    state: &AppState,
    presented: &str,
) -> Result<AdminTokenOwner, Rejection> {
    let token = AdminToken::parse(presented).map_err(|_| Rejection::Unauthorized)?;
    let owner = state
        .db()
        .find_admin_by_token(&token.hash())
        .await
        .map_err(|error| {
            error!(%error, "cannot look up the admin token");
            Rejection::Internal
        })?
        .ok_or(Rejection::Unauthorized)?;
    record_use(state, owner.token).await;
    Ok(owner)
}

/// Writes the use of the token unless it wrote within the last minute. A failed write is
/// logged and does not fail the request.
async fn record_use(state: &AppState, token: AdminTokenId) {
    let now = state.clock().now();
    if state.admin_last_uses().is_due(token, now)
        && let Err(error) = state.db().touch_admin_token(token, now).await
    {
        warn!(%error, %token, "cannot record the use of the admin token");
    }
}

/// The account of the request: the admin token, else its session, else `auth.dev_user` as an
/// admin that is not stored.
pub(crate) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Account, Rejection> {
    if let Some(account) = token_account(state, headers).await? {
        return Ok(account);
    }
    let login = state.login();
    if let Some(id) = cookie::read(headers, login.session_cookie_name()) {
        let found = state
            .db()
            .session(&SessionHash::of(id), state.clock().now())
            .await
            .map_err(|error| {
                error!(%error, "cannot look up the session");
                Rejection::Internal
            })?;
        // Only the kind of login that the settings offer counts: a session of a provider ends
        // when the provider is switched off, one of an admin token when there is a provider
        if let Some(record) = found
            && record.admin_token.is_some() == login.offers_token_login()
        {
            return Ok(Account::of(record.user, record.admin_token));
        }
    }
    if let Some(name) = login
        .config
        .dev_user
        .as_ref()
        .filter(|_| dev_host_allowed(headers))
    {
        return Ok(Account {
            id: None,
            name: name.clone(),
            display_name: Some(DEV_DISPLAY_NAME.to_string()),
            admin: true,
            token: None,
        });
    }
    Err(Rejection::Unauthorized)
}

/// Whether the development user may answer a request: its `Host` is a loopback name or address,
/// else a page of another site could reach the server by rebinding its DNS name to 127.0.0.1.
/// A request without `Host` is not from a browser.
fn dev_host_allowed(headers: &HeaderMap) -> bool {
    headers.get(header::HOST).is_none_or(|host| {
        host.to_str()
            .ok()
            .and_then(|host| Url::parse(&format!("http://{host}/")).ok())
            .is_some_and(|url| super::config::is_loopback(&url))
    })
}

/// Any logged-in user, also one without admin rights.
pub(crate) struct LoggedIn(pub Account);

impl FromRequestParts<AppState> for LoggedIn {
    type Rejection = Rejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        authenticate(state, &parts.headers).await.map(Self)
    }
}

/// Who made a request that needs an admin. This is the one place that decides it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AdminCaller {
    /// An admin with a session cookie
    Session(Account),
    /// An admin token, which acts as its owner
    Token(Account),
}

impl AdminCaller {
    /// The user whose own data the request manages, if the caller has a stored account.
    pub(crate) fn user_id(&self) -> Option<UserId> {
        match self {
            Self::Session(account) | Self::Token(account) => account.id,
        }
    }

    /// Whether an admin token stands behind the request, directly or by the login of its session.
    /// Such a caller creates no admin tokens, so a stolen token cannot make successors.
    pub(crate) fn is_by_token(&self) -> bool {
        match self {
            Self::Session(account) | Self::Token(account) => account.token.is_some(),
        }
    }
}

/// The name for the log of an admin action: the user, and the token when one was used.
impl fmt::Display for AdminCaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (account, kind) = match self {
            Self::Session(account) => (account, "session of token"),
            Self::Token(account) => (account, "token"),
        };
        match account.token {
            Some(token) => write!(f, "{} ({kind} {token})", account.name),
            None => f.write_str(&account.name),
        }
    }
}

/// The admin that sent the request, or why there is none. An admin token decides alone when the
/// request has a bearer header; the token owner is an admin by the lookup.
pub(crate) async fn admin_caller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<AdminCaller, Rejection> {
    if let Some(account) = token_account(state, headers).await? {
        return Ok(AdminCaller::Token(account));
    }
    let account = authenticate(state, headers).await?;
    if account.admin {
        Ok(AdminCaller::Session(account))
    } else {
        Err(Rejection::Forbidden)
    }
}

/// Lets only admins through. It is a layer of the routes of the UI API, so a new route there
/// is guarded without its handler asking.
pub(crate) async fn require_admin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match admin_caller(&state, request.headers()).await {
        Ok(_) => next.run(request).await,
        Err(rejection) => rejection.into_response(),
    }
}

/// [`require_admin`] for the admin API: a caller with a session must also come from the origin
/// of the UI when the request changes something (not on `GET` or `HEAD`), so that another site
/// cannot ride on the cookie; a token caller needs no origin. The [`AdminCaller`] goes into the
/// extensions of the request, for the log of the action and for the routes of the caller's own
/// data.
pub(crate) async fn require_admin_change(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = match admin_caller(&state, request.headers()).await {
        Ok(caller) => caller,
        Err(rejection) => return rejection.into_response(),
    };
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    match &caller {
        AdminCaller::Session(_) if !safe && !state.login().same_origin(request.headers()) => {
            return Rejection::ForeignOrigin.into_response();
        }
        AdminCaller::Session(_) | AdminCaller::Token(_) => {}
    }
    request.extensions_mut().insert(caller);
    next.run(request).await
}
