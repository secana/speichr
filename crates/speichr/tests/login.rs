//! The login of the web UI: OIDC against a fake provider, sessions, the admin guard of the UI
//! API and the logout. Time is the manual clock of the server; the fake's tokens are valid for
//! any clock between 2020 and 2100.

mod common;

use axum::http::{Method, StatusCode};
use chrono::{TimeDelta, TimeZone, Utc};
use common::{Answer, request};
use serde_json::{Value, json};
use speichr::AdminToken;
use speichr::login;
use speichr::testing::{
    FakeOidc, OidcUser, ProfileClaims, TestServer, TestServerBuilder, TokenFault,
};
use speichr_api::ui;
use speichr_db::{NewSession, SessionHash};
use url::Url;

const ADMIN_NAME: &str = "alice";

async fn server_with(fake: &FakeOidc) -> TestServer {
    TestServer::builder().oidc(fake).start().await
}

async fn server_for(builder: TestServerBuilder, fake: &FakeOidc) -> TestServer {
    builder.oidc(fake).start().await
}

/// The `name=value` of the cookie that the answer sets, if it sets one.
fn set_cookie(answer: &Answer, name: &str) -> Option<String> {
    set_cookie_line(answer, name).map(|line| {
        line.split(';')
            .next()
            .expect("split yields one item")
            .to_string()
    })
}

/// The whole `Set-Cookie` line of the cookie.
fn set_cookie_line(answer: &Answer, name: &str) -> Option<String> {
    answer
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|line| line.starts_with(&format!("{name}=")))
        .map(str::to_string)
}

fn location(answer: &Answer) -> Url {
    Url::parse(answer.header("location").expect("a Location header")).expect("an absolute URL")
}

fn get_with(server: &TestServer, uri: &str, cookie: Option<&str>) -> impl Future<Output = Answer> {
    let headers: Vec<(&str, &str)> = cookie
        .map(|cookie| ("cookie", cookie))
        .into_iter()
        .collect();
    let router = server.router();
    let uri = uri.to_string();
    async move { common::send(router, Method::GET, &uri, &headers).await }
}

fn json_body(answer: &Answer) -> Value {
    serde_json::from_slice(&answer.body).expect("a JSON body")
}

/// `GET /auth/login`: the answer, with the login cookie in it.
async fn start_login(server: &TestServer, next: Option<&str>) -> Answer {
    let mut url = Url::parse("http://server/auth/login").expect("a URL");
    if let Some(next) = next {
        url.query_pairs_mut().append_pair("next", next);
    }
    let uri = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    get_with(server, &uri, None).await
}

/// What the browser does at the provider: opens the authorize URL and returns the URL it is
/// sent back to.
async fn approve_at_provider(authorize: &Url) -> Url {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a client");
    let response = client
        .get(authorize.clone())
        .send()
        .await
        .expect("the fake answers");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let back = response
        .headers()
        .get("location")
        .expect("a Location header")
        .to_str()
        .expect("ASCII");
    Url::parse(back).expect("an absolute URL")
}

async fn call_back(server: &TestServer, back: &Url, login_cookie: Option<&str>) -> Answer {
    let uri = format!("{}?{}", back.path(), back.query().unwrap_or_default());
    get_with(server, &uri, login_cookie).await
}

struct Login {
    callback: Answer,
    session_cookie: Option<String>,
}

/// A complete login at the fake, as `next` leads to the callback.
async fn log_in(server: &TestServer, next: Option<&str>) -> Login {
    let started = start_login(server, next).await;
    assert_eq!(started.status, StatusCode::SEE_OTHER, "{}", started.text());
    let login_cookie = set_cookie(&started, "speichr_login").expect("a login cookie");
    let back = approve_at_provider(&location(&started)).await;
    let callback = call_back(server, &back, Some(&login_cookie)).await;
    let session_cookie = set_cookie(&callback, "speichr_session");
    Login {
        callback,
        session_cookie,
    }
}

