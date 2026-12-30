//! Jobs that run at a fixed period inside the server and stop with it.

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{self, Instant, MissedTickBehavior};
use tracing::error;

/// Runs one round of a job in a task of its own, so that a panic ends that round only.
async fn run(name: &'static str, round: impl Future<Output = ()> + Send + 'static) {
    if let Err(error) = tokio::spawn(round).await {
        error!(task = name, %error, "a background task failed; it runs again next period");
    }
}

/// The periodic jobs of a server. A job does its own error handling: it logs and returns, and
/// the next period runs it again.
pub(crate) struct Tasks {
    stop: watch::Sender<()>,
    handles: Vec<(&'static str, JoinHandle<()>)>,
}

impl Tasks {
    pub(crate) fn new() -> Self {
        Self {
            stop: watch::channel(()).0,
            handles: Vec::new(),
        }
    }

    /// Runs `job` every `period`, the first time one period from now. A round that panics is
    /// logged and does not stop the job. A run that takes longer than the period delays the next
    /// one instead of piling up.
    pub(crate) fn every<F, Fut>(&mut self, name: &'static str, period: Duration, job: F)
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut stop = self.stop.subscribe();
        let handle = tokio::spawn(async move {
            let mut ticker = time::interval_at(Instant::now() + period, period);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => run(name, job()).await,
                    // A change or a dropped sender both mean: stop
                    _ = stop.changed() => break,
                }
            }
        });
        self.handles.push((name, handle));
    }

    /// Lets the running jobs finish and stops them.
    pub(crate) async fn stop(self) {
        drop(self.stop);
        for (name, handle) in self.handles {
            if let Err(error) = handle.await {
                error!(task = name, %error, "a background task failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_job_runs_once_per_period_until_the_tasks_are_stopped() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let mut tasks = Tasks::new();
        tasks.every("count", Duration::from_secs(60), move || {
            let runs = Arc::clone(&counted);
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
            }
        });

        time::sleep(Duration::from_secs(190)).await;
        let running = runs.load(Ordering::SeqCst);
        tasks.stop().await;
        time::sleep(Duration::from_secs(600)).await;

        assert_eq!(running, 3, "at 60, 120 and 180 seconds, not at 0");
        assert_eq!(
            runs.load(Ordering::SeqCst),
            3,
            "nothing runs after the stop"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_job_that_panics_runs_again_in_the_next_period() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let mut tasks = Tasks::new();
        tasks.every("panic once", Duration::from_secs(60), move || {
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                assert!(!first, "the first run fails");
            }
        });

        time::sleep(Duration::from_secs(190)).await;
        tasks.stop().await;

        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }
}
