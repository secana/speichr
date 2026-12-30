//! The totals the UI shows, kept across restarts in the table `statistic`.
//!
//! The counters of [`Metrics`] start at 0 with every process, as Prometheus expects. At start
//! the server loads what earlier runs counted as a baseline; the UI shows the baseline plus the
//! counters, and [`flush`] writes that sum. The times of the last garbage collection and budget
//! check are restored into the gauges, so they also survive a restart on `/metrics`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SubsecRound, Utc};
use speichr_db::{Database, DbError, DeviceName, InvalidDeviceName, Origin, Statistic};
use tracing::warn;

use crate::AppState;
use crate::metrics::{Metrics, NarResult, NarinfoResult, PushResult, UploadResult};

const COUNTED_SINCE: &str = "counted_since";
const GC_LAST_SUCCESS: &str = "gc_last_success";
const BUDGET_LAST_SUCCESS: &str = "budget_last_success";
const TIMES: [&str; 3] = [COUNTED_SINCE, GC_LAST_SUCCESS, BUDGET_LAST_SUCCESS];

/// A counter that the UI shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Narinfo(NarinfoResult),
    Nar(NarResult),
    ServedBytes(Origin),
    Uploads(DeviceName, UploadResult),
    UploadBytes(DeviceName),
    Pushes(DeviceName, PushResult),
    DeviceNarinfo(DeviceName),
    DeviceNar(DeviceName),
    DeviceNarBytes(DeviceName),
}

impl Key {
    fn server_wide() -> impl Iterator<Item = Self> {
        let narinfo = NarinfoResult::ALL.iter().copied().map(Self::Narinfo);
        let nar = NarResult::ALL.iter().copied().map(Self::Nar);
        let served = Origin::ALL.map(Self::ServedBytes);
        narinfo.chain(nar).chain(served)
    }

    fn of_device(device: &DeviceName) -> impl Iterator<Item = Self> {
        let uploads = UploadResult::ALL
            .iter()
            .map(|result| Self::Uploads(device.clone(), *result));
        let pushes = PushResult::ALL
            .iter()
            .map(|result| Self::Pushes(device.clone(), *result));
        uploads.chain(pushes).chain([
            Self::UploadBytes(device.clone()),
            Self::DeviceNarinfo(device.clone()),
            Self::DeviceNar(device.clone()),
            Self::DeviceNarBytes(device.clone()),
        ])
    }

    /// The stored name: the metric and its result or origin, `<metric>:<label>`.
    fn name(&self) -> String {
        let (metric, label) = match self {
            Self::Narinfo(result) => ("narinfo_requests", Some(result.as_str())),
            Self::Nar(result) => ("nar_requests", Some(result.as_str())),
            Self::ServedBytes(origin) => ("nar_served_bytes", Some(origin.as_str())),
            Self::Uploads(_, result) => ("uploads", Some(result.as_str())),
            Self::UploadBytes(_) => ("upload_nar_bytes", None),
            Self::Pushes(_, result) => ("pushes", Some(result.as_str())),
            Self::DeviceNarinfo(_) => ("device_narinfo_requests", None),
            Self::DeviceNar(_) => ("device_nar_requests", None),
            Self::DeviceNarBytes(_) => ("device_nar_served_bytes", None),
        };
        label.map_or_else(|| metric.to_string(), |label| format!("{metric}:{label}"))
    }

    fn device(&self) -> Option<&DeviceName> {
        match self {
            Self::Narinfo(_) | Self::Nar(_) | Self::ServedBytes(_) => None,
            Self::Uploads(device, _)
            | Self::UploadBytes(device)
            | Self::Pushes(device, _)
            | Self::DeviceNarinfo(device)
            | Self::DeviceNar(device)
            | Self::DeviceNarBytes(device) => Some(device),
        }
    }

