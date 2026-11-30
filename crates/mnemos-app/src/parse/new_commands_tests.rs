use super::parse_args;
use crate::command::{
    Command, DomainCommand, DEFAULT_DOMAIN_REVIEW_LIMIT, DEFAULT_FIND_LIMIT, DEFAULT_FEED_LIMIT,
};

fn argv(words: &[&str]) -> Vec<String> {
    std::iter::once("engram")
        .chain(words.iter().copied())
        .map(str::to_string)
        .collect()
}

fn invalid_message(words: &[&str]) -> String {
    match parse_args(&argv(words)) {
        Command::Invalid { message } => message,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn feed_accepts_both_flag_forms() {
    let separated = parse_args(&argv(&["feed", "7", "--from", "3", "--limit", "9"]));
    assert_eq!(
        separated,
        Command::Feed {
            document_id: 7,
            from: 3,
            limit: 9,
        }
    );
    let inline = parse_args(&argv(&["feed", "7", "--from=4", "--limit=11"]));
    assert_eq!(
        inline,
        Command::Feed {
            document_id: 7,
            from: 4,
            limit: 11,
        }
    );
}

#[test]
fn feed_defaults_to_zero_and_sane_limit() {
    assert_eq!(
        parse_args(&argv(&["feed", "42"])),
        Command::Feed {
            document_id: 42,
            from: 0,
            limit: DEFAULT_FEED_LIMIT,
        }
    );
    assert_eq!(DEFAULT_FEED_LIMIT, 20);
}

#[test]
fn feed_unknown_flag_names_valid_flags() {
    let message = invalid_message(&["feed", "7", "--bogus", "x"]);
    assert!(message.contains("--from"), "{message}");
    assert!(message.contains("--limit"), "{message}");
    // Even without a following value the flag must be rejected by name.
    let message = invalid_message(&["feed", "7", "--bogus"]);
    assert!(message.contains("--from"), "{message}");
    assert!(message.contains("--limit"), "{message}");
}

#[test]
fn domain_add_accepts_both_flag_forms() {
    assert_eq!(
        parse_args(&argv(&[
            "domain", "add", "medicine", "--description", "Clinical notes", "--parent", "health"
        ])),
        Command::Domain(DomainCommand::Add {
            name: "medicine".to_string(),
            description: "Clinical notes".to_string(),
            parent: Some("health".to_string()),
        })
    );
    assert_eq!(
        parse_args(&argv(&[
            "domain", "add", "--name=code.rust", "--description=Code", "--parent=tech"
        ])),
        Command::Domain(DomainCommand::Add {
            name: "code.rust".to_string(),
            description: "Code".to_string(),
            parent: Some("tech".to_string()),
        })
    );
}

#[test]
fn domain_list_review_promote_policy_and_quarantine_parse() {
    assert_eq!(
        parse_args(&argv(&["domain", "list", "--quarantined-only"])),
        Command::Domain(DomainCommand::List {
            quarantined_only: true,
        })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "list", "--quarantined-only=false"])),
        Command::Domain(DomainCommand::List {
            quarantined_only: false,
        })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "review"])),
        Command::Domain(DomainCommand::Review {
            limit: DEFAULT_DOMAIN_REVIEW_LIMIT,
        })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "review", "--limit", "4"])),
        Command::Domain(DomainCommand::Review { limit: 4 })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "review", "--limit=6"])),
        Command::Domain(DomainCommand::Review { limit: 6 })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "promote", "11", "--to", "medicine"])),
        Command::Domain(DomainCommand::Promote {
            engram_id: 11,
            to: "medicine".to_string(),
        })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "promote", "--id=12", "--to=tech"])),
        Command::Domain(DomainCommand::Promote {
            engram_id: 12,
            to: "tech".to_string(),
        })
    );
    assert_eq!(
        parse_args(&argv(&[
            "domain",
            "policy",
            "--domain",
            "medicine",
            "--tau-route-in",
            "0.5",
            "--tau-route-out",
            "0.75"
        ])),
        Command::Domain(DomainCommand::Policy {
            domain: "medicine".to_string(),
            tau_route_in: 0.5,
            tau_route_out: 0.75,
        })
    );
    assert_eq!(
        parse_args(&argv(&[
            "domain",
            "policy",
            "--domain=tech",
            "--tau-route-in=0.25",
            "--tau-route-out=0.9"
        ])),
        Command::Domain(DomainCommand::Policy {
            domain: "tech".to_string(),
            tau_route_in: 0.25,
            tau_route_out: 0.9,
        })
    );
    assert_eq!(
        parse_args(&argv(&["domain", "quarantine", "medicine"])),
        Command::Domain(DomainCommand::Quarantine {
            name: "medicine".to_string(),
            quarantine: true,
        })
    );
    assert_eq!(
        parse_args(&argv(&[
            "domain",
            "quarantine",
            "--name=tech",
            "--quarantine=false"
        ])),
        Command::Domain(DomainCommand::Quarantine {
            name: "tech".to_string(),
            quarantine: false,
        })
    );
}

