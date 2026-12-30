//! The read-only API of the web UI below `/api/v1/ui/`: for admins, `GET` only, JSON. The login
//! itself is tested in `login.rs`.

mod common;

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{TimeDelta, TimeZone, Utc};
use common::{Answer, post_raw, request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use speichr::metrics::NarinfoResult;
use speichr::testing::{
    FakeUpstream, Seed, SeededPath, TestServer, TestServerBuilder, UpstreamSpec,
};
use speichr::{AnonymousReads, DeviceToken, budget, gc, statistics};
use speichr_api::{MissingRequest, PushRequest, ui};
use speichr_db::{Statistic, StoreHash, TokenScope};
use speichr_protocol::Compression;
use speichr_test_db::TestDb;
use tower::ServiceExt;

const NOW: &str = "2026-11-29T12:00:00Z";

/// A server with a configured login, which the sessions of `admin_session` need to count; a
/// request without a session gets 401.
fn configured() -> TestServerBuilder {
    TestServer::builder().login()
}

fn plain() -> Seed {
    Seed::new(Compression::None)
}

/// A `GET` as an admin with a session of its own; the cache and device routes ignore the cookie.
async fn get(server: &TestServer, uri: &str) -> Answer {
    let cookie = server.admin_session("admin").await;
    request(server, Method::GET, uri, &[("cookie", &cookie)]).await
}

fn body(answer: &Answer) -> Value {
    serde_json::from_slice(&answer.body).expect("a JSON body")
}

async fn get_json(server: &TestServer, uri: &str) -> Value {
    let answer = get(server, uri).await;
    assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.text());
    body(&answer)
}

/// The device asks whether the server needs `path`, as the agent does before an upload.
async fn announce(server: &TestServer, token: &DeviceToken, path: &SeededPath) {
    let missing = serde_json::to_string(&MissingRequest {
        paths: vec![path.path_info()],
    })
    .expect("serializable");
    let answer = post_raw(
        server,
        speichr_api::UPLOADS_MISSING,
        &[("authorization", &format!("Bearer {}", token.expose()))],
        Some("application/json"),
        &missing,
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
}

/// The device sends the NAR of an announced path.
async fn put_nar(server: &TestServer, token: &DeviceToken, path: &SeededPath) {
    let request = Request::builder()
        .method(Method::PUT)
        .uri(speichr_api::upload_path(&path.store_path))
        .header("authorization", format!("Bearer {}", token.expose()))
        .body(Body::from(path.nar.clone()))
        .expect("a valid request");
    let response = server
        .router()
        .oneshot(request)
        .await
        .expect("the router answers");
    assert_eq!(response.status(), StatusCode::CREATED);
}

/// The device pushes `path` as a root, as the agent does.
async fn push(server: &TestServer, token: &DeviceToken, path: &SeededPath) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(speichr_api::PUSHES)
        .header("authorization", format!("Bearer {}", token.expose()))
        .body(Body::from(
            serde_json::to_string(&PushRequest {
                roots: vec![path.store_path.clone()],
            })
            .expect("serializable"),
        ))
        .expect("a valid request");
    let response = server
        .router()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let text = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    assert_eq!(status, StatusCode::NO_CONTENT, "{text:?}");
}

fn hash_of(path: &SeededPath) -> String {
    path.store_path.hash().to_string()
}

