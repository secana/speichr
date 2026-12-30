//! The authorization code flow with PKCE, state and nonce, as a confidential client. The provider
//! is discovered at the first login, not at start, so the server starts while the provider is
//! down; a failed discovery is tried again at the next login. The discovery (with the provider's
//! keys) is kept until an ID token fails on its signature, then it is made again.

use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use openidconnect::core::{
    CoreAuthenticationFlow, CoreClient, CoreGenderClaim, CoreIdToken, CoreUserInfoClaims,
};
use openidconnect::{
    AccessToken, AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret, CsrfToken,
    EndSessionUrl, EndpointMaybeSet, EndpointNotSet, EndpointSet, IssuerUrl, LogoutRequest, Nonce,
    OAuth2TokenResponse as _, PkceCodeChallenge, PkceCodeVerifier, PostLogoutRedirectUrl,
    ProviderMetadataWithLogout, RedirectUrl, Scope, StandardClaims, TokenResponse, UserInfoError,
};
use speichr_db::UserName;
use url::Url;

use super::config::Provider;
use super::pending::PendingLogin;
use crate::Error;
use crate::error::with_causes;

/// The callback path, registered at the provider as `<public_url>/auth/callback`.
pub(super) const CALLBACK_PATH: &str = "/auth/callback";
/// Where the provider sends the browser after its logout.
pub(super) const LOGGED_OUT_PATH: &str = "/logged-out";

type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

#[derive(Debug, thiserror::Error)]
pub(super) enum OidcError {
    #[error("discovering the identity provider {issuer} failed: {reason}")]
    Discovery { issuer: String, reason: String },
    #[error("the state of the callback does not belong to the login")]
    State,
    #[error("the identity provider refused the code: {0}")]
    Exchange(String),
    #[error("the identity provider sent no ID token")]
    NoIdToken,
    #[error("the ID token is invalid: {0}")]
    IdToken(String),
    #[error("reading the user from the UserInfo endpoint failed: {0}")]
    UserInfo(String),
}

type Claims = StandardClaims<CoreGenderClaim>;

/// Who logged in, from the verified ID token and the `UserInfo` endpoint.
pub(super) struct Identity {
    pub issuer: String,
    pub subject: String,
    /// The provider's user name, else the verified email, else the subject
    pub name: UserName,
    pub display_name: Option<String>,
    pub email: Option<String>,
    /// The `UserInfo` endpoint failed, so the display name or email may be missing
    pub partial: bool,
    /// For the logout at the provider
    pub id_token: String,
}

struct Discovered {
    client: Client,
    end_session: Option<EndSessionUrl>,
}

pub(super) struct Oidc {
    provider: Provider,
    redirect: RedirectUrl,
    post_logout: PostLogoutRedirectUrl,
    /// Without redirects: a provider must not send the server elsewhere
    http: reqwest::Client,
    /// Dropped when an ID token fails on its signature, so the next use discovers the provider
    /// and its keys again (the provider rotates its keys)
    discovered: Mutex<Option<Arc<Discovered>>>,
}

