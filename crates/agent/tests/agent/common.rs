//! What the tests of the agent share: a directory with the paths of one agent, real store paths
//! made with the `nix` CLI, and `nix store verify` against a test server.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};

use speichr::testing::TestServer;
use speichr_agent::settings::AgentSettings;
use speichr_protocol::StorePath;
use tempfile::TempDir;
use tokio::process::Command;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// What `nix` needs from the environment; everything else is cleared, so that the configuration
/// of the user does not leak in.
const INHERITED_ENV: [&str; 5] = [
    "PATH",
    "TMPDIR",
    "NIX_REMOTE",
    "NIX_SSL_CERT_FILE",
    "SSL_CERT_FILE",
];

/// The directories and the token file of one agent, below a temporary directory.
pub(crate) struct Fixture {
    dir: TempDir,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn gcroots(&self) -> PathBuf {
        self.path("gcroots")
    }

    /// Settings that point to `server_url` with `token`, and to directories of this fixture.
    pub(crate) fn settings(&self, server_url: &str, token: &str) -> AgentSettings {
        let token_file = self.path("token");
        std::fs::write(&token_file, format!("{token}\n")).expect("a writable token file");
        AgentSettings {
            server_url: Some(server_url.to_string()),
            token_file: Some(token_file),
            socket_path: self.path("agent.sock"),
            state_dir: self.path("state"),
            gcroots_dir: self.gcroots(),
            ..AgentSettings::default()
        }
    }

    /// The settings of a server whose device `name` was just added.
    pub(crate) async fn settings_for(&self, server: &TestServer, name: &str) -> AgentSettings {
        let token = server.add_device(name).await;
        self.settings(&server.url(), token.expose())
    }
}

/// A URL that nobody listens on: the port was free a moment ago.
pub(crate) fn closed_server_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("a bound address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// The `speichr-agent` binary with the paths of the settings as flags.
pub(crate) fn agent_command(settings: &AgentSettings) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_speichr-agent"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default());
    command.arg("--socket-path").arg(&settings.socket_path);
    if let Some(url) = &settings.server_url {
        command.arg("--server-url").arg(url);
    }
    if let Some(token_file) = &settings.token_file {
        command.arg("--token-file").arg(token_file);
    }
    command
}

fn nix(home: &Path) -> Command {
    let mut command = Command::new("nix");
    command.env_clear();
    for name in INHERITED_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env(
            "NIX_CONFIG",
            "experimental-features = nix-command\nsubstituters =\n",
        );
    command
}

/// A new path in the store of this machine, made with `nix store add-file`: its content is
/// unique, so no server has it.
pub(crate) async fn new_store_path() -> StorePath {
    new_store_path_of_size(0).await
}

/// Like [`new_store_path`] with `padding` extra bytes of content, for a NAR above a small limit.
pub(crate) async fn new_store_path_of_size(padding: usize) -> StorePath {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let number = COUNTER.fetch_add(1, Ordering::Relaxed);
    let file = dir.path().join("speichr-agent-test.txt");
    std::fs::write(
        &file,
        format!(
            "speichr agent test {} {number} {:?}\n{}",
            std::process::id(),
            std::time::SystemTime::now(),
            "x".repeat(padding)
        ),
    )
    .expect("a writable file");
    let output = nix(dir.path())
        .args(["store", "add-file"])
        .arg(&file)
        .output()
        .await
        .expect("nix is on the PATH");
    assert!(
        output.status.success(),
        "nix store add-file failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 output")
        .trim()
        .parse()
        .expect("nix prints a store path")
}

/// A new path in the store whose content refers to `dependency`, so that its closure has two
/// paths. `builtins.toFile` records the reference without building anything.
pub(crate) async fn new_store_path_referencing(dependency: &StorePath) -> StorePath {
    let home = tempfile::tempdir().expect("a temporary directory");
    let number = COUNTER.fetch_add(1, Ordering::Relaxed);
    let expression = format!(
        "builtins.toFile \"speichr-agent-test-{number}\" \"refers to ${{builtins.storePath {dependency}}} {number} {}\"",
        std::process::id()
    );
    let output = nix(home.path())
        .args(["eval", "--impure", "--raw", "--expr", &expression])
        .output()
        .await
        .expect("nix is on the PATH");
    assert!(
        output.status.success(),
        "nix eval failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 output")
        .trim()
        .parse()
        .expect("nix prints a store path")
}

/// Removes `path` from the store, as a garbage collection would: the test's GC roots are plain
/// links that Nix does not know.
pub(crate) async fn delete_store_path(path: &StorePath) {
    let home = tempfile::tempdir().expect("a temporary directory");
    let output = nix(home.path())
        .args(["store", "delete"])
        .arg(path.to_string())
        .output()
        .await
        .expect("nix is on the PATH");
    assert!(
        output.status.success(),
        "nix store delete failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `nix store verify` of `path` against the server, which checks the NAR and the signature
/// against the server's key.
pub(crate) async fn verify_on_server(server: &TestServer, path: &StorePath) -> Output {
    let home = tempfile::tempdir().expect("a temporary directory");
    nix(home.path())
        .args(["store", "verify", "--store", &server.url()])
        .args(["--trusted-public-keys", &server.public_key().to_string()])
        .arg(path.to_string())
        .output()
        .await
        .expect("nix is on the PATH")
}
