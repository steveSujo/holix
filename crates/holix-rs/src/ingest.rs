use holix_core_verified::codec::{apply_residual_patch, ResidualOp};
use holix_core_verified::coords::{Coordinate, Modality};
use holix_core_verified::tokens::TokenKind;

use crate::store::{AssetRecord, FoldedProjection, IndexStore, StoreError};

/// Errors emitted during document, code, Markdown, or PDF ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestError {
    Store(StoreError),
    PdfInvalid(&'static str),
    EmptyPayload,
}

impl From<StoreError> for IngestError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

/// Estimates a deterministic token count from UTF-8 byte length (minimum 1 token).
pub(crate) fn estimate_text_tokens(byte_len: usize) -> u32 {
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
        uri: uri.clone(),
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    #[cfg(feature = "ast-core")]
    if let Some(ext) = std::path::Path::new(&uri).extension().and_then(|e| e.to_str()) {
        if let Some(ast_lang) = crate::ast_queries::AstLang::from_extension(ext) {
            let repo_root = std::path::Path::new(&uri)
                .ancestors()
                .find(|a| a.join(".holix").join("queries").is_dir())
                .map(std::path::Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok());
            thread_local! {
                static AST_CACHE: std::cell::RefCell<crate::ast_queries::AstParserCache> =
                    std::cell::RefCell::new(crate::ast_queries::AstParserCache::new());
            }
            let res = AST_CACHE.with(|cell| {
                cell.borrow_mut()
                    .extract_captures(repo_root.as_deref(), ast_lang, text)
            });
            for diag in res.diagnostics {
                eprintln!("{diag}");
            }
            if !res.symbols.is_empty() {
                return insert_captured_symbols(
                    store,
                    asset_id,
                    &uri,
                    modality,
                    extractor_id,
                    text.len(),
                    &res.symbols,
                    next_proj_id,
                );
            }
        }
    }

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

#[cfg(feature = "pdf")]
const MIN_PDF_PAGE_TEXT_CHARS: usize = 32;

/// Extracts per-page UTF-8 text from an in-memory PDF using `lopdf`, returning `None` per page on decode errors.
#[cfg(feature = "pdf")]
pub fn extract_pdf_pages_text(bytes: &[u8]) -> Result<Vec<(u32, Option<String>)>, IngestError> {
    if bytes.is_empty() {
        return Err(IngestError::EmptyPayload);
    }
    if !holix_core_verified::pdf::pdf_bounds::has_pdf_header(bytes) {
        return Err(IngestError::PdfInvalid("missing %PDF- header"));
    }
    let doc = lopdf::Document::load_mem(bytes)
        .map_err(|_| IngestError::PdfInvalid("invalid PDF structure"))?;
    if doc.is_encrypted() {
        return Err(IngestError::PdfInvalid("encrypted PDF rejected fail-closed"));
    }
    let mut pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    pages.sort_unstable();
    if pages.is_empty() {
        return Err(IngestError::PdfInvalid("PDF contains zero pages"));
    }
    let mut out = Vec::with_capacity(pages.len());
    for page_num in pages {
        match doc.extract_text(&[page_num]) {
            Ok(text) => out.push((page_num, Some(text))),
            Err(_) => out.push((page_num, None)),
        }
    }
    Ok(out)
}

/// Extracts UTF-8 text for a single 1-based PDF page from disk for `#p:N` hydration.
#[cfg(feature = "pdf")]
pub fn extract_pdf_page_text(path: &std::path::Path, page: u32) -> Result<Vec<u8>, IngestError> {
    if page == 0 {
        return Err(IngestError::PdfInvalid("PDF page numbers are 1-based"));
    }
    let doc = lopdf::Document::load(path)
        .map_err(|_| IngestError::PdfInvalid("failed to load PDF from disk"))?;
    if doc.is_encrypted() {
        return Err(IngestError::PdfInvalid("encrypted PDF rejected fail-closed"));
    }
    if !doc.get_pages().contains_key(&page) {
        return Err(IngestError::PdfInvalid("requested PDF page does not exist"));
    }
    let text = doc
        .extract_text(&[page])
        .map_err(|_| IngestError::PdfInvalid("failed to decode PDF page text"))?;
    Ok(text.into_bytes())
}

/// Ingests a PDF payload into `store` with a `Depth 0` outline and `prose.rs` per-page semantic folds.
///
/// Pages that fail text extraction or yield fewer than 32 non-whitespace characters emit
/// `TokenKind::OpaqueTransport` fail-closed markers without OCR dependencies.
#[cfg(feature = "pdf")]
pub fn ingest_pdf_text_pages(
    store: &mut IndexStore,
    asset_id: u64,
    uri: String,
    extractor_id: u32,
    bytes: &[u8],
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError> {
    use holix_core_verified::coords::BoundingBox;
    use std::collections::BTreeSet;

    let pages = extract_pdf_pages_text(bytes)?;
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

    let mut headings: Vec<String> = Vec::new();
    let mut doc_entities: Vec<String> = Vec::new();
    let mut seen_ent = BTreeSet::new();
    let mut opaque_pages = 0usize;

    for (_page_num, page_res) in &pages {
        match page_res {
            Some(text) => {
                let non_ws = text.chars().filter(|c| !c.is_whitespace()).count();
                if non_ws < MIN_PDF_PAGE_TEXT_CHARS {
                    opaque_pages += 1;
                    continue;
                }
                if headings.len() < 6 {
                    if let Some(first_line) = text
                        .lines()
                        .map(str::trim)
                        .find(|l| l.len() >= 4 && l.len() <= 100)
                    {
                        headings.push(first_line.to_string());
                    }
                }
                for ent in crate::prose::extract_pinned_entities(text) {
                    if seen_ent.insert(ent.clone()) && doc_entities.len() < 8 {
                        doc_entities.push(ent);
                    }
                }
            }
            None => {
                opaque_pages += 1;
            }
        }
    }

    let full_bbox = BoundingBox {
        x: 0,
        y: 0,
        width: 1000,
        height: 1000,
    };
    let mut ids = Vec::with_capacity(pages.len() + 1);

    let outline_raw = if doc_entities.is_empty() && headings.is_empty() {
        format!("pdf:outline ({} pages, {} opaque)", pages.len(), opaque_pages)
    } else {
        format!(
            "pdf:outline ({} pages, {} opaque) | {} | {}",
            pages.len(),
            opaque_pages,
            headings.join(" ; "),
            doc_entities.join(" ")
        )
    };
    let outline_label = make_projection_label(&outline_raw);
    let outline_id = *next_proj_id;
    *next_proj_id = next_proj_id.saturating_add(1);
    store.insert_projection(FoldedProjection {
        id: outline_id,
        asset_id,
        modality: Modality::Pdf,
        extractor_id,
        coord: Coordinate::PdfRegion {
            page: pages[0].0,
            bbox: full_bbox,
        },
        layer_tokens: vec![estimate_text_tokens(outline_label.len())],
        kinds: vec![TokenKind::Semantic],
        label: outline_label,
    })?;
    ids.push(outline_id);

    for (page_num, page_res) in pages {
        let Some(page_text) = page_res else {
            let pid = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            store.insert_projection(FoldedProjection {
                id: pid,
                asset_id,
                modality: Modality::Pdf,
                extractor_id,
                coord: Coordinate::PdfRegion {
                    page: page_num,
                    bbox: full_bbox,
                },
                layer_tokens: vec![1],
                kinds: vec![TokenKind::OpaqueTransport],
                label: format!("pdf:p{page_num} [decode_error/opaque]"),
            })?;
            ids.push(pid);
            continue;
        };

        let non_ws = page_text.chars().filter(|c| !c.is_whitespace()).count();
        if non_ws < MIN_PDF_PAGE_TEXT_CHARS {
            let pid = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            store.insert_projection(FoldedProjection {
                id: pid,
                asset_id,
                modality: Modality::Pdf,
                extractor_id,
                coord: Coordinate::PdfRegion {
                    page: page_num,
                    bbox: full_bbox,
                },
                layer_tokens: vec![1],
                kinds: vec![TokenKind::OpaqueTransport],
                label: format!("pdf:p{page_num} [scanned/opaque]"),
            })?;
            ids.push(pid);
            continue;
        }

        let folds = crate::prose::slice_prose_with_texttiling(
            &page_text,
            crate::prose::DEFAULT_MIN_FOLD_BYTES,
            crate::prose::DEFAULT_MAX_FOLD_BYTES,
        );
        if folds.is_empty() {
            let pid = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            let entities = crate::prose::extract_pinned_entities(&page_text);
            let label = if entities.is_empty() {
                make_projection_label(&format!("pdf:p{page_num} {page_text}"))
            } else {
                make_projection_label(&format!(
                    "pdf:p{page_num} {} | {page_text}",
                    entities.join(" ")
                ))
            };
            store.insert_projection(FoldedProjection {
                id: pid,
                asset_id,
                modality: Modality::Pdf,
                extractor_id,
                coord: Coordinate::PdfRegion {
                    page: page_num,
                    bbox: full_bbox,
                },
                layer_tokens: vec![estimate_text_tokens(page_text.len())],
                kinds: vec![TokenKind::Semantic],
                label,
            })?;
            ids.push(pid);
            continue;
        }

        let fold_count = folds.len();
        for (idx, fold) in folds.into_iter().enumerate() {
            let band_h = (1000u32 / (fold_count as u32).max(1)).max(1);
            let y = ((idx as u32) * band_h).min(999);
            let h = if idx + 1 == fold_count {
                1000u32.saturating_sub(y).max(1)
            } else {
                band_h.min(1000u32.saturating_sub(y)).max(1)
            };
            let pid = *next_proj_id;
            *next_proj_id = next_proj_id.saturating_add(1);
            let tok = estimate_text_tokens(fold.end_byte.saturating_sub(fold.start_byte));
            let label = make_projection_label(&format!("pdf:p{page_num} {}", fold.label));
            store.insert_projection(FoldedProjection {
                id: pid,
                asset_id,
                modality: Modality::Pdf,
                extractor_id,
                coord: Coordinate::PdfRegion {
                    page: page_num,
                    bbox: BoundingBox {
                        x: 0,
                        y,
                        width: 1000,
                        height: h,
                    },
                },
                layer_tokens: vec![tok],
                kinds: vec![TokenKind::Semantic],
                label,
            })?;
            ids.push(pid);
        }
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
#[cfg(feature = "ast-core")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstLanguage {
    C,
    Rust,
    Python,
    TypeScript,
    Markdown,
}

#[cfg(feature = "ast-core")]
#[allow(clippy::too_many_arguments)]
fn insert_captured_symbols(
    store: &mut IndexStore,
    asset_id: u64,
    uri: &str,
    modality: Modality,
    extractor_id: u32,
    text_len: usize,
    symbols: &[crate::ast_queries::CapturedSymbol],
    next_proj_id: &mut u32,
) -> Result<Vec<u32>, IngestError> {
    let mut ids = Vec::new();
    let outline_names: Vec<String> = symbols
        .iter()
        .take(12)
        .map(|s| match &s.parent_name {
            Some(p) => format!("{p}::{}", s.name),
            None => s.name.clone(),
        })
        .collect();
    let outline_proj = *next_proj_id;
    *next_proj_id = next_proj_id.saturating_add(1);
    let outline_label = make_projection_label(&format!(
        "outline: {} [{}]",
        uri,
        outline_names.join(", ")
    ));
    store.insert_projection(FoldedProjection {
        id: outline_proj,
        asset_id,
        modality,
        extractor_id,
        coord: Coordinate::TextRange {
            start_char: 0,
            end_char: text_len as u64,
        },
        layer_tokens: vec![estimate_text_tokens(outline_label.len())],
        kinds: vec![TokenKind::Semantic],
        label: outline_label,
    })?;
    ids.push(outline_proj);

    for sym in symbols {
        let proj_id = *next_proj_id;
        *next_proj_id = next_proj_id.saturating_add(1);
        let display_name = match &sym.parent_name {
            Some(p) => format!("{p}::{}", sym.name),
            None => sym.name.clone(),
        };
        let doc_part = sym
            .doc
            .as_deref()
            .map(|d| format!(" — {}", d.trim()))
            .unwrap_or_default();
        let label = make_projection_label(&format!("{display_name}{doc_part}"));
        let d0 = estimate_text_tokens(display_name.len().max(4));
        let d1 = estimate_text_tokens(sym.end_byte.saturating_sub(sym.start_byte));
        store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: sym.start_byte as u64,
                end_char: sym.end_byte as u64,
            },
            layer_tokens: vec![d0, d1],
            kinds: vec![TokenKind::Semantic],
            label,
        })?;
        store.insert_projection_callees(proj_id, sym.calls.join(" "));
        ids.push(proj_id);
    }
    Ok(ids)
}

