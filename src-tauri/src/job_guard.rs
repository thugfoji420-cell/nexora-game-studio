//! Per-job operation guard.
//!
//! Cancellation, reconciliation and output promotion all change the same job,
//! and two of them can arrive from different commands at the same time
//! (Dashboard Cancel + a poll, or Reconcile clicked twice). A single global
//! mutex would serialize every image job in the app, so this keeps one lock per
//! local job id instead: independent jobs stay fully concurrent, the same job's
//! state-changing operations run one at a time, and a second interactive request
//! is refused rather than queued behind a slow network call.
//!
//! The guard is a plain `Mutex<()>`; dropping the returned [`Guard`] releases it
//! on every path, including `?` early returns and panics. It deliberately does
//! not persist: after a restart no operation is in flight, so a fresh lock is
//! exactly right.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

fn registry() -> &'static Mutex<HashMap<String, Arc<Mutex<()>>>> {
    static REGISTRY: std::sync::OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_for(job_id: &str) -> Arc<Mutex<()>> {
    let mut map = match registry().lock() {
        Ok(map) => map,
        Err(poisoned) => poisoned.into_inner(),
    };
    // Keep the map from growing without bound as jobs come and go.
    if map.len() > 512 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(job_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// A held per-job lock. Dropping it releases the lock.
pub struct Guard {
    // Dropped first by `Drop`: the mutex guard must never outlive the `Arc`
    // that owns the mutex it points at.
    held: Option<MutexGuard<'static, ()>>,
    _inner: Arc<Mutex<()>>,
    _job_id: String,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(guard) = self.held.take() {
            drop(guard);
        }
    }
}

/// Wait for exclusive use of this job. Used by the worker, where promotion must
/// finish rather than be silently skipped.
pub fn acquire(job_id: &str) -> Guard {
    let inner = lock_for(job_id);
    let held = match inner.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    // The lock lives inside an `Arc` held by this guard, so the borrow is valid
    // for as long as the guard exists.
    let held: MutexGuard<'static, ()> = unsafe { std::mem::transmute(held) };
    Guard {
        held: Some(held),
        _inner: inner,
        _job_id: job_id.to_string(),
    }
}

/// Take exclusive use of this job immediately, or report that another
/// interactive operation on the same job is already running.
pub fn try_acquire(job_id: &str) -> Option<Guard> {
    let inner = lock_for(job_id);
    let held = match inner.try_lock() {
        Ok(guard) => guard,
        // The previous operation panicked while holding the lock. It guards no
        // data (only ordering), so recovering is safe and the job must not be
        // locked out for the rest of the session.
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let held: MutexGuard<'static, ()> = unsafe { std::mem::transmute(held) };
    Some(Guard {
        held: Some(held),
        _inner: inner,
        _job_id: job_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn the_same_job_serializes_but_different_jobs_do_not() {
        let inside = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();

        for _ in 0..4 {
            let inside = inside.clone();
            let peak = peak.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _guard = acquire("job-a");
                let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(20));
                inside.fetch_sub(1, Ordering::SeqCst);
                tx.send(()).unwrap();
            });
        }
        // A different job is never blocked by job-a's operations.
        let other = try_acquire("job-b");
        assert!(other.is_some(), "another job must stay operable");
        drop(other);

        for _ in 0..4 {
            rx.recv().unwrap();
        }
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "one job must never run two state-changing operations at once"
        );
    }

    #[test]
    fn a_second_interactive_operation_is_refused_not_queued() {
        let held = acquire("job-c");
        assert!(
            try_acquire("job-c").is_none(),
            "a duplicate cancel or reconcile must not start a concurrent query"
        );
        drop(held);
        assert!(try_acquire("job-c").is_some(), "the lock is released again");
    }

    #[test]
    fn the_lock_is_released_when_an_operation_panics() {
        let failed = std::panic::catch_unwind(|| {
            let _guard = acquire("job-d");
            panic!("simulated failure");
        });
        assert!(failed.is_err());
        assert!(
            try_acquire("job-d").is_some(),
            "a failed operation must not keep the job locked forever"
        );
    }
}
