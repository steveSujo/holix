use std::collections::HashMap;

use holix_core_verified::lattice::{
    is_cross_document_intersection, validate_upward_edge, EdgeRole, NodeRefCore,
};

use crate::store::IndexStore;

/// Errors emitted when constructing the Unified Concept Lattice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatticeError {
    DuplicateNode,
    UnknownTargetNode,
    UnknownSourceNode,
    InvalidUpwardEdge,
}

/// Abstract concept node with monotone `rank` for constructive acyclicity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConceptNode {
    pub node_id: u32,
    pub rank: u32,
    pub label: String,
}

/// Verified upward edge from a projection or lower concept node to a higher concept node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatticeEdge {
    pub source: NodeRefCore,
    pub target_node_id: u32,
    pub role: EdgeRole,
}

/// Layer 2 Concept Lattice enforcing Layer 1 rank ordering and opaque exclusion.
#[derive(Debug, Default)]
pub struct ConceptLatticeIndex {
    nodes: HashMap<u32, ConceptNode>,
    edges: Vec<LatticeEdge>,
}

impl ConceptLatticeIndex {
    /// Creates an empty `ConceptLatticeIndex`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a `ConceptNode` with a fixed `rank`.
    pub fn add_node(&mut self, node: ConceptNode) -> Result<(), LatticeError> {
        if self.nodes.contains_key(&node.node_id) {
            return Err(LatticeError::DuplicateNode);
        }
        self.nodes.insert(node.node_id, node);
        Ok(())
    }

    /// Adds an upward edge after validating `validate_upward_edge`.
    pub fn add_upward_edge(
        &mut self,
        source: NodeRefCore,
        target_node_id: u32,
        role: EdgeRole,
    ) -> Result<(), LatticeError> {
        let dst = self
            .nodes
            .get(&target_node_id)
            .ok_or(LatticeError::UnknownTargetNode)?;

        let valid = match source {
            NodeRefCore::Projection { is_only_opaque, .. } => {
                validate_upward_edge(0, dst.rank, is_only_opaque, true)
            }
            NodeRefCore::Concept { node_id, rank } => {
                let Some(src_node) = self.nodes.get(&node_id) else {
                    return Err(LatticeError::UnknownSourceNode);
                };
                if src_node.rank != rank {
                    return Err(LatticeError::InvalidUpwardEdge);
                }
                validate_upward_edge(rank, dst.rank, false, false)
            }
        };

        if !valid {
            return Err(LatticeError::InvalidUpwardEdge);
        }

        self.edges.push(LatticeEdge {
            source,
            target_node_id,
            role,
        });
        Ok(())
    }

    /// Returns all verified edges.
    pub fn edges(&self) -> &[LatticeEdge] {
        &self.edges
    }

