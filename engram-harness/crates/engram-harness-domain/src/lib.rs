//! Pure domain types and functions for the Engram Harness.
//!
//! No I/O, no daemon clients and no filesystem access live here. This crate is the
//! single home of the external-id, naming, label and env-rendering contracts.

mod env;
mod id;
mod labels;
mod naming;
mod spec;
mod state;

#[cfg(test)]
mod tests;

pub use env::{instance_env, INJECTED_KEYS};
pub use id::{validate_external_id, ExternalId, IdError};
pub use labels::{id_from_labels, labels, LABEL_ID, LABEL_STATE};
pub use naming::{
    container_name, control_socket_path, data_root, provider_socket_path, CONTAINER_DATA_ROOT,
    CONTAINER_PROVIDER_SOCKET, CONTAINER_SOCKET_DIR,
};
pub use spec::{GlobalEnv, InstanceRow, InstanceSpec};
pub use state::InstanceState;
