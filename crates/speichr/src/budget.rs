//! The size budgets. Each origin has a limit; above `start_percent` of it the check deletes down
//! to `target_percent`.
//!
//! - Upstream copies: the least recently used NAR files go. The narinfo of an evicted copy
//!   stays, so the path is fetched again on its next request.
//! - Own builds go by root, never path by path, so every closure that stays is complete: the
//!   roots whose last push is the oldest are dropped, and the paths that no other root and no
//!   path within the grace keeps are deleted the way the garbage collection deletes them. Roots
//!   pushed and paths created or checked within `gc.grace_hours` are the floor: when the target
//!   cannot be met above it, the check deletes what it may and reports that it is over target.

use std::num::NonZeroUsize;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use speichr_db::{DbError, EvictionCandidate, StoredTotals};
use speichr_settings::Budget;
use tracing::{error, info, warn};

use crate::gc::{self, GcSummary, Mode};
use crate::metrics::{Removed, RunResult};
use crate::object_write::delete_or_keep_pending;
use crate::{AppState, Error, access};

/// The longest interval: one year.
const MAX_INTERVAL_SECONDS: u64 = 365 * 24 * 60 * 60;
/// The longest retention of an unused narinfo: ten years.
const MAX_RETENTION_DAYS: u64 = 3650;
/// Candidates read per query.
const CANDIDATE_BATCH: NonZeroUsize = NonZeroUsize::new(100).expect("100 is not zero");

/// The checked `budget` settings.
#[derive(Debug, Clone)]
pub struct BudgetConfig {
    /// At least 1 and at most `i64::MAX`, the type of the sums of the database
    pub upstream_max_bytes: i64,
    /// At least 1 and at most `i64::MAX`
    pub own_max_bytes: i64,
    /// 1 to 100
    pub start_percent: u8,
    /// 1 to `start_percent`
    pub target_percent: u8,
    pub check_interval: Duration,
    pub access_flush_interval: Duration,
    /// Upstream narinfos without a stored NAR that nobody asked for this long are deleted
    pub narinfo_retention: TimeDelta,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self::from_settings(&Budget::default()).expect("the default budget settings are valid")
    }
}

impl BudgetConfig {
    /// Checks the settings; the error names the setting and the value that is invalid.
    pub fn from_settings(settings: &Budget) -> Result<Self, Error> {
        let upstream_max_bytes =
            max_bytes("budget.upstream_max_bytes", settings.upstream_max_bytes.0)?;
        let own_max_bytes = max_bytes("budget.own_max_bytes", settings.own_max_bytes.0)?;
        let start_percent = settings.start_percent.0;
        if !(1..=100).contains(&start_percent) {
            return Err(Error::setting(
                "budget.start_percent",
                start_percent,
                "it must be between 1 and 100".to_string(),
            ));
        }
        let target_percent = settings.target_percent.0;
        if !(1..=start_percent).contains(&target_percent) {
            return Err(Error::setting(
                "budget.target_percent",
                target_percent,
                format!("it must be between 1 and budget.start_percent ({start_percent})"),
            ));
        }
        let retention_days = settings.narinfo_retention_days.0;
        let narinfo_retention = i64::try_from(retention_days)
            .ok()
            .filter(|days| (1..=MAX_RETENTION_DAYS as i64).contains(days))
            .map(TimeDelta::days)
            .ok_or_else(|| {
                Error::setting(
                    "budget.narinfo_retention_days",
                    retention_days,
                    format!("it must be between 1 and {MAX_RETENTION_DAYS} (ten years)"),
                )
            })?;
        Ok(Self {
            upstream_max_bytes,
            own_max_bytes,
            start_percent,
            target_percent,
            check_interval: interval(
                "budget.check_interval_seconds",
                settings.check_interval_seconds.0,
            )?,
            access_flush_interval: interval(
                "budget.access_flush_seconds",
                settings.access_flush_seconds.0,
            )?,
            narinfo_retention,
        })
    }

    /// The bytes above which the check starts deleting, for a limit of `max_bytes`.
    #[must_use]
    pub fn start_bytes(&self, max_bytes: i64) -> i64 {
        share(max_bytes, self.start_percent)
    }

    /// The bytes down to which the check deletes, for a limit of `max_bytes`.
    #[must_use]
    pub fn target_bytes(&self, max_bytes: i64) -> i64 {
        share(max_bytes, self.target_percent)
    }
}

/// `percent` of `bytes`, rounded down; at most `bytes`, so it fits.
fn share(bytes: i64, percent: u8) -> i64 {
    let share = i128::from(bytes) * i128::from(percent) / 100;
    i64::try_from(share).expect("a share of at most 100 percent fits the i64 it is taken of")
}