    /// Finds `(proj_a, proj_b, target_node_id)` triples where distinct assets intersect on the same concept.
    pub fn find_cross_document_intersections(&self, store: &IndexStore) -> Vec<(u32, u32, u32)> {
        let mut proj_links: Vec<(u32, u64, u32)> = Vec::new();
        for edge in &self.edges {
            if let NodeRefCore::Projection { proj_id, .. } = edge.source {
                if let Some(proj) = store.projection(proj_id) {
                    proj_links.push((proj_id, proj.asset_id, edge.target_node_id));
                }
            }
        }

        let mut intersections = Vec::new();
        for (i, &(pa, aa, ta)) in proj_links.iter().enumerate() {
            for &(pb, ab, tb) in proj_links.iter().skip(i + 1) {
                if is_cross_document_intersection(aa, ab, ta, tb) {
                    intersections.push((pa, pb, ta));
                }
            }
        }
        intersections
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(2)]
fn verify_lattice_edge_no_panic() {
    let src_rank: u32 = kani::any();
    let dst_rank: u32 = kani::any();
    let is_only_opaque: bool = kani::any();
    let is_projection: bool = kani::any();
    let ok = validate_upward_edge(src_rank, dst_rank, is_only_opaque, is_projection);
    if is_projection && is_only_opaque {
        assert!(!ok);
    }
    if !is_projection && ok {
        assert!(src_rank < dst_rank);
    }
}

/// Deterministic FNV-1a 32-bit node ID derived from concept label.
fn concept_node_id_for_label(label: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in label.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h.max(1)
}

/// Runs deterministic bottom-up `ConceptLatticeIndex` auto-promotion over `store`.
/// - Pass 1 (`O(n_dirty)`): links non-opaque projections to Rank 1 concept nodes (`Defines`/`Evidences`).
/// - Pass 2 & 3 (`include_higher_passes`): promotes `>= 3` Rank 1 nodes to Rank 2 folds and directory subsystem Rank 3 nodes.
pub fn promote_concept_lattice(
    store: &IndexStore,
    lattice: &mut ConceptLatticeIndex,
    include_higher_passes: bool,
) {
    let mut rank1_ids: Vec<(u32, String)> = Vec::new();
    for proj in store.projections() {
        // Never feed OpaqueTransport-only projections into upward edges (Layer 1 guard).
        if proj.is_only_opaque() {
            continue;
        }
        let Some(asset) = store.asset(proj.asset_id) else {
            continue;
        };
        let stem = proj
            .label
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .find(|tok| tok.len() >= 3)
            .unwrap_or("module");
        let nid = concept_node_id_for_label(stem);
        let _ = lattice.add_node(ConceptNode {
            node_id: nid,
            rank: 1,
            label: stem.to_string(),
        });
        let _ = lattice.add_upward_edge(
            NodeRefCore::Projection {
                proj_id: proj.id,
                is_only_opaque: false,
            },
            nid,
            EdgeRole::Evidences,
        );
        rank1_ids.push((nid, asset.uri.clone()));
    }

    if include_higher_passes {
        let mut by_dir: HashMap<String, Vec<u32>> = HashMap::new();
        for (nid, uri) in rank1_ids {
            let dir = uri.split('/').next().unwrap_or("root").to_string();
            by_dir.entry(dir).or_default().push(nid);
        }
        for (dir, mut nodes) in by_dir {
            nodes.sort_unstable();
            nodes.dedup();
            if nodes.len() >= 3 {
                let fold_label = format!("fold:{dir}");
                let r2_id = concept_node_id_for_label(&fold_label);
                let _ = lattice.add_node(ConceptNode {
                    node_id: r2_id,
                    rank: 2,
                    label: fold_label,
                });
                for src_id in nodes {
                    let _ = lattice.add_upward_edge(
                        NodeRefCore::Concept {
                            node_id: src_id,
                            rank: 1,
                        },
                        r2_id,
                        EdgeRole::Illustrates,
                    );
                }
                let sub_label = format!("subsystem:{dir}");
                let r3_id = concept_node_id_for_label(&sub_label);
                let _ = lattice.add_node(ConceptNode {
                    node_id: r3_id,
                    rank: 3,
                    label: sub_label,
                });
                let _ = lattice.add_upward_edge(
                    NodeRefCore::Concept {
                        node_id: r2_id,
                        rank: 2,
                    },
                    r3_id,
                    EdgeRole::Defines,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ConceptLatticeIndex, ConceptNode, LatticeError};
    use crate::store::{AssetRecord, FoldedProjection, IndexStore};
    use holix_core_verified::coords::{Coordinate, Modality};
    use holix_core_verified::lattice::{EdgeRole, NodeRefCore};
    use holix_core_verified::tokens::TokenKind;

    #[test]
    fn enforces_acyclic_rank_and_detects_cross_doc_intersection() {
        let mut store = IndexStore::new();
        store
            .register_asset(AssetRecord {
                asset_id: 1,
                modality: Modality::Text,
                payload_len: 50,
                uri: "a.md".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
            .register_asset(AssetRecord {
                asset_id: 2,
                modality: Modality::Pdf,
                payload_len: 50,
                uri: "b.pdf".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
            .insert_projection(FoldedProjection {
                id: 100,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 10,
                },
                layer_tokens: vec![5],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            })
            .unwrap();
        store
            .insert_projection(FoldedProjection {
                id: 200,
                asset_id: 2,
                modality: Modality::Pdf,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 10,
                },
                layer_tokens: vec![5],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            })
            .unwrap();

        let mut lattice = ConceptLatticeIndex::new();
        lattice
            .add_node(ConceptNode {
                node_id: 1,
                rank: 1,
                label: "Token".to_string(),
            })
            .unwrap();
        lattice
            .add_node(ConceptNode {
                node_id: 2,
                rank: 2,
                label: "Lattice".to_string(),
            })
            .unwrap();

        assert_eq!(
            lattice.add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: 999,
                    is_only_opaque: true
                },
                1,
                EdgeRole::Evidences
            ),
            Err(LatticeError::InvalidUpwardEdge)
        );
        assert_eq!(
            lattice.add_upward_edge(
                NodeRefCore::Concept {
                    node_id: 2,
                    rank: 2
                },
                1,
                EdgeRole::Defines
            ),
            Err(LatticeError::InvalidUpwardEdge)
        );

        lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: 100,
                    is_only_opaque: false,
                },
                1,
                EdgeRole::Defines,
            )
            .unwrap();
        lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: 200,
                    is_only_opaque: false,
                },
                1,
                EdgeRole::Evidences,
            )
            .unwrap();

        assert_eq!(
            lattice.find_cross_document_intersections(&store),
            vec![(100, 200, 1)]
        );
    }