impl Oidc {
    pub(super) fn new(provider: Provider, public_url: &Url) -> Result<Self, Error> {
        let join = |key: &'static str, path: &str| {
            public_url
                .join(path)
                .map(String::from)
                .map_err(|e| Error::setting(key, public_url, e.to_string()))
        };
        let redirect = join("auth.public_url", CALLBACK_PATH)?;
        let post_logout = join("auth.public_url", LOGGED_OUT_PATH)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(Error::LoginClient)?;
        Ok(Self {
            // The URLs were just built from a parsed URL
            redirect: RedirectUrl::new(redirect)
                .map_err(|e| Error::setting("auth.public_url", public_url, e.to_string()))?,
            post_logout: PostLogoutRedirectUrl::new(post_logout)
                .map_err(|e| Error::setting("auth.public_url", public_url, e.to_string()))?,
            provider,
            http,
            discovered: Mutex::new(None),
        })
    }

    fn cached(&self) -> Option<Arc<Discovered>> {
        // The cache holds an `Arc` that is replaced as a whole, valid even if a holder panicked
        self.discovered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Forgets `stale`, unless a newer discovery replaced it meanwhile.
    fn forget(&self, stale: &Arc<Discovered>) {
        let mut cached = self
            .discovered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cached.as_ref().is_some_and(|c| Arc::ptr_eq(c, stale)) {
            *cached = None;
        }
    }

    async fn discovered(&self) -> Result<Arc<Discovered>, OidcError> {
        if let Some(discovered) = self.cached() {
            return Ok(discovered);
        }
        let discovery_error = |reason: String| OidcError::Discovery {
            issuer: self.provider.issuer.clone(),
            reason,
        };
        let issuer = IssuerUrl::new(self.provider.issuer.clone())
            .map_err(|e| discovery_error(e.to_string()))?;
        let metadata = ProviderMetadataWithLogout::discover_async(issuer, &|request| {
            send(self.http.clone(), request)
        })
        .await
        .map_err(|e| discovery_error(with_causes(&e)))?;
        let end_session = metadata.additional_metadata().end_session_endpoint.clone();
        let client = CoreClient::from_provider_metadata(
            metadata,
            ClientId::new(self.provider.client_id.clone()),
            Some(ClientSecret::new(
                self.provider.client_secret.expose().to_string(),
            )),
        )
        .set_redirect_uri(self.redirect.clone());
        tracing::info!(issuer = %self.provider.issuer, "discovered the identity provider");
        let discovered = Arc::new(Discovered {
            client,
            end_session,
        });
        *self
            .discovered
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&discovered));
        Ok(discovered)
    }

    /// The provider's login page for a login that returns to `next`.
    pub(super) async fn start(&self, next: String) -> Result<(Url, PendingLogin), OidcError> {
        let discovered = self.discovered().await?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = discovered
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scope(Scope::new("profile".to_string()))
            .add_scope(Scope::new("email".to_string()))
            .set_pkce_challenge(challenge)
            .url();
        Ok((
            url,
            PendingLogin {
                state: state.secret().clone(),
                nonce: nonce.secret().clone(),
                verifier: verifier.secret().clone(),
                next,
            },
        ))
    }

    /// Exchanges the code of the callback and verifies the ID token, its expiry against `now`.
    pub(super) async fn finish(
        &self,
        pending: PendingLogin,
        code: String,
        state: &str,
        now: DateTime<Utc>,
    ) -> Result<Identity, OidcError> {
        // Not constant time: the state only binds the callback to this browser, it is no
        // long-lived secret
        if state != pending.state {
            return Err(OidcError::State);
        }
        let mut discovered = self.discovered().await?;
        let response = discovered
            .client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|e| OidcError::Exchange(e.to_string()))?
            .set_pkce_verifier(PkceCodeVerifier::new(pending.verifier))
            .request_async(&|request| send(self.http.clone(), request))
            .await
            .map_err(|e| OidcError::Exchange(with_causes(&e)))?;
        let id_token = response.id_token().ok_or(OidcError::NoIdToken)?;
        let nonce = Nonce::new(pending.nonce);
        let claims = match verified_claims(&discovered.client, id_token, &nonce, now) {
            // The provider may have rotated its keys since the discovery: discover again and
            // check once more, so the user does not have to log in twice
            Err(ClaimsVerificationError::SignatureVerification(_)) => {
                tracing::info!(
                    "the ID token failed on its signature, discovering the identity provider again"
                );
                self.forget(&discovered);
                discovered = self.discovered().await?;
                verified_claims(&discovered.client, id_token, &nonce, now)
            }
            result => result,
        }
        .map_err(|e| OidcError::IdToken(e.to_string()))?;
        let profile = self
            .profile(&discovered.client, &claims, response.access_token())
            .await?;
        Ok(Identity::new(
            self.provider.issuer.clone(),
            &claims,
            &profile,
            id_token,
        ))
    }

    /// The claims of the `UserInfo` endpoint, when the ID token lacks some of the profile and the
    /// provider has the endpoint (some providers put only the subject into the ID token). A
    /// failure ends the login only when the user name is missing: a new user would else keep the
    /// subject as the name.
    async fn profile(
        &self,
        client: &Client,
        claims: &Claims,
        access_token: &AccessToken,
    ) -> Result<Profile, OidcError> {
        let complete = claims.preferred_username().is_some()
            && claims.name().is_some()
            && claims.email().is_some();
        if complete {
            return Ok(Profile::NotNeeded);
        }
        // Checks that the answer is about the subject of the ID token
        let Ok(request) = client.user_info(access_token.clone(), Some(claims.subject().clone()))
        else {
            return Ok(Profile::NotNeeded);
        };
        let answer: Result<CoreUserInfoClaims, _> = request
            .request_async(&|request| send(self.http.clone(), request))
            .await;
        match answer {
            Ok(profile) => Ok(Profile::Read(Box::new(profile.standard_claims().clone()))),
            Err(error) if claims.preferred_username().is_none() => {
                Err(OidcError::UserInfo(user_info_reason(&error)))
            }
            Err(error) => {
                let reason = user_info_reason(&error);
                tracing::warn!(%reason, "cannot read the display name and email of the user");
                Ok(Profile::Failed)
            }
        }
    }

    /// The provider's logout page, which returns to the server. `None` if the provider has none
    /// or cannot be reached.
    pub(super) async fn logout_url(&self, id_token: Option<&str>) -> Option<Url> {
        let discovered = match self.discovered().await {
            Ok(discovered) => discovered,
            Err(error) => {
                tracing::warn!(%error, "cannot send the browser to the logout of the identity provider");
                return None;
            }
        };
        let mut request = LogoutRequest::from(discovered.end_session.clone()?)
            .set_client_id(ClientId::new(self.provider.client_id.clone()))
            .set_post_logout_redirect_uri(self.post_logout.clone());
        let token = id_token.and_then(|token| token.parse::<CoreIdToken>().ok());
        if let Some(token) = &token {
            request = request.set_id_token_hint(token);
        }
        Some(request.http_get_url())
    }
}

