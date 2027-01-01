use crate::command::{Command, DEFAULT_RECALL_LIMIT};

/// Parse one `--attach` value: `<artifact_id>[:caption]`.
///
/// Splits on the FIRST `:` so a caption may contain colons (`12:a:b` is id
/// `12` with caption `a:b`).
pub(crate) fn parse_attach(value: &str) -> std::result::Result<(u64, String), String> {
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
pub(crate) fn parse_ingest(rest: &[&str]) -> Command {
    let mut prev_id: Option<u64> = None;
    let mut seq_pos: Option<i64> = None;
    let mut document: Option<u64> = None;
    let mut at: Option<i64> = None;
    let mut attach: Vec<(u64, String)> = Vec::new();
    let mut domain: Option<String> = None;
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
        } else if w == "--domain" {
            i += 1;
            let Some(v) = rest.get(i).filter(|s| !s.trim().is_empty()) else {
                return Command::Invalid {
                    message: "--domain needs a slug: engram ingest <text...> [--domain <slug>]".to_string(),
                };
            };
            domain = Some((*v).to_string());
        } else if let Some(v) = w.strip_prefix("--domain=") {
            if v.trim().is_empty() {
                return Command::Invalid {
                    message: "--domain needs a slug: engram ingest <text...> [--domain <slug>]".to_string(),
                };
            }
            domain = Some(v.to_string());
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
    if document.is_some() && domain.is_some() {
        return Command::Invalid {
            message: "--domain cannot be combined with --document: a chunk inherits its document's domain".to_string(),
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
        domain,
    }
}

/// Parse the tail of `recall <query...> [--limit N] [--follow-seq <id> --depth N --dir up|down|both]`.
pub(crate) fn parse_recall(rest: &[&str]) -> Command {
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
pub(crate) fn parse_reward(rest: &[&str]) -> Command {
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
