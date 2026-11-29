use crate::pipeline::RetrievalPipeline;
use crate::queries::{
    get_order_state, get_temporal_next, get_temporal_next_pos, get_temporal_prev,
    get_temporal_prev_pos,
};
use crate::sequence::{
    parse_order_state, parse_temporal_ids, parse_temporal_neighbors, OrderState, SequenceInfo,
    SequenceLevel, SequenceWalk,
};
use mnemos_core::{EngramId, Result};
use std::collections::BTreeMap;

impl RetrievalPipeline {
    /// Sequential info for one engram (best-effort).
    ///
    /// New rows carry `seq_head` / `seq_pos` on the node, so this is one point
    /// read plus one neighbour read. Legacy rows fall back to the old head
    /// walk, capped at 256 hops (with telemetry when the cap is hit).
    pub async fn sequence_info(&self, engram_id: EngramId) -> Option<SequenceInfo> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let state = self.order_state(node_param).await;
        let prev_neighbors = self.temporal_neighbors(engram_id, true).await;
        let next_neighbors = self.temporal_neighbors(engram_id, false).await;
        let prev = prev_neighbors.first().map(|(id, _)| *id);
        let next_ids: Vec<EngramId> = next_neighbors.iter().map(|(id, _)| *id).collect();
        let stored = state
            .as_ref()
            .filter(|s| s.head.is_some() || s.pos.is_some());
        let sequential = prev.is_some() || !next_ids.is_empty() || stored.is_some();
        if !sequential {
            return None;
        }
        let (head, position) = match stored {
            Some(s) => {
                let head = s.head.unwrap_or(engram_id);
                let pos = s.pos.unwrap_or(0);
                (head, u64::try_from(pos).unwrap_or(0))
            }
            None => {
                let mut head = engram_id;
                let mut hops = 0_u64;
                let mut cur = engram_id;
                let mut capped = false;
                for _ in 0..256 {
                    let p = self.temporal_neighbors(cur, true).await;
                    if let Some((pid, _)) = p.first() {
                        head = *pid;
                        hops += 1;
                        cur = *pid;
                        capped = true;
                    } else {
                        capped = false;
                        break;
                    }
                }
                if capped {
                    mnemos_telemetry::global().record(
                        "mnemos-retrieval",
                        "sequence_info.legacy_cap",
                        false,
                        &format!("engram_id={engram_id} hops=256"),
                    );
                }
                (head, hops)
            }
        };
        Some(SequenceInfo {
            sequential: true,
            position,
            head_id: Some(head),
            prev_id: prev,
            next_ids,
        })
    }

    /// Follow a sequential chain from `start_id` for `depth` steps in `dir`
    /// (`"up"`/`"down"`/`"both"`). Flat id contract is preserved for existing
    /// callers; fan-out siblings are no longer dropped. For the leveled shape
    /// use [`Self::follow_sequence_leveled`].
    pub async fn follow_sequence(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<Vec<EngramId>> {
        let walk = self.follow_sequence_leveled(start_id, depth, dir).await?;
        Ok(walk.levels.into_iter().flat_map(|level| level.ids).collect())
    }

    /// Leveled walk: each `SequenceLevel` holds every sibling at one `pos`.
    pub async fn follow_sequence_leveled(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<SequenceWalk> {
        let node_param = i64::try_from(start_id).unwrap_or(i64::MAX);
        let state = self.order_state(node_param).await;
        let own_pos = state.as_ref().and_then(|s| s.pos).unwrap_or(0);
        let mut levels = Vec::new();
        if dir == "up" || dir == "both" {
            let mut up = self.sequence_levels(start_id, true, depth).await;
            up.reverse();
            levels.extend(up);
        }
        if dir == "both" {
            levels.push(SequenceLevel {
                pos: own_pos,
                ids: vec![start_id],
            });
        }
        if dir == "down" || dir == "both" {
            levels.extend(self.sequence_levels(start_id, false, depth).await);
        }
        Ok(SequenceWalk {
            start_id,
            direction: dir.to_string(),
            document_id: state.and_then(|s| s.document_id),
            levels,
        })
    }

    /// Gather fan-out levels in one direction, following all siblings at each
    /// hop rather than taking `.first()`.
    async fn sequence_levels(
        &self,
        start_id: EngramId,
        prev: bool,
        depth: usize,
    ) -> Vec<SequenceLevel> {
        let mut current = vec![start_id];
        let mut seen: std::collections::HashSet<EngramId> =
            std::collections::HashSet::from([start_id]);
        let mut levels = Vec::new();
        for _ in 0..depth {
            let mut by_pos: BTreeMap<i64, Vec<EngramId>> = BTreeMap::new();
            let mut next = Vec::new();
            for &id in &current {
                for (neighbor, pos) in self.temporal_neighbors(id, prev).await {
                    if !seen.insert(neighbor) {
                        continue;
                    }
                    by_pos.entry(pos).or_default().push(neighbor);
                    next.push(neighbor);
                }
            }
            if by_pos.is_empty() {
                break;
            }
            levels.extend(
                by_pos
                    .into_iter()
                    .map(|(pos, ids)| SequenceLevel { pos, ids }),
            );
            current = next;
        }
        levels
    }

    /// Point-read one engram's stored order fields.
    async fn order_state(&self, engram_id: i64) -> Option<OrderState> {
        let request = get_order_state(engram_id).ok()?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .ok()?;
        let row = response.get("engram").and_then(|v| match v {
            serde_json::Value::Array(items) => items.first(),
            other => Some(other),
        })?;
        parse_order_state(row)
    }

    /// Temporal neighbours with their on-node `seq_pos`, sorted by
    /// `(pos, seq_ord)` so fan-out siblings appear in write order.
    async fn temporal_neighbors(&self, engram_id: EngramId, prev: bool) -> Vec<(EngramId, i64)> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let request = if prev {
            get_temporal_prev_pos(node_param)
        } else {
            get_temporal_next_pos(node_param)
        };
        let Ok(request) = request else {
            return self
                .legacy_temporal_ids(engram_id, prev)
                .await
                .into_iter()
                .map(|id| (id, 0))
                .collect();
        };
        let Ok(response) = self.storage.client().query(request).send().await else {
            return self
                .legacy_temporal_ids(engram_id, prev)
                .await
                .into_iter()
                .map(|id| (id, 0))
                .collect();
        };
        parse_temporal_neighbors(&response, if prev { "prev" } else { "next" })
    }

    /// Legacy `.id()` neighbour read, kept as the fallback when the ordered
    /// projection cannot be built or sent.
    async fn legacy_temporal_ids(&self, engram_id: EngramId, prev: bool) -> Vec<EngramId> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let request = if prev {
            match get_temporal_prev(node_param) {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            }
        } else {
            match get_temporal_next(node_param) {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            }
        };
        let Ok(response) = self.storage.client().query(request).send().await else {
            return Vec::new();
        };
        parse_temporal_ids(&response, if prev { "prev" } else { "next" })
    }
}
