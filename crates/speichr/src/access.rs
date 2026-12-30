//! The last access of each path, kept in memory and written to the database in batches, so a
//! burst of downloads writes once per path and not once per request.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use speichr_db::{DbError, StoreHash};

use crate::AppState;

/// The latest access per store hash that is not written yet.
#[derive(Debug, Default)]
pub(crate) struct AccessRecorder(Mutex<HashMap<StoreHash, DateTime<Utc>>>);

impl AccessRecorder {
    pub(crate) fn record(&self, hash: &StoreHash, at: DateTime<Utc>) {
        merge(&mut self.lock(), hash.clone(), at);
    }

    /// Takes everything recorded so far.
    fn take(&self) -> Vec<(StoreHash, DateTime<Utc>)> {
        std::mem::take(&mut *self.lock()).into_iter().collect()
    }

    /// Puts entries back after a failed write; an access recorded since is newer and stays.
    fn restore(&self, entries: Vec<(StoreHash, DateTime<Utc>)>) {
        let mut recorded = self.lock();
        for (hash, at) in entries {
            merge(&mut recorded, hash, at);
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<StoreHash, DateTime<Utc>>> {
        // The map holds plain timestamps, valid even if a holder panicked
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn merge(recorded: &mut HashMap<StoreHash, DateTime<Utc>>, hash: StoreHash, at: DateTime<Utc>) {
    let latest = recorded.entry(hash).or_insert(at);
    *latest = (*latest).max(at);
}

/// Writes the recorded accesses to the database, one write per path, and returns how many paths
/// it wrote. When the write fails, the entries stay for the next flush.
pub async fn flush(state: &AppState) -> Result<usize, DbError> {
    let entries = state.access().take();
    if entries.is_empty() {
        return Ok(0);
    }
    match state.db().touch_paths(&entries).await {
        Ok(()) => Ok(entries.len()),
        Err(error) => {
            state.access().restore(entries);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn hash() -> StoreHash {
        "00000000000000000000000000000000".parse().unwrap()
    }

    fn time(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
    }

    #[test]
    fn restoring_after_a_failed_write_keeps_an_access_that_is_newer() {
        let recorder = AccessRecorder::default();
        recorder.record(&hash(), time(10));
        let taken = recorder.take();
        recorder.record(&hash(), time(20));

        recorder.restore(taken);

        assert_eq!(recorder.take(), vec![(hash(), time(20))]);
    }

    #[test]
    fn an_older_access_does_not_replace_a_newer_one() {
        let recorder = AccessRecorder::default();
        recorder.record(&hash(), time(20));
        recorder.record(&hash(), time(10));

        assert_eq!(recorder.take(), vec![(hash(), time(20))]);
    }
}
