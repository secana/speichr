//! The upload queue in SQLite, in the state directory. It survives a restart of the daemon.
//!
//! `queue` has one row per root path that is not uploaded yet, `status` the time of the last
//! success and the last error. The schema is versioned with `PRAGMA user_version`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use speichr_protocol::StorePath;

use crate::backoff::Backoff;
use crate::wire::{LastError, StatusReport};

const SCHEMA_VERSION: i64 = 1;
const DATABASE_FILE: &str = "queue.db";
const LAST_SUCCESS: &str = "last_success_at";
const LAST_ERROR: &str = "last_error";
const LAST_ERROR_AT: &str = "last_error_at";

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("queue database {path}: cannot {action}: {source}")]
    Database {
        path: String,
        action: &'static str,
        source: rusqlite::Error,
    },
    #[error("cannot create the state directory {path}: {source}")]
    StateDir {
        path: String,
        source: std::io::Error,
    },
    #[error(
        "queue database {path} has the schema version {found}, this agent knows up to {SCHEMA_VERSION}"
    )]
    NewerSchema { path: String, found: i64 },
    #[error("queue database {path}: the database task failed: {source}")]
    Task {
        path: String,
        source: tokio::task::JoinError,
    },
    #[error("queue database {path}: `{value}` in the column `{column}` is not valid")]
    Corrupt {
        path: String,
        column: &'static str,
        value: String,
    },
}

#[derive(Clone)]
pub struct Queue {
    connection: Arc<Mutex<Connection>>,
    path: Arc<PathBuf>,
}

impl Queue {
    /// Opens the database in `state_dir`, which is created, and brings its schema up to date.
    pub fn open(state_dir: &Path) -> Result<Self, QueueError> {
        std::fs::create_dir_all(state_dir).map_err(|source| QueueError::StateDir {
            path: state_dir.display().to_string(),
            source,
        })?;
        let path = state_dir.join(DATABASE_FILE);
        let queue = Self {
            connection: Arc::new(Mutex::new(Connection::open(&path).map_err(|source| {
                QueueError::Database {
                    path: path.display().to_string(),
                    action: "open it",
                    source,
                }
            })?)),
            path: Arc::new(path),
        };
        queue.migrate()?;
        Ok(queue)
    }

