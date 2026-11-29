#![recursion_limit = "256"]
//! `mnemos` binary: env-configured memory CLI plus MCP servers.
//!
//! Wiring only — all behaviour lives in the pipeline crates. The binary:
//! loads [`MnemosConfig::from_env`](mnemos_core::MnemosConfig::from_env),
//! picks chat/embedding providers from `LLM_PROVIDER` / `EMBEDDING_PROVIDER`,
//! builds one [`Storage`](mnemos_storage::Storage) per pipeline plus the
//! [`Cli`](mnemos_cli::Cli) facade, then dispatches `argv` manually (no clap).

use std::sync::Arc;

use mnemos_cli::{
    Cli, ForgetOptions, ForgetTarget, INDEX_VERSION, UpdatePatch, UpdateTarget, link_labels,
};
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

/// Load env files if present: `.env` next to binary and `.env` in current dir. All optional.
fn load_env_files() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = dotenvy::from_filename_override(dir.join(".env"));
        }
    }
    let _ = dotenvy::dotenv();
}

/// Default result count for `engram recall` when `--limit` is omitted.
pub const DEFAULT_RECALL_LIMIT: usize = 5;

/// Which object `engram forget` removes (first positional after the verb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetKind {
    Engram,
    Document,
    Artifact,
}

/// Parsed subcommand. [`parse_args`] is the only pure, unit-testable piece
/// of the binary; everything else performs I/O.
#[derive(Debug, PartialEq)]
pub enum Command {
    /// `ingest <text...>` — store one episodic memory.
    /// `--seq <prev_id> [--seq-pos N]` chains via `TemporalSequence`.
    /// `--document <id> [--at N] [--attach <artifact_id>[:caption]]...` appends
    /// one chunk to a document; it cannot be combined with `--seq`.
    Ingest {
        text: String,
        prev_id: Option<u64>,
        seq_pos: Option<i64>,
        document: Option<u64>,
        at: Option<i64>,
        attach: Vec<(u64, String)>,
    },
    /// `recall <query...> [--limit N] [--follow-seq <id> --depth N --dir up|down|both]` — recall top-`limit` memories.
    Recall {
        query: String,
        limit: usize,
        follow_seq: Option<u64>,
        depth: usize,
        dir: String,
    },
    /// `reward <score> [attributions csv | --recall-id N]` — Adam-update edge weights.
    Reward {
        score: f64,
        attributions: Vec<f64>,
        recall_id: Option<u64>,
    },
    /// `link <from> <to> --as <label> [--caption "..."] [--ord N]` — add one edge (idempotent).
    Link {
        from: u64,
        to: u64,
        label: String,
        caption: String,
        /// `0` means "append": max existing ord for this source + label, plus 1.
        ord: i64,
    },
    /// `unlink <from> <to> --as <label> [--edge-id N]` — remove one or all labeled edges.
    Unlink {
        from: u64,
        to: u64,
        label: String,
        edge_id: Option<u64>,
    },
    /// `links <id>` — list both directions of a node's edges with their ids.
    Links {
        id: u64,
    },
    /// `update <id> [--title STR] [--description TEXT] [--domain SLUG]` — patch one node.
    Update {
        id: u64,
        title: Option<String>,
        description: Option<String>,
        domain: Option<String>,
    },
    /// `forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]`.
    Forget {
        kind: ForgetKind,
        id: u64,
        hard: bool,
        delete_bytes: bool,
        force: bool,
    },
    /// `document create --title STR [--description TEXT] [--domain d] [--source-artifact id]`.
    DocumentCreate {
        title: String,
        description: String,
        domain: String,
        source_artifact: Option<u64>,
    },
    /// `document info <id>` — tail, ord gaps and reconciled next_ord as JSON.
    DocumentInfo {
        id: u64,
    },
    /// `document forget <id> [--hard]` — drop a document (and its chunks when hard).
    DocumentForget {
        id: u64,
        hard: bool,
    },
    /// `consolidate` — run one consolidation ("sleep") cycle.
    Consolidate,
    /// `setup` — create the vector index (dimension from env, see `EMBEDDING_DIM`).
    Setup,
    /// `stats` — print aggregate memory statistics as JSON.
    Stats,
    /// `status` — check embedding and LLM reachability + stats.
    Status,
    /// `train-reranker` — train the learned reranker from the feedback log.
    TrainReranker,
    /// `mcp-server` — serve the full MCP server over stdio.
    McpServer,
    /// `mcp-tools` — serve the MCP tool subset over stdio.
    McpTools,
    /// `serve` (`daemon`, `up`) — persistent daemon: HTTP (`/mcp*`, `/cli`,
    /// `/health`, `/telemetry*`) + background consolidation. Stays in terminal.
    Serve,
    /// Explicit `help` / `--help` / `-h` (agent: 5 commands only).
    Help,
    /// `help-all` / `--help-all` (operator: all commands).
    HelpAll,
    /// Anything unparseable; `message` is shown alongside the usage text.
    Invalid {
        message: String,
    },
}

/// Parse `argv` (including `argv[0]`, the program name) into a [`Command`].
///
/// Pure: no env reads, no I/O.
#[must_use]
pub fn parse_args(argv: &[String]) -> Command {
    let mut words = argv.iter().skip(1);
    let Some(command) = words.next() else {
        return Command::Invalid {
            message: "no command given".to_string(),
        };
    };
    let rest: Vec<&str> = words.map(String::as_str).collect();
    match command.as_str() {
        "ingest" => parse_ingest(&rest),
        "recall" => parse_recall(&rest),
        "reward" => parse_reward(&rest),
        "link" => parse_link(&rest),
        "unlink" => parse_unlink(&rest),
        "links" => parse_links(&rest),
        "update" => parse_update(&rest),
        "forget" => parse_forget(&rest),
        "document" => parse_document(&rest),
        "consolidate" => Command::Consolidate,
        "setup" => parse_setup(&rest),
        "stats" => Command::Stats,
        "mcp-server" => Command::McpServer,
        "mcp-tools" => Command::McpTools,
        "serve" | "daemon" | "up" => Command::Serve,
        "status" => Command::Status,
        "train-reranker" | "train_reranker" => Command::TrainReranker,
        "help" | "--help" | "-h" => Command::Help,
        "help-all" | "--help-all" => Command::HelpAll,
        other => Command::Invalid {
            message: format!("unknown command {other:?}"),
        },
    }
}

/// Parse one `--attach` value: `<artifact_id>[:caption]`.
///
/// Splits on the FIRST `:` so a caption may contain colons (`12:a:b` is id
/// `12` with caption `a:b`).
fn parse_attach(value: &str) -> std::result::Result<(u64, String), String> {
    let (id, caption) = match value.split_once(':') {
        Some((id, caption)) => (id, caption),
        None => (value, ""),
    };
    let id = id
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("--attach artifact id is not a number: {id:?}"))?;
    Ok((id, caption.to_string()))
}

