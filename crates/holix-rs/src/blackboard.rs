use holix_core_verified::retrieval::{
    allow_raw_hydration, pack_within_budget, PackSummary, RetrievalQueryCore,
};

use crate::store::{FoldedProjection, IndexStore};

/// Budget-bounded retrieval result enforcing lazy hydration in discovery mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievalBundle {
    pub summary: PackSummary,
    pub projections: Vec<FoldedProjection>,
    pub raw_hydration_allowed: bool,
}

/// Runs metadata-filtered, token-budgeted retrieval over `store`.
pub fn retrieve_context(
    store: &IndexStore,
    query: RetrievalQueryCore,
    max_results: usize,
) -> Option<RetrievalBundle> {
    retrieve_context_filtered(store, query, max_results, None)
}

/// Runs metadata-filtered, optional text-query-filtered, token-budgeted retrieval over `store`.
pub fn retrieve_context_filtered(
    store: &IndexStore,
    query: RetrievalQueryCore,
    max_results: usize,
    text_query: Option<&str>,
) -> Option<RetrievalBundle> {
    retrieve_context_with_tags(
        store,
        query,
        max_results,
        text_query,
        &std::collections::BTreeMap::new(),
    )
}

/// Runs metadata-filtered, text-query-filtered, and tag-filtered token-budgeted retrieval over `store`.
pub fn retrieve_context_with_tags(
    store: &IndexStore,
    query: RetrievalQueryCore,
    max_results: usize,
    text_query: Option<&str>,
    required_tags: &std::collections::BTreeMap<String, String>,
) -> Option<RetrievalBundle> {
    if max_results == 0 {
        return None;
    }
    let mut pairs = store.candidates_matching_for_asset(
        query.filter.required_asset_id,
        query.requested_depth as usize,
        text_query,
    );
    if !required_tags.is_empty() {
        pairs.retain(|(_, cand)| {
            store.asset(cand.asset_id).is_some_and(|asset| {
                required_tags
                    .iter()
                    .all(|(k, v)| asset.tags.get(k) == Some(v))
            })
        });
    }
    let cands: Vec<_> = pairs.iter().map(|(_, c)| *c).collect();
    let mut out_indices = vec![0usize; max_results];
    let summary = pack_within_budget(&cands, query, &mut out_indices)?;

    let mut projections = Vec::with_capacity(summary.selected_count);
    for &idx in out_indices.iter().take(summary.selected_count) {
        let &(proj_id, _) = pairs.get(idx)?;
        if let Some(proj) = store.projection(proj_id) {
            projections.push(proj.clone());
        }
    }

    Some(RetrievalBundle {
        summary,
        projections,
        raw_hydration_allowed: allow_raw_hydration(query.discovery_mode),
    })
}

/// Packs pre-selected `candidate_ids` (e.g. from SQLite FTS5) in `O(k)` without scanning `store`.
pub fn retrieve_context_from_ids(
    store: &IndexStore,
    query: RetrievalQueryCore,
    max_results: usize,
    candidate_ids: &[u32],
    required_tags: &std::collections::BTreeMap<String, String>,
) -> Option<RetrievalBundle> {
    if max_results == 0 {
        return None;
    }
    let mut pairs = Vec::with_capacity(candidate_ids.len());
    for &pid in candidate_ids {
        let Some(cand) = store.candidate_for_projection(pid, query.requested_depth as usize) else {
            continue;
        };
        if !required_tags.is_empty() {
            let tag_ok = store.asset(cand.asset_id).is_some_and(|asset| {
                required_tags
                    .iter()
                    .all(|(k, v)| asset.tags.get(k) == Some(v))
            });
            if !tag_ok {
                continue;
            }
        }
        pairs.push((pid, cand));
    }
    let cands: Vec<_> = pairs.iter().map(|(_, c)| *c).collect();
    let mut out_indices = vec![0usize; max_results];
    let summary = pack_within_budget(&cands, query, &mut out_indices)?;

    let mut projections = Vec::with_capacity(summary.selected_count);
    for &idx in out_indices.iter().take(summary.selected_count) {
        let &(proj_id, _) = pairs.get(idx)?;
        if let Some(proj) = store.projection(proj_id) {
            projections.push(proj.clone());
        }
    }

    Some(RetrievalBundle {
        summary,
        projections,
        raw_hydration_allowed: allow_raw_hydration(query.discovery_mode),
    })
}

