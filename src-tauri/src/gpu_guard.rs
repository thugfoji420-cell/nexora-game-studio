//! GPU arbitration between the Hunyuan3D server and A1111 on small-VRAM GPUs.
//!
//! On the reference 4 GB card, any Hunyuan generation dies with CUDA OOM while
//! A1111 holds ~2.5 GB. This module parks A1111 while generations run and
//! brings it back when the last generation finishes, so the two services stop
//! fighting over the GPU manually.
//!
//! Usage: `GenerationGuard::acquire()` at the top of a generation execution;
//! drop handles the release. Guards nest (batch queues hold one guard for the
//! whole batch), and A1111 is only relaunched when the last guard drops — and
//! only if A1111 was actually running when the first guard was acquired.

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::runtime_manager::RuntimeManager;

const A1111_RUNTIME_ID: &str = "automatic1111";
const A1111_PORT: u16 = 7860;
const MIN_RESTART_GAP_MS: u128 = 90_000;

struct GpuGuardContext {
    runtime_manager: Arc<RuntimeManager>,
}

static CTX: OnceLock<GpuGuardContext> = OnceLock::new();
static ACTIVE_GENERATIONS: AtomicU32 = AtomicU32::new(0);
/// Image generations run against A1111 and must never be parked, only
/// protected: the watchdog uses this to avoid restarting an engine that is
/// mid-generation (a restart kills the run and the job appears stuck).
static IMAGE_GENERATIONS: AtomicU32 = AtomicU32::new(0);
/// Jobs of any type currently executing. An idle-engine sweep must never run
/// while one of these is in flight — a video job holds ComfyUI without taking
/// the GPU guard, and stopping that engine would kill the run.
static ACTIVE_JOBS: AtomicU32 = AtomicU32::new(0);
static A1111_WAS_RUNNING: AtomicBool = AtomicBool::new(false);
static LAST_A1111_RELAUNCH_MS: Mutex<u128> = Mutex::new(0);
static LAST_ACTIVITY_MS: Mutex<u128> = Mutex::new(0);

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Record that work touched an engine. Idle stopping measures from this mark.
pub fn mark_activity() {
    *LAST_ACTIVITY_MS.lock().unwrap() = now_ms();
}

/// How long since the last recorded job activity. The install mark keeps a
/// freshly started app from immediately sweeping engines.
pub fn idle_for() -> Duration {
    let last = *LAST_ACTIVITY_MS.lock().unwrap();
    if last == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(now_ms().saturating_sub(last) as u64)
}

/// True while any job or GPU generation is in flight.
pub fn work_active() -> bool {
    ACTIVE_JOBS.load(Ordering::SeqCst) > 0
        || ACTIVE_GENERATIONS.load(Ordering::SeqCst) > 0
        || IMAGE_GENERATIONS.load(Ordering::SeqCst) > 0
}

/// Install the guard context once at app startup. Safe to call again; later
/// calls are ignored.
pub fn install(runtime_manager: Arc<RuntimeManager>) {
    let _ = CTX.set(GpuGuardContext { runtime_manager });
    mark_activity();
}

/// Cheap TCP probe of one loopback port: true when something accepts there.
fn port_listening(port: u16) -> bool {
    TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_millis(400),
    )
    .is_ok()
}

/// Cheap TCP probe of the Automatic1111 API port. Used by the router so image
/// generation is only offered when the server is actually answering.
pub(crate) fn a1111_listening() -> bool {
    port_listening(A1111_PORT)
}

/// What the guard may do about a port occupant it does not own.
///
/// Only `LeaveAlone` exists: terminating an external process would require
/// verified executable identity plus explicit user consent, and no consent
/// mechanism exists in this path (consent waiting must never hold the
/// worker, locks, or reservations). Killing by PID is additionally unsafe
/// because the PID can be recycled between inspection and `taskkill`, which
/// could destroy an unrelated process. If an external occupant keeps VRAM
/// too low, Hunyuan creation/claim admission refuses fail-closed instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExternalOccupantPolicy {
    LeaveAlone,
}

fn external_occupant_policy() -> ExternalOccupantPolicy {
    ExternalOccupantPolicy::LeaveAlone
}

/// The guard's only cleanup decision for a port occupant it does not own, taken
/// after the managed runtime was stopped: what to do about `port` when A1111 was
/// listening before the park began (`was_running`).
///
/// The port and the pre-park fact are parameters so this decision can be
/// exercised without an installed runtime and without touching the fixed A1111
/// port; `park_a1111` calls it with the A1111 port and the recorded state.
/// `None` means "no occupant to decide about".
fn external_occupant_decision(was_running: bool, port: u16) -> Option<ExternalOccupantPolicy> {
    if was_running && port_listening(port) {
        Some(external_occupant_policy())
    } else {
        None
    }
}

