use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{
    DeviceId, DeviceName, NewDeviceTokens, Origin, PathSearch, PushUploads, StoreHash,
    StorePathRecord, TokenHash,
};
use speichr_db_testcontainer::db_test;
use speichr_protocol::StorePath;
use speichr_test_db::TestDb;

const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

fn hash(n: usize) -> StoreHash {
    let mut chars = vec![b'0'; 32];
    chars[31] = ALPHABET[n % 32];
    chars[30] = ALPHABET[n / 32 % 32];
    chars[29] = ALPHABET[n / 1024 % 32];
    String::from_utf8(chars).unwrap().parse().unwrap()
}

fn store_path(n: usize, name: &str) -> StorePath {
    format!("{}-{name}", hash(n)).parse().unwrap()
}

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn record(n: usize, name: &str, origin: Origin, references: &[StorePath]) -> StorePathRecord {
    StorePathRecord {
        hash: hash(n),
        name: name.to_string(),
        origin,
        nar_hash: "sha256:0qdv0ddn9pc2avs1n5c1aq98h3afch7fg3asd5ndg2i3l2zhqhmq".to_string(),
        nar_size: 4096,
        compression: "zstd".to_string(),
        file_hash: Some("sha256:1rwxbvmg6x3xhyl2fwnsrz2wd1ly1n3qnrw4l8cgvlf4hpwvidrv".to_string()),
        file_size: Some(100),
        deriver: None,
        ca: None,
        signatures: vec!["k-1:AAAA".to_string()],
        object_key: Some(format!("nar/{n}")),
        upstream_url: (origin == Origin::Upstream).then(|| "https://cache.example/nar".to_string()),
        references: references.to_vec(),
        created_at: time(0),
        last_access_at: time(0),
    }
}

async fn store(db: &TestDb, n: usize, name: &str, origin: Origin) {
    db.insert_path(&record(n, name, origin, &[])).await.unwrap();
}

async fn device(db: &TestDb, name: &str, seed: u8) -> DeviceId {
    db.add_device(
        &name.parse::<DeviceName>().unwrap(),
        &NewDeviceTokens {
            read: TokenHash::from_bytes([seed.wrapping_add(100); 32]),
            write: Some(TokenHash::from_bytes([seed; 32])),
        },
        time(0),
    )
    .await
    .unwrap()
    .device
}

#[db_test]
async fn recent_pushes_are_newest_first_with_device_and_root_name(db: &TestDb) {
    let laptop = device(db, "laptop", 1).await;
    let desktop = device(db, "desktop", 2).await;
    for (n, name) in [(1, "one"), (2, "two"), (3, "three")] {
        store(db, n, name, Origin::Own).await;
    }
    db.record_pushes(laptop, &[hash(1)], time(10))
        .await
        .unwrap();
    db.record_pushes(desktop, &[hash(2), hash(3)], time(20))
        .await
        .unwrap();
    // The root of this push is not stored (the garbage collection removed it)
    db.record_pushes(laptop, &[hash(4)], time(30))
        .await
        .unwrap();

    let pushes = db.recent_pushes(3).await.unwrap();

    let listed: Vec<_> = pushes
        .iter()
        .map(|p| (p.device.as_str(), p.root.name().to_string(), p.pushed_at))
        .collect();
    assert_eq!(
        listed,
        [
            ("desktop", "three".to_string(), time(20)),
            ("desktop", "two".to_string(), time(20)),
            ("laptop", "one".to_string(), time(10)),
        ]
    );
    assert_eq!(db.recent_pushes(1).await.unwrap().len(), 1);
}

async fn upload(db: &TestDb, uploader: DeviceId, n: usize, nar_size: i64, references: &[usize]) {
    let references: Vec<StorePath> = references.iter().map(|r| store_path(*r, "dep")).collect();
    let mut path = record(n, "dep", Origin::Own, &references);
    path.nar_size = nar_size;
    db.commit_upload(&path, &format!("nar/{n}"), uploader)
        .await
        .unwrap();
}

