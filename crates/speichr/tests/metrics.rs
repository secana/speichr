//! The Prometheus metrics: what the requests, uploads and background jobs count, and where
//! `/metrics` is served. The jobs do not run on a schedule in tests: they call
//! `budget::evict_once` and `gc::run_once` on a manual clock.

mod common;

use std::collections::BTreeMap;
use std::io;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use bytes::Bytes;
use chrono::TimeDelta;
use common::{Answer, Server, get, listening_port, send};
use speichr::budget;
use speichr::gc::{self, Mode};
use speichr::metrics::Endpoint;
use speichr::testing::{FakeUpstream, NarinfoAnswer, Seed, SeededPath, TestServer, UpstreamSpec};
use speichr_api::{MissingRequest, PushRequest};
use speichr_db::{StoreHash, TokenScope};
use speichr_protocol::Compression;
use speichr_settings::{Budget, ByteSize, Percent};
use tower::ServiceExt;

const NAR: &str = "application/x-nix-nar";

fn plain() -> Seed {
    Seed::new(Compression::None)
}

fn narinfo_uri(path: &SeededPath) -> String {
    format!("/{}.narinfo", path.store_path.hash())
}

fn nar_uri(path: &SeededPath) -> String {
    format!("/{}", path.narinfo.url)
}

/// The samples of one scrape.
struct Scrape(Vec<Sample>);

struct Sample {
    name: String,
    labels: BTreeMap<String, String>,
    value: f64,
}

impl Scrape {
    fn parse(text: &str) -> Self {
        let samples = text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| {
                let (head, value) = line.rsplit_once(' ').expect("a sample has a value");
                let (name, labels) = match head.split_once('{') {
                    Some((name, rest)) => (name, rest.trim_end_matches('}')),
                    None => (head, ""),
                };
                let labels = labels
                    .split(',')
                    .filter(|pair| !pair.is_empty())
                    .map(|pair| {
                        let (key, value) = pair.split_once('=').expect("a label has a value");
                        (key.to_owned(), value.trim_matches('"').to_owned())
                    })
                    .collect();
                Sample {
                    name: name.to_owned(),
                    labels,
                    value: value.parse().expect("a numeric value"),
                }
            })
            .collect();
        Self(samples)
    }

    /// The value of the sample with exactly these labels; 0 when it does not exist, because
    /// `TestServer::add_device` writes to the database, past the admin API that creates the
    /// series of a device.
    fn value(&self, name: &str, labels: &[(&str, &str)]) -> i64 {
        self.sample(name, labels).unwrap_or(0)
    }

    /// The value of the sample with exactly these labels, or `None` when it does not exist.
    fn sample(&self, name: &str, labels: &[(&str, &str)]) -> Option<i64> {
        let wanted: BTreeMap<String, String> = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        self.0
            .iter()
            .find(|sample| sample.name == name && sample.labels == wanted)
            .map(|sample| sample.value as i64)
    }
}

async fn scrape(server: &TestServer) -> Scrape {
    let answer = get(server, "/metrics").await;
    assert_eq!(answer.status, StatusCode::OK);
    Scrape::parse(answer.text())
}

