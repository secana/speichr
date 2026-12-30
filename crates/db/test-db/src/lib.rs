//! Fresh databases for tests, migrated (`TestDb`) or not yet (`UnmigratedDb`):
//! a SQLite file in a temporary directory, or a new database on a PostgreSQL
//! server in a testcontainer.
//! Panics instead of returning errors, as a test cannot continue without them.

use std::any::Any;
use std::ops::Deref;

use speichr_db::Database;
use speichr_settings::Settings;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerRequest, GenericImage, ImageExt};

/// Pinned by tag and by the digest of the multi-arch index: the tag says what
/// it is, the digest makes it reproducible.
const POSTGRES_IMAGE: &str = "postgres";
const POSTGRES_TAG: &str =
    "18-alpine@sha256:0115267ab5a509022df9319c77be365cef335adb71556c75f60f5360ee247e71";
const POSTGRES_PORT: u16 = 5432;
const DB: &str = "speichr_test";
const USER: &str = "speichr";
const PASSWORD: &str = "speichr-test-password";

/// A database for one test, removed when dropped.
pub struct TestDb {
    // The pool closes its connections in the background; on Unix the directory
    // can be removed while they are open.
    db: Database,
    settings: Settings,
    // What keeps the database alive: its directory or its container
    _backing: Box<dyn Any>,
}

impl Deref for TestDb {
    type Target = Database;

    fn deref(&self) -> &Database {
        &self.db
    }
}

/// The settings of a database that nothing has migrated yet, and what keeps
/// it alive.
pub struct UnmigratedDb {
    pub settings: Settings,
    _backing: Box<dyn Any>,
}

impl UnmigratedDb {
    pub fn sqlite() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("speichr-test-db-")
            .tempdir()
            .expect("cannot create the temporary directory of the SQLite test database");
        let mut settings = Settings::default();
        settings.local.data_dir = dir.path().to_path_buf();
        Self {
            settings,
            _backing: Box::new(dir),
        }
    }

    pub async fn postgres() -> Self {
        let container = postgres_image()
            .start()
            .await
            .expect("cannot start the PostgreSQL container: is Docker running?");
        let port = container
            .get_host_port_ipv4(POSTGRES_PORT)
            .await
            .expect("cannot get the port of the PostgreSQL container");
        let settings = settings(&format!(
            "[postgresql]\nenabled = true\naddress = \"127.0.0.1\"\nport = {port}\n\
             db = \"{DB}\"\nuser = \"{USER}\"\npwd = \"{PASSWORD}\"\n"
        ));
        Self {
            settings,
            _backing: Box::new(container),
        }
    }

    async fn migrated(self) -> TestDb {
        TestDb {
            db: connect(&self.settings).await,
            settings: self.settings,
            _backing: self._backing,
        }
    }
}

impl TestDb {
    /// The settings that open this database, for a process of its own (the binary).
    pub const fn settings(&self) -> &Settings {
        &self.settings
    }

    pub async fn sqlite() -> Self {
        UnmigratedDb::sqlite().migrated().await
    }

    pub async fn postgres() -> Self {
        UnmigratedDb::postgres().await.migrated().await
    }
}

fn postgres_image() -> ContainerRequest<GenericImage> {
    GenericImage::new(POSTGRES_IMAGE, POSTGRES_TAG)
        .with_exposed_port(POSTGRES_PORT.tcp())
        // The server that initializes the database logs to stdout and then
        // stops; the one that serves logs to stderr
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_DB", DB)
        .with_env_var("POSTGRES_USER", USER)
        .with_env_var("POSTGRES_PASSWORD", PASSWORD)
}

fn settings(toml: &str) -> Settings {
    toml::from_str(toml).expect("the test settings are valid")
}

async fn connect(settings: &Settings) -> Database {
    Database::connect(settings)
        .await
        .expect("cannot open the test database")
}
