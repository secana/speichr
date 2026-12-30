//! Measures the server end to end: the upload and download of a NAR over HTTP, the rate of small
//! uploads and of narinfo answers, and the CPU the upload pipeline spends per byte.
//!
//! ```text
//! cargo run -p speichr --example server_bench --release -- [all|transfer|many|narinfo|pipeline] [file]
//! ```
//!
//! `pipeline` takes an optional file to compress instead of the generated content: pass a real NAR
//! (`nix-store --dump <path> > real.nar`) to see what `upload.zstd_level` costs on real data.
//!
//! The server is a `TestServer`: local disk and SQLite in temporary directories, so the numbers
//! are the code of this repository, not a deployment with S3 or `PostgreSQL`.
//!
//! Two things to keep in mind when reading the rates. The client runs in this process and shares
//! the cores with the server, and the requests of one round are driven from a single task, so the
//! absolute rates are a floor, not the capacity of the server. What they do compare fairly is one
//! route against another: `nix-cache-info` touches no database and is the control for the cost of
//! the router itself.

#![allow(clippy::cast_precision_loss)]

use std::time::{Duration, Instant};

use async_compression::Level;
use async_compression::tokio::write::ZstdEncoder;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use speichr::testing::{Seed, SeededPath, TestServer};
use speichr_api::{MissingRequest, MissingResponse};
use speichr_protocol::{Compression, NarHash, NarSize, Sha256Hash};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;

const MIB: u64 = 1024 * 1024;
/// The NAR that is uploaded and downloaded again.
const NAR_MIB: u64 = 256;
/// The paths that the narinfo rate asks for, in one round.
const NARINFOS: usize = 200;
/// The paths that the closure case uploads, in one round.
const SMALL_UPLOADS: usize = 200;
/// Rounds per concurrency, so that one slow round does not decide the rate.
const ROUNDS: usize = 4;
const CONCURRENCY: [usize; 3] = [1, 8, 64];
const NAR_CONTENT_TYPE: &str = "application/x-nix-nar";

#[tokio::main]
async fn main() {
    let target = std::env::args().nth(1).unwrap_or_else(|| "all".to_owned());
    let (transfer, many, narinfo, pipeline) = match target.as_str() {
        "all" => (true, true, true, true),
        "transfer" => (true, false, false, false),
        "many" => (false, true, false, false),
        "narinfo" => (false, false, true, false),
        "pipeline" => (false, false, false, true),
        other => {
            eprintln!("unknown target {other:?}: use all, transfer, many, narinfo or pipeline");
            return;
        }
    };

    if transfer || many || narinfo {
        let server = TestServer::start().await;
        let client = reqwest::Client::new();
        if transfer {
            transfer_a_nar(&server, &client).await;
        }
        if many {
            many_small_uploads(&server, &client).await;
        }
        if narinfo {
            narinfo_rate(&server, &client).await;
        }
    }
    if pipeline {
        upload_pipeline_cost(std::env::args().nth(2)).await;
    }
}

// ---------------------------------------------------------------- upload and download

/// Uploads a NAR the way the agent does and downloads it again.
async fn transfer_a_nar(server: &TestServer, client: &reqwest::Client) {
    let token = server.add_device("bench").await;
    println!("building a {NAR_MIB} MiB NAR of binary-like content...");
    let path = incompressible_path(server, NAR_MIB * MIB);

    upload(server, client, token.expose(), &path).await;
    download(server, client, &path).await;
}

/// The closure case: many small paths, where the cost is one commit per path, not the bytes.
async fn many_small_uploads(server: &TestServer, client: &reqwest::Client) {
    let token = server.add_device("many").await;
    println!("\n== {SMALL_UPLOADS} small uploads ==");
    for concurrency in [1usize, 8] {
        let paths: Vec<SeededPath> = (0..SMALL_UPLOADS)
            .map(|_| server.new_path(Seed::new(Compression::None), 4096))
            .collect();
        let start = Instant::now();
        futures::stream::iter(
            paths
                .iter()
                .map(|path| upload_one(server, client, token.expose(), path)),
        )
        .buffer_unordered(concurrency)
        .collect::<Vec<()>>()
        .await;
        let elapsed = start.elapsed();
        println!(
            "   {concurrency:>2} in flight:  {:>7.0} paths per second, {:>8.2?} each",
            SMALL_UPLOADS as f64 / elapsed.as_secs_f64(),
            Duration::from_secs_f64(
                elapsed.as_secs_f64() * concurrency as f64 / SMALL_UPLOADS as f64
            ),
        );
    }
}

/// A path whose NAR does not compress, so the stored object is as large as the upload and the
/// numbers are not a measurement of zstd on a run of one byte.
fn incompressible_path(server: &TestServer, size: u64) -> SeededPath {
    let mut path = server.new_path(Seed::new(Compression::None), 0);
    let nar =
        speichr_protocol::nar::Entry::file(realistic_bytes(usize::try_from(size).expect("fits")))
            .to_nar();
    path.narinfo.nar_hash = NarHash::new(Sha256Hash::from_bytes(Sha256::digest(&nar).into()));
    path.narinfo.nar_size = NarSize::new(nar.len() as u64).expect("a NAR is never empty");
    path.nar = nar;
    path
}

