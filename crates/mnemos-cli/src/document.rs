use mnemos_core::{EngramId, EngramType, MnemosError, Result};

use crate::cli::{storage_error, to_i64};
use crate::parse::{ord_gaps, parse_document_props, parse_feed_chunks, reconcile_next_ord};
use crate::queries::{get_document_chunks, get_document_props};
use crate::types::{DocumentInfo, FeedChunk, ForgetOptions, ForgetOutcome, ForgetTarget};
use crate::Cli;

impl Cli {
    /// Read a document's chunks in `chunk_ord` order, starting at `from`.
    ///
    /// Pure ordered read: no vector search, no reranker, no LLM. An unknown
    /// document id (WP-09 has not created it yet) returns an empty list.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure.
    pub async fn feed(
        &self,
        document_id: u64,
        from: usize,
        limit: usize,
    ) -> Result<Vec<FeedChunk>> {
        let id = i64::try_from(document_id).map_err(|_| {
            MnemosError::Storage(format!("document id overflow: {document_id}"))
        })?;
        let request = get_document_chunks(id).map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(parse_feed_chunks(&response)
            .into_iter()
            .filter(|chunk| {
                usize::try_from(chunk.chunk_ord).unwrap_or(usize::MAX) >= from
            })
            .take(limit)
            .collect())
    }

    /// Create an empty Document and return its node id.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow or a failed write.
    pub async fn document_create(
        &self,
        title: &str,
        description: &str,
        domain: &str,
        source_artifact: Option<u64>,
    ) -> Result<u64> {
        self.ingestion
            .create_document(title, description, domain, source_artifact)
            .await
    }

    /// Document info with a reconciled `next_ord` and explicit `ord_gaps`.
    ///
    /// When the linked chunk list is longer than the maintained `chunk_count`,
    /// the tail write was lost (crash between chunk and tail); the list wins
    /// so a resumed agent never appends onto an existing ord.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist and
    /// [`MnemosError::Storage`] on id overflow or query failure.
    pub async fn document_info(&self, document_id: u64) -> Result<DocumentInfo> {
        let id = to_i64(document_id, "document id")?;
        let request = get_document_props(id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let props = parse_document_props(&response).ok_or_else(|| {
            MnemosError::NotFound(format!("document {document_id} not found"))
        })?;

        let max_chunks = mnemos_core::DocumentsConfig::from_env().max_chunks.max(0);
        let limit = usize::try_from(max_chunks).unwrap_or(usize::MAX);
        let request = get_document_chunks(id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let chunk_ords: Vec<i64> = parse_feed_chunks(&response)
            .into_iter()
            .take(limit)
            .map(|chunk| chunk.chunk_ord)
            .collect();

        let next_ord = reconcile_next_ord(props.chunk_count, props.next_ord, &chunk_ords);
        Ok(DocumentInfo {
            document_id,
            title: props.title,
            chunk_count: props.chunk_count,
            next_ord,
            tail_id: props.tail_id,
            domain: props.domain,
            ord_gaps: ord_gaps(&chunk_ords, next_ord),
        })
    }

    /// Forget a Document through the shared WP-05 mutation path.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query or transport failure.
    pub async fn document_forget(&self, document_id: u64, hard: bool) -> Result<ForgetOutcome> {
        self.forget(
            ForgetTarget::Document(document_id),
            ForgetOptions {
                hard,
                delete_bytes: false,
                force: false,
            },
        )
        .await
    }

    /// Append one chunk to a document, returning `(engram_id, chunk_ord)`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist,
    /// [`MnemosError::Internal`] at the configured chunk cap, and
    /// [`MnemosError::Storage`] on ML or storage failure.
    pub async fn ingest_chunk(
        &self,
        text: &str,
        document_id: u64,
        at: Option<i64>,
        attach: &[(u64, String)],
    ) -> Result<(EngramId, i64)> {
        self.ingestion
            .ingest_chunk(text, EngramType::Episodic, None, document_id, at, attach)
            .await
    }
}