/// Runs hybrid lexical + semantic RRF retrieval over `store` and `router`, then packs via Layer 1.
#[cfg(feature = "semantic")]
pub fn retrieve_context_hybrid(
    store: &IndexStore,
    router: &dyn crate::semantic::VectorRouter,
    embedder: &dyn crate::semantic::Embedder,
    query: RetrievalQueryCore,
    max_results: usize,
    text_query: &str,
    required_tags: &std::collections::BTreeMap<String, String>,
) -> Option<RetrievalBundle> {
    if max_results == 0 {
        return None;
    }
    let lexical_pairs = store.candidates_matching_for_asset(
        query.filter.required_asset_id,
        query.requested_depth as usize,
        Some(text_query),
    );
    let lexical_ids: Vec<u32> = lexical_pairs.iter().map(|(pid, _)| *pid).collect();
    retrieve_context_hybrid_with_lexical(
        store,
        router,
        embedder,
        query,
        max_results,
        text_query,
        &lexical_ids,
        required_tags,
    )
}

/// Runs hybrid lexical + semantic RRF retrieval using pre-computed `lexical_ids` (e.g. from FTS5).
#[cfg(feature = "semantic")]
#[allow(clippy::too_many_arguments)]
pub fn retrieve_context_hybrid_with_lexical(
    store: &IndexStore,
    router: &dyn crate::semantic::VectorRouter,
    embedder: &dyn crate::semantic::Embedder,
    query: RetrievalQueryCore,
    max_results: usize,
    text_query: &str,
    lexical_ids: &[u32],
    required_tags: &std::collections::BTreeMap<String, String>,
) -> Option<RetrievalBundle> {
    if max_results == 0 {
        return None;
    }

    let vec_hits: Vec<(u32, f32)> = embedder
        .embed(text_query)
        .ok()
        .and_then(|qvec| {
            router
                .search_kinds(&qvec, max_results.saturating_mul(4), &[crate::semantic::SemanticKind::Fold])
                .ok()
        })
        .map(|hits| {
            hits.into_iter()
                .filter_map(|(sid, dist)| u32::try_from(sid.local_id()).ok().map(|pid| (pid, dist)))
                .collect()
        })
        .unwrap_or_default();

    retrieve_context_hybrid_with_resolved_vec(store, query, max_results, lexical_ids, &vec_hits, required_tags)
}

/// Hybrid retrieval fusing `lexical_ids` and pre-resolved `(proj_id, dist)` `vec_hits` via RRF.
#[cfg(feature = "orion-mem")]
pub fn retrieve_context_hybrid_with_resolved_vec(
    store: &IndexStore,
    query: RetrievalQueryCore,
    max_results: usize,
    lexical_ids: &[u32],
    vec_hits: &[(u32, f32)],
    required_tags: &std::collections::BTreeMap<String, String>,
) -> Option<RetrievalBundle> {
    if max_results == 0 {
        return None;
    }

    let fused_ids = if lexical_ids.is_empty() {
        crate::semantic::reciprocal_rank_fusion(lexical_ids, vec_hits, 60.0)
    } else {
        let lex_set: std::collections::HashSet<u32> = lexical_ids.iter().copied().collect();
        let scoped_vec: Vec<(u32, f32)> = vec_hits
            .iter()
            .copied()
            .filter(|(pid, _)| lex_set.contains(pid))
            .collect();
        crate::semantic::reciprocal_rank_fusion(lexical_ids, &scoped_vec, 60.0)
    };

    let mut pairs = Vec::new();
    for pid in fused_ids {
        if let Some(cand) = store.candidate_for_projection(pid, query.requested_depth as usize) {
            if cand.token_count == 0 || cand.token_count > query.max_token_budget {
                continue;
            }
            if !required_tags.is_empty() {
                let tag_ok = store.asset(cand.asset_id).is_some_and(|asset| {
                    required_tags
                        .iter()
                        .all(|(k, v)| asset.tags.get(k) == Some(v))
                });
                if !tag_ok {
                    continue;
                }
            }
            pairs.push((pid, cand));
        }
    }

    let cands: Vec<_> = pairs.iter().map(|(_, c)| *c).collect();
    let mut out_indices = vec![0usize; max_results];
    let summary = pack_within_budget(&cands, query, &mut out_indices)?;

    let mut projections = Vec::with_capacity(summary.selected_count);
    for &idx in out_indices.iter().take(summary.selected_count) {
        let &(proj_id, _) = pairs.get(idx)?;
        if let Some(proj) = store.projection(proj_id) {
            projections.push(proj.clone());
        }
    }

    Some(RetrievalBundle {
        summary,
        projections,
        raw_hydration_allowed: allow_raw_hydration(query.discovery_mode),
    })
}

