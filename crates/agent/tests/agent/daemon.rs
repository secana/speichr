//! The daemon with a real `TestServer`, the real `nix` CLI and real store paths: what a device
//! builds ends up on the server. Needs `nix` on the `PATH` (the dev shell and the CI runner
//! have it).

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::common::{
    Fixture, agent_command, closed_server_url, delete_store_path, new_store_path,
    new_store_path_of_size, new_store_path_referencing, verify_on_server,
};
use chrono::{TimeDelta, TimeZone, Utc};
use speichr::testing::TestServer;
use speichr_agent::ManualClock;
use speichr_agent::commands;
use speichr_agent::daemon::{Daemon, Runtime, build_agent};
use speichr_agent::settings::AgentSettings;
use speichr_agent::socket_client::SocketClient;
use speichr_agent::wire::{Outcome, Request};
use speichr_protocol::StorePath;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

fn full_jitter() -> f64 {
    1.0
}

fn manual_runtime() -> (Arc<ManualClock>, Runtime) {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0)
            .single()
            .expect("a valid date"),
    ));
    let runtime = Runtime {
        clock: clock.clone(),
        jitter: full_jitter,
        ..Runtime::system()
    };
    (clock, runtime)
}

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

#[tokio::test]
async fn a_pushed_path_with_its_references_reaches_the_server_and_leaves_the_queue() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let daemon = Daemon::start(&settings, Runtime::system())
        .await
        .expect("the daemon starts");
    let dependency = new_store_path().await;
    let path = new_store_path_referencing(&dependency).await;

    let output = agent_command(&settings)
        .args(["push", "--wait"])
        .arg(path.to_string())
        .output()
        .await
        .expect("speichr-agent starts");

    assert!(
        output.status.success(),
        "push failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for stored in [&path, &dependency] {
        let verify = verify_on_server(&server, stored).await;
        assert!(
            verify.status.success(),
            "{stored} does not verify: {}",
            String::from_utf8_lossy(&verify.stderr)
        );
    }
    let report = daemon.agent().status().await.expect("the status");
    assert_eq!(report.queue_length, 0);
    assert!(report.last_success_at.is_some());
    assert!(
        std::fs::symlink_metadata(fixture.gcroots().join(path.basename())).is_err(),
        "the GC root of the uploaded path is still there"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn the_queue_survives_a_restart_of_the_daemon() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let working = fixture.settings_for(&server, "laptop").await;
    let mut unreachable = working.clone();
    unreachable.server_url = Some(closed_server_url());
    let path = new_store_path().await;
    let first = Daemon::start(&unreachable, Runtime::system())
        .await
        .expect("the daemon starts");
    commands::push(&unreachable, &[PathBuf::from(path.to_string())], false)
        .await
        .expect("the path is queued");
    first.shutdown().await;

    let second = Daemon::start(&working, Runtime::system())
        .await
        .expect("the daemon starts again");
    let outcome = second.agent().wait(std::slice::from_ref(&path)).await;

    assert_eq!(outcome.expect("the wait")[0].outcome, Outcome::Uploaded);
    let verify = verify_on_server(&server, &path).await;
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    second.shutdown().await;
}

#[tokio::test]
async fn a_path_stays_queued_with_a_growing_wait_while_the_server_is_unreachable() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let mut settings = fixture.settings_for(&server, "laptop").await;
    let token = std::fs::read_to_string(settings.token_file.as_ref().expect("a token file"))
        .expect("the token file");
    settings.server_url = Some(closed_server_url());
    let (clock, runtime) = manual_runtime();
    let agent = build_agent(&settings, runtime).expect("the agent");
    let path = new_store_path().await;
    agent
        .enqueue(std::slice::from_ref(&path))
        .await
        .expect("queued");

    let mut waits = Vec::new();
    let mut attempts_made = Vec::new();
    for _ in 0..3 {
        attempts_made.push(agent.run_due().await.expect("an attempt"));
        let wait = agent.until_next_due().await.expect("the queue");
        waits.push(wait.expect("the path is queued"));
        // Not due yet: the next call does nothing until the clock reaches the wait
        attempts_made.push(agent.run_due().await.expect("no attempt"));
        clock.advance(TimeDelta::from_std(waits[waits.len() - 1]).expect("a small wait"));
    }

    assert_eq!(waits, vec![seconds(5), seconds(10), seconds(20)]);
    assert_eq!(attempts_made, vec![1, 0, 1, 0, 1, 0]);
    let report = agent.status().await.expect("the status");
    assert_eq!(report.queue_length, 1);
    let error = report.last_error.expect("the failure is recorded").message;
    assert!(error.contains("failed"), "{error}");
    assert!(
        !error.contains(token.trim()),
        "the token is in the error: {error}"
    );
}