/// Deterministic Tree-sitter AST slicer emitting Fold Layer 1 symbol projections.
#[cfg(feature = "ast-core")]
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
    let ast_lang = match lang {
        AstLanguage::C => Some(crate::ast_queries::AstLang::C),
        AstLanguage::Rust => Some(crate::ast_queries::AstLang::Rust),
        AstLanguage::Python => Some(crate::ast_queries::AstLang::Python),
        AstLanguage::TypeScript => Some(crate::ast_queries::AstLang::TypeScript),
        AstLanguage::Markdown => None,
    };
    if let Some(al) = ast_lang {
        let mut cache = crate::ast_queries::AstParserCache::new();
        let res = cache.extract_captures(None, al, text);
        if !res.symbols.is_empty() {
            store.register_asset(AssetRecord {
                asset_id,
                modality: Modality::Text,
                payload_len: text.len() as u64,
                uri: uri.clone(),
                mtime_ms: 0,
                locator: None,
                immutable: false,
                tags: std::collections::BTreeMap::new(),
            })?;
            return insert_captured_symbols(
                store,
                asset_id,
                &uri,
                Modality::Text,
                extractor_id,
                text.len(),
                &res.symbols,
                next_proj_id,
            );
        }
    }
    ingest_markdown_or_code(
        store,
        asset_id,
        uri,
        Modality::Text,
        extractor_id,
        text,
        next_proj_id,
    )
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
#[cfg(feature = "lean")]
pub fn ingest_lean(
    store: &mut IndexStore,
    asset_id: u64,
    uri: String,
    extractor_id: u32,
    text: &str,
    next_proj_id: &mut u32,
) -> Result<(Vec<u32>, bool, Vec<String>), IngestError> {
    let slice = crate::slicers::lean::slice_lean_source(text);
    let mut created = Vec::new();
    if store.asset(asset_id).is_none() {
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("has_sorry".to_string(), slice.file_has_sorry.to_string());
        if !slice.imports.is_empty() {
            tags.insert("imports".to_string(), slice.imports.join(","));
        }
        store.register_asset(AssetRecord {
            asset_id,
            modality: Modality::Text,
            payload_len: text.len() as u64,
            uri: uri.clone(),
            mtime_ms: 0,
            locator: None,
            immutable: false,
            tags,
        })?;
    }

    let outline_id = *next_proj_id;
    *next_proj_id = next_proj_id.saturating_add(1);
    let outline_label = format!(
        "lean:{} | imports: {} | decls: {}",
        uri,
        slice.imports.join(", "),
        slice.decls.len()
    );
    let outline_proj = FoldedProjection {
        id: outline_id,
        asset_id,
        modality: Modality::Text,
        extractor_id,
        coord: Coordinate::TextRange {
            start_char: 0,
            end_char: text.len() as u64,
        },
        layer_tokens: vec![estimate_text_tokens(outline_label.len())],
        kinds: vec![TokenKind::Semantic],
        label: make_projection_label(&outline_label),
    };
    store.insert_projection(outline_proj)?;
    created.push(outline_id);

    for decl in &slice.decls {
        let pid = *next_proj_id;
        *next_proj_id = next_proj_id.saturating_add(1);
        let label = format!(
            "{} [kind={} ns={} head={} has_sorry={}] | {}",
            decl.qualified_name,
            decl.kind,
            if decl.namespace.is_empty() { "-" } else { &decl.namespace },
            if decl.head_symbol.is_empty() { "-" } else { &decl.head_symbol },
            decl.has_sorry,
            decl.signature_text
        );
        let proj = FoldedProjection {
            id: pid,
            asset_id,
            modality: Modality::Text,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: decl.sig_start as u64,
                end_char: decl.sig_end as u64,
            },
            layer_tokens: vec![estimate_text_tokens(decl.signature_text.len())],
            kinds: vec![TokenKind::Semantic],
            label: make_projection_label(&label),
        };
        store.insert_projection(proj)?;
        created.push(pid);
    }

    Ok((created, slice.file_has_sorry, slice.imports))
}

