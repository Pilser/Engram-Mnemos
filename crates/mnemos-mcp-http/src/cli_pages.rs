//! Paged read surfaces for the `/cli` executor: `links`, domain
//! `list`/`review`, `feed`, and `find`.
//!
//! Each handler applies the server-side page caps from [`crate::cli_args`]
//! and reports cuts honestly (`truncated`, effective `limit`/`offset`);
//! over-fetching by one sentinel row makes "more exists" a measurement
//! instead of a guess. Split out of `cli_rpc` by concern (500-line cap).

use std::sync::Arc;

use mnemos_cli::Cli;
use serde_json::Value;

use crate::cli_args::{
    clamp_limit, clamp_offset, parse_find_options, MAX_FIND_LIMIT,
};
use crate::request::get_u64;

type PageResult = Result<Value, (u16, String)>;

/// `links`: one node's edges, paged; `total` is the full edge count.
pub(crate) async fn links_page(
    cli: &Arc<Cli>,
    id: u64,
    offset: usize,
    limit: usize,
) -> PageResult {
    let edges = cli.links(id).await.map_err(|e| (500, e.to_string()))?;
    let total = edges.len();
    let page: Vec<_> = edges.into_iter().skip(offset).take(limit).collect();
    let truncated = total > offset.saturating_add(page.len());
    Ok(serde_json::json!({
        "edges": page, "total": total,
        "truncated": truncated, "limit": limit, "offset": offset,
    }))
}

/// Domain `list`: the registry is small, but the page contract matches the
/// other surfaces so callers can page uniformly.
pub(crate) async fn domain_list_page(
    cli: &Arc<Cli>,
    quarantined_only: bool,
    offset: usize,
    limit: usize,
) -> PageResult {
    let domains = cli
        .domain_list(quarantined_only)
        .await
        .map_err(|e| (500, e.to_string()))?;
    let total = domains.len();
    let page: Vec<_> = domains.into_iter().skip(offset).take(limit).collect();
    let truncated = total > offset.saturating_add(page.len());
    Ok(serde_json::json!({
        "domains": page, "total": total,
        "truncated": truncated, "limit": limit, "offset": offset,
    }))
}

/// Domain `review`: unsorted engrams awaiting routing, paged.
pub(crate) async fn domain_review_page(
    cli: &Arc<Cli>,
    limit: usize,
    offset: usize,
) -> PageResult {
    let fetch = offset.saturating_add(limit).saturating_add(1);
    let reviews = cli
        .domain_review(fetch)
        .await
        .map_err(|e| (500, e.to_string()))?;
    let has_more = reviews.len() > offset.saturating_add(limit);
    let page: Vec<_> = reviews.into_iter().skip(offset).take(limit).collect();
    Ok(serde_json::json!({
        "reviews": page,
        "truncated": has_more, "limit": limit, "offset": offset,
    }))
}

/// `feed`: document chunks from a chunk-ord cursor, paged.
pub(crate) async fn feed_page(
    cli: &Arc<Cli>,
    document_id: u64,
    from: usize,
    limit: usize,
    requested_limit: usize,
) -> PageResult {
    let chunks = cli
        .feed(document_id, from, limit.saturating_add(1))
        .await
        .map_err(|e| (500, e.to_string()))?;
    let truncated = chunks.len() > limit || requested_limit > limit;
    let page: Vec<_> = chunks.into_iter().take(limit).collect();
    let next_from = if truncated {
        page.last().map(|chunk| chunk.chunk_ord.saturating_add(1))
    } else {
        None
    };
    Ok(serde_json::json!({
        "chunks": page,
        "truncated": truncated, "limit": limit, "from": from,
        "next_from": next_from,
    }))
}

/// `find`: artifact discovery, paged over the fused ranking.
pub(crate) async fn find_page(cli: &Arc<Cli>, req: &Value) -> PageResult {
    let mut options = parse_find_options(req)?;
    let requested_limit = options.limit;
    let requested_offset = get_u64(req, "offset").unwrap_or(0) as usize;
    let limit = clamp_limit(requested_limit, MAX_FIND_LIMIT);
    let offset = clamp_offset(requested_offset);
    options.limit = offset.saturating_add(limit).saturating_add(1);
    let hits = cli
        .find_artifacts(options)
        .await
        .map_err(|e| (500, e.to_string()))?;
    let has_more = hits.len() > offset.saturating_add(limit);
    let page: Vec<_> = hits.into_iter().skip(offset).take(limit).collect();
    let truncated = has_more || requested_limit > limit || requested_offset > offset;
    Ok(serde_json::json!({
        "results": page,
        "truncated": truncated, "limit": limit, "offset": offset,
    }))
}
