//! The garbage collection of own builds. Own paths that no root pushed within the retention
//! reaches are deleted, row first (a request for the path answers 404 from then on) and
//! object after. Upstream copies are never touched: the size budget owns them, but the walk
//! over the references goes through them, so an own path that only an upstream path refers to
//! stays.
//!
//! What stays: the closure of the roots pushed within the retention and of the own paths
//! created or touched by a missing-paths check within the grace (an upload that is committed
//! but not pushed yet, a path that a check reported as present). Downloads do not extend the
//! life of an own path. The same run removes what unfinished work left
//! behind: pending objects and upload intents older than the grace, upstream misses older than
//! the negative TTL and pushes older than the retention.

use std::fmt::{self, Write as _};
use std::num::NonZeroUsize;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use speichr_db::{Database, DbError, GcPath, PathScan, PendingObject, StoreHash};
use speichr_settings::{Gc, Settings};
use speichr_storage::{ObjectKey, Storage, init_storage};
use tracing::{error, info, warn};

use crate::metrics::{self, Metrics, Removed, RunResult};
use crate::object_write::delete_or_keep_pending;
use crate::upstream::UpstreamConfig;
use crate::{AppState, Clock, Error, SystemClock};

/// The longest retention: ten years.
const MAX_RETENTION_DAYS: u64 = 3650;
/// The longest grace and interval: one year.
const MAX_HOURS: u64 = 365 * 24;
const DEFAULT_PAGE_SIZE: NonZeroUsize = NonZeroUsize::new(500).expect("500 is not zero");

/// The checked `gc` settings.
#[derive(Debug, Clone)]
pub struct GcConfig {
    pub enabled: bool,
    /// Roots pushed within it are live
    pub retention: TimeDelta,
    /// New and just checked own paths and unfinished uploads are left alone this long
    pub grace: TimeDelta,
    pub interval: Duration,
    /// Paths and pending objects read per query
    pub page_size: NonZeroUsize,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self::from_settings(&Gc::default()).expect("the default gc settings are valid")
    }
}

impl GcConfig {
    /// Checks the settings; the error names the setting and the value that is invalid.
    pub fn from_settings(settings: &Gc) -> Result<Self, Error> {
        let retention = bounded(
            "gc.retention_days",
            settings.retention_days.0,
            MAX_RETENTION_DAYS,
        )?;
        let grace = bounded("gc.grace_hours", settings.grace_hours.0, MAX_HOURS)?;
        let interval = bounded("gc.interval_hours", settings.interval_hours.0, MAX_HOURS)?;
        Ok(Self {
            enabled: settings.enabled,
            retention: TimeDelta::days(fits_i64(retention)),
            grace: TimeDelta::hours(fits_i64(grace)),
            interval: Duration::from_secs(interval * 3600),
            page_size: DEFAULT_PAGE_SIZE,
        })
    }
}

/// `value` when it is between 1 and `max`.
fn bounded(key: &'static str, value: u64, max: u64) -> Result<u64, Error> {
    if (1..=max).contains(&value) {
        return Ok(value);
    }
    Err(Error::setting(
        key,
        value,
        format!("it must be between 1 and {max}"),
    ))
}

fn fits_i64(value: u64) -> i64 {
    i64::try_from(value).expect("a checked number of days or hours fits an i64")
}

/// Whether a run deletes or only reports.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Delete,
    DryRun,
}

/// What one run removed, or in dry-run mode would remove.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcSummary {
    pub mode: Mode,
    pub paths: usize,
    /// The bytes of the objects of the paths
    pub bytes: i64,
    pub pending_objects: usize,
    pub intents: u64,
    pub misses: u64,
    pub pushes: u64,
    /// The paths of a dry run; a real run lists none
    pub would_delete: Vec<GcPath>,
}

impl GcSummary {
    pub fn is_empty(&self) -> bool {
        self.paths == 0
            && self.pending_objects == 0
            && self.intents == 0
            && self.misses == 0
            && self.pushes == 0
    }

    /// The text of `speichr gc`: the paths of a dry run, then one line of counts.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for path in &self.would_delete {
            // Writing to a String cannot fail
            let _ = writeln!(
                out,
                "would delete {}-{} ({} bytes)",
                path.hash, path.name, path.file_size
            );
        }
        let _ = writeln!(out, "{self}");
        out
    }
}

