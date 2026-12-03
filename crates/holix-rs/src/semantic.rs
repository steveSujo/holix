//! Optional `orion-vdb` semantic routing, bit-packed `SemanticId`, and Hybrid RRF.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::sync::RwLock;

#[cfg(feature = "fs-store")]
use orion::database::{CompactionPolicy, VdbOpenOptions, VectorDatabase};
use orion::error::VdbError;
use orion::graph::{BuildOptions, HnswConfig, HnswGraph};
use orion::types::{adc_l2_sq8, quantize_sq8, DistanceMetric, QuantizedVector};
#[cfg(feature = "fs-store")]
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

/// Catalog size below which `OrionRouter::in_memory` performs exact cosine scan instead of HNSW.
pub const SMALL_CATALOG_SCAN_THRESHOLD: usize = 2_000;

/// Converts Euclidean L2 distance between unit vectors into cosine similarity in `[-1.0, 1.0]`.
#[inline]
pub fn l2_distance_to_cosine(dist: f32) -> f32 {
    (1.0 - (dist * dist) * 0.5).clamp(-1.0, 1.0)
}

/// Bit-casts a 64-bit `SemanticId` to signed SQLite `INTEGER` (`i64`) without losing bits.
#[inline]
pub const fn u64_to_i64_bits(id: u64) -> i64 {
    id as i64
}

/// Bit-casts a signed SQLite `INTEGER` (`i64`) back into an unsigned `u64` `SemanticId`.
#[inline]
pub const fn i64_to_u64_bits(raw: i64) -> u64 {
    raw as u64
}

#[inline]
fn exact_cosine(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(feature = "m2v")]
    {
        if let (Ok(aa), Ok(bb)) = (<&[f32; 256]>::try_from(a), <&[f32; 256]>::try_from(b)) {
            return m2v::cosine(aa, bb);
        }
        if let (Ok(aa), Ok(bb)) = (<&[f32; 384]>::try_from(a), <&[f32; 384]>::try_from(b)) {
            return m2v::cosine(aa, bb);
        }
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum::<f32>().clamp(-1.0, 1.0)
}

struct MemRouterState {
    dim: usize,
    entries: HashMap<u64, Vec<f32>>,
    sq8: HashMap<u64, QuantizedVector>,
    graph: HnswGraph,
}

impl MemRouterState {
    fn new(dim: usize) -> Self {
        Self {
            dim,
            entries: HashMap::new(),
            sq8: HashMap::new(),
            graph: HnswGraph::new(HnswConfig {
                ef_construction: 200,
                ..HnswConfig::default()
            }),
        }
    }

    fn upsert(&mut self, id: SemanticId, norm: Vec<f32>) -> Result<(), SemanticError> {
        if self.dim > 0 && norm.len() != self.dim {
            return Err(SemanticError::DimensionMismatch {
                expected: self.dim,
                actual: norm.len(),
            });
        }
        let qv = quantize_sq8(&norm);
        let _ = adc_l2_sq8(&norm, &qv)?;
        self.sq8.insert(id.raw(), qv);
        let was_present = self.entries.insert(id.raw(), norm).is_some();
        if self.entries.len() >= SMALL_CATALOG_SCAN_THRESHOLD {
            if was_present || self.entries.len() == SMALL_CATALOG_SCAN_THRESHOLD {
                self.rebuild_graph()?;
            } else if let Some(v) = self.entries.get(&id.raw()) {
                self.graph.insert_slice(id.raw(), v, DistanceMetric::L2)?;
            }
        }
        Ok(())
    }

    fn delete(&mut self, id: SemanticId) -> Result<(), SemanticError> {
        if self.entries.remove(&id.raw()).is_some() {
            self.sq8.remove(&id.raw());
            self.rebuild_graph()?;
        }
        Ok(())
    }

