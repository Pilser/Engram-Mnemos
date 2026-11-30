//! Decision-gateway construction for the daemon.
//!
//! Kept out of `boot.rs` so that file stays under the 500-line limit. The
//! gateway is optional: when `DecisionsConfig::enabled` is false, or a provider
//! cannot be built, `None` is returned and every ingest path falls back to its
//! documented defaults — the engine keeps working, degraded.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use mnemos_core::DecisionsConfig;
use mnemos_decision_gateway::{Gateway, GatewayStatus, Registry, SystemOneProvider};

/// Weak handle to the daemon's live gateway, so `status` can read its cached
/// counters without building a second gateway or pinging a provider.
static ACTIVE_GATEWAY: OnceLock<Mutex<Option<Weak<Gateway>>>> = OnceLock::new();

fn active_slot() -> &'static Mutex<Option<Weak<Gateway>>> {
    ACTIVE_GATEWAY.get_or_init(|| Mutex::new(None))
}

/// Remember the gateway built for this process (called once at boot).
pub(crate) fn register_gateway(gateway: &Arc<Gateway>) {
    if let Ok(mut slot) = active_slot().lock() {
        *slot = Some(Arc::downgrade(gateway));
    }
}

/// Cached gateway status, or `None` when decisions are disabled/unavailable.
#[must_use]
pub(crate) fn active_gateway_status() -> Option<GatewayStatus> {
    let guard = active_slot().lock().ok()?;
    let weak = (*guard).clone()?;
    weak.upgrade().map(|gateway| gateway.status())
}

/// Build the gateway, or `None` when decisions are disabled or misconfigured.
///
/// A misconfiguration is reported on stderr rather than failing startup: a
/// daemon that cannot reach a provider is degraded, not broken, and refusing to
/// boot would take memory unavailable because a model endpoint is.
#[must_use]
pub fn build_gateway(config: &DecisionsConfig) -> Option<Arc<Gateway>> {
    // An empty config path keeps the env-only path exactly as before. A
    // configured registry is itself an opt-in, even without a base URL in env.
    // An explicit disable wins over everything, including a registry file:
    // otherwise a deployment cannot turn decisions off without deleting config.
    if !config.enabled {
        return None;
    }
    let built = if config.config_path.trim().is_empty() {
        SystemOneProvider::from_config(config)
            .and_then(|provider| Gateway::new(config, Box::new(provider)))
    } else {
        match Registry::load(&config.config_path) {
            Ok(registry) => Gateway::from_registry(config, &registry),
            Err(error) => {
                warn(&error);
                return None;
            }
        }
    };
    match built {
        Ok(gateway) => {
            let gateway = Arc::new(gateway);
            register_gateway(&gateway);
            Some(gateway)
        }
        Err(error) => {
            warn(&error);
            None
        }
    }
}

fn warn(error: &dyn std::fmt::Display) {
    eprintln!(
        "engram: warning: decision gateway disabled ({error}); \
         ingest will use documented defaults"
    );
    mnemos_telemetry::global().record(
        "mnemos-app",
        "gateway.build",
        false,
        &error.to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn config() -> DecisionsConfig {
        let mut config = DecisionsConfig::default();
        config.base_url = "http://127.0.0.1:1".to_string();
        config.model = "env-model".to_string();
        config.api_key.clear();
        config.cache_path.clear();
        config.enabled = true;
        config.config_path.clear();
        config
    }

    #[test]
    fn empty_config_path_keeps_the_env_only_gateway() {
        let gateway = build_gateway(&config()).expect("env-only gateway");
        let status = gateway.status();
        assert_eq!(status.provider, "systemone");
        assert_eq!(status.model, "env-model");
        assert_eq!(status.transport, "http://127.0.0.1:1");
    }

    #[test]
    fn config_path_builds_a_multi_provider_gateway() {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let base_var = format!("MNEMOS_APP_TEST_BASE_{seq}");
        let model_var = format!("MNEMOS_APP_TEST_MODEL_{seq}");
        std::env::set_var(&base_var, "http://127.0.0.1:2");
        std::env::set_var(&model_var, "registry-model");
        let path = std::env::temp_dir().join(format!(
            "mnemos-app-registry-{}-{seq}.toml",
            std::process::id()
        ));
        let text = format!(
            "[gateway]\ndefault_provider = \"primary\"\n\
             [[provider]]\nid = \"primary\"\nkind = \"systemone\"\n\
             base_url = \"${{{base_var}}}\"\nmodel = \"${{{model_var}}}\"\n\
             auth = {{ type = \"none\" }}\n\
             [[provider]]\nid = \"backup\"\nkind = \"systemone\"\n\
             base_url = \"http://127.0.0.1:3\"\nmodel = \"backup-model\"\n\
             auth = {{ type = \"none\" }}\n\
             [route]\ndomain_route = [\"primary\"]\n"
        );
        std::fs::write(&path, text).expect("write registry");
        let mut config = config();
        config.config_path = path.to_string_lossy().into_owned();
        // `enabled` stays true. `config_path` opts in on its own only when the
        // env flag is unset (`from_env`), but an explicit value must be honoured:
        // a registry must not resurrect decisions a deployment switched off.
        let gateway = build_gateway(&config).expect("registry gateway");
        let status = gateway.status();
        assert_eq!(status.provider, "primary");
        assert_eq!(status.model, "registry-model");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn broken_registry_is_degraded_not_fatal() {
        let mut config = config();
        config.config_path = "/definitely/not/a/real/mnemos-decision-registry.toml".to_string();
        assert!(build_gateway(&config).is_none());
    }

    /// An explicit "off" must beat a present registry file.
    ///
    /// The first version of this honoured `enabled: false` only when no
    /// registry was configured, so a deployment could not disable decisions
    /// without deleting the file.
    #[test]
    fn explicit_disable_beats_a_registry_file() {
        let mut config = config();
        config.config_path = "/definitely/not/a/real/mnemos-decision-registry.toml".to_string();
        config.enabled = false;
        assert!(build_gateway(&config).is_none());
    }
}
