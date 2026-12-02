//! Harness configuration, loaded once from the environment.
//!
//! The one rule this module exists for: `ENGRAM_HARNESS_DATA_DIR` is
//! **canonicalised** and the resolved absolute path is what the process uses
//! from then on. A relative path re-resolved from a different working directory
//! on the next start creates a fresh tree, which looks exactly like total data
//! loss. So the path is created if absent, resolved to an absolute form, and a
//! path that cannot be resolved is a named error carrying the value it refused.
//!
//! The sibling paths (`STATE_DB`, `PROVIDER_SOCKET`) are anchored to the same
//! resolved tree: a relative one resolves against the canonicalised data dir, so
//! a restart from another CWD cannot silently point at a second registry.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Default data root, matching `docs/contracts/env-split.md`.
pub const DEFAULT_DATA_DIR: &str = "./engram-harness";
/// Default registry file.
pub const DEFAULT_STATE_DB: &str = "./engram-harness/harness.db";
/// Default egress listener.
pub const DEFAULT_PROVIDER_SOCKET: &str = "./engram-harness/provider.sock";
/// Default portal bind address: loopback.
pub const DEFAULT_HTTP_ADDR: &str = "127.0.0.1";
/// Default portal port.
pub const DEFAULT_HTTP_PORT: u16 = 8787;
/// Default image, one for every instance.
pub const DEFAULT_IMAGE: &str = "engram:0.1.0";
/// Default container-name prefix. Discovery uses labels, never this.
pub const DEFAULT_CONTAINER_PREFIX: &str = "eng-";
/// Value of `MNEMOS_UNIX_SOCKET_GROUP` inside a container.
///
/// `env-split.md` names no harness-side variable for it, so this constant is
/// the single place the value is decided; there is no second spelling.
pub const DEFAULT_SOCKET_GROUP: &str = "engram";

/// Everything the harness reads once at start. Immutable after [`HarnessConfig::load`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessConfig {
    /// Root for per-instance data, **canonicalised** (`ENGRAM_HARNESS_DATA_DIR`).
    pub data_dir: PathBuf,
    /// The turso registry file (`ENGRAM_HARNESS_STATE_DB`).
    pub state_db: PathBuf,
    /// The egress listener (`ENGRAM_HARNESS_PROVIDER_SOCKET`).
    pub provider_socket: PathBuf,
    /// Portal bind address (`ENGRAM_HARNESS_HTTP_ADDR`).
    pub http_addr: String,
    /// Portal port (`ENGRAM_HARNESS_HTTP_PORT`).
    pub http_port: u16,
    /// Portal bearer (`ENGRAM_HARNESS_TOKEN`). `None` = loopback trust only.
    pub token: Option<String>,
    /// Explicit Docker host, or `None` for bollard's defaults.
    pub docker_host: Option<String>,
    /// The one image reference for every instance.
    pub image: String,
    /// Container-name prefix. Read for the log line only.
    pub container_prefix: String,
    /// Runtime uid override, or `None` to read it from the image.
    pub runtime_uid: Option<u32>,
    /// Runtime gid override, or `None` to read it from the image.
    pub runtime_gid: Option<u32>,
}

/// Named refusals from [`HarnessConfig::load`].
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The data dir could not be created or canonicalised. Always names the value.
    #[error("cannot resolve ENGRAM_HARNESS_DATA_DIR {value:?}: {source}")]
    DataDirUnresolved {
        /// The value exactly as the environment spelled it.
        value: String,
        /// Why it could not be resolved.
        #[source]
        source: std::io::Error,
    },

    /// Canonicalisation returned a relative path, which cannot happen on a
    /// healthy filesystem; refusing beats guessing.
    #[error("ENGRAM_HARNESS_DATA_DIR {value:?} did not resolve to an absolute path")]
    DataDirNotAbsolute {
        /// The value exactly as the environment spelled it.
        value: String,
    },

    /// `ENGRAM_HARNESS_HTTP_PORT` is not a port number.
    #[error("ENGRAM_HARNESS_HTTP_PORT {value:?} is not a port number (expected 1-65535)")]
    InvalidPort {
        /// The rejected value.
        value: String,
    },

    /// The portal bind address could not be turned into a socket address.
    #[error("ENGRAM_HARNESS_HTTP_ADDR {value:?} is not a bindable address")]
    InvalidAddr {
        /// `addr:port`, so the refusal names the whole thing.
        value: String,
    },

    /// A runtime uid/gid override is not a number.
    #[error("{var} {value:?} is not a numeric uid/gid")]
    InvalidUid {
        /// The variable that was rejected.
        var: &'static str,
        /// The rejected value.
        value: String,
    },
}

