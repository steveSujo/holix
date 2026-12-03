use std::fmt;

use holix_core_verified::coords::Coordinate;
use holix_rs::persist::IndexSnapshot;
use holix_rs::store::{FoldedProjection, IndexStore};

use crate::registry::validate_alias;

/// Anchor fragment within a `holix://<repo>/<rel-path>#<anchor>` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anchor {
    Symbol(String),
    ByteSpan { start: u64, end: u64 },
    PdfPage { page: u32 },
    Timestamp { start_ms: u64, end_ms: u64 },
}

impl fmt::Display for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Symbol(sym) => write!(f, "{sym}"),
            Self::ByteSpan { start, end } => write!(f, "b:{start}-{end}"),
            Self::PdfPage { page } => write!(f, "p:{page}"),
            Self::Timestamp { start_ms, end_ms } => write!(f, "t:{start_ms}-{end_ms}"),
        }
    }
}

/// Target inside a repository addressed by a `holix://` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UriTarget {
    AssetPath {
        rel_path: String,
        anchor: Option<Anchor>,
    },
    Concept {
        label: String,
    },
}

/// Parsed portable `holix://` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolixUri {
    pub repo: String,
    pub target: UriTarget,
}

impl fmt::Display for HolixUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.target {
            UriTarget::AssetPath { rel_path, anchor } => {
                write!(f, "holix://{}/{}", self.repo, rel_path)?;
                if let Some(anchor) = anchor {
                    write!(f, "#{anchor}")?;
                }
                Ok(())
            }
            UriTarget::Concept { label } => {
                write!(f, "holix://{}/@concept/{}", self.repo, label)
            }
        }
    }
}

/// Outcome of resolving a `HolixUri` against an `IndexStore` and `IndexSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTarget {
    Projection {
        proj_id: u32,
        asset_id: u64,
        stale_anchor: bool,
    },
    Concept {
        node_id: u32,
        rank: u32,
        label: String,
    },
}

/// Normalizes a relative asset path (`\` -> `/`, strips leading `./` and `/`, collapses `//`).
pub fn normalize_rel_path(raw: &str) -> String {
    let slash_norm = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in slash_norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    parts.join("/")
}

fn has_parent_traversal(raw: &str) -> bool {
    raw.replace('\\', "/")
        .split('/')
        .any(|seg| seg == "..")
}

fn validate_repo_authority(repo: &str) -> Result<(), String> {
    if repo == "local" {
        return Ok(());
    }
    validate_alias(repo)
}

fn parse_anchor(raw: &str) -> Result<Anchor, String> {
    if raw.is_empty() {
        return Err("URI anchor after '#' must not be empty".to_string());
    }
    if raw.contains('#') {
        return Err(format!("URI anchor '#{raw}' must not contain additional '#'"));
    }
    if let Some(span_str) = raw.strip_prefix("b:") {
        let (start_str, end_str) = span_str
            .split_once('-')
            .ok_or_else(|| format!("invalid byte-span anchor '#{raw}'; expected '#b:<start>-<end>'"))?;
        let start: u64 = start_str
            .parse()
            .map_err(|_| format!("invalid byte-span start in '#{raw}'"))?;
        let end: u64 = end_str
            .parse()
            .map_err(|_| format!("invalid byte-span end in '#{raw}'"))?;
        if start > end {
            return Err(format!("byte-span anchor start ({start}) exceeds end ({end})"));
        }
        return Ok(Anchor::ByteSpan { start, end });
    }
    if let Some(page_str) = raw.strip_prefix("p:") {
        let page: u32 = page_str
            .parse()
            .map_err(|_| format!("invalid PDF page anchor '#{raw}'; expected '#p:<u32>'"))?;
        return Ok(Anchor::PdfPage { page });
    }
    if let Some(ts_str) = raw.strip_prefix("t:") {
        let (start_str, end_str) = ts_str
            .split_once('-')
            .ok_or_else(|| format!("invalid timestamp anchor '#{raw}'; expected '#t:<start>-<end>'"))?;
        let start_ms: u64 = start_str
            .parse()
            .map_err(|_| format!("invalid timestamp start in '#{raw}'"))?;
        let end_ms: u64 = end_str
            .parse()
            .map_err(|_| format!("invalid timestamp end in '#{raw}'"))?;
        if start_ms > end_ms {
            return Err(format!(
                "timestamp anchor start ({start_ms}) exceeds end ({end_ms})"
            ));
        }
        return Ok(Anchor::Timestamp { start_ms, end_ms });
    }
    Ok(Anchor::Symbol(raw.to_string()))
}