/// Parse the tail of `ingest <text...> [--seq <prev_id>] [--seq-pos N]
/// [--document <id> [--at N] [--attach <artifact_id>[:caption]]...]`.
fn parse_ingest(rest: &[&str]) -> Command {
    let mut prev_id: Option<u64> = None;
    let mut seq_pos: Option<i64> = None;
    let mut document: Option<u64> = None;
    let mut at: Option<i64> = None;
    let mut attach: Vec<(u64, String)> = Vec::new();
    let mut text_parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let w = rest[i];
        if w == "--seq" {
            i += 1;
            if let Some(v) = rest.get(i).and_then(|s| s.parse::<u64>().ok()) {
                prev_id = Some(v);
            } else {
                return Command::Invalid {
                    message: "--seq needs a number: engram ingest <text...> [--seq <prev_id>]".to_string(),
                };
            }
        } else if let Some(v) = w.strip_prefix("--seq=") {
            if let Ok(n) = v.parse::<u64>() {
                prev_id = Some(n);
            } else {
                return Command::Invalid {
                    message: "--seq needs a number: engram ingest <text...> [--seq <prev_id>]".to_string(),
                };
            }
        } else if w == "--seq-pos" {
            i += 1;
            if let Some(v) = rest.get(i).and_then(|s| s.parse::<i64>().ok()) {
                seq_pos = Some(v);
            } else {
                return Command::Invalid {
                    message: "--seq-pos needs a number: engram ingest <text...> [--seq-pos N]".to_string(),
                };
            }
        } else if let Some(v) = w.strip_prefix("--seq-pos=") {
            if let Ok(n) = v.parse::<i64>() {
                seq_pos = Some(n);
            } else {
                return Command::Invalid {
                    message: "--seq-pos needs a number: engram ingest <text...> [--seq-pos N]".to_string(),
                };
            }
        } else if w == "--document" {
            i += 1;
            let Some(v) = rest.get(i).and_then(|s| s.parse::<u64>().ok()) else {
                return Command::Invalid {
                    message: "--document needs a number: engram ingest <text...> --document <id>".to_string(),
                };
            };
            document = Some(v);
        } else if let Some(v) = w.strip_prefix("--document=") {
            let Ok(n) = v.parse::<u64>() else {
                return Command::Invalid {
                    message: "--document needs a number: engram ingest <text...> --document <id>".to_string(),
                };
            };
            document = Some(n);
        } else if w == "--at" {
            i += 1;
            let Some(v) = rest.get(i).and_then(|s| s.parse::<i64>().ok()) else {
                return Command::Invalid {
                    message: "--at needs a number: engram ingest <text...> --document <id> [--at N]".to_string(),
                };
            };
            at = Some(v);
        } else if let Some(v) = w.strip_prefix("--at=") {
            let Ok(n) = v.parse::<i64>() else {
                return Command::Invalid {
                    message: "--at needs a number: engram ingest <text...> --document <id> [--at N]".to_string(),
                };
            };
            at = Some(n);
        } else if w == "--attach" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--attach needs <artifact_id>[:caption]: engram ingest <text...> --document <id> [--attach <artifact_id>[:caption]]".to_string(),
                };
            };
            match parse_attach(value) {
                Ok(pair) => attach.push(pair),
                Err(message) => return Command::Invalid { message },
            }
        } else if let Some(v) = w.strip_prefix("--attach=") {
            match parse_attach(v) {
                Ok(pair) => attach.push(pair),
                Err(message) => return Command::Invalid { message },
            }
        } else {
            text_parts.push(w);
        }
        i += 1;
    }
    let text = text_parts.join(" ");
    if text.trim().is_empty() {
        return Command::Invalid {
            message: "ingest needs text: engram ingest <text...>".to_string(),
        };
    }
    if document.is_some() && (prev_id.is_some() || seq_pos.is_some()) {
        return Command::Invalid {
            message: "--document cannot be combined with --seq/--seq-pos: a chunk's position comes from the document".to_string(),
        };
    }
    if document.is_none() && (at.is_some() || !attach.is_empty()) {
        return Command::Invalid {
            message: "--at and --attach require --document <id>".to_string(),
        };
    }
    Command::Ingest {
        text,
        prev_id,
        seq_pos,
        document,
        at,
        attach,
    }
}

/// Parse the tail of `recall <query...> [--limit N] [--follow-seq <id> --depth N --dir up|down|both]`.
fn parse_recall(rest: &[&str]) -> Command {
    let mut limit = DEFAULT_RECALL_LIMIT;
    let mut follow_seq: Option<u64> = None;
    let mut depth: usize = 10;
    let mut dir = "down".to_string();
    let mut query_parts: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let word = rest[index];
        if word == "--limit" {
            index += 1;
            let value = rest.get(index).and_then(|s| s.parse::<usize>().ok());
            let Some(value) = value else {
                return Command::Invalid {
                    message: "--limit needs a number: engram recall <query...> [--limit N]"
                        .to_string(),
                };
            };
            limit = value;
        } else if let Some(value) = word.strip_prefix("--limit=") {
            let Ok(value) = value.parse::<usize>() else {
                return Command::Invalid {
                    message: "--limit needs a number: engram recall <query...> [--limit N]"
                        .to_string(),
                };
            };
            limit = value;
        } else if word == "--follow-seq" {
            index += 1;
            let value = rest.get(index).and_then(|s| s.parse::<u64>().ok());
            let Some(value) = value else {
                return Command::Invalid {
                    message: "--follow-seq needs a number: engram recall <query...> [--follow-seq <id>]"
                        .to_string(),
                };
            };
            follow_seq = Some(value);
        } else if let Some(value) = word.strip_prefix("--follow-seq=") {
            let Ok(value) = value.parse::<u64>() else {
                return Command::Invalid {
                    message: "--follow-seq needs a number: engram recall <query...> [--follow-seq <id>]"
                        .to_string(),
                };
            };
            follow_seq = Some(value);
        } else if word == "--depth" {
            index += 1;
            let value = rest.get(index).and_then(|s| s.parse::<usize>().ok());
            let Some(value) = value else {
                return Command::Invalid {
                    message: "--depth needs a number: engram recall <query...> [--depth N]"
                        .to_string(),
                };
            };
            depth = value;
        } else if let Some(value) = word.strip_prefix("--depth=") {
            let Ok(value) = value.parse::<usize>() else {
                return Command::Invalid {
                    message: "--depth needs a number: engram recall <query...> [--depth N]"
                        .to_string(),
                };
            };
            depth = value;
        } else if word == "--dir" {
            index += 1;
            let value = rest.get(index).copied().unwrap_or("");
            if !matches!(value, "up" | "down" | "both") {
                return Command::Invalid {
                    message: "--dir must be up|down|both".to_string(),
                };
            }
            dir = value.to_string();
        } else if let Some(value) = word.strip_prefix("--dir=") {
            if !matches!(value, "up" | "down" | "both") {
                return Command::Invalid {
                    message: "--dir must be up|down|both".to_string(),
                };
            }
            dir = value.to_string();
        } else {
            query_parts.push(word);
        }
        index += 1;
    }
    let query = query_parts.join(" ");
    if query.trim().is_empty() && follow_seq.is_none() {
        Command::Invalid {
            message: "recall needs a query: engram recall <query...> [--limit N]".to_string(),
        }
    } else {
        Command::Recall {
            query,
            limit,
            follow_seq,
            depth,
            dir,
        }
    }
}

/// Parse the tail of `reward <score> [attributions csv]`.
fn parse_reward(rest: &[&str]) -> Command {
    let Some(score_word) = rest.first() else {
        return Command::Invalid {
            message: "reward needs a score: engram reward <score> [attributions csv]"
                .to_string(),
        };
    };
    let Ok(score) = score_word.parse::<f64>() else {
        return Command::Invalid {
            message: format!("reward score is not a number: {score_word:?}"),
        };
    };
    let mut attributions = Vec::new();
    let mut recall_id = None;
    if let Some(second) = rest.get(1) {
        if let Some(id_str) = second.strip_prefix("--recall-id=") {
            let Ok(id) = id_str.trim().parse::<u64>() else {
                return Command::Invalid {
                    message: format!("reward recall id is not a number: {second:?}"),
                };
            };
            recall_id = Some(id);
        } else if *second == "--recall-id" {
            let id_str = rest.get(2).copied().unwrap_or("");
            let Ok(id) = id_str.trim().parse::<u64>() else {
                return Command::Invalid {
                    message: "reward needs a number after --recall-id".to_string(),
                };
            };
            recall_id = Some(id);
        } else {
            for part in second.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let Ok(value) = part.parse::<f64>() else {
                    return Command::Invalid {
                        message: format!("reward attribution is not a number: {part:?}"),
                    };
                };
                attributions.push(value);
            }
        }
    }
    Command::Reward {
        score,
        attributions,
        recall_id,
    }
}

