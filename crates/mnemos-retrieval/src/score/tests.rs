use super::*;
use mnemos_core::EngramId;

fn candidate(id: EngramId, distance: f64, contradiction_flag: bool) -> EngramCandidate {
    EngramCandidate {
        id,
        episode_raw: format!("episode {id}"),
        emotional_charge: 0.3,
        importance_score: 0.8,
        decay_rate: 0.01,
        activation_count: 0,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        engram_type: "episodic".to_string(),
        compression_level: 0,
        contradiction_flag,
        reward_score: 0.0,
        reward_context: Vec::new(),
        reward_updated_at: String::new(),
        distance,
        seq_head: None,
        seq_pos: None,
        document_id: None,
        chunk_ord: None,
        domain: None,
    }
}

/// One day after the fixed candidate timestamp.
const NOW: f64 = 1_767_225_600.0 + 86400.0;

#[test]
fn higher_semantic_similarity_wins() {
    let candidates = vec![candidate(1, 0.1, false), candidate(2, 0.4, false)];
    let sims = vec![0.9, 0.6];
    let results = compute_resonance(&candidates, &sims, NOW);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].engram_id, 1);
    assert!(results[0].resonance_score > results[1].resonance_score);
}

#[test]
fn contradiction_penalty_halves_score() {
    let plain = vec![candidate(1, 0.2, false)];
    let flagged = vec![candidate(1, 0.2, true)];
    let sims = vec![0.8];
    let a = compute_resonance(&plain, &sims, NOW);
    let b = compute_resonance(&flagged, &sims, NOW);
    assert!(a[0].resonance_score > 0.0);
    let ratio = b[0].resonance_score / a[0].resonance_score;
    assert!((ratio - 0.5).abs() < 1e-12, "ratio was {ratio}");
}

#[test]
fn empty_input_gives_empty_output() {
    assert!(compute_resonance(&[], &[], NOW).is_empty());
}

#[test]
fn missing_semantic_entry_defaults_to_neutral() {
    let results = compute_resonance(&[candidate(1, 0.2, false)], &[], NOW);
    assert_eq!(results.len(), 1);
    assert!((results[0].semantic_sim - 0.5).abs() < 1e-12);
}

#[test]
fn high_alignment_wins_semantic_tie() {
    let candidates = vec![candidate(1, 0.2, false), candidate(2, 0.2, false)];
    let sims = vec![0.8, 0.8];
    let results =
        compute_resonance_with_alignment(&candidates, &sims, NOW, &[0.2, 0.9], &[], None);
    assert_eq!(results.len(), 2);
    // Same semantics/recency/emotion: the aligned engram scores higher.
    assert_eq!(results[0].engram_id, 2);
    assert!((results[0].identity_alignment - 0.9).abs() < 1e-12);
    assert!((results[1].identity_alignment - 0.2).abs() < 1e-12);
    assert!(results[0].resonance_score > results[1].resonance_score);
}

#[test]
fn empty_alignments_default_to_neutral() {
    let candidates = vec![candidate(1, 0.2, false)];
    let sims = vec![0.8];
    let aligned = compute_resonance_with_alignment(&candidates, &sims, NOW, &[], &[], None);
    let neutral = compute_resonance(&candidates, &sims, NOW);
    assert!((aligned[0].identity_alignment - 1.0).abs() < 1e-12);
    assert!((aligned[0].resonance_score - neutral[0].resonance_score).abs() < 1e-12);
}

#[test]
fn cross_domain_reward_cannot_bury_another_domain() {
    let embedding = vec![1.0, 0.0];
    let foreign = EngramCandidate {
        id: 1,
        domain: Some("medicine".to_string()),
        reward_score: -1.0,
        reward_context: embedding.clone(),
        reward_updated_at: chrono::Utc::now().to_rfc3339(),
        ..candidate(1, 0.1, false)
    };
    let home = EngramCandidate {
        id: 2,
        domain: Some("cooking".to_string()),
        ..candidate(2, 0.2, false)
    };
    let sims = [0.9, 0.8];
    let scoped = compute_resonance_with_alignment(
        &[foreign.clone(), home.clone()],
        &sims,
        NOW,
        &[1.0, 1.0],
        &embedding,
        Some("cooking"),
    );
    let alone = compute_resonance_with_alignment(
        std::slice::from_ref(&home),
        std::slice::from_ref(&sims[1]),
        NOW,
        &[1.0],
        &embedding,
        Some("cooking"),
    );
    let mixed_home = scoped.iter().find(|r| r.engram_id == 2).expect("home row");
    assert_eq!(
        mixed_home.resonance_score.to_bits(),
        alone[0].resonance_score.to_bits(),
        "a foreign negative reward changed the home ranking"
    );
    assert_eq!(mixed_home.reward_factor, 1.0);
    let foreign_row = scoped.iter().find(|r| r.engram_id == 1).expect("foreign row");
    assert_eq!(foreign_row.reward_factor, 1.0, "gate must be neutral");
    let ungated = compute_resonance_with_alignment(
        &[foreign],
        &[0.9],
        NOW,
        &[1.0],
        &embedding,
        None,
    );
    assert!(
        ungated[0].reward_factor < 1.0,
        "legacy/no-scope path keeps today's reward behaviour"
    );
}
