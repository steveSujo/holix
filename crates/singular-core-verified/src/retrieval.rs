use crate::coords::{validate_coordinate, Coordinate, Modality};

/// Metadata filter matching `SingularSpec.MetadataFilter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataFilterCore {
    pub required_asset_id: Option<u64>,
    pub required_modality: Option<Modality>,
    pub required_extractor: Option<u32>,
}

/// Candidate projection descriptor checked before token budget packing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateCore {
    pub asset_id: u64,
    pub modality: Modality,
    pub extractor_id: u32,
    pub coord: Coordinate,
    pub payload_len: u64,
    pub token_count: u32,
}

/// Retrieval query parameters matching `SingularSpec.RetrievalQuery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrievalQueryCore {
    pub filter: MetadataFilterCore,
    pub requested_depth: u32,
    pub max_token_budget: u32,
    pub discovery_mode: bool,
}

/// Summary of packed candidates and total token count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackSummary {
    pub selected_count: usize,
    pub total_tokens: u32,
}

/// Evaluates `MetadataFilterCore` against a candidate projection.
pub fn matches_filter(filter: MetadataFilterCore, cand: CandidateCore) -> bool {
    let asset_ok = match filter.required_asset_id {
        Some(req_id) => cand.asset_id == req_id,
        None => true,
    };
    let modality_ok = match filter.required_modality {
        Some(req_mod) => cand.modality == req_mod,
        None => true,
    };
    let extractor_ok = match filter.required_extractor {
        Some(req_ext) => cand.extractor_id == req_ext,
        None => true,
    };
    asset_ok && modality_ok && extractor_ok
}

/// Filters and packs valid candidates without exceeding `query.max_token_budget` or `out_indices.len()`.
pub fn pack_within_budget(
    candidates: &[CandidateCore],
    query: RetrievalQueryCore,
    out_indices: &mut [usize],
) -> Option<PackSummary> {
    let mut total_tokens: u32 = 0;
    let mut selected_count: usize = 0;
    let mut i: usize = 0;

    while i < candidates.len() {
        if selected_count >= out_indices.len() {
            break;
        }
        match candidates.get(i) {
            Some(cand) => {
                let valid = matches_filter(query.filter, *cand)
                    && validate_coordinate(cand.coord, cand.payload_len);
                if valid {
                    match total_tokens.checked_add(cand.token_count) {
                        Some(next_total) => {
                            if next_total <= query.max_token_budget {
                                match out_indices.get_mut(selected_count) {
                                    Some(slot) => {
                                        *slot = i;
                                        total_tokens = next_total;
                                        selected_count = selected_count.saturating_add(1);
                                    }
                                    None => break,
                                }
                            }
                        }
                        None => return None,
                    }
                }
            }
            None => break,
        }
        i = i.saturating_add(1);
    }

    Some(PackSummary {
        selected_count,
        total_tokens,
    })
}

/// Enforces `lazy_hydration_invariant` by blocking raw payload hydration during discovery mode.
pub fn allow_raw_hydration(discovery_mode: bool) -> bool {
    !discovery_mode
}

#[cfg(test)]
mod tests {
    use super::{
        allow_raw_hydration, matches_filter, pack_within_budget, CandidateCore,
        MetadataFilterCore, RetrievalQueryCore,
    };
    use crate::coords::{Coordinate, Modality};

    fn sample_cand(asset_id: u64, modality: Modality, token_count: u32) -> CandidateCore {
        CandidateCore {
            asset_id,
            modality,
            extractor_id: 1,
            coord: Coordinate::TextRange {
                start_char: 0,
                end_char: 10,
            },
            payload_len: 100,
            token_count,
        }
    }

    #[test]
    fn filter_rejects_before_budget_count() {
        let filter = MetadataFilterCore {
            required_asset_id: None,
            required_modality: Some(Modality::Pdf),
            required_extractor: None,
        };
        let query = RetrievalQueryCore {
            filter,
            requested_depth: 1,
            max_token_budget: 50,
            discovery_mode: true,
        };
        let cands = [
            sample_cand(1, Modality::Text, 60),
            sample_cand(2, Modality::Pdf, 50),
        ];
        if let Some(first_cand) = cands.first() {
            assert!(!matches_filter(filter, *first_cand));
        }
        let mut out = [0usize; 4];
        let summary = pack_within_budget(&cands, query, &mut out);
        assert!(summary.is_some());
        if let Some(s) = summary {
            assert_eq!(s.selected_count, 1);
            assert_eq!(s.total_tokens, 50);
            assert_eq!(out.first().copied(), Some(1));
        }
    }

    #[test]
    fn discovery_mode_blocks_raw_hydration() {
        assert!(!allow_raw_hydration(true));
        assert!(allow_raw_hydration(false));
    }
}
