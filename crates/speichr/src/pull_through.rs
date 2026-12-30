//! A narinfo that the database does not have: the upstreams are asked, a verified answer is
//! stored as an upstream path, and a `not found` is remembered for the negative TTL.
//!
//! An upstream that fails (timeout, connection error, 5xx) is no proof that the path does not
//! exist: the answer is `not found` for this request, and nothing is remembered. It is
//! no error status, because Nix disables a whole cache for a while on any error but 404 and 403.

use speichr_db::{DbError, Origin, StoreHash, StorePathRecord};
use tracing::warn;

use crate::AppState;
use crate::failure::Failure;
use crate::metrics::NarinfoLookup;
use crate::narinfo::{Placement, RecordError, record_from_narinfo};
use crate::upstream::{Found, Lookup, UpstreamError};

/// What the pull-through of a narinfo came to.
pub(crate) enum Pulled {
    /// An upstream has it; this is its stored row
    Fetched(Box<StorePathRecord>),
    /// No upstream has it, or pull-through is off, or an earlier miss is still remembered, or a
    /// concurrent insert won and its row was gone when read back
    Missing,
    /// An upstream failed and none had it; nothing is remembered
    Failed,
}

/// The stored row of an upstream path for `hash`, fetched from the upstreams when needed.
pub(crate) async fn pull_narinfo(state: &AppState, hash: &StoreHash) -> Result<Pulled, Failure> {
    let upstreams = state.upstreams();
    if !upstreams.enabled() {
        return Ok(Pulled::Missing);
    }
    let now = state.clock().now();
    if state
        .db()
        .miss_checked_since(hash, now - upstreams.negative_ttl())
        .await?
    {
        return Ok(Pulled::Missing);
    }
    match lookup_narinfo(state, hash).await {
        Ok(Lookup::Found(found)) => Ok(store(state, hash, &found)
            .await?
            .map_or(Pulled::Missing, |record| Pulled::Fetched(Box::new(record)))),
        Ok(Lookup::Missing) => {
            state.db().record_miss(hash, now).await?;
            Ok(Pulled::Missing)
        }
        // Already logged with the upstream and the reason
        Err(_) => Ok(Pulled::Failed),
    }
}

/// Asks the upstreams for the narinfo of `hash` and counts the lookup with its duration.
pub(crate) async fn lookup_narinfo(
    state: &AppState,
    hash: &StoreHash,
) -> Result<Lookup, UpstreamError> {
    let started = tokio::time::Instant::now();
    let lookup = state.upstreams().fetch_narinfo(hash).await;
    let result = match &lookup {
        Ok(Lookup::Found(_)) => NarinfoLookup::Found,
        Ok(Lookup::Missing) => NarinfoLookup::Missing,
        Err(_) => NarinfoLookup::Error,
    };
    state.metrics().upstream_narinfo(result, started.elapsed());
    lookup
}

/// Why the narinfo of an upstream cannot be stored.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Inserts the row of the found narinfo (also for the upload filter). A concurrent request that
/// inserted it first wins; its row is read back, `None` if it is gone again.
pub(crate) async fn store(
    state: &AppState,
    hash: &StoreHash,
    found: &Found,
) -> Result<Option<StorePathRecord>, StoreError> {
    let record = record_from_narinfo(
        &found.info,
        Placement {
            origin: Origin::Upstream,
            object_key: None,
            upstream_url: Some(found.nar_url.to_string()),
            now: state.clock().now(),
        },
    )?;
    match state.db().insert_path(&record).await {
        Ok(()) => {
            // A record of an earlier miss is stale now
            if let Err(error) = state.db().delete_miss(hash).await {
                warn!(%error, %hash, "cannot delete the upstream miss of a stored path");
            }
            Ok(Some(record))
        }
        Err(DbError::AlreadyExists { .. }) => Ok(state.db().get_path(hash).await?),
        Err(error) => Err(error.into()),
    }
}
