mod common;

use std::ops::Range;

use axum::http::{Method, StatusCode};
use common::{get, request};
use speichr::testing::{Seed, TestServer};
use speichr_protocol::{Compression, NarInfo, StorePath};
use speichr_rustfs_testcontainer::RustFsContainer;
use speichr_settings::S3;
use speichr_storage::{PartSize, Storage};

const UNKNOWN_HASH: &str = "00000000000000000000000000000000";

/// `/nar/<hash>.nar<extension>` of the seeded path.
fn nar_uri(path: &StorePath, extension: &str) -> String {
    format!("/nar/{}.nar{extension}", path.hash())
}

#[tokio::test]
async fn the_narinfo_of_a_seeded_path_is_rendered_from_the_database_and_signed() {
    let server = TestServer::start().await;
    let reference: StorePath = "7ypxsy3brpkc0w6jbd9ly3zvqcr1d1xi-glibc-2.40-66"
        .parse()
        .unwrap();
    let deriver: StorePath = "h3b3r0w1bk7qzy2f8a2vlz1z9ihn1n3k-speichr-test.drv"
        .parse()
        .unwrap();
    let seeded = server
        .seed_own(
            Seed::new(Compression::Zstd)
                .referencing(reference)
                .deriver(deriver),
        )
        .await;

    let answer = get(&server, &format!("/{}.narinfo", seeded.store_path.hash())).await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("text/x-nix-narinfo"));
    let info = &seeded.narinfo;
    assert_eq!(
        answer.text(),
        format!(
            "StorePath: {path}\nURL: nar/{hash}.nar.zst\nCompression: zstd\nFileHash: {file_hash}\n\
             FileSize: {file_size}\nNarHash: {nar_hash}\nNarSize: {nar_size}\n\
             References: 7ypxsy3brpkc0w6jbd9ly3zvqcr1d1xi-glibc-2.40-66\n\
             Deriver: h3b3r0w1bk7qzy2f8a2vlz1z9ihn1n3k-speichr-test.drv\nSig: {signature}\n",
            path = seeded.store_path,
            hash = seeded.store_path.hash(),
            file_hash = info.file_hash.unwrap(),
            file_size = info.file_size.unwrap(),
            nar_hash = info.nar_hash,
            nar_size = info.nar_size,
            signature = info.signatures[0],
        )
    );
    let parsed: NarInfo = answer.text().parse().unwrap();
    assert_eq!(&parsed, info);
    assert!(parsed.verify(&[server.public_key()]));
}

#[tokio::test]
async fn a_narinfo_request_for_a_malformed_or_unknown_hash_is_refused() {
    let server = TestServer::start().await;
    let rows = [
        ("unknown hash", UNKNOWN_HASH, StatusCode::NOT_FOUND),
        ("too short", "abc", StatusCode::BAD_REQUEST),
        (
            "outside the alphabet",
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            StatusCode::BAD_REQUEST,
        ),
    ];

    for (name, hash, status) in rows {
        for method in [Method::GET, Method::HEAD] {
            let answer = request(&server, method.clone(), &format!("/{hash}.narinfo"), &[]).await;

            assert_eq!(answer.status, status, "{name} {method}");
        }
    }
}

#[tokio::test]
async fn head_answers_the_headers_of_a_narinfo_and_a_nar_without_a_body() {
    let server = TestServer::start().await;
    let seeded = server.seed_own(Seed::new(Compression::None)).await;
    let narinfo_uri = format!("/{}.narinfo", seeded.store_path.hash());
    let nar_uri = nar_uri(&seeded.store_path, "");

    let narinfo = request(&server, Method::HEAD, &narinfo_uri, &[]).await;
    let nar = request(&server, Method::HEAD, &nar_uri, &[]).await;

    let narinfo_length = get(&server, &narinfo_uri).await.body.len();
    assert_eq!(narinfo.status, StatusCode::OK);
    assert_eq!(narinfo.header("content-type"), Some("text/x-nix-narinfo"));
    assert_eq!(
        narinfo.header("content-length"),
        Some(narinfo_length.to_string().as_str())
    );
    assert!(narinfo.body.is_empty());
    assert_eq!(nar.status, StatusCode::OK);
    assert_eq!(nar.header("content-type"), Some("application/x-nix-nar"));
    assert_eq!(
        nar.header("content-length"),
        Some(seeded.file.len().to_string().as_str())
    );
    assert!(nar.body.is_empty());
}

