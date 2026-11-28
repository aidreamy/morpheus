//! Cancellation and serialization for desktop input.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

static DESKTOP_INPUT: Mutex<u64> = Mutex::new(0);

pub(super) struct DesktopLease(MutexGuard<'static, u64>);

impl DesktopLease {
    pub(super) fn generation(&self) -> u64 {
        *self.0
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    tool: &'static str,
    run: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelOnDrop(cancelled.clone());
    tokio::task::spawn_blocking(move || run(&cancelled))
        .await
        .map_err(|error| format!("{tool}: blocking task failed: {error}"))?
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) fn ensure_running(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("the desktop call was canceled before sending input".into())
    } else {
        Ok(())
    }
}

/// Keep the lease for the entire sequence, including UI transitions and
/// cleanup. Observation calls can still read the desktop during a wait.
pub(super) fn acquire(
    cancelled: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<DesktopLease, String> {
    loop {
        ensure_running(cancelled)?;
        let delay = deadline.map_or(Duration::from_millis(20), |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20))
        });
        if delay.is_zero() {
            return Err("the sequence timed out while waiting for desktop input".into());
        }
        let mut guard = match DESKTOP_INPUT.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(delay);
                continue;
            }
        };
        *guard = guard.wrapping_add(1);
        return Ok(DesktopLease(guard));
    }
}

pub(super) fn pause(cancelled: &AtomicBool, duration: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        ensure_running(cancelled)?;
        let remaining = duration.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}
