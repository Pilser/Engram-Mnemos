use mnemos_cli::Cli;

pub(crate) async fn dispatch_ingest(
    cli: &Cli,
    text: &str,
    prev_id: Option<u64>,
    seq_pos: Option<i64>,
    document: Option<u64>,
    at: Option<i64>,
    attach: &[(u64, String)],
    domain: Option<&str>,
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
                Some(pid) => {
                    cli.ingest_sequential_with_domain(text, Some(pid), seq_pos, domain)
                        .await
                }
                None => cli.ingest_with_domain(text, domain).await,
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


