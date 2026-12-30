//! Test support, behind the feature `test-support`: the real router on a real port, with a
//! test signing key and a manual clock, and a helper that seeds own paths.
//!
//! The helpers panic on failure: a test cannot continue without them.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use bytes::Bytes;
use chrono::{DateTime, TimeZone, Utc};
use sha2::{Digest, Sha256};
use speichr_db::Origin;
use speichr_db::{
    DeviceName, LoginIdentity, NewAdminToken, NewDeviceTokens, NewSession, NewToken, SessionHash,
    TokenScope, UserName,
};
use speichr_protocol::nar::Entry;
use speichr_protocol::{
    Compression, FileHash, FileSize, NarHash, NarInfo, NarSize, Nix32, Priority, PublicKey,
    SecretKey, Sha256Hash, StorePath, StorePathHash, StorePathName,
};
use speichr_settings::{Auth, Budget, ByteSize, Hours, Secret};
use speichr_storage::{ObjectKey, PartSize, Storage};
use speichr_test_db::TestDb;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::UploadConfig;
use crate::budget::BudgetConfig;
use crate::gc::GcConfig;
use crate::login::LoginConfig;
use crate::metrics::Endpoint;
use crate::narinfo::{Placement, nar_url, record_from_narinfo};
use crate::state::StateParts;
use crate::upstream::{UpstreamConfig, Upstreams};
use crate::{AdminToken, AnonymousReads, AppState, Clock, DeviceToken, ManualClock, router};

mod fake_oidc;
mod fake_upstream;

pub use fake_oidc::{FakeOidc, OidcUser, ProfileClaims, TokenFault};
pub use fake_upstream::{Corruption, FakeUpstream, NarinfoAnswer, Signer, UpstreamSpec};

/// The secret key of the signing key tests of the protocol crate, `speichr-test-1`.
const TEST_SECRET_KEY: &str = include_str!("../../protocol/tests/data/speichr-test-1.secret");
const ZSTD_LEVEL: i32 = 3;

/// The server of one test. It stops when dropped.
pub struct TestServer {
    address: SocketAddr,
    state: AppState,
    clock: Arc<ManualClock>,
    next_path: AtomicUsize,
    task: JoinHandle<()>,
    _storage_dir: Option<TempDir>,
    /// Always set; taken only by [`TestServer::into_database`]
    db: Option<TestDb>,
}

/// Chooses what [`TestServer`] runs on. The defaults: local disk in a temporary directory,
/// SQLite in a temporary directory, the key `speichr-test-1`, the default priority, metrics on
/// the main port.
pub struct TestServerBuilder {
    storage: Option<Storage>,
    db: Option<TestDb>,
    priority: Option<Priority>,
    anonymous_reads: AnonymousReads,
    upstreams: UpstreamConfig,
    upload: UploadConfig,
    budget: BudgetConfig,
    gc: GcConfig,
    metrics_endpoint: Endpoint,
    auth: Auth,
    clock_at: DateTime<Utc>,
    token_cache_limit: Option<usize>,
}

impl Default for TestServerBuilder {
    fn default() -> Self {
        Self {
            storage: None,
            db: None,
            priority: None,
            anonymous_reads: AnonymousReads::Allowed,
            upstreams: UpstreamConfig::from_settings(&speichr_settings::Upstream {
                urls: Vec::new(),
                public_keys: Vec::new(),
                ..speichr_settings::Upstream::default()
            })
            .expect("the default upstream settings without upstreams are valid"),
            upload: UploadConfig::default(),
            budget: BudgetConfig::default(),
            gc: GcConfig::default(),
            metrics_endpoint: Endpoint::MainPort,
            auth: Auth::default(),
            token_cache_limit: None,
            clock_at: Utc
                .with_ymd_and_hms(2026, 11, 29, 12, 0, 0)
                .single()
                .expect("a valid date"),
        }
    }
}

