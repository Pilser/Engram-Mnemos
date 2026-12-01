use crate::{
    parse::{parse_chunk_rows, parse_document, parse_node_id, storage_error, to_i64},
    queries::{
        connect_attached_to, connect_chunk_of, connect_has_chunk, create_document, get_document,
        list_chunks, set_document_tail,
    },
    seq::{SeqFields, SEQ_ABSENT},
    IngestionPipeline,
};
use chrono::Utc;
use mnemos_core::{DocumentsConfig, EngramId, EngramType, MnemosError};

impl IngestionPipeline {
    /// Create an empty `Document` and return its node id.
    ///
    /// `source_artifact` is written with the [`SEQ_ABSENT`] sentinel when
    /// absent, and `updated_at` starts equal to `created_at`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure, or a missing node `$id` in the response.
    pub async fn create_document(
        &self,
        title: &str,
        description: &str,
        domain: &str,
        source_artifact: Option<u64>,
    ) -> mnemos_core::Result<u64> {
        let now = Utc::now().to_rfc3339();
        let artifact = match source_artifact {
            Some(id) => to_i64(id)?,
            None => SEQ_ABSENT,
        };
        let request = create_document(
            title.to_string(),
            description.to_string(),
            domain.to_string(),
            artifact,
            now,
        )
        .map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        parse_node_id(&response)
    }

    /// Append one chunk to a document in reading order.
    ///
    /// Reads the document tail (one point read), refuses at the configured
    /// cap, writes the engram with the document's order fields, links both
    /// `HasChunk`/`ChunkOf` edges, then advances the tail. Returns
    /// `(engram_id, chunk_ord)`.
    ///
    /// The tail write is deliberately last: `document info` reconciles a lost
    /// tail (list length > `chunk_count`) so a crashed append resumes without
    /// duplicating an ord.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist,
    /// [`MnemosError::Internal`] when the configured chunk cap is reached,
    /// and [`MnemosError::Storage`] on any ML, id, query or transport failure.
    pub async fn ingest_chunk(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
        document_id: u64,
        at: Option<i64>,
        attach: &[(u64, String)],
    ) -> mnemos_core::Result<(EngramId, i64)> {
        let doc_id = to_i64(document_id)?;
        let request = get_document(doc_id).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let doc = parse_document(&response).ok_or_else(|| {
            MnemosError::NotFound(format!("document {document_id} not found"))
        })?;

        let max_chunks = DocumentsConfig::from_env().max_chunks;
        if doc.chunk_count >= max_chunks {
            return Err(MnemosError::Internal(format!(
                "document {document_id} is at its chunk cap: chunk_count={} >= MNEMOS_DOCUMENT_MAX_CHUNKS={max_chunks}; refusing to ingest (never truncate)",
                doc.chunk_count
            )));
        }

        let ord = at.unwrap_or(doc.next_ord);

        // `--at` is an insert position, and the tail contract assumes every ord
        // below `next_ord` is taken exactly once. Writing a raw ord over an
        // existing one produced two chunks at the same ord, a `next_ord` that
        // went backwards, and a later plain append that was then discarded:
        //
        //     at=1 write -> 200
        //     next append -> chunk_ord 2, and its text never appears in `feed`
        //
        // Renumbering the tail (what the docs promise) is not implemented, so
        // refuse the collision instead of corrupting the chain. A caller can
        // still append.
        if let Some(requested) = at {
            // A negative position was silently clamped to 0, which put the
            // chunk at the head without saying so.
            if requested < 0 {
                return Err(MnemosError::Internal(format!(
                    "document {document_id}: --at must not be negative (got {requested})"
                )));
            }
            if requested < doc.next_ord {
                return Err(MnemosError::Internal(format!(
                    "document {document_id} already has a chunk at ord {requested}; inserting between \
                     chunks is not supported (append with no --at, or forget and re-add)"
                )));
            }
            // A forward hole (`at=5` on an empty document) leaves `ord_gaps`
            // behind, which `document info` then reports as corruption. Only
            // the next appending position is valid.
            if requested > doc.next_ord {
                return Err(MnemosError::Internal(format!(
                    "document {document_id}: --at {requested} skips ahead of next_ord {}; \
                     chunks must be contiguous",
                    doc.next_ord
                )));
            }
        }

        // The document is one chain: its head is the lowest existing chunk.
        // An empty document has no head, so append starts a fresh chain.
        let request = list_chunks(doc_id, max_chunks).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let head = parse_chunk_rows(&response)
            .into_iter()
            .min_by_key(|(_, chunk_ord)| *chunk_ord)
            .map(|(id, _)| id);

        let engram_id = self
            .ingest_inner(
                text,
                engram_type,
                importance,
                SeqFields {
                    head,
                    pos: ord,
                    explicit_pos: None,
                    document_id: Some(document_id),
                    chunk_ord: Some(ord),
                    domain: Some(doc.domain.clone()),
                },
            )
            .await?;
        let engram_param = to_i64(engram_id)?;

        for request in [
            connect_has_chunk(doc_id, engram_param, ord).map_err(storage_error)?,
            connect_chunk_of(engram_param, doc_id, ord).map_err(storage_error)?,
        ] {
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }

        let request = set_document_tail(
            doc_id,
            engram_param,
            ord.saturating_add(1),
            doc.chunk_count.saturating_add(1),
            Utc::now().to_rfc3339(),
        )
        .map_err(storage_error)?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;

        for (artifact_id, caption) in attach {
            let request = connect_attached_to(
                to_i64(*artifact_id)?,
                engram_param,
                caption.clone(),
                ord,
            )
            .map_err(storage_error)?;
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }

        mnemos_telemetry::global().record(
            "mnemos-ingestion",
            "ingest_chunk",
            true,
            &format!("document={document_id} engram_id={engram_id} ord={ord}"),
        );
        Ok((engram_id, ord))
    }
}
