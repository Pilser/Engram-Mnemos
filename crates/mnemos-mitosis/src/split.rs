//! The mitosis workhorse: HDBSCAN clusters, one split decision, LLM names.

use crate::decision::{self, ClusterView, SplitAction};
use crate::naming::name_cluster;
use crate::queries::{
    connect_abstracts_to_edge, connect_recalls_edge, connect_spawned_from_edge,
    create_child_concept, drop_abstracts_to_edge, drop_recalls_edge,
    get_engrams_recalling_concept_with_embeddings, parse_node_id, response_rows,
    set_concept_source_count, storage_error, to_i64,
};
use crate::MitosisSplitter;
use chrono::Utc;
use mnemos_core::{compute_centroid, ConceptId, EngramId, Result};
use mnemos_storage::Storage;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Outcome of one mitosis split.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MitosisReport {
    /// The parent concept that was split.
    pub concept_id: ConceptId,
    /// Number of child concepts created.
    pub children_created: u64,
    /// Number of engrams reassigned to children.
    pub reassigned: u64,
    /// Number of engrams that stayed with the parent (noise / not accepted).
    pub noise_kept: u64,
}

/// Engram row returned by `get_engrams_recalling_concept_with_embeddings`.
#[derive(Debug, Deserialize)]
struct EngramWithEmbedding {
    #[serde(rename = "$id")]
    id: EngramId,
    episode_raw: String,
    embedding: Vec<f32>,
}

impl MitosisSplitter {
    /// Split one overloaded concept into child concepts.
    ///
    /// Steps:
    /// 1. Fetch engrams recalling `concept_id` (with embeddings + `episode_raw`).
    /// 2. Cluster embeddings via HDBSCAN (unchanged).
    /// 3. Hand each cluster's size and a few snippets to ONE `concept_split`
    ///    decision. `merge`/`keep` create no children; `split` accepts up to
    ///    `max_children`. Without a gateway the size/rank heuristic runs.
    /// 4. Per accepted cluster: LLM-name it, create child `Concept`, link
    ///    `SpawnedFrom`, reassign `Recalls` + `AbstractsTo` edges.
    /// 5. Store centroid embeddings and update `source_counts`.
    ///
    /// # Errors
    ///
    /// Returns `MnemosError::Storage` when any HelixDB request fails.
    pub async fn split_concept(
        &self,
        storage: &Storage,
        concept_id: u64,
        parent_name: &str,
        min_cluster_size: usize,
        max_children: usize,
    ) -> Result<MitosisReport> {
        let outcome = self
            .split_concept_inner(storage, concept_id, parent_name, min_cluster_size, max_children)
            .await;
        let (ok, detail) = match &outcome {
            Ok(report) => (
                true,
                format!(
                    "children={} reassigned={} noise={}",
                    report.children_created, report.reassigned, report.noise_kept
                ),
            ),
            Err(e) => (false, e.to_string()),
        };
        mnemos_telemetry::global().record("mnemos-mitosis", "split_concept", ok, &detail);
        outcome
    }

