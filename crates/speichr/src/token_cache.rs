use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use speichr_db::{DbError, DeviceId, TokenHash, TokenId, TokenOwner};

use crate::AppState;

/// How many valid tokens the cache holds.
const DEFAULT_LIMIT: usize = 10_000;

/// The owners of valid device tokens by token hash, so a request with a token needs no query.
/// Only valid tokens are inserted. An entry stays until the admin API revokes or rotates its
/// token or revokes its device ([`forget_token`], [`forget_device`]): nothing else changes
/// tokens, the CLI goes through the API. When the cache is full it is cleared.
///
/// [`forget_token`]: TokenCache::forget_token
/// [`forget_device`]: TokenCache::forget_device
#[derive(Debug)]
pub(crate) struct TokenCache {
    limit: usize,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    owners: HashMap<TokenHash, TokenOwner>,
    /// Counts the removals, so that a lookup that started before one does not insert
    generation: u64,
}

impl Default for TokenCache {
    fn default() -> Self {
        Self::with_limit(DEFAULT_LIMIT)
    }
}

impl TokenCache {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            inner: Mutex::default(),
        }
    }

    pub(crate) fn forget_token(&self, token: TokenId) {
        self.forget(|owner| owner.token == token);
    }

    pub(crate) fn forget_device(&self, device: DeviceId) {
        self.forget(|owner| owner.device == device);
    }

    fn forget(&self, matches: impl Fn(&TokenOwner) -> bool) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.owners.retain(|_, owner| !matches(owner));
    }

    fn get(&self, hash: &TokenHash) -> (Option<TokenOwner>, u64) {
        let inner = self.lock();
        (inner.owners.get(hash).cloned(), inner.generation)
    }

    /// Inserts the owner unless a removal happened since `generation` was read: the lookup may
    /// have seen the token before it was revoked.
    fn insert(&self, hash: TokenHash, owner: TokenOwner, generation: u64) {
        let mut inner = self.lock();
        if inner.generation != generation {
            return;
        }
        if inner.owners.len() >= self.limit {
            inner.owners.clear();
        }
        inner.owners.insert(hash, owner);
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn len(&self) -> usize {
        self.lock().owners.len()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every change leaves the map valid, also if a holder panicked
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AppState {
    /// The owner of an active token: from the cache, else from the database, which fills the
    /// cache. `None` for an unknown or revoked token or a token of a revoked device.
    pub(crate) async fn token_owner(
        &self,
        hash: &TokenHash,
    ) -> Result<Option<TokenOwner>, DbError> {
        let (cached, generation) = self.token_cache().get(hash);
        if cached.is_some() {
            return Ok(cached);
        }
        let found = self.db().find_device_by_token(hash).await?;
        if let Some(owner) = &found {
            self.token_cache()
                .insert(hash.clone(), owner.clone(), generation);
        }
        Ok(found)
    }
}
