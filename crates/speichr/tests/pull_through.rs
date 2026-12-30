//! A path that the server does not have is fetched from the upstreams: the narinfo on its first
//! request, the NAR on the first request for it. The upstream is a fake on a free port.

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use chrono::{DateTime, TimeZone, Utc};
use common::{get, request, send, send_streamed, start};
use futures::StreamExt;
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};
use speichr::testing::{
    Corruption, FakeUpstream, NarinfoAnswer, SeededPath, Signer, TestServer, UpstreamSpec,
};
use speichr_db::{Origin, StoreHash, StorePathRecord};
use speichr_protocol::{Compression, FileHash, FileSize, NarInfo, SecretKey, Sha256Hash};
use speichr_settings::ByteSize;

const UNKNOWN_HASH: &str = "00000000000000000000000000000000";

fn hash_of(path: &SeededPath) -> StoreHash {
    StoreHash::from(*path.store_path.hash())
}

fn narinfo_uri(path: &SeededPath) -> String {
    format!("/{}.narinfo", path.store_path.hash())
}

/// The URL a client uses for the NAR of the path.
fn nar_uri(path: &SeededPath) -> String {
    format!("/{}", path.narinfo.url)
}

fn long_ago() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid date")
}

async fn server_with(upstream: &FakeUpstream) -> TestServer {
    TestServer::builder().upstream(upstream).start().await
}

async fn row(server: &TestServer, path: &SeededPath) -> Option<StorePathRecord> {
    server
        .state()
        .db()
        .get_path(&hash_of(path))
        .await
        .expect("the database answers")
}

async fn has_miss(server: &TestServer, hash: &StoreHash) -> bool {
    server
        .state()
        .db()
        .miss_checked_since(hash, long_ago())
        .await
        .expect("the database answers")
}

async fn pending_objects(server: &TestServer) -> usize {
    let far_future = Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0).single().unwrap();
    server
        .state()
        .db()
        .pending_objects_page(
            far_future,
            None,
            std::num::NonZeroUsize::new(1_000).unwrap(),
        )
        .await
        .expect("the database answers")
        .len()
}

async fn stored_objects(server: &TestServer) -> usize {
    server.state().storage().list(None).count().await
}

#[tokio::test]
async fn a_narinfo_the_server_does_not_have_is_fetched_verified_stored_and_served_unchanged() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = server_with(&upstream).await;

    let first = get(&server, &narinfo_uri(&path)).await;
    let second = get(&server, &narinfo_uri(&path)).await;

    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(second.text(), first.text());
    let parsed: NarInfo = first.text().parse().unwrap();
    assert_eq!(
        parsed, path.narinfo,
        "fields and upstream signature as served"
    );
    assert!(parsed.verify(&[upstream.public_key()]));
    assert!(!parsed.verify(&[server.public_key()]), "not re-signed");
    assert_eq!(upstream.narinfo_requests(&path.store_path), 1);
    let stored = row(&server, &path).await.expect("the path is stored");
    assert_eq!(stored.origin, Origin::Upstream);
    assert_eq!(stored.object_key, None);
    assert_eq!(
        stored.upstream_url,
        Some(format!("{}{}", upstream.url(), path.narinfo.url))
    );
}

#[tokio::test]
async fn a_narinfo_that_is_not_acceptable_is_not_stored_and_not_found() {
    type Prepare = fn(&FakeUpstream) -> SeededPath;
    let cases: [(&str, Prepare); 5] = [
        ("signed by a key that is not trusted", |upstream| {
            let other_key = SecretKey::generate("other-1").unwrap();
            upstream.add_path(
                UpstreamSpec::new(Compression::None).signed_by(Signer::Key(Box::new(other_key))),
            )
        }),
        ("not signed", |upstream| {
            upstream.add_path(UpstreamSpec::new(Compression::None).signed_by(Signer::Nobody))
        }),
        ("for another store path", |upstream| {
            let original = upstream.add_path(UpstreamSpec::new(Compression::None));
            let other = upstream.add_path(UpstreamSpec::new(Compression::None));
            upstream.serve_narinfo_under(other.store_path.hash(), &original);
            other
        }),
        ("without FileHash and FileSize", |upstream| {
            upstream.add_path(UpstreamSpec::new(Compression::None).without_file_hash())
        }),
        ("with a NAR URL on another host", |upstream| {
            upstream.add_path(
                UpstreamSpec::new(Compression::None).with_nar_url("http://127.0.0.2:1/nar/x.nar"),
            )
        }),
    ];
    for (name, prepare) in cases {
        let upstream = FakeUpstream::start().await;
        let path = prepare(&upstream);
        let server = server_with(&upstream).await;

        let answer = get(&server, &narinfo_uri(&path)).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{name}");
        assert_eq!(row(&server, &path).await, None, "{name}");
    }
}

