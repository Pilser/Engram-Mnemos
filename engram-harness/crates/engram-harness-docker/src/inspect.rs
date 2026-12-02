//! Typed inspection. Docker's inspect document is large and version-dependent,
//! so nothing outside this module ever reaches into it. One parser with
//! explicit defaulting is the only reader, and it is tested against fixtures.

use std::collections::HashMap;

use bollard::models::ContainerInspectResponse;
use engram_harness_domain::{container_name, id_from_labels};
use serde_json::Value;

use crate::error::DockerError;

/// The five facts the supervisor is allowed to know about a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspected {
    /// Container name, derived from the id label by the one naming function.
    pub name: String,
    /// Whether the process is running.
    pub running: bool,
    /// Last exit code, if the process exited.
    pub exit_code: Option<i64>,
    /// `"running"`, `"exited"`, `"created"`, `"dead"`, or `"unknown"`.
    pub status: String,
    /// RFC3339 start stamp, when one was recorded.
    pub started_at: Option<String>,
}

impl Inspected {
    /// Whether the container has definitely exited and cannot be writing to
    /// its data root any more. A missing `Status` is not treated as an exit.
    pub fn is_exited(&self) -> bool {
        !self.running && matches!(self.status.as_str(), "exited" | "dead")
    }
}

/// Reduce a bollard response through the same parser used by the fixtures.
pub(crate) fn from_bollard(response: &ContainerInspectResponse) -> Result<Inspected, DockerError> {
    let value = serde_json::to_value(response).map_err(|error| DockerError::Decode(error.to_string()))?;
    Ok(Inspected::from(&value))
}

/// True when the document really carries a valid harness id label. Discovery
/// filters by label and never parses a container name, so a decoy container
/// without the label is skipped even if a daemon filter is loose.
pub(crate) fn is_owned(value: &Value) -> bool {
    label_map(value)
        .as_ref()
        .and_then(id_from_labels)
        .is_some()
}

fn label_map(value: &Value) -> Option<HashMap<String, String>> {
    let labels = value.get("Config")?.get("Labels")?.as_object()?;
    Some(
        labels
            .iter()
            .filter_map(|(key, value)| value.as_str().map(|raw| (key.clone(), raw.to_owned())))
            .collect(),
    )
}

fn name_from(value: &Value) -> String {
    if let Some(id) = label_map(value).as_ref().and_then(id_from_labels) {
        return container_name(&id);
    }
    value
        .get("Name")
        .and_then(Value::as_str)
        .map(|raw| raw.trim_start_matches('/').to_owned())
        .unwrap_or_default()
}

fn state_field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get("State")?.get(key)
}

impl From<&Value> for Inspected {
    fn from(value: &Value) -> Self {
        const NEVER: &str = "0001-01-01T00:00:00Z";
        let started_at = state_field(value, "StartedAt")
            .and_then(Value::as_str)
            .filter(|raw| !raw.is_empty() && *raw != NEVER)
            .map(str::to_owned);
        Self {
            name: name_from(value),
            running: state_field(value, "Running")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            exit_code: state_field(value, "ExitCode").and_then(Value::as_i64),
            status: state_field(value, "Status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            started_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_a_running_container() {
        let fixture = json!({
            "Id": "abc123",
            "Name": "/eng-abc123",
            "Config": {"Labels": {"harness.engram.id": "abc123", "harness.engram.state": "creating"}},
            "State": {
                "Status": "running",
                "Running": true,
                "ExitCode": 0,
                "StartedAt": "2026-12-02T10:00:00.000000000Z"
            }
        });
        let observed = Inspected::from(&fixture);
        assert_eq!(observed.name, "eng-abc123");
        assert!(observed.running);
        assert_eq!(observed.status, "running");
        assert_eq!(observed.exit_code, Some(0));
        assert_eq!(
            observed.started_at.as_deref(),
            Some("2026-12-02T10:00:00.000000000Z")
        );
        assert!(is_owned(&fixture));
    }

    #[test]
    fn parses_an_exited_container_with_its_code() {
        const NEVER: &str = "0001-01-01T00:00:00Z";
        let fixture = json!({
            "Name": "/eng-dead01",
            "Config": {"Labels": {"harness.engram.id": "dead01"}},
            "State": {
                "Status": "exited",
                "Running": false,
                "ExitCode": 137,
                "StartedAt": NEVER
            }
        });
        let observed = Inspected::from(&fixture);
        assert_eq!(observed.name, "eng-dead01");
        assert!(!observed.running);
        assert_eq!(observed.status, "exited");
        assert_eq!(observed.exit_code, Some(137));
        assert_eq!(observed.started_at, None);
        assert!(observed.is_exited());
    }

    #[test]
    fn defaults_a_malformed_document_without_panicking() {
        let empty = Inspected::from(&json!({}));
        assert_eq!(empty.name, "");
        assert!(!empty.running);
        assert_eq!(empty.status, "unknown");
        assert_eq!(empty.exit_code, None);
        assert_eq!(empty.started_at, None);
        assert!(!empty.is_exited());

        let wrong_types = Inspected::from(&json!({
            "Name": 7,
            "State": {"Running": "yes", "ExitCode": "137", "Status": ["running"]}
        }));
        assert!(!wrong_types.running);
        assert_eq!(wrong_types.exit_code, None);
        assert_eq!(wrong_types.status, "unknown");
        assert!(!is_owned(&json!({"Config": {"Labels": {"harness.engram.id": "not-valid-id!"}}})));
    }
}
