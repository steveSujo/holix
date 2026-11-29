//! Optional `orion-vdb` semantic routing, bit-packed `SemanticId`, and Hybrid RRF.

use std::collections::HashMap;
use std::path::Path;

use orion::database::{CompactionPolicy, VectorDatabase};
use orion::error::VdbError;
use orion::types::Vector;

/// 4-bit semantic object kind tag packed into the top 4 bits of `SemanticId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SemanticKind {
    Fold = 0x1,
    ConceptEdge = 0x2,
    Blackboard = 0x3,
    Annotation = 0x4,
}

impl SemanticKind {
    pub fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0x1 => Some(Self::Fold),
            0x2 => Some(Self::ConceptEdge),
            0x3 => Some(Self::Blackboard),
            0x4 => Some(Self::Annotation),
            _ => None,
        }
    }
}

/// Bit-packed 64-bit identifier: `[4-bit kind | 60-bit local_id]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SemanticId(pub u64);

const LOCAL_ID_MASK: u64 = (1u64 << 60) - 1;

impl SemanticId {
    pub fn new(kind: SemanticKind, local_id: u64) -> Self {
        let tag = (kind as u64) << 60;
        Self(tag | (local_id & LOCAL_ID_MASK))
    }

    pub fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub fn raw(self) -> u64 {
        self.0
    }

    pub fn kind(self) -> Option<SemanticKind> {
        SemanticKind::from_u8(((self.0 >> 60) & 0xF) as u8)
    }

    pub fn local_id(self) -> u64 {
        self.0 & LOCAL_ID_MASK
    }
}

#[derive(Debug)]
pub enum SemanticError {
    Vdb(VdbError),
    EmptyVector,
    DimensionMismatch { expected: usize, actual: usize },
}

impl From<VdbError> for SemanticError {
    fn from(err: VdbError) -> Self {
        Self::Vdb(err)
    }
}