    /// The key of a stored row; `None` for a name this version does not know.
    fn parse(name: &str, device: Option<DeviceName>) -> Option<Self> {
        let (metric, label) = name
            .split_once(':')
            .map_or((name, None), |(metric, label)| (metric, Some(label)));
        match (metric, label, device) {
            ("narinfo_requests", Some(label), None) => {
                NarinfoResult::parse(label).map(Self::Narinfo)
            }
            ("nar_requests", Some(label), None) => NarResult::parse(label).map(Self::Nar),
            ("nar_served_bytes", Some(label), None) => Origin::parse(label).map(Self::ServedBytes),
            ("uploads", Some(label), Some(device)) => {
                UploadResult::parse(label).map(|result| Self::Uploads(device, result))
            }
            ("upload_nar_bytes", None, Some(device)) => Some(Self::UploadBytes(device)),
            ("pushes", Some(label), Some(device)) => {
                PushResult::parse(label).map(|result| Self::Pushes(device, result))
            }
            ("device_narinfo_requests", None, Some(device)) => Some(Self::DeviceNarinfo(device)),
            ("device_nar_requests", None, Some(device)) => Some(Self::DeviceNar(device)),
            ("device_nar_served_bytes", None, Some(device)) => Some(Self::DeviceNarBytes(device)),
            _ => None,
        }
    }

    /// What this process counted.
    fn counted(&self, metrics: &Metrics) -> u64 {
        match self {
            Self::Narinfo(result) => metrics.narinfo_requests_with(*result),
            Self::Nar(result) => metrics.nar_requests_with(*result),
            Self::ServedBytes(origin) => metrics.nar_bytes_served(*origin),
            Self::Uploads(device, result) => metrics.uploads_of(device, *result),
            Self::UploadBytes(device) => metrics.upload_nar_bytes_of(device),
            Self::Pushes(device, result) => metrics.pushes_of(device, *result),
            Self::DeviceNarinfo(device) => metrics.device_narinfo_requests_of(device),
            Self::DeviceNar(device) => metrics.device_nar_requests_of(device),
            Self::DeviceNarBytes(device) => metrics.device_nar_bytes_served_of(device),
        }
    }
}

/// What earlier runs of the server counted, loaded once at start.
pub struct Statistics {
    baseline: HashMap<Key, u64>,
    counted_since: DateTime<Utc>,
}

impl Statistics {
    /// Loads the stored totals and restores the times of the last runs into `metrics`. Without
    /// stored totals, counting starts `now`.
    pub(crate) async fn load(
        db: &Database,
        metrics: &Metrics,
        now: DateTime<Utc>,
    ) -> Result<Self, DbError> {
        let mut statistics = Self {
            baseline: HashMap::new(),
            // Whole seconds, as the stored time comes back after a restart
            counted_since: now.trunc_subsecs(0),
        };
        for row in db.load_statistics().await? {
            statistics.take(&row, metrics);
        }
        Ok(statistics)
    }

    /// Takes one stored row. A row this version cannot read is logged and left out of the
    /// baseline; the flush does not touch an unknown one.
    fn take(&mut self, row: &Statistic, metrics: &Metrics) {
        let name = row.name.as_str();
        let Some(value) = u64::try_from(row.value).ok() else {
            warn!(name, device = ?row.device, value = row.value, "the stored statistic is negative; it is left out");
            return;
        };
        if row.device.is_none() && TIMES.contains(&name) {
            self.take_time(name, row.value, metrics);
            return;
        }
        let device = match stored_device(row) {
            Ok(device) => device,
            Err(error) => {
                warn!(name, %error, "the stored statistic has an invalid device name; it is left out");
                return;
            }
        };
        match Key::parse(name, device) {
            Some(key) => {
                self.baseline.insert(key, value);
            }
            None => {
                warn!(name, device = ?row.device, "the stored statistic is unknown to this version; it is left out");
            }
        }
    }

    /// Takes the start of the counting or the time of a last run, in Unix seconds.
    fn take_time(&mut self, name: &str, seconds: i64, metrics: &Metrics) {
        let Some(at) = DateTime::from_timestamp(seconds, 0) else {
            warn!(
                name,
                seconds, "the stored time is out of range; it is left out"
            );
            return;
        };
        match name {
            COUNTED_SINCE => self.counted_since = at,
            GC_LAST_SUCCESS => metrics.restore_last_gc_success(at),
            _ => metrics.restore_last_budget_success(at),
        }
    }

    /// The time the first run of the server started counting.
    pub const fn counted_since(&self) -> DateTime<Utc> {
        self.counted_since
    }

