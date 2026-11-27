/// Semantic relation role matching `SingularSpec.EdgeRole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeRole {
    Defines,
    Overrides,
    Illustrates,
    Evidences,
}

/// Source reference matching `SingularSpec.NodeRef`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRefCore {
    Projection { proj_id: u32, is_only_opaque: bool },
    Concept { node_id: u32, rank: u32 },
}

/// Upward edge descriptor matching `SingularSpec.UpwardEdge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpwardEdgeCore {
    pub source: NodeRefCore,
    pub target_node_id: u32,
    pub dst_rank: u32,
    pub role: EdgeRole,
}

/// Enforces `opaque_exclusion` for projections and strict `src_rank < dst_rank` for concept edges.
pub fn validate_upward_edge(
    src_rank: u32,
    dst_rank: u32,
    is_only_opaque: bool,
    is_projection: bool,
) -> bool {
    if is_projection {
        !is_only_opaque
    } else {
        src_rank < dst_rank
    }
}

/// Checks whether two projections from distinct assets converge on the same concept node.
pub fn is_cross_document_intersection(
    asset_a: u64,
    asset_b: u64,
    target_a: u32,
    target_b: u32,
) -> bool {
    asset_a != asset_b && target_a == target_b
}

#[cfg(test)]
mod tests {
    use super::{is_cross_document_intersection, validate_upward_edge};

    #[test]
    fn rejects_self_loop_and_decreasing_rank() {
        assert!(!validate_upward_edge(5, 5, false, false));
        assert!(!validate_upward_edge(6, 5, false, false));
        assert!(validate_upward_edge(4, 5, false, false));
    }

    #[test]
    fn rejects_opaque_projection_edge() {
        assert!(!validate_upward_edge(0, 1, true, true));
        assert!(validate_upward_edge(0, 1, false, true));
    }

    #[test]
    fn detects_distinct_asset_intersection() {
        assert!(is_cross_document_intersection(1, 2, 42, 42));
        assert!(!is_cross_document_intersection(1, 1, 42, 42));
        assert!(!is_cross_document_intersection(1, 2, 42, 43));
    }
}
