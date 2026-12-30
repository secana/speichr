//! The settings sources, tested by running the real binary with an exact environment: the process
//! environment cannot be changed in a test (`unsafe_code = "forbid"`).

use std::io::Write;
use std::process::{Command, Output};

use speichr_agent::settings::{
    AgentSettings, ConfigFile, ConfigOrigin, SettingsError, SettingsFile, load,
};
use tempfile::NamedTempFile;

/// Runs `speichr-agent <flags> config show` with exactly `env`; `toml`, if any, is the file that
/// `-c` names.
fn config_show(toml: Option<&str>, env: &[(&str, &str)], flags: &[&str]) -> Output {
    let mut file = NamedTempFile::new().expect("a temporary file");
    let mut command = Command::new(env!("CARGO_BIN_EXE_speichr-agent"));
    command.env_clear().envs(env.iter().copied());
    if let Some(toml) = toml {
        file.write_all(toml.as_bytes()).expect("a writable file");
        command.arg("-c").arg(file.path());
    }
    command
        .args(flags)
        .args(["config", "show"])
        .output()
        .expect("speichr-agent starts")
}

fn line<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    output
        .lines()
        .find(|line| line.starts_with(&format!("{key} = ")))
}

#[test]
fn a_later_source_overrides_an_earlier_one_and_config_show_names_it() {
    let toml = "batch_size = 100\n";
    let cases = [
        (
            "default",
            None,
            &[][..],
            &[][..],
            "batch_size = 500 # source: default",
        ),
        (
            "toml",
            Some(toml),
            &[],
            &[],
            "batch_size = 100 # source: toml",
        ),
        (
            "env over toml",
            Some(toml),
            &[("SPEICHR_AGENT_BATCH_SIZE", "200")],
            &[],
            "batch_size = 200 # source: env",
        ),
        (
            "cli over env",
            Some(toml),
            &[("SPEICHR_AGENT_BATCH_SIZE", "200")],
            &["--batch-size", "300"],
            "batch_size = 300 # source: cli",
        ),
    ];

    for (name, file, env, flags, expected) in cases {
        let output = config_show(file, env, flags);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(line(&stdout, "batch_size"), Some(expected), "{name}");
    }
}

#[test]
fn unknown_keys_and_invalid_values_fail_and_the_error_names_key_and_source() {
    let cases = [
        (
            "unknown key in the file",
            Some("batchsize = 3\n"),
            &[][..],
            "batchsize",
        ),
        (
            "unknown variable",
            None,
            &[("SPEICHR_AGENT_BATCHSIZE", "3")][..],
            "SPEICHR_AGENT_BATCHSIZE",
        ),
        (
            "value of the wrong type",
            None,
            &[("SPEICHR_AGENT_BATCH_SIZE", "many")][..],
            "SPEICHR_AGENT_BATCH_SIZE",
        ),
    ];

    for (name, file, env, expected) in cases {
        let output = config_show(file, env, &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(!output.status.success(), "{name}");
        assert!(stderr.contains(expected), "{name}: {stderr}");
    }
}

#[test]
fn a_settings_file_that_is_missing_fails_unless_it_is_the_built_in_default() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let present = dir.path().join("config.toml");
    std::fs::write(&present, "batch_size = 100\n").expect("a writable file");
    let missing = dir.path().join("missing.toml");
    let file = |path: &std::path::Path, origin| ConfigFile {
        path: path.to_path_buf(),
        origin,
    };
    let cases = [
        (
            "default file present",
            file(&present, ConfigOrigin::BuildTime),
            Ok((
                100,
                SettingsFile::Read(file(&present, ConfigOrigin::BuildTime)),
            )),
        ),
        (
            "default file missing",
            file(&missing, ConfigOrigin::BuildTime),
            Ok((
                500,
                SettingsFile::Missing(file(&missing, ConfigOrigin::BuildTime)),
            )),
        ),
        (
            "file of the flag missing",
            file(&missing, ConfigOrigin::Flag),
            Err(missing.display().to_string()),
        ),
        (
            "file of the variable missing",
            file(&missing, ConfigOrigin::Variable),
            Err(missing.display().to_string()),
        ),
    ];

    for (name, config_file, expected) in cases {
        let loaded = match load(Some(config_file), None) {
            Ok(loaded) => Ok((AgentSettings::from(&loaded.prov).batch_size.0, loaded.file)),
            Err(SettingsError::Read { path, .. }) => Err(path),
            Err(other) => panic!("{name}: {other}"),
        };

        assert_eq!(loaded, expected, "{name}");
    }
}

#[test]
fn the_settings_file_comes_from_the_flag_before_the_variable_and_config_show_names_it() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let by_flag = dir.path().join("flag.toml");
    let by_variable = dir.path().join("variable.toml");
    std::fs::write(&by_flag, "batch_size = 100\n").expect("a writable file");
    std::fs::write(&by_variable, "batch_size = 200\n").expect("a writable file");
    let flag = by_flag.to_str().expect("a UTF-8 path");
    let variable = by_variable.to_str().expect("a UTF-8 path");
    let cases = [
        (
            "flag",
            vec!["-c", flag],
            vec![],
            format!("# config file: {flag} (-c/--config)"),
            "batch_size = 100 # source: toml",
        ),
        (
            "variable",
            vec![],
            vec![("SPEICHR_AGENT_CONFIG_FILE", variable)],
            format!("# config file: {variable} (SPEICHR_AGENT_CONFIG_FILE)"),
            "batch_size = 200 # source: toml",
        ),
        (
            "flag over variable",
            vec!["-c", flag],
            vec![("SPEICHR_AGENT_CONFIG_FILE", variable)],
            format!("# config file: {flag} (-c/--config)"),
            "batch_size = 100 # source: toml",
        ),
        (
            "none",
            vec![],
            // Not a setting, and no file at run time
            vec![("SPEICHR_AGENT_COMPTIME__CONFIG_FILE", "/nonexistent")],
            "# config file: none".to_string(),
            "batch_size = 500 # source: default",
        ),
    ];

    for (name, flags, env, header, batch_size) in cases {
        let output = config_show(None, &env, &flags);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert_eq!(stdout.lines().next(), Some(header.as_str()), "{name}");
        assert_eq!(line(&stdout, "batch_size"), Some(batch_size), "{name}");
    }
}

#[test]
fn a_plain_http_url_is_accepted_only_for_loopback_hosts() {
    let cases = [
        ("https anywhere", "https://cache.example.org", true),
        ("localhost", "http://localhost:8080", true),
        ("IPv4 loopback", "http://127.0.0.1:8080", true),
        ("IPv6 loopback", "http://[::1]:8080", true),
        ("another host", "http://cache.example.org", false),
        (
            "a host that starts like localhost",
            "http://localhost.example.org",
            false,
        ),
        ("another address", "http://192.0.2.1", false),
    ];

    for (name, url, accepted) in cases {
        let settings = AgentSettings {
            server_url: Some(url.to_string()),
            ..AgentSettings::default()
        };

        assert_eq!(settings.server_url().is_ok(), accepted, "{name}");
    }
}
