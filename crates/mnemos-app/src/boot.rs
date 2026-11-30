use std::sync::Arc;

use mnemos_artifacts::{ArtifactRegistry, Cas};
use mnemos_cli::{Cli, INDEX_VERSION};
use mnemos_concept_extractor::LlmConceptExtractor;
use mnemos_consolidation::ConsolidationPipeline;
use mnemos_contradiction::ContradictionDetector;
use mnemos_core::{LlmConfig, MnemosConfig, StorageBackend};
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_local::LocalEmbeddingProvider;
use mnemos_embedding_openai::OpenAiEmbeddingProvider;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_emotional_tagger::LlmEmotionalTagger;
use mnemos_importance_scorer::LlmImportanceScorer;
use mnemos_ingestion::IngestionPipeline;
use mnemos_llm_anthropic::AnthropicProvider;
use mnemos_llm_local::OllamaProvider;
use mnemos_llm_openai::OpenAiCompatibleProvider;
use mnemos_llm_trait::LlmProvider;
use mnemos_mcp_protocol::ProtocolTools;
use mnemos_mitosis::MitosisSplitter;
use mnemos_retrieval::RetrievalPipeline;
use mnemos_stimulation::StimulationEngine;
use mnemos_storage::Storage;

/// Build one chat provider from `LLM_PROVIDER` (default `openai`).
///
/// # Errors
///
/// Returns a message when `LLM_PROVIDER` names an unknown provider.
pub(crate) fn build_chat_provider(config: &LlmConfig) -> Result<Box<dyn LlmProvider>, String> {
    let name = std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "openai".to_string());
    match name.trim().to_lowercase().as_str() {
        "" | "openai" | "xai" | "grok" | "deepseek" | "deepseek-chat" | "deepseek-flash" => {
            // xAI Grok is OpenAI-compatible at https://api.x.ai/v1 — use the same path.
            // Allow `XAI_API_KEY` / `DEEPSEEK_API_KEY` to override `OPENAI_API_KEY` when set.
            let mut cfg = config.clone();
            let low = name.trim().to_lowercase();
            if low == "xai" || low == "grok" {
                if let Ok(key) = std::env::var("XAI_API_KEY") {
                    if !key.trim().is_empty() {
                        cfg.api_key = key;
                    }
                }
            } else if low.starts_with("deepseek") {
                if let Ok(key) = std::env::var("DEEPSEEK_API_KEY") {
                    if !key.trim().is_empty() {
                        cfg.api_key = key;
                    }
                }
                // Allow DEEPSEEK_BASE_URL to override OPENAI_BASE_URL when LLM_PROVIDER deepseek
                if let Ok(url) = std::env::var("DEEPSEEK_BASE_URL") {
                    if !url.trim().is_empty() {
                        cfg.base_url = url.trim().to_string();
                    }
                }
            }
            Ok(Box::new(OpenAiCompatibleProvider::from_config(&cfg)))
        }
        "anthropic" => {
            // `LlmConfig::from_env` only reads `OPENAI_API_KEY`; prefer a
            // dedicated Anthropic key when one is set.
            let mut config = config.clone();
            if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
                if !key.trim().is_empty() {
                    config.api_key = key;
                }
            }
            Ok(Box::new(AnthropicProvider::from_config(&config)))
        }
        "ollama" => Ok(Box::new(OllamaProvider::from_config(config))),
        other => Err(format!(
            "unknown LLM_PROVIDER={other:?} (expected openai|xai|anthropic|ollama)"
        )),
    }
}

/// Build one embedding provider from `EMBEDDING_PROVIDER` (default `openai`).
///
/// # Errors
///
/// Returns a message when `EMBEDDING_PROVIDER` is unknown or the local
/// model fails to download/initialise.
pub(crate) fn build_embedding_provider(config: &LlmConfig) -> Result<Box<dyn EmbeddingProvider>, String> {
    let name = std::env::var("EMBEDDING_PROVIDER").unwrap_or_else(|_| "openai".to_string());
    match name.trim().to_lowercase().as_str() {
        "" | "openai" => Ok(Box::new(OpenAiEmbeddingProvider::from_config(config))),
        "local" => {
            eprintln!(
                "engram: warning: local embeddings are 384-dim but the store \
                 expects 1536-dim OpenAI vectors — do NOT mix stores built with \
                 different embedding providers"
            );
            Ok(Box::new(
                LocalEmbeddingProvider::new().map_err(|error| error.to_string())?,
            ))
        }
        other => Err(format!(
            "unknown EMBEDDING_PROVIDER={other:?} (expected openai|local)"
        )),
    }
}

