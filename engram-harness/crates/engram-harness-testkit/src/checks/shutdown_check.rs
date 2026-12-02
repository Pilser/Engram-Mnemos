//! Check 9 — `I-9`. Graceful shutdown leaves no container running and no stale
//! socket.
//!
//! This boots the **real** harness runtime in-process: `engram_harness_app::boot`
//! binds a portal listener, binds the provider socket, opens a registry and
//! wires the shutdown path. Then it plants two running containers with registry
//! rows — which is precisely what shutdown reads — and calls the real
//! `Runtime::stop`.
//!
//! The socket files are planted as ordinary files at the exact paths
//! `PortalState::control_socket` derives. Shutdown unlinks by path, so a file is
//! the observable: if the unlink step is skipped the file is still there, and a
//! real Engram socket would be too.

use std::path::PathBuf;

use engram_harness_app::{boot, HarnessConfig, Runtime};
use engram_harness_domain::{container_name, validate_external_id, ExternalId};

use crate::report::Outcome;
use crate::support::{free_port, unique_id, TempDir};

/// A payload long enough to still be running while shutdown acts.
const LONG_SLEEP: [&str; 2] = ["sleep", "300"];

/// What was planted, so the teardown knows what it owns.
#[derive(Default)]
struct Planted {
    /// Container names created by this check.
    names: Vec<String>,
    /// Control-socket paths written by this check.
    sockets: Vec<PathBuf>,
}

/// Check 9.
pub async fn nothing_left_running(context: &super::Context) -> Outcome {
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

    let dir = match TempDir::new("i9") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let port = match free_port() {
        Ok(port) => port,
        Err(error) => return Outcome::fail("setup failed", error),
    };

    let config = HarnessConfig {
        data_dir: dir.path().to_path_buf(),
        state_db: dir.join("harness.db"),
        provider_socket: dir.join("provider.sock"),
        http_addr: "127.0.0.1".to_owned(),
        http_port: port,
        token: None,
        docker_host: None,
        image: context.image.clone(),
        container_prefix: "eng-".to_owned(),
        runtime_uid: None,
        runtime_gid: None,
    };

    let runtime = match boot(config).await {
        Ok(runtime) => runtime,
        Err(error) => {
            return Outcome::fail(
                format!("boot failed: {error}"),
                "the real harness must boot for shutdown to be exercised",
            )
        }
    };

    // Plant two instances. A failure here is a real failure of the check, and it
    // still tears down everything it made before returning.
    let mut planted = Planted::default();
    if let Err(reason) = plant(&runtime, &driver, context, &mut planted).await {
        let tail = teardown(&driver, &mut planted, runtime).await;
        return Outcome::fail(planted.describe(), format!("{reason}; {tail}"));
    }

    // The real shutdown. Everything above exists so this call has something to
    // stop.
    let expected_stopped = planted.names.len();
    let report = runtime.stop().await;

    // Observe the daemon afterwards, not the harness's own opinion of itself.
    let mut still_running: Vec<String> = Vec::new();
    for name in &planted.names {
        match driver.docker.inspect(name).await {
            Ok(observed) if observed.running => still_running.push(name.clone()),
            // Removed, or exited: both are "not running".
            _ => {}
        }
    }
    let stale: Vec<String> = planted
        .sockets
        .iter()
        .filter(|socket| socket.exists())
        .map(|socket| socket.display().to_string())
        .collect();
    let provider_present = dir.join("provider.sock").exists();

    let stopped = report.as_ref().map(|report| report.stopped.len()).unwrap_or(0);
    let shutdown_error = match &report {
        Ok(_) => None,
        Err(error) => Some(error.to_string()),
    };
    let observed = format!(
        "stopped={stopped} still_running={still_running:?} stale_sockets={stale:?} \
         provider_socket_present={provider_present} shutdown_error={shutdown_error:?}"
    );

    // Shutdown stops containers; it does not remove them. Removing is this
    // check's job, on every path.
    for name in &planted.names {
        let _ = driver.remove_container(name).await;
    }

    let wanted = context.expects("i-9");
    if wanted == "2 running" {
        return Outcome::fail(
            observed,
            format!("expected {wanted}; shutdown must stop everything it owns"),
        );
    }
    if let Some(error) = shutdown_error {
        return Outcome::fail(observed, format!("shutdown reported a failure: {error}"));
    }
    if stopped != expected_stopped {
        return Outcome::fail(
            observed,
            format!("shutdown must report {expected_stopped} stopped containers"),
        );
    }
    if !still_running.is_empty() {
        return Outcome::fail(
            observed,
            "containers outlived shutdown; a hard kill of the harness would strand them",
        );
    }
    if !stale.is_empty() {
        return Outcome::fail(
            observed,
            "socket files outlived shutdown; the next start would have to heal them",
        );
    }
    if provider_present {
        return Outcome::fail(observed, "the provider socket outlived shutdown");
    }

    Outcome::pass(observed)
}

/// Start two real containers, insert their registry rows, and plant their socket
/// paths. Returns the first failure rather than stopping at it.
async fn plant(
    runtime: &Runtime,
    driver: &crate::Driver,
    context: &super::Context,
    planted: &mut Planted,
) -> Result<(), String> {
    for tag in ["nine-a", "nine-b"] {
        let id = mint(tag)?;
        let name = container_name(&id);
        let cmd: Vec<String> = LONG_SLEEP.iter().map(|part| (*part).to_owned()).collect();

        driver
            .start_container(&name, &context.image, id.as_str(), Some(cmd), None)
            .await
            .map_err(|error| format!("start {name}: {error}"))?;
        planted.names.push(name);

        // The registry row shutdown iterates. `insert_creating` + `commit_running`
        // is the same pair the create path uses, so the row is a real `running`
        // row rather than a hand-built one.
        let spec = runtime.state().spec(&id);
        runtime
            .state()
            .store
            .insert_creating(&spec, "h07-i9-token")
            .await
            .map_err(|error| format!("insert {}: {error}", id.as_str()))?;
        runtime
            .state()
            .store
            .commit_running(&id)
            .await
            .map_err(|error| format!("commit {}: {error}", id.as_str()))?;

        // The socket path shutdown unlinks, planted as a file so its absence
        // afterwards proves the unlink step ran.
        let socket = runtime.state().cfg.control_socket(&id);
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
        std::fs::write(&socket, b"stale")
            .map_err(|error| format!("plant {}: {error}", socket.display()))?;
        planted.sockets.push(socket);
    }
    Ok(())
}

/// Remove the containers this check made, then stop the runtime.
///
/// Consumes the runtime because `Runtime::stop` does: an early return must not
/// leave the listener or the provider socket bound.
async fn teardown(driver: &crate::Driver, planted: &mut Planted, runtime: Runtime) -> String {
    let mut notes = Vec::new();
    for name in &planted.names {
        if let Err(error) = driver.remove_container(name).await {
            notes.push(error);
        }
    }
    if let Err(error) = runtime.stop().await {
        notes.push(format!("shutdown: {error}"));
    }
    if notes.is_empty() {
        "cleanup ran".to_owned()
    } else {
        format!("cleanup problems: {}", notes.join("; "))
    }
}

fn mint(tag: &str) -> Result<ExternalId, String> {
    let raw = unique_id(tag);
    validate_external_id(&raw).map_err(|error| format!("minted id {raw} is invalid: {error}"))
}

impl Planted {
    /// What was planted, for an early-return message.
    fn describe(&self) -> String {
        format!(
            "planted containers={} sockets={}",
            self.names.len(),
            self.sockets.len()
        )
    }
}
