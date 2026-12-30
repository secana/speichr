//! The admin API below `/api/v1/admin/`: it changes devices and tokens for admins with a session
//! from the origin of the UI. The login itself is tested in `login.rs`.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::{Answer, admin_post, create_device, expect, expect_issued, post_raw, token_of};
use serde_json::{Value, json};
use speichr::testing::{Seed, TestServer};
use speichr_api::{admin, ui};
use speichr_protocol::Compression;
use tower::ServiceExt;

/// A kind of caller, its headers and the status that refuses it (none: it passes the guard).
type Caller<'a> = (&'a str, Vec<(&'a str, &'a str)>, Option<StatusCode>);

fn configured() -> speichr::testing::TestServerBuilder {
    TestServer::builder().login()
}

async fn admin_get(server: &TestServer, uri: &str) -> Answer {
    let cookie = server.admin_session("admin").await;
    common::request(server, Method::GET, uri, &[("cookie", &cookie)]).await
}

fn json_of(answer: &Answer) -> Value {
    serde_json::from_slice(&answer.body)
        .unwrap_or_else(|error| panic!("{error}: a JSON body, not {}", answer.text()))
}

fn route(template: &str, id: i64) -> String {
    template.replace("{id}", &id.to_string())
}

/// The status of the upload API for this token: `GET /api/v1/device`.
async fn upload_api_status(server: &TestServer, secret: &str) -> StatusCode {
    let bearer = format!("Bearer {secret}");
    common::request(
        server,
        Method::GET,
        speichr_api::DEVICE,
        &[("authorization", &bearer)],
    )
    .await
    .status
}

async fn create_token(
    server: &TestServer,
    device: i64,
    scope: &str,
    label: Option<&str>,
) -> admin::IssuedToken {
    let answer = admin_post(
        server,
        &route(admin::DEVICE_TOKENS, device),
        Some(json!({ "scope": scope, "label": label })),
    )
    .await;
    expect_issued(&answer);
    serde_json::from_slice(&answer.body).expect("an issued token")
}

async fn detail(server: &TestServer, device: i64) -> ui::DeviceDetail {
    let answer = admin_get(server, &route(ui::DEVICE, device)).await;
    expect(&answer, StatusCode::OK);
    serde_json::from_slice(&answer.body).expect("a device detail")
}

#[tokio::test]
async fn every_admin_route_needs_an_admin_session_from_the_origin_of_the_ui() {
    let server = configured().start().await;
    let admin_cookie = server.admin_session("admin").await;
    let user_cookie = server.user_session("user").await;
    let own = server.url();
    // What a caller that passes the guard gets: the handler runs and refuses the input
    let routes = [
        (admin::DEVICES, StatusCode::BAD_REQUEST, r#"{"name":""}"#),
        (&route(admin::DEVICE_REVOKE, 999), StatusCode::NOT_FOUND, ""),
        (
            &route(admin::DEVICE_TOKENS, 999),
            StatusCode::NOT_FOUND,
            r#"{"scope":"read","label":null}"#,
        ),
        (&route(admin::TOKEN_ROTATE, 999), StatusCode::NOT_FOUND, ""),
        (&route(admin::TOKEN_REVOKE, 999), StatusCode::NOT_FOUND, ""),
    ];
    let callers: [Caller; 4] = [
        (
            "admin with the origin",
            vec![("cookie", &admin_cookie), ("origin", &own)],
            None,
        ),
        (
            "no session",
            vec![("origin", &own)],
            Some(StatusCode::UNAUTHORIZED),
        ),
        (
            "user without admin rights",
            vec![("cookie", &user_cookie), ("origin", &own)],
            Some(StatusCode::FORBIDDEN),
        ),
        (
            "foreign origin",
            vec![
                ("cookie", &admin_cookie),
                ("origin", "https://evil.example"),
            ],
            Some(StatusCode::FORBIDDEN),
        ),
    ];

    let unconfigured = TestServer::start().await;
    for (uri, passed, body) in routes {
        for (caller, headers, refused) in &callers {
            let answer = post_raw(&server, uri, headers, Some("application/json"), body).await;
            assert_eq!(
                answer.status,
                refused.unwrap_or(passed),
                "{uri}, {caller}: {}",
                answer.text()
            );
        }
        let answer = post_raw(
            &unconfigured,
            uri,
            &[("origin", &unconfigured.url())],
            Some("application/json"),
            body,
        )
        .await;
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{uri}, no login configured"
        );
    }
}

