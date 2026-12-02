//! Filesystem tests for the registry. No Docker, no network, no `tempfile`
//! dependency: each test owns a uniquely named directory under `temp_dir()`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use engram_harness_domain::{container_name, validate_external_id, InstanceSpec, InstanceState};

use crate::error::StoreError;
use crate::open::HarnessStore;

/// A unique directory removed on drop.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "engram-harness-store-{tag}-{}-{seq}",
            std::process::id()
        ));
        if let Err(error) = std::fs::create_dir_all(&path) {
            panic!("cannot create test dir {}: {error}", path.display());
        }
        Self { path }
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

fn spec(id: &str, data_dir: &str) -> InstanceSpec {
    let id = validate_external_id(id).expect("valid test id");
    InstanceSpec {
        id: id.clone(),
        image: "engram:test".to_owned(),
        data_dir: PathBuf::from(data_dir),
        control_socket: PathBuf::from(format!("/run/engram/{}.sock", id.as_str())),
        provider_socket: PathBuf::from(format!("/run/wrap/{}.sock", id.as_str())),
        env: Vec::new(),
    }
}

async fn open(path: &Path) -> Result<HarnessStore, StoreError> {
    HarnessStore::open(path).await
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn store_is_send_sync() {
    assert_send_sync::<HarnessStore>();
}

/// Test 1 — a duplicate id is refused and the first row (including its
/// container name, data dir and bearer token) is untouched.
// invariant: I-3
#[tokio::test]
async fn duplicate_id_never_mutates_live_row() -> Result<(), StoreError> {
    let dir = TempDir::new("duplicate");
    let store = open(&dir.db()).await?;
    let first = spec("alpha-one", "/first/data");
    store.insert_creating(&first, "token-first").await?;

    let second = spec("alpha-one", "/second/data");
    match store.insert_creating(&second, "token-second").await {
        Err(StoreError::Exists(_)) => {}
        other => panic!("expected Exists, got {other:?}"),
    }

    let row = store.get(&first.id).await?.expect("first row survives");
    assert_eq!(row.docker_name, container_name(&first.id));
    assert_eq!(row.state, InstanceState::Creating);
    assert_eq!(
        store
            .debug_scalar("SELECT data_dir FROM instances WHERE external_id = 'alpha-one'")
            .await?
            .as_deref(),
        Some("/first/data")
    );
    assert_eq!(
        store
            .debug_scalar("SELECT token FROM instances WHERE external_id = 'alpha-one'")
            .await?
            .as_deref(),
        Some("token-first")
    );
    Ok(())
}

/// Test 2 — open, migrate, reopen: `user_version` is stable and no step re-runs.
#[tokio::test]
async fn migrations_are_idempotent_across_reopen() -> Result<(), StoreError> {
    let dir = TempDir::new("reopen");
    let path = dir.db();
    let store = open(&path).await?;
    assert_eq!(store.debug_scalar_i64("PRAGMA user_version").await?, Some(1));
    store.insert_creating(&spec("beta", "/b"), "t").await?;
    drop(store);

    let reopened = open(&path).await?;
    assert_eq!(
        reopened.debug_scalar_i64("PRAGMA user_version").await?,
        Some(1)
    );
    assert_eq!(reopened.list().await?.len(), 1);
    assert_eq!(
        reopened
            .debug_scalar_i64(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='instances'"
            )
            .await?,
        Some(1)
    );
    Ok(())
}

/// Test 3 — an old file that reports v1 but has no `instances` table gains it
/// on open through the unconditional `CREATE TABLE IF NOT EXISTS` batch, with
/// no version bump.
#[tokio::test]
async fn old_file_gains_table_without_version_bump() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("old-file");
    let path = dir.db();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let path_text = path.to_string_lossy();
    let database = turso::Builder::new_local(path_text.as_ref()).build().await?;
    let connection = database.connect()?;
    let mut rows = connection.query("PRAGMA user_version = 1", ()).await?;
    while rows.next().await?.is_some() {}
    drop(rows);
    drop(connection);
    drop(database);

    let store = open(&path).await?;
    assert_eq!(store.debug_scalar_i64("PRAGMA user_version").await?, Some(1));
    assert_eq!(
        store
            .debug_scalar_i64(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='instances'"
            )
            .await?,
        Some(1)
    );
    Ok(())
}

/// Test 4 — `PRAGMA journal_mode` is `wal` after open.
#[tokio::test]
async fn journal_mode_is_wal() -> Result<(), StoreError> {
    let dir = TempDir::new("wal");
    let store = open(&dir.db()).await?;
    assert_eq!(
        store.debug_scalar("PRAGMA journal_mode").await?.as_deref(),
        Some("wal")
    );
    Ok(())
}

/// Test 5 — a cloned handle sees the insert because both handles share the
/// one connection: never a second connection to the same file.
#[tokio::test]
async fn cloned_handle_sees_insert_on_same_connection() -> Result<(), StoreError> {
    let dir = TempDir::new("shared");
    let store = open(&dir.db()).await?;
    let other = store.clone();
    assert!(
        Arc::ptr_eq(store.connection(), other.connection()),
        "clones share the one connection"
    );
    let sample = spec("gamma", "/g");
    store.insert_creating(&sample, "tok").await?;
    assert!(other.get(&sample.id).await?.is_some());
    Ok(())
}

/// Test 6 — `Creating → Running` succeeds; `Running → Running` is an
/// `InvalidTransition`.
#[tokio::test]
async fn state_transitions_are_conditional() -> Result<(), StoreError> {
    let dir = TempDir::new("transitions");
    let store = open(&dir.db()).await?;
    let sample = spec("delta", "/d");
    store.insert_creating(&sample, "tok").await?;

    store
        .mark_state(&sample.id, InstanceState::Running, None, None)
        .await?;
    assert_eq!(
        store.get(&sample.id).await?.expect("row").state,
        InstanceState::Running
    );
    match store
        .mark_state(&sample.id, InstanceState::Running, None, None)
        .await
    {
        Err(StoreError::InvalidTransition) => {}
        other => panic!("expected InvalidTransition, got {other:?}"),
    }
    Ok(())
}

/// The remaining repository methods round-trip against the same file.
#[tokio::test]
async fn repository_round_trip() -> Result<(), StoreError> {
    let dir = TempDir::new("roundtrip");
    let store = open(&dir.db()).await?;
    let sample = spec("epsilon", "/e");
    store.insert_creating(&sample, "tok").await?;
    store.commit_running(&sample.id).await?;
    assert_eq!(
        store.get(&sample.id).await?.expect("row").state,
        InstanceState::Running
    );

    assert_eq!(store.bump_restarts(&sample.id).await?, 1);
    assert_eq!(store.bump_restarts(&sample.id).await?, 2);
    assert_eq!(store.get(&sample.id).await?.expect("row").restarts, 2);
    assert_eq!(store.list().await?.len(), 1);

    assert!(store.delete(&sample.id).await?);
    assert!(!store.delete(&sample.id).await?);
    assert!(store.get(&sample.id).await?.is_none());
    Ok(())
}
