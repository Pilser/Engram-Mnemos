//! Checks that need the **real** daemon: 3, 4 and 5.
//!
//! Nothing here records argv. A container the check claims exists is a container
//! `docker ps` would list, created by the same `bollard` calls the harness makes.
//! Every container is removed on both the success and the failure path: a leaked
//! container breaks the next run, which is worse than a red check.

use std::sync::Arc;
use std::time::Duration;

use engram_harness_docker::{DockerError, Ready};
use engram_harness_domain::{container_name, instance_env, validate_external_id, ExternalId, GlobalEnv};
use engram_harness_portal::{create, CreateRequest, PortalState, RealSupervisor, Refusal};

use super::recording;
use crate::report::Outcome;
use crate::support::{unique_id, TempDir};

/// How long check 5 waits for the readiness gate to notice a death.
const BOOT_DEATH_BUDGET: Duration = Duration::from_secs(15);

/// Mint a valid id from a tag and a process-unique suffix.
fn mint(tag: &str) -> Result<ExternalId, String> {
    let raw = unique_id(tag);
    validate_external_id(&raw).map_err(|error| format!("minted id {raw} is invalid: {error}"))
}

/// A create result as the short string the report compares.
fn describe(result: &Result<engram_harness_portal::CreateResponse, Refusal>) -> String {
    match result {
        Ok(response) => format!("{} created", response.state.as_str()),
        Err(refusal) => format!("{} {}", refusal.status().as_u16(), refusal.kind()),
    }
}

/// Check 3 — `I-3`. A duplicate create is `409 instance_exists` and the live row
/// is byte-identical afterwards.
///
/// The first create runs the **real** portal create path against the real
/// daemon. It is expected to end in a refusal: nothing in the test image answers
/// `/cli stats`, so the readiness gate fails and the row lands in `failed` with
/// its reason. That failed row is exactly what the second create must collide
/// with, which is the invariant: the id is taken from the moment the row exists.
pub async fn duplicate_create(context: &super::Context) -> Outcome {
    let driver = match context.driver() {
        Ok(driver) => driver,
        Err(error) => return Outcome::fail("no daemon", error),
    };
    if !driver.image_present(&context.image).await {
        return Outcome::fail(
            format!("{} absent", context.image),
            "the test image is not present locally; create never pulls",
        );
    }

    let dir = match TempDir::new("i3") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let id = match mint("i3") {
        Ok(id) => id,
        Err(error) => return Outcome::fail("setup failed", error),
    };

    // The real supervisor over the real daemon, so the container is real.
    let store = match engram_harness_store::HarnessStore::open(&dir.join("registry.db")).await {
        Ok(store) => store,
        Err(error) => return Outcome::fail("registry open failed", error.to_string()),
    };
    let state = PortalState::new(
        store,
        Arc::new(RealSupervisor::new(Arc::clone(&driver.docker))),
        recording::config(&dir, &context.image),
    );

    let request = CreateRequest {
        external_id: id.as_str().to_owned(),
    };
    // First create. A refusal here is the expected outcome for a payload-free
    // image; the container exists either way and the row is what matters.
    let first = create(&state, request).await;
    driver.ledger.record(&container_name(&id));

    let before = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            let cleanup = driver.remove_container(&container_name(&id)).await;
            return Outcome::fail(
                "no row after the first create",
                format!("the create left nothing in the registry (create said {first:?}, cleanup {cleanup:?})"),
            );
        }
        Err(error) => return Outcome::fail("registry read failed", error.to_string()),
    };
    let owned_before = match driver.owned().await {
        Ok(rows) => rows.iter().filter(|row| row.name == container_name(&id)).count(),
        Err(error) => return Outcome::fail("list failed", error),
    };

    // The duplicate. This is the assertion.
    let second = create(
        &state,
        CreateRequest {
            external_id: id.as_str().to_owned(),
        },
    )
    .await;

    let after = state.store.get(&id).await.ok().flatten();
    let owned_after = driver
        .owned()
        .await
        .map(|rows| rows.iter().filter(|row| row.name == container_name(&id)).count())
        .unwrap_or(owned_before);
    let cleanup = driver.remove_container(&container_name(&id)).await;

    let observed = format!(
        "first={} second={} row_changed={} containers_before={owned_before} containers_after={owned_after}",
        describe(&first),
        describe(&second),
        after.as_ref() != Some(&before),
    );

    let wanted = context.expects("i-3");
    let second_text = describe(&second);
    if second_text != wanted {
        return Outcome::fail(
            observed,
            format!("expected {wanted} on the duplicate; cleanup was {cleanup:?}"),
        );
    }
    if let Err(error) = cleanup {
        return Outcome::fail(observed, format!("cleanup failed: {error}"));
    }
    if after.as_ref() != Some(&before) {
        return Outcome::fail(
            observed,
            "the duplicate create changed the live row; a duplicate must cost nothing",
        );
    }
    if owned_after != owned_before {
        return Outcome::fail(
            observed,
            "the duplicate create created or removed a container",
        );
    }

    Outcome::pass(observed)
}

