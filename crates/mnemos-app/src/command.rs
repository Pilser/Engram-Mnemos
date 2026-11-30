/// Default result count for `engram recall` when `--limit` is omitted.
pub(crate) const DEFAULT_RECALL_LIMIT: usize = 5;

/// Default result count for `engram feed` when `--limit` is omitted.
pub(crate) const DEFAULT_FEED_LIMIT: usize = 20;

/// Default result count for `engram find` when `--limit` is omitted.
pub(crate) const DEFAULT_FIND_LIMIT: usize = 5;

/// Default batch for `engram domain review` when `--limit` is omitted.
pub(crate) const DEFAULT_DOMAIN_REVIEW_LIMIT: usize = 20;

/// One `engram domain <subcommand>` operation.
#[derive(Debug, PartialEq)]
pub(crate) enum DomainCommand {
    /// `domain add <name> [--description TEXT] [--parent SLUG]`.
    Add {
        name: String,
        description: String,
        parent: Option<String>,
    },
    /// `domain list [--quarantined-only]`.
    List {
        quarantined_only: bool,
    },
    /// `domain review [--limit N]` — quarantined engrams awaiting review.
    Review {
        limit: usize,
    },
    /// `domain promote <id> --to SLUG`.
    Promote {
        engram_id: u64,
        to: String,
    },
    /// `domain policy --domain SLUG --tau-route-in F --tau-route-out F`.
    Policy {
        domain: String,
        tau_route_in: f64,
        tau_route_out: f64,
    },
    /// `domain quarantine <name> [--quarantine BOOL]` (default `true`).
    Quarantine {
        name: String,
        quarantine: bool,
    },
}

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
    /// `feed <document_id> [--from N] [--limit N]` — ordered document chunks.
    Feed {
        document_id: u64,
        from: usize,
        limit: usize,
    },
    /// `domain add|list|review|promote|policy|quarantine` — domain administration.
    Domain(DomainCommand),
    /// `attach <path> --describe TEXT [--title STR] [--domain SLUG] [--kind STR]
    /// [--tag STR]... [--attach-engram N]... [--supersedes N]` — register an artifact.
    Attach {
        path: String,
        description: String,
        title: Option<String>,
        domain: Option<String>,
        kind: Option<String>,
        tags: Vec<String>,
        attach_engram: Vec<u64>,
        supersedes: Option<u64>,
        caption: Option<String>,
    },
    /// `find STR [--sha STR] [--limit N] [--domain SLUG]... [--kind STR]
    /// [--tag STR]... [--cross-domain] [--embedding CSV]` — artifact discovery.
    /// `embedding` is caller-supplied; `None` means text-only, never local embedding.
    Find {
        query: Option<String>,
        sha: Option<String>,
        limit: usize,
        domains: Vec<String>,
        kind: Option<String>,
        tags: Vec<String>,
        cross_domain: bool,
        embedding: Option<Vec<f32>>,
    },
    /// Anything unparseable; `message` is shown alongside the usage text.
    Invalid {
        message: String,
    },
}