#[db_test]
async fn a_push_counts_what_its_device_uploaded_for_the_root_once(db: &TestDb) {
    let laptop = device(db, "laptop", 1).await;
    let desktop = device(db, "desktop", 2).await;
    // Root 1 refers to 2 and 3; 4 stands alone, 5 is a stored path nobody uploaded
    upload(db, laptop, 2, 1000, &[5]).await;
    upload(db, desktop, 3, 500, &[]).await;
    upload(db, laptop, 1, 4096, &[2, 3]).await;
    upload(db, laptop, 4, 700, &[]).await;
    store(db, 5, "dep", Origin::Upstream).await;

    db.record_pushes(laptop, &[hash(1)], time(10))
        .await
        .unwrap();
    db.record_pushes(desktop, &[hash(1)], time(20))
        .await
        .unwrap();
    // Roots 5 and 2 come after the laptop's uploads are all claimed
    db.record_pushes(laptop, &[hash(1), hash(4), hash(5), hash(2)], time(30))
        .await
        .unwrap();

    let pushes = db.recent_pushes(10).await.unwrap();

    let counted: Vec<_> = pushes
        .iter()
        .map(|p| (p.device.as_str(), p.root.hash().to_string(), p.uploaded))
        .collect();
    let uploads = |paths, nar_bytes| Some(PushUploads { paths, nar_bytes });
    assert_eq!(
        counted,
        [
            ("laptop", hash(2).to_string(), uploads(0, 0)),
            ("laptop", hash(5).to_string(), uploads(0, 0)),
            ("laptop", hash(4).to_string(), uploads(1, 700)),
            ("laptop", hash(1).to_string(), uploads(0, 0)),
            ("desktop", hash(1).to_string(), uploads(1, 500)),
            ("laptop", hash(1).to_string(), uploads(2, 5096)),
        ]
    );
}

#[db_test]
async fn push_stats_count_the_pushes_and_name_the_latest_per_device(db: &TestDb) {
    let laptop = device(db, "laptop", 1).await;
    let idle = device(db, "idle", 2).await;
    store(db, 1, "one", Origin::Own).await;
    db.record_pushes(laptop, &[hash(1)], time(10))
        .await
        .unwrap();
    db.record_pushes(laptop, &[hash(1), hash(5)], time(50))
        .await
        .unwrap();

    let stats = db.push_stats().await.unwrap();

    assert_eq!(stats[&laptop].count, 3);
    assert_eq!(stats[&laptop].last_push_at, time(50));
    assert!(!stats.contains_key(&idle));
    let one = db.push_stats_of(laptop).await.unwrap().unwrap();
    assert_eq!((one.count, one.last_push_at), (3, time(50)));
    assert_eq!(db.push_stats_of(idle).await.unwrap(), None);
}