impl TestServerBuilder {
    /// For example `Storage::in_memory(PartSize::default())` or `Storage::s3(..)`.
    #[must_use]
    pub fn storage(mut self, storage: Storage) -> Self {
        self.storage = Some(storage);
        self
    }

    #[must_use]
    pub fn database(mut self, db: TestDb) -> Self {
        self.db = Some(db);
        self
    }

    #[must_use]
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Whether narinfo and NAR answer without a read token; allowed by default.
    #[must_use]
    pub const fn anonymous_reads(mut self, anonymous_reads: AnonymousReads) -> Self {
        self.anonymous_reads = anonymous_reads;
        self
    }

    /// Pulls through from `upstream` and trusts its key; the upstreams are asked in the order
    /// they were added. Without one, pull-through is off.
    #[must_use]
    pub fn upstream(mut self, upstream: &FakeUpstream) -> Self {
        self.upstreams.urls.push(upstream.url());
        self.upstreams.public_keys.push(upstream.public_key());
        self
    }

    /// The longest an upstream may take to answer or to send the next data. Also sets the client
    /// stall timeout to half of it; call `client_stall_timeout` after it to override that.
    #[must_use]
    pub fn upstream_timeout(mut self, timeout: Duration) -> Self {
        self.upstreams.read_timeout = timeout;
        self.upstreams.client_stall_timeout = timeout / 2;
        self
    }

    /// How long a client of a fetched NAR may take to accept a chunk; keep it well below the
    /// upstream timeout, so a slow test machine does not time out the fetch itself.
    #[must_use]
    pub fn client_stall_timeout(mut self, timeout: Duration) -> Self {
        self.upstreams.client_stall_timeout = timeout;
        self
    }

    /// Bytes on top of `NarSize` plus a quarter that a compressed NAR file may have.
    #[must_use]
    pub const fn compressed_margin(mut self, bytes: ByteSize) -> Self {
        self.upstreams.compressed_margin = bytes;
        self
    }

    /// Requests to the upstreams at the same time, for narinfos and NAR downloads each.
    #[must_use]
    pub const fn max_concurrent_upstream_requests(mut self, limit: usize) -> Self {
        self.upstreams.max_concurrent_requests = limit;
        self
    }

    #[must_use]
    pub const fn negative_ttl(mut self, ttl: chrono::TimeDelta) -> Self {
        self.upstreams.negative_ttl = ttl;
        self
    }

    /// The largest NAR an upload may have, in bytes.
    #[must_use]
    pub const fn max_nar_size(mut self, bytes: u64) -> Self {
        self.upload.max_nar_size = bytes;
        self
    }

    /// The longest an upload may wait for the next data of its body.
    #[must_use]
    pub const fn upload_idle_timeout(mut self, timeout: Duration) -> Self {
        self.upload.idle_timeout = timeout;
        self
    }

    /// The most JSON bytes one path of a request to `uploads/missing` or `pushes` may take.
    #[must_use]
    pub const fn upload_bytes_per_path(mut self, bytes: usize) -> Self {
        self.upload.bytes_per_path = bytes;
        self
    }

    /// The most store paths one request to `uploads/missing` or `pushes` may carry.
    #[must_use]
    pub const fn max_batch_paths(mut self, paths: usize) -> Self {
        self.upload.max_batch_paths = paths;
        self
    }

    /// The size budget of the upstream copies; the background jobs do not run in tests, they
    /// are called through `budget::evict_once` and `access::flush`.
    #[must_use]
    pub fn budget(mut self, budget: &Budget) -> Self {
        self.budget =
            BudgetConfig::from_settings(budget).expect("the test budget settings are valid");
        self
    }

    /// The settings of the garbage collection; a test runs it through `gc::run_once`, the
    /// schedule does not run.
    #[must_use]
    pub fn gc(mut self, gc: GcConfig) -> Self {
        self.gc = gc;
        self
    }