/// Whether first-boot vector-index setup runs on daemon start
/// (`MNEMOS_SETUP_ON_START`, default on).
fn setup_on_start_enabled() -> bool {
    match std::env::var("MNEMOS_SETUP_ON_START")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    }
}

/// Stamp path recording that the versioned index set was created.
///
/// Disk backends use a file in the data root (so it survives restarts);
/// ephemeral/server backends return `None` (setup runs every boot, idempotent).
fn index_stamp_path(config: &MnemosConfig) -> Option<String> {
    if let Ok(p) = std::env::var("MNEMOS_INDEX_STAMP") {
        if !p.trim().is_empty() {
            return Some(p.trim().to_string());
        }
    }
    match config.storage.effective_backend() {
        StorageBackend::EmbeddedDisk => {
            let root = config.storage.data_root.trim().trim_end_matches('/');
            if root.is_empty() {
                None
            } else {
                Some(format!("{root}/.indexes-v2.ok"))
            }
        }
        _ => None,
    }
}

/// Decision derived from a versioned index stamp at the configured dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StampState {
    /// Missing or unparseable stamp: run setup and write a fresh one.
    Fresh,
    /// Stamp predates this code: re-run idempotent setup and rewrite it.
    Upgrade,
    /// Version and dimension both match: skip setup.
    Current,
    /// Store was built at a different dimension: refuse to start.
    DimMismatch { stored: usize, configured: usize },
}

/// Pure stamp comparison shared by startup and `/status`.
///
/// Dimension is checked before version: a store built at 384 cannot be
/// queried at 1536 regardless of how new the stamp claims to be.
fn stamp_state(stamp_json: Option<&str>, dim: usize) -> StampState {
    let Some(json) = stamp_json else {
        return StampState::Fresh;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return StampState::Fresh;
    };
    let Some(stored_u64) = value.get("dim").and_then(serde_json::Value::as_u64) else {
        return StampState::Fresh;
    };
    let Ok(stored) = usize::try_from(stored_u64) else {
        return StampState::Fresh;
    };
    if stored != dim {
        return StampState::DimMismatch {
            stored,
            configured: dim,
        };
    }
    let Some(version) = value.get("version").and_then(serde_json::Value::as_u64) else {
        return StampState::Fresh;
    };
    if version >= u64::from(INDEX_VERSION) {
        StampState::Current
    } else {
        StampState::Upgrade
    }
}

/// `/status` view of the index stamp. Reads the file only — never the DB.
pub(crate) fn index_status(config: &MnemosConfig) -> serde_json::Value {
    let dim = config.llm.embedding_dim;
    let stamp_json = index_stamp_path(config)
        .and_then(|path| std::fs::read_to_string(path).ok());
    let ok = matches!(stamp_state(stamp_json.as_deref(), dim), StampState::Current);
    serde_json::json!({"version": INDEX_VERSION, "dim": dim, "ok": ok})
}

/// Create the embedded data root if it does not exist.
///
/// A brand-new install has no `MNEMOS_DATA_ROOT` directory yet, and the
/// embedded engine fails to open ("Unable to canonicalize filesystem root").
/// Best-effort: a failure is logged and storage open reports the real error.
pub(crate) fn ensure_data_root(config: &MnemosConfig) {
    if config.storage.effective_backend() != StorageBackend::EmbeddedDisk {
        return;
    }
    let root = config.storage.data_root.trim();
    if root.is_empty() {
        return;
    }
    if !std::path::Path::new(root).exists() {
        if let Err(error) = std::fs::create_dir_all(root) {
            eprintln!("engram: warning: cannot create data root {root}: {error}");
        } else {
            eprintln!("engram: created data root {root}");
        }
    }
}

