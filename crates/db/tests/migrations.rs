use std::fs::{self, File};

use chrono::{TimeZone, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection};
use speichr_db::{Database, DbError, MigrationLockError, NewDeviceTokens, TokenHash, TokenScope};
use speichr_migration::{Migrator, MigratorTrait};
use speichr_settings::Secret;
use speichr_test_db::UnmigratedDb;

/// Connects `ATTEMPTS` times at once to the database, which migrates it on the
/// first connect, and fails the test if one connect fails.
async fn connect_concurrently(fresh: &UnmigratedDb) {
    const ATTEMPTS: usize = 4;
    let connects = (0..ATTEMPTS).map(|_| {
        let settings = fresh.settings.clone();
        tokio::spawn(async move { Database::connect(&settings).await.map(|_| ()) })
    });
    for connect in connects.collect::<Vec<_>>() {
        connect.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_concurrent_connects_to_a_fresh_database_all_succeed() {
    connect_concurrently(&UnmigratedDb::sqlite()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_concurrent_connects_to_a_fresh_database_all_succeed() {
    connect_concurrently(&UnmigratedDb::postgres().await).await;
}

fn lock_file(unmigrated: &UnmigratedDb) -> std::path::PathBuf {
    unmigrated
        .settings
        .local
        .data_dir
        .join("speichr.sqlite.migrate.lock")
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_connect_works_with_a_lock_file_the_user_cannot_write() {
    use std::os::unix::fs::PermissionsExt;

    let unmigrated = UnmigratedDb::sqlite();
    let lock_file = lock_file(&unmigrated);
    File::create(&lock_file).unwrap();
    fs::set_permissions(&lock_file, fs::Permissions::from_mode(0o444)).unwrap();

    Database::connect(&unmigrated.settings).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn sqlite_connect_gives_up_on_a_migration_that_never_ends() {
    let unmigrated = UnmigratedDb::sqlite();
    let held = File::create(lock_file(&unmigrated)).unwrap();
    held.lock().unwrap();

    let error = Database::connect(&unmigrated.settings)
        .await
        .err()
        .expect("the lock is held");

    let DbError::MigrationLock {
        database,
        source: MigrationLockError::File(source),
    } = &error
    else {
        panic!("expected a MigrationLock of the lock file, got {error}");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::TimedOut, "{error}");
    assert!(database.contains("speichr.sqlite"), "{error}");
}

/// The migrations before the one that moves the device tokens.
const MIGRATIONS_BEFORE_DEVICE_TOKENS: u32 = 6;

fn old_token_hash(n: u8) -> (TokenHash, String) {
    (
        TokenHash::from_bytes([n; 32]),
        format!("{n:02x}").repeat(32),
    )
}

fn database_url(fresh: &UnmigratedDb) -> String {
    let settings = &fresh.settings;
    if settings.postgresql.enabled {
        let pg = &settings.postgresql;
        let password = pg.pwd.as_ref().map_or_default(Secret::expose);
        format!(
            "postgres://{}:{password}@{}:{}/{}",
            pg.user, pg.address, pg.port.0, pg.db
        )
    } else {
        let file = settings.local.data_dir.join("speichr.sqlite");
        format!("sqlite://{}?mode=rwc", file.display())
    }
}

/// Builds the schema as the version before the device scopes left it and fills it the old way:
/// an active device that was used, one that was never used, a revoked one, and a push.
async fn old_database(fresh: &UnmigratedDb) -> DatabaseConnection {
    let url = database_url(fresh);
    let con = sea_orm::Database::connect(&url).await.unwrap();
    Migrator::up(&con, Some(MIGRATIONS_BEFORE_DEVICE_TOKENS))
        .await
        .unwrap();
    let devices = [
        (
            "used",
            1,
            "2027-01-15T08:00:00Z",
            Some("2027-02-01T09:30:00Z"),
            None,
        ),
        ("fresh", 2, "2027-01-16T08:00:00Z", None, None),
        (
            "revoked",
            3,
            "2027-01-17T08:00:00Z",
            None,
            Some("2027-01-20T08:00:00Z"),
        ),
    ];
    for (name, n, created, used, revoked) in devices {
        let (_, hex) = old_token_hash(n);
        let quote = |t: Option<&str>| t.map_or("NULL".to_string(), |t| format!("'{t}'"));
        con.execute_unprepared(&format!(
            "INSERT INTO device (name, token_hash, created_at, last_used_at, revoked_at) \
             VALUES ('{name}', '{hex}', '{created}', {}, {})",
            quote(used),
            quote(revoked),
        ))
        .await
        .unwrap();
    }
    con.execute_unprepared(
        "INSERT INTO push (device_id, root_hash, pushed_at) \
         SELECT id, 'abcdefghijklmnopqrstuvwxyz012345', '2027-02-01T09:00:00Z' \
         FROM device WHERE name = 'used'",
    )
    .await
    .unwrap();
    con
}

/// Only the SQLite migration rebuilds the table, so only it has a rerun path.
async fn rerun_sqlite_migration(fresh: &UnmigratedDb) {
    let con = sea_orm::Database::connect(&database_url(fresh))
        .await
        .unwrap();
    con.execute_unprepared("DELETE FROM seaql_migrations WHERE version LIKE '%device_tokens'")
        .await
        .unwrap();
    Migrator::up(&con, None)
        .await
        .expect("the migration can run again over its own result");
}

async fn existing_devices_keep_working_with_a_write_token(fresh: UnmigratedDb) {
    let time = |s: &str| Utc.from_utc_datetime(&s.parse::<chrono::NaiveDateTime>().unwrap());
    drop(old_database(&fresh).await);

    if !fresh.settings.postgresql.enabled {
        drop(Database::connect(&fresh.settings).await.unwrap());
        rerun_sqlite_migration(&fresh).await;
    }
    let db = Database::connect(&fresh.settings).await.unwrap();

    let used = db
        .find_device_by_token(&old_token_hash(1).0)
        .await
        .unwrap()
        .expect("the token of an active device is found");
    assert_eq!(used.scope, TokenScope::Write);
    assert_eq!(used.name.as_str(), "used");
    let fresh_device = db
        .find_device_by_token(&old_token_hash(2).0)
        .await
        .unwrap()
        .expect("the token of an unused device is found");
    assert_eq!(fresh_device.name.as_str(), "fresh");
    assert!(
        db.find_device_by_token(&old_token_hash(3).0)
            .await
            .unwrap()
            .is_none(),
        "a revoked device stays revoked"
    );
    let devices = db.list_devices().await.unwrap();
    let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["fresh", "revoked", "used"]);
    assert_eq!(devices[0].last_used_at, None);
    assert_eq!(devices[1].revoked_at, Some(time("2027-01-20T08:00:00")));
    assert_eq!(devices[2].created_at, time("2027-01-15T08:00:00"));
    assert_eq!(devices[2].last_used_at, Some(time("2027-02-01T09:30:00")));
    let revoked_tokens = db.tokens_of(devices[1].id).await.unwrap();
    assert_eq!(
        revoked_tokens[0].revoked_at,
        Some(time("2027-01-20T08:00:00")),
        "the token of a revoked device is revoked"
    );
    let tokens = db.tokens_of(used.device).await.unwrap();
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].scope, TokenScope::Write);
    assert_eq!(tokens[0].created_at, time("2027-01-15T08:00:00"));
    assert_eq!(tokens[0].revoked_at, None);
    let pushes = db.push_stats().await.unwrap();
    assert_eq!(
        pushes.get(&used.device).map(|p| p.count),
        Some(1),
        "the push of the device survives the rebuild of the table"
    );
    db.add_device(
        &"another".parse().unwrap(),
        &NewDeviceTokens {
            read: TokenHash::from_bytes([4 + 100; 32]),
            write: Some(old_token_hash(4).0),
        },
        time("2027-03-01T00:00:00"),
    )
    .await
    .unwrap();
    db.add_device(
        &"revoked".parse().unwrap(),
        &NewDeviceTokens {
            read: TokenHash::from_bytes([5 + 100; 32]),
            write: Some(old_token_hash(5).0),
        },
        time("2027-03-01T00:00:00"),
    )
    .await
    .expect("the index of active names still allows the name of a revoked device");
    assert!(
        db.add_device(
            &"used".parse().unwrap(),
            &NewDeviceTokens {
                read: TokenHash::from_bytes([6 + 100; 32]),
                write: Some(old_token_hash(6).0),
            },
            time("2027-03-01T00:00:00")
        )
        .await
        .is_err(),
        "the index of active names still refuses a second active device"
    );
}

#[tokio::test]
async fn sqlite_devices_of_the_old_schema_become_devices_with_a_write_token() {
    existing_devices_keep_working_with_a_write_token(UnmigratedDb::sqlite()).await;
}

#[tokio::test]
async fn postgres_devices_of_the_old_schema_become_devices_with_a_write_token() {
    existing_devices_keep_working_with_a_write_token(UnmigratedDb::postgres().await).await;
}

#[tokio::test]
async fn sqlite_enforces_foreign_keys_after_the_migration() {
    let fresh = UnmigratedDb::sqlite();
    let con = old_database(&fresh).await;
    Migrator::up(&con, None).await.unwrap();

    let result = con
        .execute_unprepared(
            "INSERT INTO device_token (device_id, scope, token_hash, created_at) \
             VALUES (9999, 'write', 'x', '2027-03-01T00:00:00Z')",
        )
        .await;

    assert!(result.is_err(), "a token of an unknown device is refused");
}
