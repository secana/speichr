//! The size budgets of the upstream copies and the own builds and the batched access times. The
//! background jobs do not run in tests: they call `budget::evict_once` and `access::flush`
//! directly, on a manual clock.

mod common;

use axum::http::StatusCode;
use chrono::{DateTime, TimeDelta, Utc};
use common::get;
use futures::StreamExt;
use speichr::DeviceToken;
use speichr::access;
use speichr::budget::{self, Eviction};
use speichr::testing::{FakeUpstream, Seed, SeededPath, TestServer, UpstreamSpec};
use speichr_db::{DeviceId, NewDeviceTokens, Origin, StoreHash, StorePathRecord};
use speichr_protocol::Compression;
use speichr_settings::{Budget, ByteSize, Percent};

fn hash_of(path: &SeededPath) -> StoreHash {
    StoreHash::from(*path.store_path.hash())
}

fn narinfo_uri(path: &SeededPath) -> String {
    format!("/{}.narinfo", path.store_path.hash())
}

fn nar_uri(path: &SeededPath) -> String {
    format!("/{}", path.narinfo.url)
}

async fn row(server: &TestServer, path: &SeededPath) -> Option<StorePathRecord> {
    server
        .state()
        .db()
        .get_path(&hash_of(path))
        .await
        .expect("the database answers")
}

async fn has_object(server: &TestServer, path: &SeededPath) -> bool {
    row(server, path)
        .await
        .is_some_and(|row| row.object_key.is_some())
}

async fn accessed_at(server: &TestServer, path: &SeededPath) -> DateTime<Utc> {
    row(server, path)
        .await
        .expect("the path is stored")
        .last_access_at
}

async fn stored_objects(server: &TestServer) -> usize {
    server.state().storage().list(None).count().await
}

/// Pulls the narinfo and the NAR of the path through the server.
async fn pull(server: &TestServer, path: &SeededPath) {
    assert_eq!(get(server, &narinfo_uri(path)).await.status, StatusCode::OK);
    assert_eq!(get(server, &nar_uri(path)).await.status, StatusCode::OK);
}

/// A budget that evicts upstream copies as soon as they pass `bytes`, down to `bytes`.
fn budget_of(bytes: usize) -> Budget {
    Budget {
        upstream_max_bytes: ByteSize(bytes as u64),
        start_percent: Percent(100),
        target_percent: Percent(100),
        ..Budget::default()
    }
}

/// A budget that deletes own builds as soon as they pass `bytes`, down to `bytes`.
fn own_budget_of(bytes: usize) -> Budget {
    Budget {
        own_max_bytes: ByteSize(bytes as u64),
        start_percent: Percent(100),
        target_percent: Percent(100),
        ..Budget::default()
    }
}

async fn device(server: &TestServer) -> DeviceId {
    server
        .state()
        .db()
        .add_device(
            &"laptop".parse().expect("a valid name"),
            &NewDeviceTokens {
                read: DeviceToken::generate().expect("random bytes").hash(),
                write: None,
            },
            server.state().clock().now(),
        )
        .await
        .expect("the device is added")
        .device
}

/// Records a push of the path now.
async fn push(server: &TestServer, device: DeviceId, path: &SeededPath) {
    server
        .state()
        .db()
        .record_pushes(device, &[hash_of(path)], server.state().clock().now())
        .await
        .expect("the push is recorded");
}

fn plain() -> Seed {
    Seed::new(Compression::None)
}

#[tokio::test]
async fn upstream_copies_are_evicted_only_above_the_start_and_then_down_to_the_target() {
    // Four copies of equal size; the limit is twice or once what they use
    for (row, limit_of, expected) in [("below the start", 2, 0), ("above the start", 1, 2)] {
        let upstream = FakeUpstream::start().await;
        let paths =
            [(); 4].map(|()| upstream.add_path(UpstreamSpec::new(Compression::None).padded(1000)));
        assert!(
            paths
                .iter()
                .all(|path| path.file.len() == paths[0].file.len())
        );
        let stored: usize = paths.iter().map(|path| path.file.len()).sum();
        let limit = stored * limit_of;
        let server = TestServer::builder()
            .upstream(&upstream)
            .budget(&Budget {
                upstream_max_bytes: ByteSize(limit as u64),
                start_percent: Percent(90),
                target_percent: Percent(50),
                ..Budget::default()
            })
            .start()
            .await;
        for path in &paths {
            pull(&server, path).await;
            server.advance_clock(TimeDelta::minutes(1));
        }
        let eviction = budget::evict_once(server.state()).await.unwrap();

        assert_eq!(eviction.objects, expected, "{row}");
        for (index, path) in paths.iter().enumerate() {
            assert_eq!(
                has_object(&server, path).await,
                index >= expected,
                "{row}: {index}"
            );
        }
    }
}