#[tokio::test]
async fn the_overview_reports_the_store_the_requests_and_the_recent_pushes() {
    let server = configured().start().await;
    let token = server.add_device("laptop").await;
    let own = server.seed_own(plain()).await;
    push(&server, &token, &own).await;
    let narinfo = format!("/{}.narinfo", own.store_path.hash());
    let nar = format!("/{}", own.narinfo.url);
    assert_eq!(get(&server, &narinfo).await.status, StatusCode::OK);
    for _ in 0..2 {
        assert_eq!(get(&server, &nar).await.status, StatusCode::OK);
    }

    let overview = get_json(&server, ui::OVERVIEW).await;

    let file_len = own.file.len();
    assert_eq!(overview["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(overview["started_at"], NOW);
    assert_eq!(overview["counted_since"], NOW);
    assert_eq!(
        overview["store"],
        json!({
            "own": {"paths": 1, "bytes": file_len},
            "upstream": {"paths": 0, "bytes": 0},
            "upstream_budget_bytes": server.state().budget().upstream_max_bytes,
            "own_budget_bytes": server.state().budget().own_max_bytes,
        })
    );
    assert_eq!(
        overview["requests"],
        json!({
            "narinfo": {"own": 1, "upstream_copy": 0, "fetched": 0, "miss": 0, "error": 0},
            "nar": {"stored": 2, "fetched": 0, "not_found": 0, "error": 0},
            "nar_served_bytes": {"own": 2 * file_len, "upstream": 0},
            "authenticated_narinfo": 0,
        })
    );
    assert_eq!(
        overview["recent_pushes"],
        json!([{
            "device": "laptop",
            "store_path": own.store_path.to_string(),
            "pushed_at": NOW,
            "uploaded": {"paths": 0, "nar_bytes": 0},
        }])
    );
    assert_eq!(overview["last_gc"], Value::Null);
    assert_eq!(overview["last_budget_check"], Value::Null);
}

#[tokio::test]
async fn the_recent_pushes_tell_what_each_device_uploaded_for_them() {
    let server = configured().start().await;
    let laptop = server.add_device("laptop").await;
    let desktop = server.add_device("desktop").await;
    let built = server.new_path(plain(), 100);
    // Both built the path and asked for it; the laptop sent it first
    announce(&server, &laptop, &built).await;
    announce(&server, &desktop, &built).await;
    put_nar(&server, &laptop, &built).await;
    push(&server, &laptop, &built).await;
    push(&server, &desktop, &built).await;

    let overview = get_json(&server, ui::OVERVIEW).await;

    let built_path = built.store_path.to_string();
    assert_eq!(
        overview["recent_pushes"],
        json!([
            {
                "device": "desktop",
                "store_path": built_path,
                "pushed_at": NOW,
                "uploaded": {"paths": 0, "nar_bytes": 0},
            },
            {
                "device": "laptop",
                "store_path": built_path,
                "pushed_at": NOW,
                "uploaded": {"paths": 1, "nar_bytes": built.nar.len()},
            },
        ])
    );
}

#[tokio::test]
async fn the_overview_shows_when_the_last_gc_and_budget_check_ran() {
    let server = configured().start().await;
    server.advance_clock(TimeDelta::hours(1));
    gc::run_once(server.state(), gc::Mode::Delete)
        .await
        .expect("a run");
    server.advance_clock(TimeDelta::hours(1));
    budget::evict_once(server.state()).await.expect("a check");

    let overview = get_json(&server, ui::OVERVIEW).await;

    assert_eq!(overview["last_gc"], "2026-11-29T13:00:00Z");
    assert_eq!(overview["last_budget_check"], "2026-11-29T14:00:00Z");
}

#[tokio::test]
async fn the_overview_tells_whether_anonymous_reads_are_allowed() {
    for (anonymous_reads, allowed) in [
        (AnonymousReads::Allowed, true),
        (AnonymousReads::Refused, false),
    ] {
        let server = configured().anonymous_reads(anonymous_reads).start().await;

        let overview = get_json(&server, ui::OVERVIEW).await;

        assert_eq!(overview["anonymous_reads"], allowed, "{anonymous_reads:?}");
    }
}

#[tokio::test]
async fn devices_are_listed_by_name_with_their_pushes_and_never_a_token() {
    let server = configured().start().await;
    let laptop = server.add_device("laptop").await;
    server.add_device("desktop").await;
    let old = server.add_device("old").await;
    let path = server.seed_own(plain()).await;
    push(&server, &laptop, &path).await;
    server.advance_clock(TimeDelta::minutes(5));
    server.revoke_device("old").await;

    let answer = get(&server, ui::DEVICES).await;

    assert_eq!(answer.status, StatusCode::OK);
    let stored_hash =
        Sha256::digest(laptop.expose().as_bytes())
            .iter()
            .fold(String::new(), |mut hex, byte| {
                write!(hex, "{byte:02x}").expect("writing to a String");
                hex
            });
    for secret in [laptop.expose(), old.expose(), stored_hash.as_str(), "token"] {
        assert!(!answer.text().contains(secret), "the body names {secret}");
    }
    let devices = body(&answer);
    let names: Vec<&str> = devices["devices"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|d| d["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(names, ["desktop", "laptop", "old"]);
    assert_eq!(devices["counted_since"], NOW);
    let [desktop, laptop, old] = [0, 1, 2].map(|i| &devices["devices"][i]);
    assert_eq!(
        laptop,
        &json!({
            "id": 1,
            "name": "laptop",
            "created_at": NOW,
            "last_used_at": NOW,
            "revoked_at": null,
            "last_push_at": NOW,
            "pushes": 1,
            "activity": {
                "uploads": {"stored": 0, "already_stored": 0, "refused": 0, "failed": 0},
                "upload_nar_bytes": 0,
                "pushes": {"accepted": 1, "refused": 0, "failed": 0},
                "downloads": {"narinfo": 0, "nar": 0, "nar_bytes": 0},
            },
        })
    );
    assert_eq!(desktop["last_push_at"], Value::Null);
    assert_eq!(desktop["pushes"], 0);
    assert_eq!(desktop["activity"]["pushes"]["accepted"], 0);
    assert_eq!(old["revoked_at"], "2026-11-29T12:05:00Z");
}

#[tokio::test]
async fn the_ui_keeps_its_totals_across_a_restart_while_the_metrics_start_at_zero() {
    let server = configured().start().await;
    let token = server.add_device("laptop").await;
    let own = server.seed_own(plain()).await;
    push(&server, &token, &own).await;
    let narinfo = format!("/{}.narinfo", own.store_path.hash());
    assert_eq!(get(&server, &narinfo).await.status, StatusCode::OK);
    server.advance_clock(TimeDelta::hours(1));
    gc::run_once(server.state(), gc::Mode::Delete)
        .await
        .expect("a run");
    server.advance_clock(TimeDelta::hours(1));
    budget::evict_once(server.state()).await.expect("a check");
    statistics::flush(server.state()).await.expect("a flush");

    let restarted = configured()
        .database(server.into_database())
        .clock_at(Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap())
        .start()
        .await;
    assert_eq!(get(&restarted, &narinfo).await.status, StatusCode::OK);

    let overview = get_json(&restarted, ui::OVERVIEW).await;
    assert_eq!(overview["started_at"], "2026-11-30T12:00:00Z");
    assert_eq!(overview["counted_since"], NOW);
    assert_eq!(overview["requests"]["narinfo"]["own"], 2);
    assert_eq!(overview["last_gc"], "2026-11-29T13:00:00Z");
    assert_eq!(overview["last_budget_check"], "2026-11-29T14:00:00Z");
    let devices = get_json(&restarted, ui::DEVICES).await;
    assert_eq!(devices["devices"][0]["activity"]["pushes"]["accepted"], 1);
    assert_eq!(
        restarted
            .state()
            .metrics()
            .narinfo_requests_with(NarinfoResult::Own),
        1
    );
}

/// Reads the narinfo and the NAR of `path` with the read token.
async fn read_with(server: &TestServer, token: &DeviceToken, path: &SeededPath) {
    let bearer = format!("Bearer {}", token.expose());
    for uri in [
        format!("/{}.narinfo", path.store_path.hash()),
        format!("/{}", path.narinfo.url),
    ] {
        let answer = request(server, Method::GET, &uri, &[("authorization", &bearer)]).await;
        assert_eq!(answer.status, StatusCode::OK, "{uri}");
    }
}

#[tokio::test]
async fn downloads_with_a_read_token_show_per_device_and_in_the_overview_and_survive_a_restart() {
    let server = configured().start().await;
    server.add_device("laptop").await;
    server.add_device("desktop").await;
    let token = server.add_token("laptop", TokenScope::Read).await;
    let own = server.seed_own(plain()).await;
    read_with(&server, &token, &own).await;
    read_with(&server, &token, &own).await;
    // Anonymous
    get(&server, &format!("/{}.narinfo", own.store_path.hash())).await;
    statistics::flush(server.state()).await.expect("a flush");

    let restarted = configured().database(server.into_database()).start().await;
    // The NAR is gone with the storage of the first server; the narinfo is in the database
    let bearer = format!("Bearer {}", token.expose());
    let narinfo = format!("/{}.narinfo", own.store_path.hash());
    let answer = request(
        &restarted,
        Method::GET,
        &narinfo,
        &[("authorization", &bearer)],
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);

    let bytes = 2 * own.file.len();
    let overview = get_json(&restarted, ui::OVERVIEW).await;
    assert_eq!(overview["requests"]["authenticated_narinfo"], 3);
    assert_eq!(overview["requests"]["narinfo"]["own"], 4);
    // A revoked name that is added again counts once
    restarted.revoke_device("laptop").await;
    restarted.add_device("laptop").await;
    let overview = get_json(&restarted, ui::OVERVIEW).await;
    assert_eq!(overview["requests"]["authenticated_narinfo"], 3);
    let devices = get_json(&restarted, ui::DEVICES).await;
    assert_eq!(
        devices["devices"][0]["activity"]["downloads"],
        json!({"narinfo": 0, "nar": 0, "nar_bytes": 0}),
        "desktop"
    );
    let laptop = &devices["devices"][1];
    assert_eq!(
        laptop["activity"]["downloads"],
        json!({"narinfo": 3, "nar": 2, "nar_bytes": bytes})
    );
    let id = laptop["id"].as_i64().expect("an id");
    let detail = get_json(&restarted, &ui::DEVICE.replace("{id}", &id.to_string())).await;
    assert_eq!(
        detail["activity"]["downloads"],
        json!({"narinfo": 3, "nar": 2, "nar_bytes": bytes})
    );
    assert_eq!(detail["pushes"], 0);
    assert_eq!(detail["last_push_at"], Value::Null);
    assert_eq!(detail.get("downloads"), None);
}

#[tokio::test]
async fn stored_totals_that_this_version_cannot_read_are_left_out_and_the_server_starts() {
    let db = TestDb::sqlite().await;
    let row = |name: &str, device: Option<&str>, value| Statistic {
        name: name.to_string(),
        device: device.map(str::to_string),
        value,
    };
    db.save_statistics(&[
        row("narinfo_requests:miss", None, 3),
        row("narinfo_requests:own", None, -1),
        row("pushes:accepted", Some("not a name!"), 1),
        row("a_total_of_a_later_version", None, 7),
        row("counted_since", None, i64::MAX),
    ])
    .await
    .expect("saved");

    let server = configured().database(db).start().await;

    let overview = get_json(&server, ui::OVERVIEW).await;
    assert_eq!(overview["requests"]["narinfo"]["miss"], 3);
    assert_eq!(overview["requests"]["narinfo"]["own"], 0);
    assert_eq!(overview["counted_since"], NOW);
}

/// Three own paths and one upstream path that is known by its narinfo only.
struct Catalog {
    server: TestServer,
    own: Vec<SeededPath>,
    upstream: SeededPath,
    _fake: FakeUpstream,
}

impl Catalog {
    async fn new() -> Self {
        let fake = FakeUpstream::start().await;
        let upstream = fake.add_path(UpstreamSpec::new(Compression::None));
        let server = configured().upstream(&fake).start().await;
        let mut own = Vec::new();
        for _ in 0..3 {
            own.push(server.seed_own(plain()).await);
        }
        let narinfo = format!("/{}.narinfo", upstream.store_path.hash());
        assert_eq!(get(&server, &narinfo).await.status, StatusCode::OK);
        Self {
            server,
            own,
            upstream,
            _fake: fake,
        }
    }

    fn all(&self) -> Vec<&SeededPath> {
        self.own.iter().chain([&self.upstream]).collect()
    }

    async fn search(&self, query: &str) -> Value {
        get_json(&self.server, &format!("{}?{query}", ui::PATHS)).await
    }
}

fn hashes(page: &Value) -> Vec<String> {
    page["paths"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|p| {
            let path = p["store_path"].as_str().expect("a path");
            path.trim_start_matches("/nix/store/")[..32].to_string()
        })
        .collect()
}

fn sorted_hashes(paths: &[&SeededPath]) -> Vec<String> {
    let mut hashes: Vec<String> = paths.iter().map(|p| hash_of(p)).collect();
    hashes.sort();
    hashes
}

#[tokio::test]
async fn the_search_parameters_q_and_origin_select_the_paths() {
    let catalog = Catalog::new().await;
    let name = catalog.own[1].store_path.name().to_string();
    let own: Vec<&SeededPath> = catalog.own.iter().collect();
    let rows: [(&str, String, Vec<String>); 5] = [
        ("everything", String::new(), sorted_hashes(&catalog.all())),
        (
            "a name",
            format!("q={name}"),
            sorted_hashes(&[&catalog.own[1]]),
        ),
        ("own paths", "origin=own".to_string(), sorted_hashes(&own)),
        (
            "upstream paths",
            "origin=upstream".to_string(),
            sorted_hashes(&[&catalog.upstream]),
        ),
        (
            "a name of the other origin",
            format!("q={name}&origin=upstream"),
            vec![],
        ),
    ];
    for (row, query, expected) in rows {
        let page = catalog.search(&query).await;
        assert_eq!(hashes(&page), expected, "{row}");
        assert_eq!(page["next"], Value::Null, "{row}");
    }
}

#[tokio::test]
async fn a_path_row_says_whether_the_object_is_stored() {
    let catalog = Catalog::new().await;

    let page = catalog.search("").await;

    let rows = page["paths"].as_array().expect("a list");
    let row = |path: &SeededPath| {
        rows.iter()
            .find(|r| r["store_path"] == path.store_path.to_string())
            .expect("the path is listed")
    };
    let own = &catalog.own[0];
    assert_eq!(row(own)["origin"], "own");
    assert_eq!(row(own)["stored"], true);
    assert_eq!(row(own)["nar_size"], own.narinfo.nar_size.get());
    assert_eq!(row(own)["file_size"], own.file.len());
    assert_eq!(row(own)["created_at"], NOW);
    assert_eq!(row(own)["last_access_at"], NOW);
    let upstream = row(&catalog.upstream);
    assert_eq!(upstream["origin"], "upstream");
    assert_eq!(upstream["stored"], false);
}

#[tokio::test]
async fn paths_are_paged_by_hash() {
    let catalog = Catalog::new().await;
    let all = sorted_hashes(&catalog.all());

    let first = catalog.search("limit=3").await;
    let second = catalog.search(&format!("limit=3&after={}", all[2])).await;
    let exact = catalog.search("limit=4").await;

    assert_eq!(hashes(&first), all[..3]);
    assert_eq!(first["next"], all[2]);
    assert_eq!(hashes(&second), all[3..]);
    assert_eq!(second["next"], Value::Null);
    assert_eq!(hashes(&exact), all);
    assert_eq!(
        exact["next"],
        Value::Null,
        "nothing follows a full last page"
    );
}

#[tokio::test]
async fn the_detail_of_a_path_has_its_narinfo_references_referrers_and_pushes() {
    let server = configured().start().await;
    let token = server.add_device("laptop").await;
    let dependency = server.seed_own(plain()).await;
    let missing = server.new_path(plain(), 0);
    let app = server
        .seed_own(
            Seed::new(Compression::Zstd)
                .referencing(dependency.store_path.clone())
                .referencing(missing.store_path.clone()),
        )
        .await;
    let user = server
        .seed_own(plain().referencing(app.store_path.clone()))
        .await;
    // A push is accepted only for a complete closure, which this path lacks
    let db = server.state().db();
    let laptop = db
        .find_device_by_token(&token.hash())
        .await
        .expect("a lookup")
        .expect("the device exists")
        .device;
    let root = StoreHash::from(&app.store_path);
    db.record_pushes(laptop, &[root], server.state().clock().now())
        .await
        .expect("recorded");

    let detail = get_json(&server, &format!("{}/{}", ui::PATHS, hash_of(&app))).await;

    assert_eq!(detail["store_path"], app.store_path.to_string());
    assert_eq!(detail["origin"], "own");
    assert_eq!(detail["stored"], true);
    assert_eq!(detail["nar_hash"], app.narinfo.nar_hash.to_string());
    assert_eq!(detail["nar_size"], app.narinfo.nar_size.get());
    assert_eq!(
        detail["file_hash"],
        app.narinfo
            .file_hash
            .as_ref()
            .expect("a file hash")
            .to_string()
    );
    assert_eq!(detail["file_size"], app.file.len());
    assert_eq!(detail["compression"], "zstd");
    assert_eq!(detail["deriver"], Value::Null);
    assert_eq!(detail["ca"], Value::Null);
    assert_eq!(detail["signatures"].as_array().expect("a list").len(), 1);
    assert_eq!(detail["created_at"], NOW);
    let mut references = vec![
        json!({"store_path": dependency.store_path.to_string(), "known": true, "stored": true}),
        json!({"store_path": missing.store_path.to_string(), "known": false, "stored": false}),
    ];
    references.sort_by_key(|r| r["store_path"].as_str().map(str::to_string));
    let mut listed = detail["references"].as_array().expect("a list").clone();
    listed.sort_by_key(|r| r["store_path"].as_str().map(str::to_string));
    assert_eq!(listed, references);
    assert_eq!(
        detail["referrers"],
        json!([{"store_path": user.store_path.to_string()}])
    );
    assert_eq!(
        detail["pushes"],
        json!([{"device": "laptop", "pushed_at": NOW}])
    );
}

#[tokio::test]
async fn the_limit_and_the_query_length_are_accepted_up_to_their_bounds() {
    let catalog = Catalog::new().await;
    let paths = ui::PATHS;
    let query = |chars: usize| format!("{paths}?q={}", "a".repeat(chars));
    let limit = |value: usize| format!("{paths}?limit={value}");
    let rows = [
        ("longest query", query(ui::MAX_QUERY_CHARS), StatusCode::OK),
        (
            "query too long",
            query(ui::MAX_QUERY_CHARS + 1),
            StatusCode::BAD_REQUEST,
        ),
        ("smallest limit", limit(1), StatusCode::OK),
        ("limit zero", limit(0), StatusCode::BAD_REQUEST),
        ("largest limit", limit(ui::MAX_LIMIT), StatusCode::OK),
        (
            "limit too large",
            limit(ui::MAX_LIMIT + 1),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (row, uri, status) in rows {
        let answer = get(&catalog.server, &uri).await;
        assert_eq!(answer.status, status, "{row}");
    }
}

#[tokio::test]
async fn bad_parameters_are_400_and_unknown_paths_404_with_a_json_error() {
    let catalog = Catalog::new().await;
    let unknown = catalog.server.new_path(plain(), 0);
    let paths = ui::PATHS;
    let rows = [
        (
            "limit not a number",
            format!("{paths}?limit=many"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "unknown origin",
            format!("{paths}?origin=sideways"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "after is no hash",
            format!("{paths}?after=abc"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "hash is malformed",
            format!("{paths}/not-a-hash"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "hash is unknown",
            format!("{paths}/{}", hash_of(&unknown)),
            StatusCode::NOT_FOUND,
        ),
    ];
    for (row, uri, status) in rows {
        let answer = get(&catalog.server, &uri).await;
        assert_eq!(answer.status, status, "{row}");
        let error = body(&answer);
        assert!(
            error["error"].as_str().is_some_and(|text| !text.is_empty()),
            "{row}: {error}"
        );
        if status == StatusCode::NOT_FOUND {
            assert_eq!(
                error["error"],
                format!("{} is not known", hash_of(&unknown)),
                "{row}"
            );
        }
    }
}

#[tokio::test]
async fn the_ui_routes_answer_only_get_and_the_device_routes_still_need_a_device_token() {
    let server = configured().start().await;
    let seeded = server.seed_own(plain()).await;
    let detail = format!("{}/{}", ui::PATHS, hash_of(&seeded));
    let cookie = server.admin_session("admin").await;
    for uri in [ui::OVERVIEW, ui::DEVICES, ui::PATHS, detail.as_str()] {
        assert_eq!(get(&server, uri).await.status, StatusCode::OK, "{uri}");
        let answer = request(&server, Method::POST, uri, &[("cookie", &cookie)]).await;
        assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "POST {uri}");
    }

    let device = get(&server, speichr_api::DEVICE).await;
    let push = request(&server, Method::POST, speichr_api::PUSHES, &[]).await;

    assert_eq!(device.status, StatusCode::UNAUTHORIZED);
    assert_eq!(push.status, StatusCode::UNAUTHORIZED);
}
