//! Optional `orion-vdb` semantic routing, bit-packed `SemanticId`, and Hybrid RRF.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::store::Depth0Cluster;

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

/// In-memory `Depth 0` cluster range map (mirrors SQLite `depth0_clusters` for zero-FS/`orion-mem`).
#[derive(Debug, Clone, Default)]
pub struct ClusterMap {
    pub clusters: HashMap<u64, Depth0Cluster>,
    pub by_asset: HashMap<u64, Vec<u64>>,
    pub next_cluster_id: u64,
}

impl ClusterMap {
    pub fn insert(&mut self, cluster: Depth0Cluster) {
        self.next_cluster_id = self.next_cluster_id.max(cluster.cluster_id.saturating_add(1));
        self.by_asset
            .entry(cluster.asset_id)
            .or_default()
            .push(cluster.cluster_id);
        self.clusters.insert(cluster.cluster_id, cluster);
    }

    pub fn remove_asset(&mut self, asset_id: u64) -> Vec<u64> {
        let removed = self.by_asset.remove(&asset_id).unwrap_or_default();
        for cid in &removed {
            self.clusters.remove(cid);
        }
        removed
    }

    pub fn get(&self, cluster_id: u64) -> Option<&Depth0Cluster> {
        self.clusters.get(&cluster_id)
    }

    pub fn alloc_cluster_id(&mut self) -> u64 {
        if self.next_cluster_id == 0 {
            self.next_cluster_id = 1;
        }
        let id = self.next_cluster_id;
        self.next_cluster_id = self.next_cluster_id.saturating_add(1);
        id
    }
}

/// Non-opaque `Depth 1` symbol input used to fold `Depth 0` centroids.
#[derive(Debug, Clone)]
pub struct Depth1Input<'a> {
    pub proj_id: u32,
    pub asset_id: u64,
    pub embed_text: &'a str,
    pub is_doc_commented: bool,
    pub is_boilerplate: bool,
}

/// Output of `build_depth0_centroids`.
#[derive(Debug, Clone, Default)]
pub struct Depth0BuildOutput {
    pub clusters: Vec<(Depth0Cluster, Vec<f32>)>,
    pub corpus_mean: Vec<f32>,
}

const MAX_DEPTH0_CLUSTER_SIZE: usize = 32;

fn depth0_chunk_count(k: usize, coherence: f32) -> usize {
    if k > MAX_DEPTH0_CLUSTER_SIZE {
        k.div_ceil(MAX_DEPTH0_CLUSTER_SIZE)
    } else if k > 25 {
        2
    } else if k >= 2 && coherence < 0.65 {
        2.min(k)
    } else {
        1
    }
}

fn l2_normalize_slice_safe(buf: &mut [f32]) -> f32 {
    let norm_sq: f32 = buf.iter().map(|v| v * v).sum();
    let norm = norm_sq.sqrt();
    if norm > 1e-6 && norm.is_finite() {
        let inv = 1.0 / norm;
        for v in buf.iter_mut() {
            *v *= inv;
        }
    }
    norm
}

