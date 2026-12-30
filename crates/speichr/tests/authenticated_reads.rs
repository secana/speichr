//! The cache routes take an optional `Authorization`: no header reads anonymously (unless the
//! server refuses anonymous reads), a valid read token reads as its device, anything else is
//! refused before anything is served.

mod common;

use axum::http::{Method, StatusCode};
use base64::Engine as _;
use common::{Answer, basic, request};
use speichr::testing::{FakeUpstream, Seed, SeededPath, TestServer, UpstreamSpec};
use speichr::{AnonymousReads, DeviceToken};
use speichr_db::TokenScope;
use speichr_protocol::Compression;

fn narinfo_uri(path: &SeededPath) -> String {
    format!("/{}.narinfo", path.store_path.hash())
}

fn nar_uri(path: &SeededPath) -> String {
    format!("/{}", path.narinfo.url)
}

async fn read(
    server: &TestServer,
    method: Method,
    uri: &str,
    authorization: Option<&str>,
) -> Answer {
    let headers: Vec<(&str, &str)> = authorization
        .map(|value| ("authorization", value))
        .into_iter()
        .collect();
    request(server, method, uri, &headers).await
}

async fn last_used(server: &TestServer, name: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    server
        .state()
        .db()
        .list_devices()
        .await
        .unwrap()
        .into_iter()
        .find(|device| device.name.as_str() == name)
        .expect("the device exists")
        .last_used_at
}

#[tokio::test]
async fn a_read_with_a_valid_read_token_is_served_and_any_other_authorization_is_refused() {
    let server = TestServer::start().await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    server.add_device("laptop").await;
    let read_token = server.add_token("laptop", TokenScope::Read).await;
    let write = server.add_device("builder").await;
    server.add_device("retired").await;
    let revoked_token = server.add_token("retired", TokenScope::Read).await;
    server.add_device("old").await;
    let of_revoked_device = server.add_token("old", TokenScope::Read).await;
    server.revoke_device("old").await;
    let revoked = server.state().db().list_devices().await.unwrap();
    let retired = revoked
        .iter()
        .find(|device| device.name.as_str() == "retired")
        .unwrap()
        .id;
    for token in server.state().db().tokens_of(retired).await.unwrap() {
        if token.scope == TokenScope::Read {
            server
                .state()
                .db()
                .revoke_token(token.id, server.state().clock().now())
                .await
                .unwrap();
        }
    }
    let unknown = DeviceToken::generate().unwrap();
    let rows: Vec<(&str, Option<String>, StatusCode)> = vec![
        ("anonymous", None, StatusCode::OK),
        (
            "basic with any login",
            Some(basic("nix", read_token.expose())),
            StatusCode::OK,
        ),
        (
            "basic with an empty login",
            Some(basic("", read_token.expose())),
            StatusCode::OK,
        ),
        (
            "basic in lower case",
            Some(basic("x", read_token.expose()).replace("Basic", "basic")),
            StatusCode::OK,
        ),
        (
            "bearer",
            Some(format!("Bearer {}", read_token.expose())),
            StatusCode::OK,
        ),
        (
            "write token",
            Some(basic("x", write.expose())),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "revoked token",
            Some(basic("x", revoked_token.expose())),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "token of a revoked device",
            Some(basic("x", of_revoked_device.expose())),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "unknown token",
            Some(basic("x", unknown.expose())),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "malformed token",
            Some(basic("x", "speichr_short")),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "basic without a colon",
            Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(read_token.expose())
            )),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "basic that is not base64",
            Some("Basic !!!".to_string()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "other scheme",
            Some(format!("Digest {}", read_token.expose())),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "empty header",
            Some(String::new()),
            StatusCode::UNAUTHORIZED,
        ),
    ];

    for (uri, label) in [(narinfo_uri(&path), "narinfo"), (nar_uri(&path), "nar")] {
        for method in [Method::GET, Method::HEAD] {
            for (row, authorization, status) in &rows {
                let answer = read(&server, method.clone(), &uri, authorization.as_deref()).await;

                assert_eq!(answer.status, *status, "{label} {method}, {row}");
                if *status == StatusCode::UNAUTHORIZED {
                    assert_eq!(
                        answer.header("www-authenticate"),
                        Some("Basic realm=\"speichr\""),
                        "{label} {method}, {row}"
                    );
                    assert!(answer.body.is_empty() || !answer.text().contains("speichr_"));
                }
            }
        }
    }
}

#[tokio::test]
async fn nix_cache_info_and_health_ignore_the_authorization_header() {
    let server = TestServer::start().await;
    for uri in ["/nix-cache-info", "/health"] {
        let answer = read(&server, Method::GET, uri, Some("Basic wrong")).await;

        assert_eq!(answer.status, StatusCode::OK, "{uri}");
    }
}

