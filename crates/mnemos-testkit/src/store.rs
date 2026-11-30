//! One private in-memory store per test, with every production index created.

use crate::env::{isolate_env, unique_name};
use mnemos_core::{
    ArtifactsConfig, ConsolidationConfig, DecisionsConfig, DocumentsConfig, LlmConfig, MnemosConfig,
    StimulationConfig, StorageBackend, StorageConfig, TransportConfig,
};
use mnemos_storage::Storage;
use std::num::NonZeroUsize;

/// Vector dimension used by the test embedder and the indexes in `test_store`.
/// Keep fixtures at this dimension: a Helix vector index rejects other sizes.
pub const TEST_EMBEDDING_DIM: usize = 8;

/// A config pointing at a private in-memory backend (never a disk path).
#[must_use]
pub fn memory_config() -> MnemosConfig {
    MnemosConfig {
        storage: StorageConfig {
            url: "http://127.0.0.1:0".to_string(),
            data_root: String::new(),
            database: unique_name("store"),
            backend: StorageBackend::EmbeddedMemory,
            object_bucket: String::new(),
            object_region: "us-east-1".to_string(),
            object_endpoint: None,
            object_allow_http: false,
        },
        llm: LlmConfig::default(),
        stimulation: StimulationConfig::default(),
        consolidation: ConsolidationConfig::default(),
        artifacts: ArtifactsConfig::default(),
        documents: DocumentsConfig::default(),
        decisions: DecisionsConfig {
            enabled: false,
            ..DecisionsConfig::default()
        },
        transport: TransportConfig::default(),
    }
}

/// One in-memory store with every index created at [`TEST_EMBEDDING_DIM`].
///
/// # Panics
///
/// Panics when the embedded engine cannot open or index setup fails; a test
/// that silently runs without indexes is worse than a failed test.
pub async fn test_store() -> Storage {
    test_store_with_dim(TEST_EMBEDDING_DIM).await
}

/// Same as [`test_store`], for fixtures whose embedder uses another dimension.
///
/// # Panics
///
/// Panics on engine/index failure or when `dim` is zero.
///
/// Prefer [`shared_store`] in tests that recall afterwards: the embedded
/// in-memory engine registers indexes process-globally, so per-test stores
/// fight over the same registration.
pub async fn test_store_with_dim(dim: usize) -> Storage {
    isolate_env();
    // Every store creation takes the engine lock for its duration. The
    // embedded in-memory engine does not isolate indexes per database name, so
    // an unguarded `ensure_indexes` can replace the index of a store another
    // test is mid-recall on. `shared_store` avoids the problem entirely by
    // creating one store for the whole test binary.
    let _setup = engine_lock().lock().await;
    build_store(dim).await
}

/// Open a store and create every index. The caller must hold [`engine_lock`].
async fn build_store(dim: usize) -> Storage {
    let config = memory_config();
    let storage = Storage::from_config(&config.storage)
        .await
        .expect("in-memory storage opens");
    let dim = NonZeroUsize::new(dim).expect("embedding dimension must be nonzero");
    mnemos_cli::ensure_indexes(&storage, dim)
        .await
        .expect("all production indexes created on the test store");
    storage
}

/// The process-wide engine lock every store creation shares.
///
/// `Arc::new` is not const, so it lives in a `LazyLock`; `lock_owned` needs an
/// owned handle, which is why this returns a clone of the `Arc`.
fn engine_lock() -> &'static std::sync::Arc<tokio::sync::Mutex<()>> {
    static ENGINE: std::sync::LazyLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
        std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Mutex::new(())));
    &ENGINE
}

/// A store plus a lock held for the test's whole body.
///
/// The engine's index registration is process-global and every
/// `#[tokio::test]` has its own runtime, so the only safe arrangement is:
/// one store per test, with every other test excluded from creating a store
/// while this one runs. Bind the value for the test's duration.
pub struct ExclusiveStore {
    /// The store, private to this test.
    pub storage: Storage,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

/// Take the engine lock and build a store while holding it.
///
/// # Panics
///
/// As [`test_store`].
pub async fn exclusive_store() -> ExclusiveStore {
    let guard = std::sync::Arc::clone(engine_lock()).lock_owned().await;
    let storage = build_store(TEST_EMBEDDING_DIM).await;
    ExclusiveStore {
        storage,
        _guard: guard,
    }
}