#[tokio::test]
async fn a_rejected_token_backs_off_for_the_longest_time() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    server.revoke_device("laptop").await;
    let (_, runtime) = manual_runtime();
    let agent = build_agent(&settings, runtime).expect("the agent");
    let path = new_store_path().await;
    agent
        .enqueue(std::slice::from_ref(&path))
        .await
        .expect("queued");

    agent.run_due().await.expect("an attempt");

    assert_eq!(
        agent.until_next_due().await.expect("the queue"),
        Some(seconds(600))
    );
    let error = agent.status().await.expect("the status").last_error;
    assert!(
        error
            .expect("the failure is recorded")
            .message
            .contains("rejected")
    );
}

#[tokio::test]
async fn a_path_the_server_refuses_for_good_fails_the_wait_and_leaves_the_queue() {
    let server = TestServer::builder().max_nar_size(10).start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let daemon = Daemon::start(&settings, Runtime::system())
        .await
        .expect("the daemon starts");
    let path = new_store_path().await;

    let output = agent_command(&settings)
        .args(["push", "--wait"])
        .arg(path.to_string())
        .output()
        .await
        .expect("speichr-agent starts");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&path.to_string()) && stderr.contains("413"),
        "{stderr}"
    );
    assert_eq!(
        daemon.agent().status().await.expect("status").queue_length,
        0
    );
    daemon.shutdown().await;
}

/// One attempt of the queue with two roots, the first of which cannot be uploaded: the other
/// arrives, and the first is reported as failed for good.
async fn assert_only_the_second_root_arrives(
    server: &TestServer,
    agent: &speichr_agent::agent::Agent,
    bad: &StorePath,
    good: &StorePath,
) {
    assert_eq!(agent.run_due().await.expect("an attempt"), 2);

    let outcomes = agent
        .wait(&[bad.clone(), good.clone()])
        .await
        .expect("the wait");
    assert!(
        matches!(outcomes[0].outcome, Outcome::Failed(_)),
        "{outcomes:?}"
    );
    assert_eq!(outcomes[1].outcome, Outcome::Uploaded);
    let verify = verify_on_server(server, good).await;
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    assert_eq!(agent.status().await.expect("status").queue_length, 0);
}

#[tokio::test]
async fn a_root_the_server_refuses_does_not_hold_up_the_other_roots_of_the_attempt() {
    let server = TestServer::builder().max_nar_size(2000).start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let agent = build_agent(&settings, Runtime::system()).expect("the agent");
    let too_large = new_store_path_of_size(8000).await;
    let normal = new_store_path().await;
    agent
        .enqueue(&[too_large.clone(), normal.clone()])
        .await
        .expect("queued");

    assert_only_the_second_root_arrives(&server, &agent, &too_large, &normal).await;
}

#[tokio::test]
async fn a_root_that_left_the_store_does_not_hold_up_the_other_roots_of_the_attempt() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let agent = build_agent(&settings, Runtime::system()).expect("the agent");
    let collected = new_store_path().await;
    let kept = new_store_path().await;
    agent
        .enqueue(&[collected.clone(), kept.clone()])
        .await
        .expect("queued");
    // In production a real GC root keeps a queued path; the test's root is only a link
    delete_store_path(&collected).await;

    assert_only_the_second_root_arrives(&server, &agent, &collected, &kept).await;
}

#[tokio::test]
async fn a_batch_above_the_limit_of_the_server_is_halved_until_it_fits() {
    let server = TestServer::builder().max_batch_paths(1).start().await;
    let fixture = Fixture::new();
    let mut settings = fixture.settings_for(&server, "laptop").await;
    settings.batch_size.0 = 2;
    let agent = build_agent(&settings, Runtime::system()).expect("the agent");
    let dependency = new_store_path().await;
    let path = new_store_path_referencing(&dependency).await;
    agent
        .enqueue(std::slice::from_ref(&path))
        .await
        .expect("queued");

    assert_eq!(agent.run_due().await.expect("an attempt"), 1);

    for stored in [&path, &dependency] {
        let verify = verify_on_server(&server, stored).await;
        assert!(
            verify.status.success(),
            "{}",
            String::from_utf8_lossy(&verify.stderr)
        );
    }
    assert_eq!(agent.status().await.expect("status").queue_length, 0);
}

#[tokio::test]
async fn the_daemon_refuses_a_path_that_is_not_in_the_store() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let daemon = Daemon::start(&settings, Runtime::system())
        .await
        .expect("the daemon starts");
    let missing: StorePath = "/nix/store/00000000000000000000000000000000-speichr-absent"
        .parse()
        .expect("a store path");
    let mut socket = SocketClient::connect(&settings.socket_path)
        .await
        .expect("the socket");

    let error = socket
        .call(&Request::Enqueue(vec![missing]))
        .await
        .expect_err("the path is not in the store");

    assert!(error.to_string().contains("not in the store"), "{error}");
    assert_eq!(
        daemon.agent().status().await.expect("status").queue_length,
        0
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn the_socket_is_private_a_stale_file_is_replaced_and_a_live_socket_is_not() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    drop(std::os::unix::net::UnixListener::bind(&settings.socket_path).expect("a stale socket"));

    let daemon = Daemon::start(&settings, Runtime::system())
        .await
        .expect("a stale socket file is replaced");

    let mode = std::fs::metadata(&settings.socket_path)
        .expect("the socket exists")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let second = Daemon::start(&settings, Runtime::system())
        .await
        .map(drop)
        .expect_err("a second daemon on the same socket");
    assert!(second.to_string().contains("already listens"), "{second}");
    daemon.shutdown().await;
    assert!(
        !settings.socket_path.exists(),
        "the socket file stays after the shutdown"
    );
}