    fn migrate(&self) -> Result<(), QueueError> {
        let mut connection = self.lock();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|source| self.error("read the schema version", source))?;
        if version > SCHEMA_VERSION {
            return Err(QueueError::NewerSchema {
                path: self.path.display().to_string(),
                found: version,
            });
        }
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        let create = |transaction: &Transaction<'_>| -> rusqlite::Result<()> {
            transaction.execute_batch(
                "CREATE TABLE queue (
                     root TEXT PRIMARY KEY,
                     enqueued_at INTEGER NOT NULL,
                     attempts INTEGER NOT NULL DEFAULT 0,
                     next_attempt_at INTEGER NOT NULL,
                     last_error TEXT
                 ) STRICT;
                 CREATE TABLE status (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;",
            )?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)
        };
        connection
            .transaction()
            .and_then(|transaction| {
                create(&transaction)?;
                transaction.commit()
            })
            .map_err(|source| self.error("create the schema", source))
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // Every statement is atomic, so a connection is valid even if a holder panicked
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn error(&self, action: &'static str, source: rusqlite::Error) -> QueueError {
        QueueError::Database {
            path: self.path.display().to_string(),
            action,
            source,
        }
    }

    /// Runs `work` on a blocking thread with the connection.
    async fn run<T: Send + 'static>(
        &self,
        action: &'static str,
        work: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, QueueError> {
        let queue = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = queue.lock();
            work(&mut connection).map_err(|source| queue.error(action, source))
        })
        .await
        .map_err(|source| QueueError::Task {
            path: self.path.display().to_string(),
            source,
        })?
    }

    /// Adds the roots; a root that is queued already keeps its row and is due now.
    pub async fn enqueue(&self, roots: &[StorePath], now: DateTime<Utc>) -> Result<(), QueueError> {
        let roots = texts(roots);
        self.run("add the paths", move |connection| {
            let transaction = connection.transaction()?;
            {
                let mut insert = transaction.prepare(
                    "INSERT INTO queue (root, enqueued_at, next_attempt_at) VALUES (?1, ?2, ?2)
                     ON CONFLICT (root) DO UPDATE SET
                         next_attempt_at = MIN(next_attempt_at, excluded.next_attempt_at)",
                )?;
                for root in &roots {
                    insert.execute(params![root, millis(now)])?;
                }
            }
            transaction.commit()
        })
        .await
    }

    /// The roots that are due at `now`, oldest first.
    pub async fn due(
        &self,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<StorePath>, QueueError> {
        let rows = self
            .run("read the due paths", move |connection| {
                let mut select = connection.prepare(
                    "SELECT root FROM queue WHERE next_attempt_at <= ?1
                     ORDER BY enqueued_at, root LIMIT ?2",
                )?;
                select
                    .query_map(params![millis(now), limit as i64], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .await?;
        self.parse_roots(rows)
    }

    /// The time the first queued root is due, if any is queued.
    pub async fn next_due(&self) -> Result<Option<DateTime<Utc>>, QueueError> {
        let next = self
            .run("read the next attempt", |connection| {
                connection.query_row("SELECT MIN(next_attempt_at) FROM queue", [], |row| {
                    row.get::<_, Option<i64>>(0)
                })
            })
            .await?;
        next.map(|millis| self.time("next_attempt_at", millis))
            .transpose()
    }

    /// The roots among `roots` that are still queued.
    pub async fn queued(&self, roots: &[StorePath]) -> Result<Vec<StorePath>, QueueError> {
        let wanted = texts(roots);
        let rows = self
            .run("look up the paths", move |connection| {
                let mut select = connection.prepare("SELECT 1 FROM queue WHERE root = ?1")?;
                let mut queued = Vec::new();
                for root in wanted {
                    if select.exists(params![root])? {
                        queued.push(root);
                    }
                }
                Ok(queued)
            })
            .await?;
        self.parse_roots(rows)
    }

    /// The roots are uploaded: removes them and notes the success.
    pub async fn complete(
        &self,
        roots: &[StorePath],
        now: DateTime<Utc>,
    ) -> Result<(), QueueError> {
        let roots = texts(roots);
        self.run("remove the uploaded paths", move |connection| {
            let transaction = connection.transaction()?;
            remove(&transaction, &roots)?;
            set_status(&transaction, LAST_SUCCESS, &millis(now).to_string())?;
            transaction.commit()
        })
        .await
    }

    /// The attempt failed and will be repeated: counts it and schedules the next one with the
    /// backoff, per root by its own number of attempts.
    pub async fn record_failure(
        &self,
        roots: &[StorePath],
        failure: &Failure<'_>,
    ) -> Result<(), QueueError> {
        let roots = texts(roots);
        let message = failure.message.to_string();
        let backoff = failure.backoff;
        let longest = failure.longest;
        let now = failure.now;
        self.run("record the failed attempt", move |connection| {
            let transaction = connection.transaction()?;
            {
                let mut attempts =
                    transaction.prepare("SELECT attempts FROM queue WHERE root = ?1")?;
                let mut update = transaction.prepare(
                    "UPDATE queue SET attempts = ?2, next_attempt_at = ?3, last_error = ?4
                     WHERE root = ?1",
                )?;
                for root in &roots {
                    let previous: Option<i64> = attempts
                        .query_row(params![root], |row| row.get(0))
                        .optional()?;
                    let attempt = previous.map_or(1, |n| n.saturating_add(1));
                    let wait = if longest {
                        backoff.max()
                    } else {
                        backoff.delay(u32::try_from(attempt).unwrap_or(u32::MAX))
                    };
                    let next = now + TimeDelta::from_std(wait).unwrap_or(TimeDelta::MAX);
                    update.execute(params![root, attempt, millis(next), message])?;
                }
            }
            note_error(&transaction, &message, now)?;
            transaction.commit()
        })
        .await
    }

    /// The roots cannot be uploaded and are not tried again: removes them and notes the error.
    pub async fn give_up(
        &self,
        roots: &[StorePath],
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QueueError> {
        let roots = texts(roots);
        let message = message.to_string();
        self.run("remove the failed paths", move |connection| {
            let transaction = connection.transaction()?;
            remove(&transaction, &roots)?;
            note_error(&transaction, &message, now)?;
            transaction.commit()
        })
        .await
    }

    /// Makes every root due at `now`, for a fresh start of the daemon.
    pub async fn make_all_due(&self, now: DateTime<Utc>) -> Result<(), QueueError> {
        self.run("reset the waits", move |connection| {
            connection
                .execute(
                    "UPDATE queue SET next_attempt_at = ?1 WHERE next_attempt_at > ?1",
                    params![millis(now)],
                )
                .map(|_| ())
        })
        .await
    }

    pub async fn status(&self) -> Result<StatusReport, QueueError> {
        let (length, oldest, success, error, error_at) = self
            .run("read the status", |connection| {
                let (length, oldest) = connection.query_row(
                    "SELECT COUNT(*), MIN(enqueued_at) FROM queue",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
                )?;
                let status = |key| -> rusqlite::Result<Option<String>> {
                    connection
                        .query_row("SELECT value FROM status WHERE key = ?1", [key], |row| {
                            row.get(0)
                        })
                        .optional()
                };
                Ok((
                    length,
                    oldest,
                    status(LAST_SUCCESS)?,
                    status(LAST_ERROR)?,
                    status(LAST_ERROR_AT)?,
                ))
            })
            .await?;
        let timestamp = |column: &'static str, text: Option<String>| {
            text.map(|text| {
                let millis = text
                    .parse::<i64>()
                    .map_err(|_| self.corrupt(column, &text))?;
                self.time(column, millis)
            })
            .transpose()
        };
        let last_error = match (error, timestamp(LAST_ERROR_AT, error_at)?) {
            (Some(message), Some(at)) => Some(LastError { at, message }),
            _ => None,
        };
        Ok(StatusReport {
            queue_length: u64::try_from(length).unwrap_or_default(),
            oldest_enqueued_at: oldest
                .map(|millis| self.time("enqueued_at", millis))
                .transpose()?,
            last_success_at: timestamp(LAST_SUCCESS, success)?,
            last_error,
        })
    }

    fn parse_roots(&self, rows: Vec<String>) -> Result<Vec<StorePath>, QueueError> {
        rows.into_iter()
            .map(|text| text.parse().map_err(|_| self.corrupt("root", &text)))
            .collect()
    }

    fn time(&self, column: &'static str, millis: i64) -> Result<DateTime<Utc>, QueueError> {
        DateTime::from_timestamp_millis(millis)
            .ok_or_else(|| self.corrupt(column, &millis.to_string()))
    }

    fn corrupt(&self, column: &'static str, value: &str) -> QueueError {
        QueueError::Corrupt {
            path: self.path.display().to_string(),
            column,
            value: value.to_string(),
        }
    }
}

/// How an attempt failed and when the next one may start.
pub struct Failure<'a> {
    pub message: &'a str,
    pub now: DateTime<Utc>,
    pub backoff: Backoff,
    /// Wait the longest time of the backoff, whatever the number of attempts.
    pub longest: bool,
}

fn texts(roots: &[StorePath]) -> Vec<String> {
    roots.iter().map(ToString::to_string).collect()
}

fn remove(transaction: &Transaction<'_>, roots: &[String]) -> rusqlite::Result<()> {
    let mut delete = transaction.prepare("DELETE FROM queue WHERE root = ?1")?;
    for root in roots {
        delete.execute(params![root])?;
    }
    Ok(())
}

fn note_error(
    transaction: &Transaction<'_>,
    message: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    set_status(transaction, LAST_ERROR, message)?;
    set_status(transaction, LAST_ERROR_AT, &millis(now).to_string())
}

fn set_status(transaction: &Transaction<'_>, key: &str, value: &str) -> rusqlite::Result<()> {
    transaction
        .execute(
            "INSERT INTO status (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map(|_| ())
}

fn millis(time: DateTime<Utc>) -> i64 {
    time.timestamp_millis()
}