#[tokio::test]
async fn cache_requests_count_how_they_were_answered_and_the_bytes_sent() {
    let upstream = FakeUpstream::start().await;
    let fetched = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder().upstream(&upstream).start().await;
    let own = server.seed_own(plain()).await;
    let unknown = server.new_path(plain(), 0);

    for uri in [
        narinfo_uri(&own),
        narinfo_uri(&fetched),
        narinfo_uri(&fetched),
        narinfo_uri(&unknown),
    ] {
        get(&server, &uri).await;
    }
    for uri in [nar_uri(&own), nar_uri(&fetched), nar_uri(&fetched)] {
        assert_eq!(get(&server, &uri).await.status, StatusCode::OK);
    }
    assert_eq!(
        get(&server, &nar_uri(&unknown)).await.status,
        StatusCode::NOT_FOUND
    );
    let ranged = send(
        server.router(),
        Method::GET,
        &nar_uri(&own),
        &[("range", "bytes=0-9")],
    )
    .await;
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);

    let metrics = scrape(&server).await;
    for (result, count) in [
        ("own", 1),
        ("fetched", 1),
        ("upstream_copy", 1),
        ("miss", 1),
        ("error", 0),
    ] {
        assert_eq!(
            metrics.value("speichr_narinfo_requests_total", &[("result", result)]),
            count,
            "narinfo {result}"
        );
    }
    // The first request for the pulled NAR streams it, the second reads the stored copy
    for (result, count) in [
        ("stored", 3),
        ("fetched", 1),
        ("not_found", 1),
        ("error", 0),
    ] {
        assert_eq!(
            metrics.value("speichr_nar_requests_total", &[("result", result)]),
            count,
            "nar {result}"
        );
    }
    assert_eq!(
        metrics.value("speichr_nar_served_bytes_total", &[("origin", "own")]),
        own.file.len() as i64 + 10,
        "the whole NAR and the 10 bytes of the range"
    );
    assert_eq!(
        metrics.value("speichr_nar_served_bytes_total", &[("origin", "upstream")]),
        2 * fetched.file.len() as i64
    );
    let upstream_requests = |kind, result| {
        metrics.value(
            "speichr_upstream_requests_total",
            &[("kind", kind), ("result", result)],
        )
    };
    assert_eq!(upstream_requests("narinfo", "found"), 1);
    assert_eq!(upstream_requests("narinfo", "missing"), 1);
    assert_eq!(upstream_requests("nar", "ok"), 1);
    assert_eq!(
        metrics.value(
            "speichr_upstream_request_duration_seconds_count",
            &[("kind", "narinfo")]
        ),
        2
    );
    assert_eq!(
        metrics.value(
            "speichr_upstream_request_duration_seconds_count",
            &[("kind", "nar")]
        ),
        1
    );
}

/// The download series of the device: the first three of `ALL_DEVICE_SERIES`.
fn device_values(metrics: &Scrape, device: &str) -> [Option<i64>; 3] {
    [0, 1, 2].map(|index| metrics.sample(ALL_DEVICE_SERIES[index].0, &[("device", device)]))
}

#[tokio::test]
async fn reads_with_a_read_token_count_for_the_device_and_anonymous_reads_for_none() {
    let server = TestServer::start().await;
    let own = server.seed_own(plain()).await;
    server.add_device("laptop").await;
    let laptop = server.add_token("laptop", TokenScope::Read).await;
    let bearer = format!("Bearer {}", laptop.expose());
    let headers = [("authorization", bearer.as_str())];

    for uri in [narinfo_uri(&own), narinfo_uri(&server.new_path(plain(), 0))] {
        send(server.router(), Method::GET, &uri, &headers).await;
    }
    for _ in 0..2 {
        let answer = send(server.router(), Method::GET, &nar_uri(&own), &headers).await;
        assert_eq!(answer.status, StatusCode::OK);
    }
    // Anonymous reads
    get(&server, &narinfo_uri(&own)).await;
    get(&server, &nar_uri(&own)).await;

    let metrics = scrape(&server).await;
    assert_eq!(
        device_values(&metrics, "laptop"),
        [Some(2), Some(2), Some(2 * own.file.len() as i64)]
    );
    assert_eq!(
        metrics.value("speichr_narinfo_requests_total", &[("result", "own")]),
        2,
        "the server-wide counters count every read"
    );
}

/// Every per-device series with its labels besides `device`, the download series first.
const ALL_DEVICE_SERIES: [(&str, Option<&str>); 11] = [
    ("speichr_device_narinfo_requests_total", None),
    ("speichr_device_nar_requests_total", None),
    ("speichr_device_nar_served_bytes_total", None),
    ("speichr_uploads_total", Some("stored")),
    ("speichr_uploads_total", Some("already_stored")),
    ("speichr_uploads_total", Some("refused")),
    ("speichr_uploads_total", Some("failed")),
    ("speichr_upload_nar_bytes_total", None),
    ("speichr_pushes_total", Some("accepted")),
    ("speichr_pushes_total", Some("refused")),
    ("speichr_pushes_total", Some("failed")),
];

/// The series of `ALL_DEVICE_SERIES` of the device that do not exist at 0.
fn device_series_not_at_zero(metrics: &Scrape, device: &str) -> Vec<String> {
    ALL_DEVICE_SERIES
        .iter()
        .filter_map(|(name, result)| {
            let mut labels = vec![("device", device)];
            labels.extend(result.map(|result| ("result", result)));
            let value = metrics.sample(name, &labels);
            (value != Some(0)).then(|| format!("{name} {result:?}: {value:?}"))
        })
        .collect()
}

