use crate::command::{Command, DomainCommand, DEFAULT_DOMAIN_REVIEW_LIMIT};

const VALID: &str = "add|list|review|promote|policy|quarantine";

/// `true`/`false` (case-insensitive) plus `1`/`0` for shell convenience.
fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

/// Split `--flag=value` into `("--flag", Some("value"))`; `--flag` into `("--flag", None)`.
fn split_flag(word: &str) -> (&str, Option<&str>) {
    match word.find('=') {
        Some(at) => (&word[..at], Some(&word[at + 1..])),
        None => (word, None),
    }
}

/// Pull a flag's value from `--flag=value` or the following word.
fn flag_value<'a>(rest: &[&'a str], i: &mut usize, attached: Option<&'a str>) -> Option<&'a str> {
    if let Some(value) = attached {
        return Some(value);
    }
    *i += 1;
    rest.get(*i).copied()
}

/// Parse `domain add|list|review|promote|policy|quarantine`.
pub(crate) fn parse_domain_command(rest: &[&str]) -> Command {
    let Some(op) = rest.first() else {
        return Command::Invalid {
            message: format!("domain needs a subcommand: engram domain {VALID}"),
        };
    };
    match *op {
        "add" => parse_add(&rest[1..]),
        "list" => parse_list(&rest[1..]),
        "review" => parse_review(&rest[1..]),
        "promote" => parse_promote(&rest[1..]),
        "policy" => parse_policy(&rest[1..]),
        "quarantine" => parse_quarantine(&rest[1..]),
        other => Command::Invalid {
            message: format!("unknown domain subcommand {other:?}; expected {VALID}"),
        },
    }
}

fn parse_add(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--name --description --parent";
    let mut positional: Vec<&str> = Vec::new();
    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut parent: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if !word.starts_with("--") {
            positional.push(word);
            i += 1;
            continue;
        }
        let (flag, attached) = split_flag(word);
        if !matches!(flag, "--name" | "--description" | "--parent") {
            return Command::Invalid {
                message: format!("unknown domain add option {flag:?}: {VALID_FLAGS}"),
            };
        }
        let Some(value) = flag_value(rest, &mut i, attached) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        match flag {
            "--name" => name = Some(value.to_string()),
            "--description" => description = value.to_string(),
            "--parent" => parent = Some(value.to_string()),
            other => {
                return Command::Invalid {
                    message: format!("unknown domain option {other:?}: {VALID_FLAGS}"),
                };
            }
        }
        i += 1;
    }
    let name = name.or_else(|| positional.first().map(|s| (*s).to_string()));
    let Some(name) = name else {
        return Command::Invalid {
            message: format!("domain add needs <name>: engram domain add <name> {VALID_FLAGS}"),
        };
    };
    Command::Domain(DomainCommand::Add {
        name,
        description,
        parent,
    })
}

fn parse_list(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--quarantined-only";
    let mut quarantined_only = false;
    let mut i = 0;
    while i < rest.len() {
        let (flag, attached) = split_flag(rest[i]);
        if flag != "--quarantined-only" {
            return Command::Invalid {
                message: format!("unknown domain list option {flag:?}: {VALID_FLAGS}"),
            };
        }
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
        quarantined_only = match parse_bool(value) {
            Some(parsed) => parsed,
            None => {
                return Command::Invalid {
                    message: format!("--quarantined-only needs true|false: {value:?}"),
                };
            }
        };
        i += 1;
    }
    Command::Domain(DomainCommand::List { quarantined_only })
}

fn parse_review(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--limit";
    let mut limit = DEFAULT_DOMAIN_REVIEW_LIMIT;
    let mut i = 0;
    while i < rest.len() {
        let (flag, attached) = split_flag(rest[i]);
        if flag != "--limit" {
            return Command::Invalid {
                message: format!("unknown domain review option {flag:?}: {VALID_FLAGS}"),
            };
        }
        let Some(value) = flag_value(rest, &mut i, attached) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        let Ok(parsed) = value.parse::<usize>() else {
            return Command::Invalid {
                message: format!("--limit needs a number: {value:?}"),
            };
        };
        limit = parsed;
        i += 1;
    }
    Command::Domain(DomainCommand::Review { limit })
}

