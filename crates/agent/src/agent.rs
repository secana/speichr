//! The work of the daemon: take paths into the queue, upload the due ones with backoff, and tell
//! the callers that wait for a path how it ended.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use speichr_protocol::StorePath;
use tokio::sync::{Notify, watch};

use crate::backoff::Backoff;
use crate::clock::Clock;
use crate::gcroots::GcRoots;
use crate::queue::{Failure, Queue, QueueError};
use crate::uploader::{PushError, Uploader};
use crate::wire::{Outcome, RootOutcome, StatusReport};

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error("cannot protect the paths from the garbage collection: {0}")]
    GcRoot(std::io::Error),
}

pub struct AgentParts {
    pub queue: Queue,
    pub gcroots: GcRoots,
    pub uploader: Uploader,
    pub clock: Arc<dyn Clock>,
    pub backoff: Backoff,
    /// Roots per attempt
    pub batch_size: usize,
}

/// The most failures that are remembered for callers that wait; the oldest go first.
const MAX_REMEMBERED_FAILURES: usize = 1000;

/// The reasons why roots failed for good, oldest first.
#[derive(Default)]
struct Failures {
    reasons: HashMap<StorePath, String>,
    order: VecDeque<StorePath>,
}

impl Failures {
    fn insert(&mut self, root: &StorePath, reason: &str) {
        self.remove(root);
        self.reasons.insert(root.clone(), reason.to_string());
        self.order.push_back(root.clone());
        while self.order.len() > MAX_REMEMBERED_FAILURES {
            if let Some(oldest) = self.order.pop_front() {
                self.reasons.remove(&oldest);
            }
        }
    }

    fn remove(&mut self, root: &StorePath) {
        if self.reasons.remove(root).is_some() {
            self.order.retain(|queued| queued != root);
        }
    }

    fn get(&self, root: &StorePath) -> Option<&String> {
        self.reasons.get(root)
    }
}

pub struct Agent {
    parts: AgentParts,
    /// Roots that failed for good, with the reason, for the callers that wait
    failed: Mutex<Failures>,
    work: Notify,
    attempts: watch::Sender<u64>,
}

impl Agent {
    pub fn new(parts: AgentParts) -> Self {
        Self {
            parts,
            failed: Mutex::default(),
            work: Notify::new(),
            attempts: watch::channel(0).0,
        }
    }

    /// Protects the paths from the garbage collection and queues them. Fails, queueing nothing,
    /// when a path is not in the store.
    pub async fn enqueue(&self, roots: &[StorePath]) -> Result<(), AgentError> {
        self.parts
            .gcroots
            .add(roots)
            .await
            .map_err(AgentError::GcRoot)?;
        // Before the rows exist: a `wait` must not find the reason of an earlier failure
        self.forget_failures(roots);
        self.parts
            .queue
            .enqueue(roots, self.parts.clock.now())
            .await?;
        self.work.notify_one();
        Ok(())
    }

    pub async fn status(&self) -> Result<StatusReport, AgentError> {
        Ok(self.parts.queue.status().await?)
    }

    /// Uploads the roots that are due. Returns how many it took.
    pub async fn run_due(&self) -> Result<usize, AgentError> {
        let now = self.parts.clock.now();
        let due = self.parts.queue.due(now, self.parts.batch_size).await?;
        if due.is_empty() {
            return Ok(0);
        }
        self.attempt(&due).await?;
        Ok(due.len())
    }

    /// Pushes the roots together. When that fails for good, because one of them is not in the
    /// store or the server refuses one, each is pushed alone, so that only the root at fault is
    /// dropped.
    async fn attempt(&self, roots: &[StorePath]) -> Result<(), AgentError> {
        let result = self.parts.uploader.push(roots).await;
        let outcome = match result {
            Err(error) if roots.len() > 1 && error.is_permanent() => {
                for root in roots {
                    let result = self.parts.uploader.push(std::slice::from_ref(root)).await;
                    self.settle(std::slice::from_ref(root), result).await?;
                }
                return Ok(());
            }
            result => result,
        };
        self.settle(roots, outcome).await
    }

    async fn settle(
        &self,
        roots: &[StorePath],
        result: Result<(), PushError>,
    ) -> Result<(), AgentError> {
        let now = self.parts.clock.now();
        match result {
            Ok(()) => {
                tracing::info!(paths = roots.len(), "uploaded");
                // A path that failed before and is uploaded now has no failure to report
                self.forget_failures(roots);
                self.parts.queue.complete(roots, now).await?;
                self.remove_gc_roots(roots).await;
            }
            Err(error) if error.is_permanent() => {
                let message = error.to_string();
                tracing::error!(paths = roots.len(), %message, "giving up on the paths");
                // Before the rows go: a `wait` that sees them gone must find the reason
                self.remember_failure(roots, &message);
                self.parts.queue.give_up(roots, &message, now).await?;
                self.remove_gc_roots(roots).await;
            }
            Err(error) => {
                let message = error.to_string();
                if error.is_unauthorized() {
                    tracing::error!("the server rejected the device token; check the token file");
                } else {
                    tracing::warn!(paths = roots.len(), %message, "upload failed, will retry");
                }
                let failure = Failure {
                    message: &message,
                    now,
                    backoff: self.parts.backoff,
                    longest: error.is_unauthorized(),
                };
                self.parts.queue.record_failure(roots, &failure).await?;
            }
        }
        self.attempts.send_modify(|count| *count += 1);
        Ok(())
    }

    fn forget_failures(&self, roots: &[StorePath]) {
        let mut failed = self.failed();
        for root in roots {
            failed.remove(root);
        }
    }

    fn remember_failure(&self, roots: &[StorePath], message: &str) {
        let mut failed = self.failed();
        for root in roots {
            failed.insert(root, message);
        }
    }

    async fn remove_gc_roots(&self, roots: &[StorePath]) {
        if let Err(error) = self.parts.gcroots.remove(roots).await {
            tracing::warn!(%error, "a GC root stays; remove it by hand");
        }
    }

    /// How long until the next queued path is due; `None` when nothing is queued.
    pub async fn until_next_due(&self) -> Result<Option<Duration>, AgentError> {
        let next = self.parts.queue.next_due().await?;
        let now = self.parts.clock.now();
        Ok(next.map(|next| (next - now).to_std().unwrap_or_default()))
    }

    /// Resolves when an enqueue wants the worker to look at the queue.
    pub async fn work_arrived(&self) {
        self.work.notified().await;
    }

    /// Makes every queued path due, for a fresh start of the daemon.
    pub async fn retry_everything_now(&self) -> Result<(), AgentError> {
        Ok(self
            .parts
            .queue
            .make_all_due(self.parts.clock.now())
            .await?)
    }

    /// Answers when no root is queued any more: each is uploaded or failed for good.
    pub async fn wait(&self, roots: &[StorePath]) -> Result<Vec<RootOutcome>, AgentError> {
        let mut attempts = self.attempts.subscribe();
        loop {
            if self.parts.queue.queued(roots).await?.is_empty() {
                let failed = self.failed();
                return Ok(roots
                    .iter()
                    .map(|root| RootOutcome {
                        path: root.clone(),
                        outcome: failed
                            .get(root)
                            .map_or(Outcome::Uploaded, |reason| Outcome::Failed(reason.clone())),
                    })
                    .collect());
            }
            attempts.changed().await.expect(
                "the agent owns the sender of the attempt counter and this call borrows the agent",
            );
        }
    }

    fn failed(&self) -> std::sync::MutexGuard<'_, Failures> {
        // The map is valid after any insert or remove, even if a holder panicked
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