#[tokio::test]
async fn the_upstreams_are_asked_in_order_and_an_unacceptable_answer_falls_through() {
    let first = FakeUpstream::start().await;
    let second = FakeUpstream::start().await;
    let third = FakeUpstream::start().await;
    let path = second.add_path(UpstreamSpec::new(Compression::None));
    // The first upstream has the path with a signature that nobody trusts
    first.add_copy(
        &path,
        Signer::Key(Box::new(SecretKey::generate("other-1").unwrap())),
    );
    third.add_copy(&path, Signer::Upstream);
    let server = TestServer::builder()
        .upstream(&first)
        .upstream(&second)
        .upstream(&third)
        .start()
        .await;

    let answer = get(&server, &narinfo_uri(&path)).await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(first.narinfo_requests(&path.store_path), 1);
    assert_eq!(second.narinfo_requests(&path.store_path), 1);
    assert_eq!(third.narinfo_requests(&path.store_path), 0);
    let stored = row(&server, &path).await.unwrap();
    assert_eq!(
        stored.upstream_url,
        Some(format!("{}{}", second.url(), path.narinfo.url))
    );
}

#[tokio::test]
async fn concurrent_requests_for_a_new_narinfo_store_it_once_and_all_get_it() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = server_with(&upstream).await;

    let requests: Vec<_> = (0..5)
        .map(|_| {
            let router = server.router();
            let uri = narinfo_uri(&path);
            tokio::spawn(async move { send(router, Method::GET, &uri, &[]).await })
        })
        .collect();

    for request in requests {
        let answer = request.await.unwrap();
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.text(), path.narinfo.to_string());
    }
}

