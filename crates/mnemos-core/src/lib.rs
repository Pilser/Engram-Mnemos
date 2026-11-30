//! mnemos-core: canonical types, config, errors.
//!
//! Pure logic, minimal deps. Every other crate depends on these
//! definitions — do not change field names without updating all
//! downstream crates.

pub mod config;
pub mod edges;
pub mod error;
pub mod math;
pub mod nodes;
pub mod status;
pub mod transport;
pub mod types;

pub use config::*;
pub use edges::*;
pub use error::*;
pub use math::*;
pub use nodes::*;
pub use status::*;
pub use transport::*;
pub use types::*;
