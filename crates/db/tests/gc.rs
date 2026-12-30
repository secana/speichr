use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{
    Database, DeviceId, DeviceName, GcPath, NewDeviceTokens, Origin, PathScan, PendingObject,
    StoreHash, StorePathRecord, TokenHash, UploadIntent,
};
use speichr_db_testcontainer::db_test;
use speichr_protocol::{NarSize, StorePath};
use speichr_test_db::TestDb;

const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

fn hash(n: usize) -> StoreHash {
    let mut chars = vec![b'0'; 32];
    chars[31] = ALPHABET[n % 32];
    chars[30] = ALPHABET[n / 32 % 32];
    String::from_utf8(chars).unwrap().parse().unwrap()
}

fn store_path(n: usize) -> StorePath {
    format!("{}-p{n}", hash(n)).parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

/// The path `n` of 100 bytes, created and accessed at time 0.
fn record(n: usize, origin: Origin, references: &[usize]) -> StorePathRecord {
    StorePathRecord {
        hash: hash(n),
        name: format!("p{n}"),
        origin,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_string(),
        nar_size: 4096,
        compression: "zstd".to_string(),
        file_hash: Some("sha256:1rwxbvmg6x3xhyl2fwnsrz2wd1ly1n3qnrw4l8cgvlf4hpwvidrv".to_string()),
        file_size: Some(100),
        deriver: None,
        ca: None,
        signatures: vec![],
        object_key: Some(format!("nar/{n}")),
        upstream_url: (origin == Origin::Upstream).then(|| "https://cache.example/nar".into()),
        references: references.iter().map(|n| store_path(*n)).collect(),
        created_at: time(0),
        last_access_at: time(0),
    }
}

async fn store(db: &TestDb, n: usize, origin: Origin, references: &[usize]) {
    db.insert_path(&record(n, origin, references))
        .await
        .unwrap();
}

async fn own(db: &TestDb, n: usize, references: &[usize]) {
    store(db, n, Origin::Own, references).await;
}

async fn device(db: &TestDb) -> DeviceId {
    db.add_device(
        &"laptop".parse::<DeviceName>().unwrap(),
        &NewDeviceTokens {
            read: TokenHash::from_bytes([8; 32]),
            write: Some(TokenHash::from_bytes([7; 32])),
        },
        time(0),
    )
    .await
    .unwrap()
    .device
}

async fn push(db: &Database, device: DeviceId, root: usize, at: i64) {
    db.record_pushes(device, &[hash(root)], time(at))
        .await
        .unwrap();
}

fn scan(after: Option<StoreHash>, limit: usize) -> PathScan {
    PathScan {
        live_since: time(100),
        kept_since: time(50),
        after,
        limit: NonZeroUsize::new(limit).unwrap(),
    }
}

#[db_test]
async fn own_paths_that_no_live_root_reaches_are_unkept(db: &TestDb) {
    let laptop = device(db).await;
    // A chain
    own(db, 10, &[11]).await;
    own(db, 11, &[12]).await;
    own(db, 12, &[]).await;
    push(db, laptop, 10, 200).await;
    // A diamond
    own(db, 20, &[21, 22]).await;
    own(db, 21, &[23]).await;
    own(db, 22, &[23]).await;
    own(db, 23, &[]).await;
    push(db, laptop, 20, 200).await;
    // A root that refers to itself, and a cycle
    own(db, 30, &[30, 31]).await;
    own(db, 31, &[32]).await;
    own(db, 32, &[31]).await;
    push(db, laptop, 30, 200).await;
    // An expired root with its unique path
    own(db, 40, &[41]).await;
    own(db, 41, &[]).await;
    push(db, laptop, 40, 10).await;
    // A dependency shared by a live and an expired root
    own(db, 50, &[52]).await;
    own(db, 51, &[52]).await;
    own(db, 52, &[]).await;
    push(db, laptop, 50, 200).await;
    push(db, laptop, 51, 10).await;
    // The walk goes through an upstream path; the upstream path is never unkept
    own(db, 60, &[61]).await;
    store(db, 61, Origin::Upstream, &[62]).await;
    own(db, 62, &[]).await;
    store(db, 63, Origin::Upstream, &[]).await;
    push(db, laptop, 60, 200).await;
    // The latest push of a root counts
    own(db, 70, &[]).await;
    push(db, laptop, 70, 10).await;
    push(db, laptop, 70, 200).await;
    // The grace: a fresh path and a path used lately are kept, an old unused one is not
    let mut fresh = record(80, Origin::Own, &[]);
    fresh.created_at = time(60);
    db.insert_path(&fresh).await.unwrap();
    let mut used = record(81, Origin::Own, &[]);
    used.last_access_at = time(60);
    db.insert_path(&used).await.unwrap();
    own(db, 82, &[]).await;
    // What a path in the grace refers to stays too
    let mut fresh_root = record(83, Origin::Own, &[84]);
    fresh_root.created_at = time(60);
    db.insert_path(&fresh_root).await.unwrap();
    own(db, 84, &[]).await;
    // A push of a path that is not stored
    push(db, laptop, 99, 200).await;

    let unkept = db.unkept_own_paths(&scan(None, 100)).await.unwrap();

    let found: BTreeSet<StoreHash> = unkept.iter().map(|path| path.hash.clone()).collect();
    let expected: BTreeSet<StoreHash> = [40, 41, 51, 82].map(hash).into();
    assert_eq!(found, expected);
    let shared = unkept.iter().find(|path| path.hash == hash(51)).unwrap();
    assert_eq!(shared.name, "p51");
    assert_eq!(shared.object_key.as_deref(), Some("nar/51"));
    assert_eq!(shared.file_size, 100);
}

#[db_test]
async fn the_kept_own_bytes_are_those_of_the_closures_of_the_live_roots_and_the_grace(db: &TestDb) {
    let laptop = device(db).await;
    // Pushed at 10: a root with a path of its own and one it shares with the root of 30
    own(db, 1, &[2, 9]).await;
    own(db, 2, &[]).await;
    push(db, laptop, 1, 10).await;
    // Pushed at 30, through an upstream path to an own one
    own(db, 3, &[4, 9]).await;
    store(db, 4, Origin::Upstream, &[5]).await;
    own(db, 5, &[]).await;
    push(db, laptop, 3, 30).await;
    own(db, 9, &[]).await;
    // Created within the grace, kept whatever the roots say
    let mut fresh = record(6, Origin::Own, &[]);
    fresh.created_at = time(60);
    db.insert_path(&fresh).await.unwrap();
    // Without an object (a narinfo only), it counts no bytes
    let mut no_object = record(7, Origin::Own, &[]);
    no_object.object_key = None;
    no_object.file_size = None;
    db.insert_path(&no_object).await.unwrap();
    push(db, laptop, 7, 30).await;

    let rows = [
        ("every root live", 0, 6 * 100),
        ("the root of 10 dropped", 10, 4 * 100),
        ("every root dropped", 30, 100),
    ];
    for (row, live_since, bytes) in rows {
        let kept = db.kept_own_bytes(time(live_since), time(50)).await.unwrap();

        assert_eq!(kept, bytes, "{row}");
    }
}

#[db_test]
async fn the_latest_push_of_each_root_is_listed_oldest_first_up_to_a_time(db: &TestDb) {
    let laptop = device(db).await;
    push(db, laptop, 1, 30).await;
    push(db, laptop, 2, 10).await;
    push(db, laptop, 2, 20).await;
    push(db, laptop, 3, 20).await;
    push(db, laptop, 4, 90).await;

    let times = db.latest_push_times_until(time(50)).await.unwrap();

    assert_eq!(times, vec![time(20), time(30)]);
}

#[db_test]
async fn the_unkept_paths_come_in_pages_ordered_by_hash(db: &TestDb) {
    for n in [3, 1, 2] {
        own(db, n, &[]).await;
    }

    let first = db.unkept_own_paths(&scan(None, 2)).await.unwrap();
    let second = db
        .unkept_own_paths(&scan(first.last().map(|path| path.hash.clone()), 2))
        .await
        .unwrap();

    let hashes = |paths: &[GcPath]| -> Vec<StoreHash> {
        paths.iter().map(|path| path.hash.clone()).collect()
    };
    assert_eq!(hashes(&first), vec![hash(1), hash(2)]);
    assert_eq!(hashes(&second), vec![hash(3)]);
}

#[db_test]
async fn deleting_an_own_path_removes_its_row_and_leaves_upstream_rows(db: &TestDb) {
    own(db, 1, &[2]).await;
    store(db, 3, Origin::Upstream, &[]).await;

    assert!(db.delete_own_path(&hash(1)).await.unwrap());
    assert!(!db.delete_own_path(&hash(1)).await.unwrap(), "already gone");
    assert!(!db.delete_own_path(&hash(3)).await.unwrap(), "upstream row");

    assert!(db.get_path(&hash(1)).await.unwrap().is_none());
    assert!(db.get_path(&hash(3)).await.unwrap().is_some());
    assert!(db.object_key_in_use("nar/3").await.unwrap());
    assert!(!db.object_key_in_use("nar/1").await.unwrap());
}

#[db_test]
async fn old_intents_pushes_and_misses_are_counted_and_deleted(db: &TestDb) {
    let laptop = device(db).await;
    let intent = |n: usize, created: i64| UploadIntent {
        hash: hash(n),
        name: format!("p{n}").parse().unwrap(),
        device: laptop,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq"
            .parse()
            .unwrap(),
        nar_size: NarSize::new(10).unwrap(),
        references: vec![],
        deriver: None,
        ca: None,
        created_at: time(created),
    };
    db.put_upload_intents(&[intent(1, 10), intent(2, 90)])
        .await
        .unwrap();
    push(db, laptop, 1, 10).await;
    push(db, laptop, 2, 90).await;
    db.record_misses(&[hash(1), hash(2)], time(10))
        .await
        .unwrap();
    db.record_misses(&[hash(3)], time(90)).await.unwrap();

    assert_eq!(db.count_upload_intents_before(time(50)).await.unwrap(), 1);
    assert_eq!(db.count_pushes_at_or_before(time(50)).await.unwrap(), 1);
    assert_eq!(db.count_misses_checked_before(time(50)).await.unwrap(), 2);
    assert_eq!(db.delete_upload_intents_before(time(50)).await.unwrap(), 1);
    assert_eq!(db.delete_pushes_at_or_before(time(50)).await.unwrap(), 1);

    assert!(db.get_upload_intent(&hash(1)).await.unwrap().is_none());
    assert!(db.get_upload_intent(&hash(2)).await.unwrap().is_some());
    let pushes = db.pushes_since(time(0)).await.unwrap();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].root, hash(2));
}

#[db_test]
async fn pending_objects_come_in_pages_ordered_by_key_and_only_when_old_enough(db: &TestDb) {
    for (key, created) in [("nar/c", 10), ("nar/a", 20), ("nar/b", 30), ("nar/d", 90)] {
        db.insert_pending_object(&PendingObject {
            object_key: key.to_string(),
            hash: hash(1),
            created_at: time(created),
        })
        .await
        .unwrap();
    }
    let limit = NonZeroUsize::new(2).unwrap();

    let first = db
        .pending_objects_page(time(50), None, limit)
        .await
        .unwrap();
    let second = db
        .pending_objects_page(time(50), Some("nar/b"), limit)
        .await
        .unwrap();

    let keys = |page: &[PendingObject]| -> Vec<String> {
        page.iter()
            .map(|pending| pending.object_key.clone())
            .collect()
    };
    assert_eq!(keys(&first), ["nar/a", "nar/b"]);
    assert_eq!(keys(&second), ["nar/c"]);
}
