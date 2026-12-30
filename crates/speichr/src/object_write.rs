//! What every write of an object to the storage shares: a fresh random key, and the removal of
//! the pending record when a write ends. The record is written before the object, so the
//! garbage collection finds every unfinished write; it stays when the cleanup fails.

use chrono::{DateTime, Utc};
use speichr_db::{Database, PendingObject, StoreHash};
use speichr_protocol::Nix32;
use speichr_storage::{ObjectKey, ObjectWriter, Storage};
use tracing::error;

use crate::AppState;

/// A fresh random key below `nar/`, so no two writes touch the same object.
pub(crate) fn new_object_key() -> ObjectKey {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system has random bytes");
    ObjectKey::new(format!("nar/{}", Nix32::encode(&bytes)))
        .expect("`nar/` and Nix base32 form a valid object key")
}

/// Removes what was written; the pending record stays when that fails.
pub(crate) async fn discard(state: &AppState, writer: ObjectWriter, key: &ObjectKey) {
    match writer.abort().await {
        Ok(()) => forget_pending(state, key).await,
        Err(error) => {
            error!(%key, %error, "cannot abort the write of a NAR; its pending record stays");
        }
    }
}

pub(crate) async fn forget_pending(state: &AppState, key: &ObjectKey) {
    if let Err(error) = state.db().remove_pending_object(key.as_str()).await {
        error!(%key, %error, "cannot remove the pending record of an object");
    }
}

/// Deletes the object of a path whose row is gone or cleared. An object that cannot be deleted
/// becomes a pending record, which is where the garbage collection looks for objects that no row
/// names.
pub(crate) async fn delete_or_keep_pending(
    db: &Database,
    storage: &Storage,
    now: DateTime<Utc>,
    hash: &StoreHash,
    key: &str,
) {
    let Ok(object) = ObjectKey::new(key.to_owned()) else {
        error!(%hash, key, "a path names an invalid object key; the object stays");
        return;
    };
    let Err(error) = storage.delete(&object).await else {
        return;
    };
    error!(%hash, key, %error, "cannot delete the object of a path; it stays as a pending object");
    let pending = PendingObject {
        object_key: key.to_owned(),
        hash: hash.clone(),
        created_at: now,
    };
    if let Err(error) = db.insert_pending_object(&pending).await {
        error!(%hash, key, %error, "cannot record the object of a path as pending; it stays unnoticed");
    }
}
