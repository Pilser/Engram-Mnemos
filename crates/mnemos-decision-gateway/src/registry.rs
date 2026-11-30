//! Decision-provider registry (§docs/multi-domain-and-decision-architecture B2).
//!
//! `MNEMOS_DECISION_CONFIG` points at a TOML or JSON registry. Every string is
//! passed through `${ENV_VAR}` substitution, so URLs, models, tokens and custom
//! headers all come from the deployment rather than from this crate. The
//! env-only single-provider path stays in `SystemOneProvider::from_config`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mnemos_core::{DecisionsConfig, TransportConfig};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::gateway::GatewayProvider;
use crate::{
    host_from_base, instance_headers, transport_from_base_with_timeout, ProviderHttpTransport,
    ProviderOptions, Result, SystemOneProvider,
};
use crate::{DecisionKind, GatewayError};

mod toml;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RawRegistry {
    gateway: RawGateway,
    #[serde(rename = "provider")]
    providers: Vec<RawProvider>,
    route: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RawGateway {
    default_provider: Option<String>,
    timeout_ms: Option<u64>,
    max_retries: Option<u32>,
    circuit_failures: Option<u32>,
    circuit_reset_ms: Option<u64>,
    cache_path: Option<String>,
    cache_ttl_secs: Option<u64>,
    cache_max_entries: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawProvider {
    id: String,
    kind: String,
    base_url: String,
    model: String,
    #[serde(default)]
    auth: RawAuth,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawAuth {
    None,
    Bearer { token_env: String },
}

impl Default for RawAuth {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderKind {
    SystemOne,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderAuth {
    None,
    Bearer(String),
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderConfig {
    id: String,
    kind: ProviderKind,
    base_url: String,
    model: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub(crate) struct GatewaySettings {
    default_provider: String,
    timeout_ms: Option<u64>,
    max_retries: Option<u32>,
    circuit_failures: Option<u32>,
    circuit_reset_ms: Option<u64>,
    cache_path: Option<String>,
    cache_ttl_secs: Option<u64>,
    cache_max_entries: Option<u64>,
}

/// A validated registry: ids exist, routes resolve, and env placeholders are gone.
#[derive(Debug, Clone)]
pub struct Registry {
    gateway: GatewaySettings,
    providers: Vec<ProviderConfig>,
    /// Canonical `DecisionKind::as_str()` key to ordered provider ids.
    routes: BTreeMap<String, Vec<String>>,
}

impl Registry {
    /// Load a registry, choosing the parser from the path extension.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError::Config`] for a missing/unreadable file, an
    /// unsupported extension, a parse error, or an invalid provider/route.
    pub fn load(path: &str) -> Result<Self> {
        let path = Path::new(path);
        let text = std::fs::read_to_string(path).map_err(|err| {
            GatewayError::Config(format!(
                "cannot read decision config {}: {err}",
                path.display()
            ))
        })?;
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("toml") => Self::from_toml(&text),
            Some("json") => Self::from_json(&text),
            Some(other) => Err(GatewayError::Config(format!(
                "unsupported decision config extension '{other}' (expected .toml or .json)"
            ))),
            None => Err(GatewayError::Config(
                "decision config path needs a .toml or .json extension".to_string(),
            )),
        }
    }

    /// Parse a TOML registry. Exposed for tests and embedded deployments.
    ///
    /// # Errors
    ///
    /// See [`Registry::load`].
    pub fn from_toml(text: &str) -> Result<Self> {
        Self::from_value(toml::parse(text)?)
    }

    /// Parse a JSON registry. Exposed for tests and embedded deployments.
    ///
    /// # Errors
    ///
    /// See [`Registry::load`].
    pub fn from_json(text: &str) -> Result<Self> {
        let value = serde_json::from_str(text)
            .map_err(|err| GatewayError::Config(format!("invalid JSON decision config: {err}")))?;
        Self::from_value(value)
    }

    fn from_value(value: Value) -> Result<Self> {
        let value = substitute(value)?;
        let raw: RawRegistry = serde_json::from_value(value)
            .map_err(|err| GatewayError::Config(format!("invalid decision registry: {err}")))?;
        Self::resolve(raw)
    }

    /// Overlay the registry's `[gateway]` settings on the env-derived config.
    pub(crate) fn decisions_config(&self, base: &DecisionsConfig) -> DecisionsConfig {
        let mut merged = base.clone();
        let settings = &self.gateway;
        if let Some(value) = settings.timeout_ms {
            merged.timeout_ms = value;
        }
        if let Some(value) = settings.max_retries {
            merged.max_retries = value;
        }
        if let Some(value) = settings.circuit_failures {
            merged.circuit_failures = value;
        }
        if let Some(value) = settings.circuit_reset_ms {
            merged.circuit_reset_ms = value;
        }
        if let Some(value) = &settings.cache_path {
            merged.cache_path = value.clone();
        }
        if let Some(value) = settings.cache_ttl_secs {
            merged.cache_ttl_secs = value;
        }
        if let Some(value) = settings.cache_max_entries {
            merged.cache_max_entries = value;
        }
        merged
    }

    pub(crate) fn default_provider(&self) -> &str {
        &self.gateway.default_provider
    }

    pub(crate) fn routes(&self) -> &BTreeMap<String, Vec<String>> {
        &self.routes
    }

    /// Build one provider per `[[provider]]`, each with its own transport,
    /// retry and circuit state. No network call happens here.
    pub(crate) fn build_providers(&self, base: &DecisionsConfig) -> Result<Vec<GatewayProvider>> {
        let mut built = Vec::with_capacity(self.providers.len());
        for provider in &self.providers {
            // Only one adapter exists; a registry naming another kind is
            // rejected in `resolve`, never silently treated as System One.
            match provider.kind {
                ProviderKind::SystemOne => {}
            }
            let host_header = std::env::var("MNEMOS_DECISION_HOST_HEADER")
                .ok()
                .filter(|host| !host.trim().is_empty())
                .unwrap_or_else(|| host_from_base(&provider.base_url));
            let (token, headers) = provider_headers(provider, &host_header)?;
            let mut options = ProviderOptions::from_config(base);
            options.base_url = provider.base_url.clone();
            options.model = provider.model.clone();
            options.api_key = token;
            let transport = transport_from_base_with_timeout(
                &options.base_url,
                &host_header,
                headers,
                Some(Duration::from_millis(options.timeout_ms)),
            )
            .map_err(|err| GatewayError::Config(format!("provider '{}': {err}", provider.id)))?;
            let adapter = Arc::new(ProviderHttpTransport::new(
                transport,
                options.base_url.clone(),
            ));
            let inner = SystemOneProvider::with_transport(
                provider.id.clone(),
                options,
                adapter,
            )?;
            built.push(GatewayProvider {
                id: provider.id.clone(),
                model: provider.model.clone(),
                base_url: provider.base_url.clone(),
                provider: Box::new(inner),
            });
        }
        Ok(built)
    }

    fn resolve(raw: RawRegistry) -> Result<Self> {
        let mut providers = Vec::with_capacity(raw.providers.len());
        for item in raw.providers {
            if item.id.trim().is_empty() {
                return Err(GatewayError::Config("provider id is required".to_string()));
            }
            if providers.iter().any(|known: &ProviderConfig| known.id == item.id) {
                return Err(GatewayError::Config(format!(
                    "duplicate provider id '{}'",
                    item.id
                )));
            }
            let kind = match item.kind.as_str() {
                "systemone" => ProviderKind::SystemOne,
                "openai_compat" => {
                    return Err(GatewayError::Config(format!(
                        "provider '{}' kind 'openai_compat' is not implemented; only 'systemone' is supported",
                        item.id
                    )));
                }
                other => {
                    return Err(GatewayError::Config(format!(
                        "provider '{}' has unsupported kind '{other}'; supported kinds: systemone",
                        item.id
                    )));
                }
            };
            if item.base_url.trim().is_empty() {
                return Err(GatewayError::Config(format!(
                    "provider '{}' requires base_url (no built-in default)",
                    item.id
                )));
            }
            if item.model.trim().is_empty() {
                return Err(GatewayError::Config(format!(
                    "provider '{}' requires model (no built-in default)",
                    item.id
                )));
            }
            let auth = match item.auth {
                RawAuth::None => ProviderAuth::None,
                RawAuth::Bearer { token_env } => {
                    if token_env.trim().is_empty() {
                        return Err(GatewayError::Config(format!(
                            "provider '{}' bearer auth requires token_env",
                            item.id
                        )));
                    }
                    let token = std::env::var(&token_env).map_err(|_| {
                        GatewayError::Config(format!(
                            "provider '{}' needs environment variable '{token_env}' for its bearer token",
                            item.id
                        ))
                    })?;
                    ProviderAuth::Bearer(token)
                }
            };
            providers.push(ProviderConfig {
                id: item.id,
                kind,
                base_url: item.base_url,
                model: item.model,
                auth,
                headers: item.headers,
            });
        }
        if providers.is_empty() {
            return Err(GatewayError::Config(
                "decision registry needs at least one [[provider]]".to_string(),
            ));
        }

        let mut routes = BTreeMap::new();
        for (key, ids) in raw.route {
            let kind = parse_route_kind(&key)?;
            if ids.is_empty() {
                return Err(GatewayError::Config(format!(
                    "route '{kind}' needs at least one provider id"
                )));
            }
            for id in &ids {
                if !providers.iter().any(|provider| &provider.id == id) {
                    return Err(GatewayError::Config(format!(
                        "route '{kind}' lists provider '{id}' but no [[provider]] with that id exists"
                    )));
                }
            }
            routes.insert(kind.as_str().to_string(), ids);
        }

        let gateway = raw.gateway;
        let default_provider = gateway.default_provider.unwrap_or_default();
        if default_provider.trim().is_empty() {
            return Err(GatewayError::Config(
                "gateway.default_provider is required".to_string(),
            ));
        }
        if !providers.iter().any(|provider| provider.id == default_provider) {
            return Err(GatewayError::Config(format!(
                "gateway.default_provider '{default_provider}' has no [[provider]] with that id"
            )));
        }
        Ok(Self {
            gateway: GatewaySettings {
                default_provider,
                timeout_ms: gateway.timeout_ms,
                max_retries: gateway.max_retries,
                circuit_failures: gateway.circuit_failures,
                circuit_reset_ms: gateway.circuit_reset_ms,
                cache_path: gateway.cache_path,
                cache_ttl_secs: gateway.cache_ttl_secs,
                cache_max_entries: gateway.cache_max_entries,
            },
            providers,
            routes,
        })
    }
}

/// `${ENV_VAR}` substitution in every string value. An unset variable is a
/// config error naming it — an empty base URL would fail much later.
fn substitute(value: Value) -> Result<Value> {
    match value {
        Value::String(text) => Ok(Value::String(substitute_text(&text)?)),
        Value::Array(items) => items
            .into_iter()
            .map(substitute)
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        Value::Object(fields) => fields
            .into_iter()
            .map(|(key, value)| substitute(value).map(|value| (key, value)))
            .collect::<Result<Map<String, Value>>>()
            .map(Value::Object),
        other => Ok(other),
    }
}

fn substitute_text(text: &str) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}').ok_or_else(|| {
            GatewayError::Config(format!("unterminated ${{ENV}} placeholder in {text:?}"))
        })?;
        let name = &after[..end];
        if name.is_empty() {
            return Err(GatewayError::Config(format!(
                "empty ${{ENV}} placeholder in {text:?}"
            )));
        }
        let value = std::env::var(name).map_err(|_| {
            GatewayError::Config(format!(
                "environment variable '{name}' referenced in decision config is not set"
            ))
        })?;
        out.push_str(&value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Route keys are `DecisionKind` names. The two aliases in the architecture
/// example (`contradiction`, `concept_mitosis`) map to the current enum names.
fn parse_route_kind(key: &str) -> Result<DecisionKind> {
    match key {
        "contradiction" => Ok(DecisionKind::MemoryContradicts),
        "concept_mitosis" => Ok(DecisionKind::ConceptSplit),
        other => serde_json::from_value::<DecisionKind>(Value::String(other.to_string()))
            .map_err(|_| GatewayError::Config(format!("unknown decision kind '{other}' in [route]"))),
    }
}

/// Bearer token (empty when `auth.type = "none"`) plus the outbound headers.
fn provider_headers(provider: &ProviderConfig, host_header: &str) -> Result<(String, HeaderMap)> {
    let token = match &provider.auth {
        ProviderAuth::None => String::new(),
        ProviderAuth::Bearer(value) => value.clone(),
    };
    let mut headers = instance_headers(&token, host_header, &TransportConfig::default().instance_id);
    for (name, value) in &provider.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
            GatewayError::Config(format!(
                "provider '{}' has invalid header name '{name}': {err}",
                provider.id
            ))
        })?;
        let value = HeaderValue::from_str(value).map_err(|err| {
            GatewayError::Config(format!(
                "provider '{}' has invalid value for header '{name}': {err}",
                provider.id
            ))
        })?;
        headers.insert(name, value);
    }
    Ok((token, headers))
}

#[cfg(test)]
mod tests;
