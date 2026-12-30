//! The upload API through the router: which paths a device has to upload, the upload of a NAR
//! and the push of its roots.

mod common;

use std::io;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use common::Answer;
use futures::StreamExt;
use http_body_util::BodyExt;
use speichr::DeviceToken;
use speichr::testing::{FakeUpstream, NarinfoAnswer, Seed, SeededPath, TestServer, UpstreamSpec};
use speichr_api::{MissingRequest, MissingResponse, PushConflict, PushRequest};
use speichr_db::{Origin, StoreHash, UploadIntent};
use speichr_protocol::{Compression, NarInfo, NarSize, StorePath};
use tokio::sync::mpsc;
use tower::ServiceExt;

const NAR: &str = "application/x-nix-nar";

fn plain() -> Seed {
    Seed::new(Compression::None)
}

fn long_ago() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid date")
}

/// A device of the server, with its token, calling the upload API in process.
struct Agent<'a> {
    server: &'a TestServer,
    token: DeviceToken,
}

impl<'a> Agent<'a> {
    async fn new(server: &'a TestServer) -> Agent<'a> {
        let token = server.add_device("laptop").await;
        Self { server, token }
    }

    async fn call(&self, request: Request<Body>) -> Answer {
        call(self.server.router(), request).await
    }

    fn request(&self, method: Method, uri: &str) -> axum::http::request::Builder {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token.expose()))
    }

    async fn post_json(&self, uri: &str, body: String) -> Answer {
        let request = self
            .request(Method::POST, uri)
            .header("content-type", "application/json")
            .body(Body::from(body))
            .expect("a valid request");
        self.call(request).await
    }

    async fn missing(&self, paths: &[&SeededPath]) -> Answer {
        let request = MissingRequest {
            paths: paths.iter().map(|path| path.path_info()).collect(),
        };
        self.post_json(
            speichr_api::UPLOADS_MISSING,
            serde_json::to_string(&request).expect("the request serializes"),
        )
        .await
    }

    /// The paths the server asks for, which the answer must have named.
    async fn requested(&self, paths: &[&SeededPath]) -> Vec<StorePath> {
        let answer = self.missing(paths).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        let response: MissingResponse = serde_json::from_slice(&answer.body).expect("a response");
        response.upload
    }

    fn put_request(&self, path: &SeededPath, body: Body) -> Request<Body> {
        self.request(Method::PUT, &speichr_api::upload_path(&path.store_path))
            .header("content-type", NAR)
            .body(body)
            .expect("a valid request")
    }

    async fn put(&self, path: &SeededPath, nar: Vec<u8>) -> Answer {
        self.call(self.put_request(path, Body::from(nar))).await
    }

    async fn push(&self, roots: &[&SeededPath]) -> Answer {
        let request = PushRequest {
            roots: roots.iter().map(|path| path.store_path.clone()).collect(),
        };
        self.post_json(
            speichr_api::PUSHES,
            serde_json::to_string(&request).expect("the request serializes"),
        )
        .await
    }

    /// Asks for the path and uploads its NAR, as an agent does.
    async fn upload(&self, path: &SeededPath) {
        assert_eq!(self.requested(&[path]).await, vec![path.store_path.clone()]);
        let answer = self.put(path, path.nar.clone()).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.text());
    }
}