    /// What to store now: the baseline plus the counters of this process for every key that is
    /// not 0, the start of the counting and the times of the last runs.
    fn rows(&self, metrics: &Metrics, devices: &HashSet<DeviceName>) -> Vec<Statistic> {
        let keys: HashSet<Key> = Key::server_wide()
            .chain(devices.iter().flat_map(Key::of_device))
            .chain(self.baseline.keys().cloned())
            .collect();
        let counters = keys.into_iter().filter_map(|key| {
            let total = self.total(metrics, &key);
            (total > 0).then(|| Statistic {
                name: key.name(),
                device: key.device().map(DeviceName::to_string),
                value: stored_value(total),
            })
        });
        let times = [
            (COUNTED_SINCE, Some(self.counted_since)),
            (GC_LAST_SUCCESS, metrics.last_gc_success()),
            (BUDGET_LAST_SUCCESS, metrics.last_budget_success()),
        ]
        .into_iter()
        .filter_map(|(name, at)| {
            at.map(|at| Statistic {
                name: name.to_string(),
                device: None,
                value: at.timestamp(),
            })
        });
        counters.chain(times).collect()
    }

    fn total(&self, metrics: &Metrics, key: &Key) -> u64 {
        self.baseline
            .get(key)
            .copied()
            .unwrap_or(0)
            .saturating_add(key.counted(metrics))
    }
}

/// The device of a stored row, `None` for a server-wide one.
fn stored_device(row: &Statistic) -> Result<Option<DeviceName>, InvalidDeviceName> {
    row.device.as_deref().map(str::parse).transpose()
}

/// A count far beyond what a cache serves would not fit the `BIGINT` column; it is stored as
/// its largest value.
fn stored_value(total: u64) -> i64 {
    i64::try_from(total).unwrap_or(i64::MAX)
}

/// The totals of all runs of the server: the stored baseline plus the counters of this process.
pub struct Totals<'a> {
    statistics: &'a Statistics,
    metrics: &'a Metrics,
}

impl<'a> Totals<'a> {
    pub(crate) const fn new(statistics: &'a Statistics, metrics: &'a Metrics) -> Self {
        Self {
            statistics,
            metrics,
        }
    }

    pub const fn counted_since(&self) -> DateTime<Utc> {
        self.statistics.counted_since
    }

    pub fn narinfo_requests_with(&self, result: NarinfoResult) -> u64 {
        self.of(&Key::Narinfo(result))
    }

    pub fn nar_requests_with(&self, result: NarResult) -> u64 {
        self.of(&Key::Nar(result))
    }

    pub fn nar_bytes_served(&self, origin: Origin) -> u64 {
        self.of(&Key::ServedBytes(origin))
    }

    pub fn uploads_of(&self, device: &DeviceName, result: UploadResult) -> u64 {
        self.of(&Key::Uploads(device.clone(), result))
    }

    pub fn upload_nar_bytes_of(&self, device: &DeviceName) -> u64 {
        self.of(&Key::UploadBytes(device.clone()))
    }

    pub fn pushes_of(&self, device: &DeviceName, result: PushResult) -> u64 {
        self.of(&Key::Pushes(device.clone(), result))
    }

    pub fn device_narinfo_requests_of(&self, device: &DeviceName) -> u64 {
        self.of(&Key::DeviceNarinfo(device.clone()))
    }

    pub fn device_nar_requests_of(&self, device: &DeviceName) -> u64 {
        self.of(&Key::DeviceNar(device.clone()))
    }

    pub fn device_nar_bytes_served_of(&self, device: &DeviceName) -> u64 {
        self.of(&Key::DeviceNarBytes(device.clone()))
    }

    fn of(&self, key: &Key) -> u64 {
        self.statistics.total(self.metrics, key)
    }
}

/// Writes the totals to the database. The values are absolute, so a failed flush loses
/// nothing: the next one writes them. Devices are taken from the device table, which keeps
/// every device that ever uploaded, pushed or read with a token.
pub async fn flush(state: &AppState) -> Result<(), DbError> {
    let devices = state
        .db()
        .list_devices()
        .await?
        .into_iter()
        .map(|device| device.name)
        .collect();
    let rows = state.statistics().rows(state.metrics(), &devices);
    state.db().save_statistics(&rows).await
}