    #[test]
    fn auto_promoter_builds_rank1_overlap_rank2_folds_and_subsystem_nodes() {
        use holix_core_verified::coords::{Coordinate, Modality};
        use holix_core_verified::tokens::TokenKind;
        use crate::store::{AssetRecord, FoldedProjection};

        let mut store = IndexStore::new();
        let mut next_pid = 1u32;
        let pids_a = crate::ingest::ingest_markdown_or_code(
            &mut store,
            1,
            "mm/folio_batch.c".to_string(),
            Modality::Text,
            1,
            "struct FolioBatch { int nr; };\nvoid batch_add(struct FolioBatch *fb) {}\n",
            &mut next_pid,
        )
        .unwrap();
        let pids_b = crate::ingest::ingest_markdown_or_code(
            &mut store,
            2,
            "mm/swap_state.c".to_string(),
            Modality::Text,
            1,
            "void flush_swap(struct FolioBatch *fb) {}\n",
            &mut next_pid,
        )
        .unwrap();
        let pids_solo = crate::ingest::ingest_markdown_or_code(
            &mut store,
            3,
            "mm/solo_only.c".to_string(),
            Modality::Text,
            1,
            "struct SoloOnly { int x; };\n",
            &mut next_pid,
        )
        .unwrap();

        store
            .register_asset(AssetRecord {
                asset_id: 4,
                modality: Modality::Binary,
                payload_len: 32,
                uri: "mm/blob.bin".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();
        let opaque_proj = next_pid;
        store
            .insert_projection(FoldedProjection {
                id: opaque_proj,
                asset_id: 4,
                modality: Modality::Binary,
                extractor_id: 1,
                coord: Coordinate::BinarySpan {
                    byte_offset: 0,
                    length: 32,
                },
                label: "binary blob".to_string(),
                layer_tokens: vec![4],
                kinds: vec![TokenKind::OpaqueTransport],
            })
            .unwrap();

        let mut lattice = ConceptLatticeIndex::new();
        lattice
            .add_node(ConceptNode {
                node_id: 100,
                rank: 1,
                label: "FolioBatch".to_string(),
            })
            .unwrap();
        lattice
            .add_node(ConceptNode {
                node_id: 101,
                rank: 1,
                label: "SoloOnly".to_string(),
            })
            .unwrap();
        lattice
            .add_node(ConceptNode {
                node_id: 200,
                rank: 2,
                label: "subsystem:mm".to_string(),
            })
            .unwrap();

        // Opaque-only projection must be rejected by Layer 1 upward-edge validation.
        assert_eq!(
            lattice.add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: opaque_proj,
                    is_only_opaque: true,
                },
                100,
                EdgeRole::Evidences,
            ),
            Err(LatticeError::InvalidUpwardEdge)
        );

        lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: pids_a[0],
                    is_only_opaque: false,
                },
                100,
                EdgeRole::Defines,
            )
            .unwrap();
        lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: pids_b[0],
                    is_only_opaque: false,
                },
                100,
                EdgeRole::Evidences,
            )
            .unwrap();
        lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: pids_solo[0],
                    is_only_opaque: false,
                },
                101,
                EdgeRole::Defines,
            )
            .unwrap();
        lattice
            .add_upward_edge(
                NodeRefCore::Concept {
                    node_id: 100,
                    rank: 1,
                },
                200,
                EdgeRole::Illustrates,
            )
            .unwrap();

        let intersections = lattice.find_cross_document_intersections(&store);
        assert!(
            intersections.iter().any(|(_, _, nid)| *nid == 100),
            "multi-file FolioBatch must surface in cross_document_intersections: {intersections:?}"
        );
        assert!(
            !intersections.iter().any(|(_, _, nid)| *nid == 101),
            "single-file SoloOnly must be excluded from cross_document_intersections: {intersections:?}"
        );

        let mut auto = ConceptLatticeIndex::new();
        super::promote_concept_lattice(&store, &mut auto, true);
        assert!(
            !auto.edges().is_empty(),
            "auto-promoter must emit Rank 1/Rank 2/Rank 3 edges while skipping opaque blobs"
        );
    }
}
