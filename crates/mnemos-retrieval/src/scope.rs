/// Which domains a recall is allowed to surface.
///
/// Enforcement is on the candidate set BEFORE scoring/truncation: filtering
/// after top-k silently returns fewer than `limit` rows when a foreign domain
/// dominates the vector search's nearest neighbours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallScope {
    /// Empty = no explicit request. Default buckets (`shared` legacy rows
    /// and `unsorted`, where a domain-less ingest lands) are eligible;
    /// named domains are not.
    pub domains: Vec<String>,
    /// Explicit bridge: every domain is eligible.
    pub cross_domain: bool,
    /// Include reserved `shared` (default true).
    pub include_shared: bool,
    /// Include reserved `unsorted` when no domain was named (default true).
    /// This is the least-surprise symmetry with ingest: a memory written
    /// with no explicit domain lands in `unsorted` and must be visible to a
    /// recall that also names no domain. An explicit domain list still
    /// restricts to that list (+ `shared`), so a named-domain recall never
    /// surfaces uncategorised rows.
    pub include_unsorted: bool,
    /// Domains whose `Domain.quarantine` is set.
    ///
    /// `Domain.quarantine` was stored and displayed but never read, so a
    /// quarantined domain's memories came back from recall and `find` exactly
    /// as before. Per the architecture doc it means "excluded from default
    /// recall/find" — naming the domain explicitly is an opt-in, so the
    /// exclusion only applies when the caller did not request it.
    pub quarantined: Vec<String>,
}

impl Default for RecallScope {
    fn default() -> Self {
        Self {
            domains: Vec::new(),
            cross_domain: false,
            include_shared: true,
            include_unsorted: true,
            quarantined: Vec::new(),
        }
    }
}

impl RecallScope {
    /// Whether a domain's quarantine may be bypassed: the caller asked for it
    /// by name, or bridged every domain.
    fn explicit(&self, domain: &str) -> bool {
        self.cross_domain || self.domains.iter().any(|d| d == domain)
    }
}

/// Domain eligibility test. Missing `domain` means a legacy row, treated as
/// `shared` so pre-domain memories keep behaving exactly as before.
#[must_use]
pub fn in_scope(candidate_domain: Option<&str>, scope: &RecallScope) -> bool {
    let d = candidate_domain.unwrap_or(mnemos_core::DOMAIN_SHARED);
    if scope.quarantined.iter().any(|q| q == d) && !scope.explicit(d) {
        return false;
    }
    if scope.cross_domain {
        return true;
    }
    if scope.domains.iter().any(|s| s == d) {
        return true;
    }
    if scope.include_shared && d == mnemos_core::DOMAIN_SHARED {
        return true;
    }
    // No domain named: the default buckets (shared above, unsorted here)
    // are eligible, so a domain-less ingest is visible to a domain-less
    // recall. A named list above already returned, so this never widens
    // an explicit-domain recall.
    if scope.include_unsorted
        && scope.domains.is_empty()
        && d == mnemos_core::DOMAIN_UNSORTED
    {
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
        // Domain-less recall admits `unsorted`: that is where a domain-less
        // ingest lands, so write-then-read with no domain must see it.
        assert!(in_scope(Some(mnemos_core::DOMAIN_UNSORTED), &default));
        // ...but a named-domain recall must NOT surface uncategorised rows.
        assert!(!in_scope(
            Some(mnemos_core::DOMAIN_UNSORTED),
            &RecallScope {
                domains: vec!["medicine".to_string()],
                ..RecallScope::default()
            }
        ));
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