    fn rebuild_graph(&mut self) -> Result<(), SemanticError> {
        if self.entries.len() < SMALL_CATALOG_SCAN_THRESHOLD {
            self.graph = HnswGraph::new(HnswConfig::default());
            return Ok(());
        }
        let mut pairs: Vec<(u64, &[f32])> = self
            .entries
            .iter()
            .map(|(k, v)| (*k, v.as_slice()))
            .collect();
        pairs.sort_unstable_by_key(|(k, _)| *k);
        self.graph = HnswGraph::build_bulk(
            &pairs,
            BuildOptions {
                ef_construction: 200,
                ef_search: 256,
                ..BuildOptions::default()
            },
        )?;
        Ok(())
    }

    fn search_kinds(
        &self,
        norm: &[f32],
        k: usize,
        kinds: &[SemanticKind],
    ) -> Result<Vec<(SemanticId, f32)>, SemanticError> {
        if k == 0 || self.entries.is_empty() {
            return Ok(Vec::new());
        }
        if self.entries.len() < SMALL_CATALOG_SCAN_THRESHOLD {
            let mut scored: Vec<(SemanticId, f32)> = self
                .entries
                .iter()
                .filter(|(raw_id, _)| {
                    kinds.is_empty()
                        || SemanticId::from_raw(**raw_id)
                            .kind()
                            .is_some_and(|kind| kinds.contains(&kind))
                })
                .map(|(raw_id, vec)| {
                    let cos = exact_cosine(norm, vec);
                    let dist = (2.0 * (1.0 - cos)).max(0.0).sqrt();
                    (SemanticId::from_raw(*raw_id), dist)
                })
                .collect();
            scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.raw().cmp(&b.0.raw())));
            scored.truncate(k);
            return Ok(scored);
        }

        let overfetch = if kinds.is_empty() { k } else { k.saturating_mul(4).max(k) };
        let hits = self.graph.search(norm, overfetch, DistanceMetric::L2)?;
        let mut out: Vec<(SemanticId, f32)> = hits
            .into_iter()
            .filter_map(|(raw_id, dist)| {
                let sid = SemanticId::from_raw(raw_id);
                if kinds.is_empty() || sid.kind().is_some_and(|kind| kinds.contains(&kind)) {
                    Some((sid, dist))
                } else {
                    None
                }
            })
            .collect();
        out.truncate(k);
        Ok(out)
    }
}

enum OrionRouterInner {
    InMemory(RwLock<MemRouterState>),
    #[cfg(feature = "fs-store")]
    Fs(RwLock<VectorDatabase>),
}

/// Dual-mode `orion-vdb` 0.4.0 vector router (`InMemory` for zero-FS/`wasm32`, `Fs` for `memmap2`).
pub struct OrionRouter(OrionRouterInner);

impl OrionRouter {
    /// Creates an in-memory `OrionRouter` using `HnswGraph` + SQ8 without touching the filesystem.
    pub fn in_memory(dim: usize) -> Self {
        Self(OrionRouterInner::InMemory(RwLock::new(MemRouterState::new(dim))))
    }

    /// Opens a persistent `orion-vdb` router at `path` (requires `feature = "fs-store"`).
    #[cfg(feature = "fs-store")]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SemanticError> {
        let mut db = VectorDatabase::open_with_options(
            path,
            VdbOpenOptions {
                verify_checksum: false,
                node_id: None,
            },
        )?;
        db.set_compaction_policy(CompactionPolicy::local_only());
        Ok(Self(OrionRouterInner::Fs(RwLock::new(db))))
    }

    /// Opens an existing `orion-vdb` router with `verify_checksum: false` for `< 2 ms` startup.
    #[cfg(feature = "fs-store")]
    pub fn open_ro(path: impl AsRef<Path>) -> Result<Self, SemanticError> {
        Self::open(path)
    }

    /// Returns the number of vectors currently indexed in an in-memory router.
    pub fn len(&self) -> usize {
        match &self.0 {
            OrionRouterInner::InMemory(state) => state.read().map(|g| g.entries.len()).unwrap_or(0),
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(_) => 0,
        }
    }

    /// Returns `true` when an in-memory router contains no vectors.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` when the catalog size has crossed `SMALL_CATALOG_SCAN_THRESHOLD` into HNSW.
    pub fn is_using_hnsw(&self) -> bool {
        match &self.0 {
            OrionRouterInner::InMemory(state) => state
                .read()
                .map(|g| g.entries.len() >= SMALL_CATALOG_SCAN_THRESHOLD)
                .unwrap_or(false),
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(_) => true,
        }
    }
}

