use crate::command::Command;

/// Parse `document create|info|forget`.
pub(crate) fn parse_document(rest: &[&str]) -> Command {
    let Some(action) = rest.first() else {
        return Command::Invalid {
            message: "document needs a subcommand: engram document create|info|forget".to_string(),
        };
    };
    match *action {
        "create" => {
            let mut title: Option<String> = None;
            let mut description = String::new();
            let mut domain = "shared".to_string();
            let mut source_artifact: Option<u64> = None;
            let mut i = 1;
            while i < rest.len() {
                let word = rest[i];
                // Both `--flag value` and `--flag=value` are accepted.
                let inline = word.find('=').map(|at| (&word[..at], &word[at + 1..]));
                let (flag, attached): (&str, Option<&str>) = match inline {
                    Some((name, value)) => (name, Some(value)),
                    None => (word, None),
                };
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
                    "--title" => title = Some(value.to_string()),
                    "--description" => description = value.to_string(),
                    "--domain" => domain = value.to_string(),
                    "--source-artifact" => {
                        let Ok(id) = value.parse::<u64>() else {
                            return Command::Invalid {
                                message: format!("--source-artifact needs a number: {value:?}"),
                            };
                        };
                        source_artifact = Some(id);
                    }
                    other => {
                        return Command::Invalid {
                            message: format!("unknown document create option {other:?}: --title --description --domain --source-artifact"),
                        };
                    }
                }
                i += 1;
            }
            let Some(title) = title else {
                return Command::Invalid {
                    message: "document create needs --title: engram document create --title \"...\" [--description TEXT] [--domain d] [--source-artifact id]".to_string(),
                };
            };
            Command::DocumentCreate {
                title,
                description,
                domain,
                source_artifact,
            }
        }
        "info" => {
            if rest.len() != 2 {
                return Command::Invalid {
                    message: "document info needs one id: engram document info <id>".to_string(),
                };
            }
            let Ok(id) = rest[1].parse::<u64>() else {
                return Command::Invalid {
                    message: format!("document info id is not a number: {:?}", rest[1]),
                };
            };
            Command::DocumentInfo { id }
        }
        "forget" => {
            let Some(id) = rest.get(1).and_then(|s| s.parse::<u64>().ok()) else {
                return Command::Invalid {
                    message: "document forget needs an id: engram document forget <id> [--hard]"
                        .to_string(),
                };
            };
            let mut hard = false;
            for word in &rest[2..] {
                match *word {
                    "--hard" => hard = true,
                    other => {
                        return Command::Invalid {
                            message: format!("unknown document forget option {other:?}: [--hard]"),
                        };
                    }
                }
            }
            Command::DocumentForget { id, hard }
        }
        other => Command::Invalid {
            message: format!("unknown document subcommand {other:?}; expected create|info|forget"),
        },
    }
}
