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
/// Prefer [`test_store_guarded`] in tests that recall afterwards: see the note
/// there about the engine's process-wide index registry.
pub async fn test_store_with_dim(dim: usize) -> Storage {
    isolate_env();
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

/// A store plus the process-wide engine lock, held until the guard drops.
///
/// The embedded in-memory engine registers vector/text indexes in process
/// memory rather than per database name, so a test that creates its index and
/// then yields (awaits) can find it replaced by another test's
/// `ensure_indexes`. Holding this guard for the duration of the test is the
/// only reliable isolation on this engine build. It serialises tests inside
/// one crate — acceptable for the invariant suite, which is small.
pub struct GuardedStore {
    /// The store, private to this test.
    pub storage: Storage,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

/// Take the engine lock and build a store while holding it.
///
/// The guard lives as long as the returned value, so bind it:
/// `let store = test_store_guarded().await;` then `store.storage`.
///
/// # Panics
///
/// As [`test_store`].
pub async fn test_store_guarded() -> GuardedStore {
    // `Arc::new` is not const, so the mutex is created once via LazyLock and
    // leaked: the guard must outlive the call, which `lock_owned` requires.
    static ENGINE: std::sync::LazyLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
        std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Mutex::new(())));
    let guard = std::sync::Arc::clone(&ENGINE).lock_owned().await;
    let storage = test_store_with_dim(TEST_EMBEDDING_DIM).await;
    GuardedStore { storage, _guard: guard }
}
