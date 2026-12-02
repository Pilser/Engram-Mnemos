//! Delete — stop, remove, and optionally purge.
//!
//! `purge` is the only destructive operation in the system, so it requires an
//! explicit `confirm` equal to the instance id. A wrong `confirm` is a `422`
//! and nothing is removed.

use std::path::Path;

use engram_harness_domain::{validate_external_id, ExternalId};
use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::refusal::{docker_refusal, visible, Refusal};
use crate::state::PortalState;

/// Options parsed from the query string of `DELETE /instances/<id>`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DeleteOptions {
    /// Remove the data root as well. Irreversible.
    #[serde(default)]
    pub purge: bool,
    /// Must equal the instance id when `purge` is set.
    #[serde(default)]
    pub confirm: Option<String>,
}

impl DeleteOptions {
    /// Parse `?purge=true&confirm=<id>` from a raw query string.
    ///
    /// # Errors
    /// [`Refusal::invalid_request`] when `purge` is not a boolean.
    pub fn from_query(query: Option<&str>) -> Result<Self, Refusal> {
        let mut options = Self::default();
        let Some(query) = query.filter(|raw| !raw.is_empty()) else {
            return Ok(options);
        };
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "purge" => {
                    options.purge = match value {
                        "1" | "true" | "yes" => true,
                        "0" | "false" | "no" | "" => false,
                        other => {
                            return Err(Refusal::invalid_request(format!(
                                "purge expects a boolean, got {other:?}"
                            )))
                        }
                    };
                }
                "confirm" => {
                    options.confirm = Some(percent_decode(value));
                }
                _ => {}
            }
        }
        Ok(options)
    }
}

/// The response body of a successful `DELETE /instances/<id>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteResponse {
    /// The id that was removed.
    pub id: String,
    /// Whether the registry row was removed.
    pub removed: bool,
    /// Whether the data root was deleted.
    pub purged: bool,
    /// Host data root, or its retained-path wording. Always inside the data dir.
    pub data_root: String,
}

/// Stop, remove, and optionally purge one instance.
///
/// # Errors
/// [`Refusal::InstanceNotFound`] for an unknown id, [`Refusal::InstanceStale`]
/// when a purge confirmation is wrong, and the mapped supervisor refusals.
pub async fn delete(
    state: &PortalState,
    raw_id: &str,
    options: DeleteOptions,
) -> Result<DeleteResponse, Refusal> {
    let id = validate_external_id(raw_id)
        .map_err(|error| Refusal::invalid_id(raw_id, &error))?;

    let row = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(Refusal::InstanceNotFound {
                id: id.as_str().to_owned(),
            })
        }
        Err(error) => {
            eprintln!("engram-harness-portal: registry read {}: {error}", id.as_str());
            return Err(Refusal::Internal {
                message: "the registry could not be read".to_owned(),
            });
        }
    };

    // A purge without a matching confirmation is a client bug. Refuse before
    // anything is stopped, so a mistyped confirmation cannot cost uptime.
    if options.purge {
        let confirmed = options.confirm.as_deref().unwrap_or_default();
        if confirmed != id.as_str() {
            return Err(Refusal::invalid_confirmation(format!(
                "purge requires confirm={} — the request carried {:?}",
                id.as_str(),
                confirmed
            )));
        }
    }

    // Stop and remove the container. A container that is already gone is not an
    // error: the row is what the registry owns.
    if let Err(error) = state.docker.stop(&row.docker_name).await {
        if !matches!(error, engram_harness_docker::DockerError::NotFound { .. }) {
            return Err(docker_refusal(&state.cfg.data_dir, &error));
        }
    }
    if let Err(error) = state.docker.remove(&row.docker_name).await {
        if !matches!(error, engram_harness_docker::DockerError::NotFound { .. }) {
            return Err(docker_refusal(&state.cfg.data_dir, &error));
        }
    }

    let data_root = state.cfg.data_root(&id);
    let mut purged = false;
    if options.purge {
        // The path comes from the id via the one naming function, so it cannot
        // escape the data dir. Guard anyway: this is a recursive delete.
        if !state.cfg.owns(&data_root) {
            return Err(Refusal::Internal {
                message: "refusing to purge a path outside the configured data dir".to_owned(),
            });
        }
        match fs::remove_dir_all(&data_root).await {
            Ok(()) => purged = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => purged = true,
            Err(error) => {
                eprintln!(
                    "engram-harness-portal: purge {}: {error}",
                    data_root.display()
                );
                return Err(Refusal::Internal {
                    message: "the data root could not be removed".to_owned(),
                });
            }
        }
    }

    let removed = match state.store.delete(&id).await {
        Ok(removed) => removed,
        Err(error) => {
            eprintln!(
                "engram-harness-portal: registry delete {}: {error}",
                id.as_str()
            );
            return Err(Refusal::Internal {
                message: "the registry row could not be removed".to_owned(),
            });
        }
    };

    Ok(DeleteResponse {
        id: id.as_str().to_owned(),
        removed,
        purged,
        data_root: describe_root(&state.cfg.data_dir, &data_root, purged),
    })
}

/// Wording for the retained-versus-deleted case.
fn describe_root(data_dir: &Path, root: &Path, purged: bool) -> String {
    let shown = visible(data_dir, root);
    if purged {
        shown
    } else {
        format!("{shown} (retained; data survives a re-create)")
    }
}

/// Minimal percent-decoding for a query value. `confirm` is an id, so the only
/// character that can appear encoded is a dash-free hex run; anything else is
/// passed through and then compared for equality.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|pair| u8::from_str_radix(pair, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

/// The validated id, for a caller that already parsed it.
#[must_use]
pub fn parse_id(raw: &str) -> Result<ExternalId, Refusal> {
    validate_external_id(raw).map_err(|error| Refusal::invalid_id(raw, &error))
}
