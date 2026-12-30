//! The logins that wait for the callback of the provider, in memory, because the server is one process.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, TimeDelta, Utc};
use speichr_db::SessionHash;

/// A login has this long to come back from the provider.
pub(super) const LOGIN_TIMEOUT: TimeDelta = TimeDelta::minutes(10);
/// The default of the most logins in progress; the oldest one goes first.
const MAX_PENDING: usize = 1000;

/// What the callback must find again: the values sent to the provider and where to go next.
pub(super) struct PendingLogin {
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub next: String,
}

struct Entry {
    login: PendingLogin,
    started_at: DateTime<Utc>,
}

/// Keyed by the SHA-256 of the login cookie, like sessions: the memory holds no cookie value.
pub(super) struct PendingLogins {
    entries: Mutex<HashMap<SessionHash, Entry>>,
    limit: usize,
}

impl Default for PendingLogins {
    fn default() -> Self {
        Self::with_limit(MAX_PENDING)
    }
}

impl PendingLogins {
    fn with_limit(limit: usize) -> Self {
        Self {
            entries: Mutex::default(),
            limit,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionHash, Entry>> {
        // The map holds plain data, valid even if a holder panicked
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores a login and drops the expired ones and, above the limit, the oldest.
    pub(super) fn insert(&self, key: SessionHash, login: PendingLogin, now: DateTime<Utc>) {
        let mut entries = self.lock();
        entries.retain(|_, entry| now - entry.started_at < LOGIN_TIMEOUT);
        while entries.len() >= self.limit {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.started_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
        entries.insert(
            key,
            Entry {
                login,
                started_at: now,
            },
        );
    }

    /// Removes and returns the login, unless it expired. A login is taken once.
    pub(super) fn take(&self, key: &SessionHash, now: DateTime<Utc>) -> Option<PendingLogin> {
        let entry = self.lock().remove(key)?;
        (now - entry.started_at < LOGIN_TIMEOUT).then_some(entry.login)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn login(next: &str) -> PendingLogin {
        PendingLogin {
            state: "state".to_string(),
            nonce: "nonce".to_string(),
            verifier: "verifier".to_string(),
            next: next.to_string(),
        }
    }

    #[test]
    fn at_most_the_limit_of_logins_wait_and_the_oldest_goes_first() {
        let limit = 2;
        let pending = PendingLogins::with_limit(limit);
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        for n in 0..=limit {
            let at = start + TimeDelta::milliseconds(n as i64);
            pending.insert(SessionHash::of(&n.to_string()), login("/"), at);
        }
        let now = start + TimeDelta::seconds(1);

        assert!(pending.take(&SessionHash::of("0"), now).is_none());
        assert!(pending.take(&SessionHash::of("1"), now).is_some());
        assert!(
            pending
                .take(&SessionHash::of(&limit.to_string()), now)
                .is_some()
        );
    }
}
