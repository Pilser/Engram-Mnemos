#![recursion_limit = "256"]
//! `mnemos` binary: env-configured memory CLI plus MCP servers.
//!
//! Wiring only — all behaviour lives in the pipeline crates. The binary:
//! loads [`MnemosConfig::from_env`](mnemos_core::MnemosConfig::from_env),
//! picks chat/embedding providers from `LLM_PROVIDER` / `EMBEDDING_PROVIDER`,
//! builds one [`Storage`](mnemos_storage::Storage) per pipeline plus the
//! [`Cli`](mnemos_cli::Cli) facade, then dispatches `argv` manually (no clap).

mod artifact_source;
mod boot;
mod command;
mod gateway;
mod daemon;
mod dispatch;
mod parse;
mod serve_loop;
mod train;
mod usage;

use crate::command::Command;
use crate::dispatch::dispatch;
use crate::parse::parse_args;
use crate::train::train_reranker;
use crate::usage::{usage, usage_all};

/// Load env files if present: `.env` next to binary and `.env` in current dir. All optional.
fn load_env_files() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = dotenvy::from_filename_override(dir.join(".env"));
        }
    }
    let _ = dotenvy::dotenv();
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
        | Command::Feed { .. }
        | Command::Domain { .. }
        | Command::Attach { .. }
        | Command::Find { .. }
        | Command::Setup | Command::Consolidate | Command::Stats | Command::Status => {
            dispatch(command).await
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
