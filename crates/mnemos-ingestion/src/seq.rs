use crate::parse::json_id;
use mnemos_core::EngramId;

/// Sentinel for an absent order/membership property (`-1`, never `0`: node id
/// `0` and `chunk_ord 0` are both real values).
pub const SEQ_ABSENT: i64 = -1;

/// Order/membership fields resolved before the node write.
#[derive(Debug, Clone, Default)]
pub struct SeqFields {
    /// First engram id of the chain. `None` for a standalone ingest.
    pub head: Option<EngramId>,
    /// Position derived from the predecessor (or `0` at the head).
    pub pos: i64,
    /// Caller's explicit `--seq-pos` (fan-out at one position).
    pub explicit_pos: Option<i64>,
    pub document_id: Option<u64>,
    pub chunk_ord: Option<i64>,
    pub domain: Option<String>,
}

/// On-node order values after sentinels are applied.
///
/// `head`, `seq_pos`, `document_id` and `chunk_ord` use [`SEQ_ABSENT`] (-1) for
/// "absent"; `domain` uses the empty string. This keeps the DSL's `add_n`
/// property vector homogeneous: every tuple value is `i64`, except `domain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSeqFields {
    pub head: i64,
    pub pos: i64,
    pub ord: i64,
    pub document_id: i64,
    pub chunk_ord: i64,
    pub domain: String,
}

impl SeqFields {
    /// Resolve the final on-node values for a freshly minted id.
    ///
    /// `seq_ord` is the new node id: ids are monotonic and unique, so this is
    /// free and needs no `get_max_seq_ord` scan (which would be a regression
    /// on a large store until a `seq_ord` index exists).
    pub(crate) fn resolve(&self, new_id: i64) -> ResolvedSeqFields {
        ResolvedSeqFields {
            head: self
                .head
                .and_then(|h| i64::try_from(h).ok())
                .unwrap_or(SEQ_ABSENT),
            pos: self.explicit_pos.unwrap_or(self.pos),
            ord: new_id,
            document_id: self
                .document_id
                .and_then(|id| i64::try_from(id).ok())
                .unwrap_or(SEQ_ABSENT),
            chunk_ord: self.chunk_ord.unwrap_or(SEQ_ABSENT),
            domain: self.domain.clone().unwrap_or_default(),
        }
    }
}

/// Read an optional id property written with the -1 sentinel.
pub(crate) fn optional_id(value: &serde_json::Value) -> Option<EngramId> {
    if value.as_i64() == Some(SEQ_ABSENT) {
        return None;
    }
    json_id(value)
}

#[cfg(test)]
mod tests;
