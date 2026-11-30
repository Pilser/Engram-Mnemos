use mnemos_cli::Cli;
use mnemos_core::MnemosConfig;

use crate::boot::{build_chat_provider, build_embedding_provider, index_status};

pub(crate) async fn dispatch_ingest(
    cli: &Cli,
    text: &str,
    prev_id: Option<u64>,
    seq_pos: Option<i64>,
    document: Option<u64>,
    at: Option<i64>,
    attach: &[(u64, String)],
) -> i32 {
    // A document chunk carries its own position, so `--document` and
    // `--seq` are mutually exclusive (rejected at parse time).
    let out = match document {
        Some(doc) => cli
            .ingest_chunk(text, doc, at, attach)
            .await
            .map(|(id, ord)| format!("{{\"engram_id\":{id},\"chunk_ord\":{ord}}}"))
            .map_err(|e| e.to_string()),
        None => {
            let r = match prev_id {
                Some(pid) => cli.ingest_sequential(text, Some(pid), seq_pos).await,
                None => cli.ingest(text).await,
            };
            r.map(|id| id.to_string()).map_err(|e| e.to_string())
        }
    };
    match out {
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(error) => {
            eprintln!("engram: error: ingest failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_recall(
    cli: &Cli,
    query: &str,
    limit: usize,
    follow_seq: Option<u64>,
    depth: usize,
    dir: &str,
) -> i32 {
    if let Some(sid) = follow_seq {
        match cli.follow_sequence(sid, depth, dir).await {
            Ok(chain) => {
                match serde_json::to_string(&serde_json::json!({"sequential_chain": chain, "start_id": sid, "depth": depth, "dir": dir})) {
                    Ok(json) => {
                        println!("{json}");
                        0
                    }
                    Err(error) => {
                        eprintln!("engram: error: failed to encode chain: {error}");
                        1
                    }
                }
            }
            Err(error) => {
                eprintln!("engram: error: follow-sequence failed: {error}");
                1
            }
        }
    } else {
        match cli.recall(query, limit).await {
            Ok(results) => {
                if results.is_empty() {
                    println!("I don't know");
                    return 0;
                }
                let recall_id = cli.last_recall_id().await;
                match serde_json::to_string(&serde_json::json!({"results": results, "recall_id": recall_id})) {
                    Ok(json) => {
                        println!("{json}");
                        0
                    }
                    Err(error) => {
                        eprintln!("engram: error: failed to encode results: {error}");
                        1
                    }
                }
            }
            Err(error) => {
                eprintln!("engram: error: recall failed: {error}");
                1
            }
        }
    }
}

pub(crate) async fn dispatch_reward(
    cli: &Cli,
    score: f64,
    attributions: &[f64],
    recall_id: Option<u64>,
) -> i32 {
    match if let Some(id) = recall_id {
        cli.reward_with_id(id, score).await
    } else {
        cli.reward(attributions, score).await
    } {
        Ok(()) => {
            println!("reward applied");
            0
        }
        Err(error) => {
            eprintln!("engram: error: reward failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_consolidate(cli: &Cli) -> i32 {
    match cli.consolidate().await {
        Ok(report) => match serde_json::to_string(&report) {
            Ok(json) => {
                println!("{json}");
                0
            }
            Err(error) => {
                eprintln!("engram: error: failed to encode report: {error}");
                1
            }
        },
        Err(error) => {
            eprintln!("engram: error: consolidate failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_setup(cli: &Cli, dim: usize) -> i32 {
    match cli.setup_vector_index(dim).await {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(error) => {
            eprintln!("engram: error: setup failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_stats(cli: &Cli) -> i32 {
    match cli.stats().await {
        Ok(stats) => match serde_json::to_string(&stats) {
            Ok(json) => {
                println!("{json}");
                0
            }
            Err(error) => {
                eprintln!("engram: error: failed to encode stats: {error}");
                1
            }
        },
        Err(error) => {
            eprintln!("engram: error: stats failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_status(cli: &Cli, config: &MnemosConfig) -> i32 {
    // Storage stats
    let storage_json = match cli.stats().await {
        Ok(stats) => serde_json::json!({"ok": true, "stats": stats}),
        Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
    };
    // Embedding reachability: try embed "ping" with 8s timeout
    let embedding_json = match build_embedding_provider(&config.llm) {
        Ok(provider) => {
            let fut = provider.embed("ping");
            match tokio::time::timeout(std::time::Duration::from_secs(8), fut).await {
                Ok(Ok(v)) => serde_json::json!({"ok": true, "dim": v.len(), "provider": std::env::var("EMBEDDING_PROVIDER").unwrap_or_else(|_| "openai".to_string())}),
                Ok(Err(e)) => serde_json::json!({"ok": false, "error": e.to_string()}),
                Err(_) => serde_json::json!({"ok": false, "error": "timeout after 8s"}),
            }
        }
        Err(e) => serde_json::json!({"ok": false, "error": e}),
    };
    // LLM reachability: try chat "ping" with 8s timeout, check reasoning
    let llm_json = match build_chat_provider(&config.llm) {
        Ok(provider) => {
            let fut = provider.chat("ping");
            match tokio::time::timeout(std::time::Duration::from_secs(8), fut).await {
                Ok(Ok(v)) => {
                    let is_reasoning = v.contains("<think>") || v.to_lowercase().contains("reasoning") || v.len() > 500;
                    serde_json::json!({"ok": true, "provider": std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "openai".to_string()), "model": config.llm.model, "base_url": config.llm.base_url, "sample": v.chars().take(120).collect::<String>(), "reasoning_detected": is_reasoning, "note": if is_reasoning { "response looks like reasoning - may need prompt tuning for instant" } else { "instant" }})
                }
                Ok(Err(e)) => serde_json::json!({"ok": false, "error": e.to_string(), "provider": std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "openai".to_string())}),
                Err(_) => serde_json::json!({"ok": false, "error": "timeout after 8s"}),
            }
        }
        Err(e) => serde_json::json!({"ok": false, "error": e}),
    };
    let out = serde_json::json!({
        "storage": storage_json,
        "embedding": embedding_json,
        "llm": llm_json,
        "learning": learning_status(),
        "indexes": index_status(config),
        "transport": crate::serve_loop::transport_status(config),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    0
}

/// Learning-state summary for the `status` command (agent-visible).
///
/// Reports how much feedback has accumulated, whether the model is the shipped
/// seed or a locally-trained one, and the currently resolved blend alpha, so an
/// agent can *observe* learning without having to manage it.
fn learning_status() -> serde_json::Value {
    let model_path = std::env::var("MNEMOS_RERANKER_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
    let local = mnemos_reranker::RerankerModel::load(&model_path);
    let (model_state, trained_samples, reward_events) = match &local {
        Some(m) => ("local", m.trained_samples, m.reward_events),
        None => ("seed", 0, 0),
    };
    let raw = std::env::var("MNEMOS_RERANKER_ALPHA").ok();
    let min_pairs = std::env::var("MNEMOS_RERANKER_MIN_PAIRS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(500);
    let max_alpha = std::env::var("MNEMOS_RERANKER_MAX_ALPHA")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.5);
    let alpha = mnemos_reranker::RerankerModel::resolve_alpha(
        raw.as_deref(),
        reward_events,
        min_pairs,
        max_alpha,
    );
    let online = match std::env::var("MNEMOS_RERANKER_ONLINE")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    };
    serde_json::json!({
        "model": model_state,
        "trained_samples": trained_samples,
        "reward_events": reward_events,
        "alpha": (alpha * 1000.0).round() / 1000.0,
        "alpha_mode": raw.unwrap_or_else(|| "auto".to_string()),
        "min_pairs_for_full_alpha": min_pairs,
        "online_finetuning": online,
        "state": if alpha <= 0.0 { "shadow" } else { "active" },
    })
}