#[tokio::test]
async fn with_anonymous_reads_refused_only_nix_cache_info_and_health_answer_without_a_read_token() {
    let server = TestServer::builder()
        .anonymous_reads(AnonymousReads::Refused)
        .start()
        .await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    server.add_device("laptop").await;
    let read_token = server.add_token("laptop", TokenScope::Read).await;
    let bearer = format!("Bearer {}", read_token.expose());
    let netrc = basic("laptop", read_token.expose());
    let narinfo = narinfo_uri(&path);
    let nar = nar_uri(&path);

    // Nix sends the netrc as Basic, Prometheus a Bearer token; a wrong token is refused as in
    // the test above, whatever the setting
    let rows: [(&str, &str, Option<&str>, StatusCode); 8] = [
        (
            "narinfo anonymous",
            &narinfo,
            None,
            StatusCode::UNAUTHORIZED,
        ),
        ("narinfo netrc", &narinfo, Some(&netrc), StatusCode::OK),
        ("nar anonymous", &nar, None, StatusCode::UNAUTHORIZED),
        ("nar netrc", &nar, Some(&netrc), StatusCode::OK),
        (
            "nix-cache-info anonymous",
            "/nix-cache-info",
            None,
            StatusCode::OK,
        ),
        ("health anonymous", "/health", None, StatusCode::OK),
        (
            "metrics anonymous",
            "/metrics",
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "metrics read token",
            "/metrics",
            Some(&bearer),
            StatusCode::OK,
        ),
    ];

    for (row, uri, authorization, status) in rows {
        for method in [Method::GET, Method::HEAD] {
            let answer = read(&server, method.clone(), uri, authorization).await;

            assert_eq!(answer.status, status, "{row} {method}");
            if status == StatusCode::UNAUTHORIZED {
                assert_eq!(
                    answer.header("www-authenticate"),
                    Some("Basic realm=\"speichr\""),
                    "{row} {method}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_refused_read_starts_no_pull_through() {
    let rows = [
        ("wrong token", AnonymousReads::Allowed, Some("Bearer wrong")),
        ("anonymous, refused", AnonymousReads::Refused, None),
    ];
    for (row, anonymous_reads, authorization) in rows {
        let upstream = FakeUpstream::start().await;
        let path = upstream.add_path(UpstreamSpec::new(Compression::None));
        let server = TestServer::builder()
            .upstream(&upstream)
            .anonymous_reads(anonymous_reads)
            .start()
            .await;

        let answer = read(&server, Method::GET, &narinfo_uri(&path), authorization).await;

        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{row}");
        assert_eq!(upstream.narinfo_requests(&path.store_path), 0, "{row}");
    }
}

#[tokio::test]
async fn a_read_with_a_read_token_records_its_last_use_at_most_once_a_minute() {
    let server = TestServer::start().await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    server.add_device("laptop").await;
    let token = server.add_token("laptop", TokenScope::Read).await;
    let header = basic("x", token.expose());
    assert_eq!(last_used(&server, "laptop").await, None);

    read(&server, Method::GET, &narinfo_uri(&path), Some(&header)).await;
    let first = last_used(&server, "laptop").await;
    server.advance_clock(chrono::TimeDelta::seconds(30));
    read(&server, Method::GET, &narinfo_uri(&path), Some(&header)).await;
    let within_a_minute = last_used(&server, "laptop").await;
    server.advance_clock(chrono::TimeDelta::seconds(31));
    read(&server, Method::GET, &narinfo_uri(&path), Some(&header)).await;

    assert!(first.is_some());
    assert_eq!(within_a_minute, first);
    assert_ne!(last_used(&server, "laptop").await, first);
}

/// Only the admin API changes tokens, so a token that the database revokes behind the back of
/// the server keeps passing while it is cached: a hit makes no query.
#[tokio::test]
async fn a_cached_token_is_served_without_a_database_lookup() {
    let server = TestServer::start().await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    server.add_device("laptop").await;
    let token = server.add_token("laptop", TokenScope::Read).await;
    let header = basic("x", token.expose());
    let uri = narinfo_uri(&path);
    assert_eq!(
        read(&server, Method::GET, &uri, Some(&header)).await.status,
        StatusCode::OK
    );
    let db = server.state().db();
    let device = db.list_devices().await.unwrap()[0].id;
    for token in db.tokens_of(device).await.unwrap() {
        db.revoke_token(token.id, server.state().clock().now())
            .await
            .unwrap();
    }

    let answer = read(&server, Method::GET, &uri, Some(&header)).await;

    assert_eq!(answer.status, StatusCode::OK);
}

#[tokio::test]
async fn the_token_cache_holds_at_most_its_limit() {
    let server = TestServer::builder().token_cache_limit(2).start().await;
    let path = server.seed_own(Seed::new(Compression::None)).await;
    let uri = narinfo_uri(&path);
    for index in 0..5 {
        let name = format!("laptop-{index}");
        server.add_device(&name).await;
        let token = server.add_token(&name, TokenScope::Read).await;

        let answer = read(
            &server,
            Method::GET,
            &uri,
            Some(&basic("x", token.expose())),
        )
        .await;

        assert_eq!(answer.status, StatusCode::OK);
        assert!(server.state().cached_tokens() <= 2);
    }
}
