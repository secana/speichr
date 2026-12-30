use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{PendingObject, StoreHash};
use speichr_db_testcontainer::db_test;
use speichr_test_db::TestDb;

fn hash(last: char) -> StoreHash {
    format!("{}{last}", "0".repeat(31)).parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn pending(key: &str, last: char, seconds: i64) -> PendingObject {
    PendingObject {
        object_key: key.to_string(),
        hash: hash(last),
        created_at: time(seconds),
    }
}

#[db_test]
async fn a_miss_is_fresh_only_when_checked_since_the_given_time(db: &TestDb) {
    db.record_miss(&hash('a'), time(100)).await.unwrap();

    let cases = [
        ("checked after the cutoff", time(50), true),
        ("checked exactly at the cutoff", time(100), false),
        ("checked before the cutoff", time(150), false),
    ];
    for (name, since, fresh) in cases {
        assert_eq!(
            db.miss_checked_since(&hash('a'), since).await.unwrap(),
            fresh,
            "{name}"
        );
    }
    assert!(
        !db.miss_checked_since(&hash('b'), time(0)).await.unwrap(),
        "unknown hash"
    );
}

#[db_test]
async fn recording_a_miss_again_renews_it_and_a_deleted_miss_is_gone(db: &TestDb) {
    db.record_miss(&hash('a'), time(100)).await.unwrap();
    db.record_miss(&hash('a'), time(500)).await.unwrap();

    assert!(db.miss_checked_since(&hash('a'), time(400)).await.unwrap());

    db.delete_miss(&hash('a')).await.unwrap();
    db.delete_miss(&hash('a')).await.unwrap();

    assert!(!db.miss_checked_since(&hash('a'), time(0)).await.unwrap());
}

#[db_test]
async fn misses_checked_before_the_cutoff_are_deleted_and_newer_ones_stay(db: &TestDb) {
    db.record_miss(&hash('a'), time(10)).await.unwrap();
    db.record_miss(&hash('b'), time(100)).await.unwrap();
    db.record_miss(&hash('c'), time(200)).await.unwrap();

    let deleted = db.delete_misses_checked_before(time(100)).await.unwrap();

    assert_eq!(deleted, 1, "the miss exactly at the cutoff stays");
    assert!(!db.miss_checked_since(&hash('a'), time(0)).await.unwrap());
    assert!(db.miss_checked_since(&hash('b'), time(0)).await.unwrap());
    assert!(db.miss_checked_since(&hash('c'), time(0)).await.unwrap());
}

#[db_test]
async fn pending_objects_are_listed_until_they_are_removed(db: &TestDb) {
    db.insert_pending_object(&pending("nar/old", 'a', 10))
        .await
        .unwrap();
    db.insert_pending_object(&pending("nar/new", 'b', 200))
        .await
        .unwrap();

    let older = db
        .pending_objects_page(time(100), None, std::num::NonZeroUsize::new(1_000).unwrap())
        .await
        .unwrap();
    assert_eq!(older, vec![pending("nar/old", 'a', 10)]);

    db.remove_pending_object("nar/old").await.unwrap();
    db.remove_pending_object("nar/old").await.unwrap();

    assert_eq!(
        db.pending_objects_page(
            time(1000),
            None,
            std::num::NonZeroUsize::new(1_000).unwrap()
        )
        .await
        .unwrap(),
        vec![pending("nar/new", 'b', 200)]
    );
}
