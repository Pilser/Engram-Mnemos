use mnemos_core::MnemosConfig;
use mnemos_storage::Storage;

use crate::boot::{build_cli, ensure_data_root, serve_forever};
use crate::command::Command;
use crate::daemon::{daemon_base_url, try_daemon};
use crate::usage::usage;

mod document;
mod graph;
mod memory;
mod status;

/// Print one compact JSON result for the graph-mutation commands.
pub(crate) fn print_json<T: serde::Serialize>(value: &T) -> i32 {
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

/// Build config + pipelines, then run one non-help [`Command`].
pub(crate) async fn dispatch(command: Command) -> i32 {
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
            | Command::Feed { .. }
            | Command::Domain { .. }
            | Command::Attach { .. }
            | Command::Find { .. }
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
            memory::dispatch_ingest(&cli, &text, prev_id, seq_pos, document, at, &attach).await
        }
        Command::DocumentCreate { title, description, domain, source_artifact } => {
            document::dispatch_document_create(&cli, &title, &description, &domain, source_artifact)
                .await
        }
        Command::DocumentInfo { id } => document::dispatch_document_info(&cli, id).await,
        Command::DocumentForget { id, hard } => {
            document::dispatch_document_forget(&cli, id, hard).await
        }
        Command::Recall { query, limit, follow_seq, depth, dir } => {
            memory::dispatch_recall(&cli, &query, limit, follow_seq, depth, &dir).await
        }
        Command::Reward {
            score,
            attributions,
            recall_id,
        } => memory::dispatch_reward(&cli, score, &attributions, recall_id).await,
        Command::Consolidate => memory::dispatch_consolidate(&cli).await,
        Command::Setup => memory::dispatch_setup(&cli, config.llm.embedding_dim).await,
        Command::Stats => memory::dispatch_stats(&cli).await,
        Command::Link {
            from,
            to,
            label,
            caption,
            ord,
        } => graph::dispatch_link(&cli, from, to, &label, &caption, ord).await,
        Command::Unlink {
            from,
            to,
            label,
            edge_id,
        } => graph::dispatch_unlink(&cli, from, to, &label, edge_id).await,
        Command::Links { id } => graph::dispatch_links(&cli, id).await,
        Command::Update {
            id,
            title,
            description,
            domain,
        } => graph::dispatch_update(&cli, id, title, description, domain).await,
        Command::Forget {
            kind,
            id,
            hard,
            delete_bytes,
            force,
        } => graph::dispatch_forget(&cli, kind, id, hard, delete_bytes, force).await,
        Command::Status => status::dispatch_status(&cli, &config).await,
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
        // These four are daemon-only: they were forwarded above (or failed
        // fast with the "daemon is not running" error), so they never reach a
        // locally opened storage handle.
        Command::Feed { .. }
        | Command::Domain { .. }
        | Command::Attach { .. }
        | Command::Find { .. }
        | Command::Help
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
