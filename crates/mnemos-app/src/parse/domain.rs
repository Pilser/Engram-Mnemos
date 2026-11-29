use crate::command::{Command, ForgetKind};

/// Parse the tail of `update <id> [--title STR] [--description TEXT] [--domain SLUG]`.
pub(crate) fn parse_update(rest: &[&str]) -> Command {
    let Some(id) = rest.first().and_then(|s| s.parse::<u64>().ok()) else {
        return Command::Invalid {
            message: "update needs an id: engram update <id> [--title STR] [--description TEXT] [--domain SLUG]".to_string(),
        };
    };
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut i = 1;
    while i < rest.len() {
        let word = rest[i];
        let (slot, flag) = if word == "--title" {
            (&mut title, "--title")
        } else if word == "--description" {
            (&mut description, "--description")
        } else if word == "--domain" {
            (&mut domain, "--domain")
        } else {
            return Command::Invalid {
                message: format!("unknown update option {word:?}: engram update <id> [--title STR] [--description TEXT] [--domain SLUG]"),
            };
        };
        i += 1;
        let Some(value) = rest.get(i) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        *slot = Some((*value).to_string());
        i += 1;
    }
    Command::Update {
        id,
        title,
        description,
        domain,
    }
}

/// Parse the tail of `forget engram|document|artifact <id> [flags]`.
pub(crate) fn parse_forget(rest: &[&str]) -> Command {
    let Some(kind_word) = rest.first() else {
        return Command::Invalid {
            message: "forget needs a kind: engram forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]".to_string(),
        };
    };
    let kind = match *kind_word {
        "engram" => ForgetKind::Engram,
        "document" => ForgetKind::Document,
        "artifact" => ForgetKind::Artifact,
        other => {
            return Command::Invalid {
                message: format!("unknown forget kind {other:?}; expected engram|document|artifact"),
            };
        }
    };
    let Some(id) = rest.get(1).and_then(|s| s.parse::<u64>().ok()) else {
        return Command::Invalid {
            message: format!("forget needs an id after {kind_word:?}"),
        };
    };
    let mut hard = false;
    let mut delete_bytes = false;
    let mut force = false;
    for word in &rest[2..] {
        match *word {
            "--hard" => hard = true,
            "--delete-bytes" => delete_bytes = true,
            "--force" => force = true,
            other => {
                return Command::Invalid {
                    message: format!("unknown forget option {other:?}: [--hard] [--delete-bytes] [--force]"),
                };
            }
        }
    }
    Command::Forget {
        kind,
        id,
        hard,
        delete_bytes,
        force,
    }
}

/// Parse `setup` (no args — dimension comes from env `EMBEDDING_DIM`).
pub(crate) fn parse_setup(rest: &[&str]) -> Command {
    if rest.is_empty() {
        return Command::Setup;
    }
    Command::Invalid {
        message: "setup takes no args (dimension comes from env EMBEDDING_DIM): engram setup".to_string(),
    }
}
