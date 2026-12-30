//! A fake upstream cache for the tests of pull-through: an HTTP server on a free port that
//! serves narinfos signed with a key of its own, counts the requests per path and can fail,
//! hang or hold a NAR back, so that concurrency is deterministic.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use speichr_protocol::{
    Compression, FileHash, FileSize, NarSize, PublicKey, SecretKey, Sha256Hash, StorePath,
    StorePathHash,
};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{Seed, SeededPath, build_path};

/// Content that makes the NAR long enough to be served in two chunks.
const PADDING: usize = 4096;

/// Who signs the narinfo of a path.
#[derive(Debug, Clone)]
pub enum Signer {
    /// The key of the fake upstream, which the server trusts
    Upstream,
    /// Another key, which the server does not trust
    Key(Box<SecretKey>),
    /// Nobody: the narinfo has no signature
    Nobody,
}

/// What is wrong with the file the fake serves for a path. The narinfo always describes the
/// genuine file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corruption {
    None,
    /// The last byte differs, the length is right
    FlippedByte,
    /// The file ends early
    Truncated,
    /// The file has more bytes than the narinfo says
    Extended,
    /// A zstd file with this many empty blocks in front of its content: it decodes to the
    /// genuine NAR but is longer than the narinfo says
    EmptyZstdBlocks(usize),
}

/// What the fake answers to a narinfo request for a path it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NarinfoAnswer {
    Normal,
    /// 500 for every narinfo
    ServerError,
    /// No answer at all
    Hang,
}

/// A path for [`FakeUpstream::add_path`].
#[derive(Debug, Clone)]
pub struct UpstreamSpec {
    seed: Seed,
    signer: Signer,
    corruption: Corruption,
    padding: usize,
    lists_file_hash: bool,
    stale_file_info: bool,
    nar_url: Option<String>,
    nar_size: Option<u64>,
}

impl UpstreamSpec {
    /// A path signed by the fake upstream, with the file as written by `compression`
    /// (`None` or `Zstd`).
    pub const fn new(compression: Compression) -> Self {
        Self {
            seed: Seed::new(compression),
            signer: Signer::Upstream,
            corruption: Corruption::None,
            padding: PADDING,
            lists_file_hash: true,
            stale_file_info: false,
            nar_url: None,
            nar_size: None,
        }
    }

    #[must_use]
    pub fn signed_by(mut self, signer: Signer) -> Self {
        self.signer = signer;
        self
    }

    #[must_use]
    pub const fn corrupted(mut self, corruption: Corruption) -> Self {
        self.corruption = corruption;
        self
    }

    /// Adds `bytes` of content to the NAR. Only an uncompressed NAR grows with it.
    #[must_use]
    pub const fn padded(mut self, bytes: usize) -> Self {
        self.padding = bytes;
        self
    }

    /// The narinfo has neither `FileHash` nor `FileSize`.
    #[must_use]
    pub const fn without_file_hash(mut self) -> Self {
        self.lists_file_hash = false;
        self
    }

    /// The narinfo has a `FileHash` and `FileSize` of another file, as cache.nixos.org has for a
    /// recompressed NAR. The file served is the genuine one, so its NAR matches `NarHash`.
    #[must_use]
    pub const fn with_stale_file_info(mut self) -> Self {
        self.stale_file_info = true;
        self
    }

    /// The narinfo says `NarSize` is `bytes` (signed, so the server accepts it), whatever the NAR is.
    #[must_use]
    pub const fn with_nar_size(mut self, bytes: u64) -> Self {
        self.nar_size = Some(bytes);
        self
    }

    /// The `URL` of the narinfo; the fake still serves the NAR at its usual path.
    #[must_use]
    pub fn with_nar_url(mut self, url: impl Into<String>) -> Self {
        self.nar_url = Some(url.into());
        self
    }
}

