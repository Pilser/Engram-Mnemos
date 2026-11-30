#![recursion_limit = "256"]
//! mnemos-mcp-tools: MCP server tools over [`Cli`].
//!
//! One MCP tool per [`Cli`] function, served over stdio or HTTP (`/mcp/tools`):
//!
//! | Tool | Params | Returns (JSON string) |
//! |------|--------|---------------------|
//! | `engram_ingest` | `{ text, prev_id?, seq_pos? }` | `{ "engram_id": … }` |
//! | `engram_recall` | `{ query, limit?, follow_seq?, seq_depth?, seq_dir? }` (default `limit` = 10) | `{ "results": […] }` or `{ "sequential_chain": […] }` |
//! | `engram_reward` | `{ attributions: number[], score }` | `{ "ok": true }` |
//! | `engram_consolidate` | `{}` | `{ "report": {…} }` |
//! | `engram_stats` | `{}` | `{ "stats": {…} }` |
//! | `engram_status` | `{}` | `{ "stats": {…}, "embedding": {…}, "llm": {…} }` |
//! | `engram_attach` | `{ description, path?, bytes?, link_url?, link_path?, title?, domain?, kind?, tags?, attach_engram?, supersedes?, caption? }` | `{ "artifact_id": …, "deduped": … }` |
//! | `engram_find` | `{ query?, sha256?, limit?, domain?, kind?, tag?, cross_domain?, embedding? }` | `{ "results": […] }` |
//! | `help` | `{ tool? }` | per-tool usage or tool list |
//!
//! Two-layer help:
//! - **Layer 1** — each tool's `description` (brief, always visible).
//! - **Layer 2** — the `help` tool returns full usage (params, types, example
//!   JSON) for any tool, or lists all tools when called without `tool`.
//!
//! Every tool returns its payload as a JSON-encoded string; failures are
//! reported as [`rmcp::ErrorData`] (internal error) carrying the source
//! message. Use [`run`] to serve the tools over stdio.

mod params;
mod tools;

pub use params::{
    AttachParams, FindParams, HelpParams, IngestParams, RecallParams, RewardParams,
    DEFAULT_RECALL_LIMIT,
};

use std::sync::Arc;

use mnemos_cli::Cli;
use rmcp::{
    handler::server::router::tool::ToolRouter,
    model::{Implementation, ServerCapabilities, ServerInfo},
    tool_handler, ServerHandler,
};

/// MCP tool server: one tool per [`Cli`] function, plus a `help` tool.
#[derive(Clone)]
pub struct MnemosMcpTools {
    cli: Arc<Cli>,
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for MnemosMcpTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MnemosMcpTools").finish_non_exhaustive()
    }
}

impl MnemosMcpTools {
    /// Wrap a shared [`Cli`] handle as an MCP tool server.
    #[must_use]
    pub fn new(cli: Arc<Cli>) -> Self {
        Self {
            cli,
            tool_router: tools::build_tool_router(),
        }
    }

    /// Borrow the underlying [`Cli`] handle.
    #[must_use]
    pub fn cli(&self) -> &Arc<Cli> {
        &self.cli
    }
}

/// One-line summary of every tool (layer-1 help extended).
fn tool_list() -> String {
    "mnemos memory tools (call help with tool=\"<name>\" for full usage):\n\
      - engram_ingest: Ingest a text episode into memory.\n\
      - engram_recall: Recall engrams resonating with a query.\n\
      - engram_reward: Apply a scalar reward signal with per-engram attributions.\n\
      - engram_consolidate: Run one memory consolidation (sleep) cycle.\n\
      - engram_stats: Fetch aggregate memory stats (engrams, concepts, identities).\n\
      - engram_status: Check embedding and LLM reachability plus stats.\n\
      - engram_attach: Attach a file, byte array, URL, or path as a content-addressed artifact.\n\
      - engram_find: Find artifacts by sha or text, with an optional caller-supplied embedding.\n\
      - help: Get usage help (this list, or per-tool detail).".to_string()
}