impl fmt::Display for GcSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = match self.mode {
            Mode::Delete => "deleted",
            Mode::DryRun => "would delete",
        };
        write!(
            f,
            "{verb} {} own paths ({} bytes), {} pending objects, {} upload intents, {} upstream misses, {} pushes",
            self.paths, self.bytes, self.pending_objects, self.intents, self.misses, self.pushes
        )
    }
}

/// What a collection works on: the database, the storage, the time and the settings. The server
/// takes them from its state, `speichr gc` from the settings.
struct Collector<'a> {
    db: &'a Database,
    storage: &'a Storage,
    clock: &'a dyn Clock,
    config: &'a GcConfig,
    /// Upstream misses older than this are never read again
    negative_ttl: TimeDelta,
    /// Counts the runs that delete; `speichr gc` runs in a process without metrics
    metrics: Option<&'a Metrics>,
}

impl<'a> Collector<'a> {
    /// A collector on the state of the server; `metrics` counts its runs.
    fn from_state(state: &'a AppState, metrics: Option<&'a Metrics>) -> Self {
        Self {
            db: state.db(),
            storage: state.storage(),
            clock: state.clock(),
            config: state.gc(),
            negative_ttl: state.upstreams().negative_ttl(),
            metrics,
        }
    }
}

/// One collection with the state of the server. A run that deletes is counted in the metrics.
pub async fn run_once(state: &AppState, mode: Mode) -> Result<GcSummary, DbError> {
    let summary = Collector::from_state(state, Some(state.metrics()))
        .run(mode)
        .await;
    if mode == Mode::Delete && summary.is_ok() {
        metrics::refresh_stored(state).await;
    }
    summary
}

/// Deletes the own paths that neither the roots pushed after `live_since` nor the own paths
/// created or checked after `kept_since` keep, the way a collection deletes them; for the size
/// budget of the own builds. `summary` counts what went, also when a later page fails.
pub(crate) async fn delete_unkept_own_paths(
    state: &AppState,
    live_since: DateTime<Utc>,
    kept_since: DateTime<Utc>,
    summary: &mut GcSummary,
) -> Result<(), DbError> {
    Collector::from_state(state, None)
        .collect_paths(live_since, kept_since, summary)
        .await
}

/// One collection against the database and storage that the settings name, without a server.
/// It runs also when `gc.enabled` is false: that setting only switches the schedule.
pub async fn run_with_settings(settings: &Settings, mode: Mode) -> Result<GcSummary, Error> {
    let config = GcConfig::from_settings(&settings.gc)?;
    let negative_ttl = UpstreamConfig::from_settings(&settings.upstream)?.negative_ttl;
    let storage = init_storage(settings)?;
    let db = Database::connect(settings).await?;
    Ok(Collector {
        db: &db,
        storage: &storage,
        clock: &SystemClock,
        config: &config,
        negative_ttl,
        metrics: None,
    }
    .run(mode)
    .await?)
}