/// Check 4 — `I-4`. A second create on a live data root is refused by the
/// supervisor before the daemon sees a second create.
pub async fn second_writer_refused(context: &super::Context) -> Outcome {
    let driver = match context.driver() {
        Ok(driver) => driver,
        Err(error) => return Outcome::fail("no daemon", error),
    };
    if !driver.image_present(&context.image).await {
        return Outcome::fail(
            format!("{} absent", context.image),
            "the test image is not present locally; create never pulls",
        );
    }

    let dir = match TempDir::new("i4") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let id = match mint("i4") {
        Ok(id) => id,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let spec = driver.spec(&id, dir.path(), &context.image);
    let env = instance_env(&spec, &GlobalEnv::default());

    // First writer. The container is named `eng-<id>` and holds the data root.
    let first = driver.docker.create(&spec, &env).await;
    driver.ledger.record(&container_name(&id));
    let name = container_name(&id);
    if let Err(error) = first {
        let cleanup = driver.remove_container(&name).await;
        return Outcome::fail(
            format!("first create: {error}"),
            format!("the first writer must succeed; cleanup {cleanup:?}"),
        );
    }

    // Second writer on the same data root. This is the assertion.
    let second = driver.docker.create(&spec, &env).await;
    let name_count = driver
        .owned()
        .await
        .map(|rows| rows.iter().filter(|row| row.name == name).count())
        .unwrap_or_default();
    let cleanup = driver.remove_container(&name).await;

    let (observed, refused) = match &second {
        Err(DockerError::AlreadyExists { name }) => {
            (format!("AlreadyExists {{ name: {name} }}"), true)
        }
        Ok(created) => (format!("created {} twice", created.name), false),
        Err(other) => (format!("unexpected error: {other}"), false),
    };

    let wanted = context.expects("i-4");
    let tag = if refused { "AlreadyExists" } else { "not refused" };
    if tag != wanted || !refused {
        return Outcome::fail(
            format!("{observed} owned={name_count}"),
            format!("expected {wanted} on the second create; cleanup was {cleanup:?}"),
        );
    }
    if let Err(error) = cleanup {
        return Outcome::fail(observed, format!("cleanup failed: {error}"));
    }
    if name_count != 1 {
        return Outcome::fail(
            format!("{observed} owned={name_count}"),
            format!("exactly one container named {name} must exist; a second writer appeared"),
        );
    }

    Outcome::pass(format!("{observed} owned=1"))
}

/// Check 5 — `I-5`. A container that dies on boot is `Died { exit_code }`, not
/// `Timeout`. The exit code must be the one the process chose.
pub async fn boot_death_reports_exit(context: &super::Context) -> Outcome {
    let driver = match context.driver() {
        Ok(driver) => driver,
        Err(error) => return Outcome::fail("no daemon", error),
    };
    if !driver.image_present(&context.image).await {
        return Outcome::fail(
            format!("{} absent", context.image),
            "the test image is not present locally; create never pulls",
        );
    }

    let dir = match TempDir::new("i5") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let id = match mint("i5") {
        Ok(id) => id,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let name = container_name(&id);
    // A real process in a real container choosing a real exit status.
    let started = driver
        .start_container(
            &name,
            &context.image,
            id.as_str(),
            Some(vec!["sh".to_owned(), "-c".to_owned(), "exit 7".to_owned()]),
            None,
        )
        .await;
    if let Err(error) = started {
        let cleanup = driver.remove_container(&name).await;
        return Outcome::fail(
            format!("start failed: {error}"),
            format!("the boot-death container must start; cleanup {cleanup:?}"),
        );
    }

    // No listener exists at this path, so the gate can only ever see a death.
    let absent = dir.join("absent.sock");
    let outcome = driver
        .docker
        .wait_ready_for(&name, &absent, BOOT_DEATH_BUDGET)
        .await;
    let cleanup = driver.remove_container(&name).await;

    let (observed, died_with) = match &outcome {
        Ok(Ready::Died { exit_code }) => (
            format!("Died exit_code={exit_code:?}"),
            matches!(exit_code, Some(7)),
        ),
        Ok(Ready::Timeout { last_error }) => (
            format!("Timeout last_error={last_error:?}"),
            false,
        ),
        Ok(Ready::Ready) => ("Ready".to_owned(), false),
        Err(error) => (format!("error: {error}"), false),
    };

    let wanted = context.expects("i-5");
    // `Some(7)` renders as `Some(7)`; compare the tag plus the code so a
    // `Died { exit_code: None }` is a failure, not a near miss.
    let tag = if died_with { "Died exit_code=7" } else { observed.as_str() };
    if tag != wanted {
        return Outcome::fail(
            observed,
            format!("expected {wanted}; a boot death must surface its exit code, cleanup was {cleanup:?}"),
        );
    }
    if let Err(error) = cleanup {
        return Outcome::fail(observed, format!("cleanup failed: {error}"));
    }

    Outcome::pass(observed)
}
