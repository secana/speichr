mod common;

use axum::http::{Method, StatusCode};
use chrono::Duration;
use common::{Answer, request};
use speichr::DeviceToken;
use speichr::testing::TestServer;
use speichr_db::TokenScope;

async fn get_device(server: &TestServer, authorization: Option<&str>) -> Answer {
    let headers: Vec<(&str, &str)> = authorization
        .map(|value| ("authorization", value))
        .into_iter()
        .collect();
    request(server, Method::GET, "/api/v1/device", &headers).await
}

#[tokio::test]
async fn the_upload_api_accepts_write_tokens_and_tells_a_read_token_from_a_bad_credential() {
    let server = TestServer::start().await;
    let valid = server.add_device("laptop").await;
    let read = server.add_token("laptop", TokenScope::Read).await;
    let of_revoked_device = server.add_device("old-laptop").await;
    revoke(&server, "old-laptop").await;
    let revoked = server.add_device("retired").await;
    revoke_token(&server, "retired").await;
    let unknown = DeviceToken::generate().unwrap();
    let rows = [
        ("valid token", format!("Bearer {}", valid.expose()), true),
        (
            "scheme in lower case",
            format!("bearer {}", valid.expose()),
            true,
        ),
        ("read token", format!("Bearer {}", read.expose()), false),
        (
            "unknown token",
            format!("Bearer {}", unknown.expose()),
            false,
        ),
        (
            "revoked token",
            format!("Bearer {}", revoked.expose()),
            false,
        ),
        (
            "token of a revoked device",
            format!("Bearer {}", of_revoked_device.expose()),
            false,
        ),
        ("wrong scheme", format!("Basic {}", valid.expose()), false),
        ("token without a scheme", valid.expose().to_string(), false),
        ("malformed token", "Bearer speichr_short".to_string(), false),
        (
            "wrong prefix",
            "Bearer other_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx".to_string(),
            false,
        ),
        ("empty token", "Bearer ".to_string(), false),
    ];
    let mut denied: Vec<(&str, Answer)> = Vec::new();

    for (row, authorization, allowed) in rows {
        let answer = get_device(&server, Some(&authorization)).await;
        if allowed {
            assert_eq!(answer.status, StatusCode::OK, "{row}");
            assert_eq!(
                answer.header("content-type"),
                Some("application/json"),
                "{row}"
            );
            assert_eq!(answer.text(), r#"{"name":"laptop"}"#, "{row}");
        } else {
            denied.push((row, answer));
        }
    }
    denied.push(("missing header", get_device(&server, None).await));

    let (read_row, others): (Vec<_>, Vec<_>) =
        denied.iter().partition(|(row, _)| *row == "read token");
    let (_, read_answer) = read_row[0];
    assert_eq!(read_answer.status, StatusCode::FORBIDDEN, "read token");
    assert_eq!(read_answer.header("www-authenticate"), None, "read token");
    assert_eq!(read_answer.text(), "this token may only read");
    for (row, answer) in &others {
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{row}");
        assert_eq!(answer.header("www-authenticate"), Some("Bearer"), "{row}");
        assert_eq!(answer.body, others[0].1.body, "{row}");
    }
}

#[tokio::test]
async fn the_last_use_is_written_for_active_devices_at_most_once_a_minute_by_the_clock() {
    let server = TestServer::start().await;
    let token = server.add_device("laptop").await;
    let revoked = server.add_device("revoked").await;
    revoke(&server, "revoked").await;
    let authorization = format!("Bearer {}", token.expose());
    let first_use = server.state().clock().now();

    get_device(&server, Some(&format!("Bearer {}", revoked.expose()))).await;
    assert_eq!(last_used(&server, "revoked").await, None, "a revoked token");

    get_device(&server, Some(&authorization)).await;
    assert_eq!(
        last_used(&server, "laptop").await,
        Some(first_use),
        "first request"
    );

    server.advance_clock(Duration::seconds(59));
    get_device(&server, Some(&authorization)).await;
    assert_eq!(
        last_used(&server, "laptop").await,
        Some(first_use),
        "within a minute"
    );

    server.advance_clock(Duration::seconds(1));
    get_device(&server, Some(&authorization)).await;
    let after_a_minute = first_use + Duration::seconds(60);
    assert_eq!(
        last_used(&server, "laptop").await,
        Some(after_a_minute),
        "after a minute"
    );

    server.advance_clock(Duration::seconds(-120));
    get_device(&server, Some(&authorization)).await;
    assert_eq!(
        last_used(&server, "laptop").await,
        Some(after_a_minute - Duration::seconds(120)),
        "after the clock went back"
    );
}

async fn revoke_token(server: &TestServer, name: &str) {
    let db = server.state().db();
    let device = db
        .list_devices()
        .await
        .unwrap()
        .into_iter()
        .find(|device| device.name.as_str() == name)
        .expect("the device exists");
    let token = db
        .tokens_of(device.id)
        .await
        .unwrap()
        .into_iter()
        .find(|token| token.scope == TokenScope::Write)
        .expect("the device has a write token")
        .id;
    db.revoke_token(token, server.state().clock().now())
        .await
        .unwrap();
}

async fn revoke(server: &TestServer, name: &str) {
    server.revoke_device(name).await;
}

async fn last_used(server: &TestServer, name: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let devices = server.state().db().list_devices().await.unwrap();
    devices
        .into_iter()
        .find(|device| device.name.as_str() == name)
        .expect("the device exists")
        .last_used_at
}

#[test]
fn a_token_is_speichr_followed_by_43_url_safe_characters_and_differs_every_time() {
    let token = DeviceToken::generate().unwrap();
    let other = DeviceToken::generate().unwrap();

    let secret = token.expose();
    let random = secret.strip_prefix("speichr_").expect("the prefix");
    assert_eq!(random.len(), 43);
    assert!(
        random
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "{secret}"
    );
    assert_ne!(secret, other.expose());
    assert_eq!(DeviceToken::parse(secret).unwrap().hash(), token.hash());
}

#[test]
fn a_token_never_shows_itself_in_debug_or_display_output() {
    let token = DeviceToken::generate().unwrap();
    let secret = token.expose().to_string();
    let random = secret.strip_prefix("speichr_").unwrap();

    for (what, shown) in [
        ("debug", format!("{token:?}")),
        ("pretty debug", format!("{token:#?}")),
        ("display", token.to_string()),
    ] {
        assert!(!shown.contains(random), "{what}: {shown}");
    }
}
