use std::io::Write;
use std::process::{Command, Output};

use tempfile::NamedTempFile;

/// Where the TOML file of a run comes from.
#[derive(Clone, Copy)]
enum File<'a> {
    None,
    Flag(&'a str),
    EnvVar(&'a str),
}

/// Runs `speichr <flags> config show` with exactly the given environment and
/// the TOML file, if any, passed as `-c` or as `SPEICHR_CONFIG_FILE`. Returns
/// the output and the path of the TOML file.
fn run(file: File<'_>, env: &[(&str, &str)], flags: &[&str]) -> (Output, String) {
    let mut temp = NamedTempFile::new().expect("a temporary file");
    let path = temp.path().display().to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_speichr"));
    command.env_clear().envs(env.iter().copied());
    match file {
        File::None => {}
        File::Flag(toml) => {
            temp.write_all(toml.as_bytes()).expect("a writable file");
            command.arg("-c").arg(temp.path());
        }
        File::EnvVar(toml) => {
            temp.write_all(toml.as_bytes()).expect("a writable file");
            command.env("SPEICHR_CONFIG_FILE", temp.path());
        }
    }
    let output = command
        .args(flags)
        .args(["config", "show"])
        .output()
        .expect("speichr starts");
    (output, path)
}

/// What `config show` prints; the run must succeed.
fn config_show(file: File<'_>, env: &[(&str, &str)], flags: &[&str]) -> String {
    let (output, _) = run(file, env, flags);

    assert!(
        output.status.success(),
        "config show failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// The line of `field` in `[section]`, for example `port = 8080 # source: default`.
fn line<'a>(output: &'a str, section: &str, field: &str) -> Option<&'a str> {
    let mut in_section = false;
    for line in output.lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = name == section;
        } else if in_section && line.starts_with(&format!("{field} = ")) {
            return Some(line);
        }
    }
    None
}

#[test]
fn a_later_source_overrides_an_earlier_one_and_config_show_names_it() {
    let toml = "[local]\nport = 8081\n";
    let cases = [
        (
            "default",
            File::None,
            &[][..],
            &[][..],
            "port = 8080 # source: default",
        ),
        (
            "toml by flag",
            File::Flag(toml),
            &[],
            &[],
            "port = 8081 # source: toml",
        ),
        (
            "toml by SPEICHR_CONFIG_FILE",
            File::EnvVar(toml),
            &[],
            &[],
            "port = 8081 # source: toml",
        ),
        (
            "env over toml",
            File::Flag(toml),
            &[("SPEICHR_LOCAL__PORT", "8082")],
            &[],
            "port = 8082 # source: env",
        ),
        (
            "cli over env",
            File::Flag(toml),
            &[("SPEICHR_LOCAL__PORT", "8082")],
            &["--local-port", "8083"],
            "port = 8083 # source: cli",
        ),
    ];

    for (name, file, env, flags, expected) in cases {
        let output = config_show(file, env, flags);

        assert_eq!(line(&output, "local", "port"), Some(expected), "{name}");
    }
}

