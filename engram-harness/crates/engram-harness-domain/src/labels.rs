//! Label codec. Discovery filters labels; it never parses a container name.

use std::collections::HashMap;

use crate::id::{validate_external_id, ExternalId};
use crate::state::InstanceState;

/// Label carrying the validated external id.
pub const LABEL_ID: &str = "harness.engram.id";
/// Label carrying the lifecycle state.
pub const LABEL_STATE: &str = "harness.engram.state";

/// Labels applied to a container at create time.
///
/// `LABEL_STATE` starts at `Creating` because no observed state exists yet; the
/// supervisor overwrites it as the instance moves through its lifecycle.
#[must_use]
pub fn labels(id: &ExternalId) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(2);
    map.insert(LABEL_ID.to_owned(), id.as_str().to_owned());
    map.insert(
        LABEL_STATE.to_owned(),
        InstanceState::Creating.as_str().to_owned(),
    );
    map
}

/// Read and re-validate the id from a discovery label map.
///
/// A decoy container without the label, or one carrying an invalid id, is `None`
/// rather than a silent accept.
#[must_use]
pub fn id_from_labels(map: &HashMap<String, String>) -> Option<ExternalId> {
    let raw = map.get(LABEL_ID)?;
    validate_external_id(raw).ok()
}
