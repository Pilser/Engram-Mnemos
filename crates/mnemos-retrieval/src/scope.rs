/// Which domains a recall is allowed to surface.
///
/// Enforcement is on the candidate set BEFORE scoring/truncation: filtering
/// after top-k silently returns fewer than `limit` rows when a foreign domain
/// dominates the vector search's nearest neighbours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallScope {
    /// Empty = no explicit request. Only `shared`/legacy rows are eligible.
    pub domains: Vec<String>,
    /// Explicit bridge: every domain is eligible.
    pub cross_domain: bool,
    /// Include reserved `shared` (default true).
    pub include_shared: bool,
}

impl Default for RecallScope {
    fn default() -> Self {
        Self {
            domains: Vec::new(),
            cross_domain: false,
            include_shared: true,
        }
    }
}

/// Domain eligibility test. Missing `domain` means a legacy row, treated as
/// `shared` so pre-domain memories keep behaving exactly as before.
#[must_use]
pub fn in_scope(candidate_domain: Option<&str>, scope: &RecallScope) -> bool {
    let d = candidate_domain.unwrap_or(mnemos_core::DOMAIN_SHARED);
    if scope.cross_domain {
        return true;
    }
    if scope.domains.iter().any(|s| s == d) {
        return true;
    }
    if scope.include_shared && d == mnemos_core::DOMAIN_SHARED {
        return true;
    }
    false
}

/// The single domain that defines the reward frame for a recall, when the
/// request names exactly one domain without a cross-domain bridge.
pub(crate) fn recall_domain_for(scope: &RecallScope) -> Option<&str> {
    if scope.cross_domain || scope.domains.len() != 1 {
        return None;
    }
    scope.domains.first().map(String::as_str)
}

/// Whether a learned reward may shape this candidate. A reward learned in a
/// different domain is neutral; legacy rows (no stored domain) and requests
/// with no single recall domain keep today's behaviour.
#[must_use]
pub(crate) fn domain_reward_allowed(candidate_domain: Option<&str>, recall_domain: Option<&str>) -> bool {
    match (candidate_domain, recall_domain) {
        (Some(cd), Some(rd)) => {
            cd == rd
                || cd == mnemos_core::DOMAIN_SHARED
                || rd == mnemos_core::DOMAIN_SHARED
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_scope_in_scope_rules() {
        let default = RecallScope::default();
        assert!(in_scope(None, &default), "legacy rows act as shared");
        assert!(in_scope(Some(mnemos_core::DOMAIN_SHARED), &default));
        assert!(!in_scope(Some("medicine"), &default));
        assert!(!in_scope(Some(mnemos_core::DOMAIN_UNSORTED), &default));
        assert!(in_scope(
            Some("medicine"),
            &RecallScope {
                domains: vec!["medicine".to_string()],
                ..RecallScope::default()
            }
        ));
        // An explicit `unsorted` request is the documented exception.
        assert!(in_scope(
            Some(mnemos_core::DOMAIN_UNSORTED),
            &RecallScope {
                domains: vec![mnemos_core::DOMAIN_UNSORTED.to_string()],
                ..RecallScope::default()
            }
        ));
        let bridged = RecallScope {
            cross_domain: true,
            ..RecallScope::default()
        };
        assert!(in_scope(Some("medicine"), &bridged));
        assert!(in_scope(Some(mnemos_core::DOMAIN_UNSORTED), &bridged));
        let no_shared = RecallScope {
            include_shared: false,
            ..RecallScope::default()
        };
        assert!(!in_scope(None, &no_shared));
    }
}