#[tokio::test]
async fn an_upstream_that_does_not_have_the_path_is_asked_again_only_after_the_negative_ttl() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let unknown = format!("/{UNKNOWN_HASH}.narinfo");
    let server = TestServer::builder()
        .upstream(&upstream)
        .negative_ttl(chrono::TimeDelta::seconds(300))
        .start()
        .await;
    let unknown_requests = || upstream.requests(&unknown);

    let first = get(&server, &unknown).await;
    let within_ttl = {
        server.advance_clock(chrono::TimeDelta::seconds(299));
        get(&server, &unknown).await
    };
    let requests_within_ttl = unknown_requests();
    server.advance_clock(chrono::TimeDelta::seconds(2));
    let after_ttl = get(&server, &unknown).await;

    assert_eq!(first.status, StatusCode::NOT_FOUND);
    assert_eq!(within_ttl.status, StatusCode::NOT_FOUND);
    assert_eq!(after_ttl.status, StatusCode::NOT_FOUND);
    assert_eq!(requests_within_ttl, 1);
    assert_eq!(unknown_requests(), 2);
    // The path that is there is not affected by the misses
    assert_eq!(
        get(&server, &narinfo_uri(&path)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_upstream_that_fails_gives_not_found_without_remembering_a_miss() {
    #[derive(Debug, Clone, Copy)]
    enum Failure {
        ServerError,
        Timeout,
        Unreachable,
    }
    for failure in [Failure::ServerError, Failure::Timeout, Failure::Unreachable] {
        let upstream = FakeUpstream::start().await;
        let path = upstream.add_path(UpstreamSpec::new(Compression::None));
        match failure {
            Failure::ServerError => upstream.answer_narinfos(NarinfoAnswer::ServerError),
            Failure::Timeout => upstream.answer_narinfos(NarinfoAnswer::Hang),
            Failure::Unreachable => {}
        }
        let server = TestServer::builder()
            .upstream(&upstream)
            .upstream_timeout(Duration::from_millis(100))
            .start()
            .await;
        let reachable = match failure {
            Failure::Unreachable => {
                drop(upstream);
                None
            }
            _ => Some(upstream),
        };

        let failed = get(&server, &narinfo_uri(&path)).await;
        let recorded = has_miss(&server, &hash_of(&path)).await;

        assert_eq!(failed.status, StatusCode::NOT_FOUND, "{failure:?}");
        assert!(!recorded, "{failure:?}: a miss was remembered");
        if let Some(upstream) = reachable {
            upstream.answer_narinfos(NarinfoAnswer::Normal);
            let recovered = get(&server, &narinfo_uri(&path)).await;
            assert_eq!(recovered.status, StatusCode::OK, "{failure:?}");
        }
    }
}

#[tokio::test]
async fn narinfo_lookups_do_not_wait_for_nar_downloads_when_the_limit_is_small() {
    let upstream = FakeUpstream::start().await;
    let downloading = upstream.add_path(UpstreamSpec::new(Compression::None));
    let looked_up = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder()
        .upstream(&upstream)
        .max_concurrent_upstream_requests(1)
        .start()
        .await;
    get(&server, &narinfo_uri(&downloading)).await;
    upstream.hold_nars();
    let router = server.router();
    let uri = nar_uri(&downloading);
    let download = tokio::spawn(async move { send(router, Method::GET, &uri, &[]).await });
    upstream.wait_for_nar_requests(1).await;

    let answer = get(&server, &narinfo_uri(&looked_up)).await;

    assert_eq!(answer.status, StatusCode::OK);
    upstream.release_nars();
    assert_eq!(download.await.unwrap().status, StatusCode::OK);
}

#[tokio::test]
async fn the_first_request_for_a_nar_streams_it_from_the_upstream_and_stores_it_with_its_real_file_hash_and_size()
 {
    let cases = [
        ("plain", Compression::None, false),
        ("zstd", Compression::Zstd, false),
        (
            "plain, stale FileHash and FileSize",
            Compression::None,
            true,
        ),
        ("zstd, stale FileHash and FileSize", Compression::Zstd, true),
    ];
    for (name, compression, stale) in cases {
        let upstream = FakeUpstream::start().await;
        let mut spec = UpstreamSpec::new(compression);
        if stale {
            spec = spec.with_stale_file_info();
        }
        let path = upstream.add_path(spec);
        let server = server_with(&upstream).await;
        get(&server, &narinfo_uri(&path)).await;

        let first = get(&server, &nar_uri(&path)).await;
        let second = get(&server, &nar_uri(&path)).await;

        assert_eq!(first.status, StatusCode::OK, "{name}");
        assert_eq!(first.body, path.file, "{name}");
        // The length is not known before the check: the FileSize of the narinfo may be stale
        assert_eq!(first.header("content-length"), None, "{name}");
        assert_eq!(second.body, path.file, "{name}");
        assert_eq!(upstream.nar_requests(&path), 1, "{name}");
        let stored = row(&server, &path).await.unwrap();
        assert!(stored.object_key.is_some(), "{name}: no object key");
        let real_hash = FileHash::new(Sha256Hash::from_bytes(Sha256::digest(&path.file).into()));
        assert_eq!(stored.file_hash, Some(real_hash.to_string()), "{name}");
        assert_eq!(stored.file_size, Some(path.file.len() as i64), "{name}");
        let narinfo = get(&server, &narinfo_uri(&path)).await;
        let narinfo: NarInfo = String::from_utf8(narinfo.body).unwrap().parse().unwrap();
        assert_eq!(narinfo.file_hash, Some(real_hash), "{name}");
        assert_eq!(
            narinfo.file_size.map(FileSize::get),
            Some(path.file.len() as u64),
            "{name}"
        );
        assert_eq!(narinfo.nar_hash, path.narinfo.nar_hash, "{name}");
        assert_eq!(narinfo.signatures, path.narinfo.signatures, "{name}");
        assert_eq!(pending_objects(&server).await, 0, "{name}");
        assert_eq!(stored_objects(&server).await, 1, "{name}");
    }
}

#[tokio::test]
async fn a_client_over_http_gets_the_whole_file_of_a_nar_whose_narinfo_has_a_stale_file_size() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::Zstd).with_stale_file_info());
    let server = server_with(&upstream).await;
    let http = reqwest::Client::new();
    let base = server.url();
    http.get(format!("{base}{}", narinfo_uri(&path)))
        .send()
        .await
        .unwrap();

    let first = http
        .get(format!("{base}{}", nar_uri(&path)))
        .send()
        .await
        .unwrap();
    let status = first.status();
    let body = first.bytes().await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.expect("the body ends without an error"), path.file);
}