/// Validate an `--as <label>` value against the writable edge labels.
fn parse_edge_label(label: &str) -> std::result::Result<&'static str, String> {
    link_labels()
        .iter()
        .copied()
        .find(|valid| *valid == label)
        .ok_or_else(|| {
            format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )
        })
}

/// Parse the tail of `link <from> <to> --as <label> [--caption "..."] [--ord N]`.
fn parse_link(rest: &[&str]) -> Command {
    let mut positional: Vec<&str> = Vec::new();
    let mut label: Option<&str> = None;
    let mut caption = String::new();
    let mut ord = 0_i64;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if word == "--as" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--as needs a label: engram link <from> <to> --as <label>".to_string(),
                };
            };
            label = Some(*value);
        } else if let Some(value) = word.strip_prefix("--as=") {
            label = Some(value);
        } else if word == "--caption" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--caption needs a value: engram link <from> <to> --as <label> [--caption TEXT]".to_string(),
                };
            };
            caption = (*value).to_string();
        } else if let Some(value) = word.strip_prefix("--caption=") {
            caption = value.to_string();
        } else if word == "--ord" {
            i += 1;
            let Some(value) = rest.get(i).and_then(|s| s.parse::<i64>().ok()) else {
                return Command::Invalid {
                    message: "--ord needs a number: engram link <from> <to> --as <label> [--ord N]"
                        .to_string(),
                };
            };
            ord = value;
        } else if let Some(value) = word.strip_prefix("--ord=") {
            let Ok(value) = value.parse::<i64>() else {
                return Command::Invalid {
                    message: "--ord needs a number: engram link <from> <to> --as <label> [--ord N]"
                        .to_string(),
                };
            };
            ord = value;
        } else {
            positional.push(word);
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Command::Invalid {
            message: "link needs <from> <to>: engram link <from> <to> --as <label> [--caption TEXT] [--ord N]".to_string(),
        };
    }
    let Some(from) = positional[0].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("link from id is not a number: {:?}", positional[0]),
        };
    };
    let Some(to) = positional[1].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("link to id is not a number: {:?}", positional[1]),
        };
    };
    let Some(raw_label) = label else {
        return Command::Invalid {
            message: format!(
                "link needs --as <label>; valid labels: {}",
                link_labels().join(", ")
            ),
        };
    };
    let label = match parse_edge_label(raw_label) {
        Ok(label) => label,
        Err(message) => return Command::Invalid { message },
    };
    Command::Link {
        from,
        to,
        label: label.to_string(),
        caption,
        ord,
    }
}

/// Parse the tail of `unlink <from> <to> --as <label> [--edge-id N]`.
fn parse_unlink(rest: &[&str]) -> Command {
    let mut positional: Vec<&str> = Vec::new();
    let mut label: Option<&str> = None;
    let mut edge_id: Option<u64> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if word == "--as" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--as needs a label: engram unlink <from> <to> --as <label>".to_string(),
                };
            };
            label = Some(*value);
        } else if let Some(value) = word.strip_prefix("--as=") {
            label = Some(value);
        } else if word == "--edge-id" {
            i += 1;
            let Some(value) = rest.get(i).and_then(|s| s.parse::<u64>().ok()) else {
                return Command::Invalid {
                    message: "--edge-id needs a number: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
                };
            };
            edge_id = Some(value);
        } else if let Some(value) = word.strip_prefix("--edge-id=") {
            let Ok(value) = value.parse::<u64>() else {
                return Command::Invalid {
                    message: "--edge-id needs a number: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
                };
            };
            edge_id = Some(value);
        } else {
            positional.push(word);
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Command::Invalid {
            message: "unlink needs <from> <to>: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
        };
    }
    let Some(from) = positional[0].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("unlink from id is not a number: {:?}", positional[0]),
        };
    };
    let Some(to) = positional[1].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("unlink to id is not a number: {:?}", positional[1]),
        };
    };
    let Some(raw_label) = label else {
        return Command::Invalid {
            message: format!(
                "unlink needs --as <label>; valid labels: {}",
                link_labels().join(", ")
            ),
        };
    };
    let label = match parse_edge_label(raw_label) {
        Ok(label) => label,
        Err(message) => return Command::Invalid { message },
    };
    Command::Unlink {
        from,
        to,
        label: label.to_string(),
        edge_id,
    }
}

/// Parse `links <id>`.
fn parse_links(rest: &[&str]) -> Command {
    if rest.len() != 1 {
        return Command::Invalid {
            message: "links needs one id: engram links <id>".to_string(),
        };
    }
    let Ok(id) = rest[0].parse::<u64>() else {
        return Command::Invalid {
            message: format!("links id is not a number: {:?}", rest[0]),
        };
    };
    Command::Links { id }
}

/// Parse the tail of `update <id> [--title STR] [--description TEXT] [--domain SLUG]`.
fn parse_update(rest: &[&str]) -> Command {
    let Some(id) = rest.first().and_then(|s| s.parse::<u64>().ok()) else {
        return Command::Invalid {
            message: "update needs an id: engram update <id> [--title STR] [--description TEXT] [--domain SLUG]".to_string(),
        };
    };
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut i = 1;
    while i < rest.len() {
        let word = rest[i];
        let (slot, flag) = if word == "--title" {
            (&mut title, "--title")
        } else if word == "--description" {
            (&mut description, "--description")
        } else if word == "--domain" {
            (&mut domain, "--domain")
        } else {
            return Command::Invalid {
                message: format!("unknown update option {word:?}: engram update <id> [--title STR] [--description TEXT] [--domain SLUG]"),
            };
        };
        i += 1;
        let Some(value) = rest.get(i) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        *slot = Some((*value).to_string());
        i += 1;
    }
    Command::Update {
        id,
        title,
        description,
        domain,
    }
}

/// Parse the tail of `forget engram|document|artifact <id> [flags]`.
fn parse_forget(rest: &[&str]) -> Command {
    let Some(kind_word) = rest.first() else {
        return Command::Invalid {
            message: "forget needs a kind: engram forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]".to_string(),
        };
    };
    let kind = match *kind_word {
        "engram" => ForgetKind::Engram,
        "document" => ForgetKind::Document,
        "artifact" => ForgetKind::Artifact,
        other => {
            return Command::Invalid {
                message: format!("unknown forget kind {other:?}; expected engram|document|artifact"),
            };
        }
    };
    let Some(id) = rest.get(1).and_then(|s| s.parse::<u64>().ok()) else {
        return Command::Invalid {
            message: format!("forget needs an id after {kind_word:?}"),
        };
    };
    let mut hard = false;
    let mut delete_bytes = false;
    let mut force = false;
    for word in &rest[2..] {
        match *word {
            "--hard" => hard = true,
            "--delete-bytes" => delete_bytes = true,
            "--force" => force = true,
            other => {
                return Command::Invalid {
                    message: format!("unknown forget option {other:?}: [--hard] [--delete-bytes] [--force]"),
                };
            }
        }
    }
    Command::Forget {
        kind,
        id,
        hard,
        delete_bytes,
        force,
    }
}