async fn me(server: &TestServer, cookie: &str) -> Value {
    let answer = get_with(server, ui::ME, Some(cookie)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    json_body(&answer)
}

#[tokio::test]
async fn a_user_logs_in_at_the_provider_and_gets_a_session_for_the_ui() {
    let fake = FakeOidc::start().await;
    fake.set_user(OidcUser::new("subject-1", ADMIN_NAME).named("Alice Example"));
    let server = TestServer::builder()
        .oidc(&fake)
        .admins(&[ADMIN_NAME])
        .start()
        .await;

    let started = start_login(&server, Some("/paths?q=hello")).await;

    assert_eq!(started.status, StatusCode::SEE_OTHER);
    let authorize = location(&started);
    assert!(
        authorize
            .as_str()
            .starts_with(&format!("{}authorize", fake.issuer()))
    );
    let query: std::collections::HashMap<_, _> = authorize.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], fake.client_id());
    assert_eq!(query["response_type"], "code");
    assert_eq!(
        query["redirect_uri"],
        format!("{}/auth/callback", server.url())
    );
    assert_eq!(query["code_challenge_method"], "S256");
    for key in ["state", "nonce", "code_challenge"] {
        assert!(!query[key].is_empty(), "{key} is empty");
    }
    let login_line = set_cookie_line(&started, "speichr_login").expect("a login cookie");
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/auth/", "Max-Age=600"] {
        assert!(
            login_line.contains(attribute),
            "{attribute} not in {login_line}"
        );
    }

    let login_cookie = set_cookie(&started, "speichr_login").expect("a login cookie");
    let back = approve_at_provider(&authorize).await;
    let callback = call_back(&server, &back, Some(&login_cookie)).await;

    assert_eq!(
        callback.status,
        StatusCode::SEE_OTHER,
        "{}",
        callback.text()
    );
    assert_eq!(callback.header("location"), Some("/paths?q=hello"));
    let session_line = set_cookie_line(&callback, "speichr_session").expect("a session cookie");
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=86400"] {
        assert!(
            session_line.contains(attribute),
            "{attribute} not in {session_line}"
        );
    }
    assert!(
        set_cookie_line(&callback, "speichr_login").is_some_and(|line| line.contains("Max-Age=0")),
        "the login cookie is not cleared"
    );
    let session = set_cookie(&callback, "speichr_session").expect("a session cookie");
    assert_eq!(
        me(&server, &session).await,
        json!({"name": ADMIN_NAME, "display_name": "Alice Example", "admin": true, "has_account": true, "by_token": false})
    );
    let overview = get_with(&server, ui::OVERVIEW, Some(&session)).await;
    assert_eq!(overview.status, StatusCode::OK);
}

#[tokio::test]
async fn a_callback_that_does_not_belong_to_a_login_in_this_browser_is_refused() {
    #[derive(Debug, Clone, Copy)]
    enum Case {
        NoLoginCookie,
        WrongState,
        LoginTooOld,
        ProviderError,
        Replayed,
    }
    let cases = [
        Case::NoLoginCookie,
        Case::WrongState,
        Case::LoginTooOld,
        Case::ProviderError,
        Case::Replayed,
    ];
    let fake = FakeOidc::start().await;

    for case in cases {
        let server = server_with(&fake).await;
        let started = start_login(&server, None).await;
        let login_cookie = set_cookie(&started, "speichr_login").expect("a login cookie");
        let mut back = approve_at_provider(&location(&started)).await;

        let answer = match case {
            Case::NoLoginCookie => call_back(&server, &back, None).await,
            Case::WrongState => {
                let code = back
                    .query_pairs()
                    .find(|(key, _)| key == "code")
                    .expect("a code")
                    .1
                    .into_owned();
                back.set_query(Some(&format!("code={code}&state=forged")));
                call_back(&server, &back, Some(&login_cookie)).await
            }
            Case::LoginTooOld => {
                server.advance_clock(TimeDelta::minutes(11));
                call_back(&server, &back, Some(&login_cookie)).await
            }
            Case::ProviderError => {
                back.set_query(Some("error=access_denied&state=x"));
                call_back(&server, &back, Some(&login_cookie)).await
            }
            Case::Replayed => {
                let first = call_back(&server, &back, Some(&login_cookie)).await;
                assert_eq!(first.status, StatusCode::SEE_OTHER, "{case:?}");
                call_back(&server, &back, Some(&login_cookie)).await
            }
        };

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{case:?}");
        assert!(
            answer.text().contains("/auth/login"),
            "{case:?}: no link to try again"
        );
        assert!(
            set_cookie(&answer, "speichr_session").is_none(),
            "{case:?}: a session was started"
        );
    }
}