#[tokio::test]
async fn a_new_device_gets_a_read_token_and_a_write_token_only_on_request() {
    let server = configured().start().await;
    let rows = [
        ("no write field", json!({ "name": "no-field" }), false),
        (
            "write false",
            json!({ "name": "write-false", "write": false }),
            false,
        ),
        (
            "write true",
            json!({ "name": "write-true", "write": true }),
            true,
        ),
    ];

    for (row, body, with_write) in rows {
        let name = body["name"].as_str().unwrap().to_string();
        let answer = admin_post(&server, admin::DEVICES, Some(body)).await;

        expect_issued(&answer);
        let created: admin::CreatedDevice = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(created.device.name, name, "{row}");
        let scopes: Vec<_> = created.tokens.iter().map(|token| token.scope).collect();
        let expected = if with_write {
            vec![admin::TokenScope::Read, admin::TokenScope::Write]
        } else {
            vec![admin::TokenScope::Read]
        };
        assert_eq!(scopes, expected, "{row}: the read token comes first");
        for token in &created.tokens {
            assert_eq!(token.label, None, "{row}");
            assert!(token.secret.starts_with("speichr_"), "{row}");
        }
        // The upload API takes only a write token
        let read = &created.tokens[0].secret;
        assert_eq!(
            upload_api_status(&server, read).await,
            StatusCode::FORBIDDEN,
            "{row}"
        );
        if with_write {
            assert_eq!(
                upload_api_status(&server, &created.tokens[1].secret).await,
                StatusCode::OK,
                "{row}"
            );
        }
        let shown = detail(&server, created.device.id).await;
        assert_eq!(shown.device.name, name, "{row}");
        assert_eq!(
            shown
                .tokens
                .iter()
                .map(|token| token.id)
                .collect::<Vec<_>>(),
            created
                .tokens
                .iter()
                .map(|token| token.id)
                .collect::<Vec<_>>(),
            "{row}"
        );
    }
}

