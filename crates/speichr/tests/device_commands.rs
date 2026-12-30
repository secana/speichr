//! `speichr device` as a client of the admin API: the binary runs against a `TestServer`.

mod common;

use std::process::Output;

use axum::http::{Method, StatusCode};
use common::{request, speichr_with_env};
use speichr::AdminToken;
use speichr::DeviceToken;
use speichr::testing::TestServer;
use speichr_db::TokenScope;

/// Runs `speichr device <args>` with an exact environment.
async fn device_with_env(env: Vec<(String, String)>, args: &[&str]) -> Output {
    let args: Vec<String> = ["device"]
        .into_iter()
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    tokio::task::spawn_blocking(move || {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        speichr_with_env(&env, &args)
    })
    .await
    .expect("the command ran")
}

/// Runs `speichr device <args>` against the server with an exact environment.
async fn device(server: &TestServer, token: Option<&AdminToken>, args: &[&str]) -> Output {
    let mut env = vec![("SPEICHR_ADMIN__SERVER_URL".to_string(), server.url())];
    if let Some(token) = token {
        env.push((
            "SPEICHR_ADMIN__TOKEN".to_string(),
            token.expose().to_string(),
        ));
    }
    device_with_env(env, args).await
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 output")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 output")
}

/// Adds the device with a write token and returns that token.
async fn add(server: &TestServer, admin: &AdminToken, name: &str) -> String {
    let output = device(server, Some(admin), &["add", name, "--write"]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    secret_of(&stdout(&output), "write").to_string()
}

/// The secret on the line `<scope> <secret>`.
fn secret_of<'a>(output: &'a str, scope: &str) -> &'a str {
    output
        .lines()
        .find_map(|line| line.strip_prefix(scope)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no `{scope}` line in {output:?}"))
}

/// The status of the upload API for the device token.
async fn upload_api_status(server: &TestServer, token: &str) -> StatusCode {
    request(
        server,
        Method::GET,
        "/api/v1/device",
        &[("authorization", &format!("Bearer {token}"))],
    )
    .await
    .status
}

