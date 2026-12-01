// `test_store` builds the whole pipeline inside one async fn; without a raised
// limit the layout query overflows while type-checking it. Same attribute the
// binary and two other crates already carry.
#![recursion_limit = "256"]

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
pub use store::{memory_config, test_store, test_store_with_dim, TEST_EMBEDDING_DIM};

#[cfg(test)]
mod index_tests;