impl Collector<'_> {
    /// Collects once, or in dry-run mode only counts and lists. A path or object that cannot be
    /// deleted is logged with its hash and left for the next run; a failing query ends the run.
    async fn run(&self, mode: Mode) -> Result<GcSummary, DbError> {
        let mut summary = GcSummary {
            mode,
            ..GcSummary::default()
        };
        let result = self.collect(&mut summary).await;
        if let (Mode::Delete, Some(metrics)) = (mode, self.metrics) {
            metrics.gc_run(
                RunResult::of(&result),
                Removed::new(summary.paths, summary.bytes),
                self.clock.now(),
            );
        }
        if !summary.is_empty() {
            info!(%summary, "garbage collection");
        }
        result.map(|()| summary)
    }

    async fn collect(&self, summary: &mut GcSummary) -> Result<(), DbError> {
        let now = self.clock.now();
        let live_since = now - self.config.retention;
        let grace_since = now - self.config.grace;
        self.collect_paths(live_since, grace_since, summary).await?;
        self.collect_pending_objects(grace_since, summary).await?;
        self.collect_leftovers(now, summary).await
    }

    async fn collect_paths(
        &self,
        live_since: DateTime<Utc>,
        grace_since: DateTime<Utc>,
        summary: &mut GcSummary,
    ) -> Result<(), DbError> {
        let mut after = None;
        loop {
            let scan = PathScan {
                live_since,
                kept_since: grace_since,
                after: after.take(),
                limit: self.config.page_size,
            };
            let batch = self.db.unkept_own_paths(&scan).await?;
            let Some(last) = batch.last() else {
                return Ok(());
            };
            after = Some(last.hash.clone());
            for path in batch {
                self.collect_path(path, summary).await;
            }
        }
    }

    async fn collect_path(&self, path: GcPath, summary: &mut GcSummary) {
        if summary.mode == Mode::DryRun {
            summary.paths += 1;
            summary.bytes += path.file_size;
            summary.would_delete.push(path);
            return;
        }
        match self.db.delete_own_path(&path.hash).await {
            // Another run was faster
            Ok(false) => {}
            Ok(true) => {
                summary.paths += 1;
                summary.bytes += path.file_size;
                self.delete_object(&path).await;
            }
            Err(error) => {
                error!(hash = %path.hash, %error, "cannot delete the path; the next run tries again");
            }
        }
    }

    /// The row is gone, so no request reaches the object any more.
    async fn delete_object(&self, path: &GcPath) {
        let Some(key) = &path.object_key else {
            return;
        };
        delete_or_keep_pending(self.db, self.storage, self.clock.now(), &path.hash, key).await;
    }

    async fn collect_pending_objects(
        &self,
        grace_since: DateTime<Utc>,
        summary: &mut GcSummary,
    ) -> Result<(), DbError> {
        let mut after: Option<String> = None;
        loop {
            let batch = self
                .db
                .pending_objects_page(grace_since, after.as_deref(), self.config.page_size)
                .await?;
            let Some(last) = batch.last() else {
                return Ok(());
            };
            after = Some(last.object_key.clone());
            for pending in batch {
                if summary.mode == Mode::DryRun || self.collect_pending_object(&pending).await {
                    summary.pending_objects += 1;
                }
            }
        }
    }

    /// Deletes the object and forgets the record. An object that a row names, a leftover of a
    /// commit whose cleanup failed, is not deleted: only the record goes. True when the record
    /// is gone.
    async fn collect_pending_object(&self, pending: &PendingObject) -> bool {
        let key = &pending.object_key;
        let hash = &pending.hash;
        match self.db.object_key_in_use(key).await {
            Ok(true) => {
                warn!(%hash, key, "a stored path names the object of a pending record; only the record is removed");
            }
            Ok(false) => {
                if !self.delete_pending_object(hash, key).await {
                    return false;
                }
            }
            Err(error) => {
                error!(%hash, key, %error, "cannot check whether a path names the pending object; the next run tries again");
                return false;
            }
        }
        match self.db.remove_pending_object(key).await {
            Ok(()) => true,
            Err(error) => {
                error!(%hash, key, %error, "cannot remove the pending record; the next run tries again");
                false
            }
        }
    }

    async fn delete_pending_object(&self, hash: &StoreHash, key: &str) -> bool {
        let object = match ObjectKey::new(key.to_owned()) {
            Ok(object) => object,
            Err(error) => {
                error!(%hash, key, %error, "a pending record names an invalid object key; it stays");
                return false;
            }
        };
        match self.storage.delete(&object).await {
            Ok(()) => true,
            Err(error) => {
                error!(%hash, key, %error, "cannot delete the pending object; the next run tries again");
                false
            }
        }
    }

    /// Upload intents older than the grace, misses older than the negative TTL and pushes older
    /// than the retention.
    async fn collect_leftovers(
        &self,
        now: DateTime<Utc>,
        summary: &mut GcSummary,
    ) -> Result<(), DbError> {
        let intents_before = now - self.config.grace;
        let misses_before = now - self.negative_ttl;
        let pushes_before = now - self.config.retention;
        if summary.mode == Mode::DryRun {
            summary.intents = self.db.count_upload_intents_before(intents_before).await?;
            summary.misses = self.db.count_misses_checked_before(misses_before).await?;
            summary.pushes = self.db.count_pushes_at_or_before(pushes_before).await?;
        } else {
            summary.intents = self.db.delete_upload_intents_before(intents_before).await?;
            summary.misses = self.db.delete_misses_checked_before(misses_before).await?;
            summary.pushes = self.db.delete_pushes_at_or_before(pushes_before).await?;
        }
        Ok(())
    }
}
