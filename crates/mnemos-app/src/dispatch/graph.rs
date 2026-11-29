use mnemos_cli::{Cli, ForgetOptions, ForgetTarget, UpdatePatch, UpdateTarget};

use super::print_json;
use crate::command::ForgetKind;

pub(crate) async fn dispatch_link(
    cli: &Cli,
    from: u64,
    to: u64,
    label: &str,
    caption: &str,
    ord: i64,
) -> i32 {
    match cli.link(from, to, label, caption, ord).await {
        Ok(outcome) => print_json(&outcome),
        Err(error) => {
            eprintln!("engram: error: link failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_unlink(
    cli: &Cli,
    from: u64,
    to: u64,
    label: &str,
    edge_id: Option<u64>,
) -> i32 {
    match cli.unlink(from, to, label, edge_id).await {
        Ok(removed) => print_json(&serde_json::json!({"unlinked": removed})),
        Err(error) => {
            eprintln!("engram: error: unlink failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_links(cli: &Cli, id: u64) -> i32 {
    match cli.links(id).await {
        Ok(edges) => print_json(&edges),
        Err(error) => {
            eprintln!("engram: error: links failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_update(
    cli: &Cli,
    id: u64,
    title: Option<String>,
    description: Option<String>,
    domain: Option<String>,
) -> i32 {
    let label = match cli.node_label(id).await {
        Ok(label) => label,
        Err(error) => {
            eprintln!("engram: error: update failed: {error}");
            return 1;
        }
    };
    let target = match label.as_str() {
        "Artifact" => UpdateTarget::Artifact(id),
        "Document" => UpdateTarget::Document(id),
        "Engram" => UpdateTarget::Engram(id),
        other => {
            eprintln!("engram: error: update needs an Artifact, Document, or Engram id (got {other:?})");
            return 1;
        }
    };
    let patch = UpdatePatch {
        title,
        description,
        domain,
        tags: None,
    };
    match cli.update(target, patch).await {
        Ok(outcome) => print_json(&outcome),
        Err(error) => {
            eprintln!("engram: error: update failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_forget(
    cli: &Cli,
    kind: ForgetKind,
    id: u64,
    hard: bool,
    delete_bytes: bool,
    force: bool,
) -> i32 {
    let target = match kind {
        ForgetKind::Engram => ForgetTarget::Engram(id),
        ForgetKind::Document => ForgetTarget::Document(id),
        ForgetKind::Artifact => ForgetTarget::Artifact(id),
    };
    let opts = ForgetOptions {
        hard,
        delete_bytes,
        force,
    };
    match cli.forget(target, opts).await {
        Ok(outcome) => print_json(&outcome),
        Err(error) => {
            eprintln!("engram: error: forget failed: {error}");
            1
        }
    }
}