impl HarnessConfig {
    /// Load from the process environment.
    ///
    /// # Errors
    /// [`ConfigError::DataDirUnresolved`] when the data dir cannot be resolved,
    /// plus the four malformed-value refusals.
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_from(&|key: &str| std::env::var(key).ok())
    }

    /// Load from a lookup, so a test can supply a map instead of mutating the
    /// process environment (which is global and racy between tests).
    ///
    /// # Errors
    /// As [`HarnessConfig::load`].
    pub fn load_from(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let data_value =
            non_empty(lookup("ENGRAM_HARNESS_DATA_DIR")).unwrap_or_else(|| DEFAULT_DATA_DIR.to_owned());
        let data_dir = canonicalise(&data_value)?;

        // The registry and the socket are anchored under the canonicalised data
        // dir, never the CWD. Their contract defaults (`./engram-harness/...`)
        // already describe that layout, so an unset variable and an explicit
        // relative one both land in the same resolved tree: `<data_dir>/<leaf>`.
        let state_db = sibling(lookup("ENGRAM_HARNESS_STATE_DB"), DEFAULT_STATE_DB, &data_dir);
        let provider_socket = sibling(
            lookup("ENGRAM_HARNESS_PROVIDER_SOCKET"),
            DEFAULT_PROVIDER_SOCKET,
            &data_dir,
        );

        let http_addr =
            non_empty(lookup("ENGRAM_HARNESS_HTTP_ADDR")).unwrap_or_else(|| DEFAULT_HTTP_ADDR.to_owned());
        let http_port = parse_port(lookup("ENGRAM_HARNESS_HTTP_PORT"))?;

        Ok(Self {
            data_dir,
            state_db,
            provider_socket,
            http_addr,
            http_port,
            token: non_empty(lookup("ENGRAM_HARNESS_TOKEN")),
            docker_host: non_empty(lookup("ENGRAM_HARNESS_DOCKER_HOST")),
            image: non_empty(lookup("ENGRAM_HARNESS_IMAGE"))
                .unwrap_or_else(|| DEFAULT_IMAGE.to_owned()),
            container_prefix: non_empty(lookup("ENGRAM_HARNESS_CONTAINER_PREFIX"))
                .unwrap_or_else(|| DEFAULT_CONTAINER_PREFIX.to_owned()),
            runtime_uid: parse_uid("ENGRAM_HARNESS_RUNTIME_UID", lookup("ENGRAM_HARNESS_RUNTIME_UID"))?,
            runtime_gid: parse_uid("ENGRAM_HARNESS_RUNTIME_GID", lookup("ENGRAM_HARNESS_RUNTIME_GID"))?,
        })
    }

    /// The address the portal listener binds.
    ///
    /// # Errors
    /// [`ConfigError::InvalidAddr`] when the pair is neither an IP literal nor a
    /// resolvable host.
    pub fn bind_addr(&self) -> Result<SocketAddr, ConfigError> {
        let text = format!("{}:{}", self.http_addr, self.http_port);
        if let Ok(addr) = text.parse::<SocketAddr>() {
            return Ok(addr);
        }
        (self.http_addr.as_str(), self.http_port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut resolved| resolved.next())
            .ok_or(ConfigError::InvalidAddr { value: text })
    }

    /// The runtime uid/gid pair to hand to the Docker adapter, when overridden.
    ///
    /// A uid with no gid uses the uid as gid; a gid with no uid is ignored
    /// because it cannot name a user on its own. Same rule as
    /// `engram-harness-docker`'s own env read, applied here so the decision is
    /// made once from the already-parsed config.
    #[must_use]
    pub fn runtime_override(&self) -> Option<(u32, u32)> {
        let uid = self.runtime_uid?;
        Some((uid, self.runtime_gid.unwrap_or(uid)))
    }

    /// Log the resolved paths. The absolute data dir is the thing an operator
    /// needs when a restart "lost" its data.
    pub fn log_resolved(&self) {
        eprintln!(
            "engram-harness: data dir {} (absolute, canonicalised)",
            self.data_dir.display()
        );
        eprintln!("engram-harness: registry {}", self.state_db.display());
        eprintln!(
            "engram-harness: provider socket {}",
            self.provider_socket.display()
        );
    }
}

/// Create the data dir if absent, then resolve it to an absolute path.
fn canonicalise(raw: &str) -> Result<PathBuf, ConfigError> {
    std::fs::create_dir_all(raw).map_err(|source| ConfigError::DataDirUnresolved {
        value: raw.to_owned(),
        source,
    })?;
    let resolved = std::fs::canonicalize(raw).map_err(|source| ConfigError::DataDirUnresolved {
        value: raw.to_owned(),
        source,
    })?;
    if !resolved.is_absolute() {
        return Err(ConfigError::DataDirNotAbsolute {
            value: raw.to_owned(),
        });
    }
    Ok(resolved)
}

/// A variable with an empty or whitespace-only value counts as unset.
fn non_empty(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Resolve a sibling path against the canonicalised data dir.
///
/// An absolute value is kept as given. A relative one is joined onto the data
/// dir, so `ENGRAM_HARNESS_STATE_DB=harness.db` means `<data_dir>/harness.db` —
/// never a file under whatever CWD the process started in. That is the same
/// data-loss bug the data dir itself is canonicalised for.
fn sibling(raw: Option<String>, default: &str, data_dir: &Path) -> PathBuf {
    let value = PathBuf::from(non_empty(raw).unwrap_or_else(|| default.to_owned()));
    if value.is_absolute() {
        return value;
    }
    // Only the leaf survives: the parent in a relative value is the CWD-relative
    // directory this function exists to stop using.
    match value.file_name() {
        Some(name) => data_dir.join(name),
        None => data_dir.join(&value),
    }
}

/// Parse the portal port, or the contract default when unset.
fn parse_port(raw: Option<String>) -> Result<u16, ConfigError> {
    match non_empty(raw) {
        Some(value) => value.parse::<u16>().map_err(|_| ConfigError::InvalidPort { value }),
        None => Ok(DEFAULT_HTTP_PORT),
    }
}

/// Parse a uid/gid override, or `None` when unset.
fn parse_uid(var: &'static str, raw: Option<String>) -> Result<Option<u32>, ConfigError> {
    match non_empty(raw) {
        Some(value) => value
            .parse::<u32>()
            .map(Some)
            .map_err(|_| ConfigError::InvalidUid { var, value }),
        None => Ok(None),
    }
}