async fn call(router: Router, request: Request<Body>) -> Answer {
    let response = router
        .oneshot(request)
        .await
        .expect("the router answers every request");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("a readable body")
        .to_bytes()
        .to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

async fn get(server: &TestServer, uri: &str) -> Answer {
    let request = Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("a valid request");
    call(server.router(), request).await
}

async fn row(server: &TestServer, path: &SeededPath) -> Option<speichr_db::StorePathRecord> {
    server
        .state()
        .db()
        .get_path(&StoreHash::from(&path.store_path))
        .await
        .expect("the database answers")
}

async fn intent(server: &TestServer, path: &SeededPath) -> Option<UploadIntent> {
    server
        .state()
        .db()
        .get_upload_intent(&StoreHash::from(&path.store_path))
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

fn narinfo_uri(path: &SeededPath) -> String {
    format!("/{}.narinfo", path.store_path.hash())
}

/// Nothing of the path is visible or left behind: no row, no narinfo, no object, no pending write.
async fn assert_nothing_stored(server: &TestServer, path: &SeededPath, context: &str) {
    assert_eq!(row(server, path).await, None, "{context}: row");
    assert_eq!(
        get(server, &narinfo_uri(path)).await.status,
        StatusCode::NOT_FOUND,
        "{context}: narinfo"
    );
    assert_eq!(stored_objects(server).await, 0, "{context}: objects");
    assert_eq!(pending_objects(server).await, 0, "{context}: pending");
}

#[tokio::test]
async fn the_upload_api_needs_a_device_token() {
    let server = TestServer::start().await;
    let path = server.new_path(plain(), 0);
    let missing = serde_json::to_string(&MissingRequest { paths: vec![] }).unwrap();
    let push = serde_json::to_string(&PushRequest { roots: vec![] }).unwrap();
    let rows = [
        (
            "uploads/missing",
            Method::POST,
            speichr_api::UPLOADS_MISSING.to_string(),
            missing,
        ),
        (
            "uploads/<path>",
            Method::PUT,
            speichr_api::upload_path(&path.store_path),
            String::new(),
        ),
        (
            "pushes",
            Method::POST,
            speichr_api::PUSHES.to_string(),
            push,
        ),
    ];

    for (name, method, uri, body) in rows {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body))
            .expect("a valid request");

        let answer = call(server.router(), request).await;

        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{name}");
    }
}

#[tokio::test]
async fn a_path_an_upstream_has_is_not_requested_and_is_stored_as_an_upstream_path() {
    let upstream = FakeUpstream::start().await;
    let known = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let other_hash = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let unknown = server.new_path(plain(), 0);
    let agent = Agent::new(&server).await;
    // The agent's copy differs from the upstream's: the upstream copy wins, Nix would
    // substitute it anyway
    let mut different = other_hash.path_info();
    different.nar_hash = unknown.narinfo.nar_hash;
    let request = MissingRequest {
        paths: vec![known.path_info(), different, unknown.path_info()],
    };

    let answer = agent
        .post_json(
            speichr_api::UPLOADS_MISSING,
            serde_json::to_string(&request).unwrap(),
        )
        .await;

    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let response: MissingResponse = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(response.upload, vec![unknown.store_path.clone()]);
    for path in [&known, &other_hash] {
        let stored = row(&server, path).await.expect("stored from the upstream");
        assert_eq!(stored.origin, Origin::Upstream);
        assert_eq!(upstream.narinfo_requests(&path.store_path), 1);
    }
    assert_eq!(intent(&server, &known).await, None);
}

#[tokio::test]
async fn a_stored_path_is_not_requested_and_its_last_access_is_updated() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let own = server.seed_own(plain()).await;
    server.advance_clock(TimeDelta::hours(5));

    let requested = agent.requested(&[&own]).await;

    assert!(requested.is_empty());
    let stored = row(&server, &own).await.unwrap();
    assert_eq!(stored.last_access_at, server.state().clock().now());
    assert!(stored.last_access_at > stored.created_at);
}

#[tokio::test]
async fn an_unknown_path_is_requested_once_and_registers_the_intent_of_the_device() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let reference = server.new_path(plain(), 0);
    let path = server.new_path(plain().referencing(reference.store_path.clone()), 0);

    let requested = agent.requested(&[&path, &path]).await;

    assert_eq!(requested, vec![path.store_path.clone()], "listed once");
    let stored = intent(&server, &path).await.expect("an intent");
    let device = server
        .state()
        .db()
        .find_device_by_token(&agent.token.hash())
        .await
        .unwrap()
        .unwrap()
        .device;
    assert_eq!(stored.device, device);
    assert_eq!(stored.nar_hash, path.narinfo.nar_hash);
    assert_eq!(stored.nar_size, path.narinfo.nar_size);
    assert_eq!(stored.references, vec![reference.store_path.clone()]);
    assert_eq!(stored.created_at, server.state().clock().now());
}