/// Full usage for `engram_ingest`.
fn help_ingest() -> String {
    "engram_ingest: Ingest a text episode into memory.\n\
      Params:\n\
        text (string, required): Raw episode text to ingest.\n\
        prev_id (integer, optional): Previous engram id for sequential chain (TemporalSequence).\n\
        seq_pos (integer, optional): Position number for sequential edge (fan-out at same level).\n\
      Example: {\"text\": \"the sky is blue\"}\n\
      Sequential example: {\"text\": \"ch2\", \"prev_id\": 123, \"seq_pos\": 1}\n\
      Returns: {\"engram_id\": 42}".to_string()
}

/// Full usage for `engram_recall`.
fn help_recall() -> String {
    "engram_recall: Recall engrams resonating with a query.\n\
      Params:\n\
        query (string, required): Natural-language query to resonate against.\n\
        limit (integer, optional, default 10): Max results to return.\n\
        follow_seq (integer, optional): Follow sequential chain from this engram id (TemporalSequence).\n\
        seq_depth (integer, optional, default 10): Depth for follow-seq walk.\n\
        seq_dir (string, optional, default down): Direction for follow-seq walk: up|down|both.\n\
      Example: {\"query\": \"blue sky\", \"limit\": 5}\n\
      Sequential walk: {\"follow_seq\": 123, \"seq_depth\": 5, \"seq_dir\": \"down\", \"query\": \"\"}\n\
      Returns: {\"results\": [...]} or {\"sequential_chain\": [...]}".to_string()
}

/// Full usage for `engram_reward`.
fn help_reward() -> String {
    "engram_reward: Apply a scalar reward signal with per-engram attributions.\n\
      Params:\n\
        attributions (array of numbers, optional, default []): Per-engram attribution weights.\n\
        score (number, required): Scalar reward signal.\n\
        recall_id (integer, optional): Ledger recall id from a prior engram_recall (parallel-safe reward).\n\
      Example: {\"attributions\": [0.5, 0.5], \"score\": 1.0}\n\
      Example (ledger): {\"recall_id\": 42, \"score\": 1.0}\n\
      Returns: {\"ok\": true}".to_string()
}

/// Full usage for `engram_consolidate`.
fn help_consolidate() -> String {
    "engram_consolidate: Run one memory consolidation (sleep) cycle.\n\
     Params: none.\n\
     Example: {}\n\
     Returns: {\"report\": {\"pruned\": 0, \"compressed\": 0, \"promoted\": 0, \"contradictions_linked\": 0}}".to_string()
}

/// Full usage for `engram_stats`.
fn help_stats() -> String {
    "engram_stats: Fetch aggregate memory stats (engrams, concepts, identities).\n\
      Params: none.\n\
      Example: {}\n\
      Returns: {\"stats\": {\"total_engrams\": 0, \"contradictions\": 0, \"concepts\": 0, \"identities\": 0}}".to_string()
}

/// Full usage for `engram_status`.
fn help_status() -> String {
    "engram_status: Check embedding and LLM reachability plus stats.\n\
      Params: none.\n\
      Example: {}\n\
      Returns: {\"stats\": {\"total_engrams\": 0, \"contradictions\": 0, \"concepts\": 0, \"identities\": 0}, \"embedding\": {\"ok\": true}, \"llm\": {\"ok\": true}}".to_string()
}

/// Full usage for `engram_attach`.
fn help_attach() -> String {
    "engram_attach: Attach a file, byte array, URL, or external path.\n\
      Params:\n\
        description (string, required): Why this artifact was attached.\n\
        path (string, optional): Local file to stage into the CAS.\n\
        bytes (array of integers, optional): Raw bytes, alternative to path.\n\
        link_url (string, optional): Remote URL kept as a link-only artifact.\n\
        link_path (string, optional): Canonical local path (needs opt-in config).\n\
        title, domain, kind, caption (string, optional): Metadata.\n\
        tags (array of strings, optional): Discovery tags.\n\
        attach_engram (array of integers, optional): Engram ids to link to.\n\
        supersedes (integer, optional): Artifact id this one replaces.\n\
      Example: {\"description\": \"Design doc\", \"path\": \"/tmp/spec.pdf\"}\n\
      Returns: {\"artifact_id\": 42, \"deduped\": false}".to_string()
}

