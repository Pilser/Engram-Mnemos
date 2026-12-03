//! The restart supervisor.
//!
//! `portal-api.md` states the policy; this is the loop that keeps it.
//!
//! ```text
//! exited non-zero   -> restart, bounded
//! exited zero       -> treat as an operator stop; do not restart
//! N restarts in T   -> mark Failed, stop retrying, expose why
//! ```
//!
//! Two deliberate choices:
//!
//! * **The attempt budget is per process.** `restarts` in the registry is
//!   cumulative, so using it as the budget would eventually stop restarting a
//!   long-lived instance that had one bad afternoon years ago. An operator
//!   restarts the harness to clear it.
//! * **A restart is the adapter's `restart`**, which is `stop → confirm exit →
//!   start`. Nothing here ever calls `start` directly: starting into a live data
//!   root invalidates HelixDB's older handle and loses writes.
//!
//! The decision is a pure function so it can be tested without a daemon; the
//! loop below is only the wiring.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use engram_harness_docker::Inspected;
use engram_harness_domain::InstanceState;
use engram_harness_portal::PortalState;
use tokio::sync::Mutex;

/// How many times one instance may be restarted by this process.
pub const MAX_RESTARTS: u32 = 5;

/// How often the supervisor looks for a dead container.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);

/// What the supervisor should do about one observed container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The process exited non-zero and the budget allows another attempt.
    Restart,
    /// Exit code zero: an operator stopped it deliberately.
    OperatorStop,
    /// Still running, or the row is already in a transitional/failed state.
    Leave,
    /// The process died and the attempt budget is spent.
    GiveUp,
}

/// Decide what to do about one container.
///
/// `attempts` is how many restarts this process has already performed for the
/// instance. Only a row in `Running` is acted on: a row that is `Creating`,
/// `Stopping` or `Starting` is mid-flight and belongs to whoever set that state;
/// a `Failed` row is waiting for an operator.
#[must_use]
pub fn decide(state: InstanceState, observed: &Inspected, attempts: u32) -> Decision {
    // A row the harness stopped at shutdown is resumed, not treated as a death:
    // its exit code is 0 precisely because we asked for it, and calling that an
    // operator stop makes a restart unable to bring anything back.
    if state == InstanceState::Stopping && !observed.running {
        return Decision::Restart;
    }
    if observed.running || !observed.is_exited() {
        return Decision::Leave;
    }
    if state != InstanceState::Running {
        return Decision::Leave;
    }
    match observed.exit_code {
        // Zero is how a container says "an operator stopped me". Restarting it
        // would fight the operator.
        Some(0) => Decision::OperatorStop,
        // A missing exit code is not evidence of progress; treat the death as a
        // failure so the row stops claiming `Running`.
        _ if attempts >= MAX_RESTARTS => Decision::GiveUp,
        _ => Decision::Restart,
    }
}

/// Spawn the supervisor loop. Returns its handle so shutdown can abort it.
#[must_use]
pub fn spawn_supervisor(state: Arc<PortalState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let attempts: Mutex<HashMap<String, u32>> = Mutex::new(HashMap::new());
        let mut ticker = tokio::time::interval(POLL_INTERVAL);
        // The first tick fires immediately; one sweep at boot is what turns a
        // container that died while the harness was down into a `Failed` row
        // before a caller reads a stale `Running`.
        loop {
            ticker.tick().await;
            sweep(&state, &attempts).await;
        }
    })
}

/// One pass over the registry.
async fn sweep(state: &Arc<PortalState>, attempts: &Mutex<HashMap<String, u32>>) {
    let rows = match state.store.list().await {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("engram-harness: supervisor cannot list the registry: {error}");
            return;
        }
    };

    for row in rows {
        let observed = match state.docker.inspect(&row.docker_name).await {
            Ok(observed) => observed,
            // A row without a container is reconcile's finding, not this loop's;
            // removing the row here would destroy the only evidence it existed.
            Err(_) => continue,
        };

        let name = row.docker_name.clone();
        let used = attempts
            .lock()
            .await
            .get(&name)
            .copied()
            .unwrap_or_default();
        match decide(row.state, &observed, used) {
            Decision::Leave => {}
            Decision::OperatorStop => {
                let message = exit_text(&observed);
                if let Err(error) = state
                    .store
                    .mark_state(&row.id, InstanceState::Failed, Some(&message), observed.exit_code)
                    .await
                {
                    eprintln!("engram-harness: supervisor could not mark {} stopped: {error}", row.id.as_str());
                }
            }
            Decision::GiveUp => {
                let message = format!(
                    "exited with {} after {MAX_RESTARTS} restarts; giving up",
                    exit_text(&observed)
                );
                if let Err(error) = state
                    .store
                    .mark_state(&row.id, InstanceState::Failed, Some(&message), observed.exit_code)
                    .await
                {
                    eprintln!("engram-harness: supervisor could not mark {} failed: {error}", row.id.as_str());
                }
            }
            Decision::Restart => {
                restart(state, &row.id, &name, observed.exit_code, attempts).await;
            }
        }
    }
}

