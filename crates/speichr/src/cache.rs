//! `/nix-cache-info`, `/<hash>.narinfo` and `/nar/<hash>.nar<extension>`.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use prometheus_client::metrics::counter::Counter;
use speichr_db::{DeviceName, Origin, StoreHash, StorePathRecord, TokenOwner, TokenScope};
use speichr_protocol::{Compression, NixCacheInfo, StorePathHash};
use speichr_storage::{ByteRange, ObjectKey, StorageError};

use crate::auth::{bearer_value, record_use, scheme_credentials};
use crate::failure::Failure;
use crate::metrics::{NarResult, NarinfoResult};
use crate::nar_fetch::{self, ClientStream, Delivery, Joined, Outcome};
use crate::narinfo::{RecordError, nar_extension, narinfo_from_record};
use crate::pull_through::{Pulled, pull_narinfo};
use crate::server::fallback;
use crate::{AppState, DeviceToken, range};

const NIX_CACHE_INFO: &str = "text/x-nix-cache-info";
const NARINFO: &str = "text/x-nix-narinfo";
const NAR: &str = "application/x-nix-nar";

/// Whether narinfo and NAR answer a request without a token (setting
/// `cache.require_read_token`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnonymousReads {
    Allowed,
    Refused,
}

impl AnonymousReads {
    #[must_use]
    pub const fn from_settings(cache: &speichr_settings::Cache) -> Self {
        if cache.require_read_token {
            Self::Refused
        } else {
            Self::Allowed
        }
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/nix-cache-info", get(nix_cache_info))
        .route("/{file}", any(root_file))
        .route("/nar/{file}", get(nar).head(nar_head))
}

async fn nix_cache_info(State(state): State<AppState>) -> Response {
    let info = NixCacheInfo {
        want_mass_query: true,
        priority: state.priority(),
    };
    text_response(NIX_CACHE_INFO, info.to_string(), false)
}

/// A path of one segment is a narinfo when it ends in `.narinfo` (the router cannot match a
/// suffix), else it belongs to the UI.
async fn root_file(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    let Some(hash) = file.strip_suffix(".narinfo") else {
        return fallback(method, uri).await;
    };
    let head = match method {
        Method::GET => false,
        Method::HEAD => true,
        _ => return fallback(method, uri).await,
    };
    narinfo_answer(&state, &headers, hash, head)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

/// The device that reads with a valid `read` token: `Authorization: Basic` with the token as the
/// password (what Nix sends from a netrc file, the login is ignored) or `Bearer`. No header is an
/// anonymous read (`None`) where anonymous reads are allowed and refused elsewhere; any other
/// `Authorization` that is not a valid read token is refused, so a wrong token is never served
/// as anonymous.
pub(crate) async fn read_access(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<TokenOwner>, Failure> {
    if !headers.contains_key(header::AUTHORIZATION) {
        return match state.anonymous_reads() {
            AnonymousReads::Allowed => Ok(None),
            AnonymousReads::Refused => Err(Failure::Unauthorized),
        };
    }
    let token = presented_token(headers).ok_or(Failure::Unauthorized)?;
    let owner = state
        .token_owner(&token.hash())
        .await?
        .filter(|owner| owner.scope == TokenScope::Read)
        .ok_or(Failure::Unauthorized)?;
    record_use(state, &owner).await;
    Ok(Some(owner))
}

/// The token of the `Authorization` header: the value of `Bearer` or the password of `Basic`.
fn presented_token(headers: &HeaderMap) -> Option<DeviceToken> {
    if let Some(token) = bearer_value(headers) {
        return DeviceToken::parse(token).ok();
    }
    let decoded = STANDARD
        .decode(scheme_credentials(headers, "basic")?)
        .ok()?;
    let (_login, password) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
    DeviceToken::parse(password).ok()
}

async fn narinfo_answer(
    state: &AppState,
    headers: &HeaderMap,
    hash: &str,
    head: bool,
) -> Result<Response, Failure> {
    // Before any lookup, so a refused request starts no pull-through
    let reader = read_access(state, headers).await?;
    let hash = parse_hash(hash)?;
    let (answer, result) = narinfo_lookup(state, &hash, head).await;
    state.metrics().narinfo_request(result);
    if let Some(reader) = &reader {
        state.metrics().device_narinfo_request(&reader.name);
    }
    answer
}

/// The answer for a narinfo request and how to count it.
async fn narinfo_lookup(
    state: &AppState,
    hash: &StoreHash,
    head: bool,
) -> (Result<Response, Failure>, NarinfoResult) {
    let (record, result) = match find_narinfo(state, hash).await {
        Ok((Some(record), result)) => (record, result),
        Ok((None, result)) => return (Err(Failure::NotFound), result),
        Err(failure) => return (Err(failure), NarinfoResult::Error),
    };
    match narinfo_from_record(&record) {
        Ok(info) => {
            if record.origin == Origin::Upstream {
                state.record_access(hash);
            }
            (Ok(text_response(NARINFO, info.to_string(), head)), result)
        }
        Err(error) => (Err(error.into()), NarinfoResult::Error),
    }
}

/// The row of the narinfo, if there is one, with the result that counts the request: the
/// stored row, else the pull-through.
async fn find_narinfo(
    state: &AppState,
    hash: &StoreHash,
) -> Result<(Option<StorePathRecord>, NarinfoResult), Failure> {
    if let Some(record) = state.db().get_path(hash).await? {
        let result = match record.origin {
            Origin::Own => NarinfoResult::Own,
            Origin::Upstream => NarinfoResult::UpstreamCopy,
        };
        return Ok((Some(record), result));
    }
    Ok(match pull_narinfo(state, hash).await? {
        Pulled::Fetched(record) => (Some(*record), NarinfoResult::Fetched),
        Pulled::Missing => (None, NarinfoResult::Miss),
        Pulled::Failed => (None, NarinfoResult::Error),
    })
}

/// A text with its length in the header; no body for `HEAD`.
fn text_response(content_type: &'static str, text: String, head: bool) -> Response {
    let length = text.len();
    let body = if head {
        Body::empty()
    } else {
        Body::from(text)
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, header_value(content_type));
    headers.insert(header::CONTENT_LENGTH, header_value(&length.to_string()));
    response
}

fn header_value(text: &str) -> header::HeaderValue {
    header::HeaderValue::from_str(text)
        .expect("the header values of this module are ASCII without control characters")
}

fn parse_hash(hash: &str) -> Result<StoreHash, Failure> {
    let hash: StorePathHash = hash
        .parse()
        .map_err(|e: speichr_protocol::Error| Failure::BadRequest(e.to_string()))?;
    Ok(StoreHash::from(hash))
}

async fn nar(
    State(state): State<AppState>,
    Path(file): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let reader = read_access(&state, &headers).await?;
    let request = NarRequest {
        range: range::requested(&headers),
        reader: reader.map(|owner| owner.name),
    };
    let file = NarFile::parse(&file)?;
    let answer = serve_nar(&state, &file, &request).await;
    let result = match &answer {
        Ok((_, result)) => Some(*result),
        Err(Failure::NotFound) => Some(NarResult::NotFound),
        Err(Failure::Internal | Failure::BadGateway) => Some(NarResult::Error),
        // The client's mistake, not counted
        Err(_) => None,
    };
    if let Some(result) = result {
        state.metrics().nar_request(result);
        if let Some(reader) = &request.reader {
            state.metrics().device_nar_request(reader);
        }
    }
    answer.map(|(response, _)| response)
}

/// What a NAR request asks for and who asks.
struct NarRequest {
    range: Option<ByteRange>,
    /// The device of a valid read token, `None` for an anonymous read
    reader: Option<DeviceName>,
}

impl NarRequest {
    /// The counters of the bytes sent: the origin's, and the reader's.
    fn counters(&self, state: &AppState, origin: Origin) -> ByteCounters {
        let metrics = state.metrics();
        ByteCounters {
            origin: metrics.nar_served_bytes(origin),
            device: self
                .reader
                .as_ref()
                .map(|device| metrics.device_nar_served_bytes(device)),
        }
    }
}

/// The counters that the bytes of a NAR body go into.
struct ByteCounters {
    origin: Counter,
    device: Option<Counter>,
}

impl ByteCounters {
    fn add(&self, bytes: u64) {
        self.origin.inc_by(bytes);
        if let Some(device) = &self.device {
            device.inc_by(bytes);
        }
    }
}

async fn serve_nar(
    state: &AppState,
    file: &NarFile<'_>,
    request: &NarRequest,
) -> Result<(Response, NarResult), Failure> {
    let (answer, origin) = match nar_location(state, file).await? {
        NarLocation::Stored(key, origin) => (
            (
                stored_nar(state, &key, request, origin).await?,
                NarResult::Stored,
            ),
            origin,
        ),
        NarLocation::Upstream(record) => (
            upstream_nar(state, &record, request).await?,
            Origin::Upstream,
        ),
    };
    // Only upstream copies age by use: the life of an own build is governed by its pushes
    if origin == Origin::Upstream {
        state.record_access(&file.hash);
    }
    Ok(answer)
}

/// Counts the bytes of the body that are sent.
fn counted<E>(
    stream: impl Stream<Item = Result<Bytes, E>>,
    counters: ByteCounters,
) -> impl Stream<Item = Result<Bytes, E>> {
    stream.inspect(move |item| {
        if let Ok(bytes) = item {
            counters.add(bytes.len() as u64);
        }
    })
}

async fn stored_nar(
    state: &AppState,
    key: &ObjectKey,
    request: &NarRequest,
    origin: Origin,
) -> Result<Response, Failure> {
    let range = request.range;
    let object = match state.storage().get(key, range).await {
        Ok(object) => object,
        Err(StorageError::RangeNotSatisfiable { size, .. }) => {
            return Err(Failure::RangeNotSatisfiable(size));
        }
        Err(error) => return Err(missing_object(&error)),
    };
    let length = object.range.end - object.range.start;
    let counters = request.counters(state, origin);
    let mut response = Response::new(Body::from_stream(counted(object.stream, counters)));
    let headers = response.headers_mut();
    set_nar_headers(headers, Some(length));
    if range.is_some() {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            header_value(&format!(
                "bytes {}-{}/{}",
                object.range.start,
                object.range.end - 1,
                object.size
            )),
        );
    }
    Ok(response)
}

/// The NAR of an upstream path that is not stored. The request that finds no running fetch
/// starts it and streams the bytes as they arrive, unless it asks for a range: Nix resumes a
/// download with `Range: bytes=N-` and needs a 206, so that request waits like the others for
/// the fetch and serves the range from the stored object.
async fn upstream_nar(
    state: &AppState,
    record: &StorePathRecord,
    request: &NarRequest,
) -> Result<(Response, NarResult), Failure> {
    let delivery = if request.range.is_some() {
        Delivery::Wait
    } else {
        Delivery::Stream
    };
    let stored = match state.fetches().join_or_start(state, record, delivery)? {
        Joined::Leader(stream) => match streamed_nar(state, stream, request).await? {
            Streamed::Response(response) => return Ok((response, NarResult::Fetched)),
            Streamed::AlreadyStored => true,
        },
        Joined::Follower(follower) => nar_fetch::outcome(follower).await == Outcome::Stored,
    };
    if !stored {
        return Err(Failure::BadGateway);
    }
    let key = state
        .db()
        .get_object(&record.hash)
        .await?
        .and_then(|stored| stored.object_key)
        .ok_or(Failure::BadGateway)?;
    let key = ObjectKey::new(key).map_err(|e| RecordError::new(&record.hash, "object_key", e))?;
    let response = stored_nar(state, &key, request, Origin::Upstream).await?;
    Ok((response, NarResult::Stored))
}

enum Streamed {
    Response(Response),
    /// The fetch found the NAR stored and sent nothing
    AlreadyStored,
}

/// The response of the request that started the fetch. The first message decides: an error
/// before any byte arrived is a 502, an error later aborts the body.
async fn streamed_nar(
    state: &AppState,
    mut stream: ClientStream,
    request: &NarRequest,
) -> Result<Streamed, Failure> {
    let first = match stream.recv().await {
        Some(Ok(first)) => first,
        Some(Err(_)) => return Err(Failure::BadGateway),
        None => return Ok(Streamed::AlreadyStored),
    };
    let counters = request.counters(state, Origin::Upstream);
    let rest = futures::stream::unfold(stream, |mut stream| async move {
        stream.recv().await.map(|item| (item, stream))
    });
    let body = counted(
        futures::stream::once(std::future::ready(Ok(first))).chain(rest),
        counters,
    );
    let mut response = Response::new(Body::from_stream(body));
    // No Content-Length: the FileSize of an upstream narinfo is not signed and may be stale, and
    // hyper aborts a body that is shorter than its declared length
    set_nar_headers(response.headers_mut(), None);
    Ok(Streamed::Response(response))
}

async fn nar_head(
    State(state): State<AppState>,
    Path(file): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let _reader = read_access(&state, &headers).await?;
    let file = NarFile::parse(&file)?;
    let (body, length) = match nar_location(&state, &file).await? {
        NarLocation::Stored(key, _) => {
            let meta = state
                .storage()
                .head(&key)
                .await?
                .ok_or_else(|| missing_object(&StorageError::NotFound { key }))?;
            (Body::empty(), Some(meta.size))
        }
        // HEAD does not start the fetch, and the FileSize of the narinfo may be stale. A body
        // without an exact size keeps axum from adding `Content-Length: 0`.
        NarLocation::Upstream(_) => (
            Body::from_stream(futures::stream::empty::<Result<Bytes, std::io::Error>>()),
            None,
        ),
    };
    let mut response = Response::new(body);
    set_nar_headers(response.headers_mut(), length);
    Ok(response)
}

fn set_nar_headers(headers: &mut HeaderMap, length: Option<u64>) {
    headers.insert(header::CONTENT_TYPE, header_value(NAR));
    if let Some(length) = length {
        headers.insert(header::CONTENT_LENGTH, header_value(&length.to_string()));
    }
    headers.insert(header::ACCEPT_RANGES, header_value("bytes"));
}

/// The row names an object that the storage does not have: the database and the storage
/// disagree. Nix treats the NAR as missing, so does the answer.
fn missing_object(error: &StorageError) -> Failure {
    match error {
        StorageError::NotFound { .. } => {
            tracing::error!(%error, "the database names an object the storage does not have");
            Failure::NotFound
        }
        other => Failure::internal(other),
    }
}

/// Where the NAR of `<hash>.nar<extension>` is.
enum NarLocation {
    Stored(ObjectKey, Origin),
    /// An upstream path whose NAR is not stored yet
    Upstream(Box<StorePathRecord>),
}

/// The name `<hash>.nar<extension>` of a NAR request.
struct NarFile<'a> {
    hash: StoreHash,
    extension: &'a str,
}

impl<'a> NarFile<'a> {
    fn parse(file: &'a str) -> Result<Self, Failure> {
        let (hash, extension) = file.split_once(".nar").ok_or(Failure::NotFound)?;
        Ok(Self {
            hash: parse_hash(hash)?,
            extension,
        })
    }
}

/// The path must be stored with this compression; it then has its object, or is an upstream
/// path that is fetched on the first request.
async fn nar_location(state: &AppState, file: &NarFile<'_>) -> Result<NarLocation, Failure> {
    let hash = &file.hash;
    let stored = state
        .db()
        .get_object(hash)
        .await?
        .ok_or(Failure::NotFound)?;
    let compression: Compression = stored
        .compression
        .parse()
        .map_err(|e| RecordError::new(hash, "compression", e))?;
    if nar_extension(compression) != file.extension {
        return Err(Failure::NotFound);
    }
    if let Some(key) = stored.object_key {
        let key = ObjectKey::new(key).map_err(|e| RecordError::new(hash, "object_key", e))?;
        return Ok(NarLocation::Stored(key, stored.origin));
    }
    let record = state.db().get_path(hash).await?.ok_or(Failure::NotFound)?;
    if record.origin == Origin::Upstream && record.upstream_url.is_some() {
        Ok(NarLocation::Upstream(Box::new(record)))
    } else {
        Err(Failure::NotFound)
    }
}
