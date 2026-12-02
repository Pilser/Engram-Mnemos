//! WP-H04 — the egress proxy, and the only process holding provider keys.
//!
//! A container dials a Unix socket under `/run/wrap/`, the harness injects the
//! credential outbound, and the provider answers. The socket is bound `0600` per
//! instance because the socket path *is* the identity: one socket per instance,
//! named after the id, so no caller-supplied header can borrow another
//! instance's key.
//!
//! The four rules this crate exists to keep:
//!
//! 1. the allow-list is four path suffixes, so the socket is not an open relay;
//! 2. an upstream status is relayed unchanged — a `401` stays a `401`;
//! 3. nothing is retried, cached or rewritten;
//! 4. no request or response body is ever logged.
//!
//! This is the *server* half of the transport Engram already has
//! (`mnemos-decision-gateway::transport_from_base`). Engram sends origin-form
//! request lines plus a `Host` header, and posts the path suffix after stripping
//! its own base — so routing matches on the tail.

mod bind;
mod config;
mod error;
mod forward;
mod identity;
mod routes;
mod serve;
mod upstream;
mod wire;

pub use bind::{bind, chmod, connect, is_live};
pub use config::{ProxyConfig, DEFAULT_TIMEOUT, SOCKET_MODE};
pub use error::{ProxyError, Result};
pub use forward::{client, forward, Relay};
pub use identity::{host_socket_path, identity, socket_for, PeerIdentity, INSTANCE_HEADER};
pub use routes::{allowed_paths, clean, owner, ROUTES};
pub use serve::Proxy;
pub use upstream::Upstream;