/// What the `UserInfo` endpoint added to the ID token.
enum Profile {
    /// The ID token has everything, or the provider has no such endpoint
    NotNeeded,
    Read(Box<Claims>),
    Failed,
}

/// The library's text of a wrong status does not name the status. The body stays out of the log.
fn user_info_reason<E: std::error::Error + 'static>(error: &UserInfoError<E>) -> String {
    match error {
        UserInfoError::Response(status, ..) => format!("the answer has the status {status}"),
        error => with_causes(error),
    }
}

/// Verifies the ID token, its expiry against `now`, and returns its claims about the user.
fn verified_claims(
    client: &Client,
    id_token: &CoreIdToken,
    nonce: &Nonce,
    now: DateTime<Utc>,
) -> Result<Claims, ClaimsVerificationError> {
    let verifier = client.id_token_verifier().set_time_fn(move || now);
    let claims = id_token.claims(&verifier, nonce)?;
    Ok(Claims::new(claims.subject().clone())
        .set_preferred_username(claims.preferred_username().cloned())
        .set_name(claims.name().cloned())
        .set_email(claims.email().cloned())
        .set_email_verified(claims.email_verified()))
}

impl Identity {
    /// Each value comes from the ID token, else from the `UserInfo` endpoint.
    fn new(issuer: String, claims: &Claims, profile: &Profile, id_token: &CoreIdToken) -> Self {
        let from_endpoint = match profile {
            Profile::Read(claims) => Some(claims.as_ref()),
            Profile::NotNeeded | Profile::Failed => None,
        };
        let sources = || std::iter::once(claims).chain(from_endpoint);
        let subject = claims.subject().as_str().to_string();
        // The email and whether it is verified belong together
        let (email, email_verified) = sources()
            .find_map(|source| Some((source.email()?.as_str(), source.email_verified())))
            .unzip();
        let name = login_name(
            sources()
                .find_map(Claims::preferred_username)
                .map(|name| name.as_str()),
            email,
            email_verified.flatten(),
            &subject,
        );
        Self {
            issuer,
            subject,
            name,
            display_name: sources()
                .find_map(|source| source.name()?.get(None))
                .map(|name| name.as_str().to_string()),
            email: email.map(str::to_string),
            partial: matches!(profile, Profile::Failed),
            id_token: id_token.to_string(),
        }
    }
}

/// The name of a person: the provider's user name, else the email if the provider verified it
/// (anyone may type in an unverified one), else the subject. A candidate that is no valid name
/// (too long, control characters) is skipped; a subject that is none is cut to fit, so a login
/// never fails on the name.
fn login_name(
    preferred: Option<&str>,
    email: Option<&str>,
    email_verified: Option<bool>,
    subject: &str,
) -> UserName {
    let verified_email = email.filter(|_| email_verified == Some(true));
    [preferred, verified_email, Some(subject)]
        .into_iter()
        .flatten()
        .find_map(|candidate| candidate.parse().ok())
        .unwrap_or_else(|| UserName::sanitized(subject))
}

#[derive(Debug, thiserror::Error)]
#[error("the request to the identity provider failed")]
struct HttpError(#[source] reqwest::Error);

/// Sends a request of the OIDC library with the server's reqwest.
async fn send(
    http: reqwest::Client,
    request: openidconnect::HttpRequest,
) -> Result<openidconnect::HttpResponse, HttpError> {
    let (parts, body) = request.into_parts();
    let response = http
        .request(parts.method, parts.uri.to_string())
        .headers(parts.headers)
        .body(body)
        .send()
        .await
        .map_err(HttpError)?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.bytes().await.map_err(HttpError)?.to_vec();
    let mut built = openidconnect::HttpResponse::new(body);
    *built.status_mut() = status;
    *built.headers_mut() = headers;
    Ok(built)
}