#[tokio::test(flavor = "multi_thread")]
async fn add_prints_a_read_token_and_with_write_a_write_token_once() {
    let rows: [(&str, &[&str], &[&str]); 2] = [
        ("read only", &["add", "laptop"], &["read"]),
        (
            "with write",
            &["add", "laptop", "--write"],
            &["read", "write"],
        ),
    ];

    for (row, args, scopes) in rows {
        let server = TestServer::start().await;
        let admin = server.admin_token("ci").await;

        let output = device(&server, Some(&admin), args).await;

        assert!(output.status.success(), "{row}: {}", stderr(&output));
        let printed = stdout(&output);
        assert_eq!(printed.lines().count(), scopes.len(), "{row}: {printed}");
        for (line, scope) in printed.lines().zip(scopes) {
            let secret = secret_of(line, scope);
            assert!(DeviceToken::parse(secret).is_ok(), "{row}: {line}");
        }
        assert!(
            stderr(&output).contains("only once"),
            "{row}: {}",
            stderr(&output)
        );
        let again = device(&server, Some(&admin), args).await;
        assert!(!again.status.success(), "{row}");
        for hint in ["web UI", "speichr device rotate laptop"] {
            assert!(
                stderr(&again).contains(hint),
                "{row}: {hint}: {}",
                stderr(&again)
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn list_shows_each_device_with_its_times_and_never_a_token() {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;
    let token = add(&server, &admin, "server").await;
    add(&server, &admin, "laptop").await;
    let revoked = device(&server, Some(&admin), &["revoke", "server"]).await;
    assert!(revoked.status.success(), "{}", stderr(&revoked));

    let output = device(&server, Some(&admin), &["list"]).await;

    assert!(output.status.success(), "{}", stderr(&output));
    let list = stdout(&output);
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines.len(), 3, "{list}");
    assert!(lines[0].starts_with("NAME"), "{list}");
    assert!(lines[0].contains("LAST USED"), "{list}");
    assert!(lines[1].starts_with("laptop"), "{list}");
    assert!(lines[1].contains("never"), "{list}");
    assert!(lines[2].starts_with("server"), "{list}");
    let revoked_column = lines[0].find("REVOKED").unwrap();
    assert_eq!(&lines[1][revoked_column..], "-", "{list}");
    assert!(lines[2][revoked_column..].starts_with("20"), "{list}");
    assert!(!list.contains(&token), "{list}");
    let created = lines[0].find("CREATED").unwrap();
    assert!(
        lines[1..]
            .iter()
            .all(|line| line[created..].starts_with("20")),
        "{list}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_stops_the_token_and_a_revoked_name_can_be_added_again() {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;
    let token = add(&server, &admin, "laptop").await;

    let output = device(&server, Some(&admin), &["revoke", "laptop"]).await;

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        upload_api_status(&server, &token).await,
        StatusCode::UNAUTHORIZED
    );
    let again = device(&server, Some(&admin), &["revoke", "laptop"]).await;
    assert!(!again.status.success());
    assert!(stderr(&again).contains("laptop"), "{}", stderr(&again));
    let new = add(&server, &admin, "laptop").await;
    assert_ne!(new, token);
    assert_eq!(upload_api_status(&server, &new).await, StatusCode::OK);
}

#[derive(Clone, Copy)]
enum WriteTokens {
    One,
    None,
    Several,
}

#[tokio::test(flavor = "multi_thread")]
async fn rotate_replaces_the_one_write_token_and_asks_for_the_ui_when_there_is_none_or_several() {
    let cases = [
        ("one active write token", WriteTokens::One),
        ("none", WriteTokens::None),
        ("several", WriteTokens::Several),
    ];

    for (name, tokens) in cases {
        let server = TestServer::start().await;
        let admin = server.admin_token("ci").await;
        let first = if matches!(tokens, WriteTokens::None) {
            let added = device(&server, Some(&admin), &["add", "laptop"]).await;
            assert!(added.status.success(), "{name}: {}", stderr(&added));
            String::new()
        } else {
            add(&server, &admin, "laptop").await
        };
        match tokens {
            WriteTokens::One | WriteTokens::None => {}
            WriteTokens::Several => {
                server.add_token("laptop", TokenScope::Write).await;
            }
        }

        let output = device(&server, Some(&admin), &["rotate", "laptop"]).await;

        if !matches!(tokens, WriteTokens::One) {
            assert!(!output.status.success(), "{name}");
            assert_eq!(stdout(&output), "", "{name}");
            let message = stderr(&output);
            assert!(message.contains("web UI"), "{name}: {message}");
            assert!(message.contains("laptop"), "{name}: {message}");
            if matches!(tokens, WriteTokens::None) {
                assert!(message.contains("no write token"), "{name}: {message}");
                let db = server.state().db();
                let device_id = db.list_devices().await.unwrap()[0].id;
                let scopes: Vec<_> = db
                    .tokens_of(device_id)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|token| token.revoked_at.is_none())
                    .map(|token| token.scope)
                    .collect();
                assert_eq!(scopes, [TokenScope::Read], "{name}: no token was added");
            } else {
                assert_eq!(
                    upload_api_status(&server, &first).await,
                    StatusCode::OK,
                    "{name}: nothing changed"
                );
            }
            continue;
        }
        assert!(output.status.success(), "{name}: {}", stderr(&output));
        let second = stdout(&output);
        assert_eq!(second.lines().count(), 1, "{name}: {second}");
        assert!(
            DeviceToken::parse(second.trim_end()).is_ok(),
            "{name}: {second}"
        );
        assert!(
            stderr(&output).contains("only once"),
            "{name}: {}",
            stderr(&output)
        );
        assert_eq!(
            upload_api_status(&server, &first).await,
            StatusCode::UNAUTHORIZED,
            "{name}: the old token"
        );
        assert_eq!(
            upload_api_status(&server, second.trim_end()).await,
            StatusCode::OK,
            "{name}: the new token"
        );
        let list = stdout(&device(&server, Some(&admin), &["list"]).await);
        assert_eq!(list.lines().count(), 2, "{name}: the same device: {list}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rotate_of_a_revoked_or_unknown_name_fails_and_says_to_add_it_again() {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;
    add(&server, &admin, "laptop").await;
    device(&server, Some(&admin), &["revoke", "laptop"]).await;

    for name in ["laptop", "ghost"] {
        let output = device(&server, Some(&admin), &["rotate", name]).await;

        assert!(!output.status.success(), "{name}");
        assert_eq!(stdout(&output), "", "{name}");
        let message = stderr(&output);
        assert!(
            message.contains(&format!("speichr device add {name}")),
            "{name}: {message}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_name_fails_and_names_the_input() {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;

    let output = device(&server, Some(&admin), &["add", "my laptop"]).await;

    assert!(!output.status.success());
    assert!(stderr(&output).contains("my laptop"), "{}", stderr(&output));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_admin_token_is_refused_with_the_status_and_the_url_but_without_the_token() {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;
    let db = server.state().db();
    let revoked = db.all_admin_tokens().await.unwrap();
    db.revoke_admin_token_by_id(revoked[0].id, server.state().clock().now())
        .await
        .unwrap();

    let output = device(&server, Some(&admin), &["list"]).await;

    assert!(!output.status.success());
    assert_eq!(stdout(&output), "");
    let message = stderr(&output);
    assert!(message.contains("401"), "{message}");
    assert!(message.contains(&server.url()), "{message}");
    assert!(!message.contains(admin.expose()), "{message}");
}

/// A row of the URL table: name, settings, and the setting the failure names (`Err`) or success.
type UrlCase<'a> = (&'a str, Vec<(&'a str, &'a str)>, Result<(), &'a str>);

#[tokio::test(flavor = "multi_thread")]
async fn the_server_url_comes_from_the_settings_and_the_admin_token_is_only_sent_over_https_or_loopback()
 {
    let server = TestServer::start().await;
    let admin = server.admin_token("ci").await;
    let live = server.url();
    let port = live.rsplit(':').next().unwrap().to_string();
    let remote = "http://example.com";
    let cases: [UrlCase; 6] = [
        (
            "http on a remote admin.server_url",
            vec![("SPEICHR_ADMIN__SERVER_URL", remote)],
            Err("admin.server_url"),
        ),
        (
            "http on a remote auth.public_url",
            vec![("SPEICHR_AUTH__PUBLIC_URL", remote)],
            Err("auth.public_url"),
        ),
        (
            "a scheme other than http and https",
            vec![("SPEICHR_ADMIN__SERVER_URL", "ftp://127.0.0.1")],
            Err("admin.server_url"),
        ),
        (
            "admin.server_url wins over auth.public_url",
            vec![
                ("SPEICHR_ADMIN__SERVER_URL", live.as_str()),
                ("SPEICHR_AUTH__PUBLIC_URL", remote),
            ],
            Ok(()),
        ),
        (
            "auth.public_url when admin.server_url is not set",
            vec![("SPEICHR_AUTH__PUBLIC_URL", live.as_str())],
            Ok(()),
        ),
        (
            "the loopback address of the server by default",
            vec![("SPEICHR_LOCAL__PORT", port.as_str())],
            Ok(()),
        ),
    ];

    for (name, settings, expected) in cases {
        let mut env: Vec<(String, String)> = settings
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        env.push((
            "SPEICHR_ADMIN__TOKEN".to_string(),
            admin.expose().to_string(),
        ));

        let output = device_with_env(env, &["list"]).await;

        match expected {
            Ok(()) => assert!(output.status.success(), "{name}: {}", stderr(&output)),
            Err(key) => {
                assert!(!output.status.success(), "{name}");
                assert!(stderr(&output).contains(key), "{name}: {}", stderr(&output));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_token_is_checked_before_any_request() {
    // Nobody listens on the discard port, so a request would fail with a connection error
    let unused = "http://127.0.0.1:9".to_string();
    let device_token = DeviceToken::generate().unwrap();
    let cases = [
        ("missing", None),
        ("a device token", Some(device_token.expose().to_string())),
    ];
    for (name, token) in cases {
        let mut env = vec![("SPEICHR_ADMIN__SERVER_URL".to_string(), unused.clone())];
        if let Some(token) = &token {
            env.push(("SPEICHR_ADMIN__TOKEN".to_string(), token.clone()));
        }

        let output = device_with_env(env, &["list"]).await;

        assert!(!output.status.success(), "{name}");
        let message = stderr(&output);
        assert!(message.contains("admin.token"), "{name}: {message}");
        assert!(
            message.contains("speichr user token create"),
            "{name}: {message}"
        );
        assert!(!message.contains("127.0.0.1:9"), "{name}: {message}");
        if let Some(token) = &token {
            assert!(!message.contains(token.as_str()), "{name}: {message}");
        }
    }
}
