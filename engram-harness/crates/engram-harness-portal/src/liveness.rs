//! Liveness: honest aggregation, cached.
//!
//! Two rules from the contract:
//!
//! * **Never fabricate a healthy status.** If the socket refuses, `up` is
//!   `false` and the reason is carried in `error`. A probe that did not answer
//!   never yields `up: true`.
//! * **Cache, do not stampede.** Status is refreshed by one background loop on
//!   an interval. A UI polling ten instances every second must not become ten
//!   socket probes per second per user.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use engram_harness_domain::InstanceRow;
use serde::{Deserialize, Serialize};

use crate::passthrough::stats;
use crate::state::PortalState;
use crate::status_view::StatusView;

/// One instance's last known liveness, as `/instances` publishes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Liveness {
    /// Validated external id.
    pub id: String,
    /// Lifecycle state from the registry. The only state machine.
    pub state: String,
    /// Whether the socket answered the readiness gate. `false` for an
    /// unreachable socket, never `null`.
    pub up: bool,
    /// Engram's own aggregate, or `null` when it was not observed. Absent is
    /// not healthy.
    pub degraded: Option<bool>,
    /// Which subsystems Engram reported as degraded.
    pub degraded_kinds: Vec<String>,
    /// Age of the observation in milliseconds, or `null` if never observed.
    pub status_age_ms: Option<u64>,
    /// Why `up` is `false`. Always present when it is.
    pub error: Option<String>,
}

impl Liveness {
    /// An instance that has not been probed. Deliberately `up: false`.
    #[must_use]
    pub fn unprobed(row: &InstanceRow) -> Self {
        Self {
            id: row.id.as_str().to_owned(),
            state: row.state.as_str().to_owned(),
            up: false,
            degraded: None,
            degraded_kinds: Vec::new(),
            status_age_ms: None,
            error: Some("not probed since the portal started".to_owned()),
        }
    }

    /// The row's registry state, with the supervisor's last error attached.
    /// Used when the cache has no entry for a row the registry still lists.
    #[must_use]
    pub fn from_row(row: &InstanceRow) -> Self {
        let mut liveness = Self::unprobed(row);
        if let Some(last_error) = &row.last_error {
            liveness.error = Some(last_error.clone());
        }
        liveness
    }
}

/// One observed probe result, stored with the time it was taken.
#[derive(Clone, Debug)]
struct Entry {
    /// The view at observation time. `None` means the socket refused.
    view: Option<StatusView>,
    /// Why the probe failed, when it did.
    error: Option<String>,
    /// When the observation was taken.
    observed_at: Instant,
    /// Registry state at that moment.
    state: String,
}

/// Last known liveness for every instance. Refreshed by
/// [`spawn_refresher`], read by `/instances` and `/instances/<id>`.
#[derive(Clone, Debug, Default)]
pub struct LivenessCache {
    entries: Arc<RwLock<HashMap<String, Entry>>>,
}

impl LivenessCache {
    /// An empty cache: every row reads as unprobed and therefore `up: false`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, id: String, entry: Entry) {
        if let Ok(mut guard) = self.entries.write() {
            guard.insert(id, entry);
        }
    }

    fn read(&self, id: &str) -> Option<Entry> {
        self.entries.read().ok().and_then(|guard| guard.get(id).cloned())
    }

    /// Every cached id, for the `list` merge.
    fn ids(&self) -> Vec<String> {
        self.entries
            .read()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Age in milliseconds of a cached observation.
    fn age_ms(entry: &Entry) -> Option<u64> {
        u64::try_from(entry.observed_at.elapsed().as_millis()).ok()
    }
}

