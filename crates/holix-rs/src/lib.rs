//! Local-first context-folding runtime for `holix`.
//!
//! `holix-rs` defaults to a zero-FS, `wasm32`-compatible core and layers
//! SQLite WAL/`FTS5` persistence (`sqlite`), `orion-vdb` HNSW routing
//! (`orion-mem`, `semantic`), `m2v` embeddings (`m2v`, `m2v-par`), and
//! filesystem stores (`fs-store`) behind Cargo feature flags.

pub mod ast_queries;
pub mod blackboard;
pub mod hydrate;
pub mod ingest;
pub mod lattice_index;
pub mod persist;
pub mod prose;
#[cfg(feature = "lean")]
pub mod slicers;
#[cfg(feature = "semantic")]
pub mod semantic;
pub mod store;
#[cfg(feature = "fs-store")]
pub mod store_manager;

use holix_core_verified::checked_span_end;
#[cfg(feature = "fs-store")]
pub use hydrate::{hydrate_projection, FsBlobSource};
pub use hydrate::{
    hash_bytes_64, hydrate_projection_utf8_with_source, hydrate_projection_with_source, BlobSource,
    HydrateError, MemoryBlobSource, DEFAULT_MAX_HYDRATE_BYTES,
};
pub use ingest::ingest_bytes;
pub use store::{DefaultTextSlicer, DeltaStats, SliceSpec, Slicer};
#[cfg(feature = "sqlite")]
pub use persist::{search_fts, FtsHit};
use holix_core_verified::retrieval::RetrievalQueryCore;

use crate::blackboard::{retrieve_context, Blackboard, RetrievalBundle};
use crate::lattice_index::ConceptLatticeIndex;
use crate::store::IndexStore;

/// Top-level error type for `holix-rs` with feature-gated backend variants.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolixError {
    InvalidInput(String),
    StaleProjection(String),
    InvalidUtf8(String),
    Hydrate(HydrateError),
    Ingest(ingest::IngestError),
    Lattice(lattice_index::LatticeError),
    Store(store::StoreError),
    #[cfg(feature = "fs-store")]
    Io(String),
    #[cfg(feature = "fs-store")]
    StoreManager(store_manager::StoreError),
    #[cfg(feature = "sqlite")]
    Sqlite(String),
    #[cfg(feature = "orion-mem")]
    Orion(String),
    #[cfg(feature = "m2v")]
    M2v(String),
}

impl std::fmt::Display for HolixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::StaleProjection(msg) => write!(f, "stale projection: {msg}"),
            Self::InvalidUtf8(msg) => write!(f, "invalid UTF-8: {msg}"),
            Self::Hydrate(e) => write!(f, "hydrate error: {e:?}"),
            Self::Ingest(e) => write!(f, "ingest error: {e:?}"),
            Self::Lattice(e) => write!(f, "lattice error: {e:?}"),
            Self::Store(e) => write!(f, "store error: {e:?}"),
            #[cfg(feature = "fs-store")]
            Self::Io(msg) => write!(f, "io error: {msg}"),
            #[cfg(feature = "fs-store")]
            Self::StoreManager(e) => write!(f, "{e}"),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(msg) => write!(f, "sqlite error: {msg}"),
            #[cfg(feature = "orion-mem")]
            Self::Orion(msg) => write!(f, "orion error: {msg}"),
            #[cfg(feature = "m2v")]
            Self::M2v(msg) => write!(f, "m2v error: {msg}"),
        }
    }
}

impl std::error::Error for HolixError {}

impl From<HydrateError> for HolixError {
    fn from(err: HydrateError) -> Self {
        Self::Hydrate(err)
    }
}

impl From<ingest::IngestError> for HolixError {
    fn from(err: ingest::IngestError) -> Self {
        Self::Ingest(err)
    }
}

impl From<lattice_index::LatticeError> for HolixError {
    fn from(err: lattice_index::LatticeError) -> Self {
        Self::Lattice(err)
    }
}

impl From<store::StoreError> for HolixError {
    fn from(err: store::StoreError) -> Self {
        Self::Store(err)
    }
}

#[cfg(feature = "fs-store")]
impl From<store_manager::StoreError> for HolixError {
    fn from(err: store_manager::StoreError) -> Self {
        Self::StoreManager(err)
    }
}

/// Unified Layer 2 index runtime combining the asset store, concept lattice, and discovery blackboard.
#[derive(Debug, Default)]
pub struct HolixRuntime {
    pub store: IndexStore,
    pub lattice: ConceptLatticeIndex,
    pub blackboard: Blackboard,
    next_proj_id: u32,
}

impl HolixRuntime {
    /// Creates an empty `HolixRuntime` starting projection IDs at `1`.
    pub fn new() -> Self {
        Self {
            store: IndexStore::new(),
            lattice: ConceptLatticeIndex::new(),
            blackboard: Blackboard::new(),
            next_proj_id: 1,
        }
    }

