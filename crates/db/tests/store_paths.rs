use std::collections::HashSet;
use std::num::NonZeroUsize;

use chrono::{DateTime, Duration, SubsecRound, TimeZone, Utc};
use speichr_db::{
    Database, DbError, InvalidRecord, Origin, StoreHash, StorePathRecord, StoredBytes, StoredPaths,
};
use speichr_db_testcontainer::db_test;
use speichr_protocol::{FileHash, FileSize, Sha256Hash, StorePath};
use speichr_settings::Settings;
use speichr_test_db::TestDb;

const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// A valid hash that differs for every `n`.
fn hash(n: usize) -> StoreHash {
    let mut chars = vec![b'0'; 32];
    chars[31] = ALPHABET[n % 32];
    chars[30] = ALPHABET[n / 32 % 32];
    chars[29] = ALPHABET[n / 1024 % 32];
    String::from_utf8(chars).unwrap().parse().unwrap()
}

/// A reference whose target is not stored: its name is what a narinfo prints.
fn reference(n: usize) -> StorePath {
    format!("{}-reference-{n}.drv", hash(n)).parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn path(n: usize, origin: Origin) -> StorePathRecord {
    StorePathRecord {
        hash: hash(n),
        name: format!("hello-{n}"),
        origin,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_string(),
        nar_size: 226_560,
        compression: "zstd".to_string(),
        file_hash: Some("sha256:1rwxbvmg6x3xhyl2fwnsrz2wd1ly1n3qnrw4l8cgvlf4hpwvidrv".to_string()),
        file_size: Some(50_000),
        deriver: Some("zzzz-hello-2.12.drv".to_string()),
        ca: None,
        signatures: vec!["a-1:AAAA".to_string(), "b-1:BBBB".to_string()],
        object_key: Some(format!("objects/{n}")),
        upstream_url: None,
        references: vec![reference(900), reference(901)],
        created_at: time(0),
        last_access_at: time(60),
    }
}

#[db_test]
async fn a_path_is_read_back_with_its_references(db: &TestDb) {
    let mut own = path(1, Origin::Own);
    own.references = vec![reference(902), reference(900), reference(1), reference(900)];
    // PostgreSQL keeps microseconds, so both databases return them truncated
    own.created_at += Duration::nanoseconds(123_456_789);
    let mut upstream = path(2, Origin::Upstream);
    upstream.object_key = None;
    upstream.file_hash = None;
    upstream.file_size = None;
    upstream.deriver = None;
    upstream.ca = Some("fixed:r:sha256:0qdv".to_string());
    upstream.signatures = vec![];
    upstream.upstream_url = Some("nar/abc.nar.xz".to_string());
    upstream.references = vec![];

    db.insert_path(&own).await.unwrap();
    db.insert_path(&upstream).await.unwrap();

    let mut expected = own.clone();
    // Sorted by hash, once each
    expected.references = vec![reference(1), reference(900), reference(902)];
    expected.created_at = own.created_at.trunc_subsecs(6);
    assert_eq!(db.get_path(&own.hash).await.unwrap(), Some(expected));
    assert_eq!(db.get_path(&upstream.hash).await.unwrap(), Some(upstream));
    assert_eq!(db.get_path(&hash(3)).await.unwrap(), None);
}

type Break = fn(&mut StorePathRecord);

#[tokio::test]
async fn a_path_the_narinfo_cannot_carry_is_refused_and_not_stored() {
    let db = TestDb::sqlite().await;
    let sha256 = |field, value: &str| InvalidRecord::Sha256 {
        field,
        value: value.to_string(),
    };
    let line_break = |field| InvalidRecord::LineBreak { field };
    let rows: Vec<(&str, Break, InvalidRecord)> = vec![
        (
            "an empty signature",
            |p| p.signatures.push(String::new()),
            InvalidRecord::EmptySignature,
        ),
        (
            "a signature with a newline",
            |p| p.signatures = vec!["a-1:AA\nb-1:BB".to_string()],
            line_break("signatures"),
        ),
        (
            "a signature with a carriage return",
            |p| p.signatures = vec!["a-1:AA\r".to_string()],
            line_break("signatures"),
        ),
        (
            "a nar hash without the prefix",
            |p| p.nar_hash = HASH_WITHOUT_PREFIX.to_string(),
            sha256("nar_hash", HASH_WITHOUT_PREFIX),
        ),
        (
            "a nar hash that is too short",
            |p| p.nar_hash = "sha256:0qdv".to_string(),
            sha256("nar_hash", "sha256:0qdv"),
        ),
        (
            "a file hash outside the Nix base32 alphabet",
            |p| p.file_hash = Some(HASH_OUTSIDE_NIX32.to_string()),
            sha256("file_hash", HASH_OUTSIDE_NIX32),
        ),
        (
            "a negative nar size",
            |p| p.nar_size = -1,
            InvalidRecord::NegativeSize {
                field: "nar_size",
                value: -1,
            },
        ),
        (
            "a negative file size",
            |p| p.file_size = Some(-1),
            InvalidRecord::NegativeSize {
                field: "file_size",
                value: -1,
            },
        ),
        (
            "a name with a line break",
            |p| p.name = "hello\nURL: x".to_string(),
            line_break("name"),
        ),
        (
            "a compression with a line break",
            |p| p.compression = "zstd\r\nX: y".to_string(),
            line_break("compression"),
        ),
        (
            "a deriver with a line break",
            |p| p.deriver = Some("a.drv\nSig: x".to_string()),
            line_break("deriver"),
        ),
        (
            "a ca with a line break",
            |p| p.ca = Some("fixed:\nx".to_string()),
            line_break("ca"),
        ),
        (
            "an upstream url with a line break",
            |p| p.upstream_url = Some("nar/a\nb".to_string()),
            line_break("upstream_url"),
        ),
        (
            "an object key with a line break",
            |p| p.object_key = Some("objects/a\nb".to_string()),
            line_break("object_key"),
        ),
    ];
    for (name, break_it, expected) in rows {
        let mut bad = path(1, Origin::Own);
        break_it(&mut bad);

        let error = db.insert_path(&bad).await.unwrap_err();

        match error {
            DbError::InvalidPath { hash, source } => {
                assert_eq!(hash, bad.hash.as_str(), "{name}");
                assert_eq!(source, expected, "{name}");
            }
            other => panic!("{name}: {other}"),
        }
    }
    assert_eq!(db.get_path(&hash(1)).await.unwrap(), None);
}

const HASH_WITHOUT_PREFIX: &str = "0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq";
const HASH_OUTSIDE_NIX32: &str = "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

#[test]
fn a_store_hash_is_32_characters_of_nix_base32() {
    let valid = "0".repeat(32);
    let rows = [
        ("valid", valid.as_str(), true),
        ("31 characters", &valid[..31], false),
        ("33 characters", &format!("{valid}0"), false),
        ("contains e", &format!("{}e", &valid[..31]), false),
        ("contains u", &format!("{}u", &valid[..31]), false),
        ("uppercase", &format!("{}A", &valid[..31]), false),
        ("non-ASCII", &format!("{}\u{e9}", &valid[..30]), false),
    ];
    for (name, input, ok) in rows {
        assert_eq!(input.parse::<StoreHash>().is_ok(), ok, "{name}");
    }
}

#[db_test]
async fn inserting_an_existing_hash_fails_and_keeps_the_first_path(db: &TestDb) {
    let first = path(1, Origin::Own);
    let mut second = path(1, Origin::Upstream);
    second.name = "other".to_string();
    second.references = vec![reference(777)];
    db.insert_path(&first).await.unwrap();

    let error = db.insert_path(&second).await.unwrap_err();

    assert!(
        matches!(&error, DbError::AlreadyExists { hash } if *hash == first.hash.as_str()),
        "{error}"
    );
    assert_eq!(db.get_path(&first.hash).await.unwrap(), Some(first));
}

#[db_test]
async fn a_batch_lookup_returns_exactly_the_stored_hashes(db: &TestDb) {
    for n in [0, 2, 4, 6, 8] {
        db.insert_path(&path(n, Origin::Own)).await.unwrap();
    }
    let asked: Vec<StoreHash> = (0..10).map(hash).collect();
    let stored: HashSet<StoreHash> = [0, 2, 4, 6, 8].into_iter().map(hash).collect();

    // Ten hashes in chunks of three: several queries
    let in_chunks = db
        .existing_hashes_in_chunks(&asked, NonZeroUsize::new(3).unwrap())
        .await
        .unwrap();

    assert_eq!(in_chunks, stored);
    assert_eq!(db.existing_hashes(&asked).await.unwrap(), stored);
    assert!(db.existing_hashes(&[]).await.unwrap().is_empty());
}

#[db_test]
async fn stored_totals_count_only_paths_with_an_object_key(db: &TestDb) {
    let mut paths = vec![
        path(1, Origin::Own),
        path(2, Origin::Own),
        path(3, Origin::Upstream),
        path(4, Origin::Upstream),
    ];
    paths[1].file_size = Some(7);
    paths[2].file_size = Some(100);
    // Not stored yet: an upstream path without an object
    paths[3].object_key = None;
    for p in &paths {
        db.insert_path(p).await.unwrap();
    }

    let totals = db.stored_totals().await.unwrap();

    assert_eq!(
        totals.bytes,
        StoredBytes {
            own: 50_007,
            upstream: 100
        }
    );
    assert_eq!(
        totals.paths,
        StoredPaths {
            own: 2,
            upstream: 1
        }
    );
    assert_eq!(db.stored_bytes().await.unwrap(), totals.bytes);
}

#[db_test]
async fn the_object_key_of_a_path_can_be_set_and_cleared(db: &TestDb) {
    let mut upstream = path(1, Origin::Upstream);
    upstream.object_key = None;
    db.insert_path(&upstream).await.unwrap();

    db.set_object_key(&upstream.hash, Some("objects/abc"))
        .await
        .unwrap();
    let stored = db.get_path(&upstream.hash).await.unwrap().unwrap();
    assert_eq!(stored.object_key.as_deref(), Some("objects/abc"));

    db.set_object_key(&upstream.hash, None).await.unwrap();
    let cleared = db.get_path(&upstream.hash).await.unwrap().unwrap();
    assert_eq!(cleared.object_key, None);

    let error = db.set_object_key(&hash(2), Some("x")).await.unwrap_err();
    assert!(matches!(error, DbError::NotFound { .. }), "{error}");
}

#[db_test]
async fn a_fetched_object_is_committed_with_the_real_file_hash_and_size(db: &TestDb) {
    let mut upstream = path(1, Origin::Upstream);
    upstream.object_key = None;
    db.insert_path(&upstream).await.unwrap();

    let real = FileHash::new(Sha256Hash::from_bytes([7; 32]));
    db.commit_fetched_object(&upstream.hash, "objects/abc", &real, FileSize::new(42))
        .await
        .unwrap();
    let stored = db.get_path(&upstream.hash).await.unwrap().unwrap();
    assert_eq!(stored.object_key.as_deref(), Some("objects/abc"));
    assert_eq!(stored.file_hash.as_deref(), Some(real.to_string().as_str()));
    assert_eq!(stored.file_size, Some(42));

    let error = db
        .commit_fetched_object(&hash(2), "x", &real, FileSize::new(1))
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::NotFound { .. }), "{error}");
}

#[db_test]
async fn the_compression_and_object_key_of_a_path_can_be_read(db: &TestDb) {
    let mut stored = path(1, Origin::Own);
    stored.compression = "zstd".to_string();
    stored.object_key = Some("objects/abc".to_string());
    db.insert_path(&stored).await.unwrap();

    let object = db.get_object(&stored.hash).await.unwrap().unwrap();

    assert_eq!(object.compression, "zstd");
    assert_eq!(object.object_key.as_deref(), Some("objects/abc"));
    assert_eq!(db.get_object(&hash(2)).await.unwrap(), None);
}

#[tokio::test]
async fn connecting_creates_the_sqlite_file_in_the_data_directory_and_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("not-yet/data");
    let mut settings = Settings::default();
    settings.local.data_dir.clone_from(&data_dir);

    let db = Database::connect(&settings).await.unwrap();

    assert!(data_dir.join("speichr.sqlite").is_file());
    // The tables exist: a lookup works
    assert_eq!(db.get_path(&hash(1)).await.unwrap(), None);
}
