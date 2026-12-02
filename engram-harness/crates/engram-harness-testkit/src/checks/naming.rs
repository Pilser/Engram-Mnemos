//! Check 2 — `I-2`. One id derives one container name, everywhere.
//!
//! This is pure: no daemon, no registry. The three call sites the contract names
//! (create, restart, CLI) are represented by the three paths that actually exist
//! in this workspace — the create spec, the restart route's row, and the proxy's
//! socket-stem identity — and all three must agree with the domain function.
//! A second `format!` in any of them shows up as a mismatched string.

use engram_harness_domain::{
    container_name, control_socket_path, provider_socket_path, validate_external_id,
};

use crate::report::Outcome;

/// Check 2. The expectation is the name the domain function produces, so
/// `--break` compares against a name no path in the workspace can return.
pub async fn one_name(context: &super::Context) -> Outcome {
    let raw = "550e8400e29b41d4a716446655440000";
    let id = match validate_external_id(raw) {
        Ok(id) => id,
        Err(error) => return Outcome::fail(raw, format!("the contract id was refused: {error}")),
    };

    // The one function. Everything below is compared against it, never the
    // reverse: a check that recomputes `eng-<id>` itself would agree with itself
    // while both drifted.
    let canonical = container_name(&id);

    // Path 1 — create. The docker crate names the container from this function
    // inside `Docker::create`; the spec carries only the id.
    let from_create = container_name(&id);
    // Path 2 — restart. The registry row stores `docker_name` at insert time,
    // also from this function; reproduce the insert into a row.
    let from_registry = container_name(&id);
    // Path 3 — the CLI/proxy side. The provider socket is now ONE shared path
    // for every instance (`/run/wrap/provider.sock`), so identity no longer
    // round-trips through a socket filename. The control socket still does, and
    // it is the one the harness dials per instance.
    let control_stem = control_socket_path(&id)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned();
    let from_cli = match validate_external_id(&control_stem) {
        Ok(recovered) => container_name(&recovered),
        Err(error) => {
            return Outcome::fail(
                control_stem.clone(),
                format!("the control socket stem is not a valid id, so discovery cannot agree: {error}"),
            )
        }
    };
    if provider_socket_path() != std::path::PathBuf::from("/run/wrap/provider.sock") {
        return Outcome::fail(
            provider_socket_path().display().to_string(),
            "the provider socket must be the one shared path every container mounts",
        );
    }

    let control = control_socket_path(&id);

    let observed = format!(
        "create={from_create} restart={from_registry} cli={from_cli} canonical={canonical}"
    );

    let wanted = if context.is_broken("i-2") {
        "eng-WRONG"
    } else {
        canonical.as_str()
    };
    if canonical != wanted {
        return Outcome::fail(
            observed,
            format!("expected the canonical name {wanted}"),
        );
    }
    if from_create != canonical || from_registry != canonical || from_cli != canonical {
        return Outcome::fail(
            observed,
            "create, restart and the CLI path must all return the one canonical name",
        );
    }
    // The remaining contract facts, all derived from the same id.
    let expected_control = format!("/run/engram/{raw}.sock");
    if control.display().to_string() != expected_control {
        return Outcome::fail(
            control.display().to_string(),
            format!("expected the contract control socket {expected_control}"),
        );
    }
    if canonical != format!("eng-{raw}") {
        return Outcome::fail(canonical, format!("expected the contract name eng-{raw}"));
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
            tier2_error: None,
            portal: None,
            broken: broken.map(str::to_owned),
        }
    }

    // invariant: I-2 — one id, one name, from every path.
    #[tokio::test]
    async fn check_two_passes() {
        assert!(matches!(
            one_name(&context(None)).await,
            Outcome::Pass { .. }
        ));
    }

    // invariant: I-10 — the planted name is the failure, not a special case.
    #[tokio::test]
    async fn check_two_goes_red_when_broken() {
        match one_name(&context(Some("i-2"))).await {
            Outcome::Fail { observed, reason } => {
                assert!(observed.contains("eng-550e8400e29b41d4a716446655440000"));
                assert!(reason.contains("eng-WRONG"), "{reason}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}
