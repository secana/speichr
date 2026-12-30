//! `speichr gc` and the `gc` settings through the real binary.

use std::path::Path;
use std::process::{Command, Output};

use bytes::Bytes;
use chrono::{TimeZone, Utc};
use futures::StreamExt;
use speichr_db::{Database, Origin, StoreHash, StorePathRecord};
use speichr_settings::Settings;
use speichr_storage::{ObjectKey, init_storage};

const HASH: &str = "00000000000000000000000000000001";

/// Runs `speichr --local-data-dir <dir> <args>` with exactly the given environment.
fn speichr(data_dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_speichr"))
        .env_clear()
        .envs(env.iter().copied())
        .arg("--local-data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("speichr starts")
}

fn settings(data_dir: &Path) -> Settings {
    let mut settings = Settings::default();
    settings.local.data_dir = data_dir.to_path_buf();
    settings
}

/// An own path from 2020, without a root, with its object of five bytes.
async fn store_old_path(data_dir: &Path) {
    let settings = settings(data_dir);
    let db = Database::connect(&settings)
        .await
        .expect("the database opens");
    let storage = init_storage(&settings).expect("the storage opens");
    let key = ObjectKey::new("nar/old".to_owned()).expect("a valid key");
    let mut writer = storage.put(&key).await.expect("a writer");
    writer
        .write(Bytes::from_static(b"12345"))
        .await
        .expect("written");
    writer.complete().await.expect("complete");
    let long_ago = Utc
        .with_ymd_and_hms(2020, 1, 1, 0, 0, 0)
        .single()
        .expect("a date");
    db.insert_path(&StorePathRecord {
        hash: HASH.parse().expect("a valid hash"),
        name: "old".to_owned(),
        origin: Origin::Own,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_owned(),
        nar_size: 4096,
        compression: "none".to_owned(),
        file_hash: None,
        file_size: Some(5),
        deriver: None,
        ca: None,
        signatures: vec![],
        object_key: Some(key.to_string()),
        upstream_url: None,
        references: vec![],
        created_at: long_ago,
        last_access_at: long_ago,
    })
    .await
    .expect("the path is stored");
    db.close().await;
}

async fn state_of(data_dir: &Path) -> (bool, usize) {
    let settings = settings(data_dir);
    let db = Database::connect(&settings)
        .await
        .expect("the database opens");
    let hash: StoreHash = HASH.parse().expect("a valid hash");
    let row = db.get_path(&hash).await.expect("the row is read").is_some();
    let objects = init_storage(&settings)
        .expect("the storage opens")
        .list(None)
        .count()
        .await;
    db.close().await;
    (row, objects)
}

#[tokio::test]
async fn gc_dry_run_lists_the_paths_and_deletes_nothing_and_gc_deletes_them() {
    let data = tempfile::tempdir().expect("a temporary directory");
    store_old_path(data.path()).await;

    let dry = speichr(data.path(), &[], &["gc", "--dry-run"]);

    let shown = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        shown.contains(&format!("would delete {HASH}-old (5 bytes)")),
        "not in:\n{shown}"
    );
    assert!(
        shown.contains("would delete 1 own paths (5 bytes)"),
        "not in:\n{shown}"
    );
    assert_eq!(
        shown.lines().count(),
        2,
        "stdout holds only the report:\n{shown}"
    );
    assert_eq!(
        state_of(data.path()).await,
        (true, 1),
        "a dry run deletes nothing"
    );

    let real = speichr(data.path(), &[], &["gc"]);

    let shown = String::from_utf8_lossy(&real.stdout);
    assert!(
        real.status.success(),
        "{}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        shown.contains("deleted 1 own paths (5 bytes)"),
        "not in:\n{shown}"
    );
    assert_eq!(
        shown.lines().count(),
        1,
        "stdout holds only the report:\n{shown}"
    );
    assert_eq!(state_of(data.path()).await, (false, 0));
}

#[test]
fn an_invalid_gc_setting_fails_before_anything_is_collected_and_names_the_value() {
    let cases = [
        (
            "zero retention",
            ("SPEICHR_GC__RETENTION_DAYS", "0"),
            "gc.retention_days `0`",
        ),
        (
            "zero grace",
            ("SPEICHR_GC__GRACE_HOURS", "0"),
            "gc.grace_hours `0`",
        ),
        (
            "zero interval",
            ("SPEICHR_GC__INTERVAL_HOURS", "0"),
            "gc.interval_hours `0`",
        ),
        (
            "an interval beyond a year",
            ("SPEICHR_GC__INTERVAL_HOURS", "99999"),
            "gc.interval_hours `99999`",
        ),
    ];
    let data = tempfile::tempdir().expect("a temporary directory");

    for (name, variable, expected) in cases {
        for command in ["gc", "serve"] {
            let output = speichr(data.path(), &[variable], &["--local-port", "0", command]);

            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{name} ({command}): started");
            assert!(
                stderr.contains(expected),
                "{name} ({command}): {expected:?} not in: {stderr}"
            );
        }
    }
}
