//! The `upload` settings through the real binary: defaults and the checks at startup.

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
fn the_upload_limits_default_to_8_gib_zstd_level_3_1000_paths_and_two_minutes_idle() {
    let output = speichr(&[], &["config", "show"]);

    let shown = String::from_utf8(output.stdout).expect("UTF-8 output");
    let section = shown
        .split("\n\n")
        .find(|section| section.starts_with("[upload]"))
        .unwrap_or_else(|| panic!("no [upload] section in:\n{shown}"));
    assert_eq!(
        section.lines().collect::<Vec<_>>(),
        [
            "[upload]",
            "max_nar_size = 8589934592 # source: default",
            "zstd_level = 3 # source: default",
            "max_batch_paths = 1000 # source: default",
            "idle_timeout_seconds = 120 # source: default",
        ]
    );
}

#[test]
fn the_server_does_not_start_with_an_invalid_upload_setting_and_names_it() {
    let cases = [
        (
            "no NAR may be uploaded",
            ("SPEICHR_UPLOAD__MAX_NAR_SIZE", "0"),
            "upload.max_nar_size",
        ),
        (
            "a size that no database column holds",
            ("SPEICHR_UPLOAD__MAX_NAR_SIZE", "9223372036854775808"),
            "upload.max_nar_size",
        ),
        (
            "zstd level below 1",
            ("SPEICHR_UPLOAD__ZSTD_LEVEL", "0"),
            "between 1 and 19",
        ),
        (
            "zstd level above 19",
            ("SPEICHR_UPLOAD__ZSTD_LEVEL", "20"),
            "between 1 and 19",
        ),
        (
            "no path per request",
            ("SPEICHR_UPLOAD__MAX_BATCH_PATHS", "0"),
            "upload.max_batch_paths",
        ),
        (
            "no time to wait for a client",
            ("SPEICHR_UPLOAD__IDLE_TIMEOUT_SECONDS", "0"),
            "upload.idle_timeout_seconds",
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
        assert!(
            stderr.contains(variable.1),
            "{name}: the value {} is not named in: {stderr}",
            variable.1
        );
    }
    assert!(
        !data.path().join("signing.key").exists(),
        "a start that fails on an upload setting generated the signing key"
    );
}
