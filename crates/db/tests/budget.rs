use std::num::NonZeroUsize;

use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{EvictionCandidate, Origin, PendingObject, StoreHash, StorePathRecord};
use speichr_db_testcontainer::db_test;
use speichr_protocol::StorePath;
use speichr_test_db::TestDb;

const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

fn hash(n: usize) -> StoreHash {
    let mut chars = vec![b'0'; 32];
    chars[31] = ALPHABET[n % 32];
    chars[30] = ALPHABET[n / 32 % 32];
    String::from_utf8(chars).unwrap().parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn limit(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

/// A path of 100 bytes, last accessed at `accessed`; without an object unless `stored`.
fn path(n: usize, origin: Origin, accessed: i64, stored: bool) -> StorePathRecord {
    let reference: StorePath = format!("{}-dep.drv", hash(900 + n)).parse().unwrap();
    StorePathRecord {
        hash: hash(n),
        name: format!("hello-{n}"),
        origin,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_string(),
        nar_size: 226_560,
        compression: "none".to_string(),
        file_hash: Some("sha256:1rwxbvmg6x3xhyl2fwnsrz2wd1ly1n3qnrw4l8cgvlf4hpwvidrv".to_string()),
        file_size: Some(100),
        deriver: None,
        ca: None,
        signatures: vec![],
        object_key: stored.then(|| format!("objects/{n}")),
        upstream_url: (origin == Origin::Upstream).then(|| "https://cache.example/nar".to_string()),
        references: vec![reference],
        created_at: time(0),
        last_access_at: time(accessed),
    }
}

async fn accessed_at(db: &TestDb, n: usize) -> DateTime<Utc> {
    db.get_path(&hash(n)).await.unwrap().unwrap().last_access_at
}

#[db_test]
async fn touching_paths_moves_each_access_time_forward_in_batches_and_skips_unknown_paths(
    db: &TestDb,
) {
    for n in 1..=5 {
        db.insert_path(&path(n, Origin::Upstream, 10, true))
            .await
            .unwrap();
    }
    let touches: Vec<_> = [(1, 100), (2, 200), (4, 400), (99, 900)]
        .into_iter()
        .map(|(n, at)| (hash(n), time(at)))
        .collect();

    // A chunk of two makes the batches [1, 2] and [4, 99]
    db.touch_paths_in_chunks(&touches, limit(2)).await.unwrap();

    assert_eq!(accessed_at(db, 1).await, time(100));
    assert_eq!(accessed_at(db, 2).await, time(200));
    assert_eq!(accessed_at(db, 3).await, time(10), "not touched");
    assert_eq!(accessed_at(db, 4).await, time(400));
    assert_eq!(db.get_path(&hash(99)).await.unwrap(), None);
    db.touch_paths(&[]).await.unwrap();

    // A flush that was slower than a newer one must not move a time back
    let older: Vec<_> = [(1, 50), (2, 300)]
        .into_iter()
        .map(|(n, at)| (hash(n), time(at)))
        .collect();
    db.touch_paths(&older).await.unwrap();
    assert_eq!(accessed_at(db, 1).await, time(100), "the newer time stays");
    assert_eq!(accessed_at(db, 2).await, time(300), "a newer time is set");
}

#[db_test]
async fn eviction_candidates_are_stored_upstream_paths_least_recently_used_first(db: &TestDb) {
    let rows = [
        (1, Origin::Upstream, 300, true),
        (2, Origin::Upstream, 100, true),
        (3, Origin::Own, 50, true),
        (4, Origin::Upstream, 10, false),
        (5, Origin::Upstream, 200, true),
        (6, Origin::Upstream, 100, true),
    ];
    for (n, origin, accessed, stored) in rows {
        db.insert_path(&path(n, origin, accessed, stored))
            .await
            .unwrap();
    }

    let candidate = |n: usize| EvictionCandidate {
        hash: hash(n),
        object_key: format!("objects/{n}"),
        file_size: 100,
    };
    // Ties are broken by hash, so the order is stable
    assert_eq!(
        db.upstream_eviction_candidates(limit(10), 0).await.unwrap(),
        vec![candidate(2), candidate(6), candidate(5), candidate(1)],
        "own paths and paths without an object are no candidates"
    );
    assert_eq!(
        db.upstream_eviction_candidates(limit(2), 1).await.unwrap(),
        vec![candidate(6), candidate(5)],
        "a limit and a number of candidates to skip"
    );
}

#[db_test]
async fn upstream_paths_without_an_object_are_deleted_only_when_unused_since_the_cutoff(
    db: &TestDb,
) {
    let rows = [
        ("old narinfo only", 1, Origin::Upstream, 100, false),
        ("recent narinfo only", 2, Origin::Upstream, 500, false),
        ("exactly at the cutoff", 3, Origin::Upstream, 300, false),
        ("old with an object", 4, Origin::Upstream, 100, true),
        ("old own path", 5, Origin::Own, 100, false),
        (
            "old with a fetch in flight",
            6,
            Origin::Upstream,
            100,
            false,
        ),
    ];
    for (_, n, origin, accessed, stored) in rows {
        db.insert_path(&path(n, origin, accessed, stored))
            .await
            .unwrap();
    }
    db.insert_pending_object(&PendingObject {
        object_key: "nar/in-flight".to_string(),
        hash: hash(6),
        created_at: time(200),
    })
    .await
    .unwrap();

    let deleted = db
        .delete_upstream_paths_unused_since(time(300))
        .await
        .unwrap();

    assert_eq!(deleted, 1);
    for (name, n, ..) in rows {
        assert_eq!(
            db.get_path(&hash(n)).await.unwrap().is_some(),
            n != 1,
            "{name}"
        );
    }
}
