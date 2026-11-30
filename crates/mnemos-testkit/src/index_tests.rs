//! C14 — index completeness on a fresh store.

use crate::{memory_config, test_store, TEST_EMBEDDING_DIM};
use mnemos_storage::Storage;
use std::num::NonZeroUsize;

/// Every index the production setup creates exists on a fresh store, with no
/// manual setup by the test. `test_store()` itself fails if setup is broken.
#[tokio::test]
async fn c14_every_index_exists_on_a_fresh_store() {
    let config = memory_config();
    let storage = Storage::from_config(&config.storage)
        .await
        .expect("fresh in-memory store opens");
    let dim = NonZeroUsize::new(TEST_EMBEDDING_DIM).expect("fixture dim is nonzero");

    let report = mnemos_cli::ensure_indexes(&storage, dim)
        .await
        .expect("index setup succeeds on a fresh store");
    let mut found: Vec<String> = report
        .created
        .iter()
        .chain(report.present.iter())
        .cloned()
        .collect();
    found.sort();
    let mut expected = mnemos_cli::index_names();
    expected.sort();
    assert_eq!(found, expected, "fresh store is missing production indexes");

    // The helper runs the same setup, so a test that uses it cannot pass on a
    // store whose indexes were never created.
    let _from_helper = test_store().await;
}
