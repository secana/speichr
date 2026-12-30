//! Measures the read paths of `Storage` against the `object_store` path they replace.
//!
//! ```text
//! cargo run -p speichr-storage --example read_bench --release -- local
//! cargo run -p speichr-storage --example read_bench --release -- s3
//! cargo run -p speichr-storage --example read_bench --release -- ranges [settings.toml]
//! ```
//!
//! `local` compares the fast path with `object_store`'s 8 KiB chunked stream, sequentially and
//! with several readers at once. `s3` starts rustfs in a container (needs Docker) and compares
//! HTTP/1, HTTP/2 by ALPN and HTTP/2 with prior knowledge, with and without the coalescing.
//! `ranges` compares one stream with several ranges at once. Without an argument it puts a delay
//! in front of rustfs, to tell from which round trip time a parallel reader would pay off; with a
//! file that has an `[s3]` section it measures that bucket, writing one object and deleting it
//! again.

#![allow(clippy::cast_precision_loss)]

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::{ClientOptions, GetOptions, ObjectStore};
use speichr_settings::S3;
use speichr_storage::{ObjectKey, PartSize, Storage};
use tokio::net::{TcpListener, TcpStream};

const MIB: u64 = 1024 * 1024;
/// Large enough that the per-chunk overhead shows, small enough for a quick run.
const SIZE: u64 = 256 * MIB;
const KEY: &str = "benchmark/object";
/// The key of a run against a real bucket, deleted when the run ends.
const BENCH_KEY: &str = "speichr-read-bench/object";
const RUNS: usize = 5;
const CONCURRENCY: [usize; 3] = [1, 8, 32];

#[tokio::main]
async fn main() {
    let target = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "local".to_owned());
    println!(
        "{} MiB object, {RUNS} runs, {} worker threads\n",
        SIZE / MIB,
        std::thread::available_parallelism().map_or(0, NonZeroUsize::get)
    );
    match target.as_str() {
        "local" => local().await,
        "s3" => s3().await,
        "ranges" => ranges().await,
        other => eprintln!("unknown target {other:?}: use `local`, `s3` or `ranges`"),
    }
}

// ---------------------------------------------------------------- ranged reads over latency

/// Whether reading an object as several ranges at once beats one stream depends on the distance to
/// the bucket: one TCP stream is window-limited, several are not. A bucket on the same host or LAN
/// has nothing to gain. Without a settings file this puts a delay in front of rustfs to show from
/// which round trip time it would start to pay off; with one it measures the real bucket, where the
/// round trip is whatever it is.
async fn ranges() {
    let Some(settings) = configured_s3() else {
        return ranges_over_a_delay().await;
    };
    let storage = Storage::s3(&settings, part_size(8 * MIB as usize)).expect("storage");
    let key = ObjectKey::new(BENCH_KEY).expect("key");
    println!(
        "bucket {} at {}",
        settings.bucket,
        settings
            .endpoint
            .as_deref()
            .unwrap_or("the default endpoint")
    );
    write_object(&storage, &key).await;

    let (bytes, elapsed) = whole(&storage, &key).await;
    println!("   one stream:  {:>8.1} MiB/s", throughput(bytes, elapsed));
    for parts in [4usize, 8, 16] {
        let (bytes, elapsed) = in_ranges(&storage, &key, parts).await;
        println!(
            "   {parts:>2} ranges:   {:>8.1} MiB/s",
            throughput(bytes, elapsed)
        );
    }

    // The object has no row in the database, so nothing else would ever delete it
    storage.delete(&key).await.expect("delete the test object");
    println!("\nthe test object is deleted");
}

/// The `[s3]` settings of the file named as the second argument, for a run against a real bucket.
fn configured_s3() -> Option<S3> {
    let path = std::env::args().nth(2)?;
    let text = std::fs::read_to_string(&path).expect("the settings file");
    let file: toml::Value = toml::from_str(&text).expect("a TOML file");
    let section = file
        .get("s3")
        .cloned()
        .expect("the file has an [s3] section");
    Some(section.try_into().expect("the [s3] settings"))
}