#[db_test]
async fn paths_are_searched_by_name_or_hash_prefix_and_paged_by_hash(db: &TestDb) {
    // Hashes 1..=5 sort in this order
    store(db, 1, "Hello-2.12.1", Origin::Upstream).await;
    store(db, 2, "hello-docs", Origin::Own).await;
    store(db, 3, "my_lib-1.0", Origin::Own).await;
    store(db, 4, "mylib-1.0", Origin::Upstream).await;
    store(db, 5, "zlib-1.3", Origin::Upstream).await;
    store(db, 7, "myxlib-1.0", Origin::Own).await;
    let mut narinfo_only = record(6, "narinfo-only", Origin::Upstream, &[]);
    narinfo_only.object_key = None;
    db.insert_path(&narinfo_only).await.unwrap();
    let hash_prefix = hash(3).to_string();
    let after_1 = hash(1);
    let after_last = hash(7);

    let search = |text: &'static str, origin, after: Option<&StoreHash>, limit| {
        let after = after.cloned();
        async move {
            db.search_paths(&PathSearch {
                text,
                origin,
                after: after.as_ref(),
                limit,
            })
            .await
            .unwrap()
            .into_iter()
            .map(|summary| summary.path.name().to_string())
            .collect::<Vec<_>>()
        }
    };
    let rows: [(&str, Vec<String>, Vec<&str>); 9] = [
        (
            "name substring",
            search("lib", None, None, 10).await,
            vec!["my_lib-1.0", "mylib-1.0", "zlib-1.3", "myxlib-1.0"],
        ),
        (
            "case insensitive",
            search("HELLO", None, None, 10).await,
            vec!["Hello-2.12.1", "hello-docs"],
        ),
        (
            "origin filter",
            search("hello", Some(Origin::Own), None, 10).await,
            vec!["hello-docs"],
        ),
        (
            "empty text lists all",
            search("", None, None, 10).await,
            vec![
                "Hello-2.12.1",
                "hello-docs",
                "my_lib-1.0",
                "mylib-1.0",
                "zlib-1.3",
                "narinfo-only",
                "myxlib-1.0",
            ],
        ),
        (
            "limit",
            search("", None, None, 2).await,
            vec!["Hello-2.12.1", "hello-docs"],
        ),
        (
            "after",
            search("", Some(Origin::Upstream), Some(&after_1), 10).await,
            vec!["mylib-1.0", "zlib-1.3", "narinfo-only"],
        ),
        (
            "underscore is not a wildcard",
            search("y_lib", None, None, 10).await,
            vec!["my_lib-1.0"],
        ),
        (
            "percent is not a wildcard",
            search("%", None, None, 10).await,
            vec![],
        ),
        (
            "a backslash escapes nothing",
            search("\\l", None, None, 10).await,
            vec![],
        ),
    ];
    for (row, found, expected) in rows {
        assert_eq!(found, expected, "{row}");
    }
    let by_hash = db
        .search_paths(&PathSearch {
            text: &hash_prefix.to_uppercase(),
            origin: None,
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(by_hash.len(), 1, "a hash prefix, in any case");
    assert_eq!(by_hash[0].path, store_path(3, "my_lib-1.0"));
    let last = db
        .search_paths(&PathSearch {
            text: "",
            origin: None,
            after: Some(&after_last),
            limit: 10,
        })
        .await
        .unwrap();
    assert!(last.is_empty());
    let summary = &db
        .search_paths(&PathSearch {
            text: "narinfo-only",
            origin: None,
            after: None,
            limit: 1,
        })
        .await
        .unwrap()[0];
    assert!(!summary.stored);
    assert_eq!(summary.origin, Origin::Upstream);
    assert_eq!(summary.nar_size, 4096);
    assert_eq!(summary.file_size, Some(100));
    assert_eq!(summary.created_at, time(0));
}

#[db_test]
async fn path_detail_lists_references_referrers_and_pushes(db: &TestDb) {
    let laptop = device(db, "laptop", 1).await;
    let desktop = device(db, "desktop", 2).await;
    let stored_dep = store_path(2, "dep");
    let narinfo_only_dep = store_path(6, "narinfo-dep");
    let missing_dep = store_path(3, "gone");
    let app = store_path(1, "app");
    db.insert_path(&record(
        1,
        "app",
        Origin::Own,
        &[
            stored_dep,
            narinfo_only_dep,
            missing_dep,
            app.clone(), // a path may refer to itself
        ],
    ))
    .await
    .unwrap();
    store(db, 2, "dep", Origin::Upstream).await;
    let mut narinfo_only = record(6, "narinfo-dep", Origin::Upstream, &[]);
    narinfo_only.object_key = None;
    db.insert_path(&narinfo_only).await.unwrap();
    db.insert_path(&record(
        4,
        "z-user",
        Origin::Own,
        std::slice::from_ref(&app),
    ))
    .await
    .unwrap();
    db.insert_path(&record(
        5,
        "a-user",
        Origin::Own,
        std::slice::from_ref(&app),
    ))
    .await
    .unwrap();
    db.record_pushes(laptop, &[hash(1)], time(10))
        .await
        .unwrap();
    db.record_pushes(desktop, &[hash(1)], time(20))
        .await
        .unwrap();

    let detail = db.path_detail(&hash(1), 10).await.unwrap().unwrap();

    assert_eq!(detail.record.name, "app");
    let references: Vec<_> = detail
        .references
        .iter()
        .map(|r| (r.path.name().to_string(), r.known, r.stored))
        .collect();
    assert_eq!(
        references,
        [
            ("dep".to_string(), true, true),
            ("gone".to_string(), false, false),
            ("narinfo-dep".to_string(), true, false),
        ],
        "the path itself is not one of its references"
    );
    assert_eq!(
        detail.referrers,
        [store_path(5, "a-user"), store_path(4, "z-user")],
        "the path itself is not one of its referrers"
    );
    let pushes: Vec<_> = detail
        .pushes
        .iter()
        .map(|p| (p.device.as_str(), p.pushed_at))
        .collect();
    assert_eq!(pushes, [("desktop", time(20)), ("laptop", time(10))]);
    assert!(db.path_detail(&hash(9), 10).await.unwrap().is_none());
}

#[db_test]
async fn path_detail_lists_at_most_the_first_referrers_by_name(db: &TestDb) {
    store(db, 1, "lib", Origin::Own).await;
    let lib = store_path(1, "lib");
    for n in 0..3 {
        let record = record(
            10 + n,
            &format!("user-{n}"),
            Origin::Own,
            std::slice::from_ref(&lib),
        );
        db.insert_path(&record).await.unwrap();
    }

    let detail = db.path_detail(&hash(1), 2).await.unwrap().unwrap();

    assert_eq!(
        detail.referrers,
        [store_path(10, "user-0"), store_path(11, "user-1")]
    );
}