    /// Where `/metrics` is served; the default is the main port. Only the answer of the main
    /// port changes, a separate listener is not started.
    #[must_use]
    pub const fn metrics_endpoint(mut self, endpoint: Endpoint) -> Self {
        self.metrics_endpoint = endpoint;
        self
    }

    /// A configured login whose provider is never contacted (it is discovered at the first
    /// login only), so the sessions of [`TestServer::admin_session`] count without a
    /// [`FakeOidc`].
    #[must_use]
    pub fn login(mut self) -> Self {
        self.auth.enabled = true;
        self.auth.issuer = Some("http://127.0.0.1:9/".to_string());
        self.auth.client_id = Some("speichr-test".to_string());
        self.auth.client_secret = Some(Secret::new("unused"));
        self
    }

    /// Logs in with `provider`; `auth.public_url` is the URL of the test server.
    #[must_use]
    pub fn oidc(mut self, provider: &FakeOidc) -> Self {
        self.auth.enabled = true;
        self.auth.issuer = Some(provider.issuer());
        self.auth.client_id = Some(provider.client_id().to_string());
        self.auth.client_secret = Some(Secret::new(provider.client_secret()));
        self
    }

    /// The names (at the provider) that become admin at their login while there is no admin.
    #[must_use]
    pub fn admins(mut self, names: &[&str]) -> Self {
        self.auth.admins = names.iter().map(|name| (*name).to_string()).collect();
        self
    }

    /// The server as the browser reaches it (default: the URL of the test server). An `https`
    /// URL makes the cookies `Secure`; the server itself still listens on plain HTTP.
    #[must_use]
    pub fn public_url(mut self, url: &str) -> Self {
        self.auth.public_url = Some(url.to_string());
        self
    }

    /// The hours a login lasts.
    #[must_use]
    pub const fn session_hours(mut self, hours: u64) -> Self {
        self.auth.session_hours = Hours(hours);
        self
    }

    /// Every request without a session is this admin.
    #[must_use]
    pub fn dev_user(mut self, name: &str) -> Self {
        self.auth.dev_user = Some(name.to_string());
        self
    }

    /// The time the manual clock starts at; the default is 2026-11-29 12:00 UTC.
    #[must_use]
    pub const fn clock_at(mut self, at: DateTime<Utc>) -> Self {
        self.clock_at = at;
        self
    }

    /// Holds at most `limit` tokens in the cache of valid device tokens.
    #[must_use]
    pub const fn token_cache_limit(mut self, limit: usize) -> Self {
        self.token_cache_limit = Some(limit);
        self
    }

    pub async fn start(self) -> TestServer {
        let (storage, storage_dir) = self.storage.map_or_else(
            || {
                let (storage, dir) = local_storage();
                (storage, Some(dir))
            },
            |storage| (storage, None),
        );
        let db = match self.db {
            Some(db) => db,
            None => TestDb::sqlite().await,
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot listen on a port of 127.0.0.1");
        let address = listener
            .local_addr()
            .expect("a bound listener has an address");
        let mut auth = self.auth;
        if auth.enabled && auth.public_url.is_none() {
            auth.public_url = Some(format!("http://{address}"));
        }
        let login = LoginConfig::from_settings(&auth, address.ip())
            .expect("the test auth settings are valid");
        let upstreams = Upstreams::new(self.upstreams).expect("the test upstreams are valid");
        let clock = Arc::new(ManualClock::new(self.clock_at));
        let state = AppState::new(StateParts {
            priority: self
                .priority
                .unwrap_or(speichr_settings::Cache::default().priority),
            anonymous_reads: self.anonymous_reads,
            storage,
            db: (*db).clone(),
            signing_key: test_signing_key(),
            upstreams,
            upload: self.upload,
            budget: self.budget,
            gc: self.gc,
            login,
            metrics_endpoint: self.metrics_endpoint,
            clock: Arc::clone(&clock) as Arc<dyn Clock>,
        })
        .await
        .expect("cannot build the state of the test server");
        let state = match self.token_cache_limit {
            Some(limit) => state.with_token_cache_limit(limit),
            None => state,
        };
        let app = router(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("the test server stopped with an error");
        });
        TestServer {
            address,
            state,
            clock,
            next_path: AtomicUsize::new(0),
            task,
            _storage_dir: storage_dir,
            db: Some(db),
        }
    }
}