#[tokio::test]
async fn the_nar_is_served_as_stored_under_the_extension_of_its_compression() {
    let server = TestServer::start().await;
    let plain = server.seed_own(Seed::new(Compression::None)).await;
    let zstd = server.seed_own(Seed::new(Compression::Zstd)).await;

    let rows = [
        ("uncompressed", nar_uri(&plain.store_path, ""), &plain.file),
        ("zstd", nar_uri(&zstd.store_path, ".zst"), &zstd.file),
    ];

    for (name, uri, expected) in rows {
        let answer = get(&server, &uri).await;

        assert_eq!(answer.status, StatusCode::OK, "{name}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/x-nix-nar"),
            "{name}"
        );
        assert_eq!(
            answer.header("content-length"),
            Some(expected.len().to_string().as_str()),
            "{name}"
        );
        assert_eq!(&answer.body, expected, "{name}");
    }
    assert_eq!(plain.file, plain.nar);
    assert_ne!(zstd.file, zstd.nar);
}

#[tokio::test]
async fn a_nar_request_that_does_not_match_a_stored_nar_is_refused() {
    let server = TestServer::start().await;
    let plain = server.seed_own(Seed::new(Compression::None)).await;
    let zstd = server.seed_own(Seed::new(Compression::Zstd)).await;
    let rows = [
        (
            "unknown path",
            format!("/nar/{UNKNOWN_HASH}.nar"),
            StatusCode::NOT_FOUND,
        ),
        (
            "zstd file asked as plain",
            nar_uri(&zstd.store_path, ""),
            StatusCode::NOT_FOUND,
        ),
        (
            "plain file asked as zstd",
            nar_uri(&plain.store_path, ".zst"),
            StatusCode::NOT_FOUND,
        ),
        (
            "other compression",
            nar_uri(&plain.store_path, ".xz"),
            StatusCode::NOT_FOUND,
        ),
        (
            "unknown extension",
            nar_uri(&plain.store_path, ".gz"),
            StatusCode::NOT_FOUND,
        ),
        (
            "not a NAR file",
            format!("/nar/{}.txt", plain.store_path.hash()),
            StatusCode::NOT_FOUND,
        ),
        (
            "malformed hash",
            "/nar/abc.nar".to_string(),
            StatusCode::BAD_REQUEST,
        ),
    ];

    for (name, uri, status) in rows {
        for method in [Method::GET, Method::HEAD] {
            let answer = request(&server, method.clone(), &uri, &[]).await;

            assert_eq!(answer.status, status, "{name} {method}");
        }
    }
}

#[tokio::test]
async fn a_path_whose_object_is_not_stored_yet_has_no_nar() {
    let server = TestServer::start().await;
    let seeded = server.seed_own(Seed::new(Compression::None)).await;
    let hash = seeded.store_path.hash().to_string().parse().unwrap();
    server
        .state()
        .db()
        .set_object_key(&hash, None)
        .await
        .unwrap();

    let answer = get(&server, &nar_uri(&seeded.store_path, "")).await;

    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    // The narinfo stays: an upstream path is fetched on the first request of its NAR
    let narinfo = get(&server, &format!("/{}.narinfo", seeded.store_path.hash())).await;
    assert_eq!(narinfo.status, StatusCode::OK);
}

/// One row of the range table: the header sent, the answer expected.
struct RangeRow {
    name: &'static str,
    header: String,
    if_range: Option<&'static str>,
    status: StatusCode,
    body: Range<usize>,
    content_range: Option<String>,
}