/// Parses `holix://<repo>/<rel-path>[#<anchor>]` or `holix://<repo>/@concept/<label>`.
pub fn parse_uri(raw: &str) -> Result<HolixUri, String> {
    let rest = raw
        .strip_prefix("holix://")
        .ok_or_else(|| format!("URI must start with 'holix://': '{raw}'"))?;
    let (repo, path_and_frag) = rest
        .split_once('/')
        .ok_or_else(|| format!("URI missing repository path segment: '{raw}'"))?;
    validate_repo_authority(repo)?;

    let (raw_path, anchor) = match path_and_frag.split_once('#') {
        Some((p, frag)) => (p, Some(parse_anchor(frag)?)),
        None => (path_and_frag, None),
    };

    if let Some(label) = raw_path.strip_prefix("@concept/") {
        if label.is_empty() {
            return Err(format!("concept URI missing label: '{raw}'"));
        }
        if anchor.is_some() {
            return Err(format!("concept URI must not include '#' anchor: '{raw}'"));
        }
        return Ok(HolixUri {
            repo: repo.to_string(),
            target: UriTarget::Concept {
                label: label.to_string(),
            },
        });
    }

    if has_parent_traversal(raw_path) {
        return Err(format!("URI path must not contain '..': '{raw}'"));
    }
    let rel_path = normalize_rel_path(raw_path);
    if rel_path.is_empty() {
        return Err(format!("URI missing relative asset path: '{raw}'"));
    }

    Ok(HolixUri {
        repo: repo.to_string(),
        target: UriTarget::AssetPath { rel_path, anchor },
    })
}

/// Formats a `holix://<repo>/<rel-path>#<anchor>` reference for a projection coordinate.
#[allow(dead_code)]
pub fn format_projection_ref(repo: &str, asset_uri: &str, coord: Coordinate) -> String {
    let rel_path = normalize_rel_path(asset_uri);
    let anchor = match coord {
        Coordinate::TextRange {
            start_char,
            end_char,
        } => Anchor::ByteSpan {
            start: start_char,
            end: end_char,
        },
        Coordinate::BinarySpan {
            byte_offset,
            length,
        } => Anchor::ByteSpan {
            start: byte_offset,
            end: byte_offset.saturating_add(length),
        },
        Coordinate::PdfRegion { page, .. } => Anchor::PdfPage { page },
        Coordinate::MediaTimestamp { start_ms, end_ms } => Anchor::Timestamp { start_ms, end_ms },
    };
    HolixUri {
        repo: repo.to_string(),
        target: UriTarget::AssetPath {
            rel_path,
            anchor: Some(anchor),
        },
    }
    .to_string()
}

/// Formats a `holix://<repo>/@concept/<label>` reference.
#[allow(dead_code)]
pub fn format_concept_ref(repo: &str, label: &str) -> String {
    HolixUri {
        repo: repo.to_string(),
        target: UriTarget::Concept {
            label: label.to_string(),
        },
    }
    .to_string()
}

