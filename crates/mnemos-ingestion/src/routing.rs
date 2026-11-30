use mnemos_core::{Domain, DomainPolicy, DOMAIN_SHARED, DOMAIN_UNSORTED};
use std::collections::BTreeMap;

/// Routing thresholds used when no `DomainPolicy` is stored yet.
pub const DEFAULT_TAU_ROUTE_IN: f64 = 0.7;
pub const DEFAULT_TAU_ROUTE_OUT: f64 = 0.3;

/// Wire-agnostic shape of the `domain_route` choice question. It mirrors
/// `mnemos_decision_gateway::Question::Choice` without depending on that crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainRouteQuestion {
    pub name: String,
    pub instructions: String,
    /// slug → description, handed to the router as choice criteria.
    pub options: BTreeMap<String, String>,
}

/// Build the `domain_route` question from registered non-quarantined domains
/// plus the reserved `shared` domain. `unsorted` is never a router option: it
/// is the quarantine bucket for everything uncertain.
///
/// `None` means there is nothing to route to (no registered domains), which
/// the caller must degrade to `unsorted` without calling a gateway.
#[must_use]
pub fn domain_route_question(domains: &[Domain]) -> Option<DomainRouteQuestion> {
    let mut options = BTreeMap::new();
    for domain in domains {
        if domain.quarantine || domain.name == DOMAIN_UNSORTED || domain.name == DOMAIN_SHARED {
            continue;
        }
        options.insert(domain.name.clone(), domain.description.clone());
    }
    if options.is_empty() {
        return None;
    }
    options.insert(
        DOMAIN_SHARED.to_string(),
        "genuinely cross-domain content".to_string(),
    );
    Some(DomainRouteQuestion {
        name: "domain_route".to_string(),
        instructions: "Which domain does `text` belong to?".to_string(),
        options,
    })
}

/// Resolved routing destination. `degraded` means no usable answer reached the
/// caller; `review` means the answer sat in the threshold band and should be
/// surfaced to a human. `confidence` is kept for telemetry/review output — the
/// current `Engram` schema has no field for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DomainRoute {
    pub domain: String,
    pub confidence: f64,
    pub review: bool,
    pub degraded: bool,
}

impl DomainRoute {
    /// The documented degraded default: quarantine, never a guessed domain.
    #[must_use]
    pub fn degraded() -> Self {
        Self {
            domain: DOMAIN_UNSORTED.to_string(),
            confidence: 0.0,
            review: false,
            degraded: true,
        }
    }
}

/// Threshold banding for one router answer. Pure: no gateway, no env, no I/O.
///
/// `answer` is `(slug, confidence)` where confidence is in `[0, 1]`.
#[must_use]
pub fn classify_domain_route(
    answer: Option<(&str, f64)>,
    policy: Option<&DomainPolicy>,
) -> DomainRoute {
    let Some((slug, confidence)) = answer else {
        return DomainRoute::degraded();
    };
    let (tau_in, tau_out) = policy.map_or(
        (DEFAULT_TAU_ROUTE_IN, DEFAULT_TAU_ROUTE_OUT),
        |p| (p.tau_route_in, p.tau_route_out),
    );
    let weight = if confidence.is_finite() {
        confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if confidence >= tau_in {
        DomainRoute {
            domain: slug.to_string(),
            confidence: weight,
            review: false,
            degraded: false,
        }
    } else if confidence >= tau_out {
        // Assign the best guess, but flag it for review.
        DomainRoute {
            domain: slug.to_string(),
            confidence: weight,
            review: true,
            degraded: false,
        }
    } else {
        DomainRoute::degraded()
    }
}

/// Alias for [`classify_domain_route`] used by callers with no policy yet.
#[must_use]
pub fn resolve_domain_route(answer: Option<(&str, f64)>) -> DomainRoute {
    classify_domain_route(answer, None)
}

/// Dedupe thresholds. 0.92 is deliberately stricter than a generic 0.7: a
/// wrong merge destroys a distinct memory, a wrong "new" merely duplicates it.
/// `DomainPolicy` has no `tau_dedupe` field yet, so these are the documented
/// defaults until core gains per-domain knobs.
pub const DEFAULT_TAU_DEDUPE_DUPLICATE: f64 = 0.92;
pub const DEFAULT_TAU_DEDUPE_REVIEW: f64 = 0.7;

/// Outcome of the batched `memory.dedupe` probabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupeVerdict {
    /// No candidate cleared the review band: write a fresh engram.
    New,
    /// Above `tau_dedupe_duplicate`: reinforce in place, never create a node.
    Duplicate,
    /// Inside the band: write the node, reinforce the link, flag for review.
    Review,
}

/// Pure threshold banding for the strongest dedupe answer. `None` (gateway
/// degraded or no candidates) is always `New`: never merge on a guess.
#[must_use]
pub fn classify_dedupe(max_prob: Option<f64>) -> DedupeVerdict {
    let Some(prob) = max_prob.map(|p| if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 }) else {
        return DedupeVerdict::New;
    };
    if prob > DEFAULT_TAU_DEDUPE_DUPLICATE {
        DedupeVerdict::Duplicate
    } else if prob >= DEFAULT_TAU_DEDUPE_REVIEW {
        DedupeVerdict::Review
    } else {
        DedupeVerdict::New
    }
}

#[cfg(test)]
mod tests;
