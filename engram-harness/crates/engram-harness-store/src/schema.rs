//! The registry schema, verbatim from `docs/impl/WP-H02-store.md`.
//!
//! `external_id TEXT PRIMARY KEY` is the uniqueness guarantee for invariant
//! I-3. There is deliberately no second index on it.

/// Canonical table definition. Applied by migration v1 and, as an idempotent
/// `CREATE TABLE IF NOT EXISTS`, on every open so a partially-created registry
/// heals itself without a version bump.
pub(crate) const INSTANCES_DDL: &str = "
CREATE TABLE IF NOT EXISTS instances (
  external_id    TEXT PRIMARY KEY,
  state          TEXT NOT NULL,
  docker_name    TEXT NOT NULL UNIQUE,
  data_dir       TEXT NOT NULL,
  control_socket TEXT NOT NULL,
  provider_socket TEXT NOT NULL,
  image          TEXT NOT NULL,
  token          TEXT NOT NULL,
  created_at     TEXT NOT NULL,
  updated_at     TEXT NOT NULL,
  restarts       INTEGER NOT NULL DEFAULT 0,
  exit_code      INTEGER,
  last_error     TEXT
);
";

/// The columns needed to rebuild an [`engram_harness_domain::InstanceRow`].
///
/// `token`, `image`, `data_dir` and the socket paths are stored but never
/// selected into a public row: the token is a credential and the portal never
/// returns a host path outside the configured data dir.
pub(crate) const INSTANCE_COLUMNS: &str =
    "external_id, state, docker_name, created_at, restarts, last_error, exit_code";
