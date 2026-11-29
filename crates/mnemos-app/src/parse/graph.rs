use mnemos_cli::link_labels;

use crate::command::Command;

/// Validate an `--as <label>` value against the writable edge labels.
fn parse_edge_label(label: &str) -> std::result::Result<&'static str, String> {
    link_labels()
        .iter()
        .copied()
        .find(|valid| *valid == label)
        .ok_or_else(|| {
            format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )
        })
}

/// Parse the tail of `link <from> <to> --as <label> [--caption "..."] [--ord N]`.
pub(crate) fn parse_link(rest: &[&str]) -> Command {
    let mut positional: Vec<&str> = Vec::new();
    let mut label: Option<&str> = None;
    let mut caption = String::new();
    let mut ord = 0_i64;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if word == "--as" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--as needs a label: engram link <from> <to> --as <label>".to_string(),
                };
            };
            label = Some(*value);
        } else if let Some(value) = word.strip_prefix("--as=") {
            label = Some(value);
        } else if word == "--caption" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--caption needs a value: engram link <from> <to> --as <label> [--caption TEXT]".to_string(),
                };
            };
            caption = (*value).to_string();
        } else if let Some(value) = word.strip_prefix("--caption=") {
            caption = value.to_string();
        } else if word == "--ord" {
            i += 1;
            let Some(value) = rest.get(i).and_then(|s| s.parse::<i64>().ok()) else {
                return Command::Invalid {
                    message: "--ord needs a number: engram link <from> <to> --as <label> [--ord N]"
                        .to_string(),
                };
            };
            ord = value;
        } else if let Some(value) = word.strip_prefix("--ord=") {
            let Ok(value) = value.parse::<i64>() else {
                return Command::Invalid {
                    message: "--ord needs a number: engram link <from> <to> --as <label> [--ord N]"
                        .to_string(),
                };
            };
            ord = value;
        } else {
            positional.push(word);
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Command::Invalid {
            message: "link needs <from> <to>: engram link <from> <to> --as <label> [--caption TEXT] [--ord N]".to_string(),
        };
    }
    let Some(from) = positional[0].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("link from id is not a number: {:?}", positional[0]),
        };
    };
    let Some(to) = positional[1].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("link to id is not a number: {:?}", positional[1]),
        };
    };
    let Some(raw_label) = label else {
        return Command::Invalid {
            message: format!(
                "link needs --as <label>; valid labels: {}",
                link_labels().join(", ")
            ),
        };
    };
    let label = match parse_edge_label(raw_label) {
        Ok(label) => label,
        Err(message) => return Command::Invalid { message },
    };
    Command::Link {
        from,
        to,
        label: label.to_string(),
        caption,
        ord,
    }
}

/// Parse the tail of `unlink <from> <to> --as <label> [--edge-id N]`.
pub(crate) fn parse_unlink(rest: &[&str]) -> Command {
    let mut positional: Vec<&str> = Vec::new();
    let mut label: Option<&str> = None;
    let mut edge_id: Option<u64> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if word == "--as" {
            i += 1;
            let Some(value) = rest.get(i) else {
                return Command::Invalid {
                    message: "--as needs a label: engram unlink <from> <to> --as <label>".to_string(),
                };
            };
            label = Some(*value);
        } else if let Some(value) = word.strip_prefix("--as=") {
            label = Some(value);
        } else if word == "--edge-id" {
            i += 1;
            let Some(value) = rest.get(i).and_then(|s| s.parse::<u64>().ok()) else {
                return Command::Invalid {
                    message: "--edge-id needs a number: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
                };
            };
            edge_id = Some(value);
        } else if let Some(value) = word.strip_prefix("--edge-id=") {
            let Ok(value) = value.parse::<u64>() else {
                return Command::Invalid {
                    message: "--edge-id needs a number: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
                };
            };
            edge_id = Some(value);
        } else {
            positional.push(word);
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Command::Invalid {
            message: "unlink needs <from> <to>: engram unlink <from> <to> --as <label> [--edge-id N]".to_string(),
        };
    }
    let Some(from) = positional[0].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("unlink from id is not a number: {:?}", positional[0]),
        };
    };
    let Some(to) = positional[1].parse::<u64>().ok() else {
        return Command::Invalid {
            message: format!("unlink to id is not a number: {:?}", positional[1]),
        };
    };
    let Some(raw_label) = label else {
        return Command::Invalid {
            message: format!(
                "unlink needs --as <label>; valid labels: {}",
                link_labels().join(", ")
            ),
        };
    };
    let label = match parse_edge_label(raw_label) {
        Ok(label) => label,
        Err(message) => return Command::Invalid { message },
    };
    Command::Unlink {
        from,
        to,
        label: label.to_string(),
        edge_id,
    }
}

/// Parse `links <id>`.
pub(crate) fn parse_links(rest: &[&str]) -> Command {
    if rest.len() != 1 {
        return Command::Invalid {
            message: "links needs one id: engram links <id>".to_string(),
        };
    }
    let Ok(id) = rest[0].parse::<u64>() else {
        return Command::Invalid {
            message: format!("links id is not a number: {:?}", rest[0]),
        };
    };
    Command::Links { id }
}