fn max_bytes(key: &'static str, bytes: u64) -> Result<i64, Error> {
    i64::try_from(bytes)
        .ok()
        .filter(|bytes| *bytes >= 1)
        .ok_or_else(|| Error::setting(key, bytes, format!("it must be between 1 and {}", i64::MAX)))
}

fn interval(key: &'static str, seconds: u64) -> Result<Duration, Error> {
    if (1..=MAX_INTERVAL_SECONDS).contains(&seconds) {
        return Ok(Duration::from_secs(seconds));
    }
    Err(Error::setting(
        key,
        seconds,
        format!("it must be between 1 and {MAX_INTERVAL_SECONDS} (one year)"),
    ))
}

/// What one run of [`evict_once`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Eviction {
    /// Upstream copies whose object was removed
    pub objects: usize,
    pub bytes: i64,
    /// Upstream narinfos without a NAR that nobody asked for within the retention
    pub narinfos: u64,
    /// Own paths deleted to bring the own builds down to their target
    pub own_paths: usize,
    pub own_bytes: i64,
    /// Whether the own builds stay above their target because only roots and paths within the
    /// grace are left; `None` when they were below the start and the check left them alone
    pub own_over_target: Option<bool>,
}

/// One check: writes the recorded accesses first, so that the order of the eviction and the
/// retention see what was requested a moment ago; then brings the own builds and the upstream
/// copies that passed the start of their limit down to the target, then deletes the narinfos
/// nobody asks for any more. A copy or path that cannot be deleted is logged with its hash and
/// skipped; the next run tries again.
pub async fn evict_once(state: &AppState) -> Result<Eviction, DbError> {
    if let Err(error) = access::flush(state).await {
        warn!(%error, "cannot write the access times before the budget check; it uses the stored ones");
    }
    let metrics = state.metrics();
    let mut eviction = Eviction::default();
    let result = match state.db().stored_totals().await {
        Ok(totals) => {
            let result = evict_and_forget(state, &totals, &mut eviction).await;
            // Also after a failure: what was removed is gone
            metrics.set_stored(&after_eviction(totals, &eviction));
            result
        }
        Err(error) => Err(error),
    };
    metrics.budget_run(
        RunResult::of(&result),
        Removed::new(eviction.objects, eviction.bytes),
        state.clock().now(),
    );
    metrics.budget_own_deleted(Removed::new(eviction.own_paths, eviction.own_bytes));
    if let Some(over_target) = eviction.own_over_target {
        report_own_over_target(state, over_target);
    }
    if eviction.objects > 0 || eviction.narinfos > 0 {
        info!(
            objects = eviction.objects,
            bytes = eviction.bytes,
            narinfos = eviction.narinfos,
            "evicted upstream copies"
        );
    }
    if eviction.own_paths > 0 {
        info!(
            paths = eviction.own_paths,
            bytes = eviction.own_bytes,
            "deleted own builds above their limit"
        );
    }
    result.map(|()| eviction)
}

/// Sets the gauge and warns when the own builds first stay above their target.
fn report_own_over_target(state: &AppState, over_target: bool) {
    let was_over = state.metrics().set_budget_own_over_target(over_target);
    if over_target && !was_over {
        warn!(
            own_max_bytes = state.budget().own_max_bytes,
            "the own builds stay above their target: only roots pushed and paths created within gc.grace_hours are left; raise budget.own_max_bytes"
        );
    }
}

/// The totals read at the start of the check, less what it removed. The forgotten narinfos had
/// no object key, so they are not in the totals.
fn after_eviction(mut totals: StoredTotals, eviction: &Eviction) -> StoredTotals {
    let count = |paths: usize| {
        i64::try_from(paths)
            .expect("the removed paths are at most the stored ones, which an i64 counts")
    };
    totals.bytes.upstream -= eviction.bytes;
    totals.paths.upstream -= count(eviction.objects);
    totals.bytes.own -= eviction.own_bytes;
    totals.paths.own -= count(eviction.own_paths);
    totals
}