#[tokio::test]
async fn head_of_a_nar_that_is_not_stored_does_not_fetch_and_does_not_state_the_unverified_size() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::Zstd).with_stale_file_info());
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;

    let answer = request(&server, Method::HEAD, &nar_uri(&path), &[]).await;

    assert_eq!(answer.status, StatusCode::OK);
    // The FileSize of the narinfo is not signed and may be stale, so the HEAD does not repeat it
    assert_eq!(answer.header("content-length"), None);
    let over_http = reqwest::Client::new()
        .head(format!("{}{}", server.url(), nar_uri(&path)))
        .send()
        .await
        .unwrap();
    assert_eq!(over_http.status(), StatusCode::OK);
    assert!(over_http.headers().get("content-length").is_none());
    assert!(answer.body.is_empty());
    assert_eq!(upstream.nar_requests(&path), 0);
}

#[tokio::test]
async fn a_range_request_for_a_nar_that_is_not_stored_waits_for_the_fetch_and_gets_the_range() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;
    let length = path.file.len();
    let range = [("range", "bytes=10-")];

    let first = request(&server, Method::GET, &nar_uri(&path), &range).await;
    let stored = request(&server, Method::GET, &nar_uri(&path), &range).await;

    for (name, answer) in [("fetching", &first), ("stored", &stored)] {
        assert_eq!(answer.status, StatusCode::PARTIAL_CONTENT, "{name}");
        assert_eq!(answer.body, path.file[10..], "{name}");
        assert_eq!(
            answer.header("content-range"),
            Some(format!("bytes 10-{}/{length}", length - 1).as_str()),
            "{name}"
        );
    }
    assert_eq!(upstream.nar_requests(&path), 1);
    assert!(row(&server, &path).await.unwrap().object_key.is_some());
}

#[tokio::test]
async fn a_range_request_for_a_nar_whose_fetch_fails_gets_bad_gateway() {
    let upstream = FakeUpstream::start().await;
    let path =
        upstream.add_path(UpstreamSpec::new(Compression::None).corrupted(Corruption::Truncated));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;

    let answer = request(
        &server,
        Method::GET,
        &nar_uri(&path),
        &[("range", "bytes=10-")],
    )
    .await;

    assert_eq!(answer.status, StatusCode::BAD_GATEWAY);
    assert_eq!(row(&server, &path).await.unwrap().object_key, None);
    assert_eq!(pending_objects(&server).await, 0);
}

#[tokio::test]
async fn parallel_requests_for_a_nar_cause_one_upstream_fetch_and_all_get_the_whole_nar() {
    const CLIENTS: usize = 5;
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;
    upstream.hold_nars();
    let hash = hash_of(&path);
    let spawn_request = || {
        let router = server.router();
        let uri = nar_uri(&path);
        tokio::spawn(async move { send(router, Method::GET, &uri, &[]).await })
    };

    // The first request starts the fetch; the upstream holds its NAR until all have joined
    let mut requests = vec![spawn_request()];
    upstream.wait_for_nar_requests(1).await;
    requests.extend((1..CLIENTS).map(|_| spawn_request()));
    while server.state().waiting_for_nar(&hash) < CLIENTS - 1 {
        tokio::task::yield_now().await;
    }
    upstream.release_nars();

    for request in requests {
        let answer = request.await.unwrap();
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.body, path.file);
    }
    assert_eq!(upstream.nar_requests(&path), 1);
    assert_eq!(pending_objects(&server).await, 0);
}