/// Tool-agnostic ignore configuration for directory walks and subset ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOptions {
    pub exclude_globs: Vec<String>,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            exclude_globs: vec![
                ".lake".to_string(),
                "target".to_string(),
                ".git".to_string(),
                "node_modules".to_string(),
                ".holix".to_string(),
            ],
        }
    }
}

/// Returns `true` when any path component or relative path matches `opts.exclude_globs`.
pub fn should_exclude_path(path: &std::path::Path, opts: &IngestOptions) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/");
    for pat in &opts.exclude_globs {
        let p = pat.trim().trim_end_matches("/**").trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        if let Some(ext) = p.strip_prefix("*.") {
            if path.extension().and_then(|s| s.to_str()) == Some(ext) {
                return true;
            }
        } else if path
            .components()
            .any(|c| c.as_os_str().to_string_lossy() == p)
            || norm.contains(&format!("/{p}/"))
            || norm.ends_with(&format!("/{p}"))
        {
            return true;
        }
    }
    false
}

/// Returns the subset of `candidate_uris` not currently present in `snap.assets`.
pub fn missing_uris(
    snap: &crate::persist::IndexSnapshot,
    candidate_uris: &[String],
) -> Vec<String> {
    let present: std::collections::HashSet<&str> =
        snap.assets.values().map(|(a, _)| a.uri.as_str()).collect();
    candidate_uris
        .iter()
        .filter(|u| !present.contains(u.as_str()))
        .cloned()
        .collect()
}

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
    if let Some(aid) = existing_id {
        snap.drop_asset(aid);
    }

    let mut next_asset_id = snap
        .assets
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);
    let mut next_proj_id = snap
        .projections
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);

    ingest_bytes_with_ids(
        snap,
        logical_uri,
        locator,
        ext_or_mime,
        bytes,
        immutable,
        tags,
        existing_id,
        &mut next_asset_id,
        &mut next_proj_id,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn ingest_bytes_with_ids(
    snap: &mut crate::persist::IndexSnapshot,
    logical_uri: String,
    locator: Option<String>,
    ext_or_mime: &str,
    bytes: &[u8],
    immutable: bool,
    tags: std::collections::BTreeMap<String, String>,
    forced_asset_id: Option<u64>,
    next_asset_id: &mut u64,
    next_proj_id: &mut u32,
) -> Result<u64, IngestError> {
    if bytes.is_empty() {
        return Err(IngestError::EmptyPayload);
    }

    let asset_id = match forced_asset_id {
        Some(aid) => aid,
        None => {
            let aid = *next_asset_id;
            *next_asset_id = aid.saturating_add(1);
            aid
        }
    };

    let ext = ext_or_mime.trim().trim_start_matches('.').to_ascii_lowercase();
    let is_pdf = ext == "pdf" || ext == "application/pdf";
    let mut tmp_store = IndexStore::new();

    if is_pdf {
        let proj_id = *next_proj_id;
        *next_proj_id = proj_id.saturating_add(1);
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

    #[cfg(feature = "csv-xlsx")]
    if ext == "xlsx"
        || ext == "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    {
        return ingest_xlsx_bytes(
            snap,
            asset_id,
            logical_uri,
            locator,
            bytes,
            immutable,
            tags,
            next_proj_id,
        );
    }

    let text_opt = std::str::from_utf8(bytes).ok();
    let proj_ids = if let Some(text) = text_opt {
        if ext == "yml" || ext == "yaml" || ext == "application/yaml" || ext == "text/yaml" {
            ingest_yaml(&mut tmp_store, asset_id, logical_uri, 1, text, next_proj_id)?
        } else if cfg!(feature = "csv-xlsx") && (ext == "csv" || ext == "text/csv") {
            #[cfg(feature = "csv-xlsx")]
            {
                ingest_csv(&mut tmp_store, asset_id, logical_uri, 1, text, next_proj_id)?
            }
            #[cfg(not(feature = "csv-xlsx"))]
            {
                unreachable!()
            }
        } else if cfg!(feature = "lean") && ext == "lean" {
            #[cfg(feature = "lean")]
            {
                let (pids, _, _) =
                    ingest_lean(&mut tmp_store, asset_id, logical_uri, 1, text, next_proj_id)?;
                pids
            }
            #[cfg(not(feature = "lean"))]
            {
                unreachable!()
            }
        } else if cfg!(feature = "email") && (ext == "eml" || ext == "message/rfc822") {
            #[cfg(feature = "email")]
            {
                ingest_eml(&mut tmp_store, asset_id, logical_uri, 1, text, next_proj_id)?
            }
            #[cfg(not(feature = "email"))]
            {
                unreachable!()
            }
        } else if ext == "txt"
            || ext == "log"
            || ext == "text/plain"
            || ((ext == "md" || ext == "markdown" || ext == "text/markdown")
                && text.len() > 1024
                && !text.lines().any(|l| l.trim_start().starts_with('#')))
        {
            crate::prose::ingest_prose_with_texttiling(
                &mut tmp_store,
                asset_id,
                logical_uri,
                1,
                text,
                next_proj_id,
            )?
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
                        next_proj_id,
                    )?
                } else {
                    ingest_markdown_or_code(
                        &mut tmp_store,
                        asset_id,
                        logical_uri,
                        Modality::Text,
                        1,
                        text,
                        next_proj_id,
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
                    next_proj_id,
                )?
            }
        }
    } else {
        let proj_id = *next_proj_id;
        *next_proj_id = proj_id.saturating_add(1);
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
        if let Some(callees) = tmp_store.projection_callees().get(&pid) {
            snap.projection_callees.insert(pid, callees.clone());
        }
    }
    Ok(asset_id)
}