/// Full usage for `engram_find`.
fn help_find() -> String {
    "engram_find: Find artifacts by sha or by text plus an optional caller embedding.\n\
      Params:\n\
        query (string, optional): Text to search for; omit when sha256 is given.\n\
        sha256 (string, optional): Exact digest lookup; short-circuits filters.\n\
        limit (integer, optional, default 5): Max results.\n\
        domain (array of strings, optional): Allowed domains.\n\
        kind (string, optional): Filter by artifact kind.\n\
        tag (array of strings, optional): All tags must match.\n\
        cross_domain (bool, optional, default false): Search every domain.\n\
        embedding (array of numbers, optional): Query vector supplied by caller; never embedded here.\n\
      Example: {\"query\": \"design spec\", \"limit\": 5}\n\
      Returns: {\"results\": [{\"artifact_id\": 42, \"title\": \"spec\", \"url\": \"/artifact/42\"}]}".to_string()
}

/// Full usage for `help` itself.
fn help_help() -> String {
    "help: Get usage help for mnemos memory tools.\n\
     Params:\n\
       tool (string, optional): Tool name to get detailed usage for. Omit for a full tool list.\n\
     Example: {\"tool\": \"engram_recall\"}\n\
     Returns: full usage text (params, types, example JSON) for the named tool.".to_string()
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for MnemosMcpTools {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "mnemos-mcp-tools",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Mnemos memory tools: ingest episodes, recall by resonance, reward, consolidate, stats. \
                 Call the `help` tool (tool=\"<name>\") for full usage including params and example JSON.",
            )
    }
}

/// Serve the MCP tools over stdio until the client disconnects.
///
/// # Errors
///
/// Returns [`rmcp::RmcpError`] if the stdio transport handshake fails or the
/// serving task terminates with a join error.
pub async fn run(cli: Arc<Cli>) -> Result<(), rmcp::RmcpError> {
    use rmcp::ServiceExt as _;
    let service = MnemosMcpTools::new(cli)
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_list_mentions_all_tools() {
        let list = tool_list();
        for name in [
            "engram_ingest",
            "engram_recall",
            "engram_reward",
            "engram_consolidate",
            "engram_stats",
            "engram_status",
            "engram_attach",
            "engram_find",
            "help",
        ] {
            assert!(list.contains(name), "tool list should mention {name}");
        }
    }

    #[test]
    fn per_tool_help_includes_params_and_example() {
        for (name, help_text) in [
            ("engram_ingest", help_ingest()),
            ("engram_recall", help_recall()),
            ("engram_reward", help_reward()),
            ("engram_consolidate", help_consolidate()),
            ("engram_stats", help_stats()),
            ("engram_status", help_status()),
            ("engram_attach", help_attach()),
            ("engram_find", help_find()),
            ("help", help_help()),
        ] {
            assert!(
                help_text.contains("Params") || help_text.contains("Params: none"),
                "{name} help should mention Params"
            );
            assert!(
                help_text.contains("Example"),
                "{name} help should mention Example"
            );
        }
    }

    /// Manual-only: serving blocks on stdio and needs a live `Cli` backend,
    /// so it stays `#[ignore]`d and never runs under plain `cargo test`.
    #[tokio::test]
    #[ignore = "manual: blocks serving stdio; requires a live Cli backend"]
    async fn run_serves_tools_over_stdio() {
        // Intentionally empty: documents the `run` entrypoint without
        // requiring a live storage backend in unit tests.
    }
}
