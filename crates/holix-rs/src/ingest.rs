use holix_core_verified::codec::{apply_residual_patch, ResidualOp};
use holix_core_verified::coords::{Coordinate, Modality};
use holix_core_verified::tokens::TokenKind;
use holix_pdf_rs::parser::{PageRasterizer, PdfAccessError};
use holix_pdf_rs::ocr_pipeline::{MirageOcrBackend, NeedleBackend};
use holix_pdf_rs::HolixPdfEngine;

use crate::store::{AssetRecord, FoldedProjection, IndexStore, StoreError};

/// Errors emitted during document, code, Markdown, or PDF ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestError {
    Store(StoreError),
    Pdf(PdfAccessError),
    EmptyPayload,
}

impl From<StoreError> for IngestError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<PdfAccessError> for IngestError {
    fn from(err: PdfAccessError) -> Self {
        Self::Pdf(err)
    }
}

/// Estimates a deterministic token count from UTF-8 byte length (minimum 1 token).
fn estimate_text_tokens(byte_len: usize) -> u32 {
    let approx = (byte_len / 4).max(1);
    u32::try_from(approx).unwrap_or(u32::MAX)
}

/// Normalizes a slice preview into a single-line label capped at 120 characters.
pub fn make_projection_label(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if out.chars().count() >= 120 {
            break;
        }
        out.push(mapped);
    }
    out
}

/// Ingests Markdown or source code into `store` by splitting non-empty paragraphs into `TextRange` projections.
pub fn ingest_markdown_or_code(
    store: &mut IndexStore,
    asset_id: u64,
    uri: String,
    modality: Modality,
    extractor_id: u32,
    text: &str,
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError> {
    if text.is_empty() {
        return Err(IngestError::EmptyPayload);
    }
    store.register_asset(AssetRecord {
        asset_id,
        modality,
        payload_len: text.len() as u64,
        uri,
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut start: usize = 0;

    for (idx, b) in bytes.iter().enumerate() {
        if *b == b'\n' && idx > start {
            let line_len = idx - start;
            let proj_id = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            store.insert_projection(FoldedProjection {
                id: proj_id,
                asset_id,
                modality,
                extractor_id,
                coord: Coordinate::TextRange {
                    start_char: start as u64,
                    end_char: idx as u64,
                },
                layer_tokens: vec![estimate_text_tokens(line_len)],
                kinds: vec![TokenKind::Semantic],
                label: make_projection_label(text.get(start..idx).unwrap_or("")),
            })?;
            ids.push(proj_id);
            start = idx + 1;
        } else if *b == b'\n' {
            start = idx + 1;
        }
    }

    if start < bytes.len() {
        let proj_id = *next_proj_id;
        *next_proj_id = next_proj_id.saturating_add(1);
        store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: start as u64,
                end_char: bytes.len() as u64,
            },
            layer_tokens: vec![estimate_text_tokens(bytes.len() - start)],
            kinds: vec![TokenKind::Semantic],
            label: make_projection_label(text.get(start..).unwrap_or("")),
        })?;
        ids.push(proj_id);
    }

    Ok(ids)
}

