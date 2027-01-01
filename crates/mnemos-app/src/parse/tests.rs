use super::parse_args;
use crate::command::{Command, ForgetKind, DEFAULT_RECALL_LIMIT};

fn argv(words: &[&str]) -> Vec<String> {
    std::iter::once("mnemos")
        .chain(words.iter().copied())
        .map(str::to_string)
        .collect()
}

#[test]
fn ingest_joins_words() {
    assert_eq!(
        parse_args(&argv(&["ingest", "the", "sky", "is", "blue"])),
        Command::Ingest {
            text: "the sky is blue".to_string(),
            prev_id: None,
            seq_pos: None,
            document: None,
            at: None,
            attach: Vec::new(),
            domain: None,
        }
    );
}

#[test]
fn ingest_domain_flag_parses_plain_and_sequential() {
    assert_eq!(
        parse_args(&argv(&["ingest", "--domain", "medicine", "patient", "notes"])),
        Command::Ingest {
            text: "patient notes".to_string(),
            prev_id: None,
            seq_pos: None,
            document: None,
            at: None,
            attach: Vec::new(),
            domain: Some("medicine".to_string()),
        }
    );
    assert_eq!(
        parse_args(&argv(&["ingest", "next", "step", "--seq=7", "--domain=chapters"])),
        Command::Ingest {
            text: "next step".to_string(),
            prev_id: Some(7),
            seq_pos: None,
            document: None,
            at: None,
            attach: Vec::new(),
            domain: Some("chapters".to_string()),
        }
    );
    // A document chunk inherits its document's domain; naming one is refused.
    assert!(matches!(
        parse_args(&argv(&["ingest", "chunk", "--document", "3", "--domain", "x"])),
        Command::Invalid { .. }
    ));
}

#[test]
fn ingest_without_text_is_invalid() {
    assert!(matches!(
        parse_args(&argv(&["ingest"])),
        Command::Invalid {
            ..
        }
    ));
}

#[test]
fn recall_defaults_to_default_limit() {
    assert_eq!(
        parse_args(&argv(&["recall", "blue", "sky"])),
        Command::Recall {
            query: "blue sky".to_string(),
            limit: DEFAULT_RECALL_LIMIT,
            follow_seq: None,
            depth: 10,
            dir: "down".to_string()
        }
    );
}

#[test]
fn recall_parses_limit_before_and_after_query() {
    assert_eq!(
        parse_args(&argv(&["recall", "--limit", "3", "blue", "sky"])),
        Command::Recall {
            query: "blue sky".to_string(),
            limit: 3,
            follow_seq: None,
            depth: 10,
            dir: "down".to_string()
        }
    );
    assert_eq!(
        parse_args(&argv(&["recall", "blue", "sky", "--limit=7"])),
        Command::Recall {
            query: "blue sky".to_string(),
            limit: 7,
            follow_seq: None,
            depth: 10,
            dir: "down".to_string()
        }
    );
}

#[test]
fn recall_without_query_or_bad_limit_is_invalid() {
    assert!(matches!(
        parse_args(&argv(&["recall"])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["recall", "--limit", "3"])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["recall", "sky", "--limit", "many"])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["recall", "sky", "--limit"])),
        Command::Invalid {
            ..
        }
    ));
}

#[test]
fn reward_parses_score_and_optional_csv() {
    assert_eq!(
        parse_args(&argv(&["reward", "0.8"])),
        Command::Reward {
            score: 0.8,
            attributions: Vec::new(),
            recall_id: None,
        }
    );
    assert_eq!(
        parse_args(&argv(&["reward", "-1", "0.5, 0.25,0.125"])),
        Command::Reward {
            score: -1.0,
            attributions: vec![0.5, 0.25, 0.125],
            recall_id: None,
        }
    );
}

#[test]
fn reward_parses_recall_id_forms() {
    assert_eq!(
        parse_args(&argv(&["reward", "1.0", "--recall-id", "7"])),
        Command::Reward {
            score: 1.0,
            attributions: Vec::new(),
            recall_id: Some(7),
        }
    );
    assert_eq!(
        parse_args(&argv(&["reward", "1.0", "--recall-id=9"])),
        Command::Reward {
            score: 1.0,
            attributions: Vec::new(),
            recall_id: Some(9),
        }
    );
    assert!(matches!(
        parse_args(&argv(&["reward", "1.0", "--recall-id", "nope"])),
        Command::Invalid { .. }
    ));
}

#[test]
fn reward_rejects_missing_or_bad_numbers() {
    assert!(matches!(
        parse_args(&argv(&["reward"])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["reward", "high"])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["reward", "1.0", "0.5,nope"])),
        Command::Invalid {
            ..
        }
    ));
}

#[test]
fn bare_commands_parse() {
    assert_eq!(parse_args(&argv(&["consolidate"])), Command::Consolidate);
    assert_eq!(parse_args(&argv(&["stats"])), Command::Stats);
    assert_eq!(parse_args(&argv(&["mcp-server"])), Command::McpServer);
    assert_eq!(parse_args(&argv(&["mcp-tools"])), Command::McpTools);
    assert_eq!(parse_args(&argv(&["help"])), Command::Help);
    assert_eq!(parse_args(&argv(&["--help"])), Command::Help);
    assert_eq!(parse_args(&argv(&["-h"])), Command::Help);
}