/// Brings the own builds and the upstream copies of `totals` down to their targets. A failure
/// of the own builds does not stop the upstream eviction and the retention. When both fail,
/// the error of the own builds is logged here and the upstream one returned, so each error is
/// logged once.
async fn evict_and_forget(
    state: &AppState,
    totals: &StoredTotals,
    eviction: &mut Eviction,
) -> Result<(), DbError> {
    let own = shrink_own_builds(state, totals.bytes.own, eviction).await;
    let upstream = evict_and_forget_upstream(state, totals.bytes.upstream, eviction).await;
    match (own, upstream) {
        (Err(own), Err(upstream)) => {
            error!(error = %own, "cannot bring the own builds down to their target; the next check tries again");
            Err(upstream)
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn evict_and_forget_upstream(
    state: &AppState,
    stored: i64,
    eviction: &mut Eviction,
) -> Result<(), DbError> {
    evict_over_budget(state, stored, eviction).await?;
    let cutoff = state.clock().now() - state.budget().narinfo_retention;
    eviction.narinfos = state
        .db()
        .delete_upstream_paths_unused_since(cutoff)
        .await?;
    Ok(())
}

/// Drops the roots with the oldest last push until what the rest keeps is at most the target,
/// then deletes what they no longer keep.
async fn shrink_own_builds(
    state: &AppState,
    stored: i64,
    eviction: &mut Eviction,
) -> Result<(), DbError> {
    let budget = state.budget();
    if stored <= budget.start_bytes(budget.own_max_bytes) {
        return Ok(());
    }
    let target = budget.target_bytes(budget.own_max_bytes);
    let now = state.clock().now();
    let kept_since = now - state.gc().grace;
    let (live_since, met) = own_cutoff(state, now, kept_since, target).await?;
    let mut deleted = GcSummary {
        mode: Mode::Delete,
        ..GcSummary::default()
    };
    let result = gc::delete_unkept_own_paths(state, live_since, kept_since, &mut deleted).await;
    // Counted also when a later page failed: what went is gone
    eviction.own_paths = deleted.paths;
    eviction.own_bytes = deleted.bytes;
    result?;
    eviction.own_over_target = Some(!met);
    Ok(())
}

/// The earliest time to keep the roots pushed after, so that the own builds fit `target`, and
/// whether they do. The candidates are the start of the retention and the last pushes of the
/// roots outside the grace; the bytes kept only shrink as the time moves later, so a binary
/// search finds it. When no candidate fits, the latest one: everything outside the grace goes.
async fn own_cutoff(
    state: &AppState,
    now: DateTime<Utc>,
    kept_since: DateTime<Utc>,
    target: i64,
) -> Result<(DateTime<Utc>, bool), DbError> {
    let retention_start = now - state.gc().retention;
    let mut candidates = vec![retention_start];
    candidates.extend(
        state
            .db()
            .latest_push_times_until(kept_since)
            .await?
            .into_iter()
            .filter(|pushed| *pushed > retention_start),
    );
    let kept = |live_since| state.db().kept_own_bytes(live_since, kept_since);
    let (mut low, mut high) = (0, candidates.len() - 1);
    // Whether `candidates[high]` is known to fit
    let mut high_fits = false;
    while low < high {
        let middle = low + (high - low) / 2;
        if kept(candidates[middle]).await? <= target {
            high = middle;
            high_fits = true;
        } else {
            low = middle + 1;
        }
    }
    let met = high_fits || kept(candidates[low]).await? <= target;
    Ok((candidates[low], met))
}

/// Evicts the least recently used upstream copies when they passed the start of their limit,
/// until they are at most the target.
async fn evict_over_budget(
    state: &AppState,
    stored: i64,
    eviction: &mut Eviction,
) -> Result<(), DbError> {
    let budget = state.budget();
    if stored <= budget.start_bytes(budget.upstream_max_bytes) {
        return Ok(());
    }
    let mut excess = stored - budget.target_bytes(budget.upstream_max_bytes);
    let mut failed = 0;
    while excess > 0 {
        let candidates = state
            .db()
            .upstream_eviction_candidates(CANDIDATE_BATCH, failed)
            .await?;
        if candidates.is_empty() {
            break;
        }
        for candidate in candidates {
            if excess <= 0 {
                break;
            }
            match evict(state, &candidate).await {
                Ok(()) => {
                    excess -= candidate.file_size;
                    eviction.objects += 1;
                    eviction.bytes += candidate.file_size;
                }
                Err(error) => {
                    error!(hash = %candidate.hash, %error, "cannot evict the upstream copy");
                    failed += 1;
                }
            }
        }
    }
    Ok(())
}

/// Clears the object key in the database first, so that a request in between fetches the path
/// again instead of failing on a missing object, then deletes the object. Only a failure to
/// clear the key fails the eviction: the copy is still stored then.
async fn evict(state: &AppState, candidate: &EvictionCandidate) -> Result<(), DbError> {
    state.db().set_object_key(&candidate.hash, None).await?;
    delete_object(state, candidate).await;
    Ok(())
}

/// Deletes the object of an evicted copy; one that cannot be deleted becomes a pending object.
async fn delete_object(state: &AppState, candidate: &EvictionCandidate) {
    delete_or_keep_pending(
        state.db(),
        state.storage(),
        state.clock().now(),
        &candidate.hash,
        &candidate.object_key,
    )
    .await;
}