async fn ranges_over_a_delay() {
    println!("starting rustfs...");
    let rustfs = speichr_rustfs_testcontainer::RustFsContainer::start()
        .await
        .expect("rustfs");
    let direct: S3 = toml::from_str(&rustfs.s3_toml()).expect("settings");
    let key = ObjectKey::new(KEY).expect("key");
    write_object(
        &Storage::s3(&direct, part_size(8 * MIB as usize)).expect("storage"),
        &key,
    )
    .await;

    for one_way in [0u64, 1, 5, 25] {
        let endpoint = delayed_endpoint(&direct, Duration::from_millis(one_way)).await;
        let mut settings = direct.clone();
        settings.endpoint = Some(endpoint);
        let storage = Storage::s3(&settings, part_size(8 * MIB as usize)).expect("storage");
        println!("\n== {} ms round trip ==", one_way * 2);
        let (bytes, elapsed) = whole(&storage, &key).await;
        println!("   one stream:  {:>8.1} MiB/s", throughput(bytes, elapsed));
        for parts in [4usize, 8, 16] {
            let (bytes, elapsed) = in_ranges(&storage, &key, parts).await;
            println!(
                "   {parts:>2} ranges:   {:>8.1} MiB/s",
                throughput(bytes, elapsed)
            );
        }
    }
}

/// Reads the whole object as one stream.
async fn whole(storage: &Storage, key: &ObjectKey) -> (u64, Duration) {
    let begin = Instant::now();
    let object = storage.get(key, None).await.expect("get");
    let drained = drain(
        object.stream.map(|chunk| chunk.expect("chunk")).boxed(),
        begin,
    )
    .await;
    (drained.bytes, drained.elapsed)
}

/// Reads the object as `parts` ranges at once, the way a parallel reader would.
async fn in_ranges(storage: &Storage, key: &ObjectKey, parts: usize) -> (u64, Duration) {
    let size = SIZE;
    let part = size.div_ceil(parts as u64);
    let begin = Instant::now();
    let reads = (0..parts as u64).map(|index| {
        let start = index * part;
        let end = (start + part).min(size);
        async move {
            let object = storage
                .get(key, Some((start..end).into()))
                .await
                .expect("ranged get");
            drain(
                object.stream.map(|chunk| chunk.expect("chunk")).boxed(),
                Instant::now(),
            )
            .await
            .bytes
        }
    });
    let bytes: u64 = futures::future::join_all(reads).await.into_iter().sum();
    (bytes, begin.elapsed())
}

/// Starts a TCP proxy in front of the endpoint of `settings` that holds every chunk for `delay` in
/// both directions, and returns its endpoint. Order is kept and the bandwidth is not limited: each
/// chunk is passed on `delay` after it arrived, which is what distance does to a stream.
async fn delayed_endpoint(settings: &S3, delay: Duration) -> String {
    let endpoint = settings.endpoint.as_deref().expect("an endpoint");
    let authority = endpoint.trim_start_matches("http://");
    let port: u16 = authority
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .expect("a port");
    let upstream = SocketAddr::from(([127, 0, 0, 1], port));

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind the proxy");
    let local = listener.local_addr().expect("the proxy address");
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let Ok(server) = TcpStream::connect(upstream).await else {
                    return;
                };
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                tokio::spawn(forward(client_read, server_write, delay));
                tokio::spawn(forward(server_read, client_write, delay));
            });
        }
    });
    format!("http://127.0.0.1:{}", local.port())
}

