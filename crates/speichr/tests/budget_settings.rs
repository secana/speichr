//! The `budget` settings through the real binary: plain integers and the checks at startup.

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

#[test]
fn the_budget_takes_a_plain_number_of_bytes() {
    let output = speichr(
        &[("SPEICHR_BUDGET__UPSTREAM_MAX_BYTES", "1048576")],
        &["config", "show"],
    );

    let shown = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(output.status.success(), "config show failed");
    assert!(
        shown.contains("upstream_max_bytes = 1048576 # source: env"),
        "not in:\n{shown}"
    );
}

#[test]
fn the_server_does_not_start_with_an_invalid_budget_and_names_the_setting_and_value() {
    let cases = [
        (
            "no bytes allowed",
            ("SPEICHR_BUDGET__UPSTREAM_MAX_BYTES", "0"),
            "budget.upstream_max_bytes `0`",
        ),
        (
            "more bytes than a database can sum",
            ("SPEICHR_BUDGET__UPSTREAM_MAX_BYTES", "18446744073709551615"),
            "budget.upstream_max_bytes `18446744073709551615`",
        ),
        (
            "a size with a unit",
            ("SPEICHR_BUDGET__UPSTREAM_MAX_BYTES", "20GiB"),
            "20GiB",
        ),
        (
            "no bytes for own builds",
            ("SPEICHR_BUDGET__OWN_MAX_BYTES", "0"),
            "budget.own_max_bytes `0`",
        ),
        (
            "start at zero percent",
            ("SPEICHR_BUDGET__START_PERCENT", "0"),
            "budget.start_percent `0`",
        ),
        (
            "start above the limit",
            ("SPEICHR_BUDGET__START_PERCENT", "101"),
            "budget.start_percent `101`",
        ),
        (
            "target above the start",
            ("SPEICHR_BUDGET__TARGET_PERCENT", "95"),
            "budget.target_percent `95`",
        ),
        (
            "zero check interval",
            ("SPEICHR_BUDGET__CHECK_INTERVAL_SECONDS", "0"),
            "budget.check_interval_seconds `0`",
        ),
        (
            "zero flush interval",
            ("SPEICHR_BUDGET__ACCESS_FLUSH_SECONDS", "0"),
            "budget.access_flush_seconds `0`",
        ),
        (
            "flush interval beyond a year",
            ("SPEICHR_BUDGET__ACCESS_FLUSH_SECONDS", "99999999999"),
            "budget.access_flush_seconds `99999999999`",
        ),
        (
            "zero retention",
            ("SPEICHR_BUDGET__NARINFO_RETENTION_DAYS", "0"),
            "budget.narinfo_retention_days `0`",
        ),
        (
            "retention beyond ten years",
            ("SPEICHR_BUDGET__NARINFO_RETENTION_DAYS", "99999999"),
            "budget.narinfo_retention_days `99999999`",
        ),
    ];
    let data = tempfile::tempdir().expect("a temporary directory");
    let data_dir = data.path().display().to_string();

    for (name, variable, expected) in cases {
        let output = speichr(
            &[variable],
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
        "a start that fails on a budget setting generated the signing key"
    );
}