#[cfg(feature = "csv-xlsx")]
#[allow(clippy::too_many_arguments)]
fn ingest_xlsx_bytes(
    snap: &mut crate::persist::IndexSnapshot,
    asset_id: u64,
    logical_uri: String,
    locator: Option<String>,
    bytes: &[u8],
    immutable: bool,
    tags: std::collections::BTreeMap<String, String>,
    next_proj_id: &mut u32,
) -> Result<u64, IngestError> {
    use calamine::{Data, Reader};
    let asset = AssetRecord {
        asset_id,
        modality: Modality::Binary,
        payload_len: bytes.len() as u64,
        uri: logical_uri.clone(),
        mtime_ms: 0,
        locator,
        immutable,
        tags,
    };
    let hash = crate::persist::content_hash_64(bytes);
    snap.assets.insert(asset_id, (asset, hash));

    let mut inserted = false;
    if let Ok(mut workbook) = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes)) {
        let sheet_names = workbook.sheet_names().to_vec();
        for sheet_name in sheet_names {
            if let Ok(range) = workbook.worksheet_range(&sheet_name) {
                let rows: Vec<Vec<String>> = range
                    .rows()
                    .map(|row| {
                        row.iter()
                            .map(|cell| match cell {
                                Data::Empty => String::new(),
                                other => other.to_string(),
                            })
                            .collect()
                    })
                    .filter(|r: &Vec<String>| r.iter().any(|c| !c.trim().is_empty()))
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                let header = rows[0].join(" | ");
                let chunk_size = 50usize;
                for (chunk_idx, chunk) in rows.chunks(chunk_size).enumerate() {
                    let start_row = chunk_idx * chunk_size + 1;
                    let end_row = start_row + chunk.len() - 1;
                    let mut preview = String::new();
                    for r in chunk {
                        let line = r
                            .iter()
                            .filter(|c| !c.trim().is_empty())
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !line.is_empty() {
                            if !preview.is_empty() {
                                preview.push_str(" ; ");
                            }
                            preview.push_str(&line);
                            if preview.len() >= 140 {
                                break;
                            }
                        }
                    }
                    let label = make_projection_label(&format!(
                        "sheet:{sheet_name} rows:{start_row}-{end_row} | {header} | {preview}"
                    ));
                    let proj_id = *next_proj_id;
                    *next_proj_id += 1;
                    snap.projections.insert(
                        proj_id,
                        FoldedProjection {
                            id: proj_id,
                            asset_id,
                            modality: Modality::Binary,
                            extractor_id: 1,
                            coord: Coordinate::BinarySpan {
                                byte_offset: 0,
                                length: bytes.len() as u64,
                            },
                            layer_tokens: vec![estimate_text_tokens(preview.len().max(32))],
                            kinds: vec![TokenKind::Semantic],
                            label,
                        },
                    );
                    inserted = true;
                }
            }
        }
    }

    if !inserted {
        let proj_id = *next_proj_id;
        *next_proj_id += 1;
        snap.projections.insert(
            proj_id,
            FoldedProjection {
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
                label: make_projection_label(&format!("xlsx:{logical_uri}")),
            },
        );
    }

    Ok(asset_id)
}