/// Copies one direction, holding every chunk for `delay`.
async fn forward(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    delay: Duration,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (sender, mut receiver) = tokio::sync::mpsc::channel::<(Instant, Vec<u8>)>(1024);
    let writer = tokio::spawn(async move {
        while let Some((due, bytes)) = receiver.recv().await {
            tokio::time::sleep_until(due.into()).await;
            if to.write_all(&bytes).await.is_err() {
                return;
            }
        }
        let _ = to.shutdown().await;
    });
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if sender
                    .send((Instant::now() + delay, buffer[..read].to_vec()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    drop(sender);
    let _ = writer.await;
}

// ---------------------------------------------------------------- the local disk

async fn local() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("storage");
    let key = ObjectKey::new(KEY).expect("key");
    let storage = Storage::local(&root, part_size(8 * MIB as usize)).expect("storage");
    write_object(&storage, &key).await;
    let root = root.canonicalize().expect("canonicalize");

    let fast = Reader::storage("speichr fast path", storage);
    let baseline = Reader::object_store(&root);

    println!("== sequential ==");
    for reader in [&baseline, &fast] {
        let mut stats = Vec::new();
        reader.read().await; // warm the page cache
        for _ in 0..RUNS {
            stats.push(reader.read().await);
        }
        report(reader.name, &stats);
    }

    println!("\n== a range of the last 128 MiB ==");
    for reader in [&baseline, &fast] {
        reader.read_from(SIZE - 128 * MIB).await;
        let stats = vec![reader.read_from(SIZE - 128 * MIB).await];
        report(reader.name, &stats);
    }

    println!("\n== readers at once (aggregate throughput) ==");
    for readers in CONCURRENCY {
        for reader in [&baseline, &fast] {
            let start = Instant::now();
            let reads = (0..readers).map(|_| reader.read());
            let drained: Vec<Drained> = futures::future::join_all(reads).await;
            let elapsed = start.elapsed();
            let bytes: u64 = drained.iter().map(|d| d.bytes).sum();
            println!(
                "{:>24} x{readers:<3} {:>9.1} MiB/s total, {:>7.1} MiB/s each, {:?}",
                reader.name,
                throughput(bytes, elapsed),
                throughput(bytes, elapsed) / readers as f64,
                elapsed
            );
        }
    }
}

/// One way to read the benchmark object.
struct Reader {
    name: &'static str,
    source: Source,
}

enum Source {
    /// `Storage`, which uses the local fast path or coalesced S3 reads.
    Storage(Storage),
    /// The `object_store` stream that the fast path replaces: 8 KiB chunks.
    Store(Arc<dyn ObjectStore>),
}

impl Reader {
    fn storage(name: &'static str, storage: Storage) -> Self {
        Self {
            name,
            source: Source::Storage(storage),
        }
    }

    fn object_store(root: &Path) -> Self {
        let store = LocalFileSystem::new_with_prefix(root).expect("local store");
        Self {
            name: "object_store 8 KiB",
            source: Source::Store(Arc::new(store)),
        }
    }

    fn store(name: &'static str, store: Arc<dyn ObjectStore>) -> Self {
        Self {
            name,
            source: Source::Store(store),
        }
    }

    async fn read(&self) -> Drained {
        self.stream(None).await
    }

    async fn read_from(&self, start: u64) -> Drained {
        self.stream(Some(start)).await
    }

    async fn stream(&self, start: Option<u64>) -> Drained {
        let begin = Instant::now();
        let stream: BoxStream<'static, Bytes> = match &self.source {
            Source::Storage(storage) => {
                let key = ObjectKey::new(KEY).expect("key");
                let object = storage
                    .get(&key, start.map(|s| (s..).into()))
                    .await
                    .expect("get");
                object.stream.map(|chunk| chunk.expect("chunk")).boxed()
            }
            Source::Store(store) => {
                let options = GetOptions {
                    range: start.map(object_store::GetRange::Offset),
                    ..GetOptions::default()
                };
                let result = store
                    .get_opts(&object_store::path::Path::from(KEY), options)
                    .await
                    .expect("get_opts");
                result
                    .into_stream()
                    .map(|chunk| chunk.expect("chunk"))
                    .boxed()
            }
        };
        drain(stream, begin).await
    }
}

// ---------------------------------------------------------------- S3

async fn s3() {
    println!("starting rustfs...");
    let rustfs = speichr_rustfs_testcontainer::RustFsContainer::start()
        .await
        .expect("rustfs");
    let settings: S3 = toml::from_str(&rustfs.s3_toml()).expect("settings");
    let key = ObjectKey::new(KEY).expect("key");
    let storage = Storage::s3(&settings, part_size(8 * MIB as usize)).expect("storage");
    write_object(&storage, &key).await;
    println!("endpoint {}\n", settings.endpoint.as_deref().unwrap_or("?"));

    println!("== the raw object_store stream, no coalescing ==");
    for (name, protocol) in [
        ("HTTP/1 only (default)", Protocol::Http1Only),
        ("HTTP/2 allowed (ALPN)", Protocol::Http2Allowed),
        ("HTTP/2 prior knowledge", Protocol::Http2Only),
    ] {
        let reader = Reader::store(name, Arc::new(build_s3(&settings, protocol)));
        let mut stats = Vec::new();
        for _ in 0..RUNS {
            stats.push(reader.read().await);
        }
        report(name, &stats);
    }

    println!("\n== through Storage::s3 (HTTP/1, coalesced) ==");
    let reader = Reader::storage("coalesced HTTP/1", storage);
    let mut stats = Vec::new();
    for _ in 0..RUNS {
        stats.push(reader.read().await);
    }
    report(reader.name, &stats);

    println!("\n== readers at once (aggregate throughput) ==");
    let coalesced = reader;
    let raw = Reader::store(
        "raw HTTP/1",
        Arc::new(build_s3(&settings, Protocol::Http1Only)),
    );
    for readers in CONCURRENCY {
        for reader in [&raw, &coalesced] {
            let start = Instant::now();
            let reads = (0..readers).map(|_| reader.read());
            let drained: Vec<Drained> = futures::future::join_all(reads).await;
            let elapsed = start.elapsed();
            let bytes: u64 = drained.iter().map(|d| d.bytes).sum();
            println!(
                "{:>24} x{readers:<3} {:>9.1} MiB/s total, {:?}",
                reader.name,
                throughput(bytes, elapsed),
                elapsed
            );
        }
    }
}

