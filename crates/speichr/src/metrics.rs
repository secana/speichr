//! The counters and gauges of the server and their text exposition for Prometheus.
//!
//! One [`Metrics`] lives in the [`AppState`]. It counts always; the setting `metrics.enabled`
//! only decides whether `/metrics` is served, and `metrics.address` whether the main port
//! serves it. The code that does the work calls the methods here, so the same values feed
//! the UI API. Labels have bounded values: the results are enums, the device names come from
//! the device table.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::Registry;
use speichr_db::{DeviceName, Origin, StoredTotals};
use tracing::{error, warn};

use crate::cache::read_access;
use crate::{AnonymousReads, AppState};

const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
/// 10 ms doubling to about 87 minutes: lookups and long downloads both fit.
const DURATION_BUCKETS: (f64, f64, u16) = (0.01, 2.0, 20);

/// Where `/metrics` is served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Endpoint {
    /// `metrics.enabled = false`: the path answers 404
    #[default]
    Off,
    /// On the main port
    MainPort,
    /// On a listener of its own; the main port answers 404
    Separate(SocketAddr),
}

impl From<&speichr_settings::Metrics> for Endpoint {
    fn from(settings: &speichr_settings::Metrics) -> Self {
        match (settings.enabled, settings.address) {
            (false, _) => Self::Off,
            (true, None) => Self::MainPort,
            (true, Some(address)) => Self::Separate(address),
        }
    }
}

/// An enum of the values of a label. With `stored`, also `ALL` and `parse`, which the statistics
/// use to write and read the totals of the UI.
macro_rules! label_values {
    (stored $(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal,)+ }) => {
        label_values! { $(#[$meta])* $name { $($variant => $text,)+ } }

        impl $name {
            pub(crate) const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The value of the label `text`, `None` for an unknown one.
            pub(crate) fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == text)
            }
        }
    };
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)+
        }

        impl $name {
            pub(crate) const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }
    };
}

label_values! {
    stored
    /// How a narinfo request ended.
    NarinfoResult {
        Own => "own",
        UpstreamCopy => "upstream_copy",
        Fetched => "fetched",
        Miss => "miss",
        Error => "error",
    }
}

label_values! {
    stored
    /// How a NAR request ended.
    NarResult {
        Stored => "stored",
        Fetched => "fetched",
        NotFound => "not_found",
        Error => "error",
    }
}

label_values! {
    /// How the upstreams answered a narinfo lookup.
    NarinfoLookup {
        Found => "found",
        Missing => "missing",
        Error => "error",
    }
}

label_values! {
    /// How the fetch of a NAR from an upstream ended.
    NarFetch {
        Ok => "ok",
        Error => "error",
    }
}

label_values! {
    stored
    /// How an upload of a NAR ended.
    UploadResult {
        Stored => "stored",
        AlreadyStored => "already_stored",
        Refused => "refused",
        Failed => "failed",
    }
}

label_values! {
    stored
    /// How a push ended.
    PushResult {
        Accepted => "accepted",
        Refused => "refused",
        Failed => "failed",
    }
}

label_values! {
    /// How a run of a background job ended.
    RunResult {
        Ok => "ok",
        Error => "error",
    }
}

