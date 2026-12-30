use std::sync::Arc;

use speichr_db::{AdminTokenId, Database};
use speichr_protocol::{Priority, SecretKey};
use speichr_settings::Settings;
use speichr_storage::{Storage, init_storage};

use crate::access::AccessRecorder;
use crate::auth::LastUseWrites;
use crate::budget::BudgetConfig;
use crate::clock::{Clock, SystemClock};
use crate::gc::GcConfig;
use crate::login::{Login, LoginConfig};
use crate::metrics::{Endpoint, Metrics};
use crate::nar_fetch::NarFetches;
use crate::statistics::{Statistics, Totals};
use crate::token_cache::TokenCache;
use crate::upload_config::UploadConfig;
use crate::upstream::Upstreams;
use crate::{AnonymousReads, Error, signing};

/// What the handlers share: storage, database, signing key, upstreams, running fetches, device
/// and admin token last-use writes, the cache of device tokens, access recorder, upload limits,
/// budget, garbage collection settings, the login, metrics, the statistics of earlier runs and
/// clock. Cloning is cheap.
#[derive(Clone)]
pub struct AppState {
    priority: Priority,
    anonymous_reads: AnonymousReads,
    storage: Storage,
    db: Database,
    signing_key: Arc<SecretKey>,
    upstreams: Upstreams,
    upload: UploadConfig,
    fetches: NarFetches,
    clock: Arc<dyn Clock>,
    last_uses: Arc<LastUseWrites>,
    admin_last_uses: Arc<LastUseWrites<AdminTokenId>>,
    token_cache: Arc<TokenCache>,
    access: Arc<AccessRecorder>,
    budget: BudgetConfig,
    gc: GcConfig,
    metrics: Arc<Metrics>,
    statistics: Arc<Statistics>,
    metrics_endpoint: Endpoint,
    login: Arc<Login>,
}

/// The parts of an [`AppState`].
pub struct StateParts {
    pub priority: Priority,
    pub anonymous_reads: AnonymousReads,
    pub storage: Storage,
    pub db: Database,
    pub signing_key: SecretKey,
    pub upstreams: Upstreams,
    pub upload: UploadConfig,
    pub budget: BudgetConfig,
    pub gc: GcConfig,
    pub login: LoginConfig,
    pub metrics_endpoint: Endpoint,
    pub clock: Arc<dyn Clock>,
}

impl AppState {
    /// The state of the parts, with the statistics of earlier runs loaded from the database.
    pub async fn new(parts: StateParts) -> Result<Self, Error> {
        let metrics = Metrics::new();
        let now = parts.clock.now();
        metrics.set_start(
            now,
            parts.budget.upstream_max_bytes,
            parts.budget.own_max_bytes,
        );
        let statistics = Statistics::load(&parts.db, &metrics, now).await?;
        for device in parts.db.list_devices().await? {
            if device.revoked_at.is_none() {
                metrics.create_device_series(&device.name);
            }
        }
        Ok(Self {
            priority: parts.priority,
            anonymous_reads: parts.anonymous_reads,
            storage: parts.storage,
            db: parts.db,
            signing_key: Arc::new(parts.signing_key),
            upstreams: parts.upstreams,
            upload: parts.upload,
            fetches: NarFetches::default(),
            clock: parts.clock,
            last_uses: Arc::default(),
            admin_last_uses: Arc::default(),
            token_cache: Arc::default(),
            access: Arc::default(),
            budget: parts.budget,
            gc: parts.gc,
            metrics: Arc::new(metrics),
            statistics: Arc::new(statistics),
            metrics_endpoint: parts.metrics_endpoint,
            login: Arc::new(Login::new(parts.login)?),
        })
    }

    /// The state the settings describe: the signing key (generated on the first start), the
    /// upstreams, the storage and the migrated database with the statistics of earlier runs,
    /// with the system clock.
    pub async fn from_settings(settings: &Settings) -> Result<Self, Error> {
        // The settings are checked before the key is generated: a start that fails on a setting
        // leaves no key file behind
        let upstreams = Upstreams::from_settings(&settings.upstream)?;
        let upload = UploadConfig::from_settings(&settings.upload)?;
        let budget = BudgetConfig::from_settings(&settings.budget)?;
        let gc = GcConfig::from_settings(&settings.gc)?;
        let login = LoginConfig::from_settings(&settings.auth, settings.local.address)?;
        let storage = init_storage(settings)?;
        let signing_key = signing::load_or_generate(settings)?;
        let db = Database::connect(settings).await?;
        Self::new(StateParts {
            priority: settings.cache.priority,
            anonymous_reads: AnonymousReads::from_settings(&settings.cache),
            storage,
            db,
            signing_key,
            upstreams,
            upload,
            budget,
            gc,
            login,
            metrics_endpoint: Endpoint::from(&settings.metrics),
            clock: Arc::new(SystemClock),
        })
        .await
    }

    pub const fn priority(&self) -> Priority {
        self.priority
    }

    pub const fn anonymous_reads(&self) -> AnonymousReads {
        self.anonymous_reads
    }

    pub const fn storage(&self) -> &Storage {
        &self.storage
    }

    pub const fn db(&self) -> &Database {
        &self.db
    }

    pub fn signing_key(&self) -> &SecretKey {
        &self.signing_key
    }

    pub const fn upstreams(&self) -> &Upstreams {
        &self.upstreams
    }

    pub const fn upload(&self) -> &UploadConfig {
        &self.upload
    }

    pub(crate) const fn fetches(&self) -> &NarFetches {
        &self.fetches
    }

    /// How many requests wait for the running fetch of a NAR, for tests that need every request
    /// to have joined before the upstream answers.
    #[cfg(feature = "test-support")]
    pub fn waiting_for_nar(&self, hash: &speichr_db::StoreHash) -> usize {
        self.fetches.waiting(hash)
    }

    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    pub(crate) fn last_uses(&self) -> &LastUseWrites {
        &self.last_uses
    }

    pub(crate) fn admin_last_uses(&self) -> &LastUseWrites<AdminTokenId> {
        &self.admin_last_uses
    }

    pub(crate) fn token_cache(&self) -> &TokenCache {
        &self.token_cache
    }

    /// Limits the token cache to `limit` entries, for tests of the limit.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_token_cache_limit(mut self, limit: usize) -> Self {
        self.token_cache = Arc::new(TokenCache::with_limit(limit));
        self
    }

    /// How many tokens the cache holds.
    #[cfg(feature = "test-support")]
    pub fn cached_tokens(&self) -> usize {
        self.token_cache.len()
    }

    pub(crate) fn access(&self) -> &AccessRecorder {
        &self.access
    }

    /// Notes that `hash` was served now; [`crate::access::flush`] writes it to the database.
    pub(crate) fn record_access(&self, hash: &speichr_db::StoreHash) {
        self.access.record(hash, self.clock.now());
    }

    pub const fn budget(&self) -> &BudgetConfig {
        &self.budget
    }

    pub const fn gc(&self) -> &GcConfig {
        &self.gc
    }

    pub fn login(&self) -> &Login {
        &self.login
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    pub(crate) fn statistics(&self) -> &Statistics {
        &self.statistics
    }

    /// The totals of all runs of the server, which the UI shows.
    pub fn totals(&self) -> Totals<'_> {
        Totals::new(&self.statistics, &self.metrics)
    }

    pub const fn metrics_endpoint(&self) -> Endpoint {
        self.metrics_endpoint
    }

    /// How many paths have an access that is not written to the database yet.
    #[cfg(feature = "test-support")]
    pub fn pending_accesses(&self) -> usize {
        self.access.len()
    }
}
