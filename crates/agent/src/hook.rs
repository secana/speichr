//! The post-build hook of Nix. A failing hook fails the build it runs for, so this code never
//! returns an error to its caller's exit status: [`run`] turns every failure into a one-line
//! warning. It is synchronous and small on purpose, because it runs after every build.

use std::any::Any;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use speichr_protocol::StorePath;

use crate::wire::{Request, Response};

/// How long the hook may take: to connect, and to connect, send and read the answer together.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub connect: Duration,
    pub total: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(1),
            total: Duration::from_secs(2),
        }
    }
}

/// Queues the paths of `OUT_PATHS` at the daemon behind `socket`. On any failure it prints a
/// warning to stderr; it never fails and never panics.
pub fn run(socket: &Path, out_paths: Option<&str>, timeouts: Timeouts) {
    let result = panic::catch_unwind(|| queue(socket, out_paths, timeouts))
        .unwrap_or_else(|payload| Err(panic_problem(payload.as_ref())));
    if let Err(problem) = result {
        eprintln!("speichr-agent hook: not queued: {problem}");
    }
}

/// The warning for a panic, with its message: the panic hook of the process is silent.
fn panic_problem(payload: &(dyn Any + Send)) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    format!("internal error: {message}")
}

/// The work of the hook; the error says why the paths were not queued.
pub fn queue(socket: &Path, out_paths: Option<&str>, timeouts: Timeouts) -> Result<(), String> {
    let paths = parse_out_paths(out_paths)?;
    let socket = PathBuf::from(socket);
    let (progress, events) = mpsc::channel();
    std::thread::spawn(move || {
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            send(&socket, &paths, timeouts.total, &progress)
        }));
        let result = result.unwrap_or_else(|payload| Err(panic_problem(payload.as_ref())));
        // The receiver is gone after a timeout; nobody waits for the answer then
        let _ = progress.send(Event::Done(result));
    });
    // A thread that still waits after a timeout ends with the process
    wait_for(&events, timeouts)
}

enum Event {
    Connected,
    Done(Result<(), String>),
}

/// Waits for the connection within `timeouts.connect` and for the answer within `timeouts.total`
/// of the start.
fn wait_for(events: &mpsc::Receiver<Event>, timeouts: Timeouts) -> Result<(), String> {
    let start = Instant::now();
    match events.recv_timeout(timeouts.connect) {
        Ok(Event::Done(result)) => return result,
        Ok(Event::Connected) => {}
        Err(_) => return Err(format!("no connection within {:?}", timeouts.connect)),
    }
    match events.recv_timeout(timeouts.total.saturating_sub(start.elapsed())) {
        Ok(Event::Done(result)) => result,
        Ok(Event::Connected) | Err(_) => Err(format!("no answer within {:?}", timeouts.total)),
    }
}

fn parse_out_paths(out_paths: Option<&str>) -> Result<Vec<StorePath>, String> {
    let paths = out_paths
        .unwrap_or_default()
        .split_whitespace()
        .map(|text| {
            text.parse::<StorePath>()
                .map_err(|e| format!("invalid OUT_PATHS: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() {
        return Err("OUT_PATHS is empty or not set".to_string());
    }
    Ok(paths)
}

fn send(
    socket: &Path,
    paths: &[StorePath],
    timeout: Duration,
    progress: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("cannot connect to {}: {e}", socket.display()))?;
    let _ = progress.send(Event::Connected);
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .map_err(|e| format!("cannot set the timeouts: {e}"))?;
    let mut request = serde_json::to_vec(&Request::Enqueue(paths.to_vec()))
        .map_err(|e| format!("cannot encode the request: {e}"))?;
    request.push(b'\n');
    stream
        .write_all(&request)
        .map_err(|e| format!("cannot send to {}: {e}", socket.display()))?;
    let mut answer = String::new();
    BufReader::new(stream)
        .read_line(&mut answer)
        .map_err(|e| format!("no answer from {}: {e}", socket.display()))?;
    match serde_json::from_str(&answer) {
        Ok(Response::Queued(_)) => Ok(()),
        Ok(Response::Error(message)) => Err(format!("the daemon refused the paths: {message}")),
        Ok(other) => Err(format!("unexpected answer of the daemon: {other:?}")),
        Err(e) => Err(format!("the daemon answered with something else: {e}")),
    }
}
