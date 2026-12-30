//! A fake OIDC provider for the tests of the login: an HTTP server on a free port with the
//! discovery document, the keys, an authorize endpoint that sends the browser straight back, a
//! token endpoint that checks the code, the PKCE verifier and the client secret, and an end
//! session endpoint. It signs ID tokens with a fixed test key (and, after a rotation, a second
//! one) and can sign wrong ones.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Form;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeZone, Utc};
use openidconnect::core::{
    CoreIdToken, CoreIdTokenClaims, CoreIdTokenFields, CoreJsonWebKeySet, CoreJwsSigningAlgorithm,
    CoreRsaPrivateSigningKey, CoreTokenResponse, CoreTokenType,
};
use openidconnect::{
    AccessToken, Audience, EmptyAdditionalClaims, EmptyExtraTokenFields, EndUserEmail, EndUserName,
    EndUserUsername, IssuerUrl, JsonWebKeyId, LocalizedClaim, Nonce, PrivateSigningKey,
    StandardClaims, SubjectIdentifier,
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// The test key, a 2048 bit RSA key that signs nothing but the ID tokens of this fake.
const TEST_KEY: &str = include_str!("fake_oidc.pem");
/// The key after a rotation, see [`FakeOidc::rotate_key`].
const ROTATED_KEY: &str = include_str!("fake_oidc_rotated.pem");
const KEY_ID: &str = "fake-oidc-1";
const ROTATED_KEY_ID: &str = "fake-oidc-2";
const CLIENT_ID: &str = "speichr-test";
const CLIENT_SECRET: &str = "speichr-test-secret";
const ACCESS_TOKEN: &str = "fake-access-token";

/// Who logs in at the fake.
#[derive(Debug, Clone)]
pub struct OidcUser {
    pub subject: String,
    pub preferred_username: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: Option<bool>,
}

impl OidcUser {
    /// A user with a subject and a user name.
    pub fn new(subject: &str, preferred_username: &str) -> Self {
        Self {
            subject: subject.to_string(),
            preferred_username: Some(preferred_username.to_string()),
            name: None,
            email: None,
            email_verified: None,
        }
    }

    /// A user with a subject and no user name.
    pub fn without_name(subject: &str) -> Self {
        Self {
            preferred_username: None,
            ..Self::new(subject, "")
        }
    }

    #[must_use]
    pub fn email(mut self, email: &str, verified: bool) -> Self {
        self.email = Some(email.to_string());
        self.email_verified = Some(verified);
        self
    }

    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }
}

/// What is wrong with the ID token of the next logins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenFault {
    None,
    /// The nonce is not the one of the authorize request
    WrongNonce,
    /// The token expired long ago
    Expired,
    /// The token is for another client
    WrongAudience,
}

/// Where the provider puts the name and the email of the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileClaims {
    /// In the ID token
    IdToken,
    /// Only at the `UserInfo` endpoint, as Authelia does by default
    UserInfo,
    /// Only at the `UserInfo` endpoint, which answers `500`
    BrokenUserInfo,
    /// The user name in the ID token, the rest at the `UserInfo` endpoint, which answers `500`
    NameAndBrokenUserInfo,
    /// Only at the `UserInfo` endpoint, which answers for another user
    ForeignUserInfo,
}

struct Authorization {
    nonce: String,
    code_challenge: String,
}

struct Shared {
    /// What the provider calls itself in its tokens and its discovery document
    issuer: String,
    /// The issuer with a trailing slash, the start of the endpoint URLs
    base: String,
    rotated: AtomicBool,
    discovery_fails: AtomicBool,
    user: Mutex<OidcUser>,
    fault: Mutex<TokenFault>,
    profile: Mutex<ProfileClaims>,
    /// Code to the authorize request, until the token endpoint takes it
    codes: Mutex<HashMap<String, Authorization>>,
    next_code: Mutex<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The guarded values are plain data, valid even if a holder panicked
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The fake provider of one test. It stops when dropped.
pub struct FakeOidc {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl FakeOidc {
    /// An issuer with a trailing slash, as Authentik has it.
    pub async fn start() -> Self {
        Self::start_with(true).await
    }

    /// An issuer without a path, `http://127.0.0.1:<port>`.
    pub async fn start_without_trailing_slash() -> Self {
        Self::start_with(false).await
    }