/// Parse `document create|info|forget`.
fn parse_document(rest: &[&str]) -> Command {
    let Some(action) = rest.first() else {
        return Command::Invalid {
            message: "document needs a subcommand: engram document create|info|forget".to_string(),
        };
    };
    match *action {
        "create" => {
            let mut title: Option<String> = None;
            let mut description = String::new();
            let mut domain = "shared".to_string();
            let mut source_artifact: Option<u64> = None;
            let mut i = 1;
            while i < rest.len() {
                let word = rest[i];
                // Both `--flag value` and `--flag=value` are accepted.
                let inline = word.find('=').map(|at| (&word[..at], &word[at + 1..]));
                let (flag, attached): (&str, Option<&str>) = match inline {
                    Some((name, value)) => (name, Some(value)),
                    None => (word, None),
                };
                let value = match attached {
                    Some(value) => value,
                    None => {
                        i += 1;
                        match rest.get(i) {
                            Some(value) => *value,
                            None => {
                                return Command::Invalid {
                                    message: format!("{flag} needs a value"),
                                };
                            }
                        }
                    }
                };
                match flag {
                    "--title" => title = Some(value.to_string()),
                    "--description" => description = value.to_string(),
                    "--domain" => domain = value.to_string(),
                    "--source-artifact" => {
                        let Ok(id) = value.parse::<u64>() else {
                            return Command::Invalid {
                                message: format!("--source-artifact needs a number: {value:?}"),
                            };
                        };
                        source_artifact = Some(id);
                    }
                    other => {
                        return Command::Invalid {
                            message: format!("unknown document create option {other:?}: --title --description --domain --source-artifact"),
                        };
                    }
                }
                i += 1;
            }
            let Some(title) = title else {
                return Command::Invalid {
                    message: "document create needs --title: engram document create --title \"...\" [--description TEXT] [--domain d] [--source-artifact id]".to_string(),
                };
            };
            Command::DocumentCreate {
                title,
                description,
                domain,
                source_artifact,
            }
        }
        "info" => {
            if rest.len() != 2 {
                return Command::Invalid {
                    message: "document info needs one id: engram document info <id>".to_string(),
                };
            }
            let Ok(id) = rest[1].parse::<u64>() else {
                return Command::Invalid {
                    message: format!("document info id is not a number: {:?}", rest[1]),
                };
            };
            Command::DocumentInfo { id }
        }
        "forget" => {
            let Some(id) = rest.get(1).and_then(|s| s.parse::<u64>().ok()) else {
                return Command::Invalid {
                    message: "document forget needs an id: engram document forget <id> [--hard]"
                        .to_string(),
                };
            };
            let mut hard = false;
            for word in &rest[2..] {
                match *word {
                    "--hard" => hard = true,
                    other => {
                        return Command::Invalid {
                            message: format!("unknown document forget option {other:?}: [--hard]"),
                        };
                    }
                }
            }
            Command::DocumentForget { id, hard }
        }
        other => Command::Invalid {
            message: format!("unknown document subcommand {other:?}; expected create|info|forget"),
        },
    }
}

/// Parse `setup` (no args — dimension comes from env `EMBEDDING_DIM`).
fn parse_setup(rest: &[&str]) -> Command {
    if rest.is_empty() {
        return Command::Setup;
    }
    Command::Invalid {
        message: "setup takes no args (dimension comes from env EMBEDDING_DIM): engram setup".to_string(),
    }
}

/// Agent-focused usage: the 6 memory commands (for `help`/`--help`/`-h` and invalid).
fn usage() -> &'static str {
    "usage: engram <command> [args]\n\
     capability: episodic memory with optional sequential story chains (TemporalSequence); every recall must be rewarded via reward (use recall_id from recall); recall answers \"I don't know\" when nothing is relevant; learning is automatic (just recall+reward) — run status to see its state\n\
     \n\
     commands:\n\
     \x20 ingest <text...>  store one episodic memory (no sequence needed)\n\
     \x20   optionally sequential: --seq <prev_id> links this engram after <prev_id> via TemporalSequence (use previous ingest's returned id); --seq-pos N groups many engrams at same position N before next (fan-out at level)\n\
     \x20   as a document chunk: --document <id> [--at N] [--attach <artifact_id>[:caption]] (repeatable; cannot combine with --seq)\n\
     \x20 document create --title STR [--description TEXT] [--domain d] [--source-artifact id]  create a document\n\
     \x20 document info <id>                 print chunk_count, next_ord and ord_gaps for crash resume\n\
     \x20 document forget <id> [--hard]      delete a document (--hard also drops its chunks)\n\
     \x20 recall <query...> [--limit N]  recall top-N memories as JSON (default 5); sequential results show [sequential: pos=N head=ID]; prints \"I don't know\" when no hit clears the relevance floor (MNEMOS_RECALL_MIN_SIM, default 0.70)\n\
     \x20   optionally walk chain: --follow-seq <id> start from engram <id> (ignore query), --depth N steps (default 10), --dir up|down|both (default down) to traverse TemporalSequence\n\
     \x20 reward <score -1.0 to 1.0> [--recall-id N | attributions csv]  reward a recall based on relevancy of recalled memories so memory learns (edge weights via Adam) — must reward each recall (1.0 relevant positive, -1.0 irrelevant negative, 0 no-op)\n\
     \x20 consolidate                         run one consolidation cycle\n\
     \x20 link <from> <to> --as <label> [--caption TEXT] [--ord N]  add an edge (idempotent; ord 0 = append)\n\
     \x20 unlink <from> <to> --as <label> [--edge-id N]  remove one or all labeled edges\n\
     \x20 links <id>                          list both directions of a node's edges with ids\n\
     \x20 update <id> [--title STR] [--description TEXT] [--domain SLUG]  patch a node\n\
     \x20 forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]  delete (bytes only on explicit opt-in)\n\
     \x20 stats                               print memory stats as JSON\n\
     \x20 status                              check embedding + LLM reachability, memory stats, and learning state (model seed|local, feedback reward_events, alpha, shadow|active)"
}

