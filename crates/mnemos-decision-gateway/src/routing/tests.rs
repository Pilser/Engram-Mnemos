use std::collections::BTreeMap;
use std::sync::Arc;

use mnemos_core::DecisionsConfig;
use serde_json::json;

use super::*;
use crate::gateway::{Gateway, GatewayProvider};
use crate::{Answer, AnswerValue, GatewayError, MockProvider, Question};

fn config() -> DecisionsConfig {
    let mut config = DecisionsConfig::default();
    config.cache_path.clear();
    config.model = "test-model".to_string();
    config
}

fn request(kind: DecisionKind) -> crate::DecisionRequest {
    crate::DecisionRequest {
        kind,
        state: json!({"text": "the sky is blue"}),
        questions: vec![Question::Predicate {
            name: "p".to_string(),
            instructions: "Is this true?".to_string(),
            criteria: None,
        }],
        provider_override: None,
    }
}

fn answer(model_version: &str) -> Answer {
    Answer {
        name: "p".to_string(),
        value: AnswerValue::Predicate { probability: 0.8 },
        model_version: model_version.to_string(),
    }
}

fn provider(id: &str, source: &Arc<MockProvider>) -> GatewayProvider {
    GatewayProvider {
        id: id.to_string(),
        model: format!("{id}-model"),
        base_url: format!("http://{id}.invalid"),
        provider: Box::new(source.clone()),
    }
}

fn gateway(
    entries: Vec<GatewayProvider>,
    routes: BTreeMap<String, Vec<String>>,
    default: &str,
) -> Gateway {
    let mut models = BTreeMap::new();
    let mut providers = BTreeMap::new();
    for entry in entries {
        models.insert(entry.id.clone(), entry.model);
        providers.insert(entry.id, entry.provider);
    }
    Gateway::with_providers(
        &config(),
        providers,
        models,
        RouteTable::new(default.to_string(), routes),
        default.to_string(),
    )
    .expect("gateway")
}

fn route(kind: &str, ids: &[&str]) -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([(
        kind.to_string(),
        ids.iter().map(|id| (*id).to_string()).collect(),
    )])
}

#[tokio::test]
async fn routed_kind_uses_primary_and_unrouted_kind_uses_default() {
    let primary = Arc::new(MockProvider::new("primary"));
    primary.script(vec![answer("primary-model")]);
    let fallback = Arc::new(MockProvider::new("default"));
    fallback.script(vec![answer("default-model")]);
    let gateway = gateway(
        vec![provider("primary", &primary), provider("default", &fallback)],
        route("domain_route", &["primary"]),
        "default",
    );

    let routed = gateway
        .decide(&request(DecisionKind::DomainRoute))
        .await
        .expect("routed answer");
    assert_eq!(routed[0].model_version, "primary-model");
    assert_eq!(primary.calls(), 1);
    assert_eq!(fallback.calls(), 0);

    let unrouted = gateway
        .decide(&request(DecisionKind::MemoryImportance))
        .await
        .expect("default answer");
    assert_eq!(unrouted[0].model_version, "default-model");
    assert_eq!(fallback.calls(), 1);
    assert_eq!(primary.calls(), 1);
}

#[tokio::test]
async fn ordered_route_falls_back_after_a_provider_failure() {
    let broken = Arc::new(MockProvider::new("broken"));
    let backup = Arc::new(MockProvider::new("backup"));
    backup.script(vec![answer("backup-model")]);
    let gateway = gateway(
        vec![provider("broken", &broken), provider("backup", &backup)],
        route("domain_route", &["broken", "backup"]),
        "backup",
    );

    let answers = gateway
        .decide(&request(DecisionKind::DomainRoute))
        .await
        .expect("backup answered");
    assert_eq!(answers[0].model_version, "backup-model");
    assert_eq!(broken.calls(), 1);
    assert_eq!(backup.calls(), 1);
    assert!(!gateway.status().degraded);
}

#[tokio::test]
async fn missing_routed_provider_names_kind_and_id() {
    let only = Arc::new(MockProvider::new("only"));
    let gateway = gateway(
        vec![provider("only", &only)],
        route("domain_route", &["ghost"]),
        "only",
    );

    let error = match gateway.decide(&request(DecisionKind::DomainRoute)).await {
        Ok(_) => panic!("a missing provider must not invent answers"),
        Err(error) => error,
    };
    assert!(matches!(error, GatewayError::Config(_)), "{error}");
    assert!(error.to_string().contains("domain_route"), "{error}");
    assert!(error.to_string().contains("ghost"), "{error}");
}