    async fn start_with(trailing_slash: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot listen on a port of 127.0.0.1");
        let address = listener
            .local_addr()
            .expect("a bound listener has an address");
        let shared = Arc::new(Shared {
            issuer: if trailing_slash {
                format!("http://{address}/")
            } else {
                format!("http://{address}")
            },
            base: format!("http://{address}/"),
            rotated: AtomicBool::new(false),
            discovery_fails: AtomicBool::new(false),
            user: Mutex::new(OidcUser::new("subject-1", "alice")),
            fault: Mutex::new(TokenFault::None),
            profile: Mutex::new(ProfileClaims::IdToken),
            codes: Mutex::default(),
            next_code: Mutex::new(0),
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/userinfo", get(user_info))
            .route("/logout", get(|| async { StatusCode::OK }))
            .with_state(Arc::clone(&shared));
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("the fake OIDC provider stopped with an error");
        });
        Self { shared, task }
    }

    /// `http://127.0.0.1:<port>/` (without the slash for [`Self::start_without_trailing_slash`])
    pub fn issuer(&self) -> String {
        self.shared.issuer.clone()
    }

    pub const fn client_id(&self) -> &'static str {
        CLIENT_ID
    }

    pub const fn client_secret(&self) -> &'static str {
        CLIENT_SECRET
    }

    /// The URL of the end session endpoint, without its query.
    pub fn end_session_url(&self) -> String {
        format!("{}logout", self.shared.base)
    }

    /// The user of the next logins.
    pub fn set_user(&self, user: OidcUser) {
        *lock(&self.shared.user) = user;
    }

    /// Signs with another key from now on and publishes only that one, as a provider does after
    /// a key rotation. A client that kept the old keys cannot verify the tokens.
    pub fn rotate_key(&self) {
        self.shared.rotated.store(true, Ordering::SeqCst);
    }

    /// Answers the discovery with `500`, or normally again.
    pub fn set_discovery_fails(&self, fails: bool) {
        self.shared.discovery_fails.store(fails, Ordering::SeqCst);
    }

    /// Makes the ID tokens of the next logins wrong, or right again.
    pub fn set_fault(&self, fault: TokenFault) {
        *lock(&self.shared.fault) = fault;
    }

    /// Where the next logins find the name and the email.
    pub fn set_profile_claims(&self, profile: ProfileClaims) {
        *lock(&self.shared.profile) = profile;
    }
}

impl Drop for FakeOidc {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn discovery(State(shared): State<Arc<Shared>>) -> Response {
    if shared.discovery_fails.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let base = &shared.base;
    axum::Json(json!({
        "issuer": shared.issuer,
        "authorization_endpoint": format!("{base}authorize"),
        "token_endpoint": format!("{base}token"),
        "userinfo_endpoint": format!("{base}userinfo"),
        "jwks_uri": format!("{base}jwks"),
        "end_session_endpoint": format!("{base}logout"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    }))
    .into_response()
}

fn signing_key(shared: &Shared) -> CoreRsaPrivateSigningKey {
    let (pem, id) = if shared.rotated.load(Ordering::SeqCst) {
        (ROTATED_KEY, ROTATED_KEY_ID)
    } else {
        (TEST_KEY, KEY_ID)
    };
    CoreRsaPrivateSigningKey::from_pem(pem, Some(JsonWebKeyId::new(id.to_string())))
        .expect("the test keys are PKCS#1 RSA keys")
}

async fn jwks(State(shared): State<Arc<Shared>>) -> impl IntoResponse {
    axum::Json(CoreJsonWebKeySet::new(vec![
        signing_key(&shared).as_verification_key(),
    ]))
}

#[derive(Deserialize)]
struct AuthorizeParams {
    redirect_uri: String,
    state: String,
    nonce: String,
    code_challenge: String,
    code_challenge_method: String,
    client_id: String,
}

/// The browser arrives with the login request and goes straight back with a code, as after a
/// login at the provider.
async fn authorize(
    State(shared): State<Arc<Shared>>,
    Query(params): Query<AuthorizeParams>,
) -> Response {
    if params.client_id != CLIENT_ID || params.code_challenge_method != "S256" {
        return (StatusCode::BAD_REQUEST, "unexpected authorize request").into_response();
    }
    let code = {
        let mut next = lock(&shared.next_code);
        *next += 1;
        format!("code-{next}")
    };
    lock(&shared.codes).insert(
        code.clone(),
        Authorization {
            nonce: params.nonce,
            code_challenge: params.code_challenge,
        },
    );
    let Ok(mut back) = url::Url::parse(&params.redirect_uri) else {
        return (StatusCode::BAD_REQUEST, "invalid redirect_uri").into_response();
    };
    back.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &params.state);
    Redirect::to(back.as_str()).into_response()
}

#[derive(Deserialize)]
struct TokenParams {
    code: String,
    code_verifier: String,
    client_secret: Option<String>,
}

/// The secret of the basic authentication of the client, if it sent one.
fn basic_secret(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let decoded = STANDARD.decode(value.strip_prefix("Basic ")?).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (_, secret) = text.split_once(':')?;
    Some(secret.to_string())
}

async fn token(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Form(params): Form<TokenParams>,
) -> Response {
    let secret = params.client_secret.or_else(|| basic_secret(&headers));
    if secret.as_deref() != Some(CLIENT_SECRET) {
        return (StatusCode::UNAUTHORIZED, "wrong client secret").into_response();
    }
    let Some(authorization) = lock(&shared.codes).remove(&params.code) else {
        return invalid_grant("unknown or used code");
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(params.code_verifier.as_bytes()));
    if challenge != authorization.code_challenge {
        return invalid_grant("the PKCE verifier does not match");
    }
    let id_token = id_token(&shared, &authorization.nonce);
    let response = CoreTokenResponse::new(
        AccessToken::new(ACCESS_TOKEN.to_string()),
        CoreTokenType::Bearer,
        CoreIdTokenFields::new(Some(id_token), EmptyExtraTokenFields {}),
    );
    axum::Json(response).into_response()
}

fn invalid_grant(description: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({"error": "invalid_grant", "error_description": description})),
    )
        .into_response()
}