#[tokio::test]
async fn a_range_request_gets_the_bytes_asked_for_or_the_whole_object() {
    let server = TestServer::start().await;
    let seeded = server.seed_own(Seed::new(Compression::None)).await;
    let nar = &seeded.file;
    let size = nar.len();
    assert!(size > 20, "the NAR is long enough for the ranges below");
    let uri = nar_uri(&seeded.store_path, "");
    let part = |name, header: String, body: Range<usize>, content_range: String| RangeRow {
        name,
        header,
        if_range: None,
        status: StatusCode::PARTIAL_CONTENT,
        body,
        content_range: Some(content_range),
    };
    let whole = |name, header: &str| RangeRow {
        name,
        header: header.to_string(),
        if_range: None,
        status: StatusCode::OK,
        body: 0..size,
        content_range: None,
    };
    let rows = [
        part(
            "first ten bytes",
            "bytes=0-9".into(),
            0..10,
            format!("bytes 0-9/{size}"),
        ),
        part(
            "open end",
            "bytes=10-".into(),
            10..size,
            format!("bytes 10-{}/{size}", size - 1),
        ),
        part(
            "end beyond the size",
            format!("bytes=5-{}", size + 1000),
            5..size,
            format!("bytes 5-{}/{size}", size - 1),
        ),
        RangeRow {
            name: "unsatisfiable",
            header: format!("bytes={size}-"),
            if_range: None,
            status: StatusCode::RANGE_NOT_SATISFIABLE,
            body: 0..0,
            content_range: Some(format!("bytes */{size}")),
        },
        RangeRow {
            name: "last byte of the largest offset",
            header: format!("bytes={0}-{0}", u64::MAX),
            if_range: None,
            status: StatusCode::RANGE_NOT_SATISFIABLE,
            body: 0..0,
            content_range: Some(format!("bytes */{size}")),
        },
        RangeRow {
            if_range: Some("\"a-validator\""),
            ..whole("with If-Range", "bytes=0-9")
        },
        whole("several ranges", "bytes=0-1,4-5"),
        whole("suffix range", "bytes=-5"),
        whole("end before start", "bytes=9-3"),
        whole("not a number", "bytes=a-b"),
        whole("another unit", "items=0-1"),
    ];

    for RangeRow {
        name,
        header,
        if_range,
        status,
        body,
        content_range,
    } in rows
    {
        let mut headers = vec![("range", header.as_str())];
        headers.extend(if_range.map(|validator| ("if-range", validator)));
        let answer = request(&server, Method::GET, &uri, &headers).await;

        assert_eq!(answer.status, status, "{name}");
        assert_eq!(
            answer.header("content-range"),
            content_range.as_deref(),
            "{name}"
        );
        assert_eq!(answer.body, nar[body], "{name}");
        if status != StatusCode::RANGE_NOT_SATISFIABLE {
            assert_eq!(
                answer.header("content-length"),
                Some(answer.body.len().to_string().as_str()),
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn the_health_endpoints_report_the_process_and_its_database_and_storage() {
    let server = TestServer::start().await;

    let live = get(&server, "/health/live").await;
    let ready = get(&server, "/health/ready").await;

    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(ready.status, StatusCode::OK);
}

#[derive(Clone, Copy)]
enum Outage {
    Storage,
    MissingBucket,
    Database,
}

/// The storage of a row, with the container that serves it, which must live as long as the
/// server.
async fn storage_for(outage: Outage, dir: &std::path::Path) -> (Storage, Option<RustFsContainer>) {
    match outage {
        Outage::MissingBucket => {
            let rustfs = RustFsContainer::start().await.unwrap();
            let mut settings: S3 = toml::from_str(&rustfs.s3_toml()).unwrap();
            "no-such-bucket".clone_into(&mut settings.bucket);
            let storage = Storage::s3(&settings, PartSize::default()).unwrap();
            (storage, Some(rustfs))
        }
        Outage::Storage | Outage::Database => {
            (Storage::local(dir, PartSize::default()).unwrap(), None)
        }
    }
}

#[tokio::test]
async fn the_server_is_not_ready_while_its_storage_or_database_does_not_answer() {
    let rows = [
        ("storage", Outage::Storage, "the storage does not answer"),
        (
            "missing bucket",
            Outage::MissingBucket,
            "the storage does not answer",
        ),
        ("database", Outage::Database, "the database does not answer"),
    ];

    for (name, outage, reason) in rows {
        let dir = tempfile::tempdir().unwrap();
        let (storage, _rustfs) = storage_for(outage, &dir.path().join("storage")).await;
        let server = TestServer::builder().storage(storage).start().await;
        match outage {
            Outage::Storage => {
                // A file where the directory of the storage was: every request fails
                std::fs::remove_dir_all(dir.path().join("storage")).unwrap();
                std::fs::write(dir.path().join("storage"), b"not a directory").unwrap();
            }
            Outage::MissingBucket => {}
            Outage::Database => server.state().db().close().await,
        }

        let ready = get(&server, "/health/ready").await;
        let live = get(&server, "/health/live").await;

        assert_eq!(ready.status, StatusCode::SERVICE_UNAVAILABLE, "{name}");
        assert_eq!(ready.text(), reason, "{name}");
        assert_eq!(live.status, StatusCode::OK, "{name}");
    }
}