/// Liveness for `row`, from the cache when it has an entry, otherwise the
/// registry row alone (which is `up: false`).
#[must_use]
pub fn liveness_of(cache: &LivenessCache, row: &InstanceRow) -> Liveness {
    let id = row.id.as_str();
    let Some(entry) = cache.read(id) else {
        return Liveness::from_row(row);
    };
    let (up, degraded, degraded_kinds, error) = match &entry.view {
        Some(view) => (true, view.degraded, view.degraded_kinds.clone(), view.last_error.clone()),
        None => (
            false,
            None,
            Vec::new(),
            Some(
                entry
                    .error
                    .clone()
                    .unwrap_or_else(|| "the control socket did not answer".to_owned()),
            ),
        ),
    };
    // Computed before any field is moved out of `entry`.
    let status_age_ms = LivenessCache::age_ms(&entry);
    Liveness {
        id: id.to_owned(),
        state: entry.state,
        up,
        degraded,
        degraded_kinds,
        status_age_ms,
        error,
    }
}

/// Liveness for an id the registry no longer lists but the cache still holds.
/// Only used to prove the cache cannot invent an instance.
#[must_use]
pub fn liveness_at(cache: &LivenessCache, id: &str) -> Option<Liveness> {
    let entry = cache.read(id)?;
    let (up, degraded, degraded_kinds) = match &entry.view {
        Some(view) => (true, view.degraded, view.degraded_kinds.clone()),
        None => (false, None, Vec::new()),
    };
    // Computed before any field is moved out of `entry`.
    let status_age_ms = LivenessCache::age_ms(&entry);
    let error = entry.error.clone();
    Some(Liveness {
        id: id.to_owned(),
        state: entry.state,
        up,
        degraded,
        degraded_kinds,
        status_age_ms,
        error,
    })
}

/// Cached ids that are not in the given rows. Test support for the honest-list
/// guarantee: a stale cache entry must never be published as a live instance.
#[must_use]
pub fn cached_ids(cache: &LivenessCache) -> Vec<String> {
    cache.ids()
}

/// Probe every row once and store the results.
///
/// The readiness gate is `POST /cli stats`, so a container that is up but
/// could not open its store reads as `up: false` with the socket's complaint.
pub async fn refresh_once(state: &PortalState) {
    let rows = match state.store.list().await {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("engram-harness-portal: liveness list failed: {error}");
            return;
        }
    };
    for row in rows {
        let socket = state.cfg.control_socket(&row.id);
        let entry = match stats(&socket, None, state.cfg.status_timeout).await {
            Ok(value) if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) => {
                // Ready: one extra read for the fields `/instances` publishes.
                let view = crate::passthrough::status_of_with(&socket, None, state.cfg.status_timeout)
                    .await
                    .ok();
                Entry {
                    view,
                    error: None,
                    observed_at: Instant::now(),
                    state: row.state.as_str().to_owned(),
                }
            }
            Ok(_) => Entry {
                view: None,
                error: Some(format!(
                    "socket {} did not answer POST /cli stats",
                    socket.display()
                )),
                observed_at: Instant::now(),
                state: row.state.as_str().to_owned(),
            },
            Err(error) => Entry {
                view: None,
                error: Some(error),
                observed_at: Instant::now(),
                state: row.state.as_str().to_owned(),
            },
        };
        state.cache.insert(row.id.as_str().to_owned(), entry);
    }
}

/// Refresh the cache on an interval until the task is cancelled.
///
/// Returns the join handle so WP-H06 can abort it during shutdown.
#[must_use]
pub fn spawn_refresher(state: Arc<PortalState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let interval = state.cfg.refresh_interval;
        let mut ticker = tokio::time::interval(interval);
        // The first tick fires immediately; a probe of every instance at boot
        // is exactly what makes `/instances` honest before the first UI call.
        loop {
            ticker.tick().await;
            refresh_once(&state).await;
        }
    })
}

/// Wait one refresh interval and probe once. Test support for the background
/// loop's behaviour without spawning it.
pub async fn refresh_after(state: &PortalState, delay: Duration) {
    tokio::time::sleep(delay).await;
    refresh_once(state).await;
}
