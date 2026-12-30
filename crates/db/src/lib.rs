//! The database of speichr: SQLite by default, PostgreSQL when
//! `postgresql.enabled`. The time of every write comes from the caller.

mod admin_tokens;
mod auth;
mod budget;
mod connect;
mod devices;
mod error;
mod gc;
mod paths;
mod statistics;
mod types;
mod ui;
mod uploads;
mod upstream;

use std::num::NonZeroUsize;

use sea_orm::DatabaseConnection;
use speichr_settings::Settings;

use crate::connect::Target;

pub use admin_tokens::{AdminTokenId, AdminTokenInfo, AdminTokenOwner, NewAdminToken};
pub use auth::{
    AdminChange, InvalidUserName, LoginIdentity, NewSession, SessionHash, SessionRecord, User,
    UserId, UserName,
};
pub use devices::{
    AddedDevice, Device, DeviceId, DeviceName, DeviceTokenInfo, InvalidDeviceName,
    InvalidTokenLabel, InvalidTokenScope, NewDeviceTokens, NewToken, TokenHash, TokenId,
    TokenLabel, TokenOwner, TokenScope,
};
pub use error::{DbError, MigrationLockError};
pub use gc::{GcPath, PathScan};
pub use statistics::Statistic;
pub use types::{
    EvictionCandidate, InvalidRecord, InvalidStoreHash, Origin, PendingObject, StoreHash,
    StorePathRecord, StoredBytes, StoredObject, StoredPaths, StoredTotals,
};
pub use ui::{
    PathDetail, PathPush, PathSearch, PathSummary, PushStats, PushUploads, RecentPush,
    ReferenceStatus,
};
pub use uploads::{Push, UploadIntent};

/// Hashes per query of a batch lookup: below the limit of bound parameters of
/// SQLite (32766) and PostgreSQL (65535).
const DEFAULT_LOOKUP_CHUNK: NonZeroUsize = NonZeroUsize::new(5000).expect("5000 is not zero");

#[derive(Clone)]
pub struct Database {
    con: DatabaseConnection,
}

impl Database {
    /// Answers when the database answers a trivial query.
    pub async fn ping(&self) -> Result<(), DbError> {
        self.con
            .ping()
            .await
            .map_err(|e| DbError::query("ping", "the database", e))
    }

    /// Closes the pool, for every clone of this handle: later queries fail.
    pub async fn close(&self) {
        if let Err(error) = self.con.clone().close().await {
            tracing::warn!(%error, "cannot close the database pool");
        }
    }

    /// Connects to the database the settings select and applies the pending
    /// migrations. A SQLite file and its directory are created if missing.
    pub async fn connect(settings: &Settings) -> Result<Self, DbError> {
        let target = Target::from_settings(settings);
        let con = target.connect_migrated().await?;
        Ok(Self { con })
    }
}