/// The own builds of `own_builds_go_by_root`: roots pushed a day apart, `old` and `new` share
/// a dependency, `fresh` is pushed within the grace, `stray` was uploaded and never pushed.
struct OwnBuilds {
    stray: SeededPath,
    old: SeededPath,
    old_only: SeededPath,
    shared: SeededPath,
    middle: SeededPath,
    new: SeededPath,
    fresh: SeededPath,
}

impl OwnBuilds {
    async fn seed(server: &TestServer) -> Self {
        let laptop = device(server).await;
        let stray = server.seed_own(plain()).await;
        let shared = server.seed_own(plain()).await;
        let old_only = server.seed_own(plain()).await;
        let old = server
            .seed_own(
                plain()
                    .referencing(shared.store_path.clone())
                    .referencing(old_only.store_path.clone()),
            )
            .await;
        let middle = server.seed_own(plain()).await;
        let new = server
            .seed_own(plain().referencing(shared.store_path.clone()))
            .await;
        push(server, laptop, &old).await;
        server.advance_clock(TimeDelta::days(1));
        push(server, laptop, &middle).await;
        server.advance_clock(TimeDelta::days(1));
        push(server, laptop, &new).await;
        server.advance_clock(TimeDelta::hours(7));
        let fresh = server.seed_own(plain()).await;
        push(server, laptop, &fresh).await;
        Self {
            stray,
            old,
            old_only,
            shared,
            middle,
            new,
            fresh,
        }
    }

    fn all(&self) -> [(&'static str, &SeededPath); 7] {
        [
            ("stray", &self.stray),
            ("old", &self.old),
            ("old_only", &self.old_only),
            ("shared", &self.shared),
            ("middle", &self.middle),
            ("new", &self.new),
            ("fresh", &self.fresh),
        ]
    }

    fn bytes(&self, names: &[&str]) -> usize {
        self.all()
            .iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(_, path)| path.file.len())
            .sum()
    }
}

/// A row: its name, the paths whose bytes make the limit, the paths kept, and whether the
/// builds stay over the target (`None`: the check left them alone).
type OwnRow<'a> = (&'a str, &'a [&'a str], &'a [&'a str], Option<bool>);