/// `stop → confirm exit → start`, with the row kept honest at every step.
async fn restart(
    state: &Arc<PortalState>,
    id: &engram_harness_domain::ExternalId,
    name: &str,
    exit_code: Option<i64>,
    attempts: &Mutex<HashMap<String, u32>>,
) {
    {
        let mut guard = attempts.lock().await;
        let entry = guard.entry(name.to_owned()).or_insert(0);
        *entry += 1;
    }

    // Record the intent before touching the container: a crash mid-restart then
    // leaves `stopping`, not a stale `running`. A row already in `stopping` is
    // one the harness stopped at shutdown, so the transition is a no-op the
    // store would refuse; only write it when it changes anything.
    let stopped_message = exit_text_of(exit_code);
    if !matches!(
        state.store.get(id).await.ok().flatten().map(|row| row.state),
        Some(InstanceState::Stopping)
    ) {
        if let Err(error) = state
            .store
            .mark_state(id, InstanceState::Stopping, Some(&stopped_message), exit_code)
            .await
        {
            eprintln!("engram-harness: supervisor could not mark {} stopping: {error}", id.as_str());
            return;
        }
    }

    if let Err(error) = state.docker.restart(name).await {
        eprintln!("engram-harness: supervisor restart of {name} failed: {error}");
        let _ = state
            .store
            .mark_state(id, InstanceState::Failed, Some(&error.to_string()), exit_code)
            .await;
        return;
    }

    if let Err(error) = state
        .store
        .mark_state(id, InstanceState::Starting, None, None)
        .await
    {
        eprintln!("engram-harness: supervisor could not mark {} starting: {error}", id.as_str());
    }

    // `restart` already confirmed the process exited, so the data root is free;
    // only the row is left to bring back to `running`.
    if let Err(error) = state
        .store
        .mark_state(id, InstanceState::Running, None, None)
        .await
    {
        eprintln!("engram-harness: supervisor could not mark {} running: {error}", id.as_str());
    }
    if let Err(error) = state.store.bump_restarts(id).await {
        eprintln!("engram-harness: supervisor could not count a restart for {}: {error}", id.as_str());
    }
}

/// Human-readable exit description for a registry message.
fn exit_text_of(exit_code: Option<i64>) -> String {
    match exit_code {
        Some(code) => format!("process exited with code {code}"),
        None => "process exited without an exit code".to_owned(),
    }
}

/// The same text, from an observation.
fn exit_text(observed: &Inspected) -> String {
    exit_text_of(observed.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(running: bool, status: &str, exit_code: Option<i64>) -> Inspected {
        Inspected {
            name: "eng-acme0001".to_owned(),
            running,
            exit_code,
            status: status.to_owned(),
            started_at: None,
        }
    }

    #[test]
    fn a_running_container_is_left_alone() {
        let live = observed(true, "running", None);
        assert_eq!(decide(InstanceState::Running, &live, 0), Decision::Leave);
    }

    #[test]
    fn a_non_zero_exit_is_restarted_within_budget() {
        let dead = observed(false, "exited", Some(1));
        assert_eq!(decide(InstanceState::Running, &dead, 0), Decision::Restart);
        assert_eq!(decide(InstanceState::Running, &dead, MAX_RESTARTS - 1), Decision::Restart);
    }

    #[test]
    fn a_zero_exit_is_an_operator_stop() {
        let stopped = observed(false, "exited", Some(0));
        assert_eq!(decide(InstanceState::Running, &stopped, 0), Decision::OperatorStop);
    }

    #[test]
    fn the_budget_is_finite() {
        let dead = observed(false, "exited", Some(137));
        assert_eq!(decide(InstanceState::Running, &dead, MAX_RESTARTS), Decision::GiveUp);
    }

    #[test]
    fn transitional_rows_are_not_acted_on() {
        let dead = observed(false, "exited", Some(1));
        for state in [
            InstanceState::Creating,
            InstanceState::Stopping,
            InstanceState::Starting,
            InstanceState::Failed,
        ] {
            assert_eq!(decide(state, &dead, 0), Decision::Leave, "{state:?}");
        }
    }

    #[test]
    fn a_created_but_never_started_container_is_left_alone() {
        // `is_exited` requires `exited`/`dead`; `created` is not a death.
        let created = observed(false, "created", Some(0));
        assert_eq!(decide(InstanceState::Running, &created, 0), Decision::Leave);
    }
}
