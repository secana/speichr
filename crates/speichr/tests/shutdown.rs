//! The real server binary: the access times that were not written yet reach the database when
//! the server shuts down gracefully.

mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::{Server, listening_port};
use speichr::testing::{FakeUpstream, UpstreamSpec};
use speichr_db::{Database, StoreHash};
use speichr_protocol::Compression;
use speichr_settings::Settings;

#[tokio::test]
async fn the_access_times_that_are_not_written_yet_are_flushed_at_a_graceful_shutdown() {
    let upstream = FakeUpstream::start().await;
    let path = upstream.add_path(UpstreamSpec::new(Compression::None));
    let hash = StoreHash::from(*path.store_path.hash());
    let data = tempfile::tempdir().expect("a temporary directory");
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_speichr"))
            .env_clear()
            .env("SPEICHR_UPSTREAM__URLS", upstream.url().as_str())
            .env(
                "SPEICHR_UPSTREAM__PUBLIC_KEYS",
                upstream.public_key().to_string(),
            )
            .arg("--local-data-dir")
            .arg(data.path())
            .args(["--local-port", "0", "serve"])
            .stderr(Stdio::piped())
            .spawn()
            .expect("speichr starts"),
    );
    let stderr = server.0.stderr.take().expect("a piped stderr");
    // The flush interval is a minute, so only the shutdown can write the access
    let port = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || listening_port(stderr)),
    )
    .await
    .expect("the server logs within 30 seconds that it listens")
    .expect("the reader finishes");
    let base = format!("http://127.0.0.1:{port}");
    reqwest::get(format!("{base}/{}.narinfo", path.store_path.hash()))
        .await
        .and_then(reqwest::Response::error_for_status)
        .expect("the narinfo is served");
    let nar = reqwest::get(format!("{base}/{}", path.narinfo.url))
        .await
        .and_then(reqwest::Response::error_for_status)
        .expect("the NAR is served");
    assert_eq!(nar.bytes().await.expect("the NAR body"), path.file);

    let terminated = Command::new("kill")
        .arg(server.0.id().to_string())
        .status()
        .expect("kill runs");
    assert!(terminated.success());
    assert!(server.0.wait().expect("the server stops").success());

    let mut settings = Settings::default();
    settings.local.data_dir = data.path().to_path_buf();
    let db = Database::connect(&settings)
        .await
        .expect("the database opens");
    let stored = db
        .get_path(&hash)
        .await
        .expect("the database answers")
        .expect("the path is stored");
    assert!(
        stored.last_access_at > stored.created_at,
        "an access recorded before the shutdown was written"
    );
}
