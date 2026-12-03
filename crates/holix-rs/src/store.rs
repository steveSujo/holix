use std::collections::{BTreeMap, HashMap};

use holix_core_verified::coords::{validate_coordinate, Coordinate, Modality};
use holix_core_verified::retrieval::CandidateCore;
use holix_core_verified::tokens::{projection_is_only_opaque, unfold_token_count, TokenKind};

/// Errors emitted by the index-only asset and projection store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    AssetAlreadyExists,
    UnknownAsset,
    InvalidCoordinate,
    DuplicateProjection,
    InvalidProjectionTokens,
}

/// Index-only asset metadata record storing `payload_len` and `mtime_ms` without copying raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRecord {
    pub asset_id: u64,
    pub modality: Modality,
    pub payload_len: u64,
    pub uri: String,
    pub mtime_ms: u64,
    pub locator: Option<String>,
    pub immutable: bool,
    pub tags: BTreeMap<String, String>,
}

/// Contiguous `Depth 1` projection range belonging to one `Depth 0` semantic centroid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Depth0Cluster {
    pub cluster_id: u64,
    pub asset_id: u64,
    pub start_proj_id: u32,
    pub end_proj_id: u32,
}

/// Multi-layer folded token projection anchored to a validated asset coordinate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedProjection {
    pub id: u32,
    pub asset_id: u64,
    pub modality: Modality,
    pub extractor_id: u32,
    pub coord: Coordinate,
    pub layer_tokens: Vec<u32>,
    pub kinds: Vec<TokenKind>,
    pub label: String,
}

impl FoldedProjection {
    /// Returns the overflow-safe unfolded token count up to `depth` layers.
    pub fn unfolded_tokens(&self, depth: usize) -> Option<u32> {
        unfold_token_count(&self.layer_tokens, depth)
    }

    /// Returns `true` when every token in this projection is `OpaqueTransport`.
    pub fn is_only_opaque(&self) -> bool {
        projection_is_only_opaque(&self.kinds)
    }
}

/// Summary of an in-memory `upsert_bytes` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeltaStats {
    pub asset_id: u64,
    pub inserted: usize,
    pub removed: usize,
}

/// Logical slice produced by a [`Slicer`] for byte-level ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceSpec {
    pub coord: Coordinate,
    pub layer_tokens: Vec<u32>,
    pub kinds: Vec<TokenKind>,
    pub label: String,
    pub extractor_id: u32,
}

/// Pluggable domain slicer turning raw byte payloads into index-only projections.
pub trait Slicer {
    fn slice(&self, uri: &str, bytes: &[u8]) -> Result<Vec<SliceSpec>, StoreError>;
}

/// Minimal zero-dependency line/block text slicer for `upsert_bytes`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultTextSlicer;

impl Slicer for DefaultTextSlicer {
    fn slice(&self, _uri: &str, bytes: &[u8]) -> Result<Vec<SliceSpec>, StoreError> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(bytes);
        let first_line = text.lines().next().unwrap_or("").trim();
        let label = if first_line.is_empty() {
            "text-block".to_string()
        } else {
            first_line.chars().take(96).collect()
        };
        let token_est = u32::try_from(text.split_whitespace().count().max(1)).unwrap_or(u32::MAX);
        Ok(vec![SliceSpec {
            coord: Coordinate::BinarySpan {
                byte_offset: 0,
                length: bytes.len() as u64,
            },
            layer_tokens: vec![token_est],
            kinds: vec![TokenKind::Semantic],
            label,
            extractor_id: 1,
        }])
    }
}

