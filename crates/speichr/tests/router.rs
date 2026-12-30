mod common;

use axum::http::{Method, StatusCode};
use common::request;
use speichr::testing::TestServer;
use speichr_protocol::Priority;

#[tokio::test]
async fn nix_cache_info_announces_the_store_and_the_configured_priority() {
    let cases = [
        ("default priority", None, 40),
        ("configured priority", Some(30), 30),
    ];

    for (name, configured, priority) in cases {
        let mut builder = TestServer::builder();
        if let Some(priority) = configured {
            builder = builder.priority(Priority::new(priority));
        }
        let server = builder.start().await;

        let answer = request(&server, Method::GET, "/nix-cache-info", &[]).await;

        assert_eq!(answer.status, StatusCode::OK, "{name}");
        assert_eq!(
            answer.header("content-type"),
            Some("text/x-nix-cache-info"),
            "{name}"
        );
        assert_eq!(
            answer.text(),
            format!("StoreDir: /nix/store\nWantMassQuery: 1\nPriority: {priority}\n"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn nix_cache_info_answers_head_without_a_body() {
    let server = TestServer::start().await;

    let answer = request(&server, Method::HEAD, "/nix-cache-info", &[]).await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("text/x-nix-cache-info"));
    assert_eq!(answer.text(), "");
}

#[tokio::test]
async fn paths_without_a_route_get_the_embedded_ui() {
    let server = TestServer::start().await;

    for uri in ["/devices", "/devices/abc"] {
        let answer = request(&server, Method::GET, uri, &[]).await;

        assert_eq!(answer.status, StatusCode::OK, "{uri}");
        assert!(
            answer
                .header("content-type")
                .is_some_and(|content_type| content_type.starts_with("text/html")),
            "{uri}: {:?}",
            answer.header("content-type")
        );
    }
}

#[tokio::test]
async fn unknown_api_paths_are_not_found_for_every_method() {
    let server = TestServer::start().await;
    let cases = [
        (Method::GET, "/api"),
        (Method::GET, "/api/"),
        (Method::GET, "/api/v1/unknown"),
        (Method::POST, "/api/x"),
        (Method::PUT, "/api/v1/unknown/abc"),
        (Method::DELETE, "/api/v1/devices/1"),
    ];

    for (method, uri) in cases {
        let answer = request(&server, method.clone(), uri, &[]).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
}

#[tokio::test]
async fn the_ui_is_read_only() {
    let server = TestServer::start().await;

    for uri in ["/devices", "/devices/abc"] {
        let answer = request(&server, Method::POST, uri, &[]).await;

        assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        assert_eq!(answer.header("allow"), Some("GET, HEAD"), "{uri}");
    }
}