#[tokio::test]
async fn own_builds_go_by_root_in_the_order_of_their_last_push_down_to_the_limit() {
    let all = [
        "stray", "old", "old_only", "shared", "middle", "new", "fresh",
    ];
    let roots = ["old", "old_only", "shared", "middle", "new", "fresh"];
    let rows: [OwnRow; 5] = [
        ("within the limit", &all, &all, None),
        (
            "a path no root keeps goes first, no root is dropped",
            &roots,
            &roots,
            Some(false),
        ),
        (
            "the root pushed longest ago goes with what only it needs",
            &["shared", "middle", "new", "fresh"],
            &["shared", "middle", "new", "fresh"],
            Some(false),
        ),
        (
            "older roots go until the rest fits",
            &["shared", "new", "fresh"],
            &["shared", "new", "fresh"],
            Some(false),
        ),
        // A limit of 1 byte: everything outside the grace goes, the fresh root stays
        ("the grace is the floor", &[], &["fresh"], Some(true)),
    ];
    for (row, limit_of, kept, over_target) in rows {
        let probe = TestServer::start().await;
        let sizes = OwnBuilds::seed(&probe).await;
        let limit = sizes.bytes(limit_of).max(1);
        let server = TestServer::builder()
            .budget(&own_budget_of(limit))
            .start()
            .await;
        let builds = OwnBuilds::seed(&server).await;
        assert_eq!(builds.bytes(&all), sizes.bytes(&all), "seeds of equal size");

        let eviction = budget::evict_once(server.state()).await.unwrap();

        for (name, path) in builds.all() {
            let status = get(&server, &narinfo_uri(path)).await.status;
            let expected = if kept.contains(&name) {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            assert_eq!(status, expected, "{row}: {name}");
        }
        assert_eq!(eviction.own_paths, all.len() - kept.len(), "{row}");
        assert_eq!(
            eviction.own_bytes,
            (builds.bytes(&all) - builds.bytes(kept)) as i64,
            "{row}"
        );
        assert_eq!(eviction.own_over_target, over_target, "{row}");
    }
}

#[tokio::test]
async fn above_the_budget_the_least_recently_used_upstream_copies_lose_their_objects_first() {
    let upstream = FakeUpstream::start().await;
    let [a, b, c, d] =
        [(); 4].map(|()| upstream.add_path(UpstreamSpec::new(Compression::None).padded(1000)));
    // The budget holds two copies: the two that were used last stay
    let server = TestServer::builder()
        .upstream(&upstream)
        .budget(&budget_of(a.file.len() + d.file.len()))
        .start()
        .await;
    let own = server.seed_own(Seed::new(Compression::None)).await;
    for path in [&a, &b, &c, &d] {
        pull(&server, path).await;
        server.advance_clock(TimeDelta::minutes(1));
    }
    // `a` is used again, so `b` and `c` are the least recently used
    assert_eq!(get(&server, &nar_uri(&a)).await.body, a.file);
    access::flush(server.state()).await.unwrap();
    let before = server.state().db().stored_bytes().await.unwrap();
    assert!(before.upstream > a.file.len() as i64 + d.file.len() as i64);

    let eviction = budget::evict_once(server.state()).await.unwrap();

    assert_eq!(
        eviction,
        Eviction {
            objects: 2,
            bytes: (b.file.len() + c.file.len()) as i64,
            ..Eviction::default()
        }
    );
    assert!(has_object(&server, &a).await, "used last but one");
    assert!(!has_object(&server, &b).await, "least recently used");
    assert!(!has_object(&server, &c).await, "second least recently used");
    assert!(has_object(&server, &d).await);
    assert!(
        row(&server, &b).await.is_some() && row(&server, &c).await.is_some(),
        "the narinfos stay"
    );
    let after = server.state().db().stored_bytes().await.unwrap();
    assert!(after.upstream <= (a.file.len() + d.file.len()) as i64);
    assert_eq!(after.own, before.own, "own builds are never evicted");
    assert_eq!(
        stored_objects(&server).await,
        3,
        "two copies and the own build"
    );
    let own_nar = get(&server, &nar_uri(&own)).await;
    assert_eq!(own_nar.body, own.file);
    assert_eq!(
        after.upstream,
        (a.file.len() + d.file.len()) as i64,
        "exactly at the limit"
    );
    assert_eq!(
        budget::evict_once(server.state()).await.unwrap(),
        Eviction::default(),
        "nothing is evicted at the limit"
    );
}

#[tokio::test]
async fn an_evicted_copy_is_fetched_from_the_upstream_again_when_it_is_requested() {
    let upstream = FakeUpstream::start().await;
    let evicted = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let kept = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = TestServer::builder()
        .upstream(&upstream)
        .budget(&budget_of(kept.file.len()))
        .start()
        .await;
    pull(&server, &evicted).await;
    server.advance_clock(TimeDelta::minutes(1));
    pull(&server, &kept).await;
    access::flush(server.state()).await.unwrap();
    budget::evict_once(server.state()).await.unwrap();
    assert!(!has_object(&server, &evicted).await);
    server.advance_clock(TimeDelta::minutes(1));

    let again = get(&server, &nar_uri(&evicted)).await;
    // The check that follows sees the new access although no flush ran
    budget::evict_once(server.state()).await.unwrap();

    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.body, evicted.file);
    assert_eq!(upstream.nar_requests(&evicted), 2);
    assert_eq!(upstream.nar_requests(&kept), 1);
    assert!(
        has_object(&server, &evicted).await,
        "a copy fetched again is the most recently used"
    );
    assert!(!has_object(&server, &kept).await);
    assert_eq!(
        get(&server, &narinfo_uri(&evicted)).await.status,
        StatusCode::OK
    );
    assert_eq!(upstream.narinfo_requests(&evicted.store_path), 1);
}