fn parse_promote(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--id --to";
    let mut positional: Vec<&str> = Vec::new();
    let mut engram_id: Option<u64> = None;
    let mut to: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if !word.starts_with("--") {
            positional.push(word);
            i += 1;
            continue;
        }
        let (flag, attached) = split_flag(word);
        if !matches!(flag, "--id" | "--to") {
            return Command::Invalid {
                message: format!("unknown domain promote option {flag:?}: {VALID_FLAGS}"),
            };
        }
        let Some(value) = flag_value(rest, &mut i, attached) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        match flag {
            "--to" => to = Some(value.to_string()),
            "--id" => match value.parse::<u64>() {
                Ok(parsed) => engram_id = Some(parsed),
                Err(_) => {
                    return Command::Invalid {
                        message: format!("--id needs a number: {value:?}"),
                    };
                }
            },
            other => {
                return Command::Invalid {
                    message: format!("unknown domain option {other:?}: {VALID_FLAGS}"),
                };
            }
        }
        i += 1;
    }
    let engram_id = match engram_id {
        Some(id) => id,
        None => match positional.first() {
            Some(value) => match value.parse::<u64>() {
                Ok(parsed) => parsed,
                Err(_) => {
                    return Command::Invalid {
                        message: format!("domain promote id is not a number: {value:?}"),
                    };
                }
            },
            None => {
                return Command::Invalid {
                    message: format!("domain promote needs <id> and --to: engram domain promote <id> --to SLUG ({VALID_FLAGS})"),
                };
            }
        },
    };
    let to = to.or_else(|| positional.get(1).map(|s| (*s).to_string()));
    let Some(to) = to else {
        return Command::Invalid {
            message: format!("domain promote needs --to: engram domain promote <id> --to SLUG ({VALID_FLAGS})"),
        };
    };
    Command::Domain(DomainCommand::Promote { engram_id, to })
}

fn parse_policy(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--domain --tau-route-in --tau-route-out";
    let mut domain: Option<String> = None;
    let mut tau_route_in: Option<f64> = None;
    let mut tau_route_out: Option<f64> = None;
    let mut i = 0;
    while i < rest.len() {
        let (flag, attached) = split_flag(rest[i]);
        if !matches!(flag, "--domain" | "--tau-route-in" | "--tau-route-out") {
            return Command::Invalid {
                message: format!("unknown domain policy option {flag:?}: {VALID_FLAGS}"),
            };
        }
        let Some(value) = flag_value(rest, &mut i, attached) else {
            return Command::Invalid {
                message: format!("{flag} needs a value"),
            };
        };
        match flag {
            "--domain" => domain = Some(value.to_string()),
            "--tau-route-in" | "--tau-route-out" => {
                let Ok(parsed) = value.parse::<f64>() else {
                    return Command::Invalid {
                        message: format!("{flag} needs a number: {value:?}"),
                    };
                };
                if flag == "--tau-route-in" {
                    tau_route_in = Some(parsed);
                } else {
                    tau_route_out = Some(parsed);
                }
            }
            other => {
                return Command::Invalid {
                    message: format!("unknown domain option {other:?}: {VALID_FLAGS}"),
                };
            }
        }
        i += 1;
    }
    let Some(domain) = domain else {
        return Command::Invalid {
            message: format!("domain policy needs --domain: engram domain policy {VALID_FLAGS}"),
        };
    };
    let (Some(tau_route_in), Some(tau_route_out)) = (tau_route_in, tau_route_out) else {
        return Command::Invalid {
            message: format!("domain policy needs --tau-route-in and --tau-route-out: engram domain policy {VALID_FLAGS}"),
        };
    };
    Command::Domain(DomainCommand::Policy {
        domain,
        tau_route_in,
        tau_route_out,
    })
}

fn parse_quarantine(rest: &[&str]) -> Command {
    const VALID_FLAGS: &str = "--name --quarantine";
    let mut positional: Vec<&str> = Vec::new();
    let mut name: Option<String> = None;
    let mut quarantine = true;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i];
        if !word.starts_with("--") {
            positional.push(word);
            i += 1;
            continue;
        }
        let (flag, attached) = split_flag(word);
        if !matches!(flag, "--name" | "--quarantine") {
            return Command::Invalid {
                message: format!("unknown domain quarantine option {flag:?}: {VALID_FLAGS}"),
            };
        }
        if flag == "--name" {
            let Some(value) = flag_value(rest, &mut i, attached) else {
                return Command::Invalid {
                    message: format!("{flag} needs a value"),
                };
            };
            name = Some(value.to_string());
        } else {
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
                Some(parsed) => quarantine = parsed,
                None => {
                    return Command::Invalid {
                        message: format!("--quarantine needs true|false: {value:?}"),
                    };
                }
            }
        }
        i += 1;
    }
    let name = name.or_else(|| positional.first().map(|s| (*s).to_string()));
    let Some(name) = name else {
        return Command::Invalid {
            message: format!("domain quarantine needs <name>: engram domain quarantine <name> ({VALID_FLAGS})"),
        };
    };
    Command::Domain(DomainCommand::Quarantine { name, quarantine })
}
