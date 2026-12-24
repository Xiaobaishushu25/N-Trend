use std::{cell::RefCell, future::Future, time::Duration};

/// Nested wall-clock durations from one execution task. Parent phases
/// include the lock, strategy, persistence and broker time spent within them.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExecutionTimings {
    pub config_wait: Duration,
    pub identity_wait: Duration,
    pub yield_count: u64,
    pub yield_wait: Duration,
    pub yield_max: Duration,
    pub slice_cpu: Option<Duration>,
    pub comparison: Duration,
    pub candidates: Duration,
    pub drive_lock_wait: Duration,
    pub state_lock_wait: Duration,
    pub state_lock_hold: Duration,
    pub observe_quotes: Duration,
    pub strategy_handler: Duration,
    pub flush_quotes: Duration,
    pub drive_after_quotes: Duration,
    pub broker_requests: Duration,
    pub save_count: u64,
    pub save_total: Duration,
    pub sqlite_write: Duration,
    pub sqlite_commit: Duration,
}

pub(super) struct StateLockHold(std::time::Instant);

impl StateLockHold {
    pub(super) fn start() -> Self {
        Self(std::time::Instant::now())
    }
}

impl Drop for StateLockHold {
    fn drop(&mut self) {
        record(|timings| timings.state_lock_hold += self.0.elapsed());
    }
}

tokio::task_local! {
    static TIMINGS: RefCell<ExecutionTimings>;
}

impl ExecutionTimings {
    /// Collect nested execution timings for a single consumer cycle.
    pub async fn measure<F: Future>(operation: F) -> (F::Output, Self) {
        TIMINGS
            .scope(RefCell::new(Self::default()), async {
                let result = operation.await;
                (result, TIMINGS.with(|timings| *timings.borrow()))
            })
            .await
    }
}

pub(super) fn record(update: impl FnOnce(&mut ExecutionTimings)) {
    let _ = TIMINGS.try_with(|timings| update(&mut timings.borrow_mut()));
}

// Call only across synchronous work: Tokio can migrate a task at any await.
#[cfg(target_os = "linux")]
pub(super) fn thread_cpu() -> Option<Duration> {
    let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: on success clock_gettime initializes the entire timespec.
    unsafe {
        if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, ts.as_mut_ptr()) != 0 {
            return None;
        }
        let ts = ts.assume_init();
        Some(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }
}
#[cfg(not(target_os = "linux"))]
pub(super) fn thread_cpu() -> Option<Duration> {
    None
}