fn local_storage() -> (Storage, TempDir) {
    let dir = tempfile::Builder::new()
        .prefix("speichr-test-storage-")
        .tempdir()
        .expect("cannot create the temporary directory of the test storage");
    let storage = Storage::local(dir.path(), PartSize::default())
        .expect("cannot set up the local test storage");
    (storage, dir)
}

/// The key `speichr-test-1`, whose public key is `crates/protocol/tests/data/speichr-test-1.public`.
pub fn test_signing_key() -> SecretKey {
    TEST_SECRET_KEY
        .parse()
        .expect("the test secret key of the protocol crate is valid")
}

impl TestServer {
    pub fn builder() -> TestServerBuilder {
        TestServerBuilder::default()
    }

    /// A server with the defaults of [`TestServerBuilder`].
    pub async fn start() -> Self {
        Self::builder().start().await
    }

    /// `http://127.0.0.1:<port>`, as a substituter.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The same routes and state without the port, for `tower::ServiceExt::oneshot`.
    pub fn router(&self) -> Router {
        router(self.state.clone())
    }

    pub const fn state(&self) -> &AppState {
        &self.state
    }

    /// Stops the server and hands over its database, to start another server on it as after
    /// a restart.
    pub fn into_database(mut self) -> TestDb {
        self.task.abort();
        self.db
            .take()
            .expect("the database is taken only here, which consumes the server")
    }

    /// Moves the manual clock of the server forward.
    pub fn advance_clock(&self, by: chrono::TimeDelta) {
        self.clock.advance(by);
    }

    /// Adds a device and returns its `write` token.
    pub async fn add_device(&self, name: &str) -> DeviceToken {
        let token = DeviceToken::generate().expect("the system has random bytes");
        let read = DeviceToken::generate().expect("the system has random bytes");
        self.state
            .db()
            .add_device(
                &name.parse().expect("a valid device name"),
                &NewDeviceTokens {
                    read: read.hash(),
                    write: Some(token.hash()),
                },
                self.state.clock().now(),
            )
            .await
            .expect("cannot add the test device");
        token
    }

    /// Revokes the active device `name` and with it its tokens.
    pub async fn revoke_device(&self, name: &str) {
        let name: DeviceName = name.parse().expect("a valid device name");
        let db = self.state.db();
        let device = db
            .list_devices()
            .await
            .expect("cannot list the test devices")
            .into_iter()
            .find(|device| device.name == name && device.revoked_at.is_none())
            .expect("an active device of that name exists");
        db.revoke_device_by_id(device.id, self.state.clock().now())
            .await
            .expect("cannot revoke the test device");
        // As the admin API does
        self.state.token_cache().forget_device(device.id);
    }

    /// Adds a token of the scope to the active device `name` and returns it.
    pub async fn add_token(&self, name: &str, scope: TokenScope) -> DeviceToken {
        let name: DeviceName = name.parse().expect("a valid device name");
        let db = self.state.db();
        let device = db
            .list_devices()
            .await
            .expect("cannot list the test devices")
            .into_iter()
            .find(|device| device.name == name && device.revoked_at.is_none())
            .expect("an active device of that name exists");
        let token = DeviceToken::generate().expect("the system has random bytes");
        db.add_token_to_active_device(&NewToken {
            device: device.id,
            scope,
            label: None,
            token_hash: &token.hash(),
            created_at: self.state.clock().now(),
        })
        .await
        .expect("cannot add the test token");
        token
    }

