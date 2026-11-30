use crate::command::{Command, DEFAULT_FEED_LIMIT};

const VALID: &str = "--from --limit";

/// Parse `feed <document_id> [--from N] [--limit N]`.
pub(crate) fn parse_feed(rest: &[&str]) -> Command {
    let Some(document_id) = rest.first().and_then(|s| s.parse::<u64>().ok()) else {
        return Command::Invalid {
            message: "feed needs a document id: engram feed <document_id> [--from N] [--limit N]"
                .to_string(),
        };
    };
    let mut from = 0_usize;
    let mut limit = DEFAULT_FEED_LIMIT;
    let mut i = 1;
    while i < rest.len() {
        let word = rest[i];
        // Both `--flag value` and `--flag=value` are accepted.
        let inline = word.find('=').map(|at| (&word[..at], &word[at + 1..]));
        let (flag, attached): (&str, Option<&str>) = match inline {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        if flag != "--from" && flag != "--limit" {
            return Command::Invalid {
                message: format!("unknown feed option {flag:?}: {VALID}"),
            };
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
        let Ok(number) = value.parse::<usize>() else {
            return Command::Invalid {
                message: format!("{flag} needs a number: {value:?}"),
            };
        };
        if flag == "--from" {
            from = number;
        } else {
            limit = number;
        }
        i += 1;
    }
    Command::Feed {
        document_id,
        from,
        limit,
    }
}