/// First-boot / upgrade bootstrap: ensure the versioned index set exists.
///
/// A fresh embedded DB has no indexes until setup runs, so the first recall
/// would fail with `index_not_found`. This runs setup when the stamp is
/// missing, unparseable, or behind, then records a versioned stamp so later
/// boots skip it. A dimension mismatch is a hard refusal: a store built at
/// one dimension cannot be queried at another. On failure the stamp is not
/// written, so the next boot retries.
async fn ensure_vector_index(cli: &Arc<Cli>, config: &MnemosConfig) -> bool {
    if !setup_on_start_enabled() {
        return true;
    }
    let dim = config.llm.embedding_dim;
    let stamp = index_stamp_path(config);
    let stamp_json = stamp
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok());
    match stamp_state(stamp_json.as_deref(), dim) {
        StampState::Current => {
            eprintln!("engram: index stamp current (v{INDEX_VERSION}, dim={dim}); skipping setup");
            return true;
        }
        StampState::DimMismatch { stored, configured } => {
            eprintln!(
                "engram: error: embedding dimension mismatch: stamp says dim={stored} but EMBEDDING_DIM={configured}; refusing to start (do not mix stores built with different embedding dimensions)"
            );
            return false;
        }
        StampState::Fresh | StampState::Upgrade => {}
    }

    let Some(nonzero_dim) = std::num::NonZeroUsize::new(dim) else {
        eprintln!("engram: error: EMBEDDING_DIM must be > 0 (got {dim})");
        return false;
    };
    match cli.ensure_indexes(nonzero_dim).await {
        Ok(report) => {
            if let Some(path) = &stamp {
                if let Some(parent) = std::path::Path::new(path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let body = serde_json::json!({
                    "version": INDEX_VERSION,
                    "dim": dim,
                    "at": mnemos_cli::rfc3339_now(),
                });
                let _ = std::fs::write(path, format!("{body}\n"));
            }
            eprintln!(
                "engram: first-boot setup ok (v{INDEX_VERSION}, dim={dim}): created={} present={}",
                report.created.len(),
                report.present.len()
            );
            true
        }
        Err(error) => {
            eprintln!(
                "engram: warning: first-boot setup failed: {error} \
                 (recall will fail until `engram setup` succeeds)"
            );
            mnemos_telemetry::global().record(
                "mnemos-app",
                "setup_on_start",
                false,
                &error.to_string(),
            );
            false
        }
    }
}

/// Persistent daemon: builds pipelines once, serves HTTP (`/mcp*`, `/cli`,
/// `/health`, `/telemetry*`) forever, and runs background consolidation when
/// `MNEMOS_CONSOLIDATE_INTERVAL_SECS > 0`.
pub(crate) async fn serve_forever(config: &MnemosConfig) -> i32 {
    // Bind every listener FIRST. Opening the embedded DB invalidates any
    // older handle on the same path ("newer DB client"), so a second `serve`
    // that would fail to bind must fail here — before it can break a live
    // daemon. A config with no listeners is refused here too.
    let listeners = match crate::serve_loop::bind_listeners(config).await {
        Ok(listeners) => listeners,
        Err(error) => {
            eprintln!("engram: error: {error}");
            return 1;
        }
    };
    // Brand-new installs have no data root yet; create it before opening.
    ensure_data_root(config);
    // Single embedded open per process: Helix invalidates older handles when
    // the same Disk path is opened twice ("newer DB client"), so every
    // pipeline and tool shares clones of this one handle.
    let storage = match Storage::from_config(&config.storage).await {
        Ok(s) => s,
        Err(error) => {
            eprintln!("engram: error: {error}");
            return 1;
        }
    };
    let cli = match build_cli(config, storage.clone()).await {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("engram: error: {message}");
            return 1;
        }
    };
    // First-boot bootstrap: a fresh DB has no indexes until setup runs, so
    // run it here (stamp-guarded) before serving any recall request. A stamp
    // dimension mismatch refuses to start instead of serving garbage recall.
    if !ensure_vector_index(&cli, config).await {
        eprintln!("engram: error: index setup refused; daemon not starting");
        return 1;
    }
    // Background consolidation ticker ("background processing" while alive).
    let interval_secs: u64 = std::env::var("MNEMOS_CONSOLIDATE_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if interval_secs > 0 {
        let bg = Arc::clone(&cli);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
            loop {
                tick.tick().await;
                match bg.consolidate().await {
                    Ok(report) => eprintln!(
                        "engram: background consolidate pruned={} compressed={} promoted={}",
                        report.pruned, report.compressed, report.promoted
                    ),
                    Err(e) => {
                        mnemos_telemetry::global().record(
                            "mnemos-app",
                            "background_consolidate",
                            false,
                            &e.to_string(),
                        );
                    }
                }
            }
        });
        eprintln!("engram: background consolidate every {interval_secs}s");
    }
    // Protocol tools are built per transport inside `serve_listeners`; all
    // of them share the single Cli/storage handles opened above.
    match crate::serve_loop::serve_listeners(listeners, cli, config, storage).await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("engram: error: serve failed: {error}");
            1
        }
    }
}

/// Assemble [`ProtocolTools`] for the daemon's `/mcp` surface.
pub(crate) async fn build_protocol_tools(
    cli: &Arc<Cli>,
    config: &MnemosConfig,
    storage: Storage,
) -> Result<ProtocolTools, String> {
    let llm = &config.llm;
    Ok(ProtocolTools::new(
        Arc::clone(cli),
        ContradictionDetector::new(build_chat_provider(llm)?),
        build_embedding_provider(llm)?,
        storage,
        Box::new(LlmEmotionalTagger::new(build_chat_provider(llm)?)),
    ))
}

