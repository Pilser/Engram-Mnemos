//! Per-kind provider selection. Route lists are ordered cheapest-capable
//! first; a kind with no entry uses the registry's default provider.

use std::collections::BTreeMap;

use crate::DecisionKind;

#[derive(Debug, Clone, Default)]
pub(crate) struct RouteTable {
    /// Canonical `DecisionKind::as_str()` key to ordered provider ids.
    routes: BTreeMap<String, Vec<String>>,
    default_provider: String,
}

impl RouteTable {
    pub(crate) fn new(
        default_provider: String,
        routes: BTreeMap<String, Vec<String>>,
    ) -> Self {
        Self {
            routes,
            default_provider,
        }
    }

    /// Provider ids to try for one decision, in order. Never empty.
    pub(crate) fn ids(&self, kind: DecisionKind) -> Vec<&str> {
        self.routes.get(kind.as_str()).map_or_else(
            || vec![self.default_provider.as_str()],
            |ids| ids.iter().map(String::as_str).collect(),
        )
    }
}

#[cfg(test)]
mod tests;