#[tokio::test]
async fn a_path_no_upstream_has_is_requested_and_the_miss_is_remembered() {
    let upstream = FakeUpstream::start().await;
    let server = TestServer::builder().upstream(&upstream).start().await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);

    let first = agent.requested(&[&path]).await;
    let second = agent.requested(&[&path]).await;

    assert_eq!(first, vec![path.store_path.clone()]);
    assert_eq!(second, first);
    assert_eq!(upstream.narinfo_requests(&path.store_path), 1, "asked once");
    assert!(
        server
            .state()
            .db()
            .miss_checked_since(&StoreHash::from(&path.store_path), long_ago())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_upstream_that_fails_does_not_stop_an_upload_and_is_not_remembered_as_a_miss() {
    let upstream = FakeUpstream::start().await;
    let on_upstream = upstream.add_path(UpstreamSpec::new(Compression::None));
    upstream.answer_narinfos(NarinfoAnswer::ServerError);
    let server = TestServer::builder().upstream(&upstream).start().await;
    let agent = Agent::new(&server).await;

    let requested = agent.requested(&[&on_upstream]).await;

    assert_eq!(requested, vec![on_upstream.store_path.clone()]);
    assert!(
        !server
            .state()
            .db()
            .miss_checked_since(&StoreHash::from(&on_upstream.store_path), long_ago())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_request_that_is_invalid_or_too_large_is_rejected_naming_the_reason() {
    let server = TestServer::builder()
        .max_batch_paths(2)
        .upload_bytes_per_path(1000)
        .max_nar_size(1000)
        .start()
        .await;
    let agent = Agent::new(&server).await;
    let paths: Vec<SeededPath> = (0..3).map(|_| server.new_path(plain(), 0)).collect();
    let large = server.new_path(plain(), 2000);
    let large_named = format!("{} has", large.store_path);
    let oversized_body = format!(r#"{{"paths":[],"padding":"{}"}}"#, " ".repeat(3000));
    let good = serde_json::to_value(paths[0].path_info()).unwrap();
    let with = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut path = good.clone();
        change(&mut path);
        serde_json::json!({ "paths": [path] }).to_string()
    };
    let too_many = serde_json::to_string(&MissingRequest {
        paths: paths.iter().map(SeededPath::path_info).collect(),
    })
    .unwrap();
    let rows = [
        (
            "more paths than the limit",
            too_many,
            StatusCode::PAYLOAD_TOO_LARGE,
            "2",
        ),
        (
            "a request body larger than the paths allow",
            oversized_body,
            StatusCode::PAYLOAD_TOO_LARGE,
            "at most 2 paths",
        ),
        (
            "a NAR above the maximum size",
            serde_json::to_string(&MissingRequest {
                paths: vec![large.path_info()],
            })
            .unwrap(),
            StatusCode::PAYLOAD_TOO_LARGE,
            &large_named,
        ),
        (
            "an invalid store path",
            with(&|path| path["store_path"] = "/nix/store/not-a-path".into()),
            StatusCode::BAD_REQUEST,
            "/nix/store/not-a-path",
        ),
        (
            "an invalid reference",
            with(&|path| path["references"] = serde_json::json!(["/nix/store/x-y"])),
            StatusCode::BAD_REQUEST,
            "/nix/store/x-y",
        ),
        (
            "a deriver that is not a .drv",
            with(&|path| path["deriver"] = paths[1].store_path.to_string().into()),
            StatusCode::BAD_REQUEST,
            ".drv",
        ),
        ("not JSON", "paths".to_string(), StatusCode::BAD_REQUEST, ""),
    ];

    for (name, body, status, named) in rows {
        let answer = agent.post_json(speichr_api::UPLOADS_MISSING, body).await;

        assert_eq!(answer.status, status, "{name}: {}", answer.text());
        assert!(answer.text().contains(named), "{name}: {}", answer.text());
    }
}

#[tokio::test]
async fn an_uploaded_nar_is_stored_signed_by_the_server_and_served_compressed() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let reference = server.seed_own(plain()).await;
    let path = server.new_path(
        plain().referencing(reference.store_path.clone()).deriver(
            format!("{}-p.drv", reference.store_path.hash())
                .parse()
                .unwrap(),
        ),
        0,
    );

    agent.upload(&path).await;

    let narinfo: NarInfo = get(&server, &narinfo_uri(&path))
        .await
        .text()
        .parse()
        .unwrap();
    assert!(narinfo.verify(&[server.public_key()]));
    assert_eq!(narinfo.store_path, path.store_path);
    assert_eq!(narinfo.nar_hash, path.narinfo.nar_hash);
    assert_eq!(narinfo.nar_size, path.narinfo.nar_size);
    assert_eq!(narinfo.references, path.narinfo.references);
    assert_eq!(narinfo.deriver, path.narinfo.deriver);
    assert_eq!(narinfo.compression, Compression::Zstd);
    let file = get(&server, &format!("/{}", narinfo.url)).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(zstd::decode_all(file.body.as_slice()).unwrap(), path.nar);
    assert_eq!(narinfo.file_size.unwrap().get(), file.body.len() as u64);
    let stored = row(&server, &path).await.unwrap();
    assert_eq!(stored.origin, Origin::Own);
    assert_eq!(intent(&server, &path).await, None);
    assert_eq!(pending_objects(&server).await, 0);
    assert_eq!(
        stored_objects(&server).await,
        2,
        "the seeded and the uploaded NAR"
    );
}

#[tokio::test]
async fn a_nar_that_does_not_match_its_intent_is_rejected_and_leaves_nothing_behind() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);
    assert_eq!(agent.requested(&[&path]).await.len(), 1);
    let mut flipped = path.nar.clone();
    *flipped.last_mut().unwrap() ^= 0xff;
    let mut longer = path.nar.clone();
    longer.push(0);
    let rows = [
        ("another hash", flipped),
        (
            "fewer bytes than declared",
            path.nar[..path.nar.len() - 1].to_vec(),
        ),
        ("more bytes than declared", longer),
    ];

    for (name, nar) in rows {
        let answer = agent.put(&path, nar).await;

        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert_nothing_stored(&server, &path, name).await;
        assert!(
            intent(&server, &path).await.is_some(),
            "{name}: intent kept"
        );
    }
    let retry = agent.put(&path, path.nar.clone()).await;
    assert_eq!(
        retry.status,
        StatusCode::CREATED,
        "a retry with the right NAR"
    );
}

