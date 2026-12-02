//! WP-H06 — the `engram-harness` binary.
//!
//! Wiring only. Every decision lives in a crate below this one:
//!
//! * `engram-harness-domain` — ids, naming, labels, the INJECTED env table;
//! * `engram-harness-store` — the registry and its migrations;
//! * `engram-harness-docker` — the container lifecycle and the readiness gate;
//! * `engram-harness-proxy` — the egress socket and the provider keys;
//! * `engram-harness-portal` — the HTTP surface and its named refusals.
//!
//! This crate adds four things and no more: config loading and canonicalisation,
//! the boot order (bind before open), the reconcile report, and a shutdown that
//! leaves nothing running.

mod boot;
mod config;
mod provider;
mod reconcile;
mod shutdown;
mod supervise;

#[cfg(test)]
mod tests;

pub use boot::{boot, BootError, Runtime, SocketGuard};
pub use config::{ConfigError, HarnessConfig};
pub use provider::proxy_config;
pub use reconcile::ReconcileReport;
pub use shutdown::{ShutdownError, ShutdownReport};
pub use supervise::{decide, Decision, MAX_RESTARTS};
