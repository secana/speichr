//! The post-build hook must never fail a build: it exits 0 whatever happens, and says in one
//! line on stderr why it queued nothing.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use crate::common::{Fixture, agent_command, closed_server_url, new_store_path};
use speichr_agent::daemon::{Daemon, Runtime};
use speichr_agent::hook::{self, Timeouts};

async fn run_hook(socket: &Path, out_paths: Option<&str>) -> Output {
    let mut settings = Fixture::new().settings("http://unused.invalid", "unused");
    settings.socket_path = socket.to_path_buf();
    let mut command = agent_command(&settings);
    command.arg("hook").env("DRV_PATH", "/nix/store/x.drv");
    if let Some(paths) = out_paths {
        command.env("OUT_PATHS", paths);
    }
    command.output().await.expect("speichr-agent starts")
}

/// A daemon that answers every request line with `answer`, in a thread of its own.
fn fake_daemon(socket: &Path, answer: &'static str) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("a free socket path");
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the hook connects");
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .expect("the hook sends a line");
        (&stream)
            .write_all(answer.as_bytes())
            .expect("the hook reads the answer");
    })
}

#[tokio::test]
async fn the_hook_exits_successfully_and_warns_when_it_cannot_queue() {
    let fixture = Fixture::new();
    let store_path = "/nix/store/9wr3gaww7d6rg7dx43qaicpxagmv8x4l-hello-2.12.3";
    let socket = |name: &str| fixture.path(name);
    let stale = socket("stale.sock");
    drop(UnixListener::bind(&stale).expect("a free socket path"));
    let garbage = socket("garbage.sock");
    let garbage_daemon = fake_daemon(&garbage, "this is not json\n");
    let refusing = socket("refusing.sock");
    let refusing_daemon = fake_daemon(&refusing, "{\"error\":\"no way\"}\n");

    let rows = [
        (
            "no daemon",
            socket("missing.sock"),
            Some(store_path),
            "cannot connect",
        ),
        (
            "socket file nobody listens on",
            stale,
            Some(store_path),
            "cannot connect",
        ),
        (
            "OUT_PATHS unset",
            socket("unset.sock"),
            None,
            "OUT_PATHS is empty",
        ),
        (
            "OUT_PATHS empty",
            socket("empty.sock"),
            Some("  "),
            "OUT_PATHS is empty",
        ),
        (
            "OUT_PATHS invalid",
            socket("invalid.sock"),
            Some("not-a-path"),
            "invalid OUT_PATHS",
        ),
        (
            "daemon answers garbage",
            garbage,
            Some(store_path),
            "something else",
        ),
        (
            "daemon refuses the paths",
            refusing,
            Some(store_path),
            "no way",
        ),
    ];

    for (name, socket, out_paths, warning) in rows {
        let output = run_hook(&socket, out_paths).await;
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "{name}: exit status {}",
            output.status
        );
        assert!(
            stderr.starts_with("speichr-agent hook: not queued: ") && stderr.contains(warning),
            "{name}: {stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
    }
    garbage_daemon.join().expect("the fake daemon finishes");
    refusing_daemon.join().expect("the fake daemon finishes");
}

#[tokio::test]
async fn the_hook_queues_the_built_paths_at_the_running_daemon() {
    let fixture = Fixture::new();
    let settings = fixture.settings(&closed_server_url(), "unused");
    let daemon = Daemon::start(&settings, Runtime::system())
        .await
        .expect("the daemon starts");
    let first = new_store_path().await;
    let second = new_store_path().await;

    let output = run_hook(&settings.socket_path, Some(&format!("{first} {second}"))).await;

    assert!(output.status.success());
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = daemon.agent().status().await.expect("the status");
    assert_eq!(report.queue_length, 2);
    for path in [&first, &second] {
        assert!(
            fixture.gcroots().join(path.basename()).exists(),
            "{path} has no GC root"
        );
    }
    daemon.shutdown().await;
}

#[test]
fn a_daemon_that_does_not_answer_is_given_up_on_after_the_total_timeout() {
    let fixture = Fixture::new();
    let socket = fixture.path("silent.sock");
    let listener = UnixListener::bind(&socket).expect("a free socket path");
    let timeouts = Timeouts {
        connect: Duration::from_millis(100),
        total: Duration::from_millis(300),
    };

    let result = hook::queue(
        &socket,
        Some("/nix/store/9wr3gaww7d6rg7dx43qaicpxagmv8x4l-hello-2.12.3"),
        timeouts,
    );

    let problem = result.expect_err("nobody answers");
    assert!(problem.contains("no answer"), "{problem}");
    drop(listener);
}