#[test]
fn domain_unknown_flag_and_subcommand_name_valid_options() {
    for subcommand in ["add", "list", "review", "promote", "policy", "quarantine"] {
        let message = invalid_message(&["domain", subcommand, "--bogus", "x"]);
        assert!(message.contains("--bogus"), "{message}");
    }
    let add = invalid_message(&["domain", "add", "x", "--bogus", "y"]);
    assert!(add.contains("--description"), "{add}");
    assert!(add.contains("--parent"), "{add}");
    let review = invalid_message(&["domain", "review", "--bogus", "y"]);
    assert!(review.contains("--limit"), "{review}");
    let policy = invalid_message(&["domain", "policy", "--bogus", "y"]);
    assert!(policy.contains("--tau-route-in"), "{policy}");
    assert!(policy.contains("--tau-route-out"), "{policy}");
    let unknown = invalid_message(&["domain", "frobnicate"]);
    assert!(unknown.contains("add"), "{unknown}");
    assert!(unknown.contains("policy"), "{unknown}");
}

#[test]
fn attach_accepts_both_flag_forms_and_repeatable_flags() {
    assert_eq!(
        parse_args(&argv(&[
            "attach",
            "/tmp/fig.png",
            "--describe",
            "Figure one",
            "--title",
            "Fig",
            "--domain",
            "medicine",
            "--kind",
            "image",
            "--tag",
            "spec",
            "--tag=review",
            "--attach-engram",
            "3",
            "--attach-engram=4",
            "--supersedes",
            "2"
        ])),
        Command::Attach {
            path: "/tmp/fig.png".to_string(),
            description: "Figure one".to_string(),
            title: Some("Fig".to_string()),
            domain: Some("medicine".to_string()),
            kind: Some("image".to_string()),
            tags: vec!["spec".to_string(), "review".to_string()],
            attach_engram: vec![3, 4],
            supersedes: Some(2),
            caption: None,
        }
    );
    assert_eq!(
        parse_args(&argv(&[
            "attach",
            "--path=/tmp/x.pdf",
            "--describe=Paper",
            "--title=Title",
            "--domain=tech",
            "--kind=document",
            "--tag=a",
            "--attach-engram=9",
            "--supersedes=8",
            "--caption=C"
        ])),
        Command::Attach {
            path: "/tmp/x.pdf".to_string(),
            description: "Paper".to_string(),
            title: Some("Title".to_string()),
            domain: Some("tech".to_string()),
            kind: Some("document".to_string()),
            tags: vec!["a".to_string()],
            attach_engram: vec![9],
            supersedes: Some(8),
            caption: Some("C".to_string()),
        }
    );
}

#[test]
fn attach_unknown_flag_names_valid_flags() {
    let message = invalid_message(&["attach", "/tmp/x", "--describe", "text", "--bogus", "v"]);
    assert!(message.contains("--describe"), "{message}");
    assert!(message.contains("--supersedes"), "{message}");
    let message = invalid_message(&["attach", "/tmp/x", "--bogus"]);
    assert!(message.contains("--describe"), "{message}");
    assert!(invalid_message(&["attach", "/tmp/x"]).contains("--describe"));
    assert!(invalid_message(&["attach", "--describe", "text"]).contains("path"));
}