#[tokio::test]
async fn a_client_that_disconnects_does_not_stop_the_fetch_for_the_requests_that_wait() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;
    upstream.hold_nars();
    let spawn_request = || {
        let router = server.router();
        let uri = nar_uri(&path);
        tokio::spawn(async move { send(router, Method::GET, &uri, &[]).await })
    };
    let client = spawn_request();
    upstream.wait_for_nar_requests(1).await;
    let waiting = spawn_request();
    while server.state().waiting_for_nar(&hash_of(&path)) < 1 {
        tokio::task::yield_now().await;
    }

    client.abort();
    assert!(client.await.is_err_and(|error| error.is_cancelled()));
    upstream.release_nars();
    let waited = waiting.await.unwrap();
    // A request that reads what the fetch stored, but never starts another
    let later = get(&server, &nar_uri(&path)).await;

    for (name, answer) in [("the request that waited", waited), ("a later one", later)] {
        assert_eq!(answer.status, StatusCode::OK, "{name}");
        assert_eq!(answer.body, path.file, "{name}");
    }
    assert_eq!(upstream.nar_requests(&path), 1);
    assert!(row(&server, &path).await.unwrap().object_key.is_some());
    assert_eq!(pending_objects(&server).await, 0);
}

#[tokio::test]
async fn a_client_that_does_not_read_is_dropped_after_the_timeout_and_the_nar_is_stored() {
    let upstream = FakeUpstream::start().await;
    // An uncompressed NAR of 4 MiB reaches the server in many more chunks than the channel holds
    let path = upstream.add_path(UpstreamSpec::new(Compression::None).padded(4 * 1024 * 1024));
    let server = TestServer::builder()
        .upstream(&upstream)
        .upstream_timeout(Duration::from_secs(30))
        .client_stall_timeout(Duration::from_millis(50))
        .start()
        .await;
    get(&server, &narinfo_uri(&path)).await;

    let response = start(server.router(), &nar_uri(&path)).await;
    while row(&server, &path).await.unwrap().object_key.is_none() {
        tokio::task::yield_now().await;
    }
    let slow = response.into_body().collect().await;
    let stored = get(&server, &nar_uri(&path)).await;

    assert!(
        slow.map_or(true, |body| body.to_bytes().len() < path.file.len()),
        "the slow client got the whole NAR"
    );
    assert_eq!(stored.body, path.file);
    assert_eq!(upstream.nar_requests(&path), 1);
    assert_eq!(pending_objects(&server).await, 0);
}

#[tokio::test]
async fn a_request_that_waits_for_a_fetch_that_fails_gets_bad_gateway() {
    let upstream = FakeUpstream::start().await;
    let path =
        upstream.add_path(UpstreamSpec::new(Compression::None).corrupted(Corruption::Truncated));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;
    upstream.hold_nars();
    let spawn_request = || {
        let router = server.router();
        let uri = nar_uri(&path);
        tokio::spawn(async move { send_streamed(router, Method::GET, &uri, &[]).await })
    };
    let leader = spawn_request();
    upstream.wait_for_nar_requests(1).await;
    let waiting = spawn_request();
    while server.state().waiting_for_nar(&hash_of(&path)) < 1 {
        tokio::task::yield_now().await;
    }

    upstream.release_nars();
    let waited = waiting.await.unwrap();
    let led = leader.await.unwrap();

    assert_eq!(waited.status, StatusCode::BAD_GATEWAY);
    assert!(led.status != StatusCode::OK || led.body.is_err());
    assert_eq!(row(&server, &path).await.unwrap().object_key, None);
}

#[tokio::test]
async fn at_most_five_redirects_of_an_upstream_are_followed() {
    let cases = [
        ("five redirects", 5, StatusCode::OK),
        ("six redirects", 6, StatusCode::BAD_GATEWAY),
    ];
    for (name, hops, expected) in cases {
        let upstream = FakeUpstream::start().await;
        let path = upstream.add_path(UpstreamSpec::new(Compression::None));
        upstream.redirect_nar_times(&path, hops);
        let server = server_with(&upstream).await;
        get(&server, &narinfo_uri(&path)).await;

        let answer = get(&server, &nar_uri(&path)).await;

        assert_eq!(answer.status, expected, "{name}");
    }
}

