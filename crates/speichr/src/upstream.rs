//! The upstream caches: one pooled HTTP client, used for narinfos and NARs (and by the upload
//! filter). Narinfo requests and NAR downloads have a limit each, so that long downloads never
//! keep narinfo lookups waiting.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Url};
use speichr_db::StoreHash;
use speichr_protocol::{NarInfo, PublicKey};
use speichr_settings::{ByteSize, Upstream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::warn;

use crate::Error;
use crate::error::with_causes;

const USER_AGENT: &str = concat!("speichr/", env!("CARGO_PKG_VERSION"));
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Redirects an upstream may send for one request, as long as they stay on its host.
const MAX_REDIRECTS: usize = 5;
/// The longest `upstream.negative_ttl_seconds`: one year.
const NEGATIVE_TTL_MAX_SECONDS: i64 = 365 * 24 * 60 * 60;
/// Room for framing and incompressible data in the bound of a compressed NAR file.
const DEFAULT_COMPRESSED_MARGIN: ByteSize = ByteSize(1024 * 1024);
/// A narinfo is a few hundred bytes; this bounds what a misbehaving upstream makes us read.
const NARINFO_LIMIT: usize = 1024 * 1024;

/// What the upstreams are and how to talk to them.
#[derive(Debug, Clone)]
pub struct UpstreamConfig {
    pub urls: Vec<Url>,
    pub public_keys: Vec<PublicKey>,
    pub connect_timeout: Duration,
    /// The longest wait for an answer or for the next data, not a limit of a whole transfer
    pub read_timeout: Duration,
    /// How long a client of a fetched NAR may take to accept a chunk; below `read_timeout`
    /// (see [`Upstreams::client_stall_timeout`])
    pub client_stall_timeout: Duration,
    /// Bytes on top of `NarSize` plus a quarter in the bound of a compressed NAR file
    pub compressed_margin: ByteSize,
    /// Requests at the same time, for narinfos and for NAR downloads each
    pub max_concurrent_requests: usize,
    pub negative_ttl: chrono::TimeDelta,
}

impl UpstreamConfig {
    /// Parses and checks the settings; the error names the setting and the value that is invalid.
    pub fn from_settings(settings: &Upstream) -> Result<Self, Error> {
        let urls: Vec<Url> = settings
            .urls
            .iter()
            .map(|value| parse_url(value))
            .collect::<Result<_, _>>()?;
        let public_keys: Vec<PublicKey> = settings
            .public_keys
            .iter()
            .map(|value| {
                value.parse().map_err(|source| Error::UpstreamKey {
                    value: value.clone(),
                    source,
                })
            })
            .collect::<Result<_, _>>()?;
        if !urls.is_empty() && public_keys.is_empty() {
            return Err(Error::setting(
                "upstream.public_keys",
                "[]",
                "no narinfo could be verified; set upstream.urls to [] to switch pull-through off",
            ));
        }
        let max_concurrent_requests = at_least_one(
            "upstream.max_concurrent_requests",
            u64::from(settings.max_concurrent_requests.0),
        )?;
        let read_timeout = Duration::from_secs(at_least_one(
            "upstream.read_timeout_seconds",
            settings.read_timeout_seconds.0,
        )?);
        Ok(Self {
            urls,
            public_keys,
            connect_timeout: Duration::from_secs(at_least_one(
                "upstream.connect_timeout_seconds",
                settings.connect_timeout_seconds.0,
            )?),
            read_timeout,
            client_stall_timeout: read_timeout / 2,
            compressed_margin: DEFAULT_COMPRESSED_MARGIN,
            max_concurrent_requests: usize::try_from(max_concurrent_requests).unwrap_or(usize::MAX),
            negative_ttl: negative_ttl(settings.negative_ttl_seconds.0)?,
        })
    }
}

fn at_least_one(key: &'static str, value: u64) -> Result<u64, Error> {
    if value == 0 {
        return Err(Error::setting(key, "0", "it must be at least 1"));
    }
    Ok(value)
}

fn negative_ttl(seconds: u64) -> Result<chrono::TimeDelta, Error> {
    i64::try_from(seconds)
        .ok()
        .filter(|seconds| *seconds <= NEGATIVE_TTL_MAX_SECONDS)
        .map(chrono::TimeDelta::seconds)
        .ok_or_else(|| {
            Error::setting(
                "upstream.negative_ttl_seconds",
                seconds.to_string(),
                format!("it must be at most {NEGATIVE_TTL_MAX_SECONDS} (one year)"),
            )
        })
}

/// An `https` URL, or an `http` URL of the local host (tests, a cache on the same machine). Its
/// path is the base of the cache, so it ends in a slash.
fn parse_url(value: &str) -> Result<Url, Error> {
    let invalid = |reason: &str| Error::UpstreamUrl {
        value: value.to_string(),
        reason: reason.to_string(),
    };
    let mut url = Url::parse(value).map_err(|e| invalid(&e.to_string()))?;
    let allowed = match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => is_loopback(&url),
        _ => false,
    };
    if !allowed {
        return Err(invalid(
            "expected an https URL with a host (http only for the local host)",
        ));
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// A narinfo an upstream served, accepted: it is for the requested path and signed by a
/// trusted key.
#[derive(Debug, Clone)]
pub struct Found {
    /// As the upstream wrote it; its `URL` is relative to the upstream
    pub info: NarInfo,
    /// Where the NAR lies, on the host of the upstream
    pub nar_url: Url,
}

/// What the upstreams know about a path.
#[derive(Debug)]
pub enum Lookup {
    Found(Box<Found>),
    /// Every upstream answered, and none has an acceptable narinfo
    Missing,
}

/// A request to an upstream that failed, or an answer that is neither a narinfo nor `not found`.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error("the request to {url} failed: {}", with_causes(.source))]
    Request { url: Url, source: reqwest::Error },
    #[error("{url} answered {status}")]
    Status { url: Url, status: StatusCode },
    #[error("the narinfo at {url} is larger than {NARINFO_LIMIT} bytes")]
    TooLarge { url: Url },
}

#[derive(Debug)]
struct Inner {
    client: Client,
    urls: Vec<Url>,
    public_keys: Vec<PublicKey>,
    narinfo_permits: Arc<Semaphore>,
    nar_permits: Arc<Semaphore>,
    negative_ttl: chrono::TimeDelta,
    client_stall_timeout: Duration,
    compressed_margin: ByteSize,
}

/// The configured upstream caches. Cloning is cheap; clones share the connections and the limits.
#[derive(Debug, Clone)]
pub struct Upstreams {
    inner: Arc<Inner>,
}

impl Upstreams {
    pub fn new(config: UpstreamConfig) -> Result<Self, Error> {
        // No timeout for a whole request: it would cut a download of a large NAR
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(config.connect_timeout)
            .read_timeout(config.read_timeout)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .redirect(same_host_redirects())
            .build()
            .map_err(Error::UpstreamClient)?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                urls: config.urls,
                public_keys: config.public_keys,
                narinfo_permits: Arc::new(Semaphore::new(config.max_concurrent_requests)),
                nar_permits: Arc::new(Semaphore::new(config.max_concurrent_requests)),
                negative_ttl: config.negative_ttl,
                client_stall_timeout: config.client_stall_timeout,
                compressed_margin: config.compressed_margin,
            }),
        })
    }

    pub fn from_settings(settings: &Upstream) -> Result<Self, Error> {
        Self::new(UpstreamConfig::from_settings(settings)?)
    }

    /// False when no upstream is configured: pull-through is off.
    pub fn enabled(&self) -> bool {
        !self.inner.urls.is_empty()
    }

    /// How long an answer `not found` is remembered.
    pub fn negative_ttl(&self) -> chrono::TimeDelta {
        self.inner.negative_ttl
    }

    /// How long a client of a NAR that is fetched from an upstream may take to accept a chunk
    /// before it is dropped. Half the read timeout from the settings: while the fetch waits for
    /// the client (and while it writes to the storage) it does not read the upstream body, and
    /// that time counts as silence of the upstream for the read timeout. A full read timeout of
    /// waiting would fail the fetch the moment the client is dropped.
    pub fn client_stall_timeout(&self) -> Duration {
        self.inner.client_stall_timeout
    }

    /// Bytes on top of `NarSize` plus a quarter that a compressed NAR file may have.
    pub fn compressed_margin(&self) -> ByteSize {
        self.inner.compressed_margin
    }

    /// Asks the upstreams in order for the narinfo of `hash`. An answer that is not for `hash`,
    /// is not signed by a trusted key or has no `FileHash` and `FileSize` is rejected with a
    /// warning and the next upstream is asked. When no upstream has an acceptable narinfo,
    /// the result is [`Lookup::Missing`] if every upstream answered, and the error of the
    /// first one that failed otherwise: a failure is no proof that the path does not exist.
    pub async fn fetch_narinfo(&self, hash: &StoreHash) -> Result<Lookup, UpstreamError> {
        let mut failure = None;
        for base in &self.inner.urls {
            match self.narinfo_from(base, hash).await {
                Ok(Some(found)) => return Ok(Lookup::Found(Box::new(found))),
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, %hash, "cannot read a narinfo from an upstream");
                    failure.get_or_insert(error);
                }
            }
        }
        failure.map_or(Ok(Lookup::Missing), Err)
    }

    async fn narinfo_from(
        &self,
        base: &Url,
        hash: &StoreHash,
    ) -> Result<Option<Found>, UpstreamError> {
        let url = base
            .join(&format!("{hash}.narinfo"))
            .expect("a base URL with a slash joins a file name");
        let Some(text) = self.read_narinfo(&url).await? else {
            return Ok(None);
        };
        match self.accept(base, hash, &text) {
            Ok((info, nar_url)) => Ok(Some(Found { info, nar_url })),
            Err(reason) => {
                warn!(%url, %hash, %reason, "rejected the narinfo of an upstream");
                Ok(None)
            }
        }
    }

    /// The text of the narinfo, or `None` for `not found`. Nix treats 403 as `not found` too,
    /// because S3 answers it for a missing object.
    async fn read_narinfo(&self, url: &Url) -> Result<Option<String>, UpstreamError> {
        let _permit = permit(&self.inner.narinfo_permits).await;
        let request_failed = |source| UpstreamError::Request {
            url: url.clone(),
            source,
        };
        let mut response = self
            .inner
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(request_failed)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => return Ok(None),
            status => {
                return Err(UpstreamError::Status {
                    url: url.clone(),
                    status,
                });
            }
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_failed)? {
            body.extend_from_slice(&chunk);
            if body.len() > NARINFO_LIMIT {
                return Err(UpstreamError::TooLarge { url: url.clone() });
            }
        }
        Ok(Some(String::from_utf8_lossy(&body).into_owned()))
    }

    /// The narinfo and the URL of its NAR if the narinfo is acceptable, else why not.
    fn accept(&self, base: &Url, hash: &StoreHash, text: &str) -> Result<(NarInfo, Url), String> {
        let info: NarInfo = text.parse().map_err(|e| format!("{e}"))?;
        if StoreHash::from(*info.store_path.hash()) != *hash {
            return Err(format!("it is for the store path {}", info.store_path));
        }
        if !info.verify(&self.inner.public_keys) {
            return Err("no signature of a trusted key".into());
        }
        if info.file_hash.is_none() || info.file_size.is_none() {
            return Err("it has no FileHash and FileSize".into());
        }
        let nar_url = base
            .join(&info.url)
            .map_err(|e| format!("the NAR URL {:?} is invalid: {e}", info.url))?;
        if nar_url.origin() != base.origin() {
            return Err(format!("the NAR URL {nar_url} is on another host"));
        }
        Ok((info, nar_url))
    }

    /// Starts the download of a NAR. The download holds one of the NAR slots until it is
    /// dropped.
    pub async fn fetch_nar(&self, url: &Url) -> Result<NarDownload, UpstreamError> {
        let permit = permit(&self.inner.nar_permits).await;
        let response = self
            .inner
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|source| UpstreamError::Request {
                url: url.clone(),
                source,
            })?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                url: url.clone(),
                status: response.status(),
            });
        }
        Ok(NarDownload {
            url: url.clone(),
            response,
            _permit: permit,
        })
    }
}