#[cfg(feature = "csv-xlsx")]
fn ingest_csv(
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
        uri: uri.clone(),
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let len = raw_line.len();
        let trimmed = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if !trimmed.trim().is_empty() {
            lines.push((offset, len, trimmed));
        }
        offset += len;
    }
    if lines.is_empty() {
        return ingest_markdown_or_code(
            store,
            asset_id,
            uri,
            Modality::Text,
            extractor_id,
            text,
            next_proj_id,
        );
    }

    let header = lines[0].2;
    let mut ids = Vec::new();
    let chunk_size = 50usize;
    for (chunk_idx, chunk) in lines.chunks(chunk_size).enumerate() {
        let start_row = chunk_idx * chunk_size + 1;
        let end_row = start_row + chunk.len() - 1;
        let start_byte = chunk.first().map(|x| x.0).unwrap_or(0);
        let last = chunk.last().copied().unwrap_or((0, 0, ""));
        let end_byte = last.0 + last.1;
        let span_len = end_byte.saturating_sub(start_byte);
        let preview: String = chunk
            .iter()
            .map(|x| x.2)
            .collect::<Vec<_>>()
            .join(" ; ");
        let proj_id = *next_proj_id;
        *next_proj_id += 1;
        store.insert_projection(FoldedProjection {
            id: proj_id,
            asset_id,
            modality: Modality::Text,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: start_byte as u64,
                end_char: end_byte as u64,
            },
            layer_tokens: vec![estimate_text_tokens(span_len)],
            kinds: vec![TokenKind::Semantic],
            label: make_projection_label(&format!(
                "csv rows:{start_row}-{end_row} | {header} | {preview}"
            )),
        })?;
        ids.push(proj_id);
    }
    Ok(ids)
}

#[cfg(feature = "email")]
fn parse_rfc5322_headers(header_block: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for raw_line in header_block.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((name, val)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), val.trim().to_string()));
        }
    }
    headers
}

#[cfg(feature = "email")]
fn extract_mime_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("boundary=")
            .or_else(|| trimmed.strip_prefix("BOUNDARY="))
        {
            return Some(rest.trim_matches('"').trim_matches('\'').to_string());
        }
    }
    None
}