    /// Creates the user `name` (an admin if `admin`) and a session of them, and returns the
    /// `Cookie` header value of it. The session lasts `auth.session_hours` of the clock now.
    async fn session_cookie(&self, name: &str, admin: bool) -> String {
        let db = self.state.db();
        let now = self.state.clock().now();
        let user_name: UserName = name.parse().expect("a valid user name");
        let user = db
            .login(
                &LoginIdentity {
                    issuer: "test-issuer",
                    subject: name,
                    name: &user_name,
                    display_name: None,
                    email: None,
                    partial: false,
                },
                now,
                1000,
            )
            .await
            .expect("cannot log the test user in");
        if admin {
            db.set_admin(&user.name, true)
                .await
                .expect("cannot make the test user admin");
        }
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).expect("the system has random bytes");
        let id = Nix32::encode(&id);
        db.create_session(&NewSession {
            hash: &SessionHash::of(&id),
            user: user.id,
            created_at: now,
            expires_at: now + self.state.login().session_length(),
            id_token: None,
            admin_token: None,
        })
        .await
        .expect("cannot create the test session");
        format!("{}={id}", self.state.login().session_cookie_name())
    }

    /// Adds the service user `name` (an admin) and returns an admin token of it.
    pub async fn admin_token(&self, name: &str) -> AdminToken {
        let db = self.state.db();
        let now = self.state.clock().now();
        let user = db
            .add_service_user(&name.parse().expect("a valid user name"), now)
            .await
            .expect("cannot add the test service user");
        let token = AdminToken::generate().expect("the system has random bytes");
        db.add_admin_token(&NewAdminToken {
            user: user.id,
            label: None,
            token_hash: &token.hash(),
            created_at: now,
        })
        .await
        .expect("cannot add the test admin token");
        token
    }

    /// An admin named `name` with a session, as the `Cookie` header value of its requests.
    pub async fn admin_session(&self, name: &str) -> String {
        self.session_cookie(name, true).await
    }

    /// A user named `name` without admin rights and with a session, as a `Cookie` header value.
    pub async fn user_session(&self, name: &str) -> String {
        self.session_cookie(name, false).await
    }

    /// The key that signs the seeded narinfos.
    pub fn public_key(&self) -> PublicKey {
        self.state.signing_key().public_key()
    }

    /// Stores a new own path with a small NAR: the NAR as the file (compression `None`) or
    /// compressed with zstd, an object in the storage, and a narinfo row signed with the
    /// test key.
    pub async fn seed_own(&self, seed: Seed) -> SeededPath {
        let path = self.build_own(seed);
        let object_key = self.store_object(&path.file).await;
        let record = record_from_narinfo(
            &path.narinfo,
            Placement {
                origin: Origin::Own,
                object_key: Some(object_key.to_string()),
                upstream_url: None,
                now: self.state.clock().now(),
            },
        )
        .expect("a seeded narinfo fits the database");
        self.state
            .db()
            .insert_path(&record)
            .await
            .expect("cannot insert the seeded path");
        path
    }

    /// A new path that is neither stored nor signed, for the tests of the upload API: its NAR is
    /// the file of the narinfo (compression `None`), with `padding` extra bytes of content.
    pub fn new_path(&self, seed: Seed, padding: usize) -> SeededPath {
        let number = self.next_path.fetch_add(1, Ordering::Relaxed);
        build_path(&format!("speichr-upload-{number}"), seed, padding)
    }

    /// The NAR, the file served for it and the signed narinfo of a new own path, not stored yet.
    fn build_own(&self, seed: Seed) -> SeededPath {
        let number = self.next_path.fetch_add(1, Ordering::Relaxed);
        let mut path = build_path(&format!("speichr-test-{number}"), seed, 0);
        path.narinfo.sign(self.state.signing_key());
        path
    }

    async fn store_object(&self, file: &[u8]) -> ObjectKey {
        let key = ObjectKey::new(format!(
            "objects/{}",
            Nix32::encode(random_hash().as_bytes())
        ))
        .expect("a valid object key");
        let mut writer = self
            .state
            .storage()
            .put(&key)
            .await
            .expect("cannot start writing the seeded object");
        writer
            .write(Bytes::copy_from_slice(file))
            .await
            .expect("cannot write the seeded object");
        writer
            .complete()
            .await
            .expect("cannot complete the seeded object");
        key
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What [`TestServer::seed_own`] stores.
#[derive(Debug, Clone)]
pub struct Seed {
    compression: Compression,
    references: Vec<StorePath>,
    deriver: Option<StorePath>,
}

impl Seed {
    /// `Compression::None` or `Compression::Zstd`.
    pub const fn new(compression: Compression) -> Self {
        Self {
            compression,
            references: Vec::new(),
            deriver: None,
        }
    }

    /// The path refers to `path`, which need not be stored.
    #[must_use]
    pub fn referencing(mut self, path: StorePath) -> Self {
        self.references.push(path);
        self
    }

    #[must_use]
    pub fn deriver(mut self, deriver: StorePath) -> Self {
        self.deriver = Some(deriver);
        self
    }
}

/// A path that [`TestServer::seed_own`] stored, or that [`TestServer::new_path`] built.
#[derive(Debug, Clone)]
pub struct SeededPath {
    pub store_path: StorePath,
    /// The uncompressed NAR
    pub nar: Vec<u8>,
    /// The bytes the server serves at the NAR URL
    pub file: Vec<u8>,
    /// The signed narinfo, with the URL a client sees
    pub narinfo: NarInfo,
}

impl SeededPath {
    /// What an agent sends to `uploads/missing` for this path.
    pub fn path_info(&self) -> speichr_api::PathInfo {
        speichr_api::PathInfo {
            store_path: self.store_path.clone(),
            nar_hash: self.narinfo.nar_hash,
            nar_size: self.narinfo.nar_size,
            references: self.narinfo.references.clone(),
            deriver: self.narinfo.deriver.clone(),
            ca: self.narinfo.ca.clone(),
        }
    }
}

/// A new path with a random hash: its NAR (with `padding` extra bytes of content), the file
/// served for it and its unsigned narinfo.
fn build_path(name: &str, seed: Seed, padding: usize) -> SeededPath {
    let store_path = StorePath::new(
        random_hash(),
        name.parse::<StorePathName>()
            .expect("a valid store path name"),
    );
    let mut contents = format!("contents of the test path {name}\n");
    contents.extend(std::iter::repeat_n('x', padding));
    let nar = Entry::file(contents).to_nar();
    let file = match seed.compression {
        Compression::None => nar.clone(),
        Compression::Zstd => {
            zstd::encode_all(nar.as_slice(), ZSTD_LEVEL).expect("zstd compresses a buffer")
        }
        other => panic!("the seed helper writes only none and zstd, not {other}"),
    };
    let narinfo = NarInfo {
        url: nar_url(store_path.hash(), seed.compression),
        compression: seed.compression,
        file_hash: Some(FileHash::new(sha256(&file))),
        file_size: Some(FileSize::new(file.len() as u64)),
        nar_hash: NarHash::new(sha256(&nar)),
        nar_size: NarSize::new(nar.len() as u64).expect("a NAR is never empty"),
        references: seed.references,
        deriver: seed.deriver,
        signatures: vec![],
        ca: None,
        store_path,
    };
    SeededPath {
        store_path: narinfo.store_path.clone(),
        nar,
        file,
        narinfo,
    }
}

fn random_hash() -> StorePathHash {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).expect("the system has random bytes");
    StorePathHash::from_bytes(bytes)
}

fn sha256(bytes: &[u8]) -> Sha256Hash {
    Sha256Hash::from_bytes(Sha256::digest(bytes).into())
}
