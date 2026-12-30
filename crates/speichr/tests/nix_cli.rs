//! A real `nix` substitutes from the server and verifies its signatures. Needs `nix` on `PATH`
//! (the dev shell and the CI runner have it).

use std::path::PathBuf;
use std::process::{Command, Output};

use speichr::testing::{FakeUpstream, Seed, SeededPath, TestServer, UpstreamSpec};
use speichr::{AnonymousReads, DeviceToken};
use speichr_db::TokenScope;
use speichr_protocol::{Compression, PublicKey, SecretKey};
use speichr_rustfs_testcontainer::RustFsContainer;
use speichr_settings::Settings;
use speichr_storage::{PartSize, Storage};
use speichr_test_db::TestDb;
use tempfile::TempDir;

/// What `nix` needs from the environment of the test: where to find itself and its tools, the
/// temporary directory, the daemon setting and the certificate files of the machine. Everything
/// else is cleared, so that the configuration of the user does not leak in.
const INHERITED_ENV: [&str; 5] = [
    "PATH",
    "TMPDIR",
    "NIX_REMOTE",
    "NIX_SSL_CERT_FILE",
    "SSL_CERT_FILE",
];

/// The `nix` command with a configuration of its own: the experimental `nix` command, no
/// substituters and only the given keys trusted, and caches below a temporary home.
struct Nix {
    home: TempDir,
}

impl Nix {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("a temporary directory"),
        }
    }

    /// Nix refuses a store below a symlink (`/tmp` on macOS).
    fn home(&self) -> PathBuf {
        self.home
            .path()
            .canonicalize()
            .expect("the temporary directory exists")
    }

    /// The store the substituted paths go to, a chroot store below the temporary home.
    fn store(&self) -> String {
        format!("local?root={}", self.home().join("store").display())
    }

    async fn run(&self, args: Vec<String>, trusted: &[PublicKey]) -> Output {
        self.run_with(args, trusted, "").await
    }

    /// Like [`Nix::run`], with more lines of `nix.conf`.
    async fn run_with(&self, args: Vec<String>, trusted: &[PublicKey], extra: &str) -> Output {
        let keys: Vec<String> = trusted.iter().map(ToString::to_string).collect();
        let config = format!(
            "experimental-features = nix-command\nsubstituters =\ntrusted-public-keys = {}\n{extra}",
            keys.join(" ")
        );
        let home = self.home();
        tokio::task::spawn_blocking(move || {
            let mut nix = Command::new("nix");
            nix.env_clear();
            for name in INHERITED_ENV {
                if let Some(value) = std::env::var_os(name) {
                    nix.env(name, value);
                }
            }
            nix.env("HOME", &home)
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("NIX_CONFIG", config)
                .args(args)
                .output()
                .expect("nix is on the PATH")
        })
        .await
        .expect("the nix task finishes")
    }

    /// `nix copy` of the seeded path from the server into the temporary store.
    async fn copy(&self, server: &TestServer, path: &SeededPath, trusted: &[PublicKey]) -> Output {
        self.run(
            args(&[
                "copy",
                "--from",
                &server.url(),
                "--to",
                &self.store(),
                &path.store_path.to_string(),
            ]),
            trusted,
        )
        .await
    }

    /// `nix copy` of the seeded path with a netrc file that holds `token` as the password for
    /// the host of the server.
    async fn copy_with_netrc(
        &self,
        server: &TestServer,
        path: &SeededPath,
        trusted: &[PublicKey],
        token: &str,
    ) -> Output {
        let netrc = self.home().join("netrc");
        std::fs::write(
            &netrc,
            format!("machine 127.0.0.1 login nix password {token}\n"),
        )
        .expect("the temporary home is writable");
        self.run_with(
            args(&[
                "copy",
                "--from",
                &server.url(),
                "--to",
                &self.store(),
                &path.store_path.to_string(),
            ]),
            trusted,
            &format!("netrc-file = {}\n", netrc.display()),
        )
        .await
    }

    /// `nix store verify` of the seeded path against the server.
    async fn verify(&self, server: &TestServer, path: &SeededPath, trusted: &PublicKey) -> Output {
        self.run(
            args(&[
                "store",
                "verify",
                "--store",
                &server.url(),
                "--trusted-public-keys",
                &trusted.to_string(),
                &path.store_path.to_string(),
            ]),
            &[],
        )
        .await
    }

    /// Where the path lies in the temporary store, if it was copied.
    fn copied_file(&self, path: &SeededPath) -> PathBuf {
        self.home()
            .join("store")
            .join(path.store_path.to_string().trim_start_matches('/'))
    }
}

