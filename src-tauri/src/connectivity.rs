//! Internet connectivity — the switch between "best free online models" and
//! the local setup. One cheap HTTPS probe behind a short TTL cache, so any
//! decision point (model strategy, web research, LLM failover) can ask
//! "online?" without adding latency to its own work.
//!
//! Semantics: `cached_online() == None` means "unknown", and callers treat
//! unknown as online (feature-first). Only a fresh *failed* probe flips the
//! app into offline/local mode.

use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Cheap no-content endpoint — any HTTP answer at all proves connectivity.
const PROBE_URL: &str = "https://www.gstatic.com/generate_204";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Cached verdict lifetime: probes stay rare, but plugging the cable back in
/// is noticed within a minute.
pub const CACHE_TTL: Duration = Duration::from_secs(60);

/// Pure TTL cache — unit-tested without touching the network.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConnectivityCache {
    last: Option<(Instant, bool)>,
}

impl ConnectivityCache {
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// The cached verdict while it is younger than `ttl`; `None` when never
    /// set or stale.
    pub fn get(&self, now: Instant, ttl: Duration) -> Option<bool> {
        self.last
            .filter(|(at, _)| now.duration_since(*at) <= ttl)
            .map(|(_, online)| online)
    }

    pub fn set(&mut self, online: bool, now: Instant) {
        self.last = Some((now, online));
    }
}

impl Default for ConnectivityCache {
    fn default() -> Self {
        Self::new()
    }
}

static CACHE: Mutex<ConnectivityCache> = Mutex::new(ConnectivityCache::new());

/// Last probed verdict within [`CACHE_TTL`], without probing right now.
/// `None` = unknown — callers assume online and let their own fallbacks run.
pub fn cached_online() -> Option<bool> {
    let guard = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    guard.get(Instant::now(), CACHE_TTL)
}

/// Is the device online? Probes at most once per [`CACHE_TTL`].
pub async fn is_online() -> bool {
    if let Some(online) = cached_online() {
        return online;
    }
    let online = probe().await;
    CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .set(online, Instant::now());
    online
}

async fn probe() -> bool {
    let Ok(client) = reqwest::Client::builder().timeout(PROBE_TIMEOUT).build() else {
        return false;
    };
    // Any HTTP response — even an error status — means the network works.
    client.get(PROBE_URL).send().await.is_ok()
}

// -----------------------------------------------------------------------
// Tauri command
// -----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityStatus {
    pub online: bool,
    pub checked_at_ms: i64,
}

/// Current connectivity for the UI and for strategy decisions.
#[tauri::command]
pub async fn get_connectivity() -> ConnectivityStatus {
    ConnectivityStatus {
        online: is_online().await,
        checked_at_ms: crate::settings::now_ms() as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_holds_a_verdict_only_for_the_ttl() {
        let mut cache = ConnectivityCache::new();
        let start = Instant::now();
        assert_eq!(cache.get(start, CACHE_TTL), None, "fresh cache is unknown");

        cache.set(true, start);
        assert_eq!(
            cache.get(start + Duration::from_secs(5), CACHE_TTL),
            Some(true)
        );
        assert_eq!(
            cache.get(start + CACHE_TTL + Duration::from_secs(1), CACHE_TTL),
            None,
            "stale verdict must be dropped so a reconnect is noticed"
        );

        cache.set(false, start);
        assert_eq!(cache.get(start, CACHE_TTL), Some(false));
    }

    #[test]
    fn a_new_probe_overwrites_the_old_verdict() {
        let mut cache = ConnectivityCache::new();
        let now = Instant::now();
        cache.set(false, now);
        cache.set(true, now);
        assert_eq!(cache.get(now, CACHE_TTL), Some(true));
    }
}