/// Follows a redirect only within the origin of the request: the host of a NAR URL was checked
/// against the upstream, a redirect must not leave it.
fn same_host_redirects() -> Policy {
    Policy::custom(|attempt| {
        let same_origin = attempt
            .previous()
            .last()
            .is_some_and(|previous| previous.origin() == attempt.url().origin());
        let url = attempt.url().clone();
        if !same_origin {
            attempt.error(format!(
                "redirect to {url} leaves the origin of the upstream"
            ))
        } else if attempt.previous().len() > MAX_REDIRECTS {
            // The previous URLs include the first request
            attempt.error(format!(
                "more than {MAX_REDIRECTS} redirects, the last to {url}"
            ))
        } else {
            attempt.follow()
        }
    })
}

async fn permit(permits: &Arc<Semaphore>) -> OwnedSemaphorePermit {
    Arc::clone(permits)
        .acquire_owned()
        .await
        .expect("the semaphores of the upstreams are never closed")
}

/// The body of an upstream NAR, read chunk by chunk.
#[derive(Debug)]
pub struct NarDownload {
    url: Url,
    response: Response,
    _permit: OwnedSemaphorePermit,
}

impl NarDownload {
    /// The next chunk, or `None` at the end of the body.
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, UpstreamError> {
        self.response
            .chunk()
            .await
            .map_err(|source| UpstreamError::Request {
                url: self.url.clone(),
                source,
            })
    }
}
