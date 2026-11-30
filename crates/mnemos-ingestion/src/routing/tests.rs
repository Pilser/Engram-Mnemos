use super::*;

#[test]
fn domain_route_bands_into_assign_review_and_quarantine() {
    let mut policy = DomainPolicy {
        id: None,
        domain: "code.rust".to_string(),
        tau_relevance: 0.7,
        tau_abstain: 0.3,
        tau_route_in: 0.8,
        tau_route_out: 0.4,
        sample_count: 0,
        rewarded: 0,
        unrewarded: 0,
        updated_at: String::new(),
    };
    let high = classify_domain_route(Some(("code.rust", 0.81)), Some(&policy));
    assert_eq!(high.domain, "code.rust");
    assert!(!high.review && !high.degraded);

    let band = classify_domain_route(Some(("cooking", 0.55)), Some(&policy));
    assert_eq!(band.domain, "cooking");
    assert!(band.review && !band.degraded);

    let low = classify_domain_route(Some(("medicine", 0.39)), Some(&policy));
    assert_eq!(low.domain, DOMAIN_UNSORTED);
    assert!(low.degraded);

    // Default thresholds (no policy) are 0.7 / 0.3.
    let defaults = classify_domain_route(Some(("code.rust", 0.7)), None);
    assert_eq!(defaults.domain, "code.rust");
    assert!(!defaults.review);
    // A confidence *between* the two policy thresholds must land in the
    // review band. 0.5 is below both 0.99 and 0.98, so it would degrade —
    // the band has to be probed between them.
    policy.tau_route_in = 0.99;
    policy.tau_route_out = 0.10;
    let policy_band = classify_domain_route(Some(("cooking", 0.5)), Some(&policy));
    assert!(
        policy_band.review && !policy_band.degraded,
        "tau values must come from DomainPolicy"
    );
    // Below tau_out the same answer must degrade, proving tau_out is read too.
    policy.tau_route_out = 0.60;
    let below = classify_domain_route(Some(("cooking", 0.5)), Some(&policy));
    assert!(below.degraded, "tau_out must come from DomainPolicy");

    let unavailable = classify_domain_route(None, None);
    assert_eq!(unavailable, DomainRoute::degraded());
    assert!(unavailable.degraded);
}

#[test]
fn domain_route_question_excludes_quarantine_and_unsorted() {
    let domain = |name: &str, quarantine: bool| Domain {
        id: None,
        name: name.to_string(),
        description: format!("{name} description"),
        parent: None,
        embedding: None,
        quarantine,
        created_at: String::new(),
    };
    assert!(domain_route_question(&[]).is_none());
    assert!(domain_route_question(&[domain(DOMAIN_UNSORTED, false)]).is_none());
    let question = domain_route_question(&[
        domain("code.rust", false),
        domain("quarantined", true),
        domain(DOMAIN_SHARED, false),
    ])
    .expect("question built");
    assert_eq!(question.name, "domain_route");
    assert_eq!(question.options.len(), 2);
    assert_eq!(
        question.options.get("code.rust").map(String::as_str),
        Some("code.rust description")
    );
    assert!(question.options.contains_key(DOMAIN_SHARED));
    assert!(!question.options.contains_key("quarantined"));
    assert!(!question.options.contains_key(DOMAIN_UNSORTED));
}