#[tokio::test]
async fn an_upload_is_rejected_as_soon_as_it_is_longer_than_announced() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);
    assert_eq!(agent.requested(&[&path]).await.len(), 1);
    let overlong = futures::stream::iter([
        Ok::<_, io::Error>(Bytes::from(path.nar.clone())),
        Ok(Bytes::from_static(b"one byte too many")),
    ])
    // The rest of the body never arrives: the upload must not wait for it
    .chain(futures::stream::pending());

    let answer = agent
        .call(agent.put_request(&path, Body::from_stream(overlong)))
        .await;

    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_nothing_stored(&server, &path, "overlong").await;
}

#[tokio::test]
async fn a_nar_above_the_configured_maximum_is_refused_before_it_is_announced() {
    let server = TestServer::builder().max_nar_size(1000).start().await;
    let agent = Agent::new(&server).await;
    let large = server.new_path(plain(), 2000);
    let small = server.new_path(plain(), 0);

    let refused = agent.missing(&[&large]).await;
    let refused_put = agent.put(&large, large.nar.clone()).await;

    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(refused.text().contains("1000"), "{}", refused.text());
    assert_eq!(intent(&server, &large).await, None);
    assert_eq!(refused_put.status, StatusCode::CONFLICT, "no intent");
    assert_nothing_stored(&server, &large, "large").await;
    agent.upload(&small).await;
}

#[tokio::test]
async fn an_upload_without_an_intent_is_refused_and_one_of_a_stored_path_succeeds() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let unannounced = server.new_path(plain(), 0);
    let announced = server.new_path(plain(), 0);
    agent.upload(&announced).await;

    let refused = agent.put(&unannounced, unannounced.nar.clone()).await;
    let again = agent.put(&announced, announced.nar.clone()).await;
    let seeded = server.seed_own(plain()).await;
    let stored = agent.put(&seeded, b"not read".to_vec()).await;

    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert!(
        refused.text().contains("uploads/missing"),
        "{}",
        refused.text()
    );
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(stored.status, StatusCode::OK);
    assert_eq!(stored_objects(&server).await, 2);
}

