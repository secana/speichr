//! The daemon: the socket that the hook and the commands talk to, and the worker that uploads
//! the queue.

use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentError, AgentParts};
use crate::backoff::{Backoff, system_jitter};
use crate::clock::{Clock, SystemClock};
use crate::gcroots::GcRoots;
use crate::queue::{Queue, QueueError};
use crate::server_client::{ClientSetupError, ServerClient};
use crate::settings::{AgentSettings, SettingsError};
use crate::uploader::{UploadLimits, Uploader};
use crate::wire::{MAX_LINE_BYTES, Request, Response};

/// The longest the worker sleeps before it looks at the queue again.
const LONGEST_SLEEP: Duration = Duration::from_secs(60);
/// The wait after the queue database failed, so that a broken disk does not make a busy loop.
const DATABASE_RETRY: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Client(#[from] ClientSetupError),
    #[error("cannot listen on the socket {path}: {source}")]
    Socket { path: String, source: io::Error },
    #[error("cannot listen for SIGINT and SIGTERM: {0}")]
    Signals(io::Error),
    #[error("another daemon already listens on the socket {path}")]
    AlreadyRunning { path: String },
    #[error("{path} exists and is not a socket; remove it or choose another socket_path")]
    NotASocket { path: String },
}

/// What the tests replace: the clock and the jitter of the backoff.
#[derive(Clone)]
pub struct Runtime {
    pub clock: Arc<dyn Clock>,
    pub jitter: fn() -> f64,
    /// The longest request line a client may send
    pub max_line_bytes: u64,
}

impl Runtime {
    pub fn system() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            jitter: system_jitter,
            max_line_bytes: MAX_LINE_BYTES,
        }
    }
}

/// Reads the token and builds the agent from the settings: fails early naming the setting or
/// the file that is wrong.
pub fn build_agent(settings: &AgentSettings, runtime: Runtime) -> Result<Agent, DaemonError> {
    settings.validate()?;
    let client = ServerClient::from_settings(settings)?;
    let limits = UploadLimits {
        parallelism: settings.parallelism.0 as usize,
        batch_size: settings.batch_size.0 as usize,
    };
    Ok(Agent::new(AgentParts {
        queue: Queue::open(&settings.state_dir)?,
        gcroots: GcRoots::new(settings.gcroots_dir.clone()),
        uploader: Uploader::new(client, limits),
        clock: runtime.clock,
        backoff: Backoff::new(
            Duration::from_secs(settings.backoff_initial_seconds.0),
            Duration::from_secs(settings.backoff_max_seconds.0),
            runtime.jitter,
        ),
        batch_size: limits.batch_size,
    }))
}

/// A running daemon.
pub struct Daemon {
    agent: Arc<Agent>,
    socket_path: PathBuf,
    owns_socket: bool,
    server: JoinHandle<()>,
    worker: JoinHandle<()>,
}

impl Daemon {
    /// Builds the agent, listens on the socket (or takes the one that systemd passes) and starts
    /// the worker. A restart tries every queued path at once.
    pub async fn start(settings: &AgentSettings, runtime: Runtime) -> Result<Self, DaemonError> {
        Self::start_with(settings, runtime, PassedSockets::none()).await
    }

    /// Like [`Daemon::start`], taking the socket from `passed` when systemd passed one.
    pub async fn start_with(
        settings: &AgentSettings,
        runtime: Runtime,
        passed: PassedSockets,
    ) -> Result<Self, DaemonError> {
        let max_line_bytes = runtime.max_line_bytes;
        let agent = Arc::new(build_agent(settings, runtime)?);
        let (listener, owns_socket) = listen(&settings.socket_path, passed).await?;
        agent.retry_everything_now().await?;
        let server = tokio::spawn(accept_loop(listener, agent.clone(), max_line_bytes));
        let worker = tokio::spawn(work_loop(agent.clone()));
        Ok(Self {
            agent,
            socket_path: settings.socket_path.clone(),
            owns_socket,
            server,
            worker,
        })
    }

    pub const fn agent(&self) -> &Arc<Agent> {
        &self.agent
    }

    /// Stops the tasks and removes the socket file, unless systemd owns the socket.
    pub async fn shutdown(self) {
        self.server.abort();
        self.worker.abort();
        let _ = self.server.await;
        let _ = self.worker.await;
        if self.owns_socket
            && let Err(error) = tokio::fs::remove_file(&self.socket_path).await
        {
            tracing::warn!(path = %self.socket_path.display(), %error, "cannot remove the socket");
        }
    }
}

/// The sockets that systemd passed to the process (`LISTEN_FDS`), on Linux. They are read from the
/// environment once, in `main` before the threads of the runtime exist: reading the environment
/// is not sound while another thread may change it.
pub struct PassedSockets {
    #[cfg(target_os = "linux")]
    fds: listenfd::ListenFd,
}

impl PassedSockets {
    pub fn none() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            fds: listenfd::ListenFd::empty(),
        }
    }

    pub fn from_env() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            fds: listenfd::ListenFd::from_env(),
        }
    }

    /// The first passed socket, as a listener of the runtime.
    #[cfg(target_os = "linux")]
    fn take_listener(&mut self) -> io::Result<Option<UnixListener>> {
        let Some(listener) = self.fds.take_unix_listener(0)? else {
            return Ok(None);
        };
        listener.set_nonblocking(true)?;
        UnixListener::from_std(listener).map(Some)
    }
}