/// Ingests a PDF payload through `HolixPdfEngine` into `store`, preserving Layer 1 fail-closed bounds.
#[allow(clippy::too_many_arguments)]
pub fn ingest_pdf<R, O, N>(
    store: &mut IndexStore,
    engine: &HolixPdfEngine<R, O, N>,
    asset_id: u64,
    uri: String,
    extractor_id: u32,
    bytes: &[u8],
    has_encrypt_dict: bool,
    xref_span: Option<(u64, u64)>,
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError>
where
    R: PageRasterizer,
    O: MirageOcrBackend,
    N: NeedleBackend,
{
    let regions = engine.process_document(bytes, has_encrypt_dict, xref_span)?;
    store.register_asset(AssetRecord {
        asset_id,
        modality: Modality::Pdf,
        payload_len: bytes.len() as u64,
        uri,
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let mut ids = Vec::with_capacity(regions.len());
    for region in regions {
        let proj_id = *next_proj_id;
        *next_proj_id = next_proj_id.saturating_add(1);
        let layer_tokens: Vec<u32> = if region.windows.is_empty() {
            vec![1]
        } else {
            region.windows.iter().map(|w| w.used_tokens).collect()
        };
        store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality: Modality::Pdf,
            extractor_id,
            coord: region.coord,
            layer_tokens,
            kinds: vec![region.token_kind],
            label: make_projection_label(&format!("pdf:{:?}", region.coord)),
        })?;
        ids.push(proj_id);
    }
    Ok(ids)
}

/// Atomically patches a perceptual buffer using Layer 1 `apply_residual_patch`.
pub fn patch_perceptual_buffer(buf: &mut [u8], ops: &[ResidualOp]) -> bool {
    apply_residual_patch(buf, ops)
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn yaml_kv_value<'a>(trimmed_line: &'a str, key: &str) -> Option<&'a str> {
    let without_dash = trimmed_line
        .strip_prefix("- ")
        .map(str::trim_start)
        .unwrap_or(trimmed_line);
    let rest = without_dash.strip_prefix(key)?;
    let val = rest.trim_start().strip_prefix(':')?;
    let clean = unquote_yaml_scalar(val);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn is_yaml_section_start(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..." {
        return false;
    }
    if !line.starts_with(' ') && !line.starts_with('\t') && trimmed.contains(':') {
        return true;
    }
    trimmed.starts_with("- id:") || trimmed.starts_with("- epic:") || trimmed.starts_with("- name:")
}

fn yaml_section_label(section: &str) -> String {
    let mut id_val: Option<&str> = None;
    let mut title_val: Option<&str> = None;
    let mut first_line: Option<&str> = None;

    for line in section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..." {
            continue;
        }
        if first_line.is_none() {
            first_line = Some(trimmed);
        }
        if id_val.is_none() {
            id_val = yaml_kv_value(trimmed, "id").or_else(|| yaml_kv_value(trimmed, "epic"));
        }
        if title_val.is_none() {
            title_val =
                yaml_kv_value(trimmed, "title").or_else(|| yaml_kv_value(trimmed, "name"));
        }
    }

    match (id_val, title_val) {
        (Some(id), Some(title)) => make_projection_label(&format!("{id}: {title}")),
        (Some(id), None) => make_projection_label(id),
        (None, _) => make_projection_label(first_line.unwrap_or("yaml")),
    }
}

/// Deterministic YAML slicer emitting `TASK-*` / `STORY-*` / top-level `TextRange` projections.
pub fn ingest_yaml(
    store: &mut IndexStore,
    asset_id: u64,
    uri: String,
    extractor_id: u32,
    text: &str,
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError> {
    if text.is_empty() {
        return Err(IngestError::EmptyPayload);
    }
    store.register_asset(AssetRecord {
        asset_id,
        modality: Modality::Text,
        payload_len: text.len() as u64,
        uri,
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let mut boundaries: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if is_yaml_section_start(line) {
            boundaries.push(offset);
        }
        offset += raw_line.len();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, &start) in boundaries.iter().enumerate() {
        let raw_end = boundaries.get(idx + 1).copied().unwrap_or(text.len());
        let mut end = raw_end;
        while end > start && text.as_bytes()[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if end > start {
            ranges.push((start, end));
        }
    }
    if ranges.is_empty() {
        ranges.push((0, text.len()));
    }

    let mut ids = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        let slice = text.get(start..end).unwrap_or("");
        let proj_id = *next_proj_id;
        *next_proj_id = next_proj_id.saturating_add(1);
        store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality: Modality::Text,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: start as u64,
                end_char: end as u64,
            },
            layer_tokens: vec![estimate_text_tokens(end - start)],
            kinds: vec![TokenKind::Semantic],
            label: yaml_section_label(slice),
        })?;
        ids.push(proj_id);
    }

    Ok(ids)
}