/// The series of `ALL_DEVICE_SERIES` of the device that exist, whatever their `result`, so a
/// leftover series of a revoked device is found.
fn existing_device_series(metrics: &Scrape, device: &str) -> Vec<&'static str> {
    ALL_DEVICE_SERIES
        .iter()
        .filter(|(name, _)| {
            metrics.0.iter().any(|sample| {
                sample.name == *name
                    && sample.labels.get("device").map(String::as_str) == Some(device)
            })
        })
        .map(|(name, _)| *name)
        .collect()
}

#[tokio::test]
async fn the_series_of_an_active_device_exist_at_zero_from_the_start_and_from_its_creation() {
    let server = TestServer::builder().login().start().await;
    server.add_device("laptop").await;
    server.add_device("old").await;
    server.revoke_device("old").await;
    let restarted = TestServer::builder()
        .login()
        .database(server.into_database())
        .start()
        .await;

    let metrics = scrape(&restarted).await;
    assert_eq!(
        device_series_not_at_zero(&metrics, "laptop"),
        Vec::<String>::new()
    );
    assert_eq!(existing_device_series(&metrics, "old"), Vec::<&str>::new());

    common::create_device(&restarted, "phone").await;
    let metrics = scrape(&restarted).await;
    assert_eq!(
        device_series_not_at_zero(&metrics, "phone"),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn failing_upstreams_count_as_errors() {
    let upstream = FakeUpstream::start().await;
    let broken_nar = upstream.add_path(UpstreamSpec::new(Compression::None));
    let hidden = upstream.add_path(UpstreamSpec::new(Compression::None));
    let server = TestServer::builder().upstream(&upstream).start().await;
    assert_eq!(
        get(&server, &narinfo_uri(&broken_nar)).await.status,
        StatusCode::OK
    );
    upstream.fail_nars();
    upstream.answer_narinfos(NarinfoAnswer::ServerError);

    let nar = get(&server, &nar_uri(&broken_nar)).await;
    let narinfo = get(&server, &narinfo_uri(&hidden)).await;

    assert_eq!(nar.status, StatusCode::BAD_GATEWAY);
    assert_eq!(narinfo.status, StatusCode::NOT_FOUND);
    let metrics = scrape(&server).await;
    assert_eq!(
        metrics.value("speichr_nar_requests_total", &[("result", "error")]),
        1
    );
    assert_eq!(
        metrics.value("speichr_narinfo_requests_total", &[("result", "error")]),
        1
    );
    assert_eq!(
        metrics.value("speichr_narinfo_requests_total", &[("result", "miss")]),
        0,
        "a failure is not a miss"
    );
    for kind in ["narinfo", "nar"] {
        assert_eq!(
            metrics.value(
                "speichr_upstream_requests_total",
                &[("kind", kind), ("result", "error")]
            ),
            1,
            "{kind}"
        );
    }
}

/// A device of the server, with its token, calling the upload API in process.
struct Device<'a> {
    server: &'a TestServer,
    token: speichr::DeviceToken,
}

impl<'a> Device<'a> {
    async fn new(server: &'a TestServer, name: &str) -> Device<'a> {
        let token = server.add_device(name).await;
        Self { server, token }
    }

    async fn call(&self, method: Method, uri: &str, body: Body) -> Answer {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token.expose()))
            .header("content-type", NAR)
            .body(body)
            .expect("a valid request");
        let response = self
            .server
            .router()
            .oneshot(request)
            .await
            .expect("the router answers every request");
        let status = response.status();
        let headers = response.headers().clone();
        let body = http_body_util::BodyExt::collect(response.into_body())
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

    async fn announce(&self, path: &SeededPath) {
        let request = MissingRequest {
            paths: vec![path.path_info()],
        };
        let answer = self
            .call(
                Method::POST,
                speichr_api::UPLOADS_MISSING,
                Body::from(serde_json::to_string(&request).expect("serializable")),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    }

    async fn put(&self, path: &SeededPath, body: Body) -> StatusCode {
        self.call(
            Method::PUT,
            &speichr_api::upload_path(&path.store_path),
            body,
        )
        .await
        .status
    }

    async fn push(&self, path: &SeededPath) -> StatusCode {
        let request = PushRequest {
            roots: vec![path.store_path.clone()],
        };
        self.call(
            Method::POST,
            speichr_api::PUSHES,
            Body::from(serde_json::to_string(&request).expect("serializable")),
        )
        .await
        .status
    }
}

#[tokio::test]
async fn uploads_and_pushes_count_per_device_and_result() {
    let server = TestServer::start().await;
    let laptop = Device::new(&server, "laptop").await;
    let desktop = Device::new(&server, "desktop").await;
    let stored = server.new_path(plain(), 0);
    let mismatching = server.new_path(plain(), 0);
    let broken = server.new_path(plain(), 0);
    let other = server.new_path(plain(), 0);
    let never_uploaded = server.new_path(plain(), 0);
    let never_requested = server.new_path(plain(), 0);
    for path in [&stored, &mismatching, &broken] {
        laptop.announce(path).await;
    }
    desktop.announce(&other).await;

    assert_eq!(
        laptop.put(&stored, Body::from(stored.nar.clone())).await,
        StatusCode::CREATED
    );
    assert_eq!(
        laptop.put(&stored, Body::from(stored.nar.clone())).await,
        StatusCode::OK,
        "a retry"
    );
    let mut wrong = mismatching.nar.clone();
    *wrong.last_mut().expect("a NAR is not empty") ^= 1;
    assert_eq!(
        laptop.put(&mismatching, Body::from(wrong)).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let half = Bytes::copy_from_slice(&broken.nar[..broken.nar.len() / 2]);
    let breaking_off = futures::stream::iter([
        Ok(half),
        Err(io::Error::new(io::ErrorKind::ConnectionReset, "gone")),
    ]);
    assert!(
        laptop
            .put(&broken, Body::from_stream(breaking_off))
            .await
            .is_client_error()
    );
    assert_eq!(
        desktop.put(&other, Body::from(other.nar.clone())).await,
        StatusCode::CREATED
    );
    assert_eq!(
        laptop
            .put(&never_requested, Body::from(never_requested.nar.clone()))
            .await,
        StatusCode::CONFLICT,
        "no upload was announced"
    );
    assert_eq!(laptop.push(&stored).await, StatusCode::NO_CONTENT);
    assert_eq!(laptop.push(&never_uploaded).await, StatusCode::CONFLICT);
    let breaking_off = futures::stream::iter([
        Ok(Bytes::from_static(b"{\"roots\":[")),
        Err(io::Error::new(io::ErrorKind::ConnectionReset, "gone")),
    ]);
    assert_eq!(
        laptop
            .call(
                Method::POST,
                speichr_api::PUSHES,
                Body::from_stream(breaking_off)
            )
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    let metrics = scrape(&server).await;
    let uploads = |device, result| {
        metrics.value(
            "speichr_uploads_total",
            &[("device", device), ("result", result)],
        )
    };
    assert_eq!(uploads("laptop", "stored"), 1);
    assert_eq!(uploads("laptop", "already_stored"), 1);
    assert_eq!(
        uploads("laptop", "refused"),
        2,
        "a NAR that does not match, and a PUT without announcement"
    );
    assert_eq!(uploads("laptop", "failed"), 1);
    assert_eq!(uploads("desktop", "stored"), 1);
    assert_eq!(uploads("desktop", "failed"), 0);
    assert_eq!(
        metrics.value("speichr_upload_nar_bytes_total", &[("device", "laptop")]),
        stored.nar.len() as i64,
        "only stored uploads count their bytes"
    );
    assert_eq!(
        metrics.value("speichr_upload_nar_bytes_total", &[("device", "desktop")]),
        other.nar.len() as i64
    );
    let pushes = |result| {
        metrics.value(
            "speichr_pushes_total",
            &[("device", "laptop"), ("result", result)],
        )
    };
    assert_eq!(pushes("accepted"), 1);
    assert_eq!(pushes("refused"), 1);
    assert_eq!(pushes("failed"), 1, "a body that broke off");
}

#[tokio::test]
async fn a_budget_check_counts_its_evictions_and_sets_the_store_gauges() {
    let upstream = FakeUpstream::start().await;
    let [a, b] =
        [(); 2].map(|()| upstream.add_path(UpstreamSpec::new(Compression::None).padded(1000)));
    let server = TestServer::builder()
        .upstream(&upstream)
        .budget(&Budget {
            upstream_max_bytes: ByteSize(b.file.len() as u64),
            own_max_bytes: ByteSize(1),
            start_percent: Percent(100),
            target_percent: Percent(100),
            ..Budget::default()
        })
        .start()
        .await;
    // Outside the grace and pushed by nobody: the own budget deletes it
    let gone = server.seed_own(plain()).await;
    server.advance_clock(TimeDelta::hours(7));
    // Within the grace: it stays, over the limit of 1 byte
    let own = server.seed_own(plain()).await;
    for path in [&a, &b] {
        get(&server, &narinfo_uri(path)).await;
        get(&server, &nar_uri(path)).await;
        server.advance_clock(TimeDelta::minutes(1));
    }
    assert_eq!(
        scrape(&server)
            .await
            .value("speichr_stored_paths", &[("origin", "upstream")]),
        0,
        "the gauges change with a run, not with a scrape"
    );

    budget::evict_once(server.state()).await.expect("a check");

    let metrics = scrape(&server).await;
    assert_eq!(
        metrics.value("speichr_budget_runs_total", &[("result", "ok")]),
        1
    );
    assert_eq!(metrics.value("speichr_budget_evicted_paths_total", &[]), 1);
    assert_eq!(
        metrics.value("speichr_budget_evicted_bytes_total", &[]),
        a.file.len() as i64,
        "the least recently used copy"
    );
    assert_eq!(
        metrics.value("speichr_budget_last_success_timestamp_seconds", &[]),
        server.state().clock().now().timestamp() as i64
    );
    assert_eq!(metrics.value("speichr_budget_own_max_bytes", &[]), 1);
    assert_eq!(
        metrics.value("speichr_budget_own_deleted_paths_total", &[]),
        1
    );
    assert_eq!(
        metrics.value("speichr_budget_own_deleted_bytes_total", &[]),
        gone.file.len() as i64
    );
    assert_eq!(
        metrics.value("speichr_budget_own_over_target", &[]),
        1,
        "only a path within the grace is left"
    );
    for (name, upstream_value, own_value) in [
        (
            "speichr_stored_bytes",
            b.file.len() as i64,
            own.file.len() as i64,
        ),
        ("speichr_stored_paths", 1, 1),
    ] {
        assert_eq!(
            metrics.value(name, &[("origin", "upstream")]),
            upstream_value,
            "{name} upstream"
        );
        assert_eq!(
            metrics.value(name, &[("origin", "own")]),
            own_value,
            "{name} own"
        );
    }

    // Out of the grace and pushed by nobody, the last own path goes too: the target is met
    server.advance_clock(TimeDelta::hours(7));
    budget::evict_once(server.state()).await.expect("a check");
    assert_eq!(
        scrape(&server)
            .await
            .value("speichr_budget_own_over_target", &[]),
        0
    );
}

#[tokio::test]
async fn garbage_collection_counts_runs_deleted_paths_and_freed_bytes_but_not_dry_runs() {
    let server = TestServer::start().await;
    let laptop = server.add_device("laptop").await;
    let device = server
        .state()
        .db()
        .find_device_by_token(&laptop.hash())
        .await
        .expect("the database answers")
        .expect("the device exists")
        .device;
    let expired = server.seed_own(plain()).await;
    server
        .state()
        .db()
        .record_pushes(
            device,
            &[StoreHash::from(*expired.store_path.hash())],
            server.state().clock().now(),
        )
        .await
        .expect("the push is recorded");
    server.advance_clock(TimeDelta::days(31));

    gc::run_once(server.state(), Mode::DryRun)
        .await
        .expect("the dry run works");
    let after_dry_run = scrape(&server).await;
    gc::run_once(server.state(), Mode::Delete)
        .await
        .expect("the collection works");
    let after_run = scrape(&server).await;

    assert_eq!(
        after_dry_run.value("speichr_gc_runs_total", &[("result", "ok")]),
        0
    );
    assert_eq!(
        after_dry_run.value("speichr_gc_deleted_paths_total", &[]),
        0
    );
    assert_eq!(
        after_run.value("speichr_gc_runs_total", &[("result", "ok")]),
        1
    );
    assert_eq!(after_run.value("speichr_gc_deleted_paths_total", &[]), 1);
    assert_eq!(
        after_run.value("speichr_gc_freed_bytes_total", &[]),
        expired.file.len() as i64
    );
    assert_eq!(
        after_run.value("speichr_gc_last_success_timestamp_seconds", &[]),
        server.state().clock().now().timestamp() as i64
    );
    assert_eq!(
        after_run.value("speichr_stored_paths", &[("origin", "own")]),
        0,
        "the gauges follow the run"
    );
}

#[tokio::test]
async fn the_main_port_serves_the_scrape_in_the_openmetrics_text_format() {
    let server = TestServer::start().await;

    let answer = get(&server, "/metrics").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.header("content-type"),
        Some("application/openmetrics-text; version=1.0.0; charset=utf-8")
    );
    let metrics = Scrape::parse(answer.text());
    assert_eq!(
        metrics.value(
            "speichr_build_info",
            &[("version", env!("CARGO_PKG_VERSION"))]
        ),
        1
    );
    assert_eq!(
        metrics.value("speichr_start_time_seconds", &[]),
        server.state().clock().now().timestamp(),
        "the time of the start, from the clock"
    );
    assert_eq!(
        metrics.value("speichr_budget_upstream_max_bytes", &[]),
        server.state().budget().upstream_max_bytes,
        "the configured budget"
    );
    let fixed = [
        ("speichr_narinfo_requests_total", [("result", "error")]),
        ("speichr_nar_requests_total", [("result", "fetched")]),
        ("speichr_gc_runs_total", [("result", "error")]),
    ];
    for (name, labels) in fixed {
        assert_eq!(
            metrics.sample(name, &labels),
            Some(0),
            "{name} exists before its first event, so rate() sees that event"
        );
    }
}

#[tokio::test]
async fn switched_off_or_served_elsewhere_the_main_port_answers_404() {
    for (name, endpoint) in [
        ("disabled", Endpoint::Off),
        (
            "separate address",
            Endpoint::Separate("127.0.0.1:9".parse().expect("an address")),
        ),
    ] {
        let server = TestServer::builder()
            .metrics_endpoint(endpoint)
            .start()
            .await;

        let answer = send(server.router(), Method::GET, "/metrics", &[]).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{name}");
    }
}

/// A free port of the loopback interface; another process could take it before it is used.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("a free port")
        .local_addr()
        .expect("a bound address")
        .port()
}

fn server_command(data: &std::path::Path, metrics_address: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_speichr"));
    command
        .env_clear()
        .env("SPEICHR_METRICS__ENABLED", "true")
        .env("SPEICHR_METRICS__ADDRESS", metrics_address)
        .arg("--local-data-dir")
        .arg(data)
        .args(["--local-port", "0", "serve"])
        .stderr(Stdio::piped());
    command
}

#[tokio::test]
async fn with_a_metrics_address_that_listener_serves_only_the_metrics_without_a_token() {
    let data = tempfile::tempdir().expect("a temporary directory");
    let address = format!("127.0.0.1:{}", free_port());
    let mut server = Server(
        server_command(data.path(), &address)
            .env("SPEICHR_CACHE__REQUIRE_READ_TOKEN", "true")
            .spawn()
            .expect("speichr starts"),
    );
    let stderr = server.0.stderr.take().expect("a piped stderr");
    let port = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || listening_port(stderr)),
    )
    .await
    .expect("the server logs within 30 seconds that it listens")
    .expect("the reader finishes");

    let main = reqwest::get(format!("http://127.0.0.1:{port}/metrics"))
        .await
        .expect("the main port answers");
    let separate = reqwest::get(format!("http://{address}/metrics"))
        .await
        .expect("the metrics address answers");
    let elsewhere = reqwest::get(format!("http://{address}/health/live"))
        .await
        .expect("the metrics address answers");
    let anonymous_narinfo = reqwest::get(format!(
        "http://127.0.0.1:{port}/{}.narinfo",
        "0".repeat(32)
    ))
    .await
    .expect("the main port answers");

    assert_eq!(main.status(), StatusCode::NOT_FOUND);
    assert_eq!(separate.status(), StatusCode::OK);
    assert!(
        separate
            .text()
            .await
            .expect("a text body")
            .contains("speichr_build_info")
    );
    assert_eq!(elsewhere.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        anonymous_narinfo.status(),
        StatusCode::UNAUTHORIZED,
        "SPEICHR_CACHE__REQUIRE_READ_TOKEN refuses anonymous reads"
    );

    let terminated = Command::new("kill")
        .arg(server.0.id().to_string())
        .status()
        .expect("kill runs");
    assert!(terminated.success());
    assert!(
        server.0.wait().expect("the server stops").success(),
        "both listeners stop cleanly"
    );
}

#[test]
fn a_metrics_address_that_cannot_be_bound_stops_the_start_and_names_it() {
    let taken = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = taken.local_addr().expect("a bound address").to_string();
    let data = tempfile::tempdir().expect("a temporary directory");

    let output = server_command(data.path(), &address)
        .output()
        .expect("speichr runs");

    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&address),
        "the error names {address}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