/// Splits identifiers and prose into normalized lowercase tokens (camelCase + snake_case).
pub fn split_lexical_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        let chars: Vec<char> = raw.chars().collect();
        let mut start = 0usize;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let curr = chars[i];
            let is_camel = prev.is_lowercase() && curr.is_uppercase();
            if is_camel {
                let part: String = chars[start..i].iter().collect();
                let lower = part.to_ascii_lowercase();
                if lower.len() >= 2 {
                    out.push(lower);
                }
                start = i;
            }
        }
        let tail: String = chars[start..].iter().collect();
        let lower = tail.to_ascii_lowercase();
        if lower.len() >= 2 {
            out.push(lower);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// In-memory index-only store validating every projection coordinate against its asset.
#[derive(Debug, Default)]
pub struct IndexStore {
    assets: HashMap<u64, AssetRecord>,
    projections: Vec<FoldedProjection>,
    proj_by_id: HashMap<u32, usize>,
    lexical_index: BTreeMap<String, Vec<u32>>,
    projection_callees: BTreeMap<u32, String>,
}

impl IndexStore {
    /// Creates an empty `IndexStore`.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_projection_callees(&mut self, proj_id: u32, callees: String) {
        self.projection_callees.insert(proj_id, callees);
    }

    pub fn projection_callees(&self) -> &BTreeMap<u32, String> {
        &self.projection_callees
    }

    /// Registers an asset's metadata (`payload_len`, `modality`, `uri`) without storing raw bytes.
    pub fn register_asset(&mut self, asset: AssetRecord) -> Result<(), StoreError> {
        if self.assets.contains_key(&asset.asset_id) {
            return Err(StoreError::AssetAlreadyExists);
        }
        self.assets.insert(asset.asset_id, asset);
        Ok(())
    }

    /// Looks up an asset by ID.
    pub fn asset(&self, asset_id: u64) -> Option<&AssetRecord> {
        self.assets.get(&asset_id)
    }

    /// Inserts a `FoldedProjection` after validating its `Coordinate` against `asset.payload_len`.
    pub fn insert_projection(&mut self, proj: FoldedProjection) -> Result<(), StoreError> {
        let asset = self
            .assets
            .get(&proj.asset_id)
            .ok_or(StoreError::UnknownAsset)?;
        if !validate_coordinate(proj.coord, asset.payload_len) {
            return Err(StoreError::InvalidCoordinate);
        }
        if proj.kinds.is_empty() || proj.unfolded_tokens(proj.layer_tokens.len()).is_none() {
            return Err(StoreError::InvalidProjectionTokens);
        }
        if self.proj_by_id.contains_key(&proj.id) {
            return Err(StoreError::DuplicateProjection);
        }
        let idx = self.projections.len();
        self.proj_by_id.insert(proj.id, idx);
        for tok in split_lexical_tokens(&proj.label) {
            self.lexical_index.entry(tok).or_default().push(proj.id);
        }
        self.projections.push(proj);
        Ok(())
    }

    /// Upserts an asset and its projections directly from an in-memory byte slice.
    pub fn upsert_bytes(
        &mut self,
        uri: &str,
        bytes: &[u8],
        slicer: &dyn Slicer,
    ) -> Result<DeltaStats, StoreError> {
        let removed = if self.remove_uri(uri) { 1 } else { 0 };
        let next_asset_id = self.assets.keys().copied().max().unwrap_or(0) + 1;
        self.register_asset(AssetRecord {
            asset_id: next_asset_id,
            modality: Modality::Text,
            payload_len: bytes.len() as u64,
            uri: uri.to_string(),
            mtime_ms: 0,
            locator: None,
            immutable: false,
            tags: BTreeMap::new(),
        })?;
        let specs = slicer.slice(uri, bytes)?;
        let mut next_proj_id = self.projections.iter().map(|p| p.id).max().unwrap_or(0) + 1;
        let mut inserted = 0usize;
        for spec in specs {
            self.insert_projection(FoldedProjection {
                id: next_proj_id,
                asset_id: next_asset_id,
                modality: Modality::Text,
                extractor_id: spec.extractor_id,
                coord: spec.coord,
                layer_tokens: spec.layer_tokens,
                kinds: spec.kinds,
                label: spec.label,
            })?;
            next_proj_id = next_proj_id.saturating_add(1);
            inserted += 1;
        }
        Ok(DeltaStats {
            asset_id: next_asset_id,
            inserted,
            removed,
        })
    }

    /// Removes all assets and projections matching `uri` and updates the lexical index.
    pub fn remove_uri(&mut self, uri: &str) -> bool {
        let doomed_assets: Vec<u64> = self
            .assets
            .values()
            .filter(|a| a.uri == uri)
            .map(|a| a.asset_id)
            .collect();
        if doomed_assets.is_empty() {
            return false;
        }
        for aid in &doomed_assets {
            self.assets.remove(aid);
        }
        let mut removed_projs = std::collections::HashSet::new();
        self.projections.retain(|p| {
            if doomed_assets.contains(&p.asset_id) {
                removed_projs.insert(p.id);
                false
            } else {
                true
            }
        });
        if !removed_projs.is_empty() {
            self.proj_by_id.clear();
            for (idx, p) in self.projections.iter().enumerate() {
                self.proj_by_id.insert(p.id, idx);
            }
            self.lexical_index.retain(|_, ids| {
                ids.retain(|id| !removed_projs.contains(id));
                !ids.is_empty()
            });
        }
        true
    }

    /// Searches the pure-Rust in-memory inverted lexical index without SQLite.
    pub fn search_lexical(&self, query: &str, limit: usize) -> Vec<u32> {
        if limit == 0 {
            return Vec::new();
        }
        let tokens = split_lexical_tokens(query);
        if tokens.is_empty() {
            return Vec::new();
        }
        let mut scores: HashMap<u32, usize> = HashMap::new();
        for tok in tokens {
            if let Some(ids) = self.lexical_index.get(&tok) {
                for &id in ids {
                    *scores.entry(id).or_default() += 1;
                }
            }
        }
        let mut ranked: Vec<(u32, usize)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(limit).map(|(id, _)| id).collect()
    }

    /// Looks up a projection by ID.
    pub fn projection(&self, proj_id: u32) -> Option<&FoldedProjection> {
        let &idx = self.proj_by_id.get(&proj_id)?;
        self.projections.get(idx)
    }

    /// Returns all stored projections in insertion order.
    pub fn projections(&self) -> &[FoldedProjection] {
        &self.projections
    }

    /// Computes unfolded token count for `proj_id` at `depth`.
    pub fn unfolded_tokens(&self, proj_id: u32, depth: usize) -> Option<u32> {
        self.projection(proj_id)?.unfolded_tokens(depth)
    }

    /// Builds `(proj_id, CandidateCore)` pairs at `depth` for budget-bounded retrieval.
    pub fn candidates(&self, depth: usize) -> Vec<(u32, CandidateCore)> {
        self.candidates_matching(depth, None)
    }

    /// Looks up a single projection's `CandidateCore` at `depth` in `O(1)` without scanning the store.
    pub fn candidate_for_projection(&self, proj_id: u32, depth: usize) -> Option<CandidateCore> {
        let proj = self.projection(proj_id)?;
        let asset = self.assets.get(&proj.asset_id)?;
        let token_count = proj.unfolded_tokens(depth)?;
        Some(CandidateCore {
            asset_id: proj.asset_id,
            modality: proj.modality,
            extractor_id: proj.extractor_id,
            coord: proj.coord,
            payload_len: asset.payload_len,
            token_count,
        })
    }

    /// Builds `(proj_id, CandidateCore)` pairs at `depth`, optionally filtered case-insensitively by `query` against `asset.uri` and `proj.label`.
    pub fn candidates_matching(&self, depth: usize, query: Option<&str>) -> Vec<(u32, CandidateCore)> {
        self.candidates_matching_for_asset(None, depth, query)
    }

    /// Builds `(proj_id, CandidateCore)` pairs at `depth`, filtering by `required_asset_id` before any string allocations.
    pub fn candidates_matching_for_asset(
        &self,
        required_asset_id: Option<u64>,
        depth: usize,
        query: Option<&str>,
    ) -> Vec<(u32, CandidateCore)> {
        let q_lower = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let mut out = Vec::new();
        for proj in &self.projections {
            if let Some(req_aid) = required_asset_id {
                if proj.asset_id != req_aid {
                    continue;
                }
            }
            let Some(asset) = self.assets.get(&proj.asset_id) else {
                continue;
            };
            if let Some(ref needle) = q_lower {
                let uri_lower = asset.uri.to_lowercase();
                let label_lower = proj.label.to_lowercase();
                let exact = uri_lower.contains(needle) || label_lower.contains(needle);
                let terms_match = !exact && {
                    let mut terms = needle.split_whitespace().peekable();
                    terms.peek().is_some()
                        && terms.all(|t| uri_lower.contains(t) || label_lower.contains(t))
                };
                if !exact && !terms_match {
                    continue;
                }
            }
            let Some(token_count) = proj.unfolded_tokens(depth) else {
                continue;
            };
            out.push((
                proj.id,
                CandidateCore {
                    asset_id: proj.asset_id,
                    modality: proj.modality,
                    extractor_id: proj.extractor_id,
                    coord: proj.coord,
                    payload_len: asset.payload_len,
                    token_count,
                },
            ));
        }
        out
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn verify_store_coord_and_unfold_no_panic() {
    let payload_len: u64 = kani::any();
    let offset: u64 = kani::any();
    let len: u64 = kani::any();
    let coord = Coordinate::BinarySpan {
        byte_offset: offset,
        length: len,
    };
    let valid = validate_coordinate(coord, payload_len);
    if valid {
        assert!(offset <= payload_len);
    }

    let layers: [u32; 4] = kani::any();
    let d1: usize = kani::any();
    let d2: usize = kani::any();
    kani::assume(d1 <= d2 && d2 <= layers.len());
    if let (Some(c1), Some(c2)) = (
        unfold_token_count(&layers, d1),
        unfold_token_count(&layers, d2),
    ) {
        assert!(c1 <= c2);
    }
}

#[cfg(test)]
mod tests {
    use super::{AssetRecord, FoldedProjection, IndexStore, StoreError};
    use holix_core_verified::coords::{Coordinate, Modality};
    use holix_core_verified::tokens::TokenKind;

    #[test]
    fn validates_coordinates_and_unfolds_folded_tokens() {
        let mut store = IndexStore::new();
        store
            .register_asset(AssetRecord {
                asset_id: 1,
                modality: Modality::Text,
                payload_len: 100,
                uri: "docs/spec.md".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();

        assert_eq!(
            store.insert_projection(FoldedProjection {
                id: 10,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 7,
                coord: Coordinate::TextRange {
                    start_char: 50,
                    end_char: 20,
                },
                layer_tokens: vec![12],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            }),
            Err(StoreError::InvalidCoordinate)
        );

        store
            .insert_projection(FoldedProjection {
                id: 11,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 7,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 64,
                },
                layer_tokens: vec![10, 20, 30],
                kinds: vec![TokenKind::Semantic, TokenKind::OpaqueTransport],
                label: String::new(),
            })
            .unwrap();

        assert_eq!(store.unfolded_tokens(11, 2), Some(30));
        assert_eq!(store.unfolded_tokens(11, 5), Some(60));
        assert!(!store.projection(11).unwrap().is_only_opaque());
    }

    #[test]
    fn upsert_bytes_blob_source_and_in_memory_lexical_index_work_without_sqlite() {
        use crate::hydrate::{
            hash_bytes_64, hydrate_projection_utf8_with_source, hydrate_projection_with_source,
            HydrateError, MemoryBlobSource,
        };

        let mut store = IndexStore::new();
        let bytes = "pub fn computeTileGrid() {}\n// 🚀 rocket".as_bytes();
        let slicer = super::DefaultTextSlicer;
        let stats = store.upsert_bytes("mem://tile.rs", bytes, &slicer).unwrap();
        assert!(stats.inserted >= 1);

        // Pure-Rust camelCase/snake_case inverted token map finds `computeTileGrid` via `tile`.
        let hits = store.search_lexical("tile grid", 8);
        assert!(!hits.is_empty());

        // Read-only BlobSource hydration + independent stale-hash and invalid-UTF-8 guards.
        let mut blobs = MemoryBlobSource::new();
        blobs.insert("mem://tile.rs", bytes.to_vec());
        let proj_id = hits[0];
        let expected_hash = hash_bytes_64(bytes);

        let hydrated = hydrate_projection_utf8_with_source(
            &store,
            proj_id,
            false,
            4096,
            Some(expected_hash),
            &blobs,
        )
        .unwrap();
        assert!(hydrated.contains("computeTileGrid"));

        // 1) Content hash mismatch fails closed without mutating store.
        assert_eq!(
            hydrate_projection_with_source(
                &store,
                proj_id,
                false,
                4096,
                Some(expected_hash ^ 1),
                &blobs,
            ),
            Err(HydrateError::StaleContentHash)
        );
        assert!(store.projection(proj_id).is_some());

        // 2) Invalid UTF-8 byte-boundary slicing fails closed with InvalidUtf8 without mutating store.
        let rocket_offset = bytes.windows(4).position(|w| w == "🚀".as_bytes()).unwrap() as u64;
        let bad_asset_id = 999;
        store
            .register_asset(AssetRecord {
                asset_id: bad_asset_id,
                modality: Modality::Text,
                payload_len: bytes.len() as u64,
                uri: "mem://tile.rs".to_string(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })
            .unwrap();
        let bad_proj_id = 999_001;
        store
            .insert_projection(FoldedProjection {
                id: bad_proj_id,
                asset_id: bad_asset_id,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::BinarySpan {
                    byte_offset: rocket_offset + 1,
                    length: 2,
                },
                layer_tokens: vec![1],
                kinds: vec![TokenKind::Semantic],
                label: "mid-utf8".to_string(),
            })
            .unwrap();
        assert_eq!(
            hydrate_projection_utf8_with_source(&store, bad_proj_id, false, 4096, None, &blobs),
            Err(HydrateError::InvalidUtf8)
        );

        // Remove URI cleans up asset, projections, and lexical index.
        assert!(store.remove_uri("mem://tile.rs"));
        assert!(store.search_lexical("computeTileGrid", 8).is_empty());
    }
}