/// What a run of the garbage collection or the budget removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub paths: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ResultLabel {
    result: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct OriginLabel {
    origin: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct UpstreamLabel {
    kind: &'static str,
    result: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabel {
    kind: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct DeviceLabel {
    device: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct DeviceResultLabel {
    device: String,
    result: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct VersionLabel {
    version: &'static str,
}

const fn origin_label(origin: Origin) -> OriginLabel {
    OriginLabel {
        origin: origin.as_str(),
    }
}

fn device_label(device: &DeviceName) -> DeviceLabel {
    DeviceLabel {
        device: device.to_string(),
    }
}

fn device_result_label(device: &DeviceName, result: &'static str) -> DeviceResultLabel {
    DeviceResultLabel {
        device: device.to_string(),
        result,
    }
}

/// The value of a counter, 0 for a series that does not exist yet; reading creates none.
fn count<S>(family: &Family<S, Counter>, label: &S) -> u64
where
    S: Clone + std::hash::Hash + Eq,
{
    family.get(label).map_or(0, |counter| counter.get())
}

const fn result_label(result: &'static str) -> ResultLabel {
    ResultLabel { result }
}

fn new_histogram() -> Histogram {
    let (start, factor, length) = DURATION_BUCKETS;
    Histogram::new(exponential_buckets(start, factor, length))
}

type DurationFamily = Family<KindLabel, Histogram, fn() -> Histogram>;

/// The metrics of one server.
pub struct Metrics {
    registry: Registry,
    narinfo_requests: Family<ResultLabel, Counter>,
    nar_requests: Family<ResultLabel, Counter>,
    nar_served_bytes: Family<OriginLabel, Counter>,
    upstream_requests: Family<UpstreamLabel, Counter>,
    upstream_duration: DurationFamily,
    uploads: Family<DeviceResultLabel, Counter>,
    upload_nar_bytes: Family<DeviceLabel, Counter>,
    pushes: Family<DeviceResultLabel, Counter>,
    device_narinfo_requests: Family<DeviceLabel, Counter>,
    device_nar_requests: Family<DeviceLabel, Counter>,
    device_nar_served_bytes: Family<DeviceLabel, Counter>,
    stored_bytes: Family<OriginLabel, Gauge>,
    stored_paths: Family<OriginLabel, Gauge>,
    start_time: Gauge,
    budget_limit: Gauge,
    own_budget: OwnBudgetCounters,
    gc: JobCounters,
    budget: JobCounters,
}

/// What the budget check counts of the own builds.
#[derive(Default)]
struct OwnBudgetCounters {
    limit: Gauge,
    removed_paths: Counter,
    removed_bytes: Counter,
    over_target: Gauge,
}

/// What a job that runs every period counts.
#[derive(Default)]
struct JobCounters {
    runs: Family<ResultLabel, Counter>,
    removed_paths: Counter,
    removed_bytes: Counter,
    last_success: Gauge,
}

impl JobCounters {
    /// Counts a run: the result, what it removed (also when it failed half way) and the time
    /// of the last run that did not fail.
    fn record(&self, result: RunResult, removed: Removed, at: DateTime<Utc>) {
        self.runs
            .get_or_create(&ResultLabel {
                result: result.as_str(),
            })
            .inc();
        self.removed_paths.inc_by(removed.paths);
        self.removed_bytes.inc_by(removed.bytes);
        if result == RunResult::Ok {
            self.last_success.set(at.timestamp());
        }
    }

    /// Sets the time of the last run that did not fail, as an earlier run of the server stored
    /// it; a later run of this one replaces it.
    fn restore_last_success(&self, at: DateTime<Utc>) {
        self.last_success.set(at.timestamp());
    }

    /// The time of the last run that did not fail; 0 before the first one.
    fn last_success(&self) -> Option<DateTime<Utc>> {
        match self.last_success.get() {
            0 => None,
            seconds => DateTime::from_timestamp(seconds, 0),
        }
    }
}

impl RunResult {
    /// `Ok` for a run that did not fail.
    pub const fn of<T, E>(result: &Result<T, E>) -> Self {
        if result.is_ok() {
            Self::Ok
        } else {
            Self::Error
        }
    }
}

impl Removed {
    /// What a run removed, from the counts it keeps. A negative byte count cannot come from
    /// stored rows (`insert_path` refuses a negative size); it is logged and counted as 0.
    pub fn new(paths: usize, bytes: i64) -> Self {
        let bytes = u64::try_from(bytes).unwrap_or_else(|_| {
            warn!(
                bytes,
                "a run removed a negative number of bytes; counted as 0"
            );
            0
        });
        Self {
            paths: paths as u64,
            bytes,
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        let mut metrics = Self {
            registry: Registry::with_prefix("speichr"),
            narinfo_requests: Family::default(),
            nar_requests: Family::default(),
            nar_served_bytes: Family::default(),
            upstream_requests: Family::default(),
            upstream_duration: Family::new_with_constructor(new_histogram as fn() -> Histogram),
            uploads: Family::default(),
            upload_nar_bytes: Family::default(),
            pushes: Family::default(),
            device_narinfo_requests: Family::default(),
            device_nar_requests: Family::default(),
            device_nar_served_bytes: Family::default(),
            stored_bytes: Family::default(),
            stored_paths: Family::default(),
            start_time: Gauge::default(),
            budget_limit: Gauge::default(),
            own_budget: OwnBudgetCounters::default(),
            gc: JobCounters::default(),
            budget: JobCounters::default(),
        };
        metrics.register();
        metrics.create_fixed_series();
        metrics
    }

    /// Creates every series whose labels are known up front, so that `increase()` and `rate()`
    /// see the first event. The series of a device are created by [`Self::create_device_series`].
    fn create_fixed_series(&self) {
        for result in NarinfoResult::ALL.iter().copied() {
            let _ = self
                .narinfo_requests
                .get_or_create(&result_label(result.as_str()));
        }
        for result in NarResult::ALL.iter().copied() {
            let _ = self
                .nar_requests
                .get_or_create(&result_label(result.as_str()));
        }
        for origin in Origin::ALL {
            let _ = self.nar_served_bytes.get_or_create(&origin_label(origin));
            let _ = self.stored_bytes.get_or_create(&origin_label(origin));
            let _ = self.stored_paths.get_or_create(&origin_label(origin));
        }
        for (kind, results) in [
            (
                "narinfo",
                [
                    NarinfoLookup::Found.as_str(),
                    NarinfoLookup::Missing.as_str(),
                    NarinfoLookup::Error.as_str(),
                ]
                .as_slice(),
            ),
            (
                "nar",
                [NarFetch::Ok.as_str(), NarFetch::Error.as_str()].as_slice(),
            ),
        ] {
            for result in results {
                let _ = self
                    .upstream_requests
                    .get_or_create(&UpstreamLabel { kind, result });
            }
            let _ = self.upstream_duration.get_or_create(&KindLabel { kind });
        }
        for jobs in [&self.gc, &self.budget] {
            for result in [RunResult::Ok, RunResult::Error] {
                let _ = jobs.runs.get_or_create(&result_label(result.as_str()));
            }
        }
    }

    fn register(&mut self) {
        let registry = &mut self.registry;
        registry.register(
            "build",
            "The version of the running server",
            Info::new(VersionLabel {
                version: env!("CARGO_PKG_VERSION"),
            }),
        );
        registry.register(
            "start_time_seconds",
            "Unix time the server started",
            self.start_time.clone(),
        );
        registry.register(
            "budget_upstream_max_bytes",
            "The configured size budget of the upstream copies in bytes (budget.upstream_max_bytes)",
            self.budget_limit.clone(),
        );
        registry.register(
            "narinfo_requests",
            "Narinfo requests by result (own, upstream_copy, fetched, miss, error)",
            self.narinfo_requests.clone(),
        );
        registry.register(
            "nar_requests",
            "NAR requests by result (stored, fetched, not_found, error)",
            self.nar_requests.clone(),
        );
        registry.register(
            "nar_served_bytes",
            "Bytes of NAR bodies sent, by origin of the path",
            self.nar_served_bytes.clone(),
        );
        registry.register(
            "upstream_requests",
            "Requests to the upstream caches by kind (narinfo, nar) and result",
            self.upstream_requests.clone(),
        );
        registry.register(
            "upstream_request_duration_seconds",
            "Time of a narinfo lookup across the upstreams, or of a NAR fetch until it is committed or failed",
            self.upstream_duration.clone(),
        );
        registry.register(
            "uploads",
            "Uploads of NARs by device and result (stored, already_stored, refused, failed)",
            self.uploads.clone(),
        );
        registry.register(
            "upload_nar_bytes",
            "Uncompressed NAR bytes of stored uploads, by device",
            self.upload_nar_bytes.clone(),
        );
        registry.register(
            "pushes",
            "Pushes by device and result (accepted, refused, failed)",
            self.pushes.clone(),
        );
        registry.register(
            "device_narinfo_requests",
            "Narinfo requests that came with the read token of a device, by device",
            self.device_narinfo_requests.clone(),
        );
        registry.register(
            "device_nar_requests",
            "NAR requests that came with the read token of a device, by device",
            self.device_nar_requests.clone(),
        );
        registry.register(
            "device_nar_served_bytes",
            "Bytes of NAR bodies sent to requests with the read token of a device, by device",
            self.device_nar_served_bytes.clone(),
        );
        registry.register(
            "stored_bytes",
            "Bytes of the stored NAR files by origin, as of the last budget or garbage collection run",
            self.stored_bytes.clone(),
        );
        registry.register(
            "stored_paths",
            "Stored paths with a NAR file by origin, as of the last budget or garbage collection run",
            self.stored_paths.clone(),
        );
        registry.register(
            "gc_runs",
            "Garbage collection runs by result",
            self.gc.runs.clone(),
        );
        registry.register(
            "gc_deleted_paths",
            "Own paths deleted by the garbage collection",
            self.gc.removed_paths.clone(),
        );
        registry.register(
            "gc_freed_bytes",
            "NAR file bytes of the paths deleted by the garbage collection",
            self.gc.removed_bytes.clone(),
        );
        registry.register(
            "gc_last_success_timestamp_seconds",
            "Unix time of the last garbage collection run that did not fail",
            self.gc.last_success.clone(),
        );
        registry.register(
            "budget_runs",
            "Budget checks of the upstream copies and the own builds by result",
            self.budget.runs.clone(),
        );
        registry.register(
            "budget_evicted_paths",
            "Upstream copies whose NAR file the budget deleted",
            self.budget.removed_paths.clone(),
        );
        registry.register(
            "budget_evicted_bytes",
            "NAR file bytes of the upstream copies the budget deleted",
            self.budget.removed_bytes.clone(),
        );
        registry.register(
            "budget_own_max_bytes",
            "The configured size budget of the own builds in bytes (budget.own_max_bytes)",
            self.own_budget.limit.clone(),
        );
        registry.register(
            "budget_own_deleted_paths",
            "Own paths the budget deleted to bring the own builds down to their target",
            self.own_budget.removed_paths.clone(),
        );
        registry.register(
            "budget_own_deleted_bytes",
            "NAR file bytes of the own paths the budget deleted",
            self.own_budget.removed_bytes.clone(),
        );
        registry.register(
            "budget_own_over_target",
            "1 when the last budget check that cleaned the own builds left them above their target, because only roots and paths within gc.grace_hours were left",
            self.own_budget.over_target.clone(),
        );
        registry.register(
            "budget_last_success_timestamp_seconds",
            "Unix time of the last budget check that did not fail",
            self.budget.last_success.clone(),
        );
    }

    pub fn narinfo_request(&self, result: NarinfoResult) {
        self.narinfo_requests
            .get_or_create(&ResultLabel {
                result: result.as_str(),
            })
            .inc();
    }

    pub fn nar_request(&self, result: NarResult) {
        self.nar_requests
            .get_or_create(&ResultLabel {
                result: result.as_str(),
            })
            .inc();
    }

    /// The counter of the NAR bytes sent for paths of `origin`; clones share the count.
    pub fn nar_served_bytes(&self, origin: Origin) -> Counter {
        self.nar_served_bytes
            .get_or_create(&origin_label(origin))
            .clone()
    }

    pub fn upstream_narinfo(&self, result: NarinfoLookup, took: Duration) {
        self.upstream_request("narinfo", result.as_str(), took);
    }

    pub fn upstream_nar(&self, result: NarFetch, took: Duration) {
        self.upstream_request("nar", result.as_str(), took);
    }

    fn upstream_request(&self, kind: &'static str, result: &'static str, took: Duration) {
        self.upstream_requests
            .get_or_create(&UpstreamLabel { kind, result })
            .inc();
        self.upstream_duration
            .get_or_create(&KindLabel { kind })
            .observe(took.as_secs_f64());
    }

    pub fn upload(&self, device: &DeviceName, result: UploadResult) {
        self.uploads
            .get_or_create(&device_result_label(device, result.as_str()))
            .inc();
    }

    pub fn upload_nar_bytes(&self, device: &DeviceName, bytes: u64) {
        self.upload_nar_bytes
            .get_or_create(&device_label(device))
            .inc_by(bytes);
    }

    pub fn push(&self, device: &DeviceName, result: PushResult) {
        self.pushes
            .get_or_create(&device_result_label(device, result.as_str()))
            .inc();
    }

    /// Creates the series of an active device, so that they exist at 0 before its first read,
    /// upload or push.
    pub fn create_device_series(&self, device: &DeviceName) {
        for result in UploadResult::ALL.iter().copied() {
            let _ = self
                .uploads
                .get_or_create(&device_result_label(device, result.as_str()));
        }
        for result in PushResult::ALL.iter().copied() {
            let _ = self
                .pushes
                .get_or_create(&device_result_label(device, result.as_str()));
        }
        let label = device_label(device);
        let _ = self.upload_nar_bytes.get_or_create(&label);
        let _ = self.device_narinfo_requests.get_or_create(&label);
        let _ = self.device_nar_requests.get_or_create(&label);
        let _ = self.device_nar_served_bytes.get_or_create(&label);
    }

    /// A narinfo request of the device, whatever its result.
    pub fn device_narinfo_request(&self, device: &DeviceName) {
        self.device_narinfo_requests
            .get_or_create(&device_label(device))
            .inc();
    }

    /// A NAR request of the device, counted like [`Self::nar_request`].
    pub fn device_nar_request(&self, device: &DeviceName) {
        self.device_nar_requests
            .get_or_create(&device_label(device))
            .inc();
    }

    /// The counter of the NAR bytes sent to the device; clones share the count.
    pub fn device_nar_served_bytes(&self, device: &DeviceName) -> Counter {
        self.device_nar_served_bytes
            .get_or_create(&device_label(device))
            .clone()
    }

    /// The time of the start and the configured budgets, set once when the state is built.
    pub fn set_start(&self, at: DateTime<Utc>, upstream_limit: i64, own_limit: i64) {
        self.start_time.set(at.timestamp());
        self.budget_limit.set(upstream_limit);
        self.own_budget.limit.set(own_limit);
    }

    pub fn set_stored(&self, totals: &StoredTotals) {
        for (origin, bytes, paths) in [
            (Origin::Own, totals.bytes.own, totals.paths.own),
            (
                Origin::Upstream,
                totals.bytes.upstream,
                totals.paths.upstream,
            ),
        ] {
            let label = origin_label(origin);
            self.stored_bytes.get_or_create(&label).set(bytes);
            self.stored_paths.get_or_create(&label).set(paths);
        }
    }

    /// A real run of the garbage collection that ended at `at`.
    pub fn gc_run(&self, result: RunResult, removed: Removed, at: DateTime<Utc>) {
        self.gc.record(result, removed, at);
    }

    /// A check of the budget that ended at `at`.
    pub fn budget_run(&self, result: RunResult, removed: Removed, at: DateTime<Utc>) {
        self.budget.record(result, removed, at);
    }

    /// What a check of the budget deleted of the own builds.
    pub fn budget_own_deleted(&self, removed: Removed) {
        self.own_budget.removed_paths.inc_by(removed.paths);
        self.own_budget.removed_bytes.inc_by(removed.bytes);
    }

    /// Whether the own builds stay above their target; returns whether they did before.
    pub fn set_budget_own_over_target(&self, over_target: bool) -> bool {
        self.own_budget.over_target.set(i64::from(over_target)) == 1
    }

    /// The time of the last garbage collection run that did not fail, from an earlier run of
    /// the server.
    pub fn restore_last_gc_success(&self, at: DateTime<Utc>) {
        self.gc.restore_last_success(at);
    }

    /// The time of the last budget check that did not fail, from an earlier run of the server.
    pub fn restore_last_budget_success(&self, at: DateTime<Utc>) {
        self.budget.restore_last_success(at);
    }

    /// The time the server started, set once when the state is built.
    pub fn started_at(&self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(self.start_time.get(), 0)
    }

    /// The time of the last garbage collection run that did not fail, also of an earlier run
    /// of the server.
    pub fn last_gc_success(&self) -> Option<DateTime<Utc>> {
        self.gc.last_success()
    }

    /// The time of the last budget check that did not fail, also of an earlier run of the
    /// server.
    pub fn last_budget_success(&self) -> Option<DateTime<Utc>> {
        self.budget.last_success()
    }

    /// Narinfo requests that ended with `result` since the start.
    pub fn narinfo_requests_with(&self, result: NarinfoResult) -> u64 {
        count(&self.narinfo_requests, &result_label(result.as_str()))
    }

    /// NAR requests that ended with `result` since the start.
    pub fn nar_requests_with(&self, result: NarResult) -> u64 {
        count(&self.nar_requests, &result_label(result.as_str()))
    }

    /// NAR bytes sent for paths of `origin` since the start.
    pub fn nar_bytes_served(&self, origin: Origin) -> u64 {
        count(&self.nar_served_bytes, &origin_label(origin))
    }

    /// Uploads of the device that ended with `result` since the start.
    pub fn uploads_of(&self, device: &DeviceName, result: UploadResult) -> u64 {
        count(&self.uploads, &device_result_label(device, result.as_str()))
    }

    /// Uncompressed NAR bytes the device uploaded since the start.
    pub fn upload_nar_bytes_of(&self, device: &DeviceName) -> u64 {
        count(&self.upload_nar_bytes, &device_label(device))
    }

    /// Pushes of the device that ended with `result` since the start.
    pub fn pushes_of(&self, device: &DeviceName, result: PushResult) -> u64 {
        count(&self.pushes, &device_result_label(device, result.as_str()))
    }

    /// Narinfo requests of the device since the start.
    pub fn device_narinfo_requests_of(&self, device: &DeviceName) -> u64 {
        count(&self.device_narinfo_requests, &device_label(device))
    }

    /// NAR requests of the device since the start.
    pub fn device_nar_requests_of(&self, device: &DeviceName) -> u64 {
        count(&self.device_nar_requests, &device_label(device))
    }

    /// NAR bytes sent to the device since the start.
    pub fn device_nar_bytes_served_of(&self, device: &DeviceName) -> u64 {
        count(&self.device_nar_served_bytes, &device_label(device))
    }

    /// The exposition in the `OpenMetrics` text format.
    pub fn render(&self) -> Result<String, fmt::Error> {
        let mut text = String::new();
        encode(&mut text, &self.registry)?;
        Ok(text)
    }
}

/// Reads the sizes of the store from the database into the gauges. They are not read at
/// scrape time; the budget check and the garbage collection call this after their runs.
pub(crate) async fn refresh_stored(state: &AppState) {
    match state.db().stored_totals().await {
        Ok(totals) => state.metrics().set_stored(&totals),
        Err(error) => warn!(%error, "cannot read the size of the store for the metrics"),
    }
}

/// `/metrics` on the main port: the exposition when the endpoint is the main port, else 404.
pub(crate) fn main_port_routes() -> Router<AppState> {
    Router::new().route("/metrics", get(main_port))
}

/// The router of the separate metrics listener: only `/metrics`.
pub(crate) fn separate_router(state: AppState) -> Router {
    Router::new()
        .route("/metrics", get(scrape))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(state)
}

/// `/metrics` on the main port. Where anonymous reads are refused it needs a read token like
/// the cache routes; the separate listener never asks for one.
async fn main_port(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match state.metrics_endpoint() {
        Endpoint::MainPort => {
            if state.anonymous_reads() == AnonymousReads::Refused
                && let Err(failure) = read_access(&state, &headers).await
            {
                return failure.into_response();
            }
            scrape(State(state)).await
        }
        Endpoint::Off | Endpoint::Separate(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn scrape(State(state): State<AppState>) -> Response {
    match state.metrics().render() {
        Ok(text) => ([(header::CONTENT_TYPE, CONTENT_TYPE)], text).into_response(),
        Err(error) => {
            error!(%error, "cannot encode the metrics");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
