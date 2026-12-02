//! Checks that prove a rule **without** a container: `I-1` and `I-7`.
//!
//! Neither of these needs a daemon, and neither may be replaced by a fake
//! container: the portal's real create path and the real liveness probe run,
//! with the recording supervisor standing in for the lifecycle calls it is
//! asserting were never made.

use std::sync::Arc;

use engram_harness_domain::validate_external_id;
use engram_harness_portal::{create, liveness_of, refresh_once, CreateRequest};

use super::recording::{self, RecordingSupervisor};
use crate::report::Outcome;
use crate::support::{unique_id, TempDir};

/// A UUID with dashes: 36 bytes, so it is refused for shape alone.
const DASHED_UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

/// Check 1 — `I-1`. An invalid external id is a named `422`, and Docker is never
/// invoked. The create count is the observable, so a relaxed validator shows up
/// as `creates=1` rather than as a passing test.
pub async fn invalid_instance_id(context: &super::Context) -> Outcome {
    let dir = match TempDir::new("i1") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let docker = Arc::new(RecordingSupervisor::new());
    let state = match recording::state(&dir, docker.clone(), "engram:test").await {
        Ok(state) => state,
        Err(error) => return Outcome::fail("setup failed", error),
    };

    let refusal = match create(
        &state,
        CreateRequest {
            external_id: DASHED_UUID.to_owned(),
        },
    )
    .await
    {
        Ok(response) => {
            return Outcome::fail(
                format!("201 created id={}", response.id),
                "the create succeeded; a dashed UUID must be refused before any container exists",
            )
        }
        Err(refusal) => refusal,
    };

    let status = refusal.status().as_u16();
    let kind = refusal.kind();
    let observed = format!("{status} {kind}");
    let body = refusal.body();
    let example = body
        .get("error")
        .and_then(|error| error.get("example"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let received_len = body
        .get("error")
        .and_then(|error| error.get("received_len"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default();
    let creates = docker.create_count();
    let calls = docker.calls();

    // The comparison is the check. Under `--break` the expected string is a
    // value this path cannot produce, so the body runs and the line goes red.
    let wanted = context.expects("i-1");
    if observed != wanted {
        return Outcome::fail(
            format!("{observed} creates={creates}"),
            format!("expected {wanted}; the body carries type={kind}"),
        );
    }
    if status != 422 || kind != "invalid_instance_id" {
        return Outcome::fail(
            format!("{status} {kind}"),
            "the refusal must be exactly 422 invalid_instance_id",
        );
    }
    // The contract's body: an example id and the byte length as received.
    if example != "550e8400e29b41d4a716446655440000" || received_len != 36 {
        return Outcome::fail(
            format!("example={example} received_len={received_len}"),
            "the 422 body must carry the contract example id and the received length (36)",
        );
    }
    // The proof that the refusal came before any container work.
    if creates != 0 || !calls.is_empty() {
        return Outcome::fail(
            format!("creates={creates} calls={}", calls.len()),
            format!("the supervisor must never be reached on a refused id; saw {calls:?}"),
        );
    }

    Outcome::pass(format!(
        "{observed} creates=0 example={example} received_len={received_len}"
    ))
}

/// Check 7 — `I-7`. A socket with no listener is `up:false` with a reason, never
/// `up:true` and never a fabricated `degraded:false`.
pub async fn refusing_socket_is_not_up(context: &super::Context) -> Outcome {
    let dir = match TempDir::new("i7") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let state =
        match recording::state(&dir, Arc::new(RecordingSupervisor::new()), "engram:test").await {
            Ok(state) => state,
            Err(error) => return Outcome::fail("setup failed", error),
        };

    let raw = unique_id("refuse");
    let id = match validate_external_id(&raw) {
        Ok(id) => id,
        Err(error) => {
            return Outcome::fail(raw, format!("the harness minted an invalid id: {error}"))
        }
    };
    if let Err(error) = recording::seed_running(&state, &id).await {
        return Outcome::fail("setup failed", error);
    }

    // Nothing is listening at `<data_dir>/sockets/<id>.sock`: that is the point.
    refresh_once(&state).await;

    let row = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Outcome::fail(
                "row vanished",
                "the seeded row disappeared from the registry",
            )
        }
        Err(error) => return Outcome::fail("registry read failed", error.to_string()),
    };
    let live = liveness_of(&state.cache, &row);

    let observed = format!(
        "up={} degraded={:?} error={:?}",
        live.up,
        live.degraded,
        live.error.as_deref().unwrap_or("")
    );

    let wanted = context.expects("i-7");
    let flag = format!("up={}", live.up);
    if flag != wanted {
        return Outcome::fail(
            observed,
            format!("expected {wanted}; an unreachable socket cannot be reported healthy"),
        );
    }
    if live.up {
        return Outcome::fail(observed, "the socket refused, so up must be false");
    }
    // Absent is not false: inventing `degraded:false` would imply health we did
    // not observe.
    if live.degraded.is_some() {
        return Outcome::fail(observed, "degraded must stay null when it was not observed");
    }
    // The reason has to name the socket, or an operator cannot act on it.
    let named = format!("{}.sock", id.as_str());
    let has_reason = live
        .error
        .as_deref()
        .is_some_and(|reason| !reason.is_empty() && reason.contains(&named));
    if !has_reason {
        return Outcome::fail(
            observed,
            format!("up=false must carry a reason naming {named}"),
        );
    }

    Outcome::pass(observed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::Context;

    fn context(broken: Option<&str>) -> Context {
        Context {
            driver: None,
            driver_error: None,
            image: "engram:test".to_owned(),
            tier2_error: Some("not applicable".to_owned()),
            portal: None,
            broken: broken.map(str::to_owned),
        }
    }

    // invariant: I-1 — the check passes on the real path, with no daemon at all.
    #[tokio::test]
    async fn check_one_passes_without_a_daemon() {
        let outcome = invalid_instance_id(&context(None)).await;
        assert!(matches!(outcome, Outcome::Pass { .. }), "{outcome:?}");
    }

    // invariant: I-10 — `--break i-1` must turn the same body red.
    #[tokio::test]
    async fn check_one_goes_red_when_broken() {
        let outcome = invalid_instance_id(&context(Some("i-1"))).await;
        match outcome {
            Outcome::Fail { observed, reason } => {
                assert!(observed.contains("422 invalid_instance_id"), "{observed}");
                assert!(reason.contains("expected 200 created"), "{reason}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    // invariant: I-7 — a missing listener is never reported up.
    #[tokio::test]
    async fn check_seven_passes_without_a_daemon() {
        let outcome = refusing_socket_is_not_up(&context(None)).await;
        assert!(matches!(outcome, Outcome::Pass { .. }), "{outcome:?}");
    }

    // invariant: I-10 — and it is demonstrably fail-able.
    #[tokio::test]
    async fn check_seven_goes_red_when_broken() {
        let outcome = refusing_socket_is_not_up(&context(Some("i-7"))).await;
        assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
    }
}