/// Park A1111: suppress the watchdog for it, then stop the runtime Nexora
/// manages. An occupant Nexora did not start is NEVER terminated: without
/// verified identity and explicit consent the only safe action is to leave
/// it alone and let resource admission refuse generations that do not fit.
fn park_a1111(ctx: &GpuGuardContext) {
    let manager = ctx.runtime_manager.clone();
    tauri::async_runtime::block_on(async move {
        manager.suppress_runtime(A1111_RUNTIME_ID, true).await;
        // Clears the runtime state so the watchdog cannot mistake a stale
        // Ready flag for a live process.
        let _ = manager.stop_runtime(A1111_RUNTIME_ID).await;
    });
    let was_running = A1111_WAS_RUNNING.load(Ordering::SeqCst);
    match external_occupant_decision(was_running, A1111_PORT) {
        Some(ExternalOccupantPolicy::LeaveAlone) => println!(
            "[gpu-guard] port 7860 still occupied by an external process; leaving it alone (termination requires verified identity and explicit consent)"
        ),
        None => {}
    }
}

fn relaunch_a1111_if_needed(ctx: &GpuGuardContext) {
    manager_suppress_clear(ctx);
    if !A1111_WAS_RUNNING.load(Ordering::SeqCst) {
        return;
    }
    A1111_WAS_RUNNING.store(false, Ordering::SeqCst);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    {
        let mut last = LAST_A1111_RELAUNCH_MS.lock().unwrap();
        if now_ms.saturating_sub(*last) < MIN_RESTART_GAP_MS {
            return;
        }
        *last = now_ms;
    }
    let manager = ctx.runtime_manager.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = manager.start_runtime(A1111_RUNTIME_ID).await {
            println!("[gpu-guard] A1111 relaunch failed: {error}");
        }
    });
}

fn manager_suppress_clear(ctx: &GpuGuardContext) {
    let manager = ctx.runtime_manager.clone();
    tauri::async_runtime::block_on(async move {
        manager.suppress_runtime(A1111_RUNTIME_ID, false).await;
    });
}

/// RAII guard for one image generation. Unlike [`GenerationGuard`] it never
/// parks or relaunches A1111 — it only tells the watchdog to keep its hands
/// off a running job.
pub struct ImageGenerationGuard {
    _private: (),
}

impl ImageGenerationGuard {
    pub fn acquire() -> Self {
        IMAGE_GENERATIONS.fetch_add(1, Ordering::SeqCst);
        Self { _private: () }
    }
}

