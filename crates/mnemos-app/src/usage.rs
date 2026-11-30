/// Agent-focused usage: memory, document, artifact and domain commands
/// (for `help`/`--help`/`-h` and invalid).
pub(crate) fn usage() -> &'static str {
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
      \x20 feed <document_id> [--from N] [--limit N]  print ordered document chunks (default from=0 limit=20)\n\
      \x20 domain add|list|review|promote|policy|quarantine  manage domains, routing policy and quarantine\n\
      \x20 attach PATH --describe TEXT [--title STR] [--domain SLUG] [--kind STR] [--tag STR REPEATABLE] [--attach-engram N REPEATABLE] [--supersedes N]  register an artifact\n\
      \x20 find STR [--sha STR] [--limit N] [--domain SLUG REPEATABLE] [--kind STR] [--tag STR REPEATABLE] [--cross-domain] [--embedding CSV]  find artifacts (text-only unless --embedding is supplied)\n\
      \x20 stats                               print memory stats as JSON\n\
      \x20 status                              check embedding + LLM reachability, memory stats, and learning state (model seed|local, feedback reward_events, alpha, shadow|active)"
}

/// Operator usage: all commands (for `--help-all` / `help-all`).
pub(crate) fn usage_all() -> &'static str {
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
      \x20 feed <document_id> [--from N] [--limit N]  print ordered document chunks (default from=0 limit=20)\n\
      \x20 domain add|list|review|promote|policy|quarantine  add/list domains, review quarantined engrams, promote, set routing policy or quarantine\n\
      \x20 attach PATH --describe TEXT [--title STR] [--domain SLUG] [--kind STR] [--tag STR REPEATABLE] [--attach-engram N REPEATABLE] [--supersedes N]  register an artifact\n\
      \x20 find STR [--sha STR] [--limit N] [--domain SLUG REPEATABLE] [--kind STR] [--tag STR REPEATABLE] [--cross-domain] [--embedding CSV]  find artifacts (text-only unless --embedding is supplied; never embeds locally)\n\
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
      \x20 EMBEDDING_PROVIDER=openai|local      (default openai)\n\
      \x20 MNEMOS_UNIX_SOCKET=PATH             adds a unix listener; TCP stays on unless MNEMOS_TCP_ENABLED=0\n\
      \x20 MNEMOS_TCP_ENABLED=1|0              0 with MNEMOS_UNIX_SOCKET set = socket-only; both off refuses to start\n\
      \x20 MNEMOS_SOCKET=PATH                   client socket for CLI/bridge; overrides MNEMOS_MCP_HOST and MNEMOS_MCP_PORT"
}
