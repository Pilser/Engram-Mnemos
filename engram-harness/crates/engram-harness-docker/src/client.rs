//! The Docker client and runtime-uid discovery.
//!
//! [`Docker::connect`] performs no daemon I/O: a missing daemon is first
//! noticed by whichever lifecycle call needs it. The image's `config.user` is
//! read once and cached; an explicit env override wins and skips inspection.

use std::sync::OnceLock;
use std::time::Duration;

use bollard::Docker as BollardDocker;

use crate::error::DockerError;

/// How long a restart waits for `inspect` to confirm the process exited.
const STOP_CONFIRM_BUDGET: Duration = Duration::from_secs(20);
/// Poll interval while waiting for stop confirmation.
const STOP_CONFIRM_POLL: Duration = Duration::from_millis(200);

/// Adapter-level settings. Only non-secret values live here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerConfig {
    /// Explicit daemon address. `None` → `connect_with_defaults()`, which
    /// itself honours `DOCKER_HOST` and the local socket.
    pub host: Option<String>,
    /// `ENGRAM_HARNESS_RUNTIME_UID` / `_GID` override. When set, the image is
    /// never inspected for its `USER`.
    pub runtime_uid: Option<(u32, u32)>,
    /// Bounded wait for a confirmed stop during [`Docker::restart`].
    pub stop_confirm_budget: Duration,
    /// Poll interval for that wait.
    pub stop_confirm_poll: Duration,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            host: None,
            runtime_uid: runtime_override_from_env(),
            stop_confirm_budget: STOP_CONFIRM_BUDGET,
            stop_confirm_poll: STOP_CONFIRM_POLL,
        }
    }
}

/// Read the air-gapped-host override. A uid with no gid uses the uid as gid;
/// a gid with no uid is ignored (it cannot name a user on its own).
fn runtime_override_from_env() -> Option<(u32, u32)> {
    let uid = std::env::var("ENGRAM_HARNESS_RUNTIME_UID")
        .ok()
        .and_then(|raw| raw.parse::<u32>().ok())?;
    let gid = std::env::var("ENGRAM_HARNESS_RUNTIME_GID")
        .ok()
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(uid);
    Some((uid, gid))
}

/// Parse an image `USER` of the form `uid`, `uid:gid`, `:` or empty.
///
/// Named users are refused rather than guessed: chowning the data root to the
/// wrong uid produces a container that boots and then silently fails to
/// persist. Operators of images with named users set the env override.
pub(crate) fn parse_image_user(user: &str) -> Result<(u32, u32), DockerError> {
    let user = user.trim();
    if user.is_empty() || user == ":" {
        return Ok((0, 0));
    }
    let mut parts = user.splitn(2, ':');
    let uid = parts
        .next()
        .unwrap_or("")
        .parse::<u32>()
        .map_err(|_| DockerError::invalid("image user", "expected numeric uid or uid:gid"))?;
    let gid = match parts.next() {
        None | Some("") => uid,
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| DockerError::invalid("image user", "expected numeric gid"))?,
    };
    Ok((uid, gid))
}

/// The only crate that talks to the Docker Engine.
pub struct Docker {
    pub(crate) client: BollardDocker,
    pub(crate) cfg: DockerConfig,
    cached_uid: OnceLock<(u32, u32)>,
}

impl Docker {
    /// Build a client. Performs no daemon I/O; the first call discovers a
    /// missing daemon.
    ///
    /// # Errors
    /// [`DockerError::Connect`] if bollard cannot build a client for the host.
    pub fn connect(cfg: &DockerConfig) -> Result<Self, DockerError> {
        let client = match cfg.host.as_deref() {
            Some(host) => BollardDocker::connect_with_host(host),
            None => BollardDocker::connect_with_defaults(),
        }
        .map_err(|error| DockerError::Connect(error.to_string()))?;
        Ok(Self {
            client,
            cfg: cfg.clone(),
            cached_uid: OnceLock::new(),
        })
    }

    /// `config.user` from `inspect_image`, cached. The env override wins.
    ///
    /// # Errors
    /// [`DockerError::ImageMissing`] for a 404, [`DockerError::Docker`] for any
    /// other engine failure, [`DockerError::Invalid`] for a named `USER`.
    pub async fn runtime_uid(&self, image: &str) -> Result<(u32, u32), DockerError> {
        if let Some(pair) = self.cfg.runtime_uid {
            return Ok(pair);
        }
        if let Some(pair) = self.cached_uid.get() {
            return Ok(*pair);
        }
        let inspected = match self.client.inspect_image(image).await {
            Ok(value) => value,
            Err(error) if crate::error::is_status(&error, 404) => {
                return Err(DockerError::ImageMissing {
                    image: image.to_owned(),
                })
            }
            Err(error) => return Err(DockerError::docker("inspect image", error)),
        };
        let user = inspected
            .config
            .and_then(|config| config.user)
            .unwrap_or_default();
        let pair = parse_image_user(&user)?;
        // A concurrent caller may win the race; either value is the same image.
        let _ = self.cached_uid.set(pair);
        Ok(pair)
    }

    /// The configuration this client was built with.
    pub fn config(&self) -> &DockerConfig {
        &self.cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numeric_image_users() {
        assert_eq!(parse_image_user("").expect("empty user"), (0, 0));
        assert_eq!(parse_image_user("10001").expect("uid"), (10_001, 10_001));
        assert_eq!(
            parse_image_user("10001:20002").expect("uid:gid"),
            (10_001, 20_002)
        );
        assert_eq!(parse_image_user(" 7:9 ").expect("spaces"), (7, 9));
    }

    #[test]
    fn refuses_named_image_users() {
        assert!(parse_image_user("member").is_err());
        assert!(parse_image_user("10001:staff").is_err());
    }
}
