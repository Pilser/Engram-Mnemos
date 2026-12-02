//! WP-H05 — the HTTP portal.
//!
//! One endpoint where an external service creates an Engram instance and then
//! drives *that* instance by id. The portal routes; it does not reimplement
//! Engram's surface. Status-shaped routes are rebuilt from the fields the
//! harness publishes, opaque routes are forwarded byte for byte, and every
//! refusal is named. See `engram-harness/docs/contracts/portal-api.md`.
//!
//! Nothing here defines a lifecycle: `InstanceState` is imported from
//! `engram-harness-domain`, so there is exactly one state machine in the
//! workspace.

mod auth;
mod create;
mod delete;
mod lifecycle_routes;
mod liveness;
mod passthrough;
mod refusal;
mod respond;
mod routes;
mod serve;
mod state;
mod status_view;
mod supervisor;
mod unix;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

pub use auth::{is_authorized, scrubbable};
pub use create::{create, CreateRequest, CreateResponse, DockerSummary, Sockets};
pub use delete::{delete, parse_id, DeleteOptions, DeleteResponse};
pub use lifecycle_routes::{restart, show, RestartResponse};
pub use liveness::{
    cached_ids, liveness_at, liveness_of, refresh_after, refresh_once, spawn_refresher, Liveness,
    LivenessCache,
};
pub use passthrough::{
    forward, health, ready, ready_with, stats, status_of, status_of_with, UpstreamRequest,
    UpstreamResponse, DEFAULT_TIMEOUT,
};
pub use refusal::{docker_refusal, visible, Refusal};
pub use respond::Body;
pub use routes::{route, InstanceDetail, InstanceSummary, StatsView};
pub use serve::{bind_and_serve, serve};
pub use state::{PortalConfig, PortalState};
pub use status_view::{StatusView, StorageHint, TransportHint};
pub use supervisor::{BoxFuture, RealSupervisor, Supervisor};
pub use unix::Upstream;
pub use passthrough::HealthAnswer;