#[tokio::test]
async fn an_id_token_that_does_not_fit_the_login_is_refused() {
    let late = Utc
        .with_ymd_and_hms(2101, 1, 1, 0, 0, 0)
        .single()
        .expect("a date");
    let cases = [
        ("wrong nonce", TokenFault::WrongNonce, None),
        ("expired", TokenFault::Expired, None),
        ("for another client", TokenFault::WrongAudience, None),
        // The token of the fake is valid until 2100: only the clock of the server says no
        (
            "expired by the clock of the server",
            TokenFault::None,
            Some(late),
        ),
    ];
    let fake = FakeOidc::start().await;

    for (name, fault, clock) in cases {
        let mut builder = TestServer::builder();
        if let Some(at) = clock {
            builder = builder.clock_at(at);
        }
        let server = server_for(builder, &fake).await;
        fake.set_fault(fault);

        let login = log_in(&server, None).await;

        assert_eq!(login.callback.status, StatusCode::BAD_GATEWAY, "{name}");
        assert!(
            login.session_cookie.is_none(),
            "{name}: a session was started"
        );
    }
}

#[tokio::test]
async fn the_login_goes_back_only_to_a_path_of_the_server() {
    let cases = [
        (Some("/paths/abc?x=1"), "/paths/abc?x=1"),
        (None, "/"),
        (Some("https://evil.example/"), "/"),
        (Some("//evil.example"), "/"),
        (Some("/\\evil.example"), "/"),
        (Some("paths"), "/"),
        (Some("/ä"), "/"),
    ];
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;

    for (next, expected) in cases {
        let login = log_in(&server, next).await;

        assert_eq!(
            login.callback.header("location"),
            Some(expected),
            "{next:?}"
        );
    }
}

#[tokio::test]
async fn the_first_login_of_a_listed_name_makes_an_admin_and_later_ones_do_not() {
    let fake = FakeOidc::start().await;
    let server = TestServer::builder()
        .oidc(&fake)
        .admins(&["alice", "bob"])
        .start()
        .await;
    // A service user is an admin too, but it does not count as an admin who is a person
    server.admin_token("ci").await;
    let admin_of = async |subject: &str, name: &str| {
        fake.set_user(OidcUser::new(subject, name));
        let login = log_in(&server, None).await;
        let cookie = login.session_cookie.expect("a session");
        me(&server, &cookie).await["admin"].clone()
    };

    assert_eq!(
        admin_of("s-carol", "carol").await,
        json!(false),
        "not listed"
    );
    assert_eq!(
        admin_of("s-alice", "alice").await,
        json!(true),
        "listed, no person is admin yet"
    );
    assert_eq!(
        admin_of("s-bob", "bob").await,
        json!(false),
        "listed, but there is an admin"
    );
    assert_eq!(
        admin_of("s-alice", "alice").await,
        json!(true),
        "stays admin"
    );
}