#[test]
fn missing_and_unknown_commands_are_invalid() {
    assert!(matches!(
        parse_args(&argv(&[])),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&[]),
        Command::Invalid {
            ..
        }
    ));
    assert!(matches!(
        parse_args(&argv(&["frobnicate"])),
        Command::Invalid {
            ..
        }
    ));
}

#[test]
fn link_parses_caption_ord_and_defaults() {
    assert_eq!(
        parse_args(&argv(&[
            "link", "1", "2", "--as", "AttachedTo", "--caption", "Fig 1"
        ])),
        Command::Link {
            from: 1,
            to: 2,
            label: "AttachedTo".to_string(),
            caption: "Fig 1".to_string(),
            ord: 0,
        }
    );
    assert_eq!(
        parse_args(&argv(&[
            "link", "1", "2", "--as=RelatedTo", "--caption=Fig 6", "--ord=4"
        ])),
        Command::Link {
            from: 1,
            to: 2,
            label: "RelatedTo".to_string(),
            caption: "Fig 6".to_string(),
            ord: 4,
        }
    );
    assert_eq!(
        parse_args(&argv(&["link", "1", "2", "--as=Supersedes", "--ord", "7"])),
        Command::Link {
            from: 1,
            to: 2,
            label: "Supersedes".to_string(),
            caption: String::new(),
            ord: 7,
        }
    );
}

#[test]
fn link_rejects_unknown_label_and_missing_as() {
    let bad = parse_args(&argv(&["link", "1", "2", "--as", "Bogus"]));
    match bad {
        Command::Invalid { message } => {
            assert!(message.contains("Bogus"));
            assert!(message.contains("AttachedTo"));
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
    match parse_args(&argv(&["link", "1", "2"])) {
        Command::Invalid { message } => assert!(message.contains("--as")),
        other => panic!("expected Invalid, got {other:?}"),
    }
    assert!(matches!(
        parse_args(&argv(&["link", "1", "2", "--as=AttachedTo", "--ord=many"])),
        Command::Invalid { .. }
    ));
}

#[test]
fn unlink_and_links_parse() {
    assert_eq!(
        parse_args(&argv(&[
            "unlink", "1", "2", "--as", "AttachedTo", "--edge-id", "9"
        ])),
        Command::Unlink {
            from: 1,
            to: 2,
            label: "AttachedTo".to_string(),
            edge_id: Some(9),
        }
    );
    assert_eq!(
        parse_args(&argv(&[
            "unlink", "1", "2", "--as=References", "--edge-id=10"
        ])),
        Command::Unlink {
            from: 1,
            to: 2,
            label: "References".to_string(),
            edge_id: Some(10),
        }
    );
    assert_eq!(
        parse_args(&argv(&["unlink", "1", "2", "--as=RelatedTo"])),
        Command::Unlink {
            from: 1,
            to: 2,
            label: "RelatedTo".to_string(),
            edge_id: None,
        }
    );
    assert_eq!(parse_args(&argv(&["links", "7"])), Command::Links { id: 7 });
    assert!(matches!(
        parse_args(&argv(&["links"])),
        Command::Invalid { .. }
    ));
}

#[test]
fn update_parses_all_fields() {
    assert_eq!(
        parse_args(&argv(&[
            "update", "7", "--title", "New title", "--description", "New text", "--domain",
            "code.rust"
        ])),
        Command::Update {
            id: 7,
            title: Some("New title".to_string()),
            description: Some("New text".to_string()),
            domain: Some("code.rust".to_string()),
        }
    );
    assert_eq!(
        parse_args(&argv(&["update", "7"])),
        Command::Update {
            id: 7,
            title: None,
            description: None,
            domain: None,
        }
    );
    assert!(matches!(
        parse_args(&argv(&["update"])),
        Command::Invalid { .. }
    ));
}

#[test]
fn forget_parses_kinds_and_flags() {
    assert_eq!(
        parse_args(&argv(&["forget", "artifact", "7", "--delete-bytes"])),
        Command::Forget {
            kind: ForgetKind::Artifact,
            id: 7,
            hard: false,
            delete_bytes: true,
            force: false,
        }
    );
    assert_eq!(
        parse_args(&argv(&["forget", "engram", "7"])),
        Command::Forget {
            kind: ForgetKind::Engram,
            id: 7,
            hard: false,
            delete_bytes: false,
            force: false,
        }
    );
    assert_eq!(
        parse_args(&argv(&[
            "forget", "document", "7", "--hard", "--force"
        ])),
        Command::Forget {
            kind: ForgetKind::Document,
            id: 7,
            hard: true,
            delete_bytes: false,
            force: true,
        }
    );
    match parse_args(&argv(&["forget", "bogus", "7"])) {
        Command::Invalid { message } => assert!(message.contains("bogus")),
        other => panic!("expected Invalid, got {other:?}"),
    }
}
