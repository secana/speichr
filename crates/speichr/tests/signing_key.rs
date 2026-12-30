use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use speichr::signing::{load_existing, load_or_generate};
use speichr::testing::test_signing_key;
use speichr_protocol::SecretKey;
use speichr_settings::Settings;

/// Text that looks like the content of a key file, to see that no error repeats it
const NOT_A_KEY: &str = "speichr-1:c3VwZXJzZWNyZXRzdXBlcnNlY3JldHN1cGVyc2VjcmV0c3VwZXJzZWNyZXQ=";
const TEST_PUBLIC_KEY: &str = include_str!("../../protocol/tests/data/speichr-test-1.public");

/// Puts a key file of some kind at the path.
type Prepare = fn(&Path);

fn settings(data_dir: &Path) -> Settings {
    let mut settings = Settings::default();
    settings.local.data_dir = data_dir.to_path_buf();
    settings
}

/// Runs `speichr --local-data-dir <dir> <args>` with an empty environment.
fn speichr(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_speichr"))
        .env_clear()
        .arg("--local-data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("speichr starts")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_key_is_generated_once_with_the_configured_name_and_kept_private() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("not/yet/there");
    let mut settings = settings(&data_dir);
    settings.signing.key_name = "my-cache-1".to_string();

    let first = load_or_generate(&settings).unwrap();
    let second = load_or_generate(&settings).unwrap();

    let file = data_dir.join("signing.key");
    assert_eq!(first.name(), "my-cache-1");
    assert_eq!(first.public_key(), second.public_key());
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let stored: SecretKey = fs::read_to_string(&file).unwrap().parse().unwrap();
    assert_eq!(stored.public_key(), first.public_key());
}

#[test]
fn a_configured_key_file_is_used_and_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("keys/cache.key");
    fs::create_dir(key_file.parent().unwrap()).unwrap();
    fs::write(&key_file, test_signing_key().to_nix_string().as_bytes()).unwrap();
    let mut settings = settings(&dir.path().join("data"));
    settings.signing.key_file = Some(key_file);

    let key = load_or_generate(&settings).unwrap();

    assert_eq!(key.public_key().to_string(), TEST_PUBLIC_KEY.trim());
    assert!(!dir.path().join("data/signing.key").exists());
}

#[test]
fn a_configured_key_file_that_does_not_exist_fails_and_nothing_is_generated() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("keys/missing.key");
    let mut settings = settings(&dir.path().join("data"));
    settings.signing.key_file = Some(key_file.clone());

    for result in [load_or_generate(&settings), load_existing(&settings)] {
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains(&key_file.display().to_string()),
            "{message}"
        );
    }

    assert!(!key_file.exists());
    assert!(!dir.path().join("data/signing.key").exists());
}

#[test]
fn servers_that_start_at_once_end_up_with_one_key_and_leave_no_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings(dir.path());
    // What an earlier start that crashed left behind
    fs::write(dir.path().join(".signing.key.crashed"), "").unwrap();

    let keys: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| load_or_generate(&settings).unwrap().public_key()))
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().unwrap())
            .collect()
    });

    assert!(keys.iter().all(|key| *key == keys[0]));
    let mut files: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, [".signing.key.crashed", "signing.key"]);
}

#[test]
fn a_key_file_that_cannot_be_used_fails_and_the_error_names_the_file_but_not_its_content() {
    let rows: Vec<(&str, Prepare)> = vec![
        ("not a key", |path| fs::write(path, NOT_A_KEY).unwrap()),
        ("empty", |path| fs::write(path, "").unwrap()),
        ("a directory", |path| fs::create_dir(path).unwrap()),
        ("unreadable", |path| {
            fs::write(path, test_signing_key().to_nix_string().as_bytes()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }),
    ];

    for (name, prepare) in rows {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("signing.key");
        prepare(&key_file);
        // Root reads a file without permissions
        if name == "unreadable" && fs::read(&key_file).is_ok() {
            continue;
        }
        let settings = settings(dir.path());

        for result in [load_or_generate(&settings), load_existing(&settings)] {
            let message = result.unwrap_err().to_string();
            assert!(
                message.contains(&key_file.display().to_string()),
                "{name}: {message}"
            );
            assert!(!message.contains("c3VwZXJzZWNyZXR"), "{name}: {message}");
        }
    }
}

#[test]
fn key_public_prints_the_public_key_and_never_generates_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let expected = dir.path().join("signing.key");

    let without_key = speichr(dir.path(), &["key", "public"]);

    assert!(!without_key.status.success());
    let message = stderr(&without_key);
    assert!(message.contains("no signing key exists yet"), "{message}");
    assert!(
        message.contains(&expected.display().to_string()),
        "{message}"
    );
    assert!(!expected.exists());

    let generated = load_or_generate(&settings(dir.path())).unwrap();
    let with_key = speichr(dir.path(), &["key", "public"]);

    assert!(with_key.status.success(), "{}", stderr(&with_key));
    assert_eq!(
        String::from_utf8(with_key.stdout).unwrap(),
        format!("{}\n", generated.public_key())
    );
}

#[test]
fn the_server_does_not_start_with_an_invalid_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("broken.key");
    fs::write(&key_file, "speichr-1:notbase64!").unwrap();

    let output = speichr(
        dir.path(),
        &[
            "--signing-key-file",
            key_file.to_str().unwrap(),
            "--local-port",
            "0",
            "serve",
        ],
    );

    assert!(!output.status.success());
    let message = stderr(&output);
    assert!(
        message.contains(&key_file.display().to_string()),
        "{message}"
    );
    assert!(!message.contains("notbase64"), "{message}");
}
