//! Per-job operation guard.
//!
//! Cancellation, reconciliation and output promotion all change the same job,
//! and two of them can arrive at the same time (Dashboard Cancel plus a worker
//! completion, or Reconcile double-clicked). One global lock would serialize
//! every image job in the app, so this keeps one lock per local job id instead:
//! different jobs stay fully concurrent, the same job's state-changing
//! operations run one at a time, and a second interactive request is refused
//! rather than queued behind a slow network call.
//!
//! The lock is held only for the duration of a closure. That keeps the API in
//! ordinary safe Rust — no `MutexGuard` is ever stored next to the `Arc` that
//! owns its mutex, so there is no lifetime extension and nothing to justify
//! with `unsafe`. The guard is released when the closure returns or unwinds.
//!
//! A poisoned mutex is recovered, not respected: the lock transmits ordering,
//! not data, so one panicking operation must never lock that job out for the
//! rest of the session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, TryLockError};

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
    // The registry holds only locks, but it must still not grow forever as jobs
    // come and go: entry counts above one mean some operation is using it.
    if map.len() > 512 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(job_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Run `body` while holding this job's lock, waiting for any operation already
/// in progress. Used by the worker, where promotion must finish rather than be
/// silently skipped.
pub fn with_job_lock<T>(job_id: &str, body: impl FnOnce() -> T) -> T {
    let lock = lock_for(job_id);
    let guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let result = body();
    drop(guard);
    result
}

/// Run `body` while holding this job's lock, or return `None` if another
/// operation on the same job is already running. Used by interactive commands,
/// where a duplicate request must be reported rather than queued.
pub fn try_with_job_lock<T>(job_id: &str, body: impl FnOnce() -> T) -> Option<T> {
    let lock = lock_for(job_id);
    let guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    let result = body();
    drop(guard);
    Some(result)
}

#[cfg(test)]
fn registry_len() -> usize {
    match registry().lock() {
        Ok(map) => map.len(),
        Err(poisoned) => poisoned.into_inner().len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    #[test]
    fn the_same_job_serializes_but_different_jobs_do_not() {
        let peak = Arc::new(AtomicUsize::new(0));
        let inside = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..3 {
            let (peak, inside, barrier) = (peak.clone(), inside.clone(), barrier.clone());
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                with_job_lock("job-a", || {
                    let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    inside.fetch_sub(1, Ordering::SeqCst);
                });
            }));
        }
        barrier.wait();
        // A different job is never blocked by job-a's in-flight operation.
        let other = try_with_job_lock("job-b", || 7);
        assert_eq!(other, Some(7), "another job must stay operable");
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "one job must never run two state-changing operations at once"
        );
    }

    #[test]
    fn a_second_interactive_operation_is_refused_not_queued() {
        let (tx, rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            with_job_lock("job-c", || {
                tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
        rx.recv().unwrap();
        assert_eq!(
            try_with_job_lock("job-c", || "second"),
            None,
            "a duplicate cancel or reconcile must not start a concurrent query"
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(
            try_with_job_lock("job-c", || "second"),
            Some("second"),
            "the lock is released again"
        );
    }

    #[test]
    fn the_lock_is_released_after_a_normal_error() {
        let failed: Result<(), &str> =
            try_with_job_lock("job-e", || Err("provider unreachable")).unwrap();
        assert!(failed.is_err());
        assert_eq!(try_with_job_lock("job-e", || "again"), Some("again"));
    }

    #[test]
    fn the_lock_is_released_when_an_operation_panics() {
        let failed =
            std::panic::catch_unwind(|| try_with_job_lock("job-d", || panic!("simulated failure")));
        assert!(failed.is_err());
        assert_eq!(
            try_with_job_lock("job-d", || "recovered"),
            Some("recovered"),
            "a panicking operation must not leave the job locked or poisoned forever"
        );
    }

    #[test]
    fn a_blocking_worker_waits_instead_of_skipping_promotion() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            with_job_lock("job-f", || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
        started_rx.recv().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let worker_order = order.clone();
        let worker = std::thread::spawn(move || {
            with_job_lock("job-f", || worker_order.lock().unwrap().push("promoted"));
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            order.lock().unwrap().is_empty(),
            "promotion must not run while a cancel holds the job"
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        worker.join().unwrap();
        assert_eq!(order.lock().unwrap().as_slice(), ["promoted"]);
    }

    #[test]
    fn the_registry_does_not_grow_without_bound() {
        for index in 0..900 {
            with_job_lock(&format!("job-{index}"), || ());
        }
        assert!(
            registry_len() <= 513,
            "idle job locks must be pruned, got {}",
            registry_len()
        );
    }
}