#[tokio::test]
async fn the_ui_api_needs_the_session_of_an_admin() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;
    let admin = server.admin_session("admin").await;
    let user = server.user_session("user").await;
    let guarded = [
        ui::OVERVIEW,
        ui::DEVICES,
        ui::PATHS,
        "/api/v1/ui/paths/0000000000000000000000000000000a",
    ];

    for uri in guarded {
        let anonymous = get_with(&server, uri, None).await;
        assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(json_body(&anonymous)["error"].is_string(), "{uri}");
        let forbidden = get_with(&server, uri, Some(&user)).await;
        assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{uri}");
        assert!(json_body(&forbidden)["error"].is_string(), "{uri}");
        let allowed = get_with(&server, uri, Some(&admin)).await;
        assert_ne!(allowed.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_ne!(allowed.status, StatusCode::FORBIDDEN, "{uri}");
    }

    assert_eq!(
        get_with(&server, ui::ME, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        me(&server, &user).await,
        json!({"name": "user", "display_name": null, "admin": false, "has_account": true, "by_token": false})
    );
    assert_eq!(me(&server, &admin).await["admin"], json!(true));
}

#[tokio::test]
async fn a_session_ends_after_the_configured_hours() {
    let fake = FakeOidc::start().await;
    let server = server_for(TestServer::builder().session_hours(2), &fake).await;
    let cookie = server.admin_session("admin").await;

    server.advance_clock(TimeDelta::minutes(119));
    assert_eq!(
        get_with(&server, ui::OVERVIEW, Some(&cookie)).await.status,
        StatusCode::OK
    );
    server.advance_clock(TimeDelta::minutes(1));

    let expired = get_with(&server, ui::OVERVIEW, Some(&cookie)).await;
    assert_eq!(expired.status, StatusCode::UNAUTHORIZED);
}

type Headers = &'static [(&'static str, &'static str)];

const SAME_ORIGIN: (&str, &str) = ("sec-fetch-site", "same-origin");

/// Logs in with an admin token, as the login page of a server without a provider does.
async fn token_login(server: &TestServer, headers: &[(&str, &str)], token: &str) -> Answer {
    let body = json!({ "token": token }).to_string();
    let json = Some("application/json");
    common::post_raw(server, "/auth/token", headers, json, &body).await
}

/// The session cookie of a login with `token`.
async fn token_session(server: &TestServer, token: &AdminToken) -> String {
    let answer = token_login(server, &[SAME_ORIGIN], token.expose()).await;
    common::expect(&answer, StatusCode::NO_CONTENT);
    set_cookie(&answer, "speichr_session").expect("a session cookie")
}

#[tokio::test]
async fn without_a_provider_an_admin_logs_in_with_an_admin_token() {
    let server = TestServer::start().await;
    let token = server.admin_token("ops").await;

    let without = get_with(&server, ui::OVERVIEW, None).await;
    let to_login = start_login(&server, Some("/paths?q=hello")).await;
    let cookie = token_session(&server, &token).await;

    assert_eq!(without.status, StatusCode::UNAUTHORIZED);
    assert_eq!(to_login.status, StatusCode::SEE_OTHER);
    assert_eq!(
        to_login.header("location"),
        Some("/login?next=%2Fpaths%3Fq%3Dhello")
    );
    assert_eq!(
        get_with(&server, ui::OVERVIEW, Some(&cookie)).await.status,
        StatusCode::OK
    );
    assert_eq!(
        me(&server, &cookie).await,
        json!({"name": "ops", "display_name": null, "admin": true, "has_account": true, "by_token": true})
    );
}

#[tokio::test]
async fn a_login_with_a_token_that_is_not_valid_is_refused() {
    let server = TestServer::start().await;
    let device = server.add_device("laptop").await;
    let revoked = server.admin_token("old").await;
    revoke_admin_tokens(&server).await;
    let unknown = AdminToken::generate().expect("a token");

    for (name, token) in [
        ("empty", ""),
        ("malformed", "speichr_admin_short"),
        ("unknown", unknown.expose()),
        ("revoked", revoked.expose()),
        ("device token", device.expose()),
    ] {
        let answer = token_login(&server, &[SAME_ORIGIN], token).await;

        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{name}");
        assert!(json_body(&answer)["error"].is_string(), "{name}");
        assert_eq!(set_cookie(&answer, "speichr_session"), None, "{name}");
    }
}

#[tokio::test]
async fn a_malformed_token_login_is_refused_without_quoting_the_body() {
    let server = TestServer::start().await;
    let body = r#""speichr_admin_secret""#;

    let json = Some("application/json");
    let answer = common::post_raw(&server, "/auth/token", &[SAME_ORIGIN], json, body).await;

    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert!(!answer.text().contains("secret"), "{}", answer.text());
}

#[tokio::test]
async fn a_token_login_must_come_from_the_page_of_the_server() {
    let server = TestServer::start().await;
    let token = server.admin_token("ops").await;
    let rows: [(&str, Headers, StatusCode); 6] = [
        ("same origin", &[SAME_ORIGIN], StatusCode::NO_CONTENT),
        (
            "behind a proxy that replaces the host",
            &[
                SAME_ORIGIN,
                ("origin", "https://cache.example"),
                ("host", "backend:8080"),
            ],
            StatusCode::NO_CONTENT,
        ),
        (
            "plain http, where browsers send no Sec-Fetch-Site",
            &[("origin", "http://nas:8080"), ("host", "nas:8080")],
            StatusCode::NO_CONTENT,
        ),
        (
            "another site",
            &[
                ("sec-fetch-site", "cross-site"),
                ("origin", "https://evil.example"),
                ("host", "cache.example"),
            ],
            StatusCode::FORBIDDEN,
        ),
        (
            "another site over plain http",
            &[("origin", "http://evil.example"), ("host", "nas:8080")],
            StatusCode::FORBIDDEN,
        ),
        ("no sign of a browser", &[], StatusCode::FORBIDDEN),
    ];

    for (name, headers, expected) in rows {
        let answer = token_login(&server, headers, token.expose()).await;

        assert_eq!(answer.status, expected, "{name}: {}", answer.text());
    }
}

#[tokio::test]
async fn a_session_ends_when_its_admin_token_is_revoked() {
    let server = TestServer::start().await;
    let token = server.admin_token("ops").await;
    let cookie = token_session(&server, &token).await;

    revoke_admin_tokens(&server).await;

    let answer = get_with(&server, ui::OVERVIEW, Some(&cookie)).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

/// Revokes every admin token that is still valid.
async fn revoke_admin_tokens(server: &TestServer) {
    let db = server.state().db();
    for token in db.all_admin_tokens().await.expect("the tokens") {
        if token.revoked_at.is_none() {
            db.revoke_admin_token_by_id(token.id, server.state().clock().now())
                .await
                .expect("revoked");
        }
    }
}

/// A session made with `token` before the server had a provider.
async fn stored_token_session(server: &TestServer, token: &AdminToken) -> String {
    let db = server.state().db();
    let now = server.state().clock().now();
    let owner = db.find_admin_by_token(&token.hash()).await;
    let owner = owner.expect("a lookup").expect("an owner");
    db.create_session(&NewSession {
        hash: &SessionHash::of("token-session"),
        user: owner.user.id,
        created_at: now,
        expires_at: now + TimeDelta::hours(1),
        id_token: None,
        admin_token: Some(owner.token),
    })
    .await
    .expect("a session");
    "speichr_session=token-session".to_string()
}

#[tokio::test]
async fn only_the_configured_kind_of_login_counts() {
    let without = TestServer::start().await;
    let provider_session = without.admin_session("admin").await;
    let with = TestServer::builder().login().start().await;
    let token = with.admin_token("ops").await;
    let token_session = stored_token_session(&with, &token).await;

    let old = get_with(&without, ui::OVERVIEW, Some(&provider_session)).await;
    let by_token = token_login(&with, &[("origin", &with.url())], token.expose()).await;

    let old_token = get_with(&with, ui::OVERVIEW, Some(&token_session)).await;

    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    assert_eq!(old_token.status, StatusCode::UNAUTHORIZED);
    assert_eq!(by_token.status, StatusCode::FORBIDDEN);
    assert_eq!(set_cookie(&by_token, "speichr_session"), None);
}

#[tokio::test]
async fn the_development_user_is_an_admin_without_a_session_for_loopback_hosts_only() {
    let server = TestServer::builder().dev_user("dev").start().await;
    let cases = [
        ("no host", None, StatusCode::OK),
        ("ip", Some("127.0.0.1:8080"), StatusCode::OK),
        ("localhost", Some("localhost:8080"), StatusCode::OK),
        ("ipv6", Some("[::1]:8080"), StatusCode::OK),
        (
            "rebound name",
            Some("evil.example:8080"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "other address",
            Some("192.168.1.5"),
            StatusCode::UNAUTHORIZED,
        ),
        ("not a host", Some("a b"), StatusCode::UNAUTHORIZED),
    ];

    for (name, host, expected) in cases {
        let headers: Vec<(&str, &str)> = host.map(|host| ("host", host)).into_iter().collect();
        let me_answer = common::send(server.router(), Method::GET, ui::ME, &headers).await;
        let overview = common::send(server.router(), Method::GET, ui::OVERVIEW, &headers).await;

        assert_eq!(me_answer.status, expected, "{name}");
        assert_eq!(overview.status, expected, "{name}");
        if expected == StatusCode::OK {
            let body = json_body(&me_answer);
            assert_eq!(
                (
                    body["name"].clone(),
                    body["admin"].clone(),
                    body["has_account"].clone()
                ),
                (json!("dev"), json!(true), json!(false)),
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn a_user_name_comes_from_the_provider_else_a_verified_email_else_the_subject() {
    let long = "x".repeat(300);
    let cases: Vec<(&str, OidcUser, String)> = vec![
        (
            "user name",
            OidcUser::new("s-1", "alice"),
            "alice".to_string(),
        ),
        (
            "verified email",
            OidcUser::without_name("s-2").email("bob@example.org", true),
            "bob@example.org".to_string(),
        ),
        (
            "unverified email",
            OidcUser::without_name("s-3").email("carol@example.org", false),
            "s-3".to_string(),
        ),
        ("nothing", OidcUser::without_name("s-4"), "s-4".to_string()),
        (
            "user name too long",
            OidcUser::new("s-5", &long).email("eve@example.org", true),
            "eve@example.org".to_string(),
        ),
        (
            "user name with a control character",
            OidcUser::new("s-6", "da\u{7}ve"),
            "s-6".to_string(),
        ),
        (
            "nothing that fits",
            OidcUser::without_name(&long),
            "x".repeat(200),
        ),
    ];
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;

    for (name, user, expected) in cases {
        fake.set_user(user);

        let login = log_in(&server, None).await;

        let cookie = login
            .session_cookie
            .unwrap_or_else(|| panic!("{name}: no session: {}", login.callback.text()));
        assert_eq!(
            me(&server, &cookie).await["name"],
            json!(expected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_provider_that_keeps_the_profile_out_of_the_id_token_is_asked_for_it() {
    let fake = FakeOidc::start().await;
    fake.set_user(OidcUser::new("subject-1", ADMIN_NAME).named("Alice Example"));
    fake.set_profile_claims(ProfileClaims::UserInfo);
    let server = server_for(TestServer::builder().admins(&[ADMIN_NAME]), &fake).await;

    let login = log_in(&server, None).await;

    let cookie = login.session_cookie.expect("a session");
    let me = me(&server, &cookie).await;
    assert_eq!(me["name"], ADMIN_NAME);
    assert_eq!(me["display_name"], "Alice Example");
    assert_eq!(me["admin"], true);
}

#[tokio::test]
async fn a_failed_profile_request_keeps_the_stored_profile_of_a_user_with_a_name() {
    let fake = FakeOidc::start().await;
    fake.set_user(OidcUser::new("subject-1", ADMIN_NAME).named("Alice Example"));
    let server = server_for(TestServer::builder().admins(&[ADMIN_NAME]), &fake).await;
    log_in(&server, None).await;
    fake.set_profile_claims(ProfileClaims::NameAndBrokenUserInfo);

    let login = log_in(&server, None).await;

    let cookie = login.session_cookie.expect("a session");
    assert_eq!(me(&server, &cookie).await["display_name"], "Alice Example");
}

#[tokio::test]
async fn a_login_without_a_usable_profile_fails_instead_of_naming_the_user_by_the_subject() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;

    for profile in [
        ProfileClaims::BrokenUserInfo,
        ProfileClaims::ForeignUserInfo,
    ] {
        fake.set_profile_claims(profile);

        let login = log_in(&server, None).await;

        assert_eq!(
            login.callback.status,
            StatusCode::BAD_GATEWAY,
            "{profile:?}"
        );
        assert_eq!(login.session_cookie, None, "{profile:?}");
    }
    let users = server.state().db().list_users().await.expect("the users");
    assert!(users.is_empty(), "{users:?}");
}

#[tokio::test]
async fn the_logout_ends_the_session_and_sends_the_browser_to_the_provider() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;
    let session = log_in(&server, None)
        .await
        .session_cookie
        .expect("a session");
    let origin = server.url();

    let answer = request(
        &server,
        Method::POST,
        "/auth/logout",
        &[("cookie", &session), ("origin", &origin)],
    )
    .await;

    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let redirect = json_body(&answer)["redirect"]
        .as_str()
        .expect("a redirect")
        .to_string();
    let redirect = Url::parse(&redirect).expect("a URL");
    assert!(
        redirect
            .as_str()
            .starts_with(&format!("{}?", fake.end_session_url()))
    );
    let query: std::collections::HashMap<_, _> = redirect.query_pairs().into_owned().collect();
    assert!(!query["id_token_hint"].is_empty());
    assert_eq!(
        query["post_logout_redirect_uri"],
        format!("{origin}/logged-out")
    );
    assert_eq!(query["client_id"], fake.client_id());
    assert!(
        set_cookie_line(&answer, "speichr_session").is_some_and(|line| line.contains("Max-Age=0")),
        "the session cookie is not cleared"
    );
    assert_eq!(
        get_with(&server, ui::ME, Some(&session)).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_logout_needs_the_origin_of_the_ui_and_without_a_session_it_has_nothing_to_do() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;
    let own = server.url();
    let cases = [
        ("own origin", vec![("origin", own.as_str())], StatusCode::OK),
        (
            "foreign origin",
            vec![("origin", "https://evil.example")],
            StatusCode::FORBIDDEN,
        ),
        (
            "foreign origin though the browser says same-origin",
            vec![
                ("origin", "https://evil.example"),
                ("sec-fetch-site", "same-origin"),
            ],
            StatusCode::FORBIDDEN,
        ),
        (
            "no origin, same-origin fetch",
            vec![("sec-fetch-site", "same-origin")],
            StatusCode::OK,
        ),
        (
            "no origin, cross-site fetch",
            vec![("sec-fetch-site", "cross-site")],
            StatusCode::FORBIDDEN,
        ),
        ("no origin at all", vec![], StatusCode::FORBIDDEN),
    ];

    for (name, headers, expected) in cases {
        let session = server.admin_session("admin").await;
        let mut all = vec![("cookie", session.as_str())];
        all.extend(headers);

        let answer = request(&server, Method::POST, "/auth/logout", &all).await;

        assert_eq!(answer.status, expected, "{name}");
        let still_in = get_with(&server, ui::ME, Some(&session)).await.status == StatusCode::OK;
        assert_eq!(still_in, expected == StatusCode::FORBIDDEN, "{name}");
    }
    let origin = [("origin", own.as_str())];
    let anonymous = request(&server, Method::POST, "/auth/logout", &origin).await;
    assert_eq!(anonymous.status, StatusCode::OK);
    assert_eq!(json_body(&anonymous), json!({"redirect": null}));
}

#[tokio::test]
async fn expired_sessions_are_deleted() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;
    server.admin_session("one").await;
    server.admin_session("two").await;
    server.advance_clock(TimeDelta::hours(25));
    let fresh = server.admin_session("three").await;

    let deleted = login::delete_expired(server.state())
        .await
        .expect("the delete works");

    assert_eq!(deleted, 2);
    assert_eq!(
        login::delete_expired(server.state()).await.expect("again"),
        0
    );
    assert_eq!(
        get_with(&server, ui::ME, Some(&fresh)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_login_works_after_the_provider_rotated_its_keys() {
    let fake = FakeOidc::start().await;
    let server = server_with(&fake).await;
    assert!(log_in(&server, None).await.session_cookie.is_some());

    fake.rotate_key();
    let after = log_in(&server, None).await;

    assert_eq!(
        after.callback.status,
        StatusCode::SEE_OTHER,
        "{}",
        after.callback.text()
    );
    let session = after.session_cookie.expect("a session");
    assert_eq!(me(&server, &session).await["name"], json!("alice"));
    assert!(log_in(&server, None).await.session_cookie.is_some());
}

#[tokio::test]
async fn a_provider_whose_issuer_has_no_trailing_slash_works() {
    let fake = FakeOidc::start_without_trailing_slash().await;
    let server = server_with(&fake).await;

    let login = log_in(&server, None).await;

    let session = login
        .session_cookie
        .unwrap_or_else(|| panic!("no session: {}", login.callback.text()));
    assert_eq!(me(&server, &session).await["name"], json!("alice"));
}

#[tokio::test]
async fn a_provider_that_was_down_is_asked_again_at_the_next_login() {
    let fake = FakeOidc::start().await;
    fake.set_discovery_fails(true);
    let server = server_with(&fake).await;

    let down = start_login(&server, None).await;
    fake.set_discovery_fails(false);
    let up = start_login(&server, None).await;

    assert_eq!(down.status, StatusCode::BAD_GATEWAY);
    assert_eq!(up.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn over_https_the_session_cookie_is_host_bound_and_both_cookies_are_secure() {
    let fake = FakeOidc::start().await;
    let server = server_for(
        TestServer::builder().public_url("https://cache.example.org"),
        &fake,
    )
    .await;

    let started = start_login(&server, None).await;
    let login_line = set_cookie_line(&started, "speichr_login").expect("a login cookie");
    let login_cookie = set_cookie(&started, "speichr_login").expect("a login cookie");
    let authorize = location(&started);
    let back = approve_at_provider(&authorize).await;
    let callback = call_back(&server, &back, Some(&login_cookie)).await;

    let query: std::collections::HashMap<_, _> = authorize.query_pairs().into_owned().collect();
    assert_eq!(
        query["redirect_uri"],
        "https://cache.example.org/auth/callback"
    );
    assert!(login_line.contains("; Secure"), "{login_line}");
    assert_eq!(
        callback.status,
        StatusCode::SEE_OTHER,
        "{}",
        callback.text()
    );
    assert!(
        set_cookie_line(&callback, "speichr_session").is_none(),
        "a session cookie without the host prefix"
    );
    let session_line =
        set_cookie_line(&callback, "__Host-speichr_session").expect("a host-bound cookie");
    for attribute in ["; Secure", "Path=/", "HttpOnly", "SameSite=Lax"] {
        assert!(
            session_line.contains(attribute),
            "{attribute} not in {session_line}"
        );
    }
    assert!(
        set_cookie_line(&callback, "speichr_login")
            .is_some_and(|line| line.contains("Max-Age=0") && line.contains("; Secure")),
        "the cleared login cookie is not secure"
    );
    let session = set_cookie(&callback, "__Host-speichr_session").expect("a session cookie");
    assert_eq!(me(&server, &session).await["name"], json!("alice"));
}

#[tokio::test]
async fn the_development_user_logs_out_from_a_loopback_origin_only() {
    let server = TestServer::builder().dev_user("dev").start().await;
    let cases = [
        ("local dev server", "http://localhost:5173", StatusCode::OK),
        (
            "foreign origin",
            "https://evil.example",
            StatusCode::FORBIDDEN,
        ),
    ];

    for (name, origin, expected) in cases {
        let answer = request(&server, Method::POST, "/auth/logout", &[("origin", origin)]).await;

        assert_eq!(answer.status, expected, "{name}");
    }
}
