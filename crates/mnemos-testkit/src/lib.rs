//! `mnemos-testkit`: hermetic fixtures for the invariant suite.
//!
//! Every helper opens a private in-memory store with **all** production
//! indexes created. No test here or in a consumer crate touches
//! `./data/helix`, a real socket, or a provider.

mod embedders;
mod env;
mod store;

pub use embedders::{CountingEmbedder, FixedEmbedder};
pub use env::{temp_dir, TestDir};
pub use store::{
    exclusive_store, memory_config, test_store, test_store_with_dim,
    ExclusiveStore,
    TEST_EMBEDDING_DIM,
};

#[cfg(test)]
mod index_tests;