#[tokio::test]
async fn a_device_name_that_is_invalid_or_taken_is_refused() {
    let server = configured().start().await;
    create_device(&server, "laptop").await;
    let rows = [
        (
            "invalid name",
            json!({ "name": "my laptop" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "name of an active device",
            json!({ "name": "laptop" }),
            StatusCode::CONFLICT,
        ),
    ];

    for (row, body, status) in rows {
        let answer = admin_post(&server, admin::DEVICES, Some(body)).await;

        assert_eq!(answer.status, status, "{row}: {}", answer.text());
        assert!(json_of(&answer)["error"].is_string(), "{row}");
        assert_eq!(answer.header("cache-control"), None, "{row}");
    }
}

#[tokio::test]
async fn a_malformed_body_or_the_wrong_content_type_is_a_bad_request() {
    let server = configured().start().await;
    let device = create_device(&server, "laptop").await.device.id;
    let cookie = server.admin_session("admin").await;
    let origin = server.url();
    let headers = [("cookie", cookie.as_str()), ("origin", origin.as_str())];
    let uri = route(admin::DEVICE_TOKENS, device);
    let rows = [
        ("broken JSON", Some("application/json"), "{"),
        (
            "unknown scope",
            Some("application/json"),
            r#"{"scope":"admin","label":null}"#,
        ),
        ("no body", Some("application/json"), ""),
        (
            "wrong content type",
            Some("text/plain"),
            r#"{"scope":"read","label":null}"#,
        ),
        ("no content type", None, r#"{"scope":"read","label":null}"#),
    ];

    for (row, content_type, body) in rows {
        let answer = post_raw(&server, &uri, &headers, content_type, body).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{row}");
        assert!(json_of(&answer)["error"].is_string(), "{row}");
    }
}

#[tokio::test]
async fn a_created_write_token_works_on_the_upload_api_and_a_read_token_does_not() {
    let server = configured().start().await;
    let device = create_device(&server, "laptop").await.device.id;

    let write = create_token(&server, device, "write", Some("ci")).await;
    let read = create_token(&server, device, "read", None).await;

    assert_eq!(write.scope, admin::TokenScope::Write);
    assert_eq!(write.label.as_deref(), Some("ci"));
    assert_eq!(read.scope, admin::TokenScope::Read);
    assert_eq!(
        upload_api_status(&server, &write.secret).await,
        StatusCode::OK
    );
    assert_eq!(
        upload_api_status(&server, &read.secret).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn an_empty_token_label_means_no_label_and_an_invalid_one_is_refused() {
    let server = configured().start().await;
    let device = create_device(&server, "laptop").await.device.id;
    let rows: [(&str, Value, Option<Option<&str>>); 3] = [
        ("a label", json!("netrc"), Some(Some("netrc"))),
        ("empty means none", json!(""), Some(None)),
        ("too long", json!("a".repeat(65)), None),
    ];

    for (row, label, stored) in rows {
        let answer = admin_post(
            &server,
            &route(admin::DEVICE_TOKENS, device),
            Some(json!({ "scope": "read", "label": label })),
        )
        .await;

        let Some(expected) = stored else {
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{row}");
            continue;
        };
        expect_issued(&answer);
        let token: admin::IssuedToken = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(token.label.as_deref(), expected, "{row}");
    }
}

#[tokio::test]
async fn a_token_is_added_to_an_existing_active_device_only() {
    let server = configured().start().await;
    let gone = create_device(&server, "gone").await.device.id;
    let answer = admin_post(&server, &route(admin::DEVICE_REVOKE, gone), None).await;
    expect(&answer, StatusCode::NO_CONTENT);
    let body = json!({ "scope": "write", "label": null });
    let rows = [
        ("unknown device", 999, StatusCode::NOT_FOUND),
        ("revoked device", gone, StatusCode::CONFLICT),
    ];

    for (row, device, status) in rows {
        let answer = admin_post(
            &server,
            &route(admin::DEVICE_TOKENS, device),
            Some(body.clone()),
        )
        .await;

        assert_eq!(answer.status, status, "{row}: {}", answer.text());
        assert_eq!(answer.header("cache-control"), None, "{row}");
    }
    let malformed = admin_post(
        &server,
        &route(admin::DEVICE_TOKENS, 1).replace("/1/", "/one/"),
        Some(body),
    )
    .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rotating_a_token_replaces_it_by_one_with_the_same_scope_and_label() {
    let server = configured().start().await;
    let device = create_device(&server, "laptop").await.device.id;
    let token = create_token(&server, device, "write", Some("ci")).await;

    let answer = admin_post(&server, &route(admin::TOKEN_ROTATE, token.id), None).await;

    expect_issued(&answer);
    let rotated: admin::IssuedToken = serde_json::from_slice(&answer.body).unwrap();
    assert_ne!(rotated.id, token.id);
    assert_ne!(rotated.secret, token.secret);
    assert_eq!(rotated.scope, admin::TokenScope::Write);
    assert_eq!(rotated.label.as_deref(), Some("ci"));
    assert_eq!(
        upload_api_status(&server, &token.secret).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        upload_api_status(&server, &rotated.secret).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_token_that_is_unknown_or_revoked_cannot_be_rotated_or_revoked_again() {
    let server = configured().start().await;
    let device = create_device(&server, "laptop").await.device.id;
    let token = create_token(&server, device, "read", None).await;
    let answer = admin_post(&server, &route(admin::TOKEN_REVOKE, token.id), None).await;
    expect(&answer, StatusCode::NO_CONTENT);
    let rows = [
        (
            "rotate unknown",
            admin::TOKEN_ROTATE,
            999,
            StatusCode::NOT_FOUND,
        ),
        (
            "revoke unknown",
            admin::TOKEN_REVOKE,
            999,
            StatusCode::NOT_FOUND,
        ),
        (
            "rotate revoked",
            admin::TOKEN_ROTATE,
            token.id,
            StatusCode::CONFLICT,
        ),
        (
            "revoke revoked",
            admin::TOKEN_REVOKE,
            token.id,
            StatusCode::CONFLICT,
        ),
    ];

    for (row, template, id, status) in rows {
        let answer = admin_post(&server, &route(template, id), None).await;

        assert_eq!(answer.status, status, "{row}: {}", answer.text());
        assert!(json_of(&answer)["error"].is_string(), "{row}");
        assert_eq!(answer.header("cache-control"), None, "{row}");
    }
}

#[tokio::test]
async fn a_revoked_token_is_refused_by_the_upload_api_and_the_other_tokens_stay_valid() {
    let server = configured().start().await;
    let created = create_device(&server, "laptop").await;
    let second = create_token(&server, created.device.id, "write", None).await;

    let answer = admin_post(&server, &route(admin::TOKEN_REVOKE, second.id), None).await;

    expect(&answer, StatusCode::NO_CONTENT);
    assert!(answer.body.is_empty());
    assert_eq!(
        upload_api_status(&server, &second.secret).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        upload_api_status(
            &server,
            &token_of(&created, admin::TokenScope::Write).secret
        )
        .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn revoking_a_device_revokes_all_its_tokens() {
    let server = configured().start().await;
    let created = create_device(&server, "laptop").await;
    let read = create_token(&server, created.device.id, "read", None).await;
    let other = create_device(&server, "server").await;

    let answer = admin_post(
        &server,
        &route(admin::DEVICE_REVOKE, created.device.id),
        None,
    )
    .await;

    expect(&answer, StatusCode::NO_CONTENT);
    for secret in [
        &token_of(&created, admin::TokenScope::Write).secret,
        &read.secret,
    ] {
        assert_eq!(
            upload_api_status(&server, secret).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        upload_api_status(&server, &token_of(&other, admin::TokenScope::Write).secret).await,
        StatusCode::OK
    );
    for (row, id, status) in [
        ("unknown", 999, StatusCode::NOT_FOUND),
        ("already revoked", created.device.id, StatusCode::CONFLICT),
    ] {
        let answer = admin_post(&server, &route(admin::DEVICE_REVOKE, id), None).await;
        assert_eq!(answer.status, status, "{row}");
    }
}

#[tokio::test]
async fn the_device_detail_lists_the_tokens_without_secrets() {
    let server = configured().start().await;
    let created = create_device(&server, "laptop").await;
    let read = create_token(&server, created.device.id, "read", Some("netrc")).await;

    let answer = admin_get(&server, &route(ui::DEVICE, created.device.id)).await;

    expect(&answer, StatusCode::OK);
    let value = json_of(&answer);
    assert_eq!(value["id"], created.device.id);
    assert_eq!(value["name"], "laptop");
    assert_eq!(value["revoked_at"], Value::Null);
    let tokens = value["tokens"].as_array().unwrap();
    assert_eq!(tokens.len(), 3);
    assert_eq!(tokens[0]["id"], created.tokens[0].id);
    assert_eq!(tokens[0]["scope"], "read");
    assert_eq!(
        tokens[1]["id"],
        token_of(&created, admin::TokenScope::Write).id
    );
    assert_eq!(tokens[1]["scope"], "write");
    assert_eq!(tokens[2]["id"], read.id);
    assert_eq!(tokens[2]["scope"], "read");
    assert_eq!(tokens[2]["label"], "netrc");
    assert_eq!(tokens[2]["last_used_at"], Value::Null);
    let text = answer.text();
    for secret in [
        &token_of(&created, admin::TokenScope::Write).secret,
        &read.secret,
    ] {
        assert!(!text.contains(secret.as_str()), "the secret is shown");
    }
    assert!(!text.contains("speichr_"), "{text}");
    assert!(!text.contains("hash"), "{text}");
    let listed = json_of(&admin_get(&server, ui::DEVICES).await);
    assert_eq!(listed["devices"][0]["id"], created.device.id);
    for (row, id, status) in [
        ("unknown", "999", StatusCode::NOT_FOUND),
        ("malformed", "abc", StatusCode::BAD_REQUEST),
    ] {
        let uri = ui::DEVICE.replace("{id}", id);
        assert_eq!(admin_get(&server, &uri).await.status, status, "{row}");
    }
}

/// The status of a narinfo read with this token as the password of `Basic`.
async fn read_status(server: &TestServer, uri: &str, secret: &str) -> StatusCode {
    let header = common::basic("nix", secret);
    common::request(server, Method::GET, uri, &[("authorization", &header)])
        .await
        .status
}

/// The status of an upload check with this token as `Bearer`.
async fn write_status(server: &TestServer, secret: &str) -> StatusCode {
    let header = format!("Bearer {secret}");
    let request = Request::builder()
        .method(Method::POST)
        .uri(speichr_api::UPLOADS_MISSING)
        .header("authorization", header)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"paths":[]}"#))
        .expect("a valid request");
    server
        .router()
        .oneshot(request)
        .await
        .expect("an answer")
        .status()
}

#[tokio::test]
async fn a_token_stops_working_at_once_when_the_admin_api_revokes_or_rotates_it_or_revokes_its_device()
 {
    let server = configured().start().await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    let narinfo = format!("/{}.narinfo", path.store_path.hash());
    let actions = [
        ("revoke token", admin::TOKEN_REVOKE),
        ("rotate token", admin::TOKEN_ROTATE),
        ("revoke device", admin::DEVICE_REVOKE),
    ];

    for (scope, probe) in [("read", Probe::Read), ("write", Probe::Write)] {
        for (index, (action, template)) in actions.into_iter().enumerate() {
            let row = format!("{scope}, {action}");
            let created = create_device(&server, &format!("{scope}-{index}")).await;
            let token = create_token(&server, created.device.id, scope, None).await;
            // The first use puts the token into the cache
            assert_eq!(
                probe.status(&server, &narinfo, &token.secret).await,
                StatusCode::OK,
                "{row}: before"
            );
            let id = if template == admin::DEVICE_REVOKE {
                created.device.id
            } else {
                token.id
            };

            let answer = admin_post(&server, &route(template, id), None).await;
            assert!(answer.status.is_success(), "{row}: {}", answer.text());

            assert_eq!(
                probe.status(&server, &narinfo, &token.secret).await,
                StatusCode::UNAUTHORIZED,
                "{row}: after"
            );
        }
    }
}

/// How a token of a scope is used in the table above.
#[derive(Clone, Copy)]
enum Probe {
    Read,
    Write,
}

impl Probe {
    async fn status(self, server: &TestServer, narinfo: &str, secret: &str) -> StatusCode {
        match self {
            Self::Read => read_status(server, narinfo, secret).await,
            Self::Write => write_status(server, secret).await,
        }
    }
}