impl std::fmt::Display for SemanticError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vdb(e) => write!(f, "orion-vdb error: {e}"),
            Self::EmptyVector => write!(f, "embedding vector cannot be empty"),
            Self::DimensionMismatch { expected, actual } => {
                write!(f, "embedding dimension mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl std::error::Error for SemanticError {}

/// L2-normalizes a vector (`||v|| = 1.0`) so `orion-vdb` L2 distance aligns with cosine similarity.
pub fn l2_normalize(vec: &[f32]) -> Result<Vec<f32>, SemanticError> {
    if vec.is_empty() {
        return Err(SemanticError::EmptyVector);
    }
    let norm_sq: f32 = vec.iter().map(|x| x * x).sum();
    let norm = norm_sq.sqrt();
    if norm == 0.0 || norm.is_nan() || norm.is_infinite() {
        return Ok(vec.to_vec());
    }
    Ok(vec.iter().map(|x| x / norm).collect())
}

/// Model-agnostic embedding provider; outputs are L2-normalized by callers or implementations.
pub trait Embedder {
    fn dim(&self) -> usize;

    fn default_edge_threshold(&self) -> f32 {
        0.82
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, SemanticError>;
}

/// Pluggable vector router storing bit-packed `SemanticId` entries.
pub trait VectorRouter {
    fn upsert(&mut self, id: SemanticId, vec: &[f32]) -> Result<(), SemanticError>;
    fn delete(&mut self, id: SemanticId) -> Result<(), SemanticError>;
    fn search_kinds(
        &self,
        query_vec: &[f32],
        k: usize,
        kinds: &[SemanticKind],
    ) -> Result<Vec<(SemanticId, f32)>, SemanticError>;
}

/// `orion-vdb`-backed persistent vector router stored at `.holix/router.vdb` + `.vdb.delta`.
pub struct OrionRouter {
    db: VectorDatabase,
}

impl OrionRouter {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SemanticError> {
        let mut db = VectorDatabase::open(path, None)?;
        db.set_compaction_policy(CompactionPolicy::local_only());
        Ok(Self { db })
    }
}

impl VectorRouter for OrionRouter {
    fn upsert(&mut self, id: SemanticId, vec: &[f32]) -> Result<(), SemanticError> {
        let norm = l2_normalize(vec)?;
        self.db.upsert(id.raw(), Vector::new(norm)?)?;
        Ok(())
    }

    fn delete(&mut self, id: SemanticId) -> Result<(), SemanticError> {
        self.db.delete(id.raw())?;
        Ok(())
    }

    fn search_kinds(
        &self,
        query_vec: &[f32],
        k: usize,
        kinds: &[SemanticKind],
    ) -> Result<Vec<(SemanticId, f32)>, SemanticError> {
        let norm = l2_normalize(query_vec)?;
        let hits = if kinds.is_empty() {
            self.db.search(&norm, k)?
        } else {
            self.db.search_with_filter(&norm, k, |raw_id| {
                SemanticId::from_raw(raw_id)
                    .kind()
                    .is_some_and(|kind| kinds.contains(&kind))
            })?
        };
        Ok(hits
            .into_iter()
            .map(|(raw_id, dist)| (SemanticId::from_raw(raw_id), dist))
            .collect())
    }
}

/// Deterministic L2-normalized feature-hashing embedder (64 dimensions) for zero-model routing.
#[derive(Debug, Clone, Copy, Default)]
pub struct FeatureHashEmbedder;

impl Embedder for FeatureHashEmbedder {
    fn dim(&self) -> usize {
        64
    }

    fn default_edge_threshold(&self) -> f32 {
        0.75
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, SemanticError> {
        let mut vec = vec![0.0f32; 64];
        for tok in text
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase())
            .filter(|w| w.len() >= 2)
        {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in tok.as_bytes() {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x1000_0000_01b3);
            }
            let bucket = (h as usize) % 64;
            let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
            vec[bucket] += sign;
        }
        l2_normalize(&vec)
    }
}

/// Fuses lexical `FTS5` projection IDs and semantic vector hits using Reciprocal Rank Fusion.
pub fn reciprocal_rank_fusion(
    fts_proj_ids: &[u32],
    vec_hits: &[(u32, f32)],
    k: f32,
) -> Vec<u32> {
    let mut scores: HashMap<u32, f32> = HashMap::new();
    for (rank, &pid) in fts_proj_ids.iter().enumerate() {
        *scores.entry(pid).or_insert(0.0) += 1.0 / (k + (rank as f32) + 1.0);
    }
    for (rank, &(pid, _dist)) in vec_hits.iter().enumerate() {
        *scores.entry(pid).or_insert(0.0) += 1.0 / (k + (rank as f32) + 1.0);
    }
    let mut ranked: Vec<(u32, f32)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.into_iter().map(|(pid, _)| pid).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_id_packs_kind_and_local_id() {
        let id = SemanticId::new(SemanticKind::Blackboard, 42_991);
        assert_eq!(id.kind(), Some(SemanticKind::Blackboard));
        assert_eq!(id.local_id(), 42_991);
    }

    #[test]
    fn orion_router_upserts_filters_by_kind_and_fuses_rrf() {
        let dir = std::env::temp_dir().join(format!("holix_orion_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vdb_path = dir.join("router.vdb");

        {
            let mut router = OrionRouter::open(&vdb_path).unwrap();
            router
                .upsert(SemanticId::new(SemanticKind::Fold, 10), &[1.0, 0.0, 0.0])
                .unwrap();
            router
                .upsert(SemanticId::new(SemanticKind::Fold, 20), &[0.0, 1.0, 0.0])
                .unwrap();
            router
                .upsert(SemanticId::new(SemanticKind::Blackboard, 99), &[0.99, 0.01, 0.0])
                .unwrap();

            let fold_hits = router
                .search_kinds(&[1.0, 0.0, 0.0], 5, &[SemanticKind::Fold])
                .unwrap();
            assert_eq!(fold_hits.len(), 2);
            assert_eq!(fold_hits[0].0.local_id(), 10);

            let fused = reciprocal_rank_fusion(&[20, 30], &[(10, 0.0), (20, 1.4)], 60.0);
            assert_eq!(fused[0], 20);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
