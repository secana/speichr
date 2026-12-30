use std::collections::HashSet;
use std::num::NonZeroUsize;

use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{
    DbError, DeviceId, DeviceName, NewDeviceTokens, Origin, PendingObject, StoreHash,
    StorePathRecord, TokenHash, UploadIntent,
};
use speichr_db_testcontainer::db_test;
use speichr_protocol::{NarSize, StorePath};
use speichr_test_db::TestDb;

const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

fn hash(n: usize) -> StoreHash {
    let mut chars = vec![b'0'; 32];
    chars[31] = ALPHABET[n % 32];
    chars[30] = ALPHABET[n / 32 % 32];
    chars[29] = ALPHABET[n / 1024 % 32];
    String::from_utf8(chars).unwrap().parse().unwrap()
}

/// The path `n`, stored or not.
fn store_path(n: usize) -> StorePath {
    format!("{}-p{n}", hash(n)).parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

async fn device(db: &TestDb, name: &str) -> DeviceId {
    db.add_device(
        &name.parse::<DeviceName>().unwrap(),
        &NewDeviceTokens {
            read: TokenHash::from_bytes([name.len() as u8 + 100; 32]),
            write: Some(TokenHash::from_bytes([name.len() as u8; 32])),
        },
        time(0),
    )
    .await
    .unwrap()
    .device
}

fn intent(n: usize, device: DeviceId, created: i64) -> UploadIntent {
    UploadIntent {
        hash: hash(n),
        name: format!("p{n}").parse().unwrap(),
        device,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq"
            .parse()
            .unwrap(),
        nar_size: NarSize::new(4096).unwrap(),
        references: vec![store_path(n + 1), store_path(n + 2)],
        deriver: Some(format!("{}-p{n}.drv", hash(n + 3)).parse().unwrap()),
        ca: None,
        created_at: time(created),
    }
}

fn record(n: usize, references: &[usize]) -> StorePathRecord {
    StorePathRecord {
        hash: hash(n),
        name: format!("p{n}"),
        origin: Origin::Own,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_string(),
        nar_size: 4096,
        compression: "zstd".to_string(),
        file_hash: Some("sha256:1rwxbvmg6x3xhyl2fwnsrz2wd1ly1n3qnrw4l8cgvlf4hpwvidrv".to_string()),
        file_size: Some(100),
        deriver: None,
        ca: None,
        signatures: vec!["k-1:AAAA".to_string()],
        object_key: Some(format!("nar/{n}")),
        upstream_url: None,
        references: references.iter().map(|n| store_path(*n)).collect(),
        created_at: time(0),
        last_access_at: time(0),
    }
}

async fn store(db: &TestDb, n: usize, references: &[usize]) {
    db.insert_path(&record(n, references)).await.unwrap();
}

#[db_test]
async fn an_upload_intent_is_replaced_by_a_newer_one_for_the_same_path(db: &TestDb) {
    let laptop = device(db, "laptop").await;
    let desktop = device(db, "desktop-pc").await;
    db.put_upload_intents(&[intent(1, laptop, 10), intent(2, laptop, 10)])
        .await
        .unwrap();

    let mut newer = intent(1, desktop, 50);
    newer.nar_size = NarSize::new(8192).unwrap();
    newer.ca = Some(
        "fixed:r:sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq"
            .parse()
            .unwrap(),
    );
    db.put_upload_intents(std::slice::from_ref(&newer))
        .await
        .unwrap();

    assert_eq!(db.get_upload_intent(&hash(1)).await.unwrap(), Some(newer));
    assert_eq!(
        db.get_upload_intent(&hash(2)).await.unwrap(),
        Some(intent(2, laptop, 10))
    );
    assert_eq!(db.get_upload_intent(&hash(3)).await.unwrap(), None);
}

#[db_test]
async fn upload_intents_are_written_in_batches_of_the_given_size(db: &TestDb) {
    let laptop = device(db, "laptop").await;
    let intents: Vec<UploadIntent> = (0..3).map(|n| intent(n, laptop, 1)).collect();

    db.put_upload_intents_in_chunks(&intents, NonZeroUsize::new(2).unwrap())
        .await
        .unwrap();

    for expected in &intents {
        let stored = db.get_upload_intent(&expected.hash).await.unwrap();
        assert_eq!(stored.as_ref(), Some(expected));
    }
}

#[db_test]
async fn a_miss_is_fresh_only_when_recorded_after_the_given_time_and_a_newer_record_replaces_an_older_one(
    db: &TestDb,
) {
    db.record_misses(&[hash(1), hash(2)], time(100))
        .await
        .unwrap();
    db.record_misses(&[hash(2), hash(3)], time(200))
        .await
        .unwrap();

    let fresh = db
        .fresh_misses(&[hash(1), hash(2), hash(3), hash(4)], time(150))
        .await
        .unwrap();

    assert_eq!(fresh, HashSet::from([hash(2), hash(3)]));
}

#[db_test]
async fn committing_an_upload_stores_the_path_and_removes_its_intent_and_pending_object(
    db: &TestDb,
) {
    let laptop = device(db, "laptop").await;
    db.put_upload_intents(&[intent(1, laptop, 10)])
        .await
        .unwrap();
    db.insert_pending_object(&PendingObject {
        object_key: "nar/1".to_string(),
        hash: hash(1),
        created_at: time(10),
    })
    .await
    .unwrap();

    db.commit_upload(&record(1, &[2]), "nar/1", laptop)
        .await
        .unwrap();

    assert!(db.get_path(&hash(1)).await.unwrap().is_some());
    assert_eq!(db.get_upload_intent(&hash(1)).await.unwrap(), None);
    assert!(
        db.pending_objects_page(time(1000), None, NonZeroUsize::new(1_000).unwrap())
            .await
            .unwrap()
            .is_empty()
    );
}

#[db_test]
async fn committing_an_upload_of_a_stored_path_fails_and_changes_nothing(db: &TestDb) {
    let laptop = device(db, "laptop").await;
    store(db, 1, &[]).await;
    db.put_upload_intents(&[intent(1, laptop, 10)])
        .await
        .unwrap();
    db.insert_pending_object(&PendingObject {
        object_key: "nar/other".to_string(),
        hash: hash(1),
        created_at: time(10),
    })
    .await
    .unwrap();

    let error = db
        .commit_upload(&record(1, &[2]), "nar/other", laptop)
        .await
        .unwrap_err();

    assert!(matches!(error, DbError::AlreadyExists { .. }), "{error}");
    assert_eq!(
        db.get_path(&hash(1)).await.unwrap().unwrap().object_key,
        Some("nar/1".to_string())
    );
    assert!(db.get_upload_intent(&hash(1)).await.unwrap().is_some());
    assert_eq!(
        db.pending_objects_page(time(1000), None, NonZeroUsize::new(1_000).unwrap())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[db_test]
async fn the_closure_of_stored_paths_names_every_reference_that_is_not_stored(db: &TestDb) {
    // chain 1 -> 2 -> 3 (3 not stored); diamond 10 -> 11, 12 -> 13; self reference 20;
    // cycle 30 <-> 31; complete chain 40 -> 41
    for (n, references) in [
        (1, vec![2]),
        (2, vec![3]),
        (10, vec![11, 12]),
        (11, vec![13]),
        (12, vec![13]),
        (13, vec![]),
        (20, vec![20]),
        (30, vec![31]),
        (31, vec![30]),
        (40, vec![41]),
        (41, vec![]),
    ] {
        store(db, n, &references).await;
    }
    let cases: [(&str, Vec<usize>, Vec<usize>); 8] = [
        ("a chain with a missing leaf", vec![1], vec![3]),
        ("a diamond without a gap", vec![10], vec![]),
        ("a path that refers to itself", vec![20], vec![]),
        ("a cycle", vec![30], vec![]),
        ("a complete chain", vec![40], vec![]),
        ("a path below the root of another", vec![2], vec![3]),
        (
            "several roots, the missing path once",
            vec![1, 2, 10],
            vec![3],
        ),
        ("no root", vec![], vec![]),
    ];

    for (name, roots, missing) in cases {
        let roots: Vec<StoreHash> = roots.into_iter().map(hash).collect();

        let found = db.missing_in_closure(&roots).await.unwrap();

        let expected: Vec<StorePath> = missing.into_iter().map(store_path).collect();
        assert_eq!(found, expected, "{name}");
    }
}

#[db_test]
async fn a_push_is_recorded_once_per_root_with_its_device_and_time(db: &TestDb) {
    let laptop = device(db, "laptop").await;

    db.record_pushes(laptop, &[hash(1), hash(2)], time(300))
        .await
        .unwrap();

    let pushes = db.pushes_since(time(0)).await.unwrap();
    let recorded: HashSet<(StoreHash, DeviceId)> = pushes
        .iter()
        .map(|push| (push.root.clone(), push.device))
        .collect();
    assert_eq!(
        recorded,
        HashSet::from([(hash(1), laptop), (hash(2), laptop)])
    );
    assert!(pushes.iter().all(|push| push.pushed_at == time(300)));
    assert!(db.pushes_since(time(300)).await.unwrap().is_empty());
}
