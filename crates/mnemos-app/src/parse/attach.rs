use crate::command::Command;

const VALID: &str = "--describe --path --title --domain --kind --tag --attach-engram --supersedes --caption";

/// Parse `attach <path> --describe TEXT [--title STR] [--domain SLUG] [--kind STR]
/// [--tag STR]... [--attach-engram N]... [--supersedes N]`.
pub(crate) fn parse_attach(rest: &[&str]) -> Command {
    let mut path: Option<String> = None;
    let mut description: Option<String> = None;
    let mut title: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut caption: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut attach_engram: Vec<u64> = Vec::new();
    let mut supersedes: Option<u64> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        // The first bare word is the artifact path.
        if !word.starts_with("--") {
            if path.is_none() {
                path = Some(word.to_string());
                i += 1;
                continue;
            }
            return Command::Invalid {
                message: format!("attach takes one path; unexpected argument {word:?}"),
            };
        }
        // Both `--flag value` and `--flag=value` are accepted.
        let inline = word.find('=').map(|at| (&word[..at], &word[at + 1..]));
        let (flag, attached): (&str, Option<&str>) = match inline {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        if !matches!(
            flag,
            "--describe"
                | "--path"
                | "--title"
                | "--domain"
                | "--kind"
                | "--tag"
                | "--attach-engram"
                | "--supersedes"
                | "--caption"
        ) {
            return Command::Invalid {
                message: format!("unknown attach option {flag:?}: {VALID}"),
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
        match flag {
            "--describe" => description = Some(value.to_string()),
            "--path" => path = Some(value.to_string()),
            "--title" => title = Some(value.to_string()),
            "--domain" => domain = Some(value.to_string()),
            "--kind" => kind = Some(value.to_string()),
            "--caption" => caption = Some(value.to_string()),
            "--tag" => tags.push(value.to_string()),
            "--attach-engram" | "--supersedes" => {
                let Ok(id) = value.parse::<u64>() else {
                    return Command::Invalid {
                        message: format!("{flag} needs a number: {value:?}"),
                    };
                };
                if flag == "--supersedes" {
                    supersedes = Some(id);
                } else {
                    attach_engram.push(id);
                }
            }
            other => {
                return Command::Invalid {
                    message: format!("unknown attach option {other:?}: {VALID}"),
                };
            }
        }
        i += 1;
    }
    let Some(path) = path else {
        return Command::Invalid {
            message: "attach needs a path: engram attach <path> --describe TEXT".to_string(),
        };
    };
    let Some(description) = description else {
        return Command::Invalid {
            message: "attach needs --describe: engram attach <path> --describe TEXT".to_string(),
        };
    };
    Command::Attach {
        path,
        description,
        title,
        domain,
        kind,
        tags,
        attach_engram,
        supersedes,
        caption,
    }
}
