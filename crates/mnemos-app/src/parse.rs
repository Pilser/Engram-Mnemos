use crate::command::Command;

mod attach;
mod document;
mod domain;
mod domain_admin;
mod feed;
mod find;
mod graph;
mod ingest;

#[cfg(test)]
mod new_commands_tests;
#[cfg(test)]
mod tests;

use self::attach::parse_attach;
use self::document::parse_document;
use self::domain::{parse_forget, parse_setup, parse_update};
use self::domain_admin::parse_domain_command;
use self::feed::parse_feed;
use self::find::parse_find;
use self::graph::{parse_link, parse_links, parse_unlink};
use self::ingest::{parse_ingest, parse_recall, parse_reward};

/// Parse `argv` (including `argv[0]`, the program name) into a [`Command`].
///
/// Pure: no env reads, no I/O.
#[must_use]
pub(crate) fn parse_args(argv: &[String]) -> Command {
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
        "feed" => parse_feed(&rest),
        "domain" => parse_domain_command(&rest),
        "attach" => parse_attach(&rest),
        "find" => parse_find(&rest),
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
