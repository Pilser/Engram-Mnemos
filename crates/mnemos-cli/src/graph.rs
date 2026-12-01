use mnemos_core::{MnemosError, Result};

use crate::cli::{storage_error, to_i64};
use crate::help::{link_labels, next_ord};
use crate::parse::{
    count_binding, parse_edge_rows, parse_node_id, parse_sha, response_ids, response_strings,
    EdgeRow,
};
use crate::queries::{
    count_artifacts_by_sha, drop_node, get_artifact_sha, get_domain_id, get_document_chunk_ids,
    get_node_labels, link_attached_to, link_in_domain, link_references, link_related_to,
    link_supersedes, list_edges_for, set_artifact_description, set_artifact_domain,
    set_artifact_tags, set_artifact_title, set_document_description, set_document_domain,
    set_document_title, set_engram_domain, unlink_attached_to, unlink_edge_by_id,
    unlink_references, unlink_related_to, unlink_supersedes,
};
use crate::types::{
    EdgeInfo, ForgetOptions, ForgetOutcome, ForgetTarget, LinkOutcome, UpdateOutcome, UpdatePatch,
    UpdateTarget,
};
use crate::Cli;

impl Cli {
    /// List every edge incident on `id`, in both directions.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure.
    pub async fn links(&self, id: u64) -> Result<Vec<EdgeInfo>> {
        let node_id = to_i64(id, "node id")?;
        Ok(self
            .edge_rows(node_id)
            .await?
            .into_iter()
            .filter_map(|row| {
                Some(EdgeInfo {
                    edge_id: u64::try_from(row.edge_id).ok()?,
                    from: u64::try_from(row.from).ok()?,
                    to: u64::try_from(row.to).ok()?,
                    label: row.label,
                })
            })
            .collect())
    }

    /// Read the raw edge projections for one node (includes `caption`, `ord`,
    /// and `confidence`, which [`Cli::links`] does not expose).
    async fn edge_rows(&self, node_id: i64) -> Result<Vec<EdgeRow>> {
        let request = list_edges_for(node_id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let mut rows = parse_edge_rows(&response, "out");
        rows.extend(parse_edge_rows(&response, "in"));
        Ok(rows)
    }

    /// The primary graph label of one node, used by the CLI to pick an
    /// [`UpdateTarget`] from a bare id.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on overflow, build or transport error,
    /// and [`MnemosError::NotFound`] when the id has no node.
    pub async fn node_label(&self, id: u64) -> Result<String> {
        let node_id = to_i64(id, "node id")?;
        let request = get_node_labels(node_id).map_err(storage_error)?;
        let response = self.send(request).await?;
        response_strings(&response, "labels")
            .into_iter()
            .next()
            .ok_or_else(|| MnemosError::NotFound(format!("node {id} not found")))
    }

    /// Create one edge, refusing an exact duplicate.
    ///
    /// `ord == 0` means "append": `max(existing ord for this source and label)
    /// + 1`. Two edges with different captions between the same pair are
    /// allowed — that is how one file carries two captions — but an identical
    /// `(to, label, caption)` is returned as `already: true` without a write.
    /// The DSL has no unique edge constraint, so this check is ours.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] for an unknown label and
    /// [`MnemosError::Storage`] on overflow, build or transport failure.
    pub async fn link(
        &self,
        from: u64,
        to: u64,
        label: &str,
        caption: &str,
        ord: i64,
    ) -> Result<LinkOutcome> {
        let from_id = to_i64(from, "from id")?;
        let to_id = to_i64(to, "to id")?;
        if !link_labels().contains(&label) {
            return Err(MnemosError::Internal(format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )));
        }
        let rows = self.edge_rows(from_id).await?;
        // Only outgoing edges can be duplicates of an edge *we* would write;
        // incoming edges merely share the end point.
        let outgoing: Vec<&EdgeRow> = rows.iter().filter(|row| row.from == from_id).collect();
        let duplicate = outgoing
            .iter()
            .find(|row| row.to == to_id && row.label == label && row.caption == caption);
        if let Some(row) = duplicate {
            return Ok(LinkOutcome {
                linked: true,
                already: true,
                edge_id: u64::try_from(row.edge_id).ok(),
            });
        }
        let ord = if ord == 0 {
            next_ord(
                &outgoing
                    .iter()
                    .filter(|row| row.label == label)
                    .map(|row| row.ord)
                    .collect::<Vec<_>>(),
            )
        } else {
            ord
        };
        let request = match label {
            mnemos_core::edges::ATTACHED_TO => {
                link_attached_to(from_id, to_id, caption.to_string(), ord)
            }
            // `caption` is the only free-text field on the link command; when
            // it parses as a number it carries the confidence of a RelatedTo
            // edge, otherwise the edge defaults to certain (1.0).
            mnemos_core::edges::RELATED_TO => link_related_to(
                from_id,
                to_id,
                caption.trim().parse::<f64>().unwrap_or(1.0),
            ),
            mnemos_core::edges::SUPERSEDES => link_supersedes(from_id, to_id),
            mnemos_core::edges::REFERENCES => link_references(from_id, to_id),
            other => {
                return Err(MnemosError::Internal(format!(
                    "edge label {other:?} has no write query"
                )));
            }
        }
        .map_err(storage_error)?;
        let response = self.send(request).await?;
        Ok(LinkOutcome {
            linked: true,
            already: false,
            edge_id: parse_node_id(&response).ok(),
        })
    }

