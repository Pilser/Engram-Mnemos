/// Default result count for `engram recall` when `--limit` is omitted.
pub(crate) const DEFAULT_RECALL_LIMIT: usize = 5;

/// Which object `engram forget` removes (first positional after the verb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForgetKind {
    Engram,
    Document,
    Artifact,
}

/// Parsed subcommand. [`parse_args`](crate::parse::parse_args) is the only pure, unit-testable piece
/// of the binary; everything else performs I/O.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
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