#[test]
fn unknown_keys_and_invalid_values_fail_and_the_error_names_key_and_source() {
    let cases = [
        (
            "unknown key in the file",
            File::Flag("[local]\nprot = 9001\n"),
            &[][..],
            &[][..],
            vec!["local.prot", "{file}"],
        ),
        (
            "unknown section in the file",
            File::Flag("[loacl]\nport = 9001\n"),
            &[],
            &[],
            vec!["loacl", "{file}"],
        ),
        (
            "unknown key of a section that is off",
            File::Flag("[s3]\nenable = true\n"),
            &[],
            &[],
            vec!["s3.enable", "{file}"],
        ),
        (
            "unknown environment variable",
            File::None,
            &[("SPEICHR_LOCAL__PROT", "9001")],
            &[],
            vec!["SPEICHR_LOCAL__PROT"],
        ),
        (
            "misspelled separator in an environment variable",
            File::None,
            &[("SPEICHR_LOCAL_PORT", "9001")],
            &[],
            vec!["SPEICHR_LOCAL_PORT"],
        ),
        (
            "invalid value of an environment variable",
            File::None,
            &[("SPEICHR_LOCAL__PORT", "http")],
            &[],
            vec!["SPEICHR_LOCAL__PORT", "http"],
        ),
        (
            "secret given as a flag",
            File::None,
            &[],
            &["--postgresql-pwd", "x"],
            vec!["--postgresql-pwd"],
        ),
        (
            "auth client secret given as a flag",
            File::None,
            &[],
            &["--auth-client-secret", "x"],
            vec!["--auth-client-secret"],
        ),
        (
            "admin token given as a flag",
            File::None,
            &[],
            &["--admin-token", "x"],
            vec!["--admin-token"],
        ),
    ];

    for (name, file, env, flags, expected) in cases {
        let (output, path) = run(file, env, flags);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: succeeded");
        for part in expected {
            let part = part.replace("{file}", &path);
            assert!(stderr.contains(&part), "{name}: {part:?} not in: {stderr}");
        }
    }
}

/// Variables with the prefix that other programs of the same environment own are not settings.
#[test]
fn variables_of_build_time_values_and_of_the_agent_are_not_unknown_settings() {
    let cases = [
        ("build time", vec![("SPEICHR_COMPTIME__DATA_DIR", "/x")]),
        (
            "the agent",
            vec![
                ("SPEICHR_AGENT_SERVER_URL", "https://cache.example.org"),
                ("SPEICHR_AGENT_CONFIG_FILE", "/etc/speichr-agent.toml"),
            ],
        ),
    ];

    for (name, env) in cases {
        let output = config_show(File::None, &env, &[]);

        assert!(line(&output, "local", "port").is_some(), "{name}");
    }
}

#[test]
fn secrets_are_masked_and_unset_values_are_left_out() {
    let output = config_show(
        File::None,
        &[
            ("SPEICHR_POSTGRESQL__PWD", "hunter2"),
            ("SPEICHR_S3__SECRET_KEY", "s3cret"),
            ("SPEICHR_AUTH__CLIENT_SECRET", "oidcsecret"),
            ("SPEICHR_ADMIN__TOKEN", "speichr_admin_secret"),
        ],
        &[],
    );

    assert!(!output.contains("hunter2"), "{output}");
    assert!(!output.contains("s3cret"), "{output}");
    assert!(!output.contains("oidcsecret"), "{output}");
    assert!(!output.contains("speichr_admin_secret"), "{output}");
    assert_eq!(
        line(&output, "postgresql", "pwd"),
        Some("pwd = \"********\" # source: env")
    );
    assert_eq!(
        line(&output, "s3", "secret_key"),
        Some("secret_key = \"********\" # source: env")
    );
    assert_eq!(
        line(&output, "auth", "client_secret"),
        Some("client_secret = \"********\" # source: env")
    );
    assert_eq!(
        line(&output, "admin", "token"),
        Some("token = \"********\" # source: env")
    );
    assert_eq!(line(&output, "s3", "access_key"), None);
}

/// `SPEICHR_ADMIN` with the token instead of `SPEICHR_ADMIN__TOKEN`: the error names the section only.
#[test]
fn a_secret_set_on_its_section_fails_without_being_shown() {
    let cases = [
        (
            "environment variable",
            File::None,
            &[("SPEICHR_ADMIN", "hunter2")][..],
            "SPEICHR_ADMIN",
        ),
        ("file", File::Flag("admin = \"hunter2\"\n"), &[], "`admin`"),
    ];

    for (name, file, env, expected) in cases {
        let (output, _) = run(file, env, &[]);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: succeeded");
        assert!(stderr.contains(expected), "{name}: {stderr}");
        assert!(!stderr.contains("hunter2"), "{name}: {stderr}");
    }
}