/// Typed agent observation posted to the shared discovery Blackboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlackboardEntry {
    pub author: String,
    pub concept_node_id: Option<u32>,
    pub asset_id: Option<u64>,
    pub summary: String,
    pub evidence_proj_ids: Vec<u32>,
}

/// Shared discovery blackboard for multi-agent hypotheses and projection evidence.
#[derive(Debug, Default)]
pub struct Blackboard {
    entries: Vec<BlackboardEntry>,
}

impl Blackboard {
    /// Creates an empty `Blackboard`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a new observation to the blackboard.
    pub fn post(&mut self, entry: BlackboardEntry) {
        self.entries.push(entry);
    }

    /// Returns all posted entries.
    pub fn entries(&self) -> &[BlackboardEntry] {
        &self.entries
    }

    /// Filters entries referencing `concept_node_id`.
    pub fn by_concept(&self, concept_node_id: u32) -> Vec<&BlackboardEntry> {
        self.entries
            .iter()
            .filter(|e| e.concept_node_id == Some(concept_node_id))
            .collect()
    }

    /// Filters entries referencing `asset_id`.
    pub fn by_asset(&self, asset_id: u64) -> Vec<&BlackboardEntry> {
        self.entries
            .iter()
            .filter(|e| e.asset_id == Some(asset_id))
            .collect()
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(5)]
fn verify_blackboard_budget_no_panic() {
    use holix_core_verified::coords::{Coordinate, Modality};
    use holix_core_verified::retrieval::{CandidateCore, MetadataFilterCore};

    let c0 = CandidateCore {
        asset_id: kani::any(),
        modality: Modality::Text,
        extractor_id: kani::any(),
        coord: Coordinate::TextRange {
            start_char: 0,
            end_char: 4,
        },
        payload_len: 10,
        token_count: kani::any(),
    };
    let c1 = CandidateCore {
        asset_id: kani::any(),
        modality: Modality::Pdf,
        extractor_id: kani::any(),
        coord: Coordinate::TextRange {
            start_char: 0,
            end_char: 4,
        },
        payload_len: 10,
        token_count: kani::any(),
    };
    let cands = [c0, c1];
    let query = RetrievalQueryCore {
        filter: MetadataFilterCore {
            required_asset_id: None,
            required_modality: None,
            required_extractor: None,
        },
        requested_depth: 1,
        max_token_budget: kani::any(),
        discovery_mode: kani::any(),
    };
    let mut out = [0usize; 2];
    if let Some(summary) = pack_within_budget(&cands, query, &mut out) {
        assert!(summary.total_tokens <= query.max_token_budget);
        assert!(summary.selected_count <= out.len());
    }
    if query.discovery_mode {
        assert!(!allow_raw_hydration(query.discovery_mode));
    }
}

#[cfg(test)]
mod tests {
    use super::{retrieve_context, Blackboard, BlackboardEntry};
    use crate::store::{AssetRecord, FoldedProjection, IndexStore};
    use holix_core_verified::coords::{Coordinate, Modality};
    use holix_core_verified::retrieval::{MetadataFilterCore, RetrievalQueryCore};
    use holix_core_verified::tokens::TokenKind;

    #[test]
    fn packs_budgeted_context_and_blocks_discovery_hydration() {
        let mut store = IndexStore::new();
        store
            .register_asset(AssetRecord {
                asset_id: 1,
                modality: Modality::Text,
                payload_len: 64,
                uri: "src/lib.rs".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
            .insert_projection(FoldedProjection {
                id: 10,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 20,
                },
                layer_tokens: vec![30, 50],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            })
            .unwrap();
        store
            .insert_projection(FoldedProjection {
                id: 11,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 20,
                    end_char: 40,
                },
                layer_tokens: vec![40, 50],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            })
            .unwrap();

        let bundle = retrieve_context(
            &store,
            RetrievalQueryCore {
                filter: MetadataFilterCore {
                    required_asset_id: Some(1),
                    required_modality: Some(Modality::Text),
                    required_extractor: None,
                },
                requested_depth: 1,
                max_token_budget: 50,
                discovery_mode: true,
            },
            4,
        )
        .unwrap();

        assert!(!bundle.raw_hydration_allowed);
        assert_eq!(bundle.summary.selected_count, 1);
        assert_eq!(bundle.summary.total_tokens, 30);

        let mut bb = Blackboard::new();
        bb.post(BlackboardEntry {
            author: "agent-a".to_string(),
            concept_node_id: Some(7),
            asset_id: Some(1),
            summary: "Verified budget fit".to_string(),
            evidence_proj_ids: vec![10],
        });
        assert_eq!(bb.by_concept(7).len(), 1);
        assert_eq!(bb.by_asset(1).len(), 1);
    }
}