/// Operator usage: all commands (for `--help-all` / `help-all`).
fn usage_all() -> &'static str {
    "usage: engram <command> [args]\n\
     capability: episodic memory with optional sequential story chains (TemporalSequence); every recall must be rewarded via reward (use recall_id from recall); recall answers \"I don't know\" when nothing is relevant\n\
     \n\
     commands:\n\
     \x20 ingest <text...>  store one episodic memory (no sequence needed)\n\
     \x20   optionally sequential: --seq <prev_id> links after <prev_id> via TemporalSequence (use previous ingest's returned id); --seq-pos N groups many engrams at same position N before next (fan-out)\n\
     \x20   as a document chunk: --document <id> [--at N] [--attach <artifact_id>[:caption]] (repeatable; cannot combine with --seq)\n\
     \x20 document create --title STR [--description TEXT] [--domain d] [--source-artifact id]  create a document\n\
     \x20 document info <id>                 print chunk_count, next_ord and ord_gaps for crash resume\n\
     \x20 document forget <id> [--hard]      delete a document (--hard also drops its chunks)\n\
     \x20 recall <query...> [--limit N]  recall top-N memories as JSON (default 5); sequential results show [sequential: pos=N head=ID]; prints \"I don't know\" when no hit clears the relevance floor (MNEMOS_RECALL_MIN_SIM, default 0.70)\n\
     \x20   optionally walk chain: --follow-seq <id> start from <id> (ignore query), --depth N steps (default 10), --dir up|down|both (default down) to traverse TemporalSequence\n\
     \x20 reward <score -1.0 to 1.0> [--recall-id N | attributions csv]  reward a recall based on relevancy of recalled memories so memory learns (edge weights via Adam) — must reward each recall (1.0 relevant positive, -1.0 irrelevant negative, 0 no-op)\n\
     \x20 consolidate                         run one consolidation cycle\n\
     \x20 link <from> <to> --as <label> [--caption TEXT] [--ord N]  add an edge (idempotent; ord 0 = append; labels: AttachedTo|RelatedTo|Supersedes|References)\n\
     \x20 unlink <from> <to> --as <label> [--edge-id N]  remove one exact edge by id, or all labeled edges between the pair\n\
     \x20 links <id>                          list both directions of a node's edges with edge ids (use with unlink --edge-id)\n\
     \x20 update <id> [--title STR] [--description TEXT] [--domain SLUG]  patch a node (description re-embeds an Artifact)\n\
     \x20 forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]  default keeps bytes; --hard drops document chunks; bytes deleted only when the sha is unshared\n\
     \x20 setup                               create Engram vector index (dim from env EMBEDDING_DIM)\n\
     \x20 stats                               print memory stats as JSON\n\
     \x20 status                              check embedding + LLM reachability, memory stats, and learning state (model seed|local, feedback reward_events, alpha, shadow|active)\n\
     \x20 train-reranker                      batch-train the learned reranker from the feedback log (operator; optional — online learning is automatic)\n\
     \x20 mcp-server                           serve the full MCP server over stdio\n\
     \x20 mcp-tools                            serve the MCP tool subset over stdio\n\
     \x20 serve (daemon, up)                   persistent daemon: HTTP /mcp*, /cli, /health, /telemetry* + background tasks (stays in terminal)\n\
     \n\
     daemon mode:\n\
     \x20 CLI commands only hit the running daemon (POST /cli). If it is\n\
     \x20 not running, they print an error — start it with `engram serve`.\n\
     \n\
     env:\n\
     \x20 LLM_PROVIDER=openai|xai|anthropic|ollama (default openai)\n\
     \x20 EMBEDDING_PROVIDER=openai|local      (default openai)"
}

/// Print one compact JSON result for the graph-mutation commands.
fn print_json<T: serde::Serialize>(value: &T) -> i32 {
    match serde_json::to_string(value) {
        Ok(json) => {
            println!("{json}");
            0
        }
        Err(error) => {
            eprintln!("engram: error: failed to encode result: {error}");
            1
        }
    }
}