#[derive(Debug)]
struct Shared {
    /// Request path (`/<hash>.narinfo`) to the narinfo text
    narinfos: Mutex<HashMap<String, String>>,
    /// Request path (`/nar/<hash>.nar<ext>`) to the chunks of the file
    nars: Mutex<HashMap<String, Vec<Bytes>>>,
    answer: Mutex<NarinfoAnswer>,
    nars_fail: Mutex<bool>,
    /// Request path to the location it redirects to
    redirects: Mutex<HashMap<String, String>>,
    /// Request path to the number of redirects before it is served
    chains: Mutex<HashMap<String, usize>>,
    requests: Mutex<HashMap<String, usize>>,
    /// Open: NARs are served at once; closed: a NAR response stops after its first chunk
    gate: watch::Sender<bool>,
    nar_requests: watch::Sender<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The guarded values are plain data, valid even if a holder panicked
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The fake upstream of one test. It stops when dropped.
pub struct FakeUpstream {
    address: SocketAddr,
    key: SecretKey,
    shared: Arc<Shared>,
    next_path: AtomicUsize,
    task: JoinHandle<()>,
}

impl FakeUpstream {
    pub async fn start() -> Self {
        let shared = Arc::new(Shared {
            narinfos: Mutex::default(),
            nars: Mutex::default(),
            answer: Mutex::new(NarinfoAnswer::Normal),
            nars_fail: Mutex::new(false),
            redirects: Mutex::default(),
            chains: Mutex::default(),
            requests: Mutex::default(),
            gate: watch::channel(true).0,
            nar_requests: watch::channel(0).0,
        });
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot listen on a port of 127.0.0.1");
        let address = listener
            .local_addr()
            .expect("a bound listener has an address");
        let app = Router::new()
            .fallback(serve)
            .with_state(Arc::clone(&shared));
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("the fake upstream stopped with an error");
        });
        Self {
            address,
            key: SecretKey::generate("fake-upstream-1").expect("a valid key name"),
            shared,
            next_path: AtomicUsize::new(0),
            task,
        }
    }

    /// `http://127.0.0.1:<port>`
    pub fn url(&self) -> reqwest::Url {
        format!("http://{}", self.address)
            .parse()
            .expect("an address is a URL")
    }

    /// The key whose signatures the fake upstream puts on its narinfos.
    pub fn public_key(&self) -> PublicKey {
        self.key.public_key()
    }

    /// Serves a new path, with a NAR of two chunks, under the narinfo and NAR URLs of its hash.
    pub fn add_path(&self, spec: UpstreamSpec) -> SeededPath {
        let number = self.next_path.fetch_add(1, Ordering::Relaxed);
        let mut path = build_path(&format!("fake-upstream-{number}"), spec.seed, spec.padding);
        let nar_path = format!("/{}", path.narinfo.url);
        if !spec.lists_file_hash {
            path.narinfo.file_hash = None;
            path.narinfo.file_size = None;
        }
        if spec.stale_file_info {
            let stale_size = corrupt(&path.file, spec.corruption).len() as u64 + 7000;
            path.narinfo.file_size = Some(FileSize::new(stale_size));
            path.narinfo.file_hash = Some(FileHash::new(Sha256Hash::from_bytes([7; 32])));
        }
        if let Some(size) = spec.nar_size {
            path.narinfo.nar_size = NarSize::new(size).expect("a NAR is never empty");
        }
        if let Some(url) = spec.nar_url {
            path.narinfo.url = url;
        }
        self.publish(&mut path, spec.signer, spec.corruption, nar_path);
        path
    }

    /// Serves the store path of `path`, which another upstream serves too, with its own
    /// signature as `signer` says.
    pub fn add_copy(&self, path: &SeededPath, signer: Signer) {
        let mut copy = path.clone();
        copy.narinfo.signatures.clear();
        let nar_path = format!("/{}", copy.narinfo.url);
        self.publish(&mut copy, signer, Corruption::None, nar_path);
    }

    fn publish(
        &self,
        path: &mut SeededPath,
        signer: Signer,
        corruption: Corruption,
        nar_path: String,
    ) {
        match signer {
            Signer::Upstream => path.narinfo.sign(&self.key),
            Signer::Key(key) => path.narinfo.sign(&key),
            Signer::Nobody => {}
        }
        self.serve_narinfo_under(path.store_path.hash(), path);
        let file = corrupt(&path.file, corruption);
        lock(&self.shared.nars).insert(nar_path, chunks(&file));
    }

    /// Answers the narinfo request for `hash` with the narinfo of `path`, which is for another
    /// store path.
    pub fn serve_narinfo_under(&self, hash: &StorePathHash, path: &SeededPath) {
        lock(&self.shared.narinfos).insert(format!("/{hash}.narinfo"), path.narinfo.to_string());
    }

    pub fn answer_narinfos(&self, answer: NarinfoAnswer) {
        *lock(&self.shared.answer) = answer;
    }

    /// Redirects a request for the NAR of `path` `hops` times, each time to the same path, before
    /// it is served.
    pub fn redirect_nar_times(&self, path: &SeededPath, hops: usize) {
        lock(&self.shared.chains).insert(format!("/{}", path.narinfo.url), hops);
    }

    /// Answers a request for the NAR of `path` (without a query) with a redirect to `location`.
    pub fn redirect_nar(&self, path: &SeededPath, location: impl Into<String>) {
        lock(&self.shared.redirects).insert(format!("/{}", path.narinfo.url), location.into());
    }

    /// Makes every NAR request fail with 500.
    pub fn fail_nars(&self) {
        *lock(&self.shared.nars_fail) = true;
    }

    /// Makes a NAR response stop after its first chunk until [`FakeUpstream::release_nars`].
    pub fn hold_nars(&self) {
        self.shared.gate.send_replace(false);
    }

    pub fn release_nars(&self) {
        self.shared.gate.send_replace(true);
    }

    /// The number of requests for the path of the URL, for example `/nar/<hash>.nar.zst`.
    pub fn requests(&self, request_path: &str) -> usize {
        lock(&self.shared.requests)
            .get(request_path)
            .copied()
            .unwrap_or(0)
    }

    /// The number of narinfo requests for the store path.
    pub fn narinfo_requests(&self, path: &StorePath) -> usize {
        self.requests(&format!("/{}.narinfo", path.hash()))
    }

    /// The number of NAR requests for the store path.
    pub fn nar_requests(&self, path: &SeededPath) -> usize {
        self.requests(&format!("/{}", path.narinfo.url))
    }

    /// Returns when the fake has received `count` NAR requests.
    pub async fn wait_for_nar_requests(&self, count: usize) {
        self.shared
            .nar_requests
            .subscribe()
            .wait_for(|received| *received >= count)
            .await
            .expect("the fake upstream is running");
    }
}