#[tokio::test]
async fn a_name_that_differs_from_the_announced_one_is_refused() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);
    assert_eq!(agent.requested(&[&path]).await.len(), 1);
    let renamed: StorePath = format!("{}-other-name", path.store_path.hash())
        .parse()
        .unwrap();
    let request = agent
        .request(Method::PUT, &speichr_api::upload_path(&renamed))
        .body(Body::from(path.nar.clone()))
        .unwrap();

    let answer = agent.call(request).await;

    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert_nothing_stored(&server, &path, "renamed").await;
}

#[tokio::test]
async fn an_upload_whose_body_breaks_off_leaves_no_narinfo_and_no_pending_write() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);
    assert_eq!(agent.requested(&[&path]).await.len(), 1);
    let half = Bytes::copy_from_slice(&path.nar[..path.nar.len() / 2]);
    let broken = futures::stream::iter([
        Ok(half),
        Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "client gone",
        )),
    ]);

    let answer = agent
        .call(agent.put_request(&path, Body::from_stream(broken)))
        .await;

    assert!(answer.status.is_client_error(), "{}", answer.status);
    assert_nothing_stored(&server, &path, "interrupted").await;
    assert!(intent(&server, &path).await.is_some(), "intent kept");
}

/// A body that the test feeds chunk by chunk and ends by dropping the sender.
struct FedBody {
    sender: mpsc::Sender<Result<Bytes, io::Error>>,
}

impl FedBody {
    fn new() -> (Self, Body) {
        let (sender, receiver) = mpsc::channel(8);
        let stream = futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        });
        (Self { sender }, Body::from_stream(stream))
    }

    async fn send(&self, chunk: &[u8]) {
        self.sender
            .send(Ok(Bytes::copy_from_slice(chunk)))
            .await
            .expect("the upload reads its body");
    }
}