#[tokio::test]
async fn a_redirect_of_an_upstream_is_followed_only_within_its_host() {
    let cases = [("to the same host", true), ("to another host", false)];
    for (name, same_host) in cases {
        let upstream = FakeUpstream::start().await;
        let other = FakeUpstream::start().await;
        let path = upstream.add_path(UpstreamSpec::new(Compression::None));
        other.add_copy(&path, Signer::Upstream);
        let target = if same_host { &upstream } else { &other };
        upstream.redirect_nar(
            &path,
            format!("{}{}?redirected", target.url(), path.narinfo.url),
        );
        let server = server_with(&upstream).await;
        get(&server, &narinfo_uri(&path)).await;

        let answer = get(&server, &nar_uri(&path)).await;

        if same_host {
            assert_eq!(answer.status, StatusCode::OK, "{name}");
            assert_eq!(answer.body, path.file, "{name}");
        } else {
            assert_eq!(answer.status, StatusCode::BAD_GATEWAY, "{name}");
            assert_eq!(
                other.nar_requests(&path),
                0,
                "{name}: the other host was asked"
            );
        }
    }
}

#[tokio::test]
async fn a_nar_that_does_not_match_its_signed_nar_hash_and_size_is_not_stored_and_fetched_again() {
    let cases = [
        (
            "a byte differs",
            UpstreamSpec::new(Compression::None).corrupted(Corruption::FlippedByte),
            None,
        ),
        (
            "a byte differs, zstd",
            UpstreamSpec::new(Compression::Zstd).corrupted(Corruption::FlippedByte),
            None,
        ),
        (
            "the file is shorter",
            UpstreamSpec::new(Compression::None).corrupted(Corruption::Truncated),
            None,
        ),
        (
            "the file is shorter, zstd",
            UpstreamSpec::new(Compression::Zstd).corrupted(Corruption::Truncated),
            None,
        ),
        (
            "the file is longer",
            UpstreamSpec::new(Compression::None).corrupted(Corruption::Extended),
            None,
        ),
        (
            "the NAR is longer than its NarSize",
            UpstreamSpec::new(Compression::None).with_nar_size(100),
            None,
        ),
        (
            "the NAR is longer than its NarSize, zstd",
            UpstreamSpec::new(Compression::Zstd).with_nar_size(100),
            None,
        ),
        (
            "the file is far longer than the NAR allows, whatever its FileSize says",
            UpstreamSpec::new(Compression::Zstd)
                .corrupted(Corruption::EmptyZstdBlocks(2000))
                .with_stale_file_info(),
            // Without a margin the bound of the compressed file is reached first
            Some(ByteSize(0)),
        ),
    ];
    for (name, spec, margin) in cases {
        let upstream = FakeUpstream::start().await;
        let path = upstream.add_path(spec);
        let mut builder = TestServer::builder().upstream(&upstream);
        if let Some(margin) = margin {
            builder = builder.compressed_margin(margin);
        }
        let server = builder.start().await;
        get(&server, &narinfo_uri(&path)).await;

        for attempt in 1..=2 {
            let answer = send_streamed(server.router(), Method::GET, &nar_uri(&path), &[]).await;

            // A failure before the first chunk is a 502, a later one aborts the body
            let complete = answer.status == StatusCode::OK && answer.body.is_ok();
            assert!(!complete, "{name}: the client got a complete answer");
            assert_eq!(upstream.nar_requests(&path), attempt, "{name}");
        }
        assert_eq!(
            row(&server, &path).await.unwrap().object_key,
            None,
            "{name}"
        );
        assert_eq!(pending_objects(&server).await, 0, "{name}");
        assert_eq!(stored_objects(&server).await, 0, "{name}");
    }
}

#[tokio::test]
async fn an_upstream_that_fails_the_nar_gives_bad_gateway_and_leaves_nothing_behind() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = server_with(&upstream).await;
    get(&server, &narinfo_uri(&path)).await;
    upstream.fail_nars();

    let answer = get(&server, &nar_uri(&path)).await;

    assert_eq!(answer.status, StatusCode::BAD_GATEWAY);
    assert_eq!(row(&server, &path).await.unwrap().object_key, None);
    assert_eq!(pending_objects(&server).await, 0);
}