#[cfg(feature = "email")]
fn ingest_eml(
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
        uri: uri.clone(),
        mtime_ms: 0,
        locator: None,
        immutable: false,
        tags: std::collections::BTreeMap::new(),
    })?;

    let (header_end, body_start) = if let Some(pos) = text.find("\r\n\r\n") {
        (pos, pos + 4)
    } else if let Some(pos) = text.find("\n\n") {
        (pos, pos + 2)
    } else {
        (text.len(), text.len())
    };

    let header_block = &text[..header_end];
    let headers = parse_rfc5322_headers(header_block);
    let get_hdr = |key: &str| -> String {
        headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };

    let from = get_hdr("from");
    let to = get_hdr("to");
    let subject = get_hdr("subject");
    let date = get_hdr("date");
    let content_type = get_hdr("content-type");
    let cte = get_hdr("content-transfer-encoding").to_ascii_lowercase();

    let mut ids = Vec::new();
    let hdr_proj_id = *next_proj_id;
    *next_proj_id += 1;
    store.insert_projection(FoldedProjection {
        id: hdr_proj_id,
        asset_id,
        modality: Modality::Text,
        extractor_id,
        coord: Coordinate::TextRange {
            start_char: 0,
            end_char: header_end.max(1) as u64,
        },
        layer_tokens: vec![estimate_text_tokens(header_end.max(1))],
        kinds: vec![TokenKind::Semantic],
        label: make_projection_label(&format!(
            "email:headers | From: {from} | To: {to} | Subject: {subject} | Date: {date}"
        )),
    })?;
    ids.push(hdr_proj_id);

    if body_start >= text.len() {
        return Ok(ids);
    }
    let body = &text[body_start..];

    if let Some(boundary) = extract_mime_boundary(&content_type) {
        let delim = format!("--{boundary}");
        let mut search_from = 0usize;
        while let Some(rel_pos) = body[search_from..].find(&delim) {
            let part_start = search_from + rel_pos + delim.len();
            if body[part_start..].starts_with("--") {
                break;
            }
            let next_rel = body[part_start..].find(&delim);
            let part_end = next_rel
                .map(|n| part_start + n)
                .unwrap_or(body.len());
            let part_slice = body[part_start..part_end].trim_start_matches(&['\r', '\n'][..]);
            let (p_hdr_end, p_body_start) = if let Some(p) = part_slice.find("\r\n\r\n") {
                (p, p + 4)
            } else if let Some(p) = part_slice.find("\n\n") {
                (p, p + 2)
            } else {
                (0, 0)
            };
            let p_headers = parse_rfc5322_headers(&part_slice[..p_hdr_end]);
            let p_cte = p_headers
                .iter()
                .find(|(k, _)| k == "content-transfer-encoding")
                .map(|(_, v)| v.to_ascii_lowercase())
                .unwrap_or_default();
            let p_ct = p_headers
                .iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "application/octet-stream".to_string());

            let abs_part_offset = body_start + part_start + p_body_start;
            let abs_part_len = part_slice.len().saturating_sub(p_body_start);

            if p_cte == "base64" {
                let stub_id = *next_proj_id;
                *next_proj_id += 1;
                store.insert_projection(FoldedProjection {
                    id: stub_id,
                    asset_id,
                    modality: Modality::Text,
                    extractor_id,
                    coord: Coordinate::TextRange {
                        start_char: abs_part_offset as u64,
                        end_char: (abs_part_offset + abs_part_len.max(1)) as u64,
                    },
                    layer_tokens: vec![estimate_text_tokens(32)],
                    kinds: vec![TokenKind::OpaqueTransport],
                    label: make_projection_label(&format!("email:attachment-base64 ({p_ct})")),
                })?;
                ids.push(stub_id);
            } else if abs_part_len > 0 {
                let part_body = &part_slice[p_body_start..];
                let preview: String = part_body
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(5)
                    .collect::<Vec<_>>()
                    .join(" ");
                let body_id = *next_proj_id;
                *next_proj_id += 1;
                store.insert_projection(FoldedProjection {
                    id: body_id,
                    asset_id,
                    modality: Modality::Text,
                    extractor_id,
                    coord: Coordinate::TextRange {
                        start_char: abs_part_offset as u64,
                        end_char: (abs_part_offset + abs_part_len) as u64,
                    },
                    layer_tokens: vec![estimate_text_tokens(abs_part_len)],
                    kinds: vec![TokenKind::Semantic],
                    label: make_projection_label(&format!("email:body | {preview}")),
                })?;
                ids.push(body_id);
            }
            search_from = part_end;
        }
    } else if cte == "base64" {
        let stub_id = *next_proj_id;
        *next_proj_id += 1;
        store.insert_projection(FoldedProjection {
            id: stub_id,
            asset_id,
            modality: Modality::Text,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: body_start as u64,
                end_char: (body_start + body.len().max(1)) as u64,
            },
            layer_tokens: vec![estimate_text_tokens(32)],
            kinds: vec![TokenKind::OpaqueTransport],
            label: make_projection_label("email:attachment-base64"),
        })?;
        ids.push(stub_id);
    } else {
        let preview: String = body
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(5)
            .collect::<Vec<_>>()
            .join(" ");
        let body_id = *next_proj_id;
        *next_proj_id += 1;
        store.insert_projection(FoldedProjection {
            id: body_id,
            asset_id,
            modality: Modality::Text,
            extractor_id,
            coord: Coordinate::TextRange {
                start_char: body_start as u64,
                end_char: (body_start + body.len().max(1)) as u64,
            },
            layer_tokens: vec![estimate_text_tokens(body.len().max(1))],
            kinds: vec![TokenKind::Semantic],
            label: make_projection_label(&format!("email:body | {preview}")),
        })?;
        ids.push(body_id);
    }

    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::{ingest_markdown_or_code, patch_perceptual_buffer};
    use crate::store::IndexStore;
    use holix_core_verified::codec::ResidualOp;
    use holix_core_verified::coords::Modality;

    #[test]
    fn ingests_markdown_code_and_patches_perceptual_buffer() {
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

        let mut buf = [1u8, 2, 3, 4];
        assert!(!patch_perceptual_buffer(
            &mut buf,
            &[ResidualOp { offset: 9, byte: 0 }]
        ));
        assert_eq!(buf, [1, 2, 3, 4]);
    }

    #[cfg(feature = "pdf")]
    #[test]
    fn ingests_pdf_pages_with_prose_folding_and_scanned_opaque_marker() {
        use super::ingest_pdf_text_pages;
        use holix_core_verified::coords::Coordinate;
        use holix_core_verified::tokens::TokenKind;
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Document, Object, Stream};

        fn build_two_page_pdf() -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Courier",
            });
            let resources_id = doc.add_object(dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            });

            let c1 = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 12.into()]),
                    Operation::new("Td", vec![50.into(), 700.into()]),
                    Operation::new(
                        "Tj",
                        vec![Object::string_literal(
                            "Distributed Consensus JIRA-402 quorum recovery protocol verified successfully.",
                        )],
                    ),
                    Operation::new("ET", vec![]),
                ],
            };
            let c1_id = doc.add_object(Stream::new(dictionary! {}, c1.encode().unwrap()));
            let p1_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => c1_id,
            });

            let c2 = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 12.into()]),
                    Operation::new("Td", vec![50.into(), 700.into()]),
                    Operation::new("Tj", vec![Object::string_literal("scan")]),
                    Operation::new("ET", vec![]),
                ],
            };
            let c2_id = doc.add_object(Stream::new(dictionary! {}, c2.encode().unwrap()));
            let p2_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => c2_id,
            });

            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![p1_id.into(), p2_id.into()],
                    "Count" => 2,
                    "Resources" => resources_id,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut buf = Vec::new();
            doc.save_to(&mut buf).unwrap();
            buf
        }

        let pdf_bytes = build_two_page_pdf();
        let mut store = IndexStore::new();
        let mut next_id = 1;
        let ids = ingest_pdf_text_pages(
            &mut store,
            20,
            "paper.pdf".to_string(),
            2,
            &pdf_bytes,
            &mut next_id,
        )
        .unwrap();
        assert!(ids.len() >= 3);
        let p1 = store.projection(ids[1]).unwrap();
        assert_eq!(p1.kinds, vec![TokenKind::Semantic]);
        assert!(matches!(p1.coord, Coordinate::PdfRegion { page: 1, .. }));
        assert!(p1.label.contains("JIRA-402"));

        let p2 = store.projection(*ids.last().unwrap()).unwrap();
        assert_eq!(p2.kinds, vec![TokenKind::OpaqueTransport]);
        assert!(matches!(p2.coord, Coordinate::PdfRegion { page: 2, .. }));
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
        assert_eq!(rs_ids.len(), 3);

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
        tags.insert("project".to_string(), "core".to_string());

        let aid1 = super::ingest_bytes(
            &mut snap,
            "workspace/core/note.md".to_string(),
            Some("s3://workspace/v1".to_string()),
            "md",
            b"# First\nHello",
            true,
            tags.clone(),
        )
        .unwrap();
        assert_eq!(snap.assets.len(), 1);
        assert_eq!(
            snap.assets[&aid1].0.locator.as_deref(),
            Some("s3://workspace/v1")
        );
        assert!(snap.assets[&aid1].0.immutable);
        assert_eq!(snap.assets[&aid1].0.tags, tags);

        let aid2 = super::ingest_bytes(
            &mut snap,
            "workspace/core/note.md".to_string(),
            Some("s3://workspace/v2".to_string()),
            "md",
            b"# Updated\nWorld",
            true,
            tags,
        )
        .unwrap();
        assert_eq!(aid1, aid2);
        assert_eq!(snap.assets.len(), 1);
        assert_eq!(
            snap.assets[&aid2].0.locator.as_deref(),
            Some("s3://workspace/v2")
        );
    }

    #[test]
    fn ast_bundle_compiles_with_no_default_features_zero_dep() {
        let mut store = IndexStore::new();
        let mut next_pid = 1u32;
        // Unknown extension must fall back cleanly to line/indentation slicing with zero AST deps.
        let xyz_pids = ingest_markdown_or_code(
            &mut store,
            1,
            "notes/custom.xyz".to_string(),
            Modality::Text,
            1,
            "section_alpha:\n  detail_one\n  detail_two\n",
            &mut next_pid,
        )
        .unwrap();
        assert!(!xyz_pids.is_empty());

        // Native Lean slicer must stay pure Rust even when all C tree-sitter features are disabled.
        let mut lean_store = IndexStore::new();
        let mut lean_pid = 1u32;
        let lean_pids = ingest_markdown_or_code(
            &mut lean_store,
            2,
            "formal/Demo.lean".to_string(),
            Modality::Text,
            1,
            "namespace Demo\ntheorem t : 1 = 1 := rfl\nend Demo\n",
            &mut lean_pid,
        )
        .unwrap();
        assert!(!lean_pids.is_empty());

        // Manifest check: ast-bundle must never pull arborium-lean.
        let cargo_toml = include_str!("../Cargo.toml");
        assert!(
            cargo_toml.contains("ast-bundle"),
            "TASK-M14-001: ast-bundle feature not defined in holix-rs/Cargo.toml"
        );
        assert!(
            !cargo_toml.contains("arborium-lean"),
            "ast-bundle must exclude arborium-lean in favor of native Lean slicer"
        );
    }

    #[test]
    fn scm_resolver_prefers_repo_override_then_user_then_embedded() {
        let base = std::env::temp_dir().join("holix_tdd_m14_002_scm_override");
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let home = base.join("home");
        std::fs::create_dir_all(repo.join(".holix/queries")).unwrap();
        std::fs::create_dir_all(home.join(".holix/queries")).unwrap();

        std::fs::write(
            repo.join(".holix/queries/c.scm"),
            "(declaration declarator: (init_declarator declarator: (identifier) @fold.name)) @fold.symbol\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".holix/queries/c.scm"),
            "(struct_specifier name: (type_identifier) @fold.name) @fold.symbol\n",
        )
        .unwrap();

        let c_file = repo.join("mm.c");
        let md_file = repo.join("README.md");
        let c_src = "int repo_override_decl = 1;\nint real_fn(void) { return 0; }\n";
        let md_src = "# Doc\nMarkdown summary.\n";
        std::fs::write(&c_file, c_src).unwrap();
        std::fs::write(&md_file, md_src).unwrap();

        let (resolved_repo, origin_repo) =
            crate::ast_queries::resolve_scm_source(Some(&repo), crate::ast_queries::AstLang::C);
        assert_eq!(origin_repo, "repo");
        assert!(resolved_repo.contains("repo_override_decl") || resolved_repo.contains("init_declarator"));

        let mut store = IndexStore::new();
        let mut next_pid = 1u32;
        let c_pids = ingest_markdown_or_code(
            &mut store,
            1,
            c_file.to_string_lossy().into_owned(),
            Modality::Text,
            1,
            c_src,
            &mut next_pid,
        )
        .unwrap();
        let md_pids = ingest_markdown_or_code(
            &mut store,
            2,
            md_file.to_string_lossy().into_owned(),
            Modality::Text,
            1,
            md_src,
            &mut next_pid,
        )
        .unwrap();

        let labels: Vec<&str> = store
            .projections()
            .iter()
            .filter(|p| c_pids.contains(&p.id))
            .map(|p| p.label.as_str())
            .collect();
        assert!(
            labels.iter().any(|l| l.contains("repo_override_decl")),
            "repo .holix/queries/c.scm must override user/embedded queries: {labels:?}"
        );
        assert!(!md_pids.is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scm_captures_emit_depth0_skeleton_depth1_symbols_and_edges() {
        let mut store = IndexStore::new();
        let mut next_pid = 1u32;
        let rs_src = "/// Compute value using helper.\npub fn calc_value(x: i32) -> i32 {\n    helper_step(x)\n}\n\nfn helper_step(v: i32) -> i32 {\n    v + 1\n}\n";
        let pids = ingest_markdown_or_code(
            &mut store,
            1,
            "src/calc.rs".to_string(),
            Modality::Text,
            1,
            rs_src,
            &mut next_pid,
        )
        .unwrap();
        assert!(pids.len() >= 2, "expected multiple symbol projections");
        assert!(
            store
                .projections()
                .iter()
                .any(|p| p.label.contains("calc_value") && p.unfolded_tokens(1).is_some()),
            "expected calc_value projection with depth-1 layer tokens"
        );
    }

    #[cfg(feature = "ast-core")]
    #[test]
    fn ast_captures_attach_parent_name_attributes_python_docstrings_and_ts_exports() {
        let mut cache = crate::ast_queries::AstParserCache::new();

        // 1. Rust: impl_item parent_name + attribute-aware /// / /** doc attachment
        let rs_src = "struct Foo;\nimpl Foo {\n    /// Opens Foo cleanly.\n    #[inline]\n    pub fn open() {}\n}\n";
        let rs_res = cache.extract_captures(None, crate::ast_queries::AstLang::Rust, rs_src);
        let open_sym = rs_res
            .symbols
            .iter()
            .find(|s| s.name == "open")
            .expect("expected Rust open symbol");
        assert_eq!(open_sym.parent_name.as_deref(), Some("Foo"));
        let open_doc = open_sym.doc.as_deref().unwrap_or("");
        assert!(
            open_doc.contains("Opens Foo cleanly") && !open_doc.contains("///"),
            "unexpected Rust doc: {open_doc:?}"
        );

        // 2. Python: class + method docstrings (no leakage) + parent_name + call capture
        let py_src = "class Service:\n    \"\"\"Service docstring\"\"\"\n    def run(self):\n        \"\"\"Run service\"\"\"\n        helper()\n";
        let py_res = cache.extract_captures(None, crate::ast_queries::AstLang::Python, py_src);
        let svc_sym = py_res
            .symbols
            .iter()
            .find(|s| s.name == "Service")
            .expect("expected Python Service symbol");
        assert_eq!(svc_sym.doc.as_deref(), Some("Service docstring"));
        let run_sym = py_res
            .symbols
            .iter()
            .find(|s| s.name == "run")
            .expect("expected Python run symbol");
        assert_eq!(run_sym.parent_name.as_deref(), Some("Service"));
        assert_eq!(run_sym.doc.as_deref(), Some("Run service"));
        assert!(
            run_sym.calls.iter().any(|c| c == "helper"),
            "expected helper call on run: {:?}",
            run_sym.calls
        );

        // 3. TypeScript: JSDoc + export_statement inner @fold.name (function, const, class)
        let ts_src = "/** Greets user */\nexport function greet() { return ok(); }\nexport const arrow = () => 1;\nexport class Greeter {}\n";
        let ts_res = cache.extract_captures(None, crate::ast_queries::AstLang::TypeScript, ts_src);
        let greets: Vec<_> = ts_res.symbols.iter().filter(|s| s.name == "greet").collect();
        assert_eq!(greets.len(), 1, "greet should emit once: {:?}", ts_res.symbols);
        assert!(greets[0].is_export);
        assert!(
            greets[0]
                .doc
                .as_deref()
                .unwrap_or("")
                .contains("Greets user"),
            "expected JSDoc on greet: {:?}",
            greets[0].doc
        );
        let arrows: Vec<_> = ts_res.symbols.iter().filter(|s| s.name == "arrow").collect();
        assert_eq!(arrows.len(), 1, "arrow should emit once: {:?}", ts_res.symbols);
        assert!(arrows[0].is_export);
        let greeters: Vec<_> = ts_res.symbols.iter().filter(|s| s.name == "Greeter").collect();
        assert_eq!(greeters.len(), 1, "Greeter should emit once: {:?}", ts_res.symbols);
        assert!(greeters[0].is_export);

        // 4. Unified ingest_tree_sitter_ast output matches ingest_markdown_or_code
        let mut store_a = IndexStore::new();
        let mut pid_a = 1u32;
        ingest_markdown_or_code(
            &mut store_a,
            1,
            "src/foo.rs".to_string(),
            Modality::Text,
            1,
            rs_src,
            &mut pid_a,
        )
        .unwrap();

        let mut store_b = IndexStore::new();
        let mut pid_b = 1u32;
        super::ingest_tree_sitter_ast(
            &mut store_b,
            1,
            "src/foo.rs".to_string(),
            1,
            super::AstLanguage::Rust,
            rs_src,
            &mut pid_b,
        )
        .unwrap();

        let labels_a: Vec<&str> = store_a.projections().iter().map(|p| p.label.as_str()).collect();
        let labels_b: Vec<&str> = store_b.projections().iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels_a, labels_b);
        assert!(
            labels_b.iter().any(|l| l.starts_with("outline: src/foo.rs [")),
            "expected outline projection: {labels_b:?}"
        );
        assert!(
            labels_b
                .iter()
                .any(|l| l.contains("Foo::open — Opens Foo cleanly.")),
            "expected Foo::open label: {labels_b:?}"
        );
    }
}