/// Build one chat provider from `LLM_PROVIDER` (default `openai`).
///
/// # Errors
///
/// Returns a message when `LLM_PROVIDER` names an unknown provider.
fn build_chat_provider(config: &LlmConfig) -> Result<Box<dyn LlmProvider>, String> {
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
fn build_embedding_provider(config: &LlmConfig) -> Result<Box<dyn EmbeddingProvider>, String> {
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

/// Base URL of the running daemon (`MNEMOS_MCP_HOST`/`MNEMOS_MCP_PORT`,
/// default `127.0.0.1:4545`).
fn daemon_base_url() -> String {
    let host = std::env::var("MNEMOS_MCP_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = std::env::var("MNEMOS_MCP_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(4545);
    format!("http://{host}:{port}")
}

/// Optional bearer token for daemon requests (`MNEMOS_MCP_TOKEN`, like the server).
fn daemon_token() -> Option<String> {
    std::env::var("MNEMOS_MCP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Try the running daemon for one CLI command.
///
/// Returns `Some(exit_code)` when the daemon answered (success or
/// application error), `None` when unreachable so the caller reports
/// "daemon not running". A 600ms health probe avoids hanging when nothing
/// listens. Auth mirrors the server (`Authorization: Bearer` when set).
async fn try_daemon(command: &Command) -> Option<i32> {
    let body = match command {
        Command::Ingest { text, prev_id, seq_pos, document, at, attach } => {
            serde_json::json!({"command": "ingest", "text": text, "prev_id": prev_id, "seq_pos": seq_pos, "document": document, "at": at, "attach": attach})
        }
        Command::Recall { query, limit, follow_seq, depth, dir } => {
            serde_json::json!({"command": "recall", "query": query, "limit": limit, "follow_seq": follow_seq, "depth": depth, "dir": dir})
        }
        Command::Reward { score, attributions, recall_id } => {
            serde_json::json!({"command": "reward", "score": score, "attributions": attributions, "recall_id": recall_id})
        }
        // Graph-mutation bodies are forwarded like the older commands so no
        // CLI invocation opens a second embedded handle while a daemon runs.
        // The daemon-side `/cli` handlers are a follow-up (WP-12).
        Command::Link { from, to, label, caption, ord } => {
            serde_json::json!({"command": "link", "from": from, "to": to, "label": label, "caption": caption, "ord": ord})
        }
        Command::Unlink { from, to, label, edge_id } => {
            serde_json::json!({"command": "unlink", "from": from, "to": to, "label": label, "edge_id": edge_id})
        }
        Command::Links { id } => serde_json::json!({"command": "links", "id": id}),
        Command::Update { id, title, description, domain } => {
            serde_json::json!({"command": "update", "id": id, "title": title, "description": description, "domain": domain})
        }
        Command::Forget { kind, id, hard, delete_bytes, force } => {
            let kind = match kind {
                ForgetKind::Engram => "engram",
                ForgetKind::Document => "document",
                ForgetKind::Artifact => "artifact",
            };
            serde_json::json!({"command": "forget", "kind": kind, "id": id, "hard": hard, "delete_bytes": delete_bytes, "force": force})
        }
        Command::DocumentCreate { title, description, domain, source_artifact } => {
            serde_json::json!({"command": "document", "op": "create", "title": title, "description": description, "domain": domain, "source_artifact": source_artifact})
        }
        Command::DocumentInfo { id } => {
            serde_json::json!({"command": "document", "op": "info", "id": id})
        }
        Command::DocumentForget { id, hard } => {
            serde_json::json!({"command": "document", "op": "forget", "id": id, "hard": hard})
        }
        Command::Consolidate => serde_json::json!({"command": "consolidate", "aggressive": true}),
        Command::Setup => {
            serde_json::json!({"command": "setup"})
        }
        Command::Stats => serde_json::json!({"command": "stats"}),
        Command::Status => serde_json::json!({"command": "status"}),
        _ => return None,
    };
    let client = reqwest::Client::new();
    let base = daemon_base_url();
    let health = tokio::time::timeout(
        std::time::Duration::from_millis(600),
        client.get(format!("{base}/health")).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !health.status().is_success() {
        return None;
    }
    let mut post = client.post(format!("{base}/cli")).json(&body);
    if let Some(token) = daemon_token() {
        post = post.bearer_auth(token);
    }
    let resp = tokio::time::timeout(std::time::Duration::from_secs(120), post.send())
        .await
        .ok()?
        .ok()?;
    let json: serde_json::Value = resp.json().await.ok()?;
    if json.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        match command {
            Command::Ingest { document: Some(_), .. } => {
                // A document chunk returns both the id and its position.
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
            Command::Ingest { .. } => {
                println!("{}", json.get("data").and_then(|d| d.get("engram_id")).map_or(String::new(), ToString::to_string));
                Some(0)
            }
            Command::Reward { .. } => {
                println!("reward applied (daemon)");
                Some(0)
            }
            Command::Recall { follow_seq: Some(_), .. } => {
                // Sequential chain walk (not a relevance query).
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
            Command::Recall { .. } => {
                let data = json.get("data").unwrap_or(&serde_json::Value::Null);
                let empty = data
                    .get("results")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(Vec::is_empty);
                if empty {
                    println!("I don't know");
                } else {
                    println!("{data}");
                }
                Some(0)
            }
            _ => {
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
        }
    } else {
        eprintln!(
            "engram: daemon error: {}",
            json.get("error").and_then(|v| v.as_str()).unwrap_or("unknown")
        );
        Some(1)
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
fn index_status(config: &MnemosConfig) -> serde_json::Value {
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
fn ensure_data_root(config: &MnemosConfig) {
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
async fn serve_forever(config: &MnemosConfig) -> i32 {
    // Bind the port FIRST. Opening the embedded DB invalidates any older
    // handle on the same path ("newer DB client"), so a second `serve` that
    // would fail to bind must fail here — before it can break a live daemon.
    let listener = match mnemos_mcp_http::bind_listener().await {
        Ok(listener) => listener,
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
    // Protocol tools need their own provider handles (cheap HTTP clients)
    // but share the daemon's single storage handle (see above).
    let protocol = match build_protocol_tools(&cli, config, storage).await {
        Ok(p) => p,
        Err(message) => {
            eprintln!("engram: error: {message}");
            return 1;
        }
    };
    match mnemos_mcp_http::serve_on(listener, protocol, cli).await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("engram: error: serve failed: {error}");
            1
        }
    }
}

/// Assemble [`ProtocolTools`] for the daemon's `/mcp` surface.
async fn build_protocol_tools(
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
async fn build_cli(config: &MnemosConfig, storage: Storage) -> Result<Arc<Cli>, String> {

    // Each ML model needs its own `Box<dyn LlmProvider>`; the providers are
    // cheap HTTP clients, so one is built per model.
    // Detector and splitter also get their own providers (auto-wired, not opt-in).
    let detector_for_ingestion = ContradictionDetector::new(build_chat_provider(&config.llm)?);
    let splitter_for_cli = MitosisSplitter::new(build_chat_provider(&config.llm)?);
    let detector_for_cli = ContradictionDetector::new(build_chat_provider(&config.llm)?);

    let ingestion = IngestionPipeline::new(
        Box::new(LlmEmotionalTagger::new(build_chat_provider(&config.llm)?)),
        Box::new(LlmImportanceScorer::new(build_chat_provider(
            &config.llm,
        )?)),
        Box::new(LlmConceptExtractor::new(build_chat_provider(&config.llm)?)),
        build_embedding_provider(&config.llm)?,
        storage.clone(),
    )
    .with_contradiction_detector(detector_for_ingestion);
    let retrieval = RetrievalPipeline::new(
        storage.clone(),
        StimulationEngine::new(config.stimulation.clone(), EdgeWeights::defaults()),
        EdgeWeights::defaults(),
        // Second embedder instance: pipelines each own theirs. For `local`
        // this loads the on-device model twice (the Hub cache is reused, so
        // the weights download only once).
        build_embedding_provider(&config.llm)?,
    );
    let consolidation =
        ConsolidationPipeline::new(storage.clone(), config.consolidation.clone());
    Ok(Arc::new(
        Cli::new(ingestion, retrieval, consolidation, storage)
            // Honour MNEMOS_ARTIFACTS_DIR so forget --delete-bytes removes the
            // same CAS file ingestion wrote, not a guessed data-root path.
            .with_artifact_dir(config.artifacts.effective_dir(&config.storage))
            .with_contradiction_detector(detector_for_cli)
            .with_mitosis_splitter(splitter_for_cli),
    ))
}

/// Run the binary; returns the process exit code.
async fn run(argv: Vec<String>) -> i32 {
    let command = parse_args(&argv);
    match command {
        Command::Help => {
            println!("{}", usage());
            0
        }
        Command::HelpAll => {
            println!("{}", usage_all());
            0
        }
        Command::Invalid {
            message,
        } => {
            eprintln!("engram: error: {message}\n{}", usage());
            2
        }
        Command::TrainReranker => train_reranker(),
        Command::McpServer | Command::McpTools | Command::Serve | Command::Ingest {
            ..
        } | Command::Recall {
            ..
        } | Command::Reward {
            ..
        } | Command::Link { .. }
        | Command::Unlink { .. }
        | Command::Links { .. }
        | Command::Update { .. }
        | Command::Forget { .. }
        | Command::DocumentCreate { .. }
        | Command::DocumentInfo { .. }
        | Command::DocumentForget { .. }
        | Command::Setup | Command::Consolidate | Command::Stats | Command::Status => {
            dispatch(command).await
        }
    }
}

/// Build config + pipelines, then run one non-help [`Command`].
async fn dispatch(command: Command) -> i32 {
    let config = match MnemosConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("engram: error: failed to load config: {error}");
            return 1;
        }
    };
    eprintln!(
        "engram: storage backend=requested:{:?} effective:{:?} database={:?}",
        config.storage.backend,
        config.storage.effective_backend(),
        config.storage.database
    );
    // Persistent daemon: pipelines built once, HTTP forever + background tasks.
    if matches!(command, Command::Serve) {
        return serve_forever(&config).await;
    }
    // Thin client: CLI commands ONLY hit the running daemon (same pipelines,
    // shared learning state, background processing alive). No embedded
    // one-shot fallback — everything must be calculated by the daemon so
    // background tasks occur and telemetry records everything.
    let forwardable = matches!(
        command,
        Command::Ingest { .. }
            | Command::Recall { .. }
            | Command::Reward { .. }
            | Command::Link { .. }
            | Command::Unlink { .. }
            | Command::Links { .. }
            | Command::Update { .. }
            | Command::Forget { .. }
            | Command::DocumentCreate { .. }
            | Command::DocumentInfo { .. }
            | Command::DocumentForget { .. }
            | Command::Consolidate
            | Command::Stats
            | Command::Setup
            // Status MUST be forwarded: it is read-only and must not open the
            // embedded DB locally, or it would invalidate the daemon's handle
            // ("detected newer DB client").
            | Command::Status
    );
    if forwardable {
        if let Some(code) = try_daemon(&command).await {
            eprintln!("engram: via daemon {}", daemon_base_url());
            return code;
        }
        eprintln!(
            "engram: error: engram daemon is not running (tried {}). Start it with `engram serve` first.",
            daemon_base_url()
        );
        mnemos_telemetry::global().record(
            "mnemos-app",
            "daemon_unreachable",
            false,
            &daemon_base_url(),
        );
        return 1;
    }
    // mcp-server / mcp-tools open storage locally: make sure the root exists.
    ensure_data_root(&config);
    let storage = match Storage::from_config(&config.storage).await {
        Ok(s) => s,
        Err(error) => {
            eprintln!("engram: error: {error}");
            return 1;
        }
    };
    let cli = match build_cli(&config, storage).await {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("engram: error: {message}");
            return 1;
        }
    };
    match command {
        Command::Ingest { text, prev_id, seq_pos, document, at, attach } => {
            // A document chunk carries its own position, so `--document` and
            // `--seq` are mutually exclusive (rejected at parse time).
            let out = match document {
                Some(doc) => cli
                    .ingest_chunk(&text, doc, at, &attach)
                    .await
                    .map(|(id, ord)| format!("{{\"engram_id\":{id},\"chunk_ord\":{ord}}}"))
                    .map_err(|e| e.to_string()),
                None => {
                    let r = match prev_id {
                        Some(pid) => cli.ingest_sequential(&text, Some(pid), seq_pos).await,
                        None => cli.ingest(&text).await,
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
        Command::DocumentCreate { title, description, domain, source_artifact } => {
            match cli
                .document_create(&title, &description, &domain, source_artifact)
                .await
            {
                Ok(id) => {
                    println!("{id}");
                    0
                }
                Err(error) => {
                    eprintln!("engram: error: document create failed: {error}");
                    1
                }
            }
        }
        Command::DocumentInfo { id } => match cli.document_info(id).await {
            Ok(info) => match serde_json::to_string(&info) {
                Ok(json) => {
                    println!("{json}");
                    0
                }
                Err(error) => {
                    eprintln!("engram: error: failed to encode document info: {error}");
                    1
                }
            },
            Err(error) => {
                eprintln!("engram: error: document info failed: {error}");
                1
            }
        },
        Command::DocumentForget { id, hard } => match cli.document_forget(id, hard).await {
            Ok(outcome) => match serde_json::to_string(&outcome) {
                Ok(json) => {
                    println!("{json}");
                    0
                }
                Err(error) => {
                    eprintln!("engram: error: failed to encode outcome: {error}");
                    1
                }
            },
            Err(error) => {
                eprintln!("engram: error: document forget failed: {error}");
                1
            }
        },
        Command::Recall { query, limit, follow_seq, depth, dir } => {
            if let Some(sid) = follow_seq {
                match cli.follow_sequence(sid, depth, &dir).await {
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
                match cli.recall(&query, limit).await {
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
        Command::Reward {
            score,
            attributions,
            recall_id,
        } => match if let Some(id) = recall_id {
            cli.reward_with_id(id, score).await
        } else {
            cli.reward(&attributions, score).await
        } {
            Ok(()) => {
                println!("reward applied");
                0
            }
            Err(error) => {
                eprintln!("engram: error: reward failed: {error}");
                1
            }
        },
        Command::Consolidate => match cli.consolidate().await {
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
        },
        Command::Setup => match cli.setup_vector_index(config.llm.embedding_dim).await {
            Ok(message) => {
                println!("{message}");
                0
            }
            Err(error) => {
                eprintln!("engram: error: setup failed: {error}");
                1
            }
        },
        Command::Stats => match cli.stats().await {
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
        },
        Command::Link {
            from,
            to,
            label,
            caption,
            ord,
        } => match cli.link(from, to, &label, &caption, ord).await {
            Ok(outcome) => print_json(&outcome),
            Err(error) => {
                eprintln!("engram: error: link failed: {error}");
                1
            }
        },
        Command::Unlink {
            from,
            to,
            label,
            edge_id,
        } => match cli.unlink(from, to, &label, edge_id).await {
            Ok(removed) => print_json(&serde_json::json!({"unlinked": removed})),
            Err(error) => {
                eprintln!("engram: error: unlink failed: {error}");
                1
            }
        },
        Command::Links { id } => match cli.links(id).await {
            Ok(edges) => print_json(&edges),
            Err(error) => {
                eprintln!("engram: error: links failed: {error}");
                1
            }
        },
        Command::Update {
            id,
            title,
            description,
            domain,
        } => {
            let label = match cli.node_label(id).await {
                Ok(label) => label,
                Err(error) => {
                    eprintln!("engram: error: update failed: {error}");
                    return 1;
                }
            };
            let target = match label.as_str() {
                "Artifact" => UpdateTarget::Artifact(id),
                "Document" => UpdateTarget::Document(id),
                "Engram" => UpdateTarget::Engram(id),
                other => {
                    eprintln!("engram: error: update needs an Artifact, Document, or Engram id (got {other:?})");
                    return 1;
                }
            };
            let patch = UpdatePatch {
                title,
                description,
                domain,
                tags: None,
            };
            match cli.update(target, patch).await {
                Ok(outcome) => print_json(&outcome),
                Err(error) => {
                    eprintln!("engram: error: update failed: {error}");
                    1
                }
            }
        }
        Command::Forget {
            kind,
            id,
            hard,
            delete_bytes,
            force,
        } => {
            let target = match kind {
                ForgetKind::Engram => ForgetTarget::Engram(id),
                ForgetKind::Document => ForgetTarget::Document(id),
                ForgetKind::Artifact => ForgetTarget::Artifact(id),
            };
            let opts = ForgetOptions {
                hard,
                delete_bytes,
                force,
            };
            match cli.forget(target, opts).await {
                Ok(outcome) => print_json(&outcome),
                Err(error) => {
                    eprintln!("engram: error: forget failed: {error}");
                    1
                }
            }
        }
        Command::Status => {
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
                "indexes": index_status(&config),
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            0
        },
        // `mnemos-mcp-server` returns `mnemos_core::Result`; `mnemos-mcp-tools`
        // returns `Result<_, rmcp::RmcpError>` — both map to a message + exit 1.
        Command::McpServer => match mnemos_mcp_server::run(cli).await {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("engram: error: mcp-server failed: {error}");
                1
            }
        },
        Command::McpTools => match mnemos_mcp_tools::run(cli).await {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("engram: error: mcp-tools failed: {error}");
                1
            }
        },
        Command::Help
        | Command::HelpAll
        | Command::TrainReranker
        | Command::Invalid {
            ..
        } => {
            eprintln!("engram: error: unexpected command\n{}", usage());
            2
        }
        Command::Serve => {
            eprintln!("engram: error: unexpected command\n{}", usage());
            2
        }
    }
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

/// Train the learned reranker (Option B) from the feedback log.
///
/// Thin wrapper over [`mnemos_reranker::train_from_log`] (shared with the HTTP
/// mirror endpoint). Labels are per-recall, so preference pairs are built
/// across recalls (positive-reward candidates vs negative-reward candidates).
fn train_reranker() -> i32 {
    let log_path = std::env::var("MNEMOS_FEEDBACK_LOG")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/feedback.jsonl".to_string());
    let model_path = std::env::var("MNEMOS_RERANKER_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
    match mnemos_reranker::train_from_log(&log_path, &model_path) {
        Ok(summary) => {
            println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
            0
        }
        Err(message) => {
            eprintln!("engram: {message}");
            1
        }
    }
}

#[tokio::main]
async fn main() {
    load_env_files();
    let code = run(std::env::args().collect()).await;
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        std::iter::once("mnemos")
            .chain(words.iter().copied())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn ingest_joins_words() {
        assert_eq!(
            parse_args(&argv(&["ingest", "the", "sky", "is", "blue"])),
            Command::Ingest {
                text: "the sky is blue".to_string(),
                prev_id: None,
                seq_pos: None,
                document: None,
                at: None,
                attach: Vec::new(),
            }
        );
    }

    #[test]
    fn ingest_without_text_is_invalid() {
        assert!(matches!(
            parse_args(&argv(&["ingest"])),
            Command::Invalid {
                ..
            }
        ));
    }

    #[test]
    fn recall_defaults_to_default_limit() {
        assert_eq!(
            parse_args(&argv(&["recall", "blue", "sky"])),
            Command::Recall {
                query: "blue sky".to_string(),
                limit: DEFAULT_RECALL_LIMIT,
                follow_seq: None,
                depth: 10,
                dir: "down".to_string()
            }
        );
    }

    #[test]
    fn recall_parses_limit_before_and_after_query() {
        assert_eq!(
            parse_args(&argv(&["recall", "--limit", "3", "blue", "sky"])),
            Command::Recall {
                query: "blue sky".to_string(),
                limit: 3,
                follow_seq: None,
                depth: 10,
                dir: "down".to_string()
            }
        );
        assert_eq!(
            parse_args(&argv(&["recall", "blue", "sky", "--limit=7"])),
            Command::Recall {
                query: "blue sky".to_string(),
                limit: 7,
                follow_seq: None,
                depth: 10,
                dir: "down".to_string()
            }
        );
    }

    #[test]
    fn recall_without_query_or_bad_limit_is_invalid() {
        assert!(matches!(
            parse_args(&argv(&["recall"])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["recall", "--limit", "3"])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["recall", "sky", "--limit", "many"])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["recall", "sky", "--limit"])),
            Command::Invalid {
                ..
            }
        ));
    }

    #[test]
    fn reward_parses_score_and_optional_csv() {
        assert_eq!(
            parse_args(&argv(&["reward", "0.8"])),
            Command::Reward {
                score: 0.8,
                attributions: Vec::new(),
                recall_id: None,
            }
        );
        assert_eq!(
            parse_args(&argv(&["reward", "-1", "0.5, 0.25,0.125"])),
            Command::Reward {
                score: -1.0,
                attributions: vec![0.5, 0.25, 0.125],
                recall_id: None,
            }
        );
    }

    #[test]
    fn reward_parses_recall_id_forms() {
        assert_eq!(
            parse_args(&argv(&["reward", "1.0", "--recall-id", "7"])),
            Command::Reward {
                score: 1.0,
                attributions: Vec::new(),
                recall_id: Some(7),
            }
        );
        assert_eq!(
            parse_args(&argv(&["reward", "1.0", "--recall-id=9"])),
            Command::Reward {
                score: 1.0,
                attributions: Vec::new(),
                recall_id: Some(9),
            }
        );
        assert!(matches!(
            parse_args(&argv(&["reward", "1.0", "--recall-id", "nope"])),
            Command::Invalid { .. }
        ));
    }

    #[test]
    fn reward_rejects_missing_or_bad_numbers() {
        assert!(matches!(
            parse_args(&argv(&["reward"])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["reward", "high"])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["reward", "1.0", "0.5,nope"])),
            Command::Invalid {
                ..
            }
        ));
    }

    #[test]
    fn bare_commands_parse() {
        assert_eq!(parse_args(&argv(&["consolidate"])), Command::Consolidate);
        assert_eq!(parse_args(&argv(&["stats"])), Command::Stats);
        assert_eq!(parse_args(&argv(&["mcp-server"])), Command::McpServer);
        assert_eq!(parse_args(&argv(&["mcp-tools"])), Command::McpTools);
        assert_eq!(parse_args(&argv(&["help"])), Command::Help);
        assert_eq!(parse_args(&argv(&["--help"])), Command::Help);
        assert_eq!(parse_args(&argv(&["-h"])), Command::Help);
    }

    #[test]
    fn missing_and_unknown_commands_are_invalid() {
        assert!(matches!(
            parse_args(&argv(&[])),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&[]),
            Command::Invalid {
                ..
            }
        ));
        assert!(matches!(
            parse_args(&argv(&["frobnicate"])),
            Command::Invalid {
                ..
            }
        ));
    }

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

    #[test]
    fn link_parses_caption_ord_and_defaults() {
        assert_eq!(
            parse_args(&argv(&[
                "link", "1", "2", "--as", "AttachedTo", "--caption", "Fig 1"
            ])),
            Command::Link {
                from: 1,
                to: 2,
                label: "AttachedTo".to_string(),
                caption: "Fig 1".to_string(),
                ord: 0,
            }
        );
        assert_eq!(
            parse_args(&argv(&[
                "link", "1", "2", "--as=RelatedTo", "--caption=Fig 6", "--ord=4"
            ])),
            Command::Link {
                from: 1,
                to: 2,
                label: "RelatedTo".to_string(),
                caption: "Fig 6".to_string(),
                ord: 4,
            }
        );
        assert_eq!(
            parse_args(&argv(&["link", "1", "2", "--as=Supersedes", "--ord", "7"])),
            Command::Link {
                from: 1,
                to: 2,
                label: "Supersedes".to_string(),
                caption: String::new(),
                ord: 7,
            }
        );
    }

    #[test]
    fn link_rejects_unknown_label_and_missing_as() {
        let bad = parse_args(&argv(&["link", "1", "2", "--as", "Bogus"]));
        match bad {
            Command::Invalid { message } => {
                assert!(message.contains("Bogus"));
                assert!(message.contains("AttachedTo"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        match parse_args(&argv(&["link", "1", "2"])) {
            Command::Invalid { message } => assert!(message.contains("--as")),
            other => panic!("expected Invalid, got {other:?}"),
        }
        assert!(matches!(
            parse_args(&argv(&["link", "1", "2", "--as=AttachedTo", "--ord=many"])),
            Command::Invalid { .. }
        ));
    }

    #[test]
    fn unlink_and_links_parse() {
        assert_eq!(
            parse_args(&argv(&[
                "unlink", "1", "2", "--as", "AttachedTo", "--edge-id", "9"
            ])),
            Command::Unlink {
                from: 1,
                to: 2,
                label: "AttachedTo".to_string(),
                edge_id: Some(9),
            }
        );
        assert_eq!(
            parse_args(&argv(&[
                "unlink", "1", "2", "--as=References", "--edge-id=10"
            ])),
            Command::Unlink {
                from: 1,
                to: 2,
                label: "References".to_string(),
                edge_id: Some(10),
            }
        );
        assert_eq!(
            parse_args(&argv(&["unlink", "1", "2", "--as=RelatedTo"])),
            Command::Unlink {
                from: 1,
                to: 2,
                label: "RelatedTo".to_string(),
                edge_id: None,
            }
        );
        assert_eq!(parse_args(&argv(&["links", "7"])), Command::Links { id: 7 });
        assert!(matches!(
            parse_args(&argv(&["links"])),
            Command::Invalid { .. }
        ));
    }

    #[test]
    fn update_parses_all_fields() {
        assert_eq!(
            parse_args(&argv(&[
                "update", "7", "--title", "New title", "--description", "New text", "--domain",
                "code.rust"
            ])),
            Command::Update {
                id: 7,
                title: Some("New title".to_string()),
                description: Some("New text".to_string()),
                domain: Some("code.rust".to_string()),
            }
        );
        assert_eq!(
            parse_args(&argv(&["update", "7"])),
            Command::Update {
                id: 7,
                title: None,
                description: None,
                domain: None,
            }
        );
        assert!(matches!(
            parse_args(&argv(&["update"])),
            Command::Invalid { .. }
        ));
    }

    #[test]
    fn forget_parses_kinds_and_flags() {
        assert_eq!(
            parse_args(&argv(&["forget", "artifact", "7", "--delete-bytes"])),
            Command::Forget {
                kind: ForgetKind::Artifact,
                id: 7,
                hard: false,
                delete_bytes: true,
                force: false,
            }
        );
        assert_eq!(
            parse_args(&argv(&["forget", "engram", "7"])),
            Command::Forget {
                kind: ForgetKind::Engram,
                id: 7,
                hard: false,
                delete_bytes: false,
                force: false,
            }
        );
        assert_eq!(
            parse_args(&argv(&[
                "forget", "document", "7", "--hard", "--force"
            ])),
            Command::Forget {
                kind: ForgetKind::Document,
                id: 7,
                hard: true,
                delete_bytes: false,
                force: true,
            }
        );
        match parse_args(&argv(&["forget", "bogus", "7"])) {
            Command::Invalid { message } => assert!(message.contains("bogus")),
            other => panic!("expected Invalid, got {other:?}"),
        }
    }
}