impl Drop for ImageGenerationGuard {
    fn drop(&mut self) {
        IMAGE_GENERATIONS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// RAII marker for one engine start attempt (manual, job-driven or watchdog).
///
/// It marks activity when the start is accepted and again when the attempt
/// ends, success or failure. `start_runtime` can spend minutes in its readiness
/// loop, and the idle clock is otherwise only touched by jobs: without this, a
/// manual Start after half an hour of app idleness would be swept away by the
/// first tick after it became ready. The mark is bounded by the configured idle
/// timeout — nothing here keeps an engine resident forever.
pub struct StartupActivityGuard {
    _private: (),
}

impl StartupActivityGuard {
    pub fn acquire() -> Self {
        mark_activity();
        Self { _private: () }
    }
}

impl Drop for StartupActivityGuard {
    fn drop(&mut self) {
        mark_activity();
    }
}

/// Move the activity clock into the past, so idle-sweep behaviour can be tested
/// without waiting out a real timeout.
#[cfg(test)]
pub(crate) fn set_activity_age_for_test(age: Duration) {
    *LAST_ACTIVITY_MS.lock().unwrap() = now_ms().saturating_sub(age.as_millis());
}

/// RAII guard for one claimed job of any type. It keeps idle-engine sweeps
/// away for the whole run without parking A1111 (image jobs own it).
pub struct JobActivityGuard {
    _private: (),
}

impl JobActivityGuard {
    pub fn acquire() -> Self {
        ACTIVE_JOBS.fetch_add(1, Ordering::SeqCst);
        mark_activity();
        Self { _private: () }
    }
}

impl Drop for JobActivityGuard {
    fn drop(&mut self) {
        ACTIVE_JOBS.fetch_sub(1, Ordering::SeqCst);
        mark_activity();
    }
}

/// RAII guard for one (or one batch of) Hunyuan generation(s).
pub struct GenerationGuard {
    _private: (),
}

impl GenerationGuard {
    pub fn acquire() -> Self {
        let previous = ACTIVE_GENERATIONS.fetch_add(1, Ordering::SeqCst);
        if previous == 0
            && let Some(ctx) = CTX.get()
        {
            A1111_WAS_RUNNING.store(a1111_listening(), Ordering::SeqCst);
            park_a1111(ctx);
        }
        Self { _private: () }
    }
}

impl Drop for GenerationGuard {
    fn drop(&mut self) {
        let previous = ACTIVE_GENERATIONS.fetch_sub(1, Ordering::SeqCst);
        if previous == 1
            && let Some(ctx) = CTX.get()
        {
            relaunch_a1111_if_needed(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_nests_and_releases() {
        // Without an installed context the guard must still be safe.
        let outer = GenerationGuard::acquire();
        assert_eq!(ACTIVE_GENERATIONS.load(Ordering::SeqCst), 1);
        let inner = GenerationGuard::acquire();
        assert_eq!(ACTIVE_GENERATIONS.load(Ordering::SeqCst), 2);
        drop(inner);
        assert_eq!(ACTIVE_GENERATIONS.load(Ordering::SeqCst), 1);
        drop(outer);
        assert_eq!(ACTIVE_GENERATIONS.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a1111_port_probe_handles_closed_port() {
        // Must not panic whether or not something listens on 7860.
        let _ = a1111_listening();
    }

    #[test]
    fn guard_leaves_a_live_external_listener_alone() {
        // A stand-in "external" occupant on an ephemeral loopback port: never
        // the fixed A1111 port, so this test cannot collide with a real A1111,
        // another test, or anything already bound on 7860.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, A1111_PORT, "the ephemeral port must not be 7860");
        assert!(port_listening(port), "the occupant accepts before the park");

        // The production decision park_a1111 takes about an occupant it does
        // not own, with the same pre-park fact it passes in.
        let decision = external_occupant_decision(true, port);
        assert_eq!(
            decision,
            Some(ExternalOccupantPolicy::LeaveAlone),
            "the only policy is to leave the external occupant alone"
        );

        // The occupant survives the decision: it is still bound, still
        // accepting, and still on the same port. Nothing killed it, because
        // this path has no process termination left in it.
        assert!(
            port_listening(port),
            "the occupant still accepts after the park"
        );
        let stream = TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_millis(400),
        );
        assert!(
            stream.is_ok(),
            "the occupant still accepts a real connection"
        );
        drop(stream);
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[test]
    fn guard_decides_nothing_about_an_occupant_that_was_not_running() {
        // The other side of the same production decision: the port answers, but
        // A1111 was not running when the park began, so the guard must not even
        // take a decision about it. The listener stays live throughout, so the
        // `None` can only come from `was_running`, never from a closed port.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, A1111_PORT, "the ephemeral port must not be 7860");
        assert!(port_listening(port), "the occupant accepts before the park");

        assert_eq!(
            external_occupant_decision(false, port),
            None,
            "no occupant is decided about when A1111 was not running"
        );

        // The listener is untouched: still bound, still accepting, same port.
        assert!(
            port_listening(port),
            "the occupant still accepts after the park"
        );
        let stream = TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_millis(400),
        );
        assert!(
            stream.is_ok(),
            "the occupant still accepts a real connection"
        );
        drop(stream);
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[test]
    fn guard_decides_nothing_about_a_quiet_port() {
        // The third side of the same production decision: A1111 was running, but
        // the port answers nothing, so there is no occupant to decide about.
        // The port is one the OS just handed out and took back: bind on 0, read
        // the port, close the listener. Nothing of this test stays bound, so the
        // decision cannot be reading a listener this test owns.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, A1111_PORT, "the ephemeral port must not be 7860");
        drop(listener);
        // Proof, taken before the decision, that the port really is quiet. If a
        // stray process had rebound it, this assertion fails first and names the
        // reason, instead of the decision looking wrong.
        assert!(
            !port_listening(port),
            "the port must answer nothing before the decision is taken"
        );

        assert_eq!(
            external_occupant_decision(true, port),
            None,
            "a quiet port gives the guard no occupant to decide about"
        );

        // The quiet port stays quiet: the decision probed it and changed nothing.
        assert!(
            !port_listening(port),
            "the decision must not leave anything listening on the port"
        );
    }

    #[test]
    fn a_claimed_job_marks_work_active_without_parking_a1111() {
        let before = ACTIVE_JOBS.load(Ordering::SeqCst);
        {
            let _job = JobActivityGuard::acquire();
            assert_eq!(ACTIVE_JOBS.load(Ordering::SeqCst), before + 1);
            // The idle sweep and the watchdog both consult this predicate.
            assert!(ACTIVE_JOBS.load(Ordering::SeqCst) > 0);
        }
        assert_eq!(ACTIVE_JOBS.load(Ordering::SeqCst), before);
    }
}
