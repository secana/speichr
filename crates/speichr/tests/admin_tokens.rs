//! Admin tokens as a second way into the UI API and the admin API, and the routes of the
//! caller's own tokens.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::Answer;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use speichr::AdminToken;
use speichr::testing::TestServer;
use speichr_api::{admin, ui};
use speichr_db::UserName;
use tower::ServiceExt;

/// The request through the router, with a JSON body if given.
async fn send(
    server: &TestServer,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Answer {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .expect("a valid request");
    let response = server
        .router()
        .oneshot(request)
        .await
        .expect("the router answers every request");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("a readable body")
        .to_bytes()
        .to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

fn bearer(token: &AdminToken) -> String {
    format!("Bearer {}", token.expose())
}

async fn as_token(
    server: &TestServer,
    method: Method,
    uri: &str,
    token: &AdminToken,
    body: Option<Value>,
) -> Answer {
    send(
        server,
        method,
        uri,
        &[("authorization", &bearer(token))],
        body,
    )
    .await
}

fn json_of<T: serde::de::DeserializeOwned>(answer: &Answer) -> T {
    serde_json::from_slice(&answer.body)
        .unwrap_or_else(|error| panic!("{error}: unexpected body {}", answer.text()))
}

fn expect(answer: &Answer, status: StatusCode) {
    assert_eq!(answer.status, status, "{}", answer.text());
}

/// A kind of caller: its name, its headers and the status of a request that needs no origin.
type Case<'a> = (&'a str, Vec<(&'a str, String)>, StatusCode);

fn user_name(name: &str) -> UserName {
    name.parse().expect("a user name")
}

/// Adds a second admin token to the existing user `owner`, as `speichr user token create` does.
async fn add_token_of(server: &TestServer, owner: &str, label: &str) {
    let db = server.state().db();
    let user = db
        .user_by_name(&user_name(owner))
        .await
        .unwrap()
        .expect("the owner exists");
    let label: speichr_db::TokenLabel = label.parse().expect("a label");
    let token = AdminToken::generate().unwrap();
    db.add_admin_token(&speichr_db::NewAdminToken {
        user: user.id,
        label: Some(&label),
        token_hash: &token.hash(),
        created_at: server.state().clock().now(),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_admin_routes_accept_only_a_valid_token_of_an_admin_and_it_decides_alone() {
    let server = TestServer::builder().login().start().await;
    let valid = server.admin_token("valid").await;
    let demoted = server.admin_token("demoted").await;
    server
        .state()
        .db()
        .set_admin(&user_name("demoted"), false)
        .await
        .unwrap();
    let revoked = server.admin_token("revoked").await;
    let listed = server.state().db().list_users().await.unwrap();
    let revoked_owner = listed.iter().find(|user| user.name.as_str() == "revoked");
    let revoked_id = server
        .state()
        .db()
        .admin_tokens_of(revoked_owner.unwrap().id)
        .await
        .unwrap()[0]
        .id;
    server
        .state()
        .db()
        .revoke_admin_token(
            revoked_owner.unwrap().id,
            revoked_id,
            server.state().clock().now(),
        )
        .await
        .unwrap();
    let unknown = AdminToken::generate().unwrap();
    let device = server.add_device("laptop").await;
    let session = server.admin_session("session-admin").await;

    // (case, headers, status of a request that needs no origin)
    let bearer_of = |token: &str| format!("Bearer {token}");
    let cases: Vec<Case> = vec![
        (
            "valid token, no Origin",
            vec![("authorization", bearer(&valid))],
            StatusCode::OK,
        ),
        (
            "owner is no admin any more",
            vec![("authorization", bearer(&demoted))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "revoked",
            vec![("authorization", bearer(&revoked))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "unknown",
            vec![("authorization", bearer(&unknown))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "malformed",
            vec![("authorization", bearer_of("speichr_admin_short"))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "device token",
            vec![("authorization", bearer_of(device.expose()))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "a bad token with an admin session does not fall back to the session",
            vec![
                ("authorization", bearer(&unknown)),
                ("cookie", session.clone()),
            ],
            StatusCode::UNAUTHORIZED,
        ),
    ];

    for (index, (case, headers, status)) in cases.into_iter().enumerate() {
        let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
        let read = send(&server, Method::GET, ui::OVERVIEW, &headers, None).await;
        assert_eq!(read.status, status, "GET, {case}: {}", read.text());
        let name = format!("device-{index}");
        let write = send(
            &server,
            Method::POST,
            admin::DEVICES,
            &headers,
            Some(json!({ "name": name })),
        )
        .await;
        let expected = if status == StatusCode::OK {
            StatusCode::CREATED
        } else {
            status
        };
        assert_eq!(write.status, expected, "POST, {case}: {}", write.text());
        if status == StatusCode::UNAUTHORIZED {
            assert!(json_of::<Value>(&write)["error"].is_string(), "{case}");
        }
    }
}

#[tokio::test]
async fn an_admin_token_works_without_a_configured_login_and_me_answers_its_owner() {
    let server = TestServer::start().await;
    let token = server.admin_token("ci").await;

    let overview = as_token(&server, Method::GET, ui::OVERVIEW, &token, None).await;
    let me = as_token(&server, Method::GET, ui::ME, &token, None).await;
    let without = common::get(&server, ui::OVERVIEW).await;

    expect(&overview, StatusCode::OK);
    expect(&me, StatusCode::OK);
    let me: ui::Me = json_of(&me);
    assert_eq!((me.name.as_str(), me.admin), ("ci", true));
    expect(&without, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_session_made_with_an_admin_token_cannot_create_admin_tokens() {
    let server = TestServer::start().await;
    let token = server.admin_token("ops").await;
    let origin = ("sec-fetch-site", "same-origin");
    let login = send(
        &server,
        Method::POST,
        "/auth/token",
        &[origin],
        Some(json!({ "token": token.expose() })),
    )
    .await;
    let cookie = login.header("set-cookie").expect("a session cookie");

    let create = send(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &[origin, ("cookie", cookie)],
        Some(json!({ "label": null })),
    )
    .await;
    let device = send(
        &server,
        Method::POST,
        admin::DEVICES,
        &[origin, ("cookie", cookie)],
        Some(json!({ "name": "laptop" })),
    )
    .await;

    expect(&create, StatusCode::FORBIDDEN);
    expect(&device, StatusCode::CREATED);
}

#[tokio::test]
async fn the_own_admin_token_routes_list_and_revoke_only_the_tokens_of_the_caller() {
    let server = TestServer::start().await;
    let ada = server.admin_token("ada").await;
    let bob = server.admin_token("bob").await;
    add_token_of(&server, "ada", "laptop").await;

    let list = as_token(&server, Method::GET, admin::ADMIN_TOKENS, &ada, None).await;
    expect(&list, StatusCode::OK);
    let tokens: admin::AdminTokens = json_of(&list);
    assert_eq!(
        tokens.tokens.len(),
        2,
        "the token of the test and the new one"
    );
    assert!(!list.text().contains("secret"), "{}", list.text());
    let laptop = tokens
        .tokens
        .iter()
        .find(|t| t.label.as_deref() == Some("laptop"))
        .expect("the added token is listed")
        .id;
    let own = tokens
        .tokens
        .iter()
        .find(|t| t.id != laptop)
        .expect("the token of the test is listed")
        .id;
    let bob_list = as_token(&server, Method::GET, admin::ADMIN_TOKENS, &bob, None).await;
    let bobs: admin::AdminTokens = json_of(&bob_list);
    assert_eq!(bobs.tokens.len(), 1);
    assert!(bobs.tokens.iter().all(|t| t.id != laptop));

    let revoke_uri = admin::ADMIN_TOKEN_REVOKE.replace("{id}", &laptop.to_string());
    let foreign = as_token(&server, Method::POST, &revoke_uri, &bob, None).await;
    let unknown_uri = admin::ADMIN_TOKEN_REVOKE.replace("{id}", "99999");
    let unknown = as_token(&server, Method::POST, &unknown_uri, &ada, None).await;
    let revoked = as_token(&server, Method::POST, &revoke_uri, &ada, None).await;
    let twice = as_token(&server, Method::POST, &revoke_uri, &ada, None).await;
    expect(&foreign, StatusCode::NOT_FOUND);
    expect(&unknown, StatusCode::NOT_FOUND);
    expect(&revoked, StatusCode::NO_CONTENT);
    expect(&twice, StatusCode::CONFLICT);

    let own_uri = admin::ADMIN_TOKEN_REVOKE.replace("{id}", &own.to_string());
    let own_revoked = as_token(&server, Method::POST, &own_uri, &ada, None).await;
    let stopped = as_token(&server, Method::GET, ui::OVERVIEW, &ada, None).await;
    expect(&own_revoked, StatusCode::NO_CONTENT);
    expect(&stopped, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_session_creates_admin_tokens_with_the_origin_and_a_label_and_a_token_cannot() {
    let server = TestServer::builder().login().start().await;
    let token = server.admin_token("ci").await;
    let cookie = server.admin_session("ada").await;
    let origin = server.url();

    let by_token = as_token(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &token,
        Some(json!({ "label": null })),
    )
    .await;
    let bad_label = send(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &[("cookie", &cookie), ("origin", &origin)],
        Some(json!({ "label": "x".repeat(65) })),
    )
    .await;
    let foreign = send(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &[("cookie", &cookie), ("origin", "https://evil.example")],
        Some(json!({ "label": null })),
    )
    .await;
    let same = send(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &[("cookie", &cookie), ("origin", &origin)],
        Some(json!({ "label": null })),
    )
    .await;
    let list = send(
        &server,
        Method::GET,
        admin::ADMIN_TOKENS,
        &[("cookie", &cookie)],
        None,
    )
    .await;

    expect(&by_token, StatusCode::FORBIDDEN);
    assert_eq!(
        json_of::<Value>(&by_token)["error"],
        "admin tokens are created with a login or speichr user token create"
    );
    expect(&bad_label, StatusCode::BAD_REQUEST);
    expect(&foreign, StatusCode::FORBIDDEN);
    expect(&same, StatusCode::CREATED);
    expect(&list, StatusCode::OK);
    assert_eq!(json_of::<admin::AdminTokens>(&list).tokens.len(), 1);
}

#[tokio::test]
async fn the_use_of_an_admin_token_is_recorded() {
    let server = TestServer::start().await;
    let token = server.admin_token("ci").await;
    as_token(&server, Method::GET, ui::OVERVIEW, &token, None).await;

    let list = as_token(&server, Method::GET, admin::ADMIN_TOKENS, &token, None).await;

    let tokens: admin::AdminTokens = json_of(&list);
    assert!(tokens.tokens[0].last_used_at.is_some());
}

#[tokio::test]
async fn the_development_user_has_no_stored_account_and_so_no_own_admin_tokens() {
    let server = TestServer::builder().dev_user("dev").start().await;
    let origin = server.url();
    let create = send(
        &server,
        Method::POST,
        admin::ADMIN_TOKENS,
        &[("origin", &origin)],
        Some(json!({ "label": null })),
    )
    .await;
    let list = send(&server, Method::GET, admin::ADMIN_TOKENS, &[], None).await;

    expect(&create, StatusCode::BAD_REQUEST);
    expect(&list, StatusCode::BAD_REQUEST);
}