/// Assemble all pipelines behind one [`Cli`] facade.
///
/// Takes an already-opened [`Storage`] handle and clones it for the three
/// pipelines plus the facade's own stats handle — never opens twice (see
/// `serve_forever`).
pub(crate) async fn build_cli(config: &MnemosConfig, storage: Storage) -> Result<Arc<Cli>, String> {

    // Each ML model needs its own `Box<dyn LlmProvider>`; the providers are
    // cheap HTTP clients, so one is built per model.
    // Detector and splitter also get their own providers (auto-wired, not opt-in).
    let detector_for_ingestion = ContradictionDetector::new(build_chat_provider(&config.llm)?);
    let mut splitter_for_cli = MitosisSplitter::new(build_chat_provider(&config.llm)?);
    let mut detector_for_cli = ContradictionDetector::new(build_chat_provider(&config.llm)?);

    // One gateway handle, shared by every pipeline that asks a decision. Built
    // once: each pipeline holding its own would mean separate cache and
    // circuit-breaker state for the same provider.
    let gateway = crate::gateway::build_gateway(&config.decisions);
    if let Some(gateway) = gateway.as_ref() {
        splitter_for_cli = splitter_for_cli.with_gateway(Arc::clone(gateway));
        detector_for_cli = detector_for_cli.with_gateway(Arc::clone(gateway));
    }

    let mut ingestion = IngestionPipeline::new(
        Box::new(LlmEmotionalTagger::new(build_chat_provider(&config.llm)?)),
        Box::new(LlmImportanceScorer::new(build_chat_provider(
            &config.llm,
        )?)),
        Box::new(LlmConceptExtractor::new(build_chat_provider(&config.llm)?)),
        build_embedding_provider(&config.llm)?,
        storage.clone(),
    )
    .with_contradiction_detector(detector_for_ingestion);
    // One batched decision call replaces the three prompt-and-parse loops when
    // a provider is configured. `None` keeps the legacy path, byte-identical.
    if let Some(gateway) = gateway.as_ref() {
        ingestion = ingestion.with_gateway(Arc::clone(gateway));
    }
    let mut retrieval = RetrievalPipeline::new(
        storage.clone(),
        StimulationEngine::new(config.stimulation.clone(), EdgeWeights::defaults()),
        EdgeWeights::defaults(),
        // Second embedder instance: pipelines each own theirs. For `local`
        // this loads the on-device model twice (the Hub cache is reused, so
        // the weights download only once).
        build_embedding_provider(&config.llm)?,
    );
    if let Some(gateway) = gateway.as_ref() {
        retrieval = retrieval.with_gateway(Arc::clone(gateway));
    }
    let mut consolidation =
        ConsolidationPipeline::new(storage.clone(), config.consolidation.clone());
    if let Some(gateway) = gateway.as_ref() {
        consolidation = consolidation.with_gateway(Arc::clone(gateway));
    }
    let artifacts = ArtifactRegistry::new(
        storage.clone(),
        Cas::new(config.artifacts.effective_dir(&config.storage)),
        build_embedding_provider(&config.llm)?,
        config.artifacts.clone(),
    );
    Ok(Arc::new(
        Cli::new(ingestion, retrieval, consolidation, storage)
            // Honour MNEMOS_ARTIFACTS_DIR so forget --delete-bytes removes the
            // same CAS file ingestion wrote, not a guessed data-root path.
            .with_artifact_dir(config.artifacts.effective_dir(&config.storage))
            .with_contradiction_detector(detector_for_cli)
            .with_artifact_registry(artifacts)
            .with_mitosis_splitter(splitter_for_cli),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_state_covers_all_five_cases() {
        let dim = 384;
        assert_eq!(stamp_state(None, dim), StampState::Fresh);
        assert_eq!(stamp_state(Some("not json"), dim), StampState::Fresh);
        assert_eq!(
            stamp_state(Some(r#"{"version":2,"dim":384,"at":"2026-01-01T00:00:00Z"}"#), dim),
            StampState::Current
        );
        assert_eq!(
            stamp_state(Some(r#"{"version":1,"dim":384}"#), dim),
            StampState::Upgrade
        );
        assert_eq!(
            stamp_state(Some(r#"{"version":2,"dim":1536}"#), dim),
            StampState::DimMismatch {
                stored: 1536,
                configured: 384,
            }
        );
    }

    #[test]
    fn stamp_state_refuses_dim_mismatch_before_upgrade() {
        assert_eq!(
            stamp_state(Some(r#"{"version":1,"dim":1536}"#), 384),
            StampState::DimMismatch {
                stored: 1536,
                configured: 384,
            }
        );
        // A stamp with no dim/version fields is treated as unparseable.
        assert_eq!(stamp_state(Some("{}"), 384), StampState::Fresh);
    }
}
