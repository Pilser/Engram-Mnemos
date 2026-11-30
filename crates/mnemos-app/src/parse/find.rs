use crate::command::{Command, DEFAULT_FIND_LIMIT};

const VALID: &str = "--sha --limit --domain --kind --tag --cross-domain --embedding";

/// `true`/`false` (case-insensitive) plus `1`/`0` for shell convenience.
fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

/// Parse `find STR [--sha STR] [--limit N] [--domain SLUG]... [--kind STR]
/// [--tag STR]... [--cross-domain] [--embedding CSV]`.
///
/// `--embedding` is a caller-supplied CSV of floats; when absent the query is
/// text-only. This parser never embeds locally.
pub(crate) fn parse_find(rest: &[&str]) -> Command {
    let mut query_words: Vec<&str> = Vec::new();
    let mut sha: Option<String> = None;
    let mut limit = DEFAULT_FIND_LIMIT;
    let mut domains: Vec<String> = Vec::new();
    let mut kind: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut cross_domain = false;
    let mut embedding: Option<Vec<f32>> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        // Bare words join into the text query.
        if !word.starts_with("--") {
            query_words.push(word);
            i += 1;
            continue;
        }
        // Both `--flag value` and `--flag=value` are accepted.
        let inline = word.find('=').map(|at| (&word[..at], &word[at + 1..]));
        let (flag, attached): (&str, Option<&str>) = match inline {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        if !matches!(
            flag,
            "--sha"
                | "--limit"
                | "--domain"
                | "--kind"
                | "--tag"
                | "--cross-domain"
                | "--embedding"
        ) {
            return Command::Invalid {
                message: format!("unknown find option {flag:?}: {VALID}"),
            };
        }
        // `--cross-domain` is a switch: bare means true, `--flag=BOOL` or a
        // following boolean word overrides. A non-boolean word stays query text.
        if flag == "--cross-domain" {
            let value = match attached {
                Some(value) => value,
                None => match rest.get(i + 1).and_then(|next| parse_bool(next).map(|_| *next)) {
                    Some(value) => {
                        i += 1;
                        value
                    }
                    None => "true",
                },
            };
            match parse_bool(value) {
                Some(parsed) => cross_domain = parsed,
                None => {
                    return Command::Invalid {
                        message: format!("--cross-domain needs true|false: {value:?}"),
                    };
                }
            }
            i += 1;
            continue;
        }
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
            "--sha" => sha = Some(value.to_string()),
            "--domain" => domains.push(value.to_string()),
            "--kind" => kind = Some(value.to_string()),
            "--tag" => tags.push(value.to_string()),
            "--limit" => {
                let Ok(parsed) = value.parse::<usize>() else {
                    return Command::Invalid {
                        message: format!("--limit needs a number: {value:?}"),
                    };
                };
                limit = parsed;
            }
            "--embedding" => {
                let mut values = Vec::new();
                for piece in value.split(',') {
                    let Ok(parsed) = piece.trim().parse::<f32>() else {
                        return Command::Invalid {
                            message: format!("--embedding needs comma-separated floats: {value:?}"),
                        };
                    };
                    values.push(parsed);
                }
                if values.is_empty() {
                    return Command::Invalid {
                        message: format!("--embedding needs comma-separated floats: {value:?}"),
                    };
                }
                embedding = Some(values);
            }
            other => {
                return Command::Invalid {
                    message: format!("unknown find option {other:?}: {VALID}"),
                };
            }
        }
        i += 1;
    }
    let query = if query_words.is_empty() {
        None
    } else {
        Some(query_words.join(" "))
    };
    if query.is_none() && sha.is_none() {
        return Command::Invalid {
            message: "find needs a query or --sha: engram find STR [--sha STR] [--limit N]".to_string(),
        };
    }
    Command::Find {
        query,
        sha,
        limit,
        domains,
        kind,
        tags,
        cross_domain,
        embedding,
    }
}