/// `uploads/missing`, then the `PUT`: the server hashes the NAR and compresses it with zstd while
/// it streams, so this is the write path end to end.
async fn upload(server: &TestServer, client: &reqwest::Client, token: &str, path: &SeededPath) {
    announce(server, client, token, path).await;
    let start = Instant::now();
    put_nar(server, client, token, path).await;
    println!("\n== upload ==");
    report_transfer("one client", path.nar.len() as u64, start.elapsed(), 1);
}

/// What an agent does for one path: announce it, then send its NAR.
async fn upload_one(server: &TestServer, client: &reqwest::Client, token: &str, path: &SeededPath) {
    announce(server, client, token, path).await;
    put_nar(server, client, token, path).await;
}

async fn announce(server: &TestServer, client: &reqwest::Client, token: &str, path: &SeededPath) {
    let request = MissingRequest {
        paths: vec![path.path_info()],
    };
    let answer = client
        .post(format!("{}{}", server.url(), speichr_api::UPLOADS_MISSING))
        .bearer_auth(token)
        .json(&request)
        .send()
        .await
        .expect("uploads/missing answers");
    let missing: MissingResponse = answer.json().await.expect("a missing response");
    assert_eq!(missing.upload.len(), 1, "the server asks for the path");
}

async fn put_nar(server: &TestServer, client: &reqwest::Client, token: &str, path: &SeededPath) {
    let answer = client
        .put(format!(
            "{}{}",
            server.url(),
            speichr_api::upload_path(&path.store_path)
        ))
        .bearer_auth(token)
        .header("content-type", NAR_CONTENT_TYPE)
        .body(path.nar.clone())
        .send()
        .await
        .expect("the upload answers");
    assert!(answer.status().is_success(), "{}", answer.status());
}

/// Downloads the stored NAR, alone and with several clients at once.
async fn download(server: &TestServer, client: &reqwest::Client, path: &SeededPath) {
    // An upload is stored with zstd, so the stored NAR is `.nar.zst`
    let url = format!("{}/nar/{}.nar.zst", server.url(), path.store_path.hash());
    println!("\n== download ==");
    for _ in 0..3 {
        let (bytes, elapsed) = fetch(client, &url).await;
        report_transfer("one client", bytes, elapsed, 1);
    }
    for clients in [4usize, 16] {
        let start = Instant::now();
        let fetches = (0..clients).map(|_| fetch(client, &url));
        let results = futures::future::join_all(fetches).await;
        let bytes: u64 = results.iter().map(|(bytes, _)| bytes).sum();
        report_transfer(
            &format!("{clients} clients"),
            bytes,
            start.elapsed(),
            clients,
        );
    }
}

async fn fetch(client: &reqwest::Client, url: &str) -> (u64, Duration) {
    let start = Instant::now();
    let mut response = client.get(url).send().await.expect("the download answers");
    assert!(response.status().is_success(), "{}", response.status());
    let mut bytes = 0u64;
    while let Some(chunk) = response.chunk().await.expect("a chunk of the body") {
        bytes += chunk.len() as u64;
    }
    (bytes, start.elapsed())
}

fn report_transfer(label: &str, bytes: u64, elapsed: Duration, clients: usize) {
    let total = throughput(bytes, elapsed);
    let each = if clients > 1 {
        format!(", {:>7.1} MiB/s each", total / clients as f64)
    } else {
        String::new()
    };
    println!(
        "   {label:>12}: {total:>8.1} MiB/s{each}   {} MiB in {elapsed:?}",
        bytes / MIB
    );
}

// ---------------------------------------------------------------- narinfo

/// How many narinfos the server answers: what a `nix build` asks for before it downloads
/// anything. Over HTTP and through the router, against the route without a database.
async fn narinfo_rate(server: &TestServer, client: &reqwest::Client) {
    println!("\n== narinfo ==");
    let mut names = Vec::with_capacity(NARINFOS);
    for _ in 0..NARINFOS {
        let path = server.seed_own(Seed::new(Compression::None)).await;
        names.push(format!("{}.narinfo", path.store_path.hash()));
    }
    let urls = names
        .iter()
        .map(|name| format!("{}/{name}", server.url()))
        .collect();

    report_rate("narinfo over HTTP", &Load::http(client, urls)).await;
    report_rate("narinfo in process", &Load::router(server, names)).await;
    let control = (0..NARINFOS).map(|_| "nix-cache-info".to_owned()).collect();
    report_rate("nix-cache-info (no db)", &Load::router(server, control)).await;
}

/// One round of requests, either over HTTP or through the router in process.
enum Load<'a> {
    Http {
        client: &'a reqwest::Client,
        urls: Vec<String>,
    },
    Router {
        // Built once: constructing the router per request would be what is measured
        router: Router,
        paths: Vec<String>,
    },
}

