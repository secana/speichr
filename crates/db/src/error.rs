use std::io;

use sea_orm::DbErr;
use sea_orm::sqlx;

use crate::{AdminTokenId, DeviceId, InvalidRecord, TokenId};

/// Why the lock that serializes the migrations failed.
#[derive(Debug, thiserror::Error)]
pub enum MigrationLockError {
    #[error(transparent)]
    File(io::Error),
    #[error(transparent)]
    Advisory(#[from] sqlx::Error),
    #[error("the advisory lock was not held when it was released")]
    NotHeld,
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("cannot create the data directory {path}: {source}")]
    CreateDataDir { path: String, source: io::Error },
    #[error("cannot connect to {database}: {source}")]
    Connect {
        database: String,
        source: sqlx::Error,
    },
    #[error("cannot lock {database} for the migration: {source}")]
    MigrationLock {
        database: String,
        source: MigrationLockError,
    },
    #[error("cannot migrate {database}: {source}")]
    Migrate { database: String, source: DbErr },
    #[error("cannot {operation} {key}: {source}")]
    Query {
        operation: &'static str,
        key: String,
        source: DbErr,
    },
    #[error("cannot insert the store path {hash}: it exists already")]
    AlreadyExists { hash: String },
    #[error("cannot insert the store path {hash}: {source}")]
    InvalidPath { hash: String, source: InvalidRecord },
    #[error("cannot store the upload intent of {hash}: {source}")]
    InvalidIntent { hash: String, source: InvalidRecord },
    #[error("cannot {operation} {hash}: no such store path")]
    NotFound {
        operation: &'static str,
        hash: String,
    },
    #[error("cannot {operation} {name}: an active device named {name} exists already")]
    DeviceExists {
        operation: &'static str,
        name: String,
    },
    #[error("the database holds the device {name:?}, which is not a valid device name")]
    InvalidDeviceInDb { name: String },
    #[error("no device with the id {id}")]
    UnknownDevice { id: DeviceId },
    #[error("the device {id} is revoked")]
    DeviceRevoked { id: DeviceId },
    #[error("no token with the id {id}")]
    UnknownToken { id: TokenId },
    #[error("the token {id} is revoked")]
    TokenRevoked { id: TokenId },
    #[error("the database holds a token with the scope {value:?}, which is not a token scope")]
    InvalidScopeInDb { value: String },
    #[error("the database holds the user {name:?}, which is not a valid user name")]
    InvalidUserInDb { name: String },
    #[error("cannot change the admin flag of the user {name}: no such user")]
    UnknownUser { name: String },
    #[error("cannot add the service user {name}: a user of this name exists already")]
    ServiceUserExists { name: String },
    #[error("no admin token with the id {id}")]
    UnknownAdminToken { id: AdminTokenId },
    #[error("the admin token {id} is revoked")]
    AdminTokenRevoked { id: AdminTokenId },
    #[error("cannot create a user for {name}: every name `{name}-N` up to {limit} is taken")]
    NoFreeUserName { name: String, limit: u32 },
    #[error("cannot save the statistic {name}: its device name is empty")]
    EmptyStatisticDevice { name: String },
    #[error("cannot sum the stored bytes: invalid origin `{value}` in the database")]
    InvalidOrigin { value: String },
    #[error("store path {hash} has the invalid {column} `{value}` in the database")]
    InvalidStored {
        hash: String,
        column: &'static str,
        value: String,
    },
}

impl DbError {
    pub(crate) fn query(operation: &'static str, key: &str, source: DbErr) -> Self {
        Self::Query {
            operation,
            key: key.to_string(),
            source,
        }
    }
}
