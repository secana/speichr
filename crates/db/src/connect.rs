use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sea_orm::sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sea_orm::sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sea_orm::sqlx::{Connection, PgConnection, query, query_as};
use sea_orm::{DatabaseConnection, DbErr};
use speichr_migration::{Migrator, MigratorTrait};
use speichr_settings::{Postgresql, Settings};

use crate::{DbError, MigrationLockError};

const SQLITE_FILE: &str = "speichr.sqlite";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: u32 = 10;
/// How long a process waits for another one that migrates the same database.
const MIGRATION_LOCK_TIMEOUT: Duration = Duration::from_secs(60);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Key of the PostgreSQL advisory lock that serializes the migrations (ASCII
/// "SPEICHR").
const MIGRATION_ADVISORY_LOCK: i64 = 0x0053_5045_4943_4852;

/// The database the settings select, with the text that names it in errors.
pub(crate) enum Target<'a> {
    Sqlite(PathBuf),
    Postgres(&'a Postgresql),
}

impl<'a> Target<'a> {
    pub(crate) fn from_settings(settings: &'a Settings) -> Self {
        if settings.postgresql.enabled {
            Self::Postgres(&settings.postgresql)
        } else {
            Self::Sqlite(settings.local.data_dir.join(SQLITE_FILE))
        }
    }

    /// Names the database without its password.
    fn describe(&self) -> String {
        match self {
            Self::Sqlite(path) => format!("the SQLite database {}", path.display()),
            Self::Postgres(pg) => format!(
                "the PostgreSQL database {} on {}:{} as {}",
                pg.db, pg.address, pg.port, pg.user
            ),
        }
    }

    /// Connects and applies the pending migrations. Processes that do this
    /// at the same time on one database take turns.
    pub(crate) async fn connect_migrated(&self) -> Result<DatabaseConnection, DbError> {
        match self {
            Self::Sqlite(path) => self.migrate_sqlite(path).await,
            Self::Postgres(pg) => self.migrate_postgres(pg).await,
        }
    }

    async fn migrate_sqlite(&self, path: &Path) -> Result<DatabaseConnection, DbError> {
        create_parent_dir(path)?;
        let _lock = lock_sqlite(path)
            .await
            .map_err(|source| self.lock_error(source))?;
        let con = connect_sqlite(path)
            .await
            .map_err(|source| self.connect_error(source))?;
        Migrator::up(&con, None)
            .await
            .map_err(|source| self.migrate_error(source))?;
        Ok(con)
    }

    async fn migrate_postgres(&self, pg: &Postgresql) -> Result<DatabaseConnection, DbError> {
        let con = connect_postgres(pg)
            .await
            .map_err(|source| self.connect_error(source))?;
        let lock = lock_postgres(&con)
            .await
            .map_err(|source| self.lock_error(source))?;
        let migrated = Migrator::up(&con, None)
            .await
            .map_err(|source| self.migrate_error(source));
        if let Err(error) = unlock_postgres(lock).await {
            tracing::error!(database = %self.describe(), %error, "cannot release the migration lock");
        }
        migrated?;
        Ok(con)
    }

    fn lock_error(&self, source: MigrationLockError) -> DbError {
        DbError::MigrationLock {
            database: self.describe(),
            source,
        }
    }

    fn connect_error(&self, source: sea_orm::sqlx::Error) -> DbError {
        DbError::Connect {
            database: self.describe(),
            source,
        }
    }

    fn migrate_error(&self, source: DbErr) -> DbError {
        DbError::Migrate {
            database: self.describe(),
            source,
        }
    }
}

fn create_parent_dir(path: &Path) -> Result<(), DbError> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(dir).map_err(|source| DbError::CreateDataDir {
        path: dir.display().to_string(),
        source,
    })
}

async fn connect_sqlite(path: &Path) -> Result<DatabaseConnection, sea_orm::sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        // NORMAL, not sqlx's FULL: with WAL it keeps the database consistent and only risks the
        // last commits on a power loss, and it measured 70 percent more concurrent uploads
        // (`crates/speichr/examples/server_bench.rs`, target `many`). An upload whose row is lost
        // this way leaves its object behind, which the garbage collection finds through the
        // `pending_object` row of an earlier transaction; the other direction, a narinfo without
        // its object, stays impossible because the object is synced before the row is committed.
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(SQLITE_BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .connect_with(options)
        .await?;
    Ok(DatabaseConnection::from(pool))
}

async fn connect_postgres(pg: &Postgresql) -> Result<DatabaseConnection, sea_orm::sqlx::Error> {
    let mut options = PgConnectOptions::new()
        .host(&pg.address)
        .port(pg.port.0)
        .database(&pg.db)
        .username(&pg.user);
    if let Some(pwd) = &pg.pwd {
        options = options.password(pwd.expose());
    }
    let pool = PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .connect_with(options)
        .await?;
    Ok(DatabaseConnection::from(pool))
}

fn lock_file_error(lock_path: &Path, verb: &str, source: &io::Error) -> MigrationLockError {
    MigrationLockError::File(io::Error::new(
        source.kind(),
        format!("cannot {verb} {}: {source}", lock_path.display()),
    ))
}

/// An exclusive lock on a file next to the database, which the operating
/// system releases when the process ends. An existing file is opened read-only,
/// so that a user who cannot write it still locks it.
async fn lock_sqlite(database: &Path) -> Result<File, MigrationLockError> {
    let mut lock_path = database.as_os_str().to_owned();
    lock_path.push(".migrate.lock");
    let lock_path = PathBuf::from(lock_path);
    let file = open_lock_file(&lock_path)
        .map_err(|source| lock_file_error(&lock_path, "open", &source))?;
    let mut waited = Duration::ZERO;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(error)) => {
                return Err(lock_file_error(&lock_path, "lock", &error));
            }
            Err(TryLockError::WouldBlock) if waited >= MIGRATION_LOCK_TIMEOUT => {
                return Err(MigrationLockError::File(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "another process holds {} for more than {}s",
                        lock_path.display(),
                        MIGRATION_LOCK_TIMEOUT.as_secs()
                    ),
                )));
            }
            Err(TryLockError::WouldBlock) => {
                tokio::time::sleep(LOCK_POLL_INTERVAL).await;
                waited += LOCK_POLL_INTERVAL;
            }
        }
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            File::options().create(true).append(true).open(path)
        }
        opened => opened,
    }
}

/// Takes the advisory lock on a connection of its own, which ends with the
/// lock if the process dies.
async fn lock_postgres(con: &DatabaseConnection) -> Result<PgConnection, MigrationLockError> {
    let mut lock = con.get_postgres_connection_pool().acquire().await?.detach();
    query("SELECT set_config('lock_timeout', $1, false)")
        .bind(format!("{}ms", MIGRATION_LOCK_TIMEOUT.as_millis()))
        .execute(&mut lock)
        .await?;
    query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK)
        .execute(&mut lock)
        .await?;
    Ok(lock)
}

/// Releases the lock and closes its connection.
async fn unlock_postgres(mut lock: PgConnection) -> Result<(), MigrationLockError> {
    let (released,): (bool,) = query_as("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_ADVISORY_LOCK)
        .fetch_one(&mut lock)
        .await?;
    lock.close().await?;
    if !released {
        return Err(MigrationLockError::NotHeld);
    }
    Ok(())
}