/// Waits, by giving the server's tasks the thread, until `condition` holds.
async fn until<F: Future<Output = bool>>(what: &str, mut condition: impl FnMut() -> F) {
    for _ in 0..100_000 {
        if condition().await {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("gave up waiting until {what}");
}

#[tokio::test]
async fn two_uploads_of_one_path_end_with_one_narinfo_and_no_orphan_object() {
    let server = TestServer::start().await;
    let first_agent = Agent::new(&server).await;
    let second_agent = Agent {
        server: &server,
        token: server.add_device("desktop").await,
    };
    let path = server.new_path(plain(), 0);
    assert_eq!(first_agent.requested(&[&path]).await.len(), 1);
    let (first_body, first) = FedBody::new();
    let (second_body, second) = FedBody::new();
    let first = tokio::spawn(call(server.router(), first_agent.put_request(&path, first)));
    let second = tokio::spawn(call(
        server.router(),
        second_agent.put_request(&path, second),
    ));
    let (head, tail) = path.nar.split_at(path.nar.len() / 2);
    first_body.send(head).await;
    second_body.send(head).await;
    // Both uploads are under way once both announced their object
    until("both uploads announced their object", || async {
        pending_objects(&server).await == 2
    })
    .await;

    first_body.send(tail).await;
    drop(first_body);
    let first = first.await.unwrap();
    second_body.send(tail).await;
    drop(second_body);
    let second = second.await.unwrap();

    assert_eq!(first.status, StatusCode::CREATED);
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(stored_objects(&server).await, 1);
    assert_eq!(pending_objects(&server).await, 0);
    let narinfo = get(&server, &narinfo_uri(&path)).await;
    assert_eq!(narinfo.status, StatusCode::OK);
    let nar = get(
        &server,
        &format!("/{}", narinfo.text().parse::<NarInfo>().unwrap().url),
    )
    .await;
    assert_eq!(zstd::decode_all(nar.body.as_slice()).unwrap(), path.nar);
}

#[tokio::test]
async fn a_push_with_a_complete_closure_is_recorded_once_per_root() {
    let upstream = FakeUpstream::start().await;
    let on_upstream = upstream.add_path(UpstreamSpec::new(Compression::Zstd));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let agent = Agent::new(&server).await;
    // The upstream path is stored when somebody asks for its narinfo
    assert_eq!(
        get(&server, &narinfo_uri(&on_upstream)).await.status,
        StatusCode::OK
    );
    let leaf = server.seed_own(plain()).await;
    let middle = server
        .seed_own(plain().referencing(leaf.store_path.clone()))
        .await;
    let top = server
        .seed_own(
            plain()
                .referencing(middle.store_path.clone())
                .referencing(on_upstream.store_path.clone()),
        )
        .await;

    let answer = agent.push(&[&top, &leaf]).await;

    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.text());
    let device = server
        .state()
        .db()
        .find_device_by_token(&agent.token.hash())
        .await
        .unwrap()
        .unwrap()
        .device;
    let pushes = server.state().db().pushes_since(long_ago()).await.unwrap();
    let mut recorded: Vec<_> = pushes
        .iter()
        .map(|push| (push.root.clone(), push.device, push.pushed_at))
        .collect();
    let now = server.state().clock().now();
    let mut expected = vec![
        (StoreHash::from(&top.store_path), device, now),
        (StoreHash::from(&leaf.store_path), device, now),
    ];
    recorded.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(recorded, expected);
}

#[tokio::test]
async fn a_push_whose_closure_has_a_gap_is_refused_naming_the_missing_paths() {
    let server = TestServer::start().await;
    let agent = Agent::new(&server).await;
    let ghost = server.new_path(plain(), 0);
    let direct = server
        .seed_own(plain().referencing(ghost.store_path.clone()))
        .await;
    let middle = server
        .seed_own(plain().referencing(ghost.store_path.clone()))
        .await;
    let indirect = server
        .seed_own(plain().referencing(middle.store_path.clone()))
        .await;
    let complete = server.seed_own(plain()).await;
    let rows: [(&str, Vec<&SeededPath>, Vec<&SeededPath>); 4] = [
        (
            "a reference that is not stored",
            vec![&direct],
            vec![&ghost],
        ),
        ("a gap below another path", vec![&indirect], vec![&ghost]),
        (
            "a root that is not stored, next to a complete one",
            vec![&complete, &ghost],
            vec![&ghost],
        ),
        (
            "a root that is not stored and that another root refers to, named once",
            vec![&ghost, &direct],
            vec![&ghost],
        ),
    ];

    for (name, roots, missing) in rows {
        let answer = agent.push(&roots).await;

        assert_eq!(answer.status, StatusCode::CONFLICT, "{name}");
        let conflict: PushConflict = serde_json::from_slice(&answer.body).unwrap();
        let expected: Vec<StorePath> = missing.iter().map(|p| p.store_path.clone()).collect();
        assert_eq!(conflict.missing, expected, "{name}");
        let pushes = server.state().db().pushes_since(long_ago()).await.unwrap();
        assert!(pushes.is_empty(), "{name}: a refused push records nothing");
    }
}

#[tokio::test]
async fn a_push_that_is_empty_or_above_the_limits_is_refused_naming_the_limit() {
    let server = TestServer::builder()
        .max_batch_paths(1)
        .upload_bytes_per_path(500)
        .start()
        .await;
    let agent = Agent::new(&server).await;
    let one = server.seed_own(plain()).await;
    let two = server.seed_own(plain()).await;
    let oversized = format!(r#"{{"roots":[],"padding":"{}"}}"#, " ".repeat(1000));
    let rows = [
        (
            "no root",
            serde_json::to_string(&PushRequest { roots: vec![] }).unwrap(),
            StatusCode::BAD_REQUEST,
            "a push needs at least one root".to_string(),
        ),
        (
            "more roots than the limit",
            serde_json::to_string(&PushRequest {
                roots: vec![one.store_path.clone(), two.store_path.clone()],
            })
            .unwrap(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "a push may carry at most 1 roots, this one has 2".to_string(),
        ),
        (
            "a body larger than the roots allow",
            oversized,
            StatusCode::PAYLOAD_TOO_LARGE,
            "a request may carry at most 1 paths".to_string(),
        ),
    ];

    for (name, body, status, text) in rows {
        let answer = agent.post_json(speichr_api::PUSHES, body).await;

        assert_eq!(answer.status, status, "{name}");
        assert!(answer.text().contains(&text), "{name}: {}", answer.text());
    }
}

#[tokio::test]
async fn an_upload_that_stalls_is_ended_and_leaves_no_write_behind() {
    let server = TestServer::builder()
        .upload_idle_timeout(std::time::Duration::from_millis(100))
        .start()
        .await;
    let agent = Agent::new(&server).await;
    let path = server.new_path(plain(), 0);
    assert_eq!(agent.requested(&[&path]).await.len(), 1);
    let half = Bytes::copy_from_slice(&path.nar[..path.nar.len() / 2]);
    // The rest of the body never arrives
    let stalled =
        futures::stream::iter([Ok::<_, io::Error>(half)]).chain(futures::stream::pending());

    let answer = agent
        .call(agent.put_request(&path, Body::from_stream(stalled)))
        .await;

    assert_eq!(
        answer.status,
        StatusCode::REQUEST_TIMEOUT,
        "{}",
        answer.text()
    );
    assert_nothing_stored(&server, &path, "stalled").await;
    assert!(intent(&server, &path).await.is_some(), "intent kept");
}

#[tokio::test]
async fn an_upstream_narinfo_that_cannot_be_stored_makes_the_path_requested_not_the_request_fail() {
    let upstream = FakeUpstream::start().await;
    let invalid = upstream.add_path(UpstreamSpec::new(Compression::None).with_nar_size(u64::MAX));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let agent = Agent::new(&server).await;

    // The device announces a sane size, only the upstream's narinfo is unusable
    let mut announced = invalid.path_info();
    announced.nar_size = NarSize::new(100).unwrap();
    let request = MissingRequest {
        paths: vec![announced],
    };

    let answer = agent
        .post_json(
            speichr_api::UPLOADS_MISSING,
            serde_json::to_string(&request).unwrap(),
        )
        .await;

    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let response: MissingResponse = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(response.upload, vec![invalid.store_path.clone()]);
    assert_eq!(row(&server, &invalid).await, None);
}

#[tokio::test]
async fn an_oversized_path_that_is_stored_or_upstream_is_neither_refused_nor_requested() {
    let upstream = FakeUpstream::start().await;
    let on_upstream = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder()
        .upstream(&upstream)
        .max_nar_size(100)
        .start()
        .await;
    let agent = Agent::new(&server).await;
    let stored = server.seed_own(plain()).await;
    assert!(stored.nar.len() > 100 && on_upstream.nar.len() > 100);

    let requested = agent.requested(&[&stored, &on_upstream]).await;

    assert!(requested.is_empty());
    assert!(row(&server, &on_upstream).await.is_some());
}

fn stalled_body() -> Body {
    let start = Bytes::from_static(br#"{"paths":"#);
    Body::from_stream(
        futures::stream::iter([Ok::<_, io::Error>(start)]).chain(futures::stream::pending()),
    )
}

fn broken_body() -> Body {
    let start = Bytes::from_static(br#"{"paths":"#);
    Body::from_stream(futures::stream::iter([
        Ok(start),
        Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "client gone",
        )),
    ]))
}

#[tokio::test]
async fn a_request_body_that_stalls_times_out_and_one_that_breaks_is_bad_without_blaming_its_size()
{
    let server = TestServer::builder()
        .upload_idle_timeout(std::time::Duration::from_millis(100))
        .start()
        .await;
    let agent = Agent::new(&server).await;
    for uri in [speichr_api::UPLOADS_MISSING, speichr_api::PUSHES] {
        let bodies = [
            (
                "stalled",
                stalled_body as fn() -> Body,
                StatusCode::REQUEST_TIMEOUT,
            ),
            ("broken", broken_body, StatusCode::BAD_REQUEST),
        ];
        for (name, body, status) in bodies {
            let request = agent.request(Method::POST, uri).body(body()).unwrap();

            let answer = agent.call(request).await;

            assert_eq!(answer.status, status, "{uri} {name}");
            assert!(
                answer.text().contains("the body could not be read"),
                "{uri} {name}: {}",
                answer.text()
            );
        }
    }
}
