//! One batched `concept_split` choice decides how HDBSCAN clusters are
//! organised. The size/rank heuristic is now the degraded fallback only.

use std::collections::BTreeMap;

use mnemos_decision_gateway::{
    AnswerValue, DecisionKind, DecisionRequest, Gateway, Question,
};
use serde_json::{json, Value};

/// What the decision sees for one cluster: its size plus a few real snippets
/// so it judges meaning rather than counts.
#[derive(Debug, Clone)]
pub(crate) struct ClusterView {
    pub size: usize,
    pub snippets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitAction {
    Split,
    Merge,
    Keep,
}

/// One `Choice` question describing the whole cluster set.
pub(crate) fn build_request(parent_name: &str, clusters: &[ClusterView]) -> DecisionRequest {
    let options = BTreeMap::from([
        (
            "split".to_string(),
            "the clusters are genuinely different concepts".to_string(),
        ),
        (
            "merge".to_string(),
            "the clusters are one concept with noise".to_string(),
        ),
        (
            "keep".to_string(),
            "leave as-is for now".to_string(),
        ),
    ]);
    let states: Vec<Value> = clusters
        .iter()
        .enumerate()
        .map(|(index, cluster)| {
            json!({
                "cluster": index,
                "size": cluster.size,
                "snippets": cluster.snippets,
            })
        })
        .collect();
    DecisionRequest {
        kind: DecisionKind::ConceptSplit,
        state: json!({ "parent": parent_name, "clusters": states }),
        questions: vec![Question::Choice {
            name: "concept_split".to_string(),
            instructions: "How should `parent` be organised?".to_string(),
            options,
        }],
        provider_override: None,
    }
}

/// `None` means gateway unavailable or an unrecognised answer: the caller uses
/// the legacy size/rank heuristic instead.
pub(crate) async fn decide(
    gateway: &Gateway,
    parent_name: &str,
    clusters: &[ClusterView],
) -> Option<SplitAction> {
    let request = build_request(parent_name, clusters);
    let answers = gateway.decide(&request).await.ok()?;
    let value = answers
        .iter()
        .find(|answer| answer.name == "concept_split")
        .map(|answer| &answer.value)?;
    let AnswerValue::Choice { choice, .. } = value else {
        return None;
    };
    match choice.as_str() {
        "split" => Some(SplitAction::Split),
        "merge" => Some(SplitAction::Merge),
        "keep" => Some(SplitAction::Keep),
        _ => None,
    }
}

/// Which of the size-ordered cluster ids become children. Only `split`
/// accepts children; `merge` and `keep` leave the parent intact.
pub(crate) fn accepted_clusters(
    action: SplitAction,
    ordered: &[i64],
    max_children: usize,
) -> Vec<i64> {
    match action {
        SplitAction::Split => ordered.iter().take(max_children).copied().collect(),
        SplitAction::Merge | SplitAction::Keep => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::DecisionsConfig;
    use mnemos_decision_gateway::{Answer, Gateway, MockProvider};
    use std::sync::Arc;

    fn views(n: usize) -> Vec<ClusterView> {
        (0..n)
            .map(|i| ClusterView {
                size: 5,
                snippets: vec![format!("snippet {i}"), format!("snippet {i} b")],
            })
            .collect()
    }

    #[test]
    fn one_choice_carries_cluster_sizes_and_snippets() {
        let request = build_request("databases", &views(2));
        assert_eq!(request.questions.len(), 1);
        request.validate().expect("request validates");
        let Question::Choice { name, options, .. } = &request.questions[0] else {
            panic!("concept_split must be a Choice");
        };
        assert_eq!(name, "concept_split");
        assert_eq!(options.len(), 3);
        assert_eq!(request.state["parent"], serde_json::json!("databases"));
        assert_eq!(request.state["clusters"][0]["size"], serde_json::json!(5));
        assert_eq!(request.state["clusters"][0]["snippets"][0], serde_json::json!("snippet 0"));
    }

    #[tokio::test]
    async fn split_decision_accepts_two_clusters() {
        let provider = Arc::new(MockProvider::new("mock"));
        provider.script(vec![vec![Answer {
            name: "concept_split".to_string(),
            value: AnswerValue::Choice {
                choice: "split".to_string(),
                confidence: 0.9,
                probabilities: BTreeMap::new(),
            },
            model_version: "mock".to_string(),
        }]]);
        let config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&config, Box::new(provider.clone())).expect("gateway");
        let action = decide(&gateway, "databases", &views(2))
            .await
            .expect("split decision");
        assert_eq!(action, SplitAction::Split);
        assert_eq!(provider.calls(), 1, "one batched call for all clusters");
        assert_eq!(accepted_clusters(action, &[0, 1], 5), vec![0, 1]);
        assert!(accepted_clusters(SplitAction::Merge, &[0, 1], 5).is_empty());
        assert!(accepted_clusters(SplitAction::Keep, &[0, 1], 5).is_empty());
    }
}