#[tokio::test]
async fn access_times_reach_the_database_on_a_flush_with_one_write_per_path() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let other = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder().upstream(&upstream).start().await;
    pull(&server, &path).await;
    let created = accessed_at(&server, &path).await;
    access::flush(server.state()).await.unwrap();
    server.advance_clock(TimeDelta::minutes(10));
    let last = server.state().clock().now();

    for _ in 0..3 {
        get(&server, &nar_uri(&path)).await;
        get(&server, &narinfo_uri(&path)).await;
    }
    get(&server, &narinfo_uri(&other)).await;

    assert_eq!(
        accessed_at(&server, &path).await,
        created,
        "not written yet"
    );
    assert_eq!(server.state().pending_accesses(), 2, "one entry per path");
    assert_eq!(access::flush(server.state()).await.unwrap(), 2);
    assert_eq!(accessed_at(&server, &path).await, last);
    assert_eq!(accessed_at(&server, &other).await, last);
    assert_eq!(server.state().pending_accesses(), 0);
    assert_eq!(
        access::flush(server.state()).await.unwrap(),
        0,
        "nothing to write"
    );
}

#[tokio::test]
async fn nar_responses_of_upstream_paths_are_recorded_and_own_paths_are_not() {
    let upstream = FakeUpstream::start().await;
    let copy = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let own = server.seed_own(Seed::new(Compression::None)).await;
    let known_before = server.state().pending_accesses();

    get(&server, &narinfo_uri(&own)).await;
    let after_narinfo = server.state().pending_accesses();
    let missing = get(&server, "/nar/00000000000000000000000000000000.nar").await;
    let after_miss = server.state().pending_accesses();
    assert_eq!(get(&server, &nar_uri(&own)).await.status, StatusCode::OK);
    let after_own_nar = server.state().pending_accesses();
    pull(&server, &copy).await;

    assert_eq!(known_before, 0);
    assert_eq!(after_narinfo, 0);
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(after_miss, 0, "an unsuccessful response is no access");
    assert_eq!(after_own_nar, 0, "own paths are governed by their pushes");
    assert_eq!(server.state().pending_accesses(), 1);
}

#[tokio::test]
async fn a_failed_flush_keeps_the_access_times_for_the_next_flush() {
    let upstream = FakeUpstream::start().await;
    let copy = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder().upstream(&upstream).start().await;
    pull(&server, &copy).await;
    server.state().db().close().await;

    let flushed = access::flush(server.state()).await;

    assert!(flushed.is_err());
    assert_eq!(server.state().pending_accesses(), 1);
}

#[tokio::test]
async fn narinfos_without_a_nar_that_nobody_asked_for_within_the_retention_are_deleted() {
    let upstream = FakeUpstream::start().await;
    let [forgotten, asked_for, with_nar, just_asked] =
        [(); 4].map(|()| upstream.add_path(UpstreamSpec::new(Compression::None)));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let own = server.seed_own(Seed::new(Compression::None)).await;
    for path in [&forgotten, &asked_for, &just_asked] {
        get(&server, &narinfo_uri(path)).await;
    }
    pull(&server, &with_nar).await;
    server.advance_clock(TimeDelta::days(60));
    get(&server, &narinfo_uri(&asked_for)).await;
    access::flush(server.state()).await.unwrap();
    server.advance_clock(TimeDelta::days(31));
    // Asked for just now: recorded in memory, not flushed yet
    get(&server, &narinfo_uri(&just_asked)).await;

    let eviction = budget::evict_once(server.state()).await.unwrap();

    assert_eq!(eviction.narinfos, 1);
    assert!(
        row(&server, &just_asked).await.is_some(),
        "asked for a moment ago"
    );
    assert_eq!(eviction.objects, 0);
    assert!(row(&server, &forgotten).await.is_none(), "91 days unused");
    assert!(
        row(&server, &asked_for).await.is_some(),
        "asked for 31 days ago"
    );
    assert!(
        has_object(&server, &with_nar).await,
        "its object is within the budget"
    );
    assert_eq!(row(&server, &own).await.unwrap().origin, Origin::Own);
    // The path comes back from the upstream when it is asked for
    assert_eq!(
        get(&server, &narinfo_uri(&forgotten)).await.status,
        StatusCode::OK
    );
    assert_eq!(upstream.narinfo_requests(&forgotten.store_path), 2);
}