/// Builds weighted `Depth 0` centroids from `Depth 1` inputs with spherical coherence splitting
/// (`R < 0.65 || k > 25`), `corpus_mean` centering, and a `norm < 1e-6` uncentered fallback.
pub fn build_depth0_centroids(
    inputs: &[Depth1Input<'_>],
    embedder: &dyn Embedder,
    start_cluster_id: u64,
) -> Result<Depth0BuildOutput, SemanticError> {
    if inputs.is_empty() {
        return Ok(Depth0BuildOutput::default());
    }
    let dim = embedder.dim();
    let texts: Vec<&str> = inputs.iter().map(|i| i.embed_text).collect();
    let mut flat_vecs = vec![0.0f32; texts.len() * dim];
    embedder.embed_batch_into(&texts, &mut flat_vecs)?;

    let mut by_asset: std::collections::BTreeMap<u64, Vec<usize>> = std::collections::BTreeMap::new();
    for (idx, item) in inputs.iter().enumerate() {
        by_asset.entry(item.asset_id).or_default().push(idx);
    }

    let mut next_cid = start_cluster_id.max(1);
    let mut raw_clusters: Vec<(Depth0Cluster, Vec<f32>)> = Vec::new();

    for (asset_id, mut indices) in by_asset {
        indices.sort_unstable_by_key(|&i| inputs[i].proj_id);
        let k = indices.len();
        let mut sum = vec![0.0f32; dim];
        let mut total_w = 0.0f32;
        for &idx in &indices {
            let w = if inputs[idx].is_doc_commented {
                2.5
            } else if inputs[idx].is_boilerplate {
                0.25
            } else {
                1.0
            };
            total_w += w;
            let vec_slice = &flat_vecs[idx * dim..(idx + 1) * dim];
            for (s, &v) in sum.iter_mut().zip(vec_slice.iter()) {
                *s += w * v;
            }
        }
        let s_norm: f32 = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
        let coherence = s_norm / total_w.max(1e-6);
        let n_chunks = depth0_chunk_count(k, coherence);

        if n_chunks == 1 {
            l2_normalize_slice_safe(&mut sum);
            let start_proj_id = inputs[indices[0]].proj_id;
            let end_proj_id = inputs[indices[k - 1]].proj_id;
            raw_clusters.push((
                Depth0Cluster {
                    cluster_id: next_cid,
                    asset_id,
                    start_proj_id,
                    end_proj_id,
                },
                sum,
            ));
            next_cid = next_cid.saturating_add(1);
        } else {
            let chunk_size = k.div_ceil(n_chunks);
            for chunk in indices.chunks(chunk_size) {
                let mut c_sum = vec![0.0f32; dim];
                for &idx in chunk {
                    let w = if inputs[idx].is_doc_commented {
                        2.5
                    } else if inputs[idx].is_boilerplate {
                        0.25
                    } else {
                        1.0
                    };
                    let vec_slice = &flat_vecs[idx * dim..(idx + 1) * dim];
                    for (s, &v) in c_sum.iter_mut().zip(vec_slice.iter()) {
                        *s += w * v;
                    }
                }
                l2_normalize_slice_safe(&mut c_sum);
                let start_proj_id = inputs[chunk[0]].proj_id;
                let end_proj_id = inputs[chunk[chunk.len() - 1]].proj_id;
                raw_clusters.push((
                    Depth0Cluster {
                        cluster_id: next_cid,
                        asset_id,
                        start_proj_id,
                        end_proj_id,
                    },
                    c_sum,
                ));
                next_cid = next_cid.saturating_add(1);
            }
        }
    }

    let mut corpus_mean = vec![0.0f32; dim];
    if !raw_clusters.is_empty() {
        let inv_n = 1.0 / (raw_clusters.len() as f32);
        for (_, v) in &raw_clusters {
            for (m, &x) in corpus_mean.iter_mut().zip(v.iter()) {
                *m += x * inv_n;
            }
        }
        // Center each centroid by subtracting corpus_mean, with norm < 1e-6 uncentered fallback.
        for (_, v) in &mut raw_clusters {
            let centered: Vec<f32> = v
                .iter()
                .zip(corpus_mean.iter())
                .map(|(&x, &m)| x - m)
                .collect();
            let norm: f32 = centered.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm >= 1e-6 && norm.is_finite() {
                let inv = 1.0 / norm;
                for (dst, &src) in v.iter_mut().zip(centered.iter()) {
                    *dst = src * inv;
                }
            } else {
                let _ = centered.len();
            }
        }
    }

    Ok(Depth0BuildOutput {
        clusters: raw_clusters,
        corpus_mean,
    })
}

/// Dual-mode `orion-vdb` 0.5.0 vector router (`InMemory` for zero-FS/`wasm32`, `Fs` for `memmap2`).
pub struct OrionRouter {
    inner: OrionRouterInner,
    clusters: Arc<RwLock<ClusterMap>>,
    corpus_mean: Arc<RwLock<Option<Vec<f32>>>>,
}

impl OrionRouter {
    /// Creates an in-memory `OrionRouter` using `HnswGraph` + SQ8 without touching the filesystem.
    pub fn in_memory(dim: usize) -> Self {
        Self {
            inner: OrionRouterInner::InMemory(RwLock::new(MemRouterState::new(dim))),
            clusters: Arc::new(RwLock::new(ClusterMap::default())),
            corpus_mean: Arc::new(RwLock::new(None)),
        }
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
        Ok(Self {
            inner: OrionRouterInner::Fs(RwLock::new(db)),
            clusters: Arc::new(RwLock::new(ClusterMap::default())),
            corpus_mean: Arc::new(RwLock::new(None)),
        })
    }

    /// Opens an existing `orion-vdb` router with `verify_checksum: false` for `< 2 ms` startup.
    #[cfg(feature = "fs-store")]
    pub fn open_ro(path: impl AsRef<Path>) -> Result<Self, SemanticError> {
        Self::open(path)
    }

    /// Cold-builds a `Depth 0` centroid + non-Fold router using `VectorDatabase::build_bulk` (`fs-store`)
    /// or `MemRouter` (`orion-mem`), guarding against empty inputs (`&[]`).
    pub fn build_depth0(
        #[cfg_attr(not(feature = "fs-store"), allow(unused_variables))] path: Option<&Path>,
        clusters: &[(Depth0Cluster, Vec<f32>)],
        non_fold_entries: &[(SemanticId, Vec<f32>)],
        corpus_mean: Vec<f32>,
        dim: usize,
    ) -> Result<Self, SemanticError> {
        let mut raw_entries: Vec<(u64, &[f32])> =
            Vec::with_capacity(clusters.len() + non_fold_entries.len());
        for (c, vec) in clusters {
            raw_entries.push((
                SemanticId::new(SemanticKind::Fold, c.cluster_id).raw(),
                vec.as_slice(),
            ));
        }
        for (sid, vec) in non_fold_entries {
            raw_entries.push((sid.raw(), vec.as_slice()));
        }

        let mut cmap = ClusterMap::default();
        for (c, _) in clusters {
            cmap.insert(*c);
        }
        let mean_opt = if corpus_mean.is_empty() {
            None
        } else {
            Some(corpus_mean)
        };

        #[cfg(feature = "fs-store")]
        if let Some(vdb_path) = path {
            let router = if raw_entries.is_empty() {
                Self::open(vdb_path)?
            } else {
                let mut db = VectorDatabase::build_bulk(
                    vdb_path,
                    &raw_entries,
                    BuildOptions {
                        ef_construction: 80,
                        ..BuildOptions::default()
                    },
                )?;
                db.set_compaction_policy(CompactionPolicy::local_only());
                Self {
                    inner: OrionRouterInner::Fs(RwLock::new(db)),
                    clusters: Arc::new(RwLock::new(cmap)),
                    corpus_mean: Arc::new(RwLock::new(mean_opt)),
                }
            };
            return Ok(router);
        }

        let mut router = Self::in_memory(dim);
        {
            let mut guard = match &router.inner {
                OrionRouterInner::InMemory(state) => state
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?,
                #[cfg(feature = "fs-store")]
                OrionRouterInner::Fs(_) => unreachable!(),
            };
            for &(raw_id, slice) in &raw_entries {
                guard.entries.insert(raw_id, slice.to_vec());
            }
            guard.rebuild_graph()?;
        }
        router.clusters = Arc::new(RwLock::new(cmap));
        router.corpus_mean = Arc::new(RwLock::new(mean_opt));
        Ok(router)
    }

    /// Returns `(pending_delta_frames, pending_delta_bytes)` for `Fs` routers (`(0, 0)` for `InMemory`).
    pub fn delta_stats(&self) -> (usize, u64) {
        match &self.inner {
            OrionRouterInner::InMemory(_) => (0, 0),
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => db.read().map(|g| g.delta_stats()).unwrap_or((0, 0)),
        }
    }

    /// Attaches loaded `Depth0Cluster` metadata and `corpus_mean` to an opened router.
    pub fn set_depth0_metadata(&self, clusters: Vec<Depth0Cluster>, corpus_mean: Option<Vec<f32>>) {
        if let Ok(mut guard) = self.clusters.write() {
            *guard = ClusterMap::default();
            for c in clusters {
                guard.insert(c);
            }
        }
        if let Ok(mut guard) = self.corpus_mean.write() {
            *guard = corpus_mean;
        }
    }

    /// Returns a snapshot of the in-memory `ClusterMap`.
    pub fn cluster_map(&self) -> ClusterMap {
        self.clusters.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Returns the persisted `corpus_mean` if present.
    pub fn corpus_mean(&self) -> Option<Vec<f32>> {
        self.corpus_mean.read().ok().and_then(|g| g.clone())
    }

    /// Centers `query_vec` with `corpus_mean` when present (falling back on `norm < 1e-6`).
    pub fn center_query_vec(&self, query_vec: &[f32]) -> Result<Vec<f32>, SemanticError> {
        let mut norm = l2_normalize(query_vec)?;
        if let Ok(guard) = self.corpus_mean.read() {
            if let Some(mean) = guard.as_ref() {
                if mean.len() == norm.len() {
                    let centered: Vec<f32> = norm
                        .iter()
                        .zip(mean.iter())
                        .map(|(&q, &m)| q - m)
                        .collect();
                    let n: f32 = centered.iter().map(|x| x * x).sum::<f32>().sqrt();
                    if n >= 1e-6 && n.is_finite() {
                        let inv = 1.0 / n;
                        norm = centered.into_iter().map(|x| x * inv).collect();
                    }
                }
            }
        }
        Ok(norm)
    }

    /// Batch-upserts vectors into the router (`upsert_batch` under `fs-store`).
    pub fn upsert_batch(
        &mut self,
        items: &[(SemanticId, Vec<f32>)],
        #[cfg_attr(not(feature = "fs-store"), allow(unused_variables))] sync_on_batch: bool,
    ) -> Result<(), SemanticError> {
        if items.is_empty() {
            return Ok(());
        }
        match &self.inner {
            OrionRouterInner::InMemory(state) => {
                let mut guard = state
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                for (sid, vec) in items {
                    let norm = l2_normalize(vec)?;
                    guard.upsert(*sid, norm)?;
                }
                Ok(())
            }
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => {
                let mut normed = Vec::with_capacity(items.len());
                for (sid, vec) in items {
                    normed.push((sid.raw(), l2_normalize(vec)?));
                }
                let slices: Vec<(u64, &[f32])> =
                    normed.iter().map(|(id, v)| (*id, v.as_slice())).collect();
                let mut guard = db
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.upsert_batch(&slices, sync_on_batch)?;
                Ok(())
            }
        }
    }

    /// Deletes `ids` from the router (`delete_batch` under `fs-store`).
    pub fn delete_batch(
        &mut self,
        ids: &[SemanticId],
        #[cfg_attr(not(feature = "fs-store"), allow(unused_variables))] sync_on_batch: bool,
    ) -> Result<(), SemanticError> {
        if ids.is_empty() {
            return Ok(());
        }
        match &self.inner {
            OrionRouterInner::InMemory(state) => {
                let mut guard = state
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                for sid in ids {
                    guard.delete(*sid)?;
                }
                Ok(())
            }
            #[cfg(feature = "fs-store")]
            OrionRouterInner::Fs(db) => {
                let raw_ids: Vec<u64> = ids.iter().map(|s| s.raw()).collect();
                let mut guard = db
                    .write()
                    .map_err(|_| SemanticError::ModelLoad("router lock poisoned".to_string()))?;
                guard.delete_batch(&raw_ids, sync_on_batch)?;
                Ok(())
            }
        }
    }

    /// Searches `Depth 0` centroids, resolves candidate `Depth 1` `(proj_id, embed_text)` pairs,
    /// and re-ranks them via `embedder.embed_batch_into` + exact cosine similarity.
    pub fn search_depth0_and_rerank<F>(
        &self,
        query_text: &str,
        embedder: &dyn Embedder,
        k_centroids: usize,
        k_out: usize,
        resolve_candidates: F,
    ) -> Result<Vec<(u32, f32)>, SemanticError>
    where
        F: Fn(&[u64]) -> Vec<(u32, String)>,
    {
        if k_centroids == 0 || k_out == 0 {
            return Ok(Vec::new());
        }
        let dim = embedder.dim();
        let mut raw_q = vec![0.0f32; dim];
        embedder.embed_into(query_text, &mut raw_q)?;
        let centered_q = self.center_query_vec(&raw_q)?;
        let centroid_hits =
            self.search_kinds(&centered_q, k_centroids, &[SemanticKind::Fold])?;
        if centroid_hits.is_empty() {
            return Ok(Vec::new());
        }
        let cids: Vec<u64> = centroid_hits.iter().map(|(sid, _)| sid.local_id()).collect();
        let candidates = resolve_candidates(&cids);
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let texts: Vec<&str> = candidates.iter().map(|(_, t)| t.as_str()).collect();
        let mut flat = vec![0.0f32; texts.len() * dim];
        embedder.embed_batch_into(&texts, &mut flat)?;

        let mut scored: Vec<(u32, f32)> = candidates
            .iter()
            .enumerate()
            .map(|(i, &(pid, _))| {
                let cos = exact_cosine(&raw_q, &flat[i * dim..(i + 1) * dim]);
                let dist = (2.0 * (1.0 - cos)).max(0.0).sqrt();
                (pid, dist)
            })
            .collect();
        scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k_out);
        Ok(scored)
    }

    /// Incrementally replaces `Depth 0` clusters for a single `asset_id` using `delete_batch` +
    /// `upsert_batch` with fresh monotonic `cluster_id`s (or `delete_batch(&old, true)` on empty).
    pub fn sync_asset_depth0_batch(
        &mut self,
        asset_id: u64,
        inputs: &[Depth1Input<'_>],
        embedder: &dyn Embedder,
    ) -> Result<(Vec<u64>, Vec<Depth0Cluster>), SemanticError> {
        let old_ids = self
            .clusters
            .write()
            .map_err(|_| SemanticError::ModelLoad("cluster lock poisoned".to_string()))?
            .remove_asset(asset_id);
        self.sync_asset_depth0_batch_with_old(asset_id, &old_ids, 0, inputs, embedder)
    }

    /// Same as `sync_asset_depth0_batch`, accepting pre-loaded `old_cluster_ids` and `min_next_cid`.
    pub fn sync_asset_depth0_batch_with_old(
        &mut self,
        _asset_id: u64,
        old_cluster_ids: &[u64],
        min_next_cid: u64,
        inputs: &[Depth1Input<'_>],
        embedder: &dyn Embedder,
    ) -> Result<(Vec<u64>, Vec<Depth0Cluster>), SemanticError> {
        let old_sids: Vec<SemanticId> = old_cluster_ids
            .iter()
            .map(|&cid| SemanticId::new(SemanticKind::Fold, cid))
            .collect();

        if inputs.is_empty() {
            self.delete_batch(&old_sids, true)?;
            return Ok((old_cluster_ids.to_vec(), Vec::new()));
        }

        let start_cid = {
            let mut guard = self
                .clusters
                .write()
                .map_err(|_| SemanticError::ModelLoad("cluster lock poisoned".to_string()))?;
            let max_old = old_cluster_ids.iter().copied().max().unwrap_or(0);
            guard.next_cluster_id = guard
                .next_cluster_id
                .max(min_next_cid.saturating_add(1))
                .max(max_old.saturating_add(1))
                .max(1);
            guard.next_cluster_id
        };

        let dim = embedder.dim();
        let texts: Vec<&str> = inputs.iter().map(|i| i.embed_text).collect();
        let mut flat = vec![0.0f32; texts.len() * dim];
        embedder.embed_batch_into(&texts, &mut flat)?;

        let mut indices: Vec<usize> = (0..inputs.len()).collect();
        indices.sort_unstable_by_key(|&i| inputs[i].proj_id);
        let k = indices.len();
        let mut sum = vec![0.0f32; dim];
        let mut total_w = 0.0f32;
        for &idx in &indices {
            let w = if inputs[idx].is_doc_commented {
                2.5
            } else if inputs[idx].is_boilerplate {
                0.25
            } else {
                1.0
            };
            total_w += w;
            let vec_slice = &flat[idx * dim..(idx + 1) * dim];
            for (s, &v) in sum.iter_mut().zip(vec_slice.iter()) {
                *s += w * v;
            }
        }
        let s_norm: f32 = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
        let coherence = s_norm / total_w.max(1e-6);
        let n_chunks = depth0_chunk_count(k, coherence);

        let mean_opt = self.corpus_mean();
        let mut new_clusters = Vec::with_capacity(n_chunks);
        let mut upsert_items = Vec::with_capacity(n_chunks);
        let mut next_cid = start_cid;
        let chunk_size = k.div_ceil(n_chunks);
        for chunk in indices.chunks(chunk_size) {
            let mut c_sum = vec![0.0f32; dim];
            for &idx in chunk {
                let w = if inputs[idx].is_doc_commented {
                    2.5
                } else if inputs[idx].is_boilerplate {
                    0.25
                } else {
                    1.0
                };
                let vec_slice = &flat[idx * dim..(idx + 1) * dim];
                for (s, &v) in c_sum.iter_mut().zip(vec_slice.iter()) {
                    *s += w * v;
                }
            }
            l2_normalize_slice_safe(&mut c_sum);
            if let Some(ref mean) = mean_opt {
                if mean.len() == dim {
                    let centered: Vec<f32> = c_sum
                        .iter()
                        .zip(mean.iter())
                        .map(|(&x, &m)| x - m)
                        .collect();
                    let norm: f32 = centered.iter().map(|x| x * x).sum::<f32>().sqrt();
                    if norm >= 1e-6 && norm.is_finite() {
                        let inv = 1.0 / norm;
                        for (dst, &src) in c_sum.iter_mut().zip(centered.iter()) {
                            *dst = src * inv;
                        }
                    }
                }
            }
            let cluster = Depth0Cluster {
                cluster_id: next_cid,
                asset_id: inputs[chunk[0]].asset_id,
                start_proj_id: inputs[chunk[0]].proj_id,
                end_proj_id: inputs[chunk[chunk.len() - 1]].proj_id,
            };
            next_cid = next_cid.saturating_add(1);
            new_clusters.push(cluster);
            upsert_items.push((SemanticId::new(SemanticKind::Fold, cluster.cluster_id), c_sum));
        }

        if let Ok(mut guard) = self.clusters.write() {
            for c in &new_clusters {
                guard.insert(*c);
            }
        }
        self.delete_batch(&old_sids, false)?;
        self.upsert_batch(&upsert_items, true)?;
        Ok((old_cluster_ids.to_vec(), new_clusters))
    }

    /// Returns the number of vectors currently indexed in an in-memory router.
    pub fn len(&self) -> usize {
        match &self.inner {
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
        match &self.inner {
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
        match &self.inner {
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
        match &self.inner {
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
        match &self.inner {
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

    fn embed_batch_into(&self, texts: &[&str], out: &mut [f32]) -> Result<(), SemanticError> {
        let d = self.dim();
        let expected = texts.len().saturating_mul(d);
        if out.len() < expected {
            return Err(SemanticError::DimensionMismatch {
                expected,
                actual: out.len(),
            });
        }
        if texts.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "fs-store")]
        if texts.len() >= 64 {
            let front_loaded: Vec<&str> = texts
                .iter()
                .map(|&text| {
                    if text.len() > 4096 {
                        let mut end = 4096;
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        &text[..end]
                    } else {
                        text
                    }
                })
                .collect();
            match &self.kind {
                M2vKind::Dim256(emb) => {
                    let (chunks, _) = out[..expected].as_chunks_mut::<256>();
                    emb.par_embed_batch_into(&front_loaded, chunks);
                }
                M2vKind::Dim384(emb) => {
                    let (chunks, _) = out[..expected].as_chunks_mut::<384>();
                    emb.par_embed_batch_into(&front_loaded, chunks);
                }
            }
            for slot in out[..expected].chunks_exact_mut(d) {
                l2_normalize_in_place(slot)?;
            }
            return Ok(());
        }
        for (i, t) in texts.iter().enumerate() {
            self.embed_into(t, &mut out[i * d..(i + 1) * d])?;
        }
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

        // Batch >= 64 threshold + full 70-item parity + DimensionMismatch fail-closed guard.
        let batch_inputs: Vec<String> = (0..70)
            .map(|i| match i % 4 {
                0 => "spin_lock queue".to_string(),
                1 => "acquire guard".to_string(),
                2 => "spin_lock acquire".to_string(),
                _ => "queue guard".to_string(),
            })
            .collect();
        let batch_texts: Vec<&str> = batch_inputs.iter().map(String::as_str).collect();
        let mut short = vec![0.0f32; 256];
        assert!(matches!(
            emb.embed_batch_into(&batch_texts, &mut short),
            Err(SemanticError::DimensionMismatch { .. })
        ));
        let mut batch_out = vec![0.0f32; 70 * 256];
        emb.embed_batch_into(&batch_texts, &mut batch_out).unwrap();
        let mut seq = [0.0f32; 256];
        for (i, txt) in batch_texts.iter().enumerate() {
            emb.embed_into(txt, &mut seq).unwrap();
            let got = &batch_out[i * 256..(i + 1) * 256];
            for (a, b) in seq.iter().zip(got.iter()) {
                assert!(
                    (a - b).abs() < 1e-5,
                    "batch parity mismatch at item {i}: seq={a} batch={b}"
                );
            }
        }
    }

    #[test]
    fn depth0_build_bulk_indexes_centroids_and_all_four_semantic_kinds() {
        let embedder = FeatureHashEmbedder;
        // 1) Empty-input guard: 0 inputs must succeed without VdbError::InvalidParameter.
        let empty_out = super::build_depth0_centroids(&[], &embedder, 1).unwrap();
        assert!(empty_out.clusters.is_empty());
        let empty_router = super::OrionRouter::build_depth0(
            None,
            &empty_out.clusters,
            &[],
            empty_out.corpus_mean.clone(),
            embedder.dim(),
        )
        .unwrap();
        assert_eq!(empty_router.len(), 0);

        // 2) Single-file NaN/zero-vector norm-floor fallback.
        let single = [super::Depth1Input {
            proj_id: 1,
            asset_id: 10,
            embed_text: "slab alloc cache",
            is_doc_commented: true,
            is_boilerplate: false,
        }];
        let single_out = super::build_depth0_centroids(&single, &embedder, 1).unwrap();
        assert_eq!(single_out.clusters.len(), 1);
        assert!(single_out.clusters[0].1.iter().all(|v| v.is_finite()));

        // 3) >25 functions splits into multiple Depth 0 sub-centroids + preserves all 4 SemanticKinds.
        let labels: Vec<String> = (1..=30).map(|i| format!("slab_fn_{i} alloc_{i}")).collect();
        let many: Vec<super::Depth1Input<'_>> = labels
            .iter()
            .enumerate()
            .map(|(idx, lbl)| super::Depth1Input {
                proj_id: (idx as u32) + 1,
                asset_id: 20,
                embed_text: lbl,
                is_doc_commented: false,
                is_boilerplate: false,
            })
            .collect();
        let many_out = super::build_depth0_centroids(&many, &embedder, 1).unwrap();
        assert!(
            many_out.clusters.len() >= 2,
            "expected >25 symbols to split into >=2 Depth 0 clusters"
        );
        let non_fold = vec![
            (
                SemanticId::new(SemanticKind::ConceptEdge, 101),
                embedder.embed("memory subsystem").unwrap(),
            ),
            (
                SemanticId::new(SemanticKind::Blackboard, 202),
                embedder.embed("lock ordering note").unwrap(),
            ),
            (
                SemanticId::new(SemanticKind::Annotation, 303),
                embedder.embed("warn stale cache").unwrap(),
            ),
        ];
        let mem_router = super::OrionRouter::build_depth0(
            None,
            &many_out.clusters,
            &non_fold,
            many_out.corpus_mean.clone(),
            embedder.dim(),
        )
        .unwrap();
        assert_eq!(mem_router.delta_stats(), (0, 0));
        assert_eq!(
            mem_router
                .search_kinds(
                    &embedder.embed("memory subsystem").unwrap(),
                    1,
                    &[SemanticKind::ConceptEdge]
                )
                .unwrap()[0]
                .0
                .local_id(),
            101
        );

        #[cfg(feature = "fs-store")]
        {
            let dir = std::env::temp_dir().join("holix_tdd_m21_004_build_bulk");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let vdb_path = dir.join("router.vdb");
            let fs_router = super::OrionRouter::build_depth0(
                Some(&vdb_path),
                &many_out.clusters,
                &non_fold,
                many_out.corpus_mean,
                embedder.dim(),
            )
            .unwrap();
            assert_eq!(fs_router.delta_stats(), (0, 0));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn depth0_query_reranks_depth1_and_incremental_edit_uses_delete_upsert_batch() {
        let embedder = FeatureHashEmbedder;
        let labels_store: Vec<(u32, u64, &str)> = vec![
            (1, 10, "slab_ops slab_cache_init"),
            (2, 10, "slab_ops slab_cache_alloc"),
            (3, 10, "slab_ops slab_cache_free"),
            (4, 20, "net_rx net_rx_init"),
            (5, 20, "net_rx net_rx_poll"),
            (6, 20, "net_rx net_rx_close"),
        ];
        let inputs: Vec<super::Depth1Input<'_>> = labels_store
            .iter()
            .map(|&(pid, aid, txt)| super::Depth1Input {
                proj_id: pid,
                asset_id: aid,
                embed_text: txt,
                is_doc_commented: pid == 2 || pid == 5,
                is_boilerplate: false,
            })
            .collect();
        let built = super::build_depth0_centroids(&inputs, &embedder, 1).unwrap();
        let mut router = super::OrionRouter::build_depth0(
            None,
            &built.clusters,
            &[],
            built.corpus_mean.clone(),
            embedder.dim(),
        )
        .unwrap();

        let resolve = |cids: &[u64]| -> Vec<(u32, String)> {
            let cmap = router.cluster_map();
            let mut out = Vec::new();
            for cid in cids {
                if let Some(c) = cmap.get(*cid) {
                    for &(pid, aid, txt) in &labels_store {
                        if aid == c.asset_id && pid >= c.start_proj_id && pid <= c.end_proj_id {
                            out.push((pid, txt.to_string()));
                        }
                    }
                }
            }
            out
        };

        let hits = router
            .search_depth0_and_rerank("slab_cache_alloc", &embedder, 4, 3, resolve)
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].0, 2, "expected Depth 1 rerank winner proj_id=2");

        // Edit File A (asset 10) after File B (asset 20) -> fresh monotonic cluster_ids, no range bleed.
        let edited_a = [super::Depth1Input {
            proj_id: 7,
            asset_id: 10,
            embed_text: "slab_ops kmem_cache_reap",
            is_doc_commented: true,
            is_boilerplate: false,
        }];
        let (old_ids, new_clusters) = router
            .sync_asset_depth0_batch(10, &edited_a, &embedder)
            .unwrap();
        assert!(!old_ids.is_empty());
        assert_eq!(new_clusters.len(), 1);
        assert!(new_clusters[0].cluster_id > 2);

        let mut all_labels = labels_store.clone();
        all_labels.push((7, 10, "slab_ops kmem_cache_reap"));
        let all_ref = &all_labels;
        let resolve_with_cmap = |cmap: super::ClusterMap| {
            move |cids: &[u64]| -> Vec<(u32, String)> {
                let mut out = Vec::new();
                for cid in cids {
                    if let Some(c) = cmap.get(*cid) {
                        for &(pid, aid, txt) in all_ref {
                            if aid == c.asset_id && pid >= c.start_proj_id && pid <= c.end_proj_id
                            {
                                out.push((pid, txt.to_string()));
                            }
                        }
                    }
                }
                out
            }
        };
        let hits_edited = router
            .search_depth0_and_rerank(
                "slab_ops kmem_cache_reap",
                &embedder,
                4,
                3,
                resolve_with_cmap(router.cluster_map()),
            )
            .unwrap();
        assert_eq!(hits_edited[0].0, 7);

        // Delete File A (empty inputs) -> delete_batch only, zero ghost hits.
        let (del_ids, empty_new) = router.sync_asset_depth0_batch(10, &[], &embedder).unwrap();
        assert_eq!(del_ids.len(), 1);
        assert!(empty_new.is_empty());
        let hits_deleted = router
            .search_depth0_and_rerank(
                "slab_ops kmem_cache_reap",
                &embedder,
                4,
                3,
                resolve_with_cmap(router.cluster_map()),
            )
            .unwrap();
        assert!(
            !hits_deleted.iter().any(|(pid, _)| *pid == 7 || *pid == 2),
            "deleted File A must return zero ghost hits, got {:?}",
            hits_deleted
        );

        #[cfg(feature = "fs-store")]
        {
            let dir = std::env::temp_dir().join("holix_tdd_m21_005_fs_rerank");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let vdb_path = dir.join("router.vdb");
            let mut fs_router = super::OrionRouter::build_depth0(
                Some(&vdb_path),
                &built.clusters,
                &[],
                built.corpus_mean,
                embedder.dim(),
            )
            .unwrap();
            let fs_hits = fs_router
                .search_depth0_and_rerank("net_rx_poll", &embedder, 4, 3, |cids| {
                    let cmap = fs_router.cluster_map();
                    let mut out = Vec::new();
                    for cid in cids {
                        if let Some(c) = cmap.get(*cid) {
                            for &(pid, aid, txt) in &labels_store {
                                if aid == c.asset_id
                                    && pid >= c.start_proj_id
                                    && pid <= c.end_proj_id
                                {
                                    out.push((pid, txt.to_string()));
                                }
                            }
                        }
                    }
                    out
                })
                .unwrap();
            assert_eq!(fs_hits[0].0, 5);
            let _ = fs_router
                .sync_asset_depth0_batch(10, &edited_a, &embedder)
                .unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn depth0_build_splits_giant_assets_under_max_cluster_size() {
        let embedder = FeatureHashEmbedder;
        let labels: Vec<String> = (1..=300)
            .map(|i| format!("header_macro_{i} val_{i}"))
            .collect();
        let inputs: Vec<super::Depth1Input<'_>> = labels
            .iter()
            .enumerate()
            .map(|(idx, lbl)| super::Depth1Input {
                proj_id: (idx as u32) + 1,
                asset_id: 99,
                embed_text: lbl,
                is_doc_commented: false,
                is_boilerplate: false,
            })
            .collect();
        let built = super::build_depth0_centroids(&inputs, &embedder, 1).unwrap();
        assert!(
            built.clusters.len() >= 10,
            "expected >=10 clusters for 300 symbols (max_cluster_size=32), got {}",
            built.clusters.len()
        );
        for (c, _) in &built.clusters {
            let span = (c.end_proj_id - c.start_proj_id) + 1;
            assert!(
                span <= 32,
                "expected every Depth 0 cluster span <= 32, got {span} ({c:?})"
            );
        }
    }
}
