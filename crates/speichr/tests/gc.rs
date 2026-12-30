//! The garbage collection of own builds. The schedule does not run in tests: they call
//! `gc::run_once` on a manual clock.

mod common;

use std::num::NonZeroUsize;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use bytes::Bytes;
use chrono::TimeDelta;
use common::get;
use futures::StreamExt;
use speichr::DeviceToken;
use speichr::gc::{self, GcConfig, GcSummary, Mode};
use speichr::testing::{Seed, SeededPath, TestServer};
use speichr_api::{MissingRequest, UPLOADS_MISSING};
use speichr_db::{DeviceId, NewDeviceTokens, PendingObject, StoreHash};
use speichr_protocol::Compression;
use speichr_storage::ObjectKey;

fn plain() -> Seed {
    Seed::new(Compression::None)
}

fn hash_of(path: &SeededPath) -> StoreHash {
    StoreHash::from(*path.store_path.hash())
}

async fn stored(server: &TestServer, path: &SeededPath) -> bool {
    server
        .state()
        .db()
        .get_path(&hash_of(path))
        .await
        .expect("the database answers")
        .is_some()
}

async fn status(server: &TestServer, uri: String) -> StatusCode {
    get(server, &uri).await.status
}

async fn narinfo_status(server: &TestServer, path: &SeededPath) -> StatusCode {
    status(server, format!("/{}.narinfo", path.store_path.hash())).await
}

async fn nar_status(server: &TestServer, path: &SeededPath) -> StatusCode {
    status(server, format!("/{}", path.narinfo.url)).await
}

async fn stored_objects(server: &TestServer) -> usize {
    server.state().storage().list(None).count().await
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

async fn collect(server: &TestServer) -> GcSummary {
    gc::run_once(server.state(), Mode::Delete)
        .await
        .expect("the collection runs")
}

#[tokio::test]
async fn an_expired_root_and_its_own_paths_answer_404_and_free_their_objects() {
    let server = TestServer::start().await;
    let laptop = device(&server).await;
    let dependency = server.seed_own(plain()).await;
    let root = server
        .seed_own(plain().referencing(dependency.store_path.clone()))
        .await;
    let kept = server.seed_own(plain()).await;
    push(&server, laptop, &root).await;
    server.advance_clock(TimeDelta::days(31));
    push(&server, laptop, &kept).await;
    // Downloads do not extend the life of an own path
    assert_eq!(nar_status(&server, &root).await, StatusCode::OK);
    speichr::access::flush(server.state()).await.unwrap();
    assert_eq!(stored_objects(&server).await, 3);

    let summary = collect(&server).await;

    assert_eq!(summary.paths, 2);
    assert_eq!(
        summary.bytes,
        (root.file.len() + dependency.file.len()) as i64
    );
    for gone in [&root, &dependency] {
        assert_eq!(narinfo_status(&server, gone).await, StatusCode::NOT_FOUND);
        assert_eq!(nar_status(&server, gone).await, StatusCode::NOT_FOUND);
    }
    assert_eq!(narinfo_status(&server, &kept).await, StatusCode::OK);
    assert_eq!(nar_status(&server, &kept).await, StatusCode::OK);
    assert_eq!(
        stored_objects(&server).await,
        1,
        "only the object of the live root"
    );
    assert_eq!(summary.pushes, 1, "the push of the expired root");
    assert!(
        collect(&server).await.is_empty(),
        "nothing is left to collect"
    );
}

#[tokio::test]
async fn an_upload_in_progress_and_a_committed_path_not_pushed_yet_stay_for_the_grace() {
    let server = TestServer::start().await;
    let db = server.state().db();
    let committed = server.seed_own(plain()).await;
    let intent_path = server.new_path(plain(), 0);
    let uploading = server.new_path(plain(), 0);
    let key = ObjectKey::new("nar/in-progress".to_owned()).expect("a valid key");
    let mut writer = server.state().storage().put(&key).await.expect("a writer");
    writer
        .write(Bytes::from_static(b"half a NAR"))
        .await
        .expect("a chunk is written");
    writer.complete().await.expect("the object is complete");
    db.insert_pending_object(&PendingObject {
        object_key: key.to_string(),
        hash: hash_of(&uploading),
        created_at: server.state().clock().now(),
    })
    .await
    .expect("the pending record is stored");
    let agent = device(&server).await;
    announce(&server, agent, &intent_path).await;
    server.advance_clock(TimeDelta::hours(5));

    let within_grace = collect(&server).await;

    assert!(within_grace.is_empty(), "{within_grace}");
    assert!(stored(&server, &committed).await);
    assert!(
        db.get_upload_intent(&hash_of(&intent_path))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        stored_objects(&server).await,
        2,
        "the NAR and the pending object"
    );

    server.advance_clock(TimeDelta::hours(2));
    let after_grace = collect(&server).await;

    assert_eq!(after_grace.paths, 1);
    assert_eq!(after_grace.pending_objects, 1);
    assert_eq!(after_grace.intents, 1);
    assert!(!stored(&server, &committed).await);
    assert!(
        db.get_upload_intent(&hash_of(&intent_path))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(stored_objects(&server).await, 0);
    assert!(
        db.pending_objects_page(
            server.state().clock().now() + TimeDelta::days(1),
            None,
            NonZeroUsize::new(1_000).unwrap(),
        )
        .await
        .unwrap()
        .is_empty()
    );
}

async fn announce(server: &TestServer, device: DeviceId, path: &SeededPath) {
    let info = path.path_info();
    server
        .state()
        .db()
        .put_upload_intents(&[speichr_db::UploadIntent {
            hash: hash_of(path),
            name: path.store_path.name().clone(),
            device,
            nar_hash: info.nar_hash,
            nar_size: info.nar_size,
            references: info.references,
            deriver: None,
            ca: None,
            created_at: server.state().clock().now(),
        }])
        .await
        .expect("the intent is stored");
}

#[tokio::test]
async fn a_path_reported_present_by_a_missing_paths_check_survives_until_its_push() {
    let server = TestServer::start().await;
    let token = server.add_device("agent").await;
    let laptop = device(&server).await;
    let checked = server.seed_own(plain()).await;
    let forgotten = server.seed_own(plain()).await;
    server.advance_clock(TimeDelta::hours(7));
    let request = MissingRequest {
        paths: vec![checked.path_info()],
    };
    let answer = send_json(&server, &token, &request).await;
    assert_eq!(answer, StatusCode::OK);

    let first = collect(&server).await;

    assert_eq!(first.paths, 1, "the path nobody asked about");
    assert!(stored(&server, &checked).await);
    assert!(!stored(&server, &forgotten).await);

    push(&server, laptop, &checked).await;
    server.advance_clock(TimeDelta::days(29));
    assert_eq!(collect(&server).await.paths, 0, "a live root");

    server.advance_clock(TimeDelta::days(2));
    assert_eq!(collect(&server).await.paths, 1, "the push expired");
}

async fn send_json(
    server: &TestServer,
    token: &DeviceToken,
    request: &MissingRequest,
) -> StatusCode {
    tower::ServiceExt::oneshot(
        server.router(),
        Request::builder()
            .method(Method::POST)
            .uri(UPLOADS_MISSING)
            .header("authorization", format!("Bearer {}", token.expose()))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_string(request).expect("the request serializes"),
            ))
            .expect("a valid request"),
    )
    .await
    .expect("the router answers")
    .status()
}