/// The socket that systemd passed, else a new one at `path`. The flag says whether the daemon
/// created it.
#[cfg_attr(not(target_os = "linux"), allow(unused_mut, unused_variables))]
async fn listen(
    path: &Path,
    mut passed: PassedSockets,
) -> Result<(UnixListener, bool), DaemonError> {
    let failed = |source| DaemonError::Socket {
        path: path.display().to_string(),
        source,
    };
    #[cfg(target_os = "linux")]
    if let Some(listener) = passed.take_listener().map_err(failed)? {
        tracing::info!("using the socket that systemd passed");
        return Ok((listener, false));
    }
    remove_stale_socket(path).await?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(failed)?;
    }
    let listener = UnixListener::bind(path).map_err(failed)?;
    restrict_to_owner(path).await.map_err(failed)?;
    Ok((listener, true))
}

async fn restrict_to_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await
}

/// Removes the file of a daemon that did not clean up. Refuses a live socket and other files.
async fn remove_stale_socket(path: &Path) -> Result<(), DaemonError> {
    let display = || path.display().to_string();
    match tokio::fs::symlink_metadata(path).await {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(DaemonError::Socket {
                path: display(),
                source,
            });
        }
        Ok(metadata) if !metadata.file_type().is_socket() => {
            return Err(DaemonError::NotASocket { path: display() });
        }
        Ok(_) => {}
    }
    if UnixStream::connect(path).await.is_ok() {
        return Err(DaemonError::AlreadyRunning { path: display() });
    }
    tokio::fs::remove_file(path)
        .await
        .map_err(|source| DaemonError::Socket {
            path: display(),
            source,
        })
}

async fn accept_loop(listener: UnixListener, agent: Arc<Agent>, max_line_bytes: u64) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let agent = agent.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve_connection(stream, &agent, max_line_bytes).await {
                        tracing::warn!(%error, "a client connection failed");
                    }
                });
            }
            Err(error) => {
                tracing::error!(%error, "cannot accept a connection");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Answers every request line of one connection with one line.
async fn serve_connection(
    stream: UnixStream,
    agent: &Agent,
    max_line_bytes: u64,
) -> io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).take(max_line_bytes);
    let mut line = String::new();
    loop {
        lines.set_limit(max_line_bytes);
        line.clear();
        let read = lines.read_line(&mut line).await?;
        if read == 0 {
            return Ok(());
        }
        let complete = line.ends_with('\n');
        let response = if complete {
            answer(&line, agent).await
        } else {
            Response::Error(format!(
                "a request must be one line of at most {max_line_bytes} bytes"
            ))
        };
        let mut reply = serde_json::to_vec(&response)?;
        reply.push(b'\n');
        write.write_all(&reply).await?;
        if !complete {
            // The rest of the line is still to come; there is no request boundary to resume at
            return Ok(());
        }
    }
}

async fn answer(line: &str, agent: &Agent) -> Response {
    let request: Request = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => return Response::Error(format!("invalid request: {error}")),
    };
    let result = match request {
        Request::Enqueue(paths) if paths.is_empty() => {
            return Response::Error("no paths to enqueue".to_string());
        }
        Request::Enqueue(paths) => agent
            .enqueue(&paths)
            .await
            .map(|()| Response::Queued(paths.len())),
        Request::Status => agent.status().await.map(Response::Status),
        Request::Wait(paths) => agent.wait(&paths).await.map(Response::Waited),
    };
    result.unwrap_or_else(|error| {
        tracing::error!(%error, "a request failed");
        Response::Error(error.to_string())
    })
}

/// Uploads what is due, then sleeps until a path is enqueued or the next one is due.
async fn work_loop(agent: Arc<Agent>) {
    loop {
        let pause = match agent.run_due().await {
            Ok(taken) if taken > 0 => continue,
            Ok(_) => agent
                .until_next_due()
                .await
                .map(|next| next.map_or(LONGEST_SLEEP, |wait| wait.min(LONGEST_SLEEP))),
            Err(error) => Err(error),
        };
        let pause = pause.unwrap_or_else(|error| {
            tracing::error!(%error, "the queue is not usable");
            DATABASE_RETRY
        });
        tokio::select! {
            () = agent.work_arrived() => {}
            () = tokio::time::sleep(pause) => {}
        }
    }
}

/// Runs the daemon until SIGINT or SIGTERM.
pub async fn run(settings: &AgentSettings, passed: PassedSockets) -> Result<(), DaemonError> {
    use tokio::signal::unix::{SignalKind, signal};

    let daemon = Daemon::start_with(settings, Runtime::system(), passed).await?;
    tracing::info!(socket = %settings.socket_path.display(), "the daemon is running");
    let signals = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    );
    match signals {
        (Ok(mut interrupt), Ok(mut terminate)) => {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
        }
        (Err(source), _) | (_, Err(source)) => {
            daemon.shutdown().await;
            return Err(DaemonError::Signals(source));
        }
    }
    tracing::info!("shutting down");
    daemon.shutdown().await;
    Ok(())
}
