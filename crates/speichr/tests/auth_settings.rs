//! The `auth` settings through the real binary: the checks at startup.

mod common;

use std::process::Command;

use common::speichr_with_env as speichr;

const ENABLED: (&str, &str) = ("SPEICHR_AUTH__ENABLED", "true");
const PUBLIC_URL: (&str, &str) = ("SPEICHR_AUTH__PUBLIC_URL", "https://cache.example.org");
const ISSUER: (&str, &str) = (
    "SPEICHR_AUTH__ISSUER",
    "https://auth.example.org/application/o/speichr/",
);
const CLIENT_ID: (&str, &str) = ("SPEICHR_AUTH__CLIENT_ID", "speichr");
const CLIENT_SECRET: (&str, &str) = ("SPEICHR_AUTH__CLIENT_SECRET", "s3cret");
const LOOPBACK: (&str, &str) = ("SPEICHR_LOCAL__ADDRESS", "127.0.0.1");

#[test]
fn the_server_does_not_start_with_invalid_auth_settings_and_names_the_setting() {
    let cases = [
        (
            "enabled without public_url",
            vec![ENABLED],
            "auth.public_url is not set",
        ),
        (
            "enabled without issuer",
            vec![ENABLED, PUBLIC_URL],
            "auth.issuer is not set",
        ),
        (
            "enabled without client id",
            vec![ENABLED, PUBLIC_URL, ISSUER],
            "auth.client_id is not set",
        ),
        (
            "enabled without client secret",
            vec![ENABLED, PUBLIC_URL, ISSUER, CLIENT_ID],
            "auth.client_secret is not set",
        ),
        (
            "public_url that is no URL",
            vec![("SPEICHR_AUTH__PUBLIC_URL", "cache")],
            "auth.public_url `cache`",
        ),
        (
            "public_url with a path",
            vec![(
                "SPEICHR_AUTH__PUBLIC_URL",
                "https://cache.example.org/speichr",
            )],
            "auth.public_url `https://cache.example.org/speichr`",
        ),
        (
            "issuer over http on another host",
            vec![
                ENABLED,
                PUBLIC_URL,
                ("SPEICHR_AUTH__ISSUER", "http://auth.example.org/"),
                CLIENT_ID,
                CLIENT_SECRET,
            ],
            "auth.issuer `http://auth.example.org/`",
        ),
        (
            "no session hours",
            vec![("SPEICHR_AUTH__SESSION_HOURS", "0")],
            "auth.session_hours `0`",
        ),
        (
            "more than 720 session hours",
            vec![("SPEICHR_AUTH__SESSION_HOURS", "721")],
            "auth.session_hours `721`",
        ),
        (
            "dev_user on a listen address that is not loopback",
            vec![("SPEICHR_AUTH__DEV_USER", "dev")],
            "auth.dev_user `dev`",
        ),
    ];
    let data = tempfile::tempdir().expect("a temporary directory");
    let data_dir = data.path().display().to_string();

    for (name, env, expected) in cases {
        let output = speichr(
            &env,
            &["--local-data-dir", &data_dir, "--local-port", "0", "serve"],
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: started");
        assert!(
            stderr.contains(expected),
            "{name}: {expected:?} not in: {stderr}"
        );
    }
    assert!(
        !data.path().join("signing.key").exists(),
        "a start that fails on an auth setting generated the signing key"
    );
}

#[test]
fn the_server_starts_with_complete_auth_settings_and_a_loopback_dev_user() {
    let data = tempfile::tempdir().expect("a temporary directory");
    let data_dir = data.path().display().to_string();
    let complete = [ENABLED, PUBLIC_URL, ISSUER, CLIENT_ID, CLIENT_SECRET];
    let dev_user = [LOOPBACK, ("SPEICHR_AUTH__DEV_USER", "dev")];

    for env in [&complete[..], &dev_user[..]] {
        let mut server = Command::new(env!("CARGO_BIN_EXE_speichr"))
            .env_clear()
            .envs(env.iter().copied())
            .args(["--local-data-dir", &data_dir, "--local-port", "0", "serve"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("speichr starts");
        let stderr = server.stderr.take().expect("a piped stderr");
        let server = common::Server(server);
        // Reaching the `listening` line shows that the settings passed
        common::listening_port(stderr);
        drop(server);
    }
}