#[tokio::test]
async fn leftovers_of_unfinished_work_are_cleaned_after_their_periods() {
    let server = TestServer::start().await;
    let db = server.state().db();
    let laptop = device(&server).await;
    let pushed = server.seed_own(plain()).await;
    let intent_path = server.new_path(plain(), 0);
    let key = ObjectKey::new("nar/leftover".to_owned()).expect("a valid key");
    let mut writer = server.state().storage().put(&key).await.expect("a writer");
    writer.write(Bytes::from_static(b"x")).await.unwrap();
    writer.complete().await.unwrap();
    db.insert_pending_object(&PendingObject {
        object_key: key.to_string(),
        hash: hash_of(&intent_path),
        created_at: server.state().clock().now(),
    })
    .await
    .unwrap();
    // A leftover record whose key a live path names
    let live_key = db
        .get_path(&hash_of(&pushed))
        .await
        .unwrap()
        .and_then(|row| row.object_key)
        .expect("a seeded path has an object");
    db.insert_pending_object(&PendingObject {
        object_key: live_key,
        hash: hash_of(&pushed),
        created_at: server.state().clock().now(),
    })
    .await
    .unwrap();
    announce(&server, laptop, &intent_path).await;
    db.record_miss(&hash_of(&intent_path), server.state().clock().now())
        .await
        .unwrap();
    push(&server, laptop, &pushed).await;
    server.advance_clock(TimeDelta::days(1));
    let fresh_miss = server.new_path(plain(), 0);
    db.record_miss(&hash_of(&fresh_miss), server.state().clock().now())
        .await
        .unwrap();

    let summary = collect(&server).await;

    assert_eq!(
        summary,
        GcSummary {
            paths: 0,
            bytes: 0,
            pending_objects: 2,
            intents: 1,
            misses: 1,
            pushes: 0,
            ..GcSummary::default()
        },
        "the push is younger than the retention and the root stays"
    );
    assert!(
        db.miss_checked_since(
            &hash_of(&fresh_miss),
            server.state().clock().now() - TimeDelta::hours(1)
        )
        .await
        .unwrap()
    );
    assert!(stored(&server, &pushed).await);
    assert_eq!(
        nar_status(&server, &pushed).await,
        StatusCode::OK,
        "only the record of its object went"
    );

    server.advance_clock(TimeDelta::days(31));
    assert_eq!(collect(&server).await.pushes, 1);
    assert!(
        db.pushes_since(server.state().clock().now() - TimeDelta::days(60))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_dry_run_pages_through_the_paths_and_deletes_nothing() {
    let config = GcConfig {
        page_size: NonZeroUsize::MIN,
        ..GcConfig::default()
    };
    let server = TestServer::builder().gc(config).start().await;
    let paths = [
        server.seed_own(plain()).await,
        server.seed_own(plain()).await,
        server.seed_own(plain()).await,
    ];
    server.advance_clock(TimeDelta::days(1));

    let summary = gc::run_once(server.state(), Mode::DryRun).await.unwrap();

    assert_eq!(summary.paths, 3);
    assert_eq!(summary.would_delete.len(), 3);
    for path in &paths {
        assert!(stored(&server, path).await);
    }
    assert_eq!(stored_objects(&server).await, 3);
}
