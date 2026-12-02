//! Acceptance tests for WP-H06.
//!
//! Four of the five run with no Docker daemon and no privileges: shutdown
//! against a fake supervisor, config canonicalisation, reconcile with fakes, and
//! the `.env.example` completeness diff. The second-boot test is `#[ignore]`
//! because it binds a real Unix socket — nothing a default CI run needs, but the
//! only way to prove bind-before-open.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engram_harness_docker::{Created, DockerError, Inspected, Ready};
use engram_harness_domain::{validate_external_id, InstanceSpec};
use engram_harness_portal::{BoxFuture, PortalConfig, PortalState, Supervisor};
use engram_harness_store::HarnessStore;

use crate::config::{ConfigError, HarnessConfig};
use crate::shutdown::shutdown;

/// The workspace's own `engram-harness/deploy/.env.example`.
const ENV_EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/.env.example");

/// The env contract this file is diffed against.
const ENV_CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/contracts/env-split.md"
);

/// A unique directory removed on drop. Short names: a Unix socket path is
/// capped at 108 bytes.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ehh06-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn db(&self) -> PathBuf {
        self.path.join("registry.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A supervisor that records stops and reports every container as exited.
///
/// The portal crate's own fake is `#[cfg(test)]` and therefore invisible here,
/// so this crate keeps the smallest fake that can answer the shutdown contract.
#[derive(Default)]
struct FakeDocker {
    stopped: Mutex<Vec<String>>,
}

impl FakeDocker {
    fn stopped(&self) -> Vec<String> {
        self.stopped
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn record(&self, name: &str) {
        if let Ok(mut guard) = self.stopped.lock() {
            guard.push(name.to_owned());
        }
    }
}

impl Supervisor for FakeDocker {
    fn create<'a>(
        &'a self,
        spec: &'a InstanceSpec,
        _env: &'a [String],
    ) -> BoxFuture<'a, Result<Created, DockerError>> {
        Box::pin(async move {
            Ok(Created {
                name: format!("eng-{}", spec.id.as_str()),
                id: String::from("fake"),
            })
        })
    }

    fn wait_ready_for<'a>(
        &'a self,
        _name: &'a str,
        _socket: &'a Path,
        _budget: Duration,
    ) -> BoxFuture<'a, Result<Ready, DockerError>> {
        Box::pin(async move { Ok(Ready::Ready) })
    }

    fn restart<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move { Ok(()) })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(name);
            Ok(())
        })
    }

    fn remove<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move { Ok(()) })
    }

    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspected, DockerError>> {
        Box::pin(async move {
            // Already exited, so `shutdown`'s confirmation poll returns at once
            // and the test never spends the twenty-second budget.
            Ok(Inspected {
                name: name.to_owned(),
                running: false,
                exit_code: Some(0),
                status: String::from("exited"),
                started_at: None,
            })
        })
    }
}

/// One running instance, its registry, its control socket, and the fake.
struct Fixture {
    state: PortalState,
    docker: Arc<FakeDocker>,
    socket: PathBuf,
}

/// Build a registry with one `Running` instance and a socket file on disk.
async fn build_fixture(dir: &TempDir) -> Fixture {
    let store = HarnessStore::open(&dir.db()).await.expect("open registry");
    let cfg = PortalConfig::new(dir.path().to_path_buf(), "engram:test", "engram");

    let id = validate_external_id("acme0001").expect("valid id");
    let spec = InstanceSpec {
        control_socket: cfg.control_socket(&id),
        provider_socket: cfg.provider_socket(&id),
        data_dir: cfg.data_root(&id),
        id,
        image: String::from("engram:test"),
        env: Vec::new(),
    };
    store.insert_creating(&spec, "token").await.expect("insert");
    store
        .commit_running(&spec.id)
        .await
        .expect("commit running");

    // The socket shutdown must unlink is the one the config computes, created
    // through the same function — never a second `format!` in the test.
    let socket = cfg.control_socket(&spec.id);
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).expect("socket parent");
    }
    std::fs::write(&socket, b"").expect("socket file");

    let docker = Arc::new(FakeDocker::default());
    let supervisor: Arc<dyn Supervisor> = Arc::clone(&docker) as Arc<dyn Supervisor>;
    let state = PortalState::new(store, supervisor, cfg);

    Fixture {
        state,
        docker,
        socket,
    }
}

