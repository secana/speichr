// Each test binary uses a part of these helpers
#![allow(dead_code, unreachable_pub)]

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStderr, Command, Output};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use speichr::testing::TestServer;
use speichr_api::admin;
use tower::ServiceExt;

/// The `Authorization` value that Nix sends from a netrc file.
pub fn basic(login: &str, token: &str) -> String {
    use base64::Engine as _;
    let credentials = base64::engine::general_purpose::STANDARD.encode(format!("{login}:{token}"));
    format!("Basic {credentials}")
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(name)
            .map(|value| value.to_str().expect("an ASCII header"))
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("a text body")
    }
}

/// An answer whose body may end with an error, as a download that the server aborts.
pub struct StreamedAnswer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Result<Vec<u8>, axum::Error>,
}

/// Sends the request through the router, without a port; the body may fail.
pub async fn send_streamed(
    router: Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
) -> StreamedAnswer {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .oneshot(builder.body(Body::empty()).expect("a valid request"))
        .await
        .expect("the router answers every request");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes().to_vec());
    StreamedAnswer {
        status,
        headers,
        body,
    }
}

/// Sends a `GET` through the router and returns the response as soon as it starts, without
/// reading its body.
pub async fn start(router: Router, uri: &str) -> axum::response::Response {
    router
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("a valid request"),
        )
        .await
        .expect("the router answers every request")
}

/// Sends the request through the router; the body must be readable.
pub async fn send(router: Router, method: Method, uri: &str, headers: &[(&str, &str)]) -> Answer {
    let answer = send_streamed(router, method, uri, headers).await;
    Answer {
        status: answer.status,
        headers: answer.headers,
        body: answer.body.expect("a readable body"),
    }
}

/// Sends the request through the router of the server, without a port.
pub async fn request(
    server: &TestServer,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
) -> Answer {
    send(server.router(), method, uri, headers).await
}

pub async fn get(server: &TestServer, uri: &str) -> Answer {
    request(server, Method::GET, uri, &[]).await
}

/// Kills the server when the test ends, also when it panics.
pub struct Server(pub Child);

impl Drop for Server {
    fn drop(&mut self) {
        // Already stopped after a graceful shutdown; then both calls do nothing
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The port of the `listening` log line, which ends with the address `<ip>:<port>`.
pub fn listening_port(stderr: ChildStderr) -> u16 {
    let line = BufReader::new(stderr)
        .lines()
        .map_while(Result::ok)
        .find(|line| line.contains("listening"))
        .expect("the server logs that it listens");
    let (_, rest) = line.rsplit_once(':').expect("the line has the address");
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("the address has a port")
}

/// Runs `speichr <args>` with exactly the given environment.
pub fn speichr_with_env(env: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_speichr"))
        .env_clear()
        .envs(env.iter().copied())
        .args(args)
        .output()
        .expect("speichr starts")
}

/// A `POST` with the headers and the raw body, through the router.
pub async fn post_raw(
    server: &TestServer,
    uri: &str,
    headers: &[(&str, &str)],
    content_type: Option<&str>,
    body: &str,
) -> Answer {
    let mut builder = Request::builder().method(Method::POST).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let response = server
        .router()
        .oneshot(
            builder
                .body(Body::from(body.to_string()))
                .expect("a valid request"),
        )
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

/// A `POST` of JSON as an admin with a session and the origin of the UI.
pub async fn admin_post(server: &TestServer, uri: &str, body: Option<Value>) -> Answer {
    let cookie = server.admin_session("admin").await;
    let origin = server.url();
    let text = body.map_or_else(String::new, |body| body.to_string());
    let content_type = (!text.is_empty()).then_some("application/json");
    post_raw(
        server,
        uri,
        &[("cookie", &cookie), ("origin", &origin)],
        content_type,
        &text,
    )
    .await
}

pub fn expect(answer: &Answer, status: StatusCode) {
    assert_eq!(answer.status, status, "{}", answer.text());
}

/// The `201` of a new secret: it must not be cached.
pub fn expect_issued(answer: &Answer) {
    expect(answer, StatusCode::CREATED);
    assert_eq!(answer.header("cache-control"), Some("no-store"));
}

/// Creates a device with a read and a write token.
pub async fn create_device(server: &TestServer, name: &str) -> admin::CreatedDevice {
    let answer = admin_post(
        server,
        admin::DEVICES,
        Some(json!({ "name": name, "write": true })),
    )
    .await;
    expect_issued(&answer);
    serde_json::from_slice(&answer.body).expect("a created device")
}

/// The token of the scope in the answer of a new device.
pub fn token_of(created: &admin::CreatedDevice, scope: admin::TokenScope) -> &admin::IssuedToken {
    created
        .tokens
        .iter()
        .find(|token| token.scope == scope)
        .expect("the device has a token of that scope")
}