#[tokio::test]
async fn status_reports_the_queue_and_the_device_and_fails_with_a_revoked_token() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let working = fixture.settings_for(&server, "laptop").await;
    let mut unreachable = working.clone();
    unreachable.server_url = Some(closed_server_url());
    // The daemon cannot upload, so the path stays in the queue
    let daemon = Daemon::start(&unreachable, Runtime::system())
        .await
        .expect("the daemon starts");
    let path = new_store_path().await;
    commands::push(&unreachable, &[PathBuf::from(path.to_string())], false)
        .await
        .expect("the path is queued");

    let valid = agent_command(&working)
        .arg("status")
        .output()
        .await
        .expect("starts");

    let text = String::from_utf8_lossy(&valid.stdout);
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    assert!(text.contains("queue: 1 path(s)"), "{text}");
    assert!(text.contains("device: laptop"), "{text}");

    server.revoke_device("laptop").await;
    let revoked = agent_command(&working)
        .arg("status")
        .output()
        .await
        .expect("starts");

    assert!(!revoked.status.success());
    let stderr = String::from_utf8_lossy(&revoked.stderr);
    assert!(stderr.contains("rejected"), "{stderr}");
    daemon.shutdown().await;
    let stopped = agent_command(&working)
        .arg("status")
        .output()
        .await
        .expect("starts");
    assert!(!stopped.status.success());
    assert!(
        String::from_utf8_lossy(&stopped.stderr).contains("cannot connect to the daemon"),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
}

#[tokio::test]
async fn settings_that_cannot_work_fail_the_start_naming_the_setting_or_file() {
    let fixture = Fixture::new();
    let valid = fixture.settings("http://127.0.0.1:1", "speichr_secret-token");
    let malformed_token = fixture.path("malformed-token");
    std::fs::write(&malformed_token, "speichr_secret token\n").expect("a token file");
    let with = |change: &dyn Fn(&mut AgentSettings)| {
        let mut settings = valid.clone();
        change(&mut settings);
        settings
    };
    let cases = [
        (
            "no server_url",
            with(&|s| s.server_url = None),
            "server_url",
        ),
        (
            "bad server_url",
            with(&|s| s.server_url = Some("ftp://x".into())),
            "server_url",
        ),
        (
            "http to a host that is not loopback",
            with(&|s| s.server_url = Some("http://cache.example.org".into())),
            "unencrypted",
        ),
        (
            "no token_file",
            with(&|s| s.token_file = None),
            "token_file",
        ),
        (
            "missing token file",
            with(&|s| s.token_file = Some(fixture.path("no-such-token"))),
            "no-such-token",
        ),
        (
            "malformed token file",
            with(&|s| s.token_file = Some(malformed_token.clone())),
            "malformed-token",
        ),
        (
            "zero parallelism",
            with(&|s| s.parallelism.0 = 0),
            "parallelism",
        ),
        (
            "batch_size too large",
            with(&|s| s.batch_size.0 = 1001),
            "batch_size",
        ),
        (
            "backoff max below initial",
            with(&|s| s.backoff_max_seconds.0 = 1),
            "backoff_max_seconds",
        ),
    ];

    for (name, settings, expected) in cases {
        let error = build_agent(&settings, Runtime::system())
            .map(drop)
            .expect_err(name)
            .to_string();

        assert!(error.contains(expected), "{name}: {error}");
        assert!(
            !error.contains("secret"),
            "{name}: the token is in the error: {error}"
        );
    }
}

#[tokio::test]
async fn a_request_line_that_is_too_long_is_answered_once_and_the_connection_is_closed() {
    let server = TestServer::start().await;
    let fixture = Fixture::new();
    let settings = fixture.settings_for(&server, "laptop").await;
    let runtime = Runtime {
        max_line_bytes: 64,
        ..Runtime::system()
    };
    let daemon = Daemon::start(&settings, runtime)
        .await
        .expect("the daemon starts");
    let mut stream = UnixStream::connect(&settings.socket_path)
        .await
        .expect("the socket");
    // More than the limit, then a newline, and the write side stays open: without the limit
    // the daemon would read the whole line, answer "invalid request" and keep the connection
    let mut line = vec![b'x'; 100];
    line.push(b'\n');
    stream.write_all(&line).await.expect("the daemon reads");

    let mut answer = String::new();
    // A daemon that keeps the connection open fails the test instead of hanging it
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut answer))
        .await
        .expect("the daemon closes the connection")
        .expect("the answer is read");

    assert!(answer.contains("at most 64 bytes"), "{answer}");
    assert_eq!(answer.lines().count(), 1, "{answer}");
    daemon.shutdown().await;
}
