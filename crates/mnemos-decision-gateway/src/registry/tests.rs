use std::sync::atomic::{AtomicUsize, Ordering};

use mnemos_core::DecisionsConfig;
use reqwest::header::AUTHORIZATION;

use super::*;

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn next_seq() -> usize {
    SEQ.fetch_add(1, Ordering::SeqCst)
}

fn env_name(label: &str, seq: usize) -> String {
    format!("MNEMOS_REGISTRY_TEST_{label}_{seq}")
}

#[test]
fn two_provider_registry_parses_and_builds_both() {
    let seq = next_seq();
    let base_var = env_name("BASE", seq);
    let token_var = env_name("TOKEN", seq);
    std::env::set_var(&base_var, "http://primary.invalid");
    std::env::set_var(&token_var, "test-token");
    let text = format!(
        "[gateway]\ndefault_provider = \"primary\"\ntimeout_ms = 8000\n\
         [[provider]]\nid = \"primary\"\nkind = \"systemone\"\n\
         base_url = \"${{{base_var}}}\"\nmodel = \"model-a\"\n\
         auth = {{ type = \"bearer\", token_env = \"{token_var}\" }}\n\
         headers = {{ \"x-tenant\" = \"acme\" }}\n\
         [[provider]]\nid = \"local\"\nkind = \"systemone\"\n\
         base_url = \"http://local.invalid\"\nmodel = \"model-b\"\n\
         auth = {{ type = \"none\" }}\n\
         [route]\ndomain_route = [\"primary\"]\n"
    );

    let registry = Registry::from_toml(&text).expect("registry");
    assert_eq!(registry.providers.len(), 2);
    assert_eq!(registry.providers[0].base_url, "http://primary.invalid");
    assert_eq!(registry.routes.get("domain_route"), Some(&vec!["primary".to_string()]));

    let built = registry.build_providers(&DecisionsConfig::default()).expect("providers");
    assert_eq!(built.len(), 2);
    assert_eq!(built[0].id, "primary");
    assert_eq!(built[1].id, "local");
}

#[test]
fn env_substitution_fills_values_and_names_unset_variable() {
    let seq = next_seq();
    let set_var = env_name("SET", seq);
    let unset_var = env_name("UNSET", seq);
    std::env::remove_var(&unset_var);
    std::env::set_var(&set_var, "http://substituted.invalid");
    let text = format!(
        "[gateway]\ndefault_provider = \"p\"\n\
         [[provider]]\nid = \"p\"\nkind = \"systemone\"\n\
         base_url = \"${{{set_var}}}\"\nmodel = \"m\"\n\
         auth = {{ type = \"none\" }}\n"
    );

    let registry = Registry::from_toml(&text).expect("substituted registry");
    assert_eq!(registry.providers[0].base_url, "http://substituted.invalid");

    let missing = text.replace(&set_var, &unset_var);
    let error = match Registry::from_toml(&missing) {
        Ok(_) => panic!("an unset ${{ENV}} must fail"),
        Err(error) => error,
    };
    assert!(error.to_string().contains(&unset_var), "{error}");
}

#[test]
fn auth_none_sends_no_authorization_and_bearer_sends_one() {
    let seq = next_seq();
    let token_var = env_name("TOKEN", seq);
    std::env::set_var(&token_var, "secret-token");
    let text = format!(
        "[gateway]\ndefault_provider = \"p_none\"\n\
         [[provider]]\nid = \"p_none\"\nkind = \"systemone\"\n\
         base_url = \"http://none.invalid\"\nmodel = \"m\"\n\
         auth = {{ type = \"none\" }}\n\
         [[provider]]\nid = \"p_bearer\"\nkind = \"systemone\"\n\
         base_url = \"http://bearer.invalid\"\nmodel = \"m\"\n\
         auth = {{ type = \"bearer\", token_env = \"{token_var}\" }}\n\
         headers = {{ \"x-tenant\" = \"acme\" }}\n"
    );

    let registry = Registry::from_toml(&text).expect("registry");
    let host = host_from_base("http://none.invalid");
    let (none_token, none_headers) = provider_headers(&registry.providers[0], &host).expect("none");
    assert!(none_token.is_empty());
    assert!(none_headers.get(AUTHORIZATION).is_none());

    let (bearer_token, bearer_headers) =
        provider_headers(&registry.providers[1], &host).expect("bearer");
    assert_eq!(bearer_token, "secret-token");
    let value = bearer_headers
        .get(AUTHORIZATION)
        .expect("bearer authorization")
        .to_str()
        .expect("ascii header");
    assert!(value.starts_with("Bearer "), "{value}");
    assert_eq!(
        bearer_headers.get("x-tenant").and_then(|value| value.to_str().ok()),
        Some("acme")
    );
}

#[test]
fn openai_compat_kind_is_rejected_as_unimplemented() {
    let text = "[gateway]\ndefault_provider = \"p\"\n\
                [[provider]]\nid = \"p\"\nkind = \"openai_compat\"\n\
                base_url = \"http://p.invalid\"\nmodel = \"m\"\n\
                auth = { type = \"none\" }\n";
    let error = match Registry::from_toml(text) {
        Ok(_) => panic!("unimplemented adapter must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("openai_compat"), "{error}");
    assert!(error.to_string().contains("not implemented"), "{error}");
}

#[test]
fn unsupported_auth_type_lists_supported_types() {
    let text = "[gateway]\ndefault_provider = \"p\"\n\
                [[provider]]\nid = \"p\"\nkind = \"systemone\"\n\
                base_url = \"http://p.invalid\"\nmodel = \"m\"\n\
                auth = { type = \"header\", header = \"X-Key\", token_env = \"TOKEN\" }\n";
    let error = match Registry::from_toml(text) {
        Ok(_) => panic!("unsupported auth must be rejected"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("header"), "{message}");
    assert!(message.contains("none") && message.contains("bearer"), "{message}");
}

#[test]
fn route_to_unknown_provider_names_kind_and_id() {
    let text = "[gateway]\ndefault_provider = \"p\"\n\
                [[provider]]\nid = \"p\"\nkind = \"systemone\"\n\
                base_url = \"http://p.invalid\"\nmodel = \"m\"\n\
                auth = { type = \"none\" }\n\
                [route]\ndomain_route = [\"ghost\"]\n";
    let error = match Registry::from_toml(text) {
        Ok(_) => panic!("an unresolvable route must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("domain_route"), "{error}");
    assert!(error.to_string().contains("ghost"), "{error}");
}

#[test]
fn load_detects_json_by_extension() {
    let seq = next_seq();
    let path = std::env::temp_dir().join(format!(
        "mnemos-registry-{}-{seq}.json",
        std::process::id()
    ));
    let text = r#"{"gateway":{"default_provider":"p"},"provider":[{"id":"p","kind":"systemone","base_url":"http://p.invalid","model":"m","auth":{"type":"none"}}],"route":{"domain_route":["p"]}}"#;
    std::fs::write(&path, text).expect("write registry");
    let registry = Registry::load(&path.to_string_lossy()).expect("json registry");
    assert_eq!(registry.providers.len(), 1);
    assert_eq!(registry.default_provider(), "p");
    let _ = std::fs::remove_file(&path);
}