    /// Returns a mutable cursor for allocating sequential projection IDs during ingestion.
    pub fn next_proj_id_mut(&mut self) -> &mut u32 {
        &mut self.next_proj_id
    }

    /// Executes a context-lean, budget-bounded retrieval query against `self.store`.
    pub fn query(&self, query: RetrievalQueryCore, max_results: usize) -> Option<RetrievalBundle> {
        retrieve_context(&self.store, query, max_results)
    }
}

/// Layer 2 runtime smoke boundary delegating span arithmetic to Layer 1.
pub fn validate_runtime_span(offset: u32, len: u32, total: u32) -> bool {
    matches!(checked_span_end(offset, len), Some(end) if end <= total)
}

#[cfg(kani)]
#[kani::proof]
fn verify_runtime_span_no_panic() {
    let offset: u32 = kani::any();
    let len: u32 = kani::any();
    let total: u32 = kani::any();
    let ok = validate_runtime_span(offset, len, total);
    if ok {
        assert!(len <= total);
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_runtime_span, HolixRuntime};
    use crate::blackboard::BlackboardEntry;
    use crate::ingest::ingest_markdown_or_code;
    use crate::lattice_index::ConceptNode;
    use holix_core_verified::coords::Modality;
    use holix_core_verified::lattice::{EdgeRole, NodeRefCore};
    use holix_core_verified::retrieval::{MetadataFilterCore, RetrievalQueryCore};

    #[test]
    fn smoke_validate_runtime_span() {
        assert!(validate_runtime_span(0, 10, 10));
        assert!(!validate_runtime_span(5, 10, 10));
    }

    #[test]
    fn runs_end_to_end_index_ingest_lattice_and_blackboard_query() {
        let mut rt = HolixRuntime::new();
        let mut next_id = *rt.next_proj_id_mut();
        let md_ids = ingest_markdown_or_code(
            &mut rt.store,
            1,
            "doc.md".to_string(),
            Modality::Text,
            1,
            "# Heading\nDetails",
            &mut next_id,
        )
        .unwrap();
        let code_ids = ingest_markdown_or_code(
            &mut rt.store,
            2,
            "main.rs".to_string(),
            Modality::Text,
            2,
            "fn main() {}",
            &mut next_id,
        )
        .unwrap();
        *rt.next_proj_id_mut() = next_id;

        rt.lattice
            .add_node(ConceptNode {
                node_id: 42,
                rank: 1,
                label: "Entry".to_string(),
            })
            .unwrap();
        rt.lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: md_ids[0],
                    is_only_opaque: false,
                },
                42,
                EdgeRole::Defines,
            )
            .unwrap();
        rt.lattice
            .add_upward_edge(
                NodeRefCore::Projection {
                    proj_id: code_ids[0],
                    is_only_opaque: false,
                },
                42,
                EdgeRole::Evidences,
            )
            .unwrap();

        assert_eq!(
            rt.lattice.find_cross_document_intersections(&rt.store),
            vec![(md_ids[0], code_ids[0], 42)]
        );

        let bundle = rt
            .query(
                RetrievalQueryCore {
                    filter: MetadataFilterCore {
                        required_asset_id: None,
                        required_modality: None,
                        required_extractor: None,
                    },
                    requested_depth: 1,
                    max_token_budget: 100,
                    discovery_mode: true,
                },
                8,
            )
            .unwrap();
        assert!(bundle.summary.selected_count >= 3);
        assert!(!bundle.raw_hydration_allowed);

        rt.blackboard.post(BlackboardEntry {
            author: "coordinator".to_string(),
            concept_node_id: Some(42),
            asset_id: Some(2),
            summary: "Cross-doc match verified".to_string(),
            evidence_proj_ids: vec![md_ids[0], code_ids[0]],
        });
        assert_eq!(rt.blackboard.by_concept(42).len(), 1);
    }

    #[test]
    fn zero_fs_core_compiles_with_no_default_features_and_gates_errors() {
        let err = super::HolixError::InvalidInput("bad arg".to_string());
        match err {
            super::HolixError::InvalidInput(msg) => assert_eq!(msg, "bad arg"),
            _ => unreachable!(),
        }
        #[cfg(feature = "fs-store")]
        {
            let io_err = super::HolixError::Io("disk".to_string());
            assert!(io_err.to_string().contains("disk"));
        }
        #[cfg(feature = "sqlite")]
        {
            let sql_err = super::HolixError::Sqlite("sql".to_string());
            assert!(sql_err.to_string().contains("sql"));
        }
        #[cfg(feature = "orion-mem")]
        {
            let orion_err = super::HolixError::Orion("hnsw".to_string());
            assert!(orion_err.to_string().contains("hnsw"));
        }
        #[cfg(feature = "m2v")]
        {
            let m2v_err = super::HolixError::M2v("weights".to_string());
            assert!(m2v_err.to_string().contains("weights"));
        }
    }
}