#[test]
fn find_is_text_only_without_embedding() {
    let parsed = parse_args(&argv(&[
        "find", "rust", "ownership", "--limit", "3", "--domain", "code.rust", "--domain=tech",
        "--kind", "document", "--tag", "spec", "--cross-domain"
    ]));
    match parsed {
        Command::Find {
            query,
            sha,
            limit,
            domains,
            kind,
            tags,
            cross_domain,
            embedding,
        } => {
            assert_eq!(embedding, None);
            assert_eq!(query.as_deref(), Some("rust ownership"));
            assert_eq!(sha, None);
            assert_eq!(limit, 3);
            assert_eq!(domains, vec!["code.rust".to_string(), "tech".to_string()]);
            assert_eq!(kind.as_deref(), Some("document"));
            assert_eq!(tags, vec!["spec".to_string()]);
            assert!(cross_domain);
        }
        other => panic!("expected find, got {other:?}"),
    }
}

#[test]
fn find_accepts_both_flag_forms_and_embedding_csv() {
    assert_eq!(
        parse_args(&argv(&[
            "find",
            "spec",
            "--sha",
            "abc123",
            "--limit=7",
            "--domain=medicine",
            "--tag=review",
            "--cross-domain=false",
            "--embedding",
            "0.1, -0.2,3.5"
        ])),
        Command::Find {
            query: Some("spec".to_string()),
            sha: Some("abc123".to_string()),
            limit: 7,
            domains: vec!["medicine".to_string()],
            kind: None,
            tags: vec!["review".to_string()],
            cross_domain: false,
            embedding: Some(vec![0.1, -0.2, 3.5]),
        }
    );
    assert_eq!(
        parse_args(&argv(&["find", "--sha=deadbeef", "--limit=2"])),
        Command::Find {
            query: None,
            sha: Some("deadbeef".to_string()),
            limit: 2,
            domains: Vec::new(),
            kind: None,
            tags: Vec::new(),
            cross_domain: false,
            embedding: None,
        }
    );
}

#[test]
fn find_unknown_flag_names_valid_flags() {
    let message = invalid_message(&["find", "spec", "--bogus", "x"]);
    assert!(message.contains("--embedding"), "{message}");
    assert!(message.contains("--cross-domain"), "{message}");
    let message = invalid_message(&["find", "spec", "--bogus"]);
    assert!(message.contains("--sha"), "{message}");
    assert!(invalid_message(&["find", "--embedding", "nope"]).contains("--embedding"));
    assert!(invalid_message(&["find"]).contains("--sha"));
}

#[test]
fn boolean_flags_accept_a_separate_value_as_well_as_inline() {
    assert_eq!(
        parse_args(&argv(&["domain", "list", "--quarantined-only", "false"])),
        Command::Domain(DomainCommand::List {
            quarantined_only: false,
        })
    );
    assert_eq!(
        parse_args(&argv(&[
            "domain",
            "quarantine",
            "medicine",
            "--quarantine",
            "false"
        ])),
        Command::Domain(DomainCommand::Quarantine {
            name: "medicine".to_string(),
            quarantine: false,
        })
    );
    assert_eq!(
        parse_args(&argv(&["find", "query", "--cross-domain", "true"])),
        Command::Find {
            query: Some("query".to_string()),
            sha: None,
            limit: DEFAULT_FIND_LIMIT,
            domains: Vec::new(),
            kind: None,
            tags: Vec::new(),
            cross_domain: true,
            embedding: None,
        }
    );
}

#[test]
fn find_defaults_to_five_results() {
    assert_eq!(DEFAULT_FIND_LIMIT, 5);
    assert_eq!(
        parse_args(&argv(&["find", "query"])),
        Command::Find {
            query: Some("query".to_string()),
            sha: None,
            limit: DEFAULT_FIND_LIMIT,
            domains: Vec::new(),
            kind: None,
            tags: Vec::new(),
            cross_domain: false,
            embedding: None,
        }
    );
}