fn args(args: &[&str]) -> Vec<String> {
    args.iter().map(ToString::to_string).collect()
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn other_key() -> PublicKey {
    SecretKey::generate("other-1")
        .expect("a valid key name")
        .public_key()
}

fn assert_in_store(nix: &Nix, path: &SeededPath) {
    let file = nix.copied_file(path);
    assert!(file.is_file(), "{} is not in the store", file.display());
}

/// Substitutes a plain and a zstd path with only the key of the server trusted.
async fn substitutes_seeded_paths(server: &TestServer) {
    let nix = Nix::new();
    let key = server.public_key();
    for compression in [Compression::None, Compression::Zstd] {
        let path = server.seed_own(Seed::new(compression)).await;

        let copied = nix.copy(server, &path, std::slice::from_ref(&key)).await;

        assert!(
            copied.status.success(),
            "{compression}: {}",
            describe(&copied)
        );
        assert_in_store(&nix, &path);
    }
}

#[tokio::test]
async fn nix_substitutes_paths_from_the_server_on_local_disk_and_sqlite() {
    let server = TestServer::start().await;

    substitutes_seeded_paths(&server).await;
}

#[tokio::test]
async fn nix_store_verify_accepts_the_signature_of_the_server_only_for_its_key() {
    let server = TestServer::start().await;
    let path = server.seed_own(Seed::new(Compression::Zstd)).await;
    let nix = Nix::new();

    let trusted = nix.verify(&server, &path, &server.public_key()).await;
    let untrusted = nix.verify(&server, &path, &other_key()).await;

    assert!(trusted.status.success(), "{}", describe(&trusted));
    assert!(!untrusted.status.success(), "{}", describe(&untrusted));
    assert!(
        String::from_utf8_lossy(&untrusted.stderr).contains("is untrusted"),
        "{}",
        describe(&untrusted)
    );
}

#[tokio::test]
async fn nix_substitutes_paths_from_the_server_on_s3_and_postgresql() {
    let rustfs = RustFsContainer::start()
        .await
        .expect("cannot start rustfs: is Docker running?");
    let settings: Settings =
        toml::from_str(&format!("[s3]\n{}", rustfs.s3_toml())).expect("valid S3 settings");
    let storage = Storage::s3(&settings.s3, PartSize::default()).expect("the S3 storage");
    let server = TestServer::builder()
        .storage(storage)
        .database(TestDb::postgres().await)
        .start()
        .await;

    substitutes_seeded_paths(&server).await;
}

#[tokio::test]
async fn nix_substitutes_a_path_that_only_the_upstream_has_and_trusts_only_the_upstream_key() {
    let upstream = FakeUpstream::start().await;
    let server = TestServer::builder().upstream(&upstream).start().await;
    let nix = Nix::new();
    let upstream_key = upstream.public_key();

    for (name, compression, stale) in [
        ("plain", Compression::None, false),
        ("zstd", Compression::Zstd, false),
        ("zstd with a stale FileSize", Compression::Zstd, true),
    ] {
        let mut spec = UpstreamSpec::new(compression);
        if stale {
            spec = spec.with_stale_file_info();
        }
        let path = upstream.add_path(spec);

        let copied = nix
            .copy(&server, &path, std::slice::from_ref(&upstream_key))
            .await;

        assert!(copied.status.success(), "{name}: {}", describe(&copied));
        // A broken first download that Nix retries still ends in success
        let stderr = String::from_utf8_lossy(&copied.stderr);
        assert!(
            !stderr.contains("unable to download") && !stderr.contains("retrying"),
            "{name}: {}",
            describe(&copied)
        );
        assert_in_store(&nix, &path);
        assert_eq!(upstream.nar_requests(&path), 1, "{name}");
    }
}

#[tokio::test]
async fn nix_verifies_and_substitutes_a_path_uploaded_over_http() {
    let server = TestServer::start().await;
    let token = server.add_device("laptop").await;
    let path = server.new_path(Seed::new(Compression::None), 0);
    let http = reqwest::Client::new();
    let missing = serde_json::to_string(&speichr_api::MissingRequest {
        paths: vec![path.path_info()],
    })
    .expect("the request serializes");

    let asked = http
        .post(format!("{}{}", server.url(), speichr_api::UPLOADS_MISSING))
        .bearer_auth(token.expose())
        .header("content-type", "application/json")
        .body(missing)
        .send()
        .await
        .expect("the server answers");
    let uploaded = http
        .put(format!(
            "{}{}",
            server.url(),
            speichr_api::upload_path(&path.store_path)
        ))
        .bearer_auth(token.expose())
        .header("content-type", speichr_api::NAR_CONTENT_TYPE)
        .body(path.nar.clone())
        .send()
        .await
        .expect("the server answers");

    assert!(asked.status().is_success(), "{}", asked.status());
    assert_eq!(uploaded.status(), 201);
    let nix = Nix::new();
    let key = server.public_key();
    let checked = nix.verify(&server, &path, &key).await;
    assert!(checked.status.success(), "{}", describe(&checked));
    let copied = nix.copy(&server, &path, std::slice::from_ref(&key)).await;
    assert!(copied.status.success(), "{}", describe(&copied));
    assert_in_store(&nix, &path);
}

#[tokio::test]
async fn nix_reads_with_a_read_token_from_a_netrc_file_and_a_wrong_token_fails_the_copy() {
    let server = TestServer::start().await;
    server.add_device("laptop").await;
    let token = server.add_token("laptop", TokenScope::Read).await;
    let key = server.public_key();
    let nix = Nix::new();
    let path = server.seed_own(Seed::new(Compression::Zstd)).await;

    let copied = nix
        .copy_with_netrc(&server, &path, std::slice::from_ref(&key), token.expose())
        .await;

    assert!(copied.status.success(), "{}", describe(&copied));
    assert_in_store(&nix, &path);
    // Anonymous reads also succeed, so `last_used_at` proves that Nix sent the netrc credentials.
    let devices = server.state().db().list_devices().await.unwrap();
    assert!(
        devices[0].last_used_at.is_some(),
        "the server saw the token"
    );

    let wrong = DeviceToken::generate().unwrap();
    let other = server.seed_own(Seed::new(Compression::None)).await;
    let refused_nix = Nix::new();
    let refused = refused_nix
        .copy_with_netrc(&server, &other, std::slice::from_ref(&key), wrong.expose())
        .await;

    // Nix does not fall back to an anonymous read: the 401 fails the copy
    assert!(!refused.status.success(), "{}", describe(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("HTTP error 401"),
        "{}",
        describe(&refused)
    );
    assert!(!refused_nix.copied_file(&other).exists());
}

#[tokio::test]
async fn with_anonymous_reads_refused_nix_reads_only_with_the_read_token_of_its_netrc_file() {
    let server = TestServer::builder()
        .anonymous_reads(AnonymousReads::Refused)
        .start()
        .await;
    server.add_device("laptop").await;
    let token = server.add_token("laptop", TokenScope::Read).await;
    let key = server.public_key();
    let path = server.seed_own(Seed::new(Compression::Zstd)).await;

    let anonymous_nix = Nix::new();
    let anonymous = anonymous_nix
        .copy(&server, &path, std::slice::from_ref(&key))
        .await;

    assert!(!anonymous.status.success(), "{}", describe(&anonymous));
    assert!(
        String::from_utf8_lossy(&anonymous.stderr).contains("HTTP error 401"),
        "{}",
        describe(&anonymous)
    );
    assert!(!anonymous_nix.copied_file(&path).exists());

    let nix = Nix::new();
    let copied = nix
        .copy_with_netrc(&server, &path, std::slice::from_ref(&key), token.expose())
        .await;

    assert!(copied.status.success(), "{}", describe(&copied));
    assert_in_store(&nix, &path);
}