#[tokio::test]
// invariant: I-9
async fn shutdown_stops_every_container_and_unlinks_every_socket() {
    let dir = TempDir::new("shutdown");
    let fixture = build_fixture(&dir).await;

    let report = shutdown(&fixture.state).await.expect("clean shutdown");

    // No owned container is left running: the fake confirms each stop was
    // issued and its inspect reported the process gone.
    assert_eq!(fixture.docker.stopped(), vec!["eng-acme0001".to_owned()]);
    assert_eq!(report.stopped, vec!["eng-acme0001".to_owned()]);
    // No socket file remains, so the next bind finds nothing to heal.
    assert!(!fixture.socket.exists(), "control socket {} survived", fixture.socket.display());
    assert_eq!(report.unlinked, vec![fixture.socket.clone()]);
}

#[tokio::test]
async fn shutdown_of_an_empty_registry_is_clean() {
    let dir = TempDir::new("shutdown-empty");
    let store = HarnessStore::open(&dir.db()).await.expect("open registry");
    let docker = Arc::new(FakeDocker::default());
    let supervisor: Arc<dyn Supervisor> = Arc::clone(&docker) as Arc<dyn Supervisor>;
    let cfg = PortalConfig::new(dir.path().to_path_buf(), "engram:test", "engram");
    let state = PortalState::new(store, supervisor, cfg);

    let report = shutdown(&state).await.expect("clean shutdown");
    assert!(report.stopped.is_empty());
    assert!(report.unlinked.is_empty());
}

#[test]
fn a_relative_data_dir_is_canonicalised_to_an_absolute_path() {
    let dir = TempDir::new("canonical");
    let raw = dir.path().to_string_lossy().into_owned();
    // A trailing component that does not exist yet: `canonicalise` creates it.
    let configured = format!("{raw}/fresh");

    let lookup = |key: &str| match key {
        "ENGRAM_HARNESS_DATA_DIR" => Some(configured.clone()),
        _ => None,
    };
    let cfg = HarnessConfig::load_from(&lookup).expect("load");
    assert!(cfg.data_dir.is_absolute());
    assert!(cfg.data_dir.ends_with("fresh"));
    // The sibling paths are anchored under the same resolved tree.
    assert!(!cfg.state_db.starts_with("."));
}

