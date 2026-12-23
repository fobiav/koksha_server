//! The scheduler: all periodic background tasks of the server.
//!
//! Scheduled and disappearing messages, federation retries, cleaning: everything is registered here
//! through [`Scheduler::every`] instead of having its own timer. The list of tasks is visible in
//! the log at startup.

use std::future::Future;
use std::time::Duration;

use tokio::task::JoinHandle;

#[derive(Default)]
pub struct Scheduler {
    jobs: Vec<(&'static str, JoinHandle<()>)>,
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs task `job` once in `period`. The first run is after `period`.
    pub fn every<F, Fut>(&mut self, name: &'static str, period: Duration, job: F)
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.every_after(name, period, period, job);
    }

    /// Like [`Scheduler::every`], but the first run is after `first`.
    pub fn every_after<F, Fut>(
        &mut self,
        name: &'static str,
        first: Duration,
        period: Duration,
        job: F,
    ) where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        tracing::info!(name, ?period, "background task");
        let handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + first, period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                job().await;
            }
        });
        self.jobs.push((name, handle));
    }

    /// Names of registered tasks.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.jobs.iter().map(|(n, _)| *n)
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        for (_, h) in &self.jobs {
            h.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn job_runs_periodically() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut s = Scheduler::new();
        let c = count.clone();
        s.every("test", Duration::from_secs(10), move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });
        tokio::time::sleep(Duration::from_secs(35)).await;
        assert_eq!(count.load(Ordering::SeqCst), 3);
        assert_eq!(s.names().collect::<Vec<_>>(), ["test"]);
    }

    #[tokio::test(start_paused = true)]
    async fn first_run_can_come_early() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut s = Scheduler::new();
        let c = count.clone();
        s.every_after(
            "test",
            Duration::from_secs(1),
            Duration::from_secs(100),
            move || {
                let c = c.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            },
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