impl VectorRouter for OrionRouter {
    fn upsert(&mut self, id: SemanticId, vec: &[f32]) -> Result<(), SemanticError> {
        let norm = l2_normalize(vec)?;
        match &self.0 {
            OrionRouterInner::InMemory(state) => {
                let mut guard = state
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.upsert(id, norm)
            }
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => {
                let mut guard = db
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.upsert(id.raw(), Vector::new(norm)?)?;
                Ok(())
            }
        }
    }

    fn delete(&mut self, id: SemanticId) -> Result<(), SemanticError> {
        match &self.0 {
            OrionRouterInner::InMemory(state) => {
                let mut guard = state
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.delete(id)
            }
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => {
                let mut guard = db
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.delete(id.raw())?;
                Ok(())
            }
        }
    }

    fn search_kinds(
        &self,
        query_vec: &[f32],
        k: usize,
        kinds: &[SemanticKind],
    ) -> Result<Vec<(SemanticId, f32)>, SemanticError> {
        let norm = l2_normalize(query_vec)?;
        match &self.0 {
            OrionRouterInner::InMemory(state) => {
                let guard = state
                    .read()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.search_kinds(&norm, k, kinds)
            }
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => {
                let guard = db
                    .read()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                let hits = if kinds.is_empty() {
                    guard.search(&norm, k)?
                } else {
                    guard.search_with_filter(&norm, k, |raw_id| {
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

/// Dispatch enum for zero-allocation `m2v::Embedder<D>` stack buffers.
#[cfg(feature = "m2v")]
pub enum M2vKind {
    Dim256(m2v::Embedder<256>),
    Dim384(m2v::Embedder<384>),
}

/// Offline zero-allocation `.m2v` embedder gated behind `feature = "m2v"`.
#[cfg(feature = "m2v")]
pub struct M2vEmbedder {
    kind: M2vKind,
    embedder_id: String,
    crc32: u32,
}

#[cfg(feature = "m2v")]
impl M2vEmbedder {
    fn parse_header_meta(bytes: &[u8]) -> Result<(u32, u32), SemanticError> {
        if bytes.len() < 64 || &bytes[0..8] != b"M2V_DATA" {
            return Err(SemanticError::ModelLoad("invalid .m2v header".to_string()));
        }
        let dims = u32::from_le_bytes(
            bytes[12..16]
                .try_into()
                .map_err(|_| SemanticError::ModelLoad("truncated .m2v dims".to_string()))?,
        );
        let crc32 = u32::from_le_bytes(
            bytes[28..32]
                .try_into()
                .map_err(|_| SemanticError::ModelLoad("truncated .m2v crc32".to_string()))?,
        );
        Ok((dims, crc32))
    }

    fn format_pinned_id(base_id: &str, crc32: u32) -> String {
        if base_id.contains(":0x") {
            base_id.to_string()
        } else {
            format!("{base_id}:0x{crc32:08x}")
        }
    }

    /// Loads an `.m2v` file via zero-copy `mmap` (`m2v::Embedder::open`) with `max_tokens = 256`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(
        path: impl AsRef<Path>,
        embedder_id: impl Into<String>,
        verify_checksum: bool,
    ) -> Result<Self, SemanticError> {
        let mut header = [0u8; 64];
        {
            use std::io::Read;
            let mut f = std::fs::File::open(path.as_ref())
                .map_err(|e| SemanticError::ModelLoad(e.to_string()))?;
            f.read_exact(&mut header)
                .map_err(|e| SemanticError::ModelLoad(e.to_string()))?;
        }
        let (dims, crc32) = Self::parse_header_meta(&header)?;
        let opts = m2v::OpenOptions {
            verify_checksum,
            max_tokens: 256,
        };
        let kind = match dims {
            256 => M2vKind::Dim256(
                m2v::Embedder::<256>::open(path.as_ref(), opts)
                    .map_err(|e| SemanticError::ModelLoad(e.to_string()))?,
            ),
            384 => M2vKind::Dim384(
                m2v::Embedder::<384>::open(path.as_ref(), opts)
                    .map_err(|e| SemanticError::ModelLoad(e.to_string()))?,
            ),
            other => {
                return Err(SemanticError::ModelLoad(format!(
                    "unsupported .m2v dimension {other} (expected 256 or 384)"
                )));
            }
        };
        let raw_id = embedder_id.into();
        Ok(Self {
            kind,
            embedder_id: Self::format_pinned_id(&raw_id, crc32),
            crc32,
        })
    }

    /// Loads an `.m2v` model directly from an in-memory byte slice (verified with CRC32).
    pub fn from_bytes(bytes: &[u8], embedder_id: impl Into<String>) -> Result<Self, SemanticError> {
        Self::from_bytes_with_verify(bytes, embedder_id, true)
    }

    /// Loads an `.m2v` model from an in-memory byte slice with configurable checksum verification.
    pub fn from_bytes_with_verify(
        bytes: &[u8],
        embedder_id: impl Into<String>,
        verify_checksum: bool,
    ) -> Result<Self, SemanticError> {
        let (dims, crc32) = Self::parse_header_meta(bytes)?;
        let opts = m2v::OpenOptions {
            verify_checksum,
            max_tokens: 256,
        };
        let shared: std::sync::Arc<[u8]> = bytes.to_vec().into();
        let kind = match dims {
            256 => M2vKind::Dim256(
                m2v::Embedder::<256>::from_shared(shared, opts)
                    .map_err(|e| SemanticError::ModelLoad(e.to_string()))?,
            ),
            384 => M2vKind::Dim384(
                m2v::Embedder::<384>::from_shared(shared, opts)
                    .map_err(|e| SemanticError::ModelLoad(e.to_string()))?,
            ),
            other => {
                return Err(SemanticError::ModelLoad(format!(
                    "unsupported .m2v dimension {other} (expected 256 or 384)"
                )));
            }
        };
        let raw_id = embedder_id.into();
        Ok(Self {
            kind,
            embedder_id: Self::format_pinned_id(&raw_id, crc32),
            crc32,
        })
    }

    /// Returns the IEEE CRC32 payload checksum recorded in the `.m2v` header.
    pub fn crc32(&self) -> u32 {
        self.crc32
    }
}

#[cfg(feature = "m2v")]
impl Embedder for M2vEmbedder {
    fn id(&self) -> &str {
        &self.embedder_id
    }

    fn dim(&self) -> usize {
        match &self.kind {
            M2vKind::Dim256(_) => 256,
            M2vKind::Dim384(_) => 384,
        }
    }

    fn embed_into(&self, text: &str, out: &mut [f32]) -> Result<(), SemanticError> {
        let d = self.dim();
        if out.len() < d {
            return Err(SemanticError::DimensionMismatch {
                expected: d,
                actual: out.len(),
            });
        }
        // Front-load high-signal tokens within max_tokens = 256 by capping long inputs cleanly.
        let front_loaded = if text.len() > 4096 {
            let mut end = 4096;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        } else {
            text
        };
        match &self.kind {
            M2vKind::Dim256(emb) => {
                let mut buf = [0.0f32; 256];
                emb.embed_into(front_loaded, &mut buf);
                out[..256].copy_from_slice(&buf);
            }
            M2vKind::Dim384(emb) => {
                let mut buf = [0.0f32; 384];
                emb.embed_into(front_loaded, &mut buf);
                out[..384].copy_from_slice(&buf);
            }
        }
        l2_normalize_in_place(&mut out[..d])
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

    #[cfg(feature = "fs-store")]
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

    #[cfg(feature = "m2v")]
    #[test]
    fn m2v_embedder_validates_crc32_and_embeds_into_stack_buffer() {
        fn ieee_crc32(data: &[u8]) -> u32 {
            let mut crc: u32 = 0xffff_ffff;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xedb8_8320 & mask);
                }
            }
            !crc
        }

        let dims = 256u32;
        let tokens = ["spin_lock", "queue", "acquire", "guard"];
        let vocab_size = tokens.len() as u32;
        let table_cap = 16u32;
        let mut strings = Vec::new();
        let mut slots = vec![0u8; (table_cap as usize) * 16];
        for (idx, tok) in tokens.iter().enumerate() {
            let str_off = strings.len() as u32;
            strings.extend_from_slice(tok.as_bytes());
            let hash = m2v::format::fnv1a_64(tok.as_bytes());
            let mut slot_idx = (hash as usize) & ((table_cap as usize) - 1);
            while slots[slot_idx * 16..slot_idx * 16 + 8] != [0u8; 8] {
                slot_idx = (slot_idx + 1) & ((table_cap as usize) - 1);
            }
            let base = slot_idx * 16;
            slots[base..base + 8].copy_from_slice(&hash.to_le_bytes());
            slots[base + 8..base + 12].copy_from_slice(&str_off.to_le_bytes());
            slots[base + 12..base + 14].copy_from_slice(&(tok.len() as u16).to_le_bytes());
            slots[base + 14..base + 16].copy_from_slice(&(idx as u16).to_le_bytes());
        }

        let vocab_offset = 64u64;
        let strings_offset = vocab_offset + slots.len() as u64;
        while !strings.len().is_multiple_of(4) {
            strings.push(0);
        }
        let scales_offset = strings_offset + strings.len() as u64;
        let mut raw_weights_off = scales_offset + (vocab_size as u64) * 4;
        while !raw_weights_off.is_multiple_of(32) {
            raw_weights_off += 1;
        }
        let weights_offset = raw_weights_off;

        let mut payload = Vec::new();
        payload.extend_from_slice(&slots);
        payload.extend_from_slice(&strings);
        for _ in 0..vocab_size {
            payload.extend_from_slice(&1.0f32.to_le_bytes());
        }
        while (64 + payload.len()) < weights_offset as usize {
            payload.push(0);
        }
        for r in 0..vocab_size as usize {
            for c in 0..dims as usize {
                let w: i8 = if c == (r * 37) % (dims as usize) { 100 } else { 5 };
                payload.push(w as u8);
            }
        }
        let crc = ieee_crc32(&payload);
        let mut m2v_bytes = Vec::with_capacity(64 + payload.len());
        m2v_bytes.extend_from_slice(b"M2V_DATA");
        m2v_bytes.extend_from_slice(&1u16.to_le_bytes());
        m2v_bytes.extend_from_slice(&0u16.to_le_bytes());
        m2v_bytes.extend_from_slice(&dims.to_le_bytes());
        m2v_bytes.extend_from_slice(&vocab_size.to_le_bytes());
        m2v_bytes.extend_from_slice(&table_cap.to_le_bytes());
        m2v_bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        m2v_bytes.extend_from_slice(&crc.to_le_bytes());
        m2v_bytes.extend_from_slice(&vocab_offset.to_le_bytes());
        m2v_bytes.extend_from_slice(&strings_offset.to_le_bytes());
        m2v_bytes.extend_from_slice(&scales_offset.to_le_bytes());
        m2v_bytes.extend_from_slice(&weights_offset.to_le_bytes());
        m2v_bytes.extend_from_slice(&payload);

        let emb = super::M2vEmbedder::from_bytes(&m2v_bytes, "m2v:test-256").unwrap();
        assert_eq!(emb.dim(), 256);
        assert_eq!(emb.id(), format!("m2v:test-256:0x{crc:08x}"));
        let mut out_a = [0.0f32; 256];
        let mut out_b = [0.0f32; 256];
        emb.embed_into("spin_lock queue", &mut out_a).unwrap();
        emb.embed_into("acquire guard", &mut out_b).unwrap();
        let dot: f32 = out_a.iter().zip(out_b.iter()).map(|(x, y)| x * y).sum();
        assert!(dot < 0.99);
    }
}