async fn user_info(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let expected = format!("Bearer {ACCESS_TOKEN}");
    if headers
        .get(header::AUTHORIZATION)
        .is_none_or(|value| value != &expected)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let user = lock(&shared.user).clone();
    let subject = match *lock(&shared.profile) {
        ProfileClaims::BrokenUserInfo | ProfileClaims::NameAndBrokenUserInfo => {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        ProfileClaims::ForeignUserInfo => "someone-else".to_string(),
        ProfileClaims::IdToken | ProfileClaims::UserInfo => user.subject,
    };
    axum::Json(json!({
        "sub": subject,
        "preferred_username": user.preferred_username,
        "name": user.name,
        "email": user.email,
        "email_verified": user.email_verified,
    }))
    .into_response()
}

fn id_token(shared: &Shared, nonce: &str) -> CoreIdToken {
    let fault = *lock(&shared.fault);
    let mut user = lock(&shared.user).clone();
    let profile = *lock(&shared.profile);
    if profile != ProfileClaims::IdToken {
        let name = user.preferred_username.take();
        user = OidcUser::without_name(&user.subject);
        if profile == ProfileClaims::NameAndBrokenUserInfo {
            user.preferred_username = name;
        }
    }
    let long_ago = utc(2020, 1, 1);
    let far_ahead = utc(2100, 1, 1);
    let expiration = if fault == TokenFault::Expired {
        utc(2020, 1, 2)
    } else {
        far_ahead
    };
    let audience = if fault == TokenFault::WrongAudience {
        "another-client"
    } else {
        CLIENT_ID
    };
    let nonce = if fault == TokenFault::WrongNonce {
        "wrong-nonce"
    } else {
        nonce
    };
    let mut standard = StandardClaims::new(SubjectIdentifier::new(user.subject))
        .set_preferred_username(user.preferred_username.map(EndUserUsername::new))
        .set_email(user.email.map(EndUserEmail::new))
        .set_email_verified(user.email_verified);
    if let Some(name) = user.name {
        let mut localized = LocalizedClaim::new();
        localized.insert(None, EndUserName::new(name));
        standard = standard.set_name(Some(localized));
    }
    let claims = CoreIdTokenClaims::new(
        IssuerUrl::new(shared.issuer.clone()).expect("the issuer is a URL"),
        vec![Audience::new(audience.to_string())],
        expiration,
        long_ago,
        standard,
        EmptyAdditionalClaims {},
    )
    .set_nonce(Some(Nonce::new(nonce.to_string())));
    CoreIdToken::new(
        claims,
        &signing_key(shared),
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
        None,
        None,
    )
    .expect("the fake signs an ID token")
}

fn utc(year: i32, month: u32, day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, 0, 0, 0)
        .single()
        .expect("a valid date")
}