impl Drop for FakeUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn corrupt(file: &[u8], corruption: Corruption) -> Vec<u8> {
    let mut file = file.to_vec();
    match corruption {
        Corruption::None => {}
        Corruption::FlippedByte => {
            let last = file.last_mut().expect("a file is not empty");
            *last ^= 0xff;
        }
        Corruption::Truncated => file.truncate(file.len() - 10),
        Corruption::Extended => file.extend_from_slice(&[0; 10]),
        Corruption::EmptyZstdBlocks(count) => {
            let start = zstd_frame_header_len(&file);
            // A block header of 3 bytes: not the last block, raw, size 0
            file.splice(start..start, std::iter::repeat_n(0u8, 3 * count));
        }
    }
    file
}

/// The length of the header of the first zstd frame, magic number included.
fn zstd_frame_header_len(frame: &[u8]) -> usize {
    let descriptor = frame[4];
    let single_segment = descriptor & 0b0010_0000 != 0;
    let content_size = match descriptor >> 6 {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let dictionary_id = [0, 1, 2, 4][usize::from(descriptor & 0b11)];
    5 + usize::from(!single_segment) + dictionary_id + content_size
}

fn chunks(file: &[u8]) -> Vec<Bytes> {
    let (first, second) = file.split_at(file.len() / 2);
    vec![
        Bytes::copy_from_slice(first),
        Bytes::copy_from_slice(second),
    ]
}

async fn serve(State(shared): State<Arc<Shared>>, uri: Uri) -> Response {
    let path = uri.path().to_string();
    *lock(&shared.requests).entry(path.clone()).or_default() += 1;
    let hops = lock(&shared.chains).get(&path).copied();
    if let Some(hops) = hops {
        let hop: usize = uri
            .query()
            .and_then(|query| query.strip_prefix("hop="))
            .and_then(|hop| hop.parse().ok())
            .unwrap_or(0);
        if hop < hops {
            let location = format!("{path}?hop={}", hop + 1);
            return (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, location)],
            )
                .into_response();
        }
    }
    let redirect = lock(&shared.redirects).get(&path).cloned();
    if let Some(location) = redirect.filter(|_| uri.query().is_none()) {
        shared.nar_requests.send_modify(|received| *received += 1);
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, location)],
        )
            .into_response();
    }
    if path.ends_with(".narinfo") {
        return narinfo(&shared, &path).await;
    }
    nar(&shared, &path)
}

async fn narinfo(shared: &Shared, path: &str) -> Response {
    let answer = *lock(&shared.answer);
    match answer {
        NarinfoAnswer::Normal => {}
        NarinfoAnswer::ServerError => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        NarinfoAnswer::Hang => std::future::pending().await,
    }
    lock(&shared.narinfos).get(path).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |text| text.clone().into_response(),
    )
}

fn nar(shared: &Shared, path: &str) -> Response {
    shared.nar_requests.send_modify(|received| *received += 1);
    if *lock(&shared.nars_fail) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let Some(chunks) = lock(&shared.nars).get(path).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let length: usize = chunks.iter().map(Bytes::len).sum();
    let gate = shared.gate.subscribe();
    // The second chunk waits for the gate
    let body = futures::stream::unfold((0, chunks, gate), |(index, chunks, mut gate)| async move {
        if index == 1 {
            gate.wait_for(|open| *open)
                .await
                .expect("the fake upstream is running");
        }
        let chunk = chunks.get(index)?.clone();
        Some((Ok::<_, Infallible>(chunk), (index + 1, chunks, gate)))
    });
    let mut response = Response::new(Body::from_stream(body));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.into());
    response
}