fn coord_byte_span(coord: Coordinate) -> Option<(u64, u64)> {
    match coord {
        Coordinate::TextRange {
            start_char,
            end_char,
        } => Some((start_char, end_char)),
        Coordinate::BinarySpan {
            byte_offset,
            length,
        } => Some((byte_offset, byte_offset.saturating_add(length))),
        Coordinate::MediaTimestamp { .. } | Coordinate::PdfRegion { .. } => None,
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn label_matches_symbol(label: &str, sym: &str) -> bool {
    let label_lower = label.to_ascii_lowercase();
    let sym_lower = sym.to_ascii_lowercase();
    if sym_lower.is_empty() {
        return false;
    }
    let bytes = label_lower.as_bytes();
    let mut search_from = 0;
    while let Some(pos) = label_lower[search_from..].find(&sym_lower) {
        let abs = search_from + pos;
        let left_ok = abs == 0 || !is_ident_char(bytes[abs - 1]);
        let right_idx = abs + sym_lower.len();
        let right_ok = right_idx == bytes.len() || !is_ident_char(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        search_from = abs + sym_lower.len();
    }
    false
}

fn find_label_match<'a>(
    projs: &[&'a FoldedProjection],
    target_label: &str,
) -> Option<&'a FoldedProjection> {
    projs
        .iter()
        .copied()
        .find(|p| p.label == target_label)
        .or_else(|| {
            projs
                .iter()
                .copied()
                .find(|p| p.label.eq_ignore_ascii_case(target_label))
        })
        .or_else(|| {
            projs
                .iter()
                .copied()
                .find(|p| label_matches_symbol(&p.label, target_label))
        })
}

/// Resolves a `HolixUri` against an `IndexStore` + `IndexSnapshot`, falling back on stale byte spans.
#[allow(dead_code)]
pub fn resolve_uri(
    uri: &HolixUri,
    store: &IndexStore,
    snap: &IndexSnapshot,
    fallback_label: Option<&str>,
) -> Result<ResolvedTarget, String> {
    match &uri.target {
        UriTarget::Concept { label } => {
            let (node, _) = snap
                .concept_nodes
                .values()
                .find(|(n, _)| n.label == *label)
                .or_else(|| {
                    snap.concept_nodes
                        .values()
                        .find(|(n, _)| n.label.eq_ignore_ascii_case(label))
                })
                .ok_or_else(|| format!("concept '{label}' not found in repo '{}'", uri.repo))?;
            Ok(ResolvedTarget::Concept {
                node_id: node.node_id,
                rank: node.rank,
                label: node.label.clone(),
            })
        }
        UriTarget::AssetPath { rel_path, anchor } => {
            let (asset, _) = snap
                .assets
                .values()
                .find(|(a, _)| normalize_rel_path(&a.uri) == *rel_path)
                .ok_or_else(|| format!("asset '{rel_path}' not found in repo '{}'", uri.repo))?;
            let projs: Vec<&FoldedProjection> = store
                .projections()
                .iter()
                .filter(|p| p.asset_id == asset.asset_id)
                .collect();
            if projs.is_empty() {
                return Err(format!("asset '{rel_path}' has no projections"));
            }

            match anchor {
                None => Ok(ResolvedTarget::Projection {
                    proj_id: projs[0].id,
                    asset_id: asset.asset_id,
                    stale_anchor: false,
                }),
                Some(Anchor::ByteSpan { start, end }) => {
                    if let Some(exact) = projs
                        .iter()
                        .copied()
                        .find(|p| coord_byte_span(p.coord) == Some((*start, *end)))
                    {
                        return Ok(ResolvedTarget::Projection {
                            proj_id: exact.id,
                            asset_id: asset.asset_id,
                            stale_anchor: false,
                        });
                    }
                    // Drift fallback: prefer matching label if provided, else nearest span in asset.
                    if let Some(lbl) = fallback_label {
                        if let Some(by_lbl) = find_label_match(&projs, lbl) {
                            return Ok(ResolvedTarget::Projection {
                                proj_id: by_lbl.id,
                                asset_id: asset.asset_id,
                                stale_anchor: true,
                            });
                        }
                    }
                    let nearest = projs
                        .iter()
                        .copied()
                        .filter_map(|p| {
                            let (ps, pe) = coord_byte_span(p.coord)?;
                            let overlaps = ps < *end && *start < pe;
                            let dist = ps.abs_diff(*start).saturating_add(pe.abs_diff(*end));
                            Some((!overlaps, dist, p))
                        })
                        .min_by_key(|(no_overlap, dist, p)| (*no_overlap, *dist, p.id))
                        .map(|(_, _, p)| p)
                        .unwrap_or(projs[0]);
                    Ok(ResolvedTarget::Projection {
                        proj_id: nearest.id,
                        asset_id: asset.asset_id,
                        stale_anchor: true,
                    })
                }
                Some(Anchor::PdfPage { page }) => {
                    if let Some(exact) = projs.iter().copied().find(|p| {
                        matches!(p.coord, Coordinate::PdfRegion { page: p_num, .. } if p_num == *page)
                    }) {
                        return Ok(ResolvedTarget::Projection {
                            proj_id: exact.id,
                            asset_id: asset.asset_id,
                            stale_anchor: false,
                        });
                    }
                    let nearest = projs
                        .iter()
                        .copied()
                        .filter_map(|p| match p.coord {
                            Coordinate::PdfRegion { page: p_num, .. } => {
                                Some((p_num.abs_diff(*page), p))
                            }
                            _ => None,
                        })
                        .min_by_key(|(dist, p)| (*dist, p.id))
                        .map(|(_, p)| p)
                        .ok_or_else(|| {
                            format!("asset '{rel_path}' has no PDF page projections for '#p:{page}'")
                        })?;
                    Ok(ResolvedTarget::Projection {
                        proj_id: nearest.id,
                        asset_id: asset.asset_id,
                        stale_anchor: true,
                    })
                }
                Some(Anchor::Timestamp { start_ms, end_ms }) => {
                    if let Some(exact) = projs.iter().copied().find(|p| {
                        matches!(
                            p.coord,
                            Coordinate::MediaTimestamp {
                                start_ms: s,
                                end_ms: e
                            } if s == *start_ms && e == *end_ms
                        )
                    }) {
                        return Ok(ResolvedTarget::Projection {
                            proj_id: exact.id,
                            asset_id: asset.asset_id,
                            stale_anchor: false,
                        });
                    }
                    let nearest = projs
                        .iter()
                        .copied()
                        .filter_map(|p| match p.coord {
                            Coordinate::MediaTimestamp {
                                start_ms: ps,
                                end_ms: pe,
                            } => {
                                let overlaps = ps < *end_ms && *start_ms < pe;
                                let dist = ps
                                    .abs_diff(*start_ms)
                                    .saturating_add(pe.abs_diff(*end_ms));
                                Some((!overlaps, dist, p))
                            }
                            _ => None,
                        })
                        .min_by_key(|(no_overlap, dist, p)| (*no_overlap, *dist, p.id))
                        .map(|(_, _, p)| p)
                        .ok_or_else(|| {
                            format!(
                                "asset '{rel_path}' has no media timestamp projections for '#t:{start_ms}-{end_ms}'"
                            )
                        })?;
                    Ok(ResolvedTarget::Projection {
                        proj_id: nearest.id,
                        asset_id: asset.asset_id,
                        stale_anchor: true,
                    })
                }
                Some(Anchor::Symbol(sym)) => {
                    if let Some(matched) = find_label_match(&projs, sym) {
                        return Ok(ResolvedTarget::Projection {
                            proj_id: matched.id,
                            asset_id: asset.asset_id,
                            stale_anchor: false,
                        });
                    }
                    let sym_lower = sym.to_ascii_lowercase();
                    if let Some(sub) = projs
                        .iter()
                        .copied()
                        .find(|p| p.label.to_ascii_lowercase().contains(&sym_lower))
                    {
                        return Ok(ResolvedTarget::Projection {
                            proj_id: sub.id,
                            asset_id: asset.asset_id,
                            stale_anchor: false,
                        });
                    }
                    Err(format!(
                        "symbol '#{sym}' not found in asset '{rel_path}'"
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use holix_core_verified::coords::{BoundingBox, Coordinate, Modality};
    use holix_core_verified::tokens::TokenKind;
    use holix_rs::lattice_index::ConceptNode;
    use holix_rs::persist::IndexSnapshot;
    use holix_rs::store::{AssetRecord, FoldedProjection, IndexStore};

    use super::*;

    fn sample_snapshot_and_store() -> (IndexSnapshot, IndexStore) {
        let mut assets = BTreeMap::new();
        assets.insert(
            1,
            (
                AssetRecord {
                    asset_id: 1,
                    modality: Modality::Text,
                    payload_len: 2000,
                    uri: normalize_rel_path(r"crates\holix-pdf-rs\src\tiler.rs"),
                    mtime_ms: 1000,
                    locator: None,
                    immutable: false,
                    tags: BTreeMap::new(),
                },
                111,
            ),
        );
        assets.insert(
            2,
            (
                AssetRecord {
                    asset_id: 2,
                    modality: Modality::Pdf,
                    payload_len: 5000,
                    uri: "docs/spec.pdf".to_string(),
                    mtime_ms: 1000,
                    locator: None,
                    immutable: false,
                    tags: BTreeMap::new(),
                },
                222,
            ),
        );

        let mut projections = BTreeMap::new();
        projections.insert(
            10,
            FoldedProjection {
                id: 10,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 812,
                    end_char: 890,
                },
                layer_tokens: vec![12],
                kinds: vec![TokenKind::Semantic],
                label: "pub fn plan_page_tiles(".to_string(),
            },
        );
        projections.insert(
            11,
            FoldedProjection {
                id: 11,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 1200,
                    end_char: 1320,
                },
                layer_tokens: vec![15],
                kinds: vec![TokenKind::Semantic],
                label: "pub fn extract_tile_rgb(".to_string(),
            },
        );
        projections.insert(
            20,
            FoldedProjection {
                id: 20,
                asset_id: 2,
                modality: Modality::Pdf,
                extractor_id: 2,
                coord: Coordinate::PdfRegion {
                    page: 12,
                    bbox: BoundingBox {
                        x: 0,
                        y: 0,
                        width: 100,
                        height: 100,
                    },
                },
                layer_tokens: vec![24],
                kinds: vec![TokenKind::Semantic],
                label: "Page 12 Mirage OCR".to_string(),
            },
        );

        let mut concept_nodes = BTreeMap::new();
        concept_nodes.insert(
            99,
            (
                ConceptNode {
                    node_id: 99,
                    rank: 2,
                    label: "pdf-tiling".to_string(),
                },
                "PDF page tiling architecture".to_string(),
            ),
        );

        let snap = IndexSnapshot {
            assets,
            projections,
            projection_callees: BTreeMap::new(),
            concept_nodes,
            edges: Vec::new(),
            blackboard: Vec::new(),
            roots: BTreeSet::new(),
        };
        let (store, _lattice, _bb, _next_id) = snap.restore().expect("restore store");
        (snap, store)
    }

    #[test]
    fn round_trips_file_byte_pdf_symbol_and_concept_uris() {
        let cases = [
            "holix://crate-a/src/lib.rs#b:797-870",
            "holix://crate-a/docs/spec.pdf#p:12",
            "holix://crate-a/media/clip.mp4#t:1000-2500",
            "holix://local/crates/holix-pdf-rs/src/tiler.rs#plan_page_tiles",
            "holix://dmz/@concept/pdf-tiling",
            "holix://crate-a/README.md",
        ];
        for raw in cases {
            let parsed = parse_uri(raw).unwrap_or_else(|e| panic!("failed to parse {raw}: {e}"));
            assert_eq!(parsed.to_string(), raw);
        }

        let formatted = format_projection_ref(
            "crate-a",
            r"crates\holix-pdf-rs\src\tiler.rs",
            Coordinate::TextRange {
                start_char: 797,
                end_char: 870,
            },
        );
        assert_eq!(
            formatted,
            "holix://crate-a/crates/holix-pdf-rs/src/tiler.rs#b:797-870"
        );
        let formatted_ts = format_projection_ref(
            "crate-a",
            "media/clip.mp4",
            Coordinate::MediaTimestamp {
                start_ms: 1000,
                end_ms: 2500,
            },
        );
        assert_eq!(
            formatted_ts,
            "holix://crate-a/media/clip.mp4#t:1000-2500"
        );
        assert_eq!(
            format_concept_ref("dmz", "pdf-tiling"),
            "holix://dmz/@concept/pdf-tiling"
        );
    }

    #[test]
    fn rejects_invalid_uris() {
        assert!(parse_uri("http://crate-a/src/lib.rs").is_err());
        assert!(parse_uri("holix://local/../secret.rs").is_err());
        assert!(parse_uri("holix://crate-a/src/lib.rs#b:900-100").is_err());
        assert!(parse_uri("holix://crate-a/src/lib.rs#t:900-100").is_err());
        assert!(parse_uri("holix://crate-a/src/lib.rs#foo#bar").is_err());
        assert!(parse_uri("holix://crate-a/src/lib.rs#").is_err());
        assert!(parse_uri("holix://self/src/lib.rs").is_err());
        assert!(parse_uri("holix://dmz/@concept/").is_err());
    }

    #[test]
    fn resolves_uris_normalizes_paths_and_falls_back_on_stale_bytes() {
        let (snap, store) = sample_snapshot_and_store();

        // Windows backslash path normalizes and resolves symbol anchor.
        let win_uri =
            parse_uri(r"holix://crate-a/.\crates\holix-pdf-rs\src\tiler.rs#plan_page_tiles")
                .expect("parse windows path");
        assert_eq!(
            resolve_uri(&win_uri, &store, &snap, None).expect("resolve symbol"),
            ResolvedTarget::Projection {
                proj_id: 10,
                asset_id: 1,
                stale_anchor: false,
            }
        );

        // Exact byte span resolves without stale flag.
        let exact_uri =
            parse_uri("holix://crate-a/crates/holix-pdf-rs/src/tiler.rs#b:812-890")
                .expect("parse exact byte");
        assert_eq!(
            resolve_uri(&exact_uri, &store, &snap, None).expect("resolve exact"),
            ResolvedTarget::Projection {
                proj_id: 10,
                asset_id: 1,
                stale_anchor: false,
            }
        );

        // Drifted byte span falls back to nearest projection / label and flags stale_anchor=true.
        let drifted_uri =
            parse_uri("holix://crate-a/crates/holix-pdf-rs/src/tiler.rs#b:797-870")
                .expect("parse drifted byte");
        assert_eq!(
            resolve_uri(&drifted_uri, &store, &snap, Some("plan_page_tiles"))
                .expect("resolve drifted"),
            ResolvedTarget::Projection {
                proj_id: 10,
                asset_id: 1,
                stale_anchor: true,
            }
        );

        // PDF page anchor + Concept URI resolution.
        let pdf_uri = parse_uri("holix://crate-a/docs/spec.pdf#p:12").expect("parse pdf");
        assert_eq!(
            resolve_uri(&pdf_uri, &store, &snap, None).expect("resolve pdf"),
            ResolvedTarget::Projection {
                proj_id: 20,
                asset_id: 2,
                stale_anchor: false,
            }
        );

        let concept_uri =
            parse_uri("holix://dmz/@concept/pdf-tiling").expect("parse concept");
        assert_eq!(
            resolve_uri(&concept_uri, &store, &snap, None).expect("resolve concept"),
            ResolvedTarget::Concept {
                node_id: 99,
                rank: 2,
                label: "pdf-tiling".to_string(),
            }
        );
    }
}
