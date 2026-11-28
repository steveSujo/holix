use singular_core_verified::codec::{apply_residual_patch, ResidualOp};
use singular_core_verified::coords::{Coordinate, Modality};
use singular_core_verified::tokens::TokenKind;
use singular_pdf_rs::parser::{PageRasterizer, PdfAccessError};
use singular_pdf_rs::ocr_pipeline::{MirageOcrBackend, NeedleBackend};
use singular_pdf_rs::SingularPdfEngine;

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
        })?;
        ids.push(proj_id);
    }

    Ok(ids)
}

/// Ingests a PDF payload through `SingularPdfEngine` into `store`, preserving Layer 1 fail-closed bounds.
#[allow(clippy::too_many_arguments)]
pub fn ingest_pdf<R, O, N>(
    store: &mut IndexStore,
    engine: &SingularPdfEngine<R, O, N>,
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
        })?;
        ids.push(proj_id);
    }
    Ok(ids)
}

/// Atomically patches a perceptual buffer using Layer 1 `apply_residual_patch`.
pub fn patch_perceptual_buffer(buf: &mut [u8], ops: &[ResidualOp]) -> bool {
    apply_residual_patch(buf, ops)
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

#[cfg(test)]
mod tests {
    use super::{ingest_markdown_or_code, ingest_pdf, patch_perceptual_buffer};
    use crate::store::IndexStore;
    use singular_core_verified::codec::ResidualOp;
    use singular_core_verified::coords::Modality;
    use singular_core_verified::pdf::needle_budget::WindowSlice;
    use singular_core_verified::pdf::oracle_gate::OracleGateConfig;
    use singular_core_verified::pdf::tile_geom::{MirageBBox, PageDims, TileRect};
    use singular_core_verified::tokens::TokenKind;
    use singular_pdf_rs::ocr_pipeline::{MirageOcrBackend, MirageOcrResult, NeedleBackend};
    use singular_pdf_rs::parser::{PageRasterizer, PdfAccessError, RasterPage};
    use singular_pdf_rs::{PdfEngineConfig, SingularPdfEngine};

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

        let engine = SingularPdfEngine {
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
}
