//! The `upstream` settings through the real binary: list parsing and the checks at startup.

use std::process::{Command, Output};

/// Runs `speichr <args>` with exactly the given environment.
fn speichr(env: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_speichr"))
        .env_clear()
        .envs(env.iter().copied())
        .args(args)
        .output()
        .expect("speichr starts")
}

fn config_show(env: &[(&str, &str)], flags: &[&str]) -> String {
    let output = speichr(env, &[flags, &["config", "show"]].concat());
    assert!(
        output.status.success(),
        "config show failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn upstream_line<'a>(output: &'a str, field: &str) -> Option<&'a str> {
    let mut in_section = false;
    for line in output.lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = name == "upstream";
        } else if in_section && line.starts_with(&format!("{field} = ")) {
            return Some(line);
        }
    }
    None
}

#[test]
fn upstream_lists_are_comma_separated_and_default_to_cache_nixos_org() {
    let cases = [
        (
            "default",
            vec![],
            vec![],
            "urls = [\"https://cache.nixos.org\"] # source: default",
        ),
        (
            "environment",
            vec![(
                "SPEICHR_UPSTREAM__URLS",
                "https://a.example, https://b.example",
            )],
            vec![],
            "urls = [\"https://a.example\", \"https://b.example\"] # source: env",
        ),
        (
            "flag",
            vec![],
            vec!["--upstream-urls", "https://c.example,https://d.example"],
            "urls = [\"https://c.example\", \"https://d.example\"] # source: cli",
        ),
        (
            "empty environment value disables pull-through",
            vec![("SPEICHR_UPSTREAM__URLS", "")],
            vec![],
            "urls = [] # source: env",
        ),
    ];

    for (name, env, flags, expected) in cases {
        let output = config_show(&env, &flags);

        assert_eq!(upstream_line(&output, "urls"), Some(expected), "{name}");
    }
}

#[test]
fn the_server_does_not_start_with_an_invalid_upstream_url_or_key_and_names_it() {
    let cases = [
        (
            "URL without scheme",
            ("SPEICHR_UPSTREAM__URLS", "cache.example"),
            "cache.example",
        ),
        (
            "URL with an unsupported scheme",
            ("SPEICHR_UPSTREAM__URLS", "ftp://cache.example"),
            "ftp://cache.example",
        ),
        (
            "second URL invalid",
            (
                "SPEICHR_UPSTREAM__URLS",
                "https://cache.nixos.org,not a url",
            ),
            "not a url",
        ),
        (
            "plain http to a host that is not local",
            ("SPEICHR_UPSTREAM__URLS", "http://cache.example"),
            "http://cache.example",
        ),
        (
            "no concurrent requests allowed",
            ("SPEICHR_UPSTREAM__MAX_CONCURRENT_REQUESTS", "0"),
            "upstream.max_concurrent_requests",
        ),
        (
            "zero connect timeout",
            ("SPEICHR_UPSTREAM__CONNECT_TIMEOUT_SECONDS", "0"),
            "upstream.connect_timeout_seconds",
        ),
        (
            "zero read timeout",
            ("SPEICHR_UPSTREAM__READ_TIMEOUT_SECONDS", "0"),
            "upstream.read_timeout_seconds",
        ),
        (
            "negative TTL beyond a year",
            (
                "SPEICHR_UPSTREAM__NEGATIVE_TTL_SECONDS",
                "99999999999999999",
            ),
            "99999999999999999",
        ),
        (
            "URLs without keys",
            ("SPEICHR_UPSTREAM__PUBLIC_KEYS", ""),
            "no narinfo could be verified",
        ),
        (
            "key without a name",
            ("SPEICHR_UPSTREAM__PUBLIC_KEYS", "AAAA"),
            "AAAA",
        ),
        (
            "key with invalid base64",
            ("SPEICHR_UPSTREAM__PUBLIC_KEYS", "cache-1:!!!"),
            "cache-1:!!!",
        ),
    ];
    let data = tempfile::tempdir().expect("a temporary directory");
    let data_dir = data.path().display().to_string();

    for (name, variable, value) in cases {
        let output = speichr(
            &[variable],
            &["--local-data-dir", &data_dir, "--local-port", "0", "serve"],
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: started");
        assert!(stderr.contains(value), "{name}: {value:?} not in: {stderr}");
    }
    assert!(
        !data.path().join("signing.key").exists(),
        "a start that fails on an upstream setting generated the signing key"
    );
}