/// Supported source languages for Tree-sitter AST symbol slicing.
#[cfg(feature = "tree-sitter-ast")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstLanguage {
    Rust,
    Python,
    Markdown,
}

/// Deterministic Tree-sitter AST slicer emitting Fold Layer 1 symbol projections.
#[cfg(feature = "tree-sitter-ast")]
pub fn ingest_tree_sitter_ast(
    store: &mut IndexStore,
    asset_id: u64,
    uri: String,
    extractor_id: u32,
    lang: AstLanguage,
    text: &str,
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError> {
    if text.is_empty() {
        return Err(IngestError::EmptyPayload);
    }
    let mut parser = tree_sitter::Parser::new();
    match lang {
        AstLanguage::Rust => parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .map_err(|_| IngestError::EmptyPayload)?,
        AstLanguage::Python => parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .map_err(|_| IngestError::EmptyPayload)?,
        AstLanguage::Markdown => parser
            .set_language(&tree_sitter_md::LANGUAGE.into())
            .map_err(|_| IngestError::EmptyPayload)?,
    }
    let Some(tree) = parser.parse(text, None) else {
        return ingest_markdown_or_code(
            store,
            asset_id,
            uri,
            Modality::Text,
            extractor_id,
            text,
            next_proj_id,
        );
    };
    store.register_asset(AssetRecord {
        asset_id,
        modality: Modality::Text,
        payload_len: text.len() as u64,
        uri,
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut ids = Vec::new();
    for child in root.children(&mut cursor) {
        let start = child.start_byte();
        let end = child.end_byte();
        if end > start && end <= text.len() {
            let proj_id = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            store.insert_projection(FoldedProjection {
                id: proj_id,
                asset_id,
                modality: Modality::Text,
                extractor_id,
                coord: Coordinate::TextRange {
                    start_char: start as u64,
                    end_char: end as u64,
                },
                layer_tokens: vec![estimate_text_tokens(end - start)],
                kinds: vec![TokenKind::Semantic],
                label: make_projection_label(text.get(start..end).unwrap_or(child.kind())),
            })?;
            ids.push(proj_id);
        }
    }
    Ok(ids)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn verify_ingest_patch_no_panic() {
    let mut buf: [u8; 4] = kani::any();
    let orig = buf;
    let ops = [
        ResidualOp {
            offset: kani::any(),
            byte: kani::any(),
        },
        ResidualOp {
            offset: kani::any(),
            byte: kani::any(),
        },
    ];
    let ok = patch_perceptual_buffer(&mut buf, &ops);
    if !ok {
        assert!(buf == orig);
    }
}

/// Pushes an in-memory payload directly into `snap` under `logical_uri` without touching `std::fs`.
/// Replaces any existing asset sharing `logical_uri` so repeated pushes never create duplicates.
pub fn ingest_bytes(
    snap: &mut crate::persist::IndexSnapshot,
    logical_uri: String,
    locator: Option<String>,
    ext_or_mime: &str,
    bytes: &[u8],
    immutable: bool,
    tags: std::collections::BTreeMap<String, String>,
) -> Result<u64, IngestError> {
    if bytes.is_empty() {
        return Err(IngestError::EmptyPayload);
    }

    let existing_id = snap
        .assets
        .iter()
        .find(|(_, (asset, _))| asset.uri == logical_uri)
        .map(|(&aid, _)| aid);
    let asset_id = match existing_id {
        Some(aid) => {
            snap.drop_asset(aid);
            aid
        }
        None => snap
            .assets
            .keys()
            .max()
            .copied()
            .unwrap_or(0)
            .saturating_add(1),
    };

    let mut next_proj_id = snap
        .projections
        .keys()
        .max()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);

    let ext = ext_or_mime.trim().trim_start_matches('.').to_ascii_lowercase();
    let is_pdf = ext == "pdf" || ext == "application/pdf";
    let mut tmp_store = IndexStore::new();

    if is_pdf {
        let proj_id = next_proj_id;
        let kind = if holix_core_verified::pdf::pdf_bounds::has_pdf_header(bytes) {
            TokenKind::Semantic
        } else {
            TokenKind::OpaqueTransport
        };
        let asset = AssetRecord {
            asset_id,
            modality: Modality::Pdf,
            payload_len: bytes.len() as u64,
            uri: logical_uri.clone(),
            mtime_ms: 0,
            locator,
            immutable,
            tags,
        };
        let proj = FoldedProjection {
            id: proj_id,
            asset_id,
            modality: Modality::Pdf,
            extractor_id: 1,
            coord: Coordinate::BinarySpan {
                byte_offset: 0,
                length: bytes.len() as u64,
            },
            layer_tokens: vec![estimate_text_tokens(bytes.len())],
            kinds: vec![kind],
            label: make_projection_label(&format!("pdf:{logical_uri}")),
        };
        let hash = crate::persist::content_hash_64(bytes);
        snap.assets.insert(asset_id, (asset, hash));
        snap.projections.insert(proj.id, proj);
        return Ok(asset_id);
    }

    let text_opt = std::str::from_utf8(bytes).ok();
    let proj_ids = if let Some(text) = text_opt {
        if ext == "yml" || ext == "yaml" || ext == "application/yaml" || ext == "text/yaml" {
            ingest_yaml(&mut tmp_store, asset_id, logical_uri, 1, text, &mut next_proj_id)?
        } else {
            #[cfg(feature = "tree-sitter-ast")]
            {
                let ast_lang = match ext.as_str() {
                    "rs" | "text/rust" => Some(AstLanguage::Rust),
                    "py" | "text/x-python" => Some(AstLanguage::Python),
                    "md" | "markdown" | "text/markdown" => Some(AstLanguage::Markdown),
                    _ => None,
                };
                if let Some(lang) = ast_lang {
                    ingest_tree_sitter_ast(
                        &mut tmp_store,
                        asset_id,
                        logical_uri,
                        1,
                        lang,
                        text,
                        &mut next_proj_id,
                    )?
                } else {
                    ingest_markdown_or_code(
                        &mut tmp_store,
                        asset_id,
                        logical_uri,
                        Modality::Text,
                        1,
                        text,
                        &mut next_proj_id,
                    )?
                }
            }
            #[cfg(not(feature = "tree-sitter-ast"))]
            {
                ingest_markdown_or_code(
                    &mut tmp_store,
                    asset_id,
                    logical_uri,
                    Modality::Text,
                    1,
                    text,
                    &mut next_proj_id,
                )?
            }
        }
    } else {
        let proj_id = next_proj_id;
        tmp_store.register_asset(AssetRecord {
            asset_id,
            modality: Modality::Binary,
            payload_len: bytes.len() as u64,
            uri: logical_uri.clone(),
            mtime_ms: 0,
            locator: None,
            immutable: false,
            tags: std::collections::BTreeMap::new(),
        })?;
        tmp_store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality: Modality::Binary,
            extractor_id: 1,
            coord: Coordinate::BinarySpan {
                byte_offset: 0,
                length: bytes.len() as u64,
            },
            layer_tokens: vec![estimate_text_tokens(bytes.len())],
            kinds: vec![TokenKind::OpaqueTransport],
            label: make_projection_label(&format!("binary:{logical_uri}")),
        })?;
        vec![proj_id]
    };

    let mut asset = tmp_store
        .asset(asset_id)
        .cloned()
        .ok_or(IngestError::EmptyPayload)?;
    asset.locator = locator;
    asset.immutable = immutable;
    asset.tags = tags;

    let hash = crate::persist::content_hash_64(bytes);
    snap.assets.insert(asset_id, (asset, hash));
    for pid in proj_ids {
        if let Some(proj) = tmp_store.projection(pid) {
            snap.projections.insert(pid, proj.clone());
        }
    }
    Ok(asset_id)
}

#[cfg(test)]
mod tests {
    use super::{ingest_markdown_or_code, ingest_pdf, patch_perceptual_buffer};
    use crate::store::IndexStore;
    use holix_core_verified::codec::ResidualOp;
    use holix_core_verified::coords::Modality;
    use holix_core_verified::pdf::needle_budget::WindowSlice;
    use holix_core_verified::pdf::oracle_gate::OracleGateConfig;
    use holix_core_verified::pdf::tile_geom::{MirageBBox, PageDims, TileRect};
    use holix_core_verified::tokens::TokenKind;
    use holix_pdf_rs::ocr_pipeline::{MirageOcrBackend, MirageOcrResult, NeedleBackend};
    use holix_pdf_rs::parser::{PageRasterizer, PdfAccessError, RasterPage};
    use holix_pdf_rs::{PdfEngineConfig, HolixPdfEngine};

    struct TestRasterizer;
    impl PageRasterizer for TestRasterizer {
        fn page_count(&self, _bytes: &[u8]) -> Result<u32, PdfAccessError> {
            Ok(1)
        }
        fn rasterize_page(
            &self,
            _bytes: &[u8],
            _page_index: u32,
        ) -> Result<RasterPage, PdfAccessError> {
            RasterPage::new(
                PageDims {
                    width: 4,
                    height: 4,
                },
                vec![0u8; 4 * 4 * 3],
            )
        }
    }

    struct TestOcr;
    impl MirageOcrBackend for TestOcr {
        fn recognize_tile(
            &self,
            _tile_rgb: &[u8],
            _tile: TileRect,
        ) -> Result<Vec<MirageOcrResult>, PdfAccessError> {
            Ok(vec![MirageOcrResult {
                raw_bbox: MirageBBox {
                    x1: 0,
                    y1: 0,
                    x2: 500,
                    y2: 500,
                },
                line_tokens: vec![120],
                ocr_bps: 9100,
                has_ungrounded_fields: false,
                has_non_latin_fallback: false,
            }])
        }
    }

    struct TestNeedle;
    impl NeedleBackend for TestNeedle {
        fn infer_window(
            &self,
            _window: WindowSlice,
            _line_tokens: &[u32],
        ) -> Result<Option<u16>, PdfAccessError> {
            Ok(Some(8500))
        }
    }

    #[test]
    fn ingests_markdown_code_and_pdf_into_store() {
        let mut store = IndexStore::new();
        let mut next_id = 1;
        let md_ids = ingest_markdown_or_code(
            &mut store,
            10,
            "README.md".to_string(),
            Modality::Text,
            1,
            "# Title\nBody line",
            &mut next_id,
        )
        .unwrap();
        assert_eq!(md_ids.len(), 2);

        let engine = HolixPdfEngine {
            config: PdfEngineConfig {
                tile_size: 4,
                overlap: 0,
                max_tiles_per_page: 2,
                schema_overhead: 100,
                system_tokens: 20,
                oracle_gate: OracleGateConfig {
                    min_ocr_bps: 8000,
                    min_needle_bps: 7500,
                    allow_none_needle_conf: false,
                },
            },
            rasterizer: TestRasterizer,
            ocr: TestOcr,
            needle: TestNeedle,
        };
        let pdf_ids = ingest_pdf(
            &mut store,
            &engine,
            20,
            "paper.pdf".to_string(),
            2,
            b"%PDF-1.7\n",
            false,
            Some((0, 9)),
            &mut next_id,
        )
        .unwrap();
        assert_eq!(pdf_ids.len(), 1);
        assert_eq!(
            store.projection(pdf_ids[0]).unwrap().kinds,
            vec![TokenKind::Semantic]
        );

        let mut buf = [1u8, 2, 3, 4];
        assert!(!patch_perceptual_buffer(
            &mut buf,
            &[ResidualOp { offset: 9, byte: 0 }]
        ));
        assert_eq!(buf, [1, 2, 3, 4]);
    }

    #[cfg(feature = "tree-sitter-ast")]
    #[test]
    fn tree_sitter_ast_slices_rust_python_and_markdown() {
        use super::{ingest_tree_sitter_ast, AstLanguage};
        let mut store = IndexStore::new();
        let mut next_id = 1;
        let rs_ids = ingest_tree_sitter_ast(
            &mut store,
            100,
            "lib.rs".to_string(),
            3,
            AstLanguage::Rust,
            "pub fn alpha() {}\npub fn beta() {}\n",
            &mut next_id,
        )
        .unwrap();
        assert_eq!(rs_ids.len(), 2);

        let py_ids = ingest_tree_sitter_ast(
            &mut store,
            101,
            "app.py".to_string(),
            3,
            AstLanguage::Python,
            "def f():\n    return 1\n",
            &mut next_id,
        )
        .unwrap();
        assert!(!py_ids.is_empty());

        let md_ids = ingest_tree_sitter_ast(
            &mut store,
            102,
            "doc.md".to_string(),
            3,
            AstLanguage::Markdown,
            "# Heading\n\nParagraph\n",
            &mut next_id,
        )
        .unwrap();
        assert!(!md_ids.is_empty());
    }

    #[test]
    fn yaml_slicer_emits_story_and_task_labels() {
        use super::ingest_yaml;
        let mut store = IndexStore::new();
        let mut next_id = 1;
        let yaml = "\
epic: M8
title: Federated Mounts

stories:
  - id: STORY-M8-01
    title: Upstream Mounts
    tasks:
      - id: TASK-M8-001
        title: Implement registry.rs
        status: done
      - id: TASK-M8-002
        title: Implement uri.rs
        status: pending
";
        let ids = ingest_yaml(
            &mut store,
            200,
            "tasks/epic_m8.yml".to_string(),
            1,
            yaml,
            &mut next_id,
        )
        .unwrap();
        let labels: Vec<&str> = ids
            .iter()
            .map(|id| store.projection(*id).unwrap().label.as_str())
            .collect();
        assert!(
            labels.iter().any(|l| l.starts_with("STORY-M8-01: Upstream Mounts")),
            "expected STORY-M8-01 label, got {labels:?}"
        );
        assert!(
            labels.iter().any(|l| l.starts_with("TASK-M8-001: Implement registry.rs")),
            "expected TASK-M8-001 label, got {labels:?}"
        );
        assert!(
            labels.iter().any(|l| l.starts_with("TASK-M8-002: Implement uri.rs")),
            "expected TASK-M8-002 label, got {labels:?}"
        );
    }

    #[test]
    fn ingest_bytes_indexes_immutable_blob_without_filesystem_path() {
        use std::collections::BTreeMap;
        use crate::persist::IndexSnapshot;

        let mut snap = IndexSnapshot::default();
        let mut tags = BTreeMap::new();
        tags.insert("customer_id".to_string(), "cust-99".to_string());

        let aid1 = super::ingest_bytes(
            &mut snap,
            "crm/cust-99/note.md".to_string(),
            Some("s3://crm/v1".to_string()),
            "md",
            b"# First\nHello",
            true,
            tags.clone(),
        )
        .unwrap();
        assert_eq!(snap.assets.len(), 1);
        assert_eq!(snap.assets[&aid1].0.locator.as_deref(), Some("s3://crm/v1"));
        assert!(snap.assets[&aid1].0.immutable);
        assert_eq!(snap.assets[&aid1].0.tags, tags);

        let aid2 = super::ingest_bytes(
            &mut snap,
            "crm/cust-99/note.md".to_string(),
            Some("s3://crm/v2".to_string()),
            "md",
            b"# Updated\nWorld",
            true,
            tags,
        )
        .unwrap();
        assert_eq!(aid1, aid2);
        assert_eq!(snap.assets.len(), 1);
        assert_eq!(snap.assets[&aid2].0.locator.as_deref(), Some("s3://crm/v2"));
    }
}