#[derive(Clone, Copy)]
enum Protocol {
    Http1Only,
    Http2Allowed,
    Http2Only,
}

/// The client of `Storage::s3`, with the HTTP protocol under test.
fn build_s3(settings: &S3, protocol: Protocol) -> object_store::aws::AmazonS3 {
    let options = ClientOptions::new()
        .with_connect_timeout(Duration::from_secs(settings.connect_timeout_seconds.0))
        .with_timeout_disabled()
        .with_read_timeout(Duration::from_secs(settings.read_timeout_seconds.0))
        .with_allow_http(settings.allow_http);
    let options = match protocol {
        Protocol::Http1Only => options.with_http1_only(),
        Protocol::Http2Allowed => options.with_allow_http2(),
        Protocol::Http2Only => options.with_http2_only(),
    };
    AmazonS3Builder::new()
        .with_bucket_name(&settings.bucket)
        .with_virtual_hosted_style_request(false)
        .with_access_key_id(settings.access_key.as_deref().expect("access key"))
        .with_secret_access_key(settings.secret_key.as_ref().expect("secret key").expose())
        .with_unsigned_payload(settings.unsigned_payload)
        .with_client_options(options)
        .with_endpoint(settings.endpoint.as_deref().expect("endpoint"))
        .with_region(settings.region.as_deref().expect("region"))
        .build()
        .expect("s3 store")
}

// ---------------------------------------------------------------- measuring

struct Drained {
    bytes: u64,
    chunks: u64,
    smallest: usize,
    largest: usize,
    elapsed: Duration,
    first_chunk: Duration,
}

async fn drain(mut stream: BoxStream<'static, Bytes>, begin: Instant) -> Drained {
    let mut drained = Drained {
        bytes: 0,
        chunks: 0,
        smallest: usize::MAX,
        largest: 0,
        elapsed: Duration::ZERO,
        first_chunk: Duration::ZERO,
    };
    while let Some(chunk) = stream.next().await {
        if drained.chunks == 0 {
            drained.first_chunk = begin.elapsed();
        }
        drained.bytes += chunk.len() as u64;
        drained.chunks += 1;
        drained.smallest = drained.smallest.min(chunk.len());
        drained.largest = drained.largest.max(chunk.len());
    }
    drained.elapsed = begin.elapsed();
    drained
}

fn report(name: &str, stats: &[Drained]) {
    let runs = stats.len() as f64;
    let mibs: f64 = stats
        .iter()
        .map(|d| throughput(d.bytes, d.elapsed))
        .sum::<f64>()
        / runs;
    let chunks = stats.iter().map(|d| d.chunks).sum::<u64>() / stats.len() as u64;
    let smallest = stats.iter().map(|d| d.smallest).min().unwrap_or(0);
    let largest = stats.iter().map(|d| d.largest).max().unwrap_or(0);
    let first: Duration =
        stats.iter().map(|d| d.first_chunk).sum::<Duration>() / stats.len() as u32;
    let bytes = stats.first().map_or(0, |d| d.bytes);
    println!(
        "{name:>24}  {mibs:>9.1} MiB/s  {chunks:>7} chunks  {:>7.1} KiB avg  {:>6.1}..{:<8.1} KiB  first chunk {:>8.2?}  {} MiB",
        (bytes as f64 / chunks as f64) / 1024.0,
        smallest as f64 / 1024.0,
        largest as f64 / 1024.0,
        first,
        bytes / MIB,
    );
}

fn throughput(bytes: u64, elapsed: Duration) -> f64 {
    (bytes as f64 / MIB as f64) / elapsed.as_secs_f64()
}

fn part_size(bytes: usize) -> PartSize {
    PartSize::new(NonZeroUsize::new(bytes).expect("non-zero"))
}

async fn write_object(storage: &Storage, key: &ObjectKey) {
    println!("writing {} MiB...", SIZE / MIB);
    let chunk: Vec<u8> = (0..MIB).map(|i| (i % 251) as u8).collect();
    let mut writer = storage.put(key).await.expect("put");
    for _ in 0..SIZE / MIB {
        writer
            .write(Bytes::from(chunk.clone()))
            .await
            .expect("write");
    }
    writer.complete().await.expect("complete");
}