    /// Remove edges between two nodes. With `edge_id`, only that exact edge is
    /// removed (so "remove Figure 6, keep Figure 1" works); without it, every
    /// edge of `label` between the pair goes.
    ///
    /// Returns `false` when no matching edge existed.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] for an unknown label and
    /// [`MnemosError::Storage`] on overflow, build or transport failure.
    pub async fn unlink(&self, from: u64, to: u64, label: &str, edge_id: Option<u64>) -> Result<bool> {
        let from_id = to_i64(from, "from id")?;
        let to_id = to_i64(to, "to id")?;
        if !link_labels().contains(&label) {
            return Err(MnemosError::Internal(format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )));
        }
        let rows = self.edge_rows(from_id).await?;
        let request = if let Some(id) = edge_id {
            let id_i64 = to_i64(id, "edge id")?;
            if !rows.iter().any(|row| row.edge_id == id_i64) {
                return Ok(false);
            }
            unlink_edge_by_id(id_i64).map_err(storage_error)?
        } else {
            if !rows.iter().any(|row| {
                row.from == from_id && row.to == to_id && row.label == label
            }) {
                return Ok(false);
            }
            match label {
                mnemos_core::edges::ATTACHED_TO => unlink_attached_to(from_id, to_id),
                mnemos_core::edges::RELATED_TO => unlink_related_to(from_id, to_id),
                mnemos_core::edges::SUPERSEDES => unlink_supersedes(from_id, to_id),
                mnemos_core::edges::REFERENCES => unlink_references(from_id, to_id),
                other => {
                    return Err(MnemosError::Internal(format!(
                        "edge label {other:?} has no drop query"
                    )));
                }
            }
            .map_err(storage_error)?
        };
        let _ = self.send(request).await?;
        Ok(true)
    }

    /// Apply one field patch to an Artifact, Document, or Engram.
    ///
    /// `reembedded` is true only when `description` or `tags` changed: those
    /// are part of the embedded text. A title change alone is reported as not
    /// requiring a re-embed, and this method never calls an embedder itself.
    /// A `domain` change also rewrites `InDomain`: old edges from the node are
    /// dropped and a new one is added if a matching `Domain` node exists.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] when a field is not allowed on the
    /// target, and [`MnemosError::Storage`] on build or transport failure.
    pub async fn update(&self, target: UpdateTarget, patch: UpdatePatch) -> Result<UpdateOutcome> {
        let reembedded = matches!(target, UpdateTarget::Artifact(_))
            && (patch.description.is_some() || patch.tags.is_some());
        let mut updated = false;

        if let Some(title) = patch.title {
            let request = match target {
                UpdateTarget::Artifact(id) => {
                    set_artifact_title(to_i64(id, "artifact id")?, title)
                }
                UpdateTarget::Document(id) => {
                    set_document_title(to_i64(id, "document id")?, title)
                }
                UpdateTarget::Engram(_) => {
                    return Err(MnemosError::Internal(
                        "title is not mutable on Engram".to_string(),
                    ));
                }
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(description) = patch.description {
            let request = match target {
                UpdateTarget::Artifact(id) => {
                    set_artifact_description(to_i64(id, "artifact id")?, description)
                }
                UpdateTarget::Document(id) => {
                    set_document_description(to_i64(id, "document id")?, description)
                }
                UpdateTarget::Engram(_) => {
                    return Err(MnemosError::Internal(
                        "description is not mutable on Engram".to_string(),
                    ));
                }
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(tags) = patch.tags {
            let UpdateTarget::Artifact(id) = target else {
                return Err(MnemosError::Internal(
                    "tags are only mutable on Artifact".to_string(),
                ));
            };
            let request = set_artifact_tags(to_i64(id, "artifact id")?, tags).map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(domain) = patch.domain {
            let id = match target {
                UpdateTarget::Artifact(id) => to_i64(id, "artifact id")?,
                UpdateTarget::Document(id) => to_i64(id, "document id")?,
                UpdateTarget::Engram(id) => to_i64(id, "engram id")?,
            };
            let request = match target {
                UpdateTarget::Artifact(_) => set_artifact_domain(id, domain.clone()),
                UpdateTarget::Document(_) => set_document_domain(id, domain.clone()),
                UpdateTarget::Engram(_) => set_engram_domain(id, domain.clone()),
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;

            // Exactly one InDomain edge: drop all of this node's, then re-add.
            let old_edges: Vec<i64> = self
                .edge_rows(id)
                .await?
                .into_iter()
                .filter(|row| {
                    row.from == id && row.label == mnemos_core::edges::IN_DOMAIN
                })
                .filter_map(|row| i64::try_from(row.edge_id).ok())
                .collect();
            for edge_id in old_edges {
                let request = unlink_edge_by_id(edge_id).map_err(storage_error)?;
                let _ = self.send(request).await?;
            }
            let request = get_domain_id(domain).map_err(storage_error)?;
            let response = self.send(request).await?;
            if let Some(domain_id) = response_ids(&response, "domain").into_iter().next() {
                let request = link_in_domain(id, to_i64(domain_id, "domain id")?)
                    .map_err(storage_error)?;
                let _ = self.send(request).await?;
            }
        }
        Ok(UpdateOutcome {
            updated,
            reembedded,
        })
    }

    /// Remove one node with its incident edges. Byte deletion is explicit
    /// (`ForgetOptions::delete_bytes`) and is never a side effect.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on overflow, build or transport
    /// failure, and [`MnemosError::NotFound`] when an Artifact has no sha256.
    pub async fn forget(&self, target: ForgetTarget, opts: ForgetOptions) -> Result<ForgetOutcome> {
        let mut outcome = ForgetOutcome {
            deleted: false,
            bytes_deleted: false,
            refused: None,
        };
        match target {
            ForgetTarget::Engram(id) => {
                // Report what was actually removed. This used to set
                // `deleted: true` unconditionally, so `forget engram 99999`
                // claimed a deletion that never happened, and a document id
                // passed as `--kind engram` silently dropped the *document*
                // node. Read the node's label first: a caller error must not
                // be a destructive one.
                let id_i64 = to_i64(id, "engram id")?;
                let label = self.node_label(id).await?;
                if label != "Engram" {
                    return Err(MnemosError::NotFound(format!(
                        "node {id} is a {label}, not an engram; use --kind {}",
                        match label.as_str() {
                            "Document" => "document",
                            "Artifact" => "artifact",
                            _ => "<label>",
                        }
                    )));
                }
                let request = drop_node(id_i64).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;
            }
            ForgetTarget::Document(id) => {
                let id_i64 = to_i64(id, "document id")?;
                let label = self.node_label(id).await?;
                if label != "Document" {
                    return Err(MnemosError::NotFound(format!(
                        "node {id} is a {label}, not a document"
                    )));
                }
                // Read chunk ids BEFORE dropping the Document: the `HasChunk`
                // edges cascade away with the node.
                let request = get_document_chunk_ids(id_i64).map_err(storage_error)?;
                let response = self.send(request).await?;
                let chunk_ids = response_ids(&response, "chunks");
                let request = drop_node(id_i64).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;
                // A soft forget removed only the container, leaving the chunk
                // engrams fully recallable — "forget" that forgets nothing.
                // The chunks are what hold the text, so they always go.
                for chunk in chunk_ids {
                    let request =
                        drop_node(to_i64(chunk, "chunk id")?).map_err(storage_error)?;
                    let _ = self.send(request).await?;
                }
            }
            ForgetTarget::Artifact(id) => {
                let id_i64 = to_i64(id, "artifact id")?;
                let request = get_artifact_sha(id_i64).map_err(storage_error)?;
                let response = self.send(request).await?;
                let sha = parse_sha(&response).ok_or_else(|| {
                    MnemosError::NotFound(format!("artifact {id} has no sha256"))
                })?;

                // Count BEFORE the drop: afterwards a shared sha would read 1.
                let mut refuse_bytes = false;
                let mut refuse_reason = String::new();
                if opts.delete_bytes {
                    let request = count_artifacts_by_sha(sha.clone()).map_err(storage_error)?;
                    let response = self.send(request).await?;
                    let count = count_binding(&response, "count");
                    if count > 1 && !opts.force {
                        refuse_bytes = true;
                        refuse_reason = format!("bytes shared by {count} artifacts");
                    }
                }

                let request = drop_node(id_i64).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;
                mnemos_telemetry::global().incr("artifacts.forget", 1);

                if opts.delete_bytes {
                    if refuse_bytes {
                        outcome.refused = Some(refuse_reason);
                    } else {
                        match self.delete_cas_file(&sha) {
                            Ok(true) => outcome.bytes_deleted = true,
                            Ok(false) => {
                                outcome.refused = Some(format!("CAS file for {sha} not found"));
                            }
                            Err(reason) => outcome.refused = Some(reason.to_string()),
                        }
                    }
                }
            }
        }
        Ok(outcome)
    }

    /// Remove `<artifact_dir>/<sha[0..2]>/<sha[2..4]>/<sha>`. The hash is
    /// validated first so a malformed sha cannot escape the CAS root.
    fn delete_cas_file(&self, sha: &str) -> Result<bool> {
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(MnemosError::Storage(format!(
                "refusing unsafe sha256 {sha:?}"
            )));
        }
        let Some(root) = &self.artifact_dir else {
            return Err(MnemosError::Storage(
                "artifact directory is not configured".to_string(),
            ));
        };
        let path = root.join(&sha[0..2]).join(&sha[2..4]).join(sha);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(MnemosError::Storage(format!(
                "failed to delete {}: {error}",
                path.display()
            ))),
        }
    }
}