impl<'a> Load<'a> {
    fn http(client: &'a reqwest::Client, urls: Vec<String>) -> Self {
        Self::Http { client, urls }
    }

    fn router(server: &TestServer, paths: Vec<String>) -> Self {
        Self::Router {
            router: server.router(),
            paths,
        }
    }

    fn requests(&self) -> usize {
        match self {
            Self::Http { urls, .. } => urls.len(),
            Self::Router { paths, .. } => paths.len(),
        }
    }

    /// Runs every request of the round, `concurrency` of them in flight.
    async fn round(&self, concurrency: usize) {
        match self {
            Self::Http { client, urls } => {
                futures::stream::iter(urls.iter().map(|url| async move {
                    let response = client.get(url).send().await.expect("the server answers");
                    assert!(response.status().is_success(), "{}", response.status());
                    response.bytes().await.expect("the body");
                }))
                .buffer_unordered(concurrency)
                .collect::<Vec<()>>()
                .await;
            }
            Self::Router { router, paths } => {
                futures::stream::iter(paths.iter().map(|path| {
                    let router = router.clone();
                    async move {
                        let request = Request::builder()
                            .uri(format!("/{path}"))
                            .body(Body::empty())
                            .expect("a valid request");
                        let response = router.oneshot(request).await.expect("the router answers");
                        assert!(response.status().is_success(), "{}", response.status());
                    }
                }))
                .buffer_unordered(concurrency)
                .collect::<Vec<()>>()
                .await;
            }
        }
    }
}

/// Reports the rate of `load` for every concurrency, after a warm up round.
async fn report_rate(label: &str, load: &Load<'_>) {
    for concurrency in CONCURRENCY {
        load.round(concurrency).await;
        let start = Instant::now();
        for _ in 0..ROUNDS {
            load.round(concurrency).await;
        }
        let elapsed = start.elapsed();
        let requests = (load.requests() * ROUNDS) as f64;
        println!(
            "   {label:>22}, {concurrency:>2} in flight:  {:>9.0} per second, {:>8.2?} each",
            requests / elapsed.as_secs_f64(),
            Duration::from_secs_f64(elapsed.as_secs_f64() * concurrency as f64 / requests),
        );
    }
}

// ---------------------------------------------------------------- the upload pipeline

/// The CPU the upload path spends per byte: the NAR hash, zstd and the hash of the compressed
/// file, the way `upload::stream` runs them, on one task. Shows what `upload.zstd_level` costs.
async fn upload_pipeline_cost(file: Option<String>) {
    let (data, source) = match file {
        Some(path) => {
            let data = std::fs::read(&path).expect("the file to compress");
            (data, path)
        }
        None => (
            realistic_bytes(usize::try_from(128 * MIB).expect("fits")),
            "generated binary-like content".to_owned(),
        ),
    };
    let size = data.len() as u64;
    println!(
        "\n== upload pipeline on its own, {} MiB of {source}, one task ==",
        size / MIB
    );

    for level in [1i32, 2, 3, 6] {
        let start = Instant::now();
        let mut nar = Sha256::new();
        let mut file = Sha256::new();
        let mut encoder = ZstdEncoder::with_quality(Vec::new(), Level::Precise(level));
        let mut compressed = 0u64;
        for chunk in data.chunks(64 * 1024) {
            nar.update(chunk);
            encoder.write_all(chunk).await.expect("zstd compresses");
            let out = encoder.get_mut();
            compressed += out.len() as u64;
            file.update(&out);
            out.clear();
        }
        encoder.shutdown().await.expect("zstd ends the stream");
        let out = encoder.get_mut();
        compressed += out.len() as u64;
        file.update(&out);
        let _ = (nar.finalize(), file.finalize());
        let elapsed = start.elapsed();
        println!(
            "   zstd level {level}: {:>7.1} MiB/s, {} MiB -> {} MiB, {elapsed:?}",
            throughput(size, elapsed),
            size / MIB,
            compressed / MIB,
        );
    }

    let start = Instant::now();
    let mut hash = Sha256::new();
    for chunk in data.chunks(64 * 1024) {
        hash.update(chunk);
    }
    let _ = hash.finalize();
    println!(
        "   sha256 alone: {:>8.1} MiB/s (the NAR hash; the file hash runs over the compressed bytes)",
        throughput(size, start.elapsed())
    );
}

/// Bytes that compress like a NAR of binaries: mostly incompressible with runs of zeroes. Real
/// store paths compress better, so the levels lie closer together here than they do in practice.
fn realistic_bytes(len: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(len + 72);
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    while data.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        data.extend_from_slice(&state.to_le_bytes());
        if state.is_multiple_of(8) {
            data.extend_from_slice(&[0u8; 64]);
        }
    }
    data.truncate(len);
    data
}

fn throughput(bytes: u64, elapsed: Duration) -> f64 {
    (bytes as f64 / MIB as f64) / elapsed.as_secs_f64()
}