    /// Inner workhorse (telemetry wraps at [`Self::split_concept`]).
    async fn split_concept_inner(
        &self,
        storage: &Storage,
        concept_id: u64,
        parent_name: &str,
        min_cluster_size: usize,
        max_children: usize,
    ) -> Result<MitosisReport> {
        let concept_i64 = to_i64(concept_id)?;

        // 1. Fetch engrams recalling this concept.
        let request = get_engrams_recalling_concept_with_embeddings(concept_i64)
            .map_err(storage_error)?;
        let response: serde_json::Value = storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let engrams: Vec<EngramWithEmbedding> = response_rows(&response, "engrams");
        // Prove real vectors arrived from the DB (not empty/default rows).
        let dim = engrams.first().map(|e| e.embedding.len()).unwrap_or(0);
        mnemos_telemetry::global().record(
            "mnemos-mitosis",
            "fetch_engrams",
            true,
            &format!("concept={concept_id} engrams={} dim={dim}", engrams.len()),
        );

        if engrams.len() < 2 {
            return Ok(MitosisReport {
                concept_id,
                children_created: 0,
                reassigned: 0,
                noise_kept: 0,
            });
        }

        // 2. Cluster embeddings (math, not a decision).
        let embeddings: Vec<Vec<f32>> = engrams.iter().map(|e| e.embedding.clone()).collect();
        let labels = Self::cluster_embeddings(&embeddings, min_cluster_size);
        mnemos_telemetry::global().record(
            "mnemos-mitosis",
            "cluster",
            true,
            &format!(
                "concept={concept_id} points={} distinct_labels={}",
                labels.len(),
                {
                    let mut s = std::collections::HashSet::new();
                    for l in &labels {
                        s.insert(*l);
                    }
                    s.len()
                }
            ),
        );

        // 3. Group engrams by cluster label; noise (-1) stays with parent.
        let mut cluster_map: HashMap<i64, Vec<usize>> = HashMap::new();
        for (i, &label) in labels.iter().enumerate() {
            cluster_map.entry(label).or_default().push(i);
        }
        let noise_indices = cluster_map.remove(&-1).unwrap_or_default();

        // Edge case: 0 or 1 clusters → no split needed.
        if cluster_map.len() <= 1 {
            return Ok(MitosisReport {
                concept_id,
                children_created: 0,
                reassigned: 0,
                noise_kept: noise_indices.len() as u64,
            });
        }

        // Size-ordered cluster ids (ties broken by label for determinism).
        let mut cluster_sizes: Vec<(i64, usize)> = cluster_map
            .iter()
            .map(|(k, v)| (*k, v.len()))
            .collect();
        cluster_sizes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let ordered: Vec<i64> = cluster_sizes.iter().map(|(id, _)| *id).collect();

        // 4. ONE decision over all clusters, with meaning not just counts.
        let accepted: Vec<i64> = match &self.gateway {
            Some(gateway) => {
                let views: Vec<ClusterView> = ordered
                    .iter()
                    .map(|cluster_id| {
                        let members = &cluster_map[cluster_id];
                        ClusterView {
                            size: members.len(),
                            snippets: members
                                .iter()
                                .take(3)
                                .map(|&i| engrams[i].episode_raw.clone())
                                .collect(),
                        }
                    })
                    .collect();
                match decision::decide(gateway, parent_name, &views).await {
                    Some(action) => decision::accepted_clusters(action, &ordered, max_children),
                    None => {
                        mnemos_telemetry::global().record(
                            "mnemos-mitosis",
                            "concept_split.degraded",
                            false,
                            "gateway unavailable; using size/rank fallback",
                        );
                        // Degraded: today's size/rank heuristic, unchanged.
                        ordered.iter().take(max_children).copied().collect()
                    }
                }
            }
            None => ordered.iter().take(max_children).copied().collect(),
        };

        let accepted_set: HashSet<i64> = accepted.iter().copied().collect();
        if accepted_set.is_empty() {
            // merge / keep: every engram stays with the parent.
            return Ok(MitosisReport {
                concept_id,
                children_created: 0,
                reassigned: 0,
                noise_kept: engrams.len() as u64,
            });
        }

        let formation_date = Utc::now().to_rfc3339();
        let mut children_created = 0_u64;
        let mut reassigned = 0_u64;

        // Only accepted clusters get a name (an LLM call).
        for (rank, cluster_id) in accepted.iter().enumerate() {
            let member_indices = &cluster_map[cluster_id];
            let cluster_size = member_indices.len() as i64;

            // Snippets for the LLM naming prompt.
            let snippets: Vec<String> = member_indices
                .iter()
                .map(|&i| engrams[i].episode_raw.clone())
                .collect();

            let child_name = name_cluster(&*self.llm, parent_name, &snippets, rank + 1).await;

            // Centroid of the cluster's embeddings.
            let centroid = compute_centroid(
                &member_indices
                    .iter()
                    .map(|&i| engrams[i].embedding.clone())
                    .collect::<Vec<_>>(),
            );

            // Create child concept (with centroid embedding).
            let child_request = create_child_concept(
                child_name,
                0.8,
                formation_date.clone(),
                cluster_size,
                centroid,
            )
            .map_err(storage_error)?;
            let child_response: serde_json::Value = storage
                .client()
                .query(child_request)
                .send()
                .await
                .map_err(storage_error)?;
            let child_id = parse_node_id(&child_response)?;

            // SpawnedFrom edge: parent → child.
            let spawned_request =
                connect_spawned_from_edge(concept_i64, to_i64(child_id)?).map_err(storage_error)?;
            let _: serde_json::Value = storage
                .client()
                .query(spawned_request)
                .send()
                .await
                .map_err(storage_error)?;

            // Reassign edges for each engram in this cluster.
            for &member_idx in member_indices {
                let engram_i64 = to_i64(engrams[member_idx].id)?;

                // Drop old edges to parent.
                let drop_recalls =
                    drop_recalls_edge(engram_i64, concept_i64).map_err(storage_error)?;
                let _: serde_json::Value = storage
                    .client()
                    .query(drop_recalls)
                    .send()
                    .await
                    .map_err(storage_error)?;

                let drop_abstracts =
                    drop_abstracts_to_edge(engram_i64, concept_i64).map_err(storage_error)?;
                let _: serde_json::Value = storage
                    .client()
                    .query(drop_abstracts)
                    .send()
                    .await
                    .map_err(storage_error)?;

                // Create new edges to child.
                let add_recalls =
                    connect_recalls_edge(engram_i64, to_i64(child_id)?).map_err(storage_error)?;
                let _: serde_json::Value = storage
                    .client()
                    .query(add_recalls)
                    .send()
                    .await
                    .map_err(storage_error)?;

                let add_abstracts =
                    connect_abstracts_to_edge(engram_i64, to_i64(child_id)?).map_err(storage_error)?;
                let _: serde_json::Value = storage
                    .client()
                    .query(add_abstracts)
                    .send()
                    .await
                    .map_err(storage_error)?;

                reassigned += 1;
            }

            children_created += 1;
        }

        // Parent source_count = noise + every cluster the decision did not accept.
        let unaccepted_count: i64 = cluster_sizes
            .iter()
            .filter(|(id, _)| !accepted_set.contains(id))
            .map(|(_, size)| *size as i64)
            .sum();
        let noise_count = noise_indices.len() as i64 + unaccepted_count;
        let set_parent =
            set_concept_source_count(concept_i64, noise_count).map_err(storage_error)?;
        let _: serde_json::Value = storage
            .client()
            .query(set_parent)
            .send()
            .await
            .map_err(storage_error)?;

        Ok(MitosisReport {
            concept_id,
            children_created,
            reassigned,
            noise_kept: noise_count as u64,
        })
    }
}

/// Keep the debug assertion of the decision vocabulary referenced: `merge`
/// and `keep` deliberately create no children.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_and_keep_never_produce_children() {
        assert_eq!(decision::accepted_clusters(SplitAction::Merge, &[0, 1], 5).len(), 0);
        assert_eq!(decision::accepted_clusters(SplitAction::Keep, &[0, 1], 5).len(), 0);
    }
}
