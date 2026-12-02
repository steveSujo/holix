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
    ModelLoad(String),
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
            Self::ModelLoad(e) => write!(f, "model load error: {e}"),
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

/// L2-normalizes a slice in place (`||v|| = 1.0`) without allocating.
pub fn l2_normalize_in_place(vec: &mut [f32]) -> Result<(), SemanticError> {
    if vec.is_empty() {
        return Err(SemanticError::EmptyVector);
    }
    let norm_sq: f32 = vec.iter().map(|x| x * x).sum();
    let norm = norm_sq.sqrt();
    if norm == 0.0 || norm.is_nan() || norm.is_infinite() {
        return Ok(());
    }
    for x in vec.iter_mut() {
        *x /= norm;
    }
    Ok(())
}

/// Model-agnostic embedding provider; outputs are L2-normalized by callers or implementations.
pub trait Embedder: Send + Sync {
    fn id(&self) -> &str {
        "custom"
    }

    fn dim(&self) -> usize;

    fn default_edge_threshold(&self) -> f32 {
        0.82
    }

    /// Writes the L2-normalized embedding for `text` directly into `out[..self.dim()]`.
    fn embed_into(&self, text: &str, out: &mut [f32]) -> Result<(), SemanticError>;

    /// Writes `texts.len()` embeddings contiguously into `out` (`texts.len() * self.dim()`).
    fn embed_batch_into(&self, texts: &[&str], out: &mut [f32]) -> Result<(), SemanticError> {
        let d = self.dim();
        let expected = texts.len().saturating_mul(d);
        if out.len() < expected {
            return Err(SemanticError::DimensionMismatch {
                expected,
                actual: out.len(),
            });
        }
        for (i, t) in texts.iter().enumerate() {
            self.embed_into(t, &mut out[i * d..(i + 1) * d])?;
        }
        Ok(())
    }

    /// Convenience allocating helper built on `embed_into`.
    fn embed(&self, text: &str) -> Result<Vec<f32>, SemanticError> {
        let mut out = vec![0.0f32; self.dim()];
        self.embed_into(text, &mut out)?;
        Ok(out)
    }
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

    fn id(&self) -> &str {
        "feature_hash:64"
    }

    fn default_edge_threshold(&self) -> f32 {
        0.75
    }

    fn embed_into(&self, text: &str, out: &mut [f32]) -> Result<(), SemanticError> {
        if out.len() < 64 {
            return Err(SemanticError::DimensionMismatch {
                expected: 64,
                actual: out.len(),
            });
        }
        let slot = &mut out[..64];
        slot.fill(0.0);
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
            slot[bucket] += sign;
        }
        l2_normalize_in_place(slot)
    }
}

/// Offline `model2vec-rs` `StaticModel` embedder gated behind `feature = "model2vec"`.
#[cfg(feature = "model2vec")]
pub struct Model2VecEmbedder {
    model: model2vec_rs::model::StaticModel,
    embedder_id: String,
    dim_val: usize,
}

#[cfg(feature = "model2vec")]
impl Model2VecEmbedder {
    /// Loads a `StaticModel` strictly from a local directory with optional in-memory int8 quantization.
    pub fn load_local(
        dir: impl AsRef<Path>,
        embedder_id: impl Into<String>,
        quantize_int8: bool,
    ) -> Result<Self, SemanticError> {
        let model =
            model2vec_rs::model::StaticModel::from_pretrained(dir.as_ref(), None, None, None)
                .map_err(|e| SemanticError::ModelLoad(e.to_string()))?;
        let model = if quantize_int8 {
            model.quantize_int8()
        } else {
            model
        };
        let dim_val = model.dim();
        Ok(Self {
            model,
            embedder_id: embedder_id.into(),
            dim_val,
        })
    }
}

#[cfg(feature = "model2vec")]
impl Embedder for Model2VecEmbedder {
    fn id(&self) -> &str {
        &self.embedder_id
    }

    fn dim(&self) -> usize {
        self.dim_val
    }

    fn embed_into(&self, text: &str, out: &mut [f32]) -> Result<(), SemanticError> {
        if out.len() < self.dim_val {
            return Err(SemanticError::DimensionMismatch {
                expected: self.dim_val,
                actual: out.len(),
            });
        }
        let raw = self.model.encode_single(text);
        let norm = l2_normalize(&raw)?;
        out[..self.dim_val].copy_from_slice(&norm[..self.dim_val]);
        Ok(())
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

    #[cfg(feature = "model2vec")]
    #[test]
    fn model2vec_embedder_reports_id_and_dim_without_network() {
        let base = std::env::temp_dir().join("holix_tdd_m13_001_local_model");
        let _ = std::fs::remove_dir_all(&base);
        let model_dir = base.join("potion-local");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"model_type":"model2vec","hidden_size":256,"normalize":true}"#,
        )
        .unwrap();
        std::fs::write(
            model_dir.join("tokenizer.json"),
            r#"{"version":"1.0","model":{"type":"WordLevel","vocab":{"[UNK]":0,"spin_lock":1,"queue":2,"acquire":3,"guard":4},"unk_token":"[UNK]"},"pre_tokenizer":{"type":"Whitespace"}}"#,
        )
        .unwrap();

        // Build minimal 5x256 F32 model.safetensors fixture in pure std.
        let rows = 5usize;
        let dim = 256usize;
        let data_bytes = rows * dim * 4;
        let header_json = format!(
            r#"{{"embeddings":{{"dtype":"F32","shape":[{rows},{dim}],"data_offsets":[0,{data_bytes}]}}}}"#
        );
        let mut st = Vec::with_capacity(8 + header_json.len() + data_bytes);
        st.extend_from_slice(&(header_json.len() as u64).to_le_bytes());
        st.extend_from_slice(header_json.as_bytes());
        for r in 0..rows {
            for c in 0..dim {
                let val = if c == (r * 37) % dim { 1.0f32 } else { 0.05f32 };
                st.extend_from_slice(&val.to_le_bytes());
            }
        }
        std::fs::write(model_dir.join("model.safetensors"), st).unwrap();

        // Enforce strict zero-network environment during local static model load + embed.
        std::env::set_var("HF_HUB_OFFLINE", "1");
        std::env::set_var("HTTP_PROXY", "http://127.0.0.1:9");
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");

        let expected_id = format!("model2vec:{}", model_dir.display());
        let embedder = Model2VecEmbedder::load_local(&model_dir, &expected_id, true).unwrap();
        assert_eq!(embedder.id(), expected_id);
        assert_eq!(embedder.dim(), 256);

        let v_a1 = embedder.embed("spin_lock queue").unwrap();
        let v_a2 = embedder.embed("spin_lock queue").unwrap();
        let v_b = embedder.embed("acquire guard").unwrap();
        assert_eq!(v_a1.len(), 256);
        assert_eq!(v_a1, v_a2, "embedding must be deterministic");
        let norm: f32 = v_a1.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-3, "expected unit norm, got {norm}");
        assert_ne!(v_a1, v_b);

        let _ = std::fs::remove_dir_all(&base);
    }
}