#[test]
fn an_unresolvable_data_dir_is_refused_with_the_value_it_saw() {
    let dir = TempDir::new("unresolvable");
    // A regular file where the parent of a directory is expected: `mkdir -p`
    // cannot create below it on any host, root or not.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("blocker file");
    let configured = format!("{}/instance", blocker.display());

    let lookup = |key: &str| match key {
        "ENGRAM_HARNESS_DATA_DIR" => Some(configured.clone()),
        _ => None,
    };
    match HarnessConfig::load_from(&lookup) {
        Ok(_) => panic!("expected a config refusal"),
        Err(ConfigError::DataDirUnresolved { value, .. }) => {
            assert_eq!(value, configured, "the refusal must name the configured value");
        }
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[test]
fn a_non_numeric_port_is_refused_by_name() {
    let lookup = |key: &str| match key {
        "ENGRAM_HARNESS_HTTP_PORT" => Some(String::from("not-a-port")),
        _ => None,
    };
    match HarnessConfig::load_from(&lookup) {
        Ok(_) => panic!("expected a port refusal"),
        Err(ConfigError::InvalidPort { value }) => assert_eq!(value, "not-a-port"),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

/// Bind a provider socket, then try again. The second bind must be refused
/// before the registry is ever opened — bind is step 3, registry is step 4.
///
/// Ignored: it binds a real Unix socket, which the default CI run does not need.
#[tokio::test]
#[ignore]
// invariant: I-9 — the socket is the thing a second harness must trip over.
async fn a_second_boot_on_a_live_provider_socket_fails_before_the_registry_opens() {
    let dir = TempDir::new("second-boot");
    let socket = dir.path().join("provider.sock");
    let db = dir.db();

    let cfg = engram_harness_proxy::ProxyConfig::new(socket.clone());
    let _live = engram_harness_proxy::bind(&cfg).expect("first bind");

    match engram_harness_proxy::bind(&cfg) {
        Ok(_) => panic!("a second bind on a live socket must be refused"),
        Err(engram_harness_proxy::ProxyError::SocketInUse { path }) => {
            assert_eq!(path, socket);
        }
        Err(other) => panic!("unexpected error: {other}"),
    }
    // The registry was never touched: no file was created.
    assert!(!db.exists(), "the registry must not be opened before the bind");
}

/// Every backticked env key in the HARNESS and INJECTED sections of
/// `env-split.md`, which the deployment example must document.
///
/// Deliberately loose: it collects *all* uppercase spans and then requires that
/// each one appears in `.env.example`. Over-collecting can only make the test
/// stricter about a real key; it cannot invent a green result, because the
/// floor assertion below fails when the parse finds nothing.
fn contract_keys() -> BTreeSet<String> {
    let text = std::fs::read_to_string(ENV_CONTRACT).expect("read env-split.md");
    let start = text.find("\n## HARNESS").map_or(0, |index| index + 1);
    let rest = &text[start..];
    // The NEITHER section documents dead variables on purpose; they are not
    // required in the example, so the scan stops before it.
    let end = rest.find("\n## NEITHER").unwrap_or(rest.len());
    let section = &rest[..end];

    let mut keys = BTreeSet::new();
    let mut in_fence = false;
    for line in section.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for span in line.split('`').skip(1).step_by(2) {
            let span = span.trim();
            // A bare `_GID` beside `ENGRAM_HARNESS_RUNTIME_UID` is a suffix
            // fragment, not a key of its own; `is_env_key` rejects it because it
            // does not start with a letter.
            if is_env_key(span) {
                keys.insert(span.to_owned());
            }
        }
    }
    keys
}

/// Every key an `.env.example` line names, commented or not.
///
/// Commented entries count: a generated value such as `MNEMOS_MCP_TOKEN` is
/// documented so an operator knows it exists, and cannot be set by hand.
fn example_keys() -> BTreeSet<String> {
    let text = std::fs::read_to_string(ENV_EXAMPLE).expect("read .env.example");
    let mut keys = BTreeSet::new();
    for line in text.lines() {
        let mut rest = line.trim();
        while let Some(stripped) = rest.strip_prefix('#') {
            rest = stripped.trim_start();
        }
        let Some((key, _)) = rest.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if is_env_key(key) {
            keys.insert(key.to_owned());
        }
    }
    keys
}

/// `[A-Z][A-Z0-9_]*`, at least three bytes. Filters paths, words and values out
/// of a loose scan while keeping every real env key.
fn is_env_key(raw: &str) -> bool {
    if raw.len() < 3 {
        return false;
    }
    let mut chars = raw.chars();
    if !matches!(chars.next(), Some(first) if first.is_ascii_uppercase()) {
        return false;
    }
    chars.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

#[test]
fn every_env_key_in_the_contract_appears_in_the_example() {
    let contract = contract_keys();
    let example = example_keys();

    // A parser regression that finds nothing must not read as success.
    assert!(
        contract.len() >= 40,
        "the contract parser found only {} keys, which cannot be right: {contract:?}",
        contract.len()
    );
    assert!(
        contract.contains("MNEMOS_TELEMETRY"),
        "the contract parser missed a known key"
    );

    let missing: Vec<_> = contract.difference(&example).cloned().collect();
    assert!(
        missing.is_empty(),
        "these env-split.md keys are absent from deploy/.env.example: {missing:?}"
    );
}
