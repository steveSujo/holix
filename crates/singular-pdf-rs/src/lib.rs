pub mod ocr_pipeline;
pub mod parser;
pub mod tiler;

use singular_core_verified::checked_span_end;
use singular_core_verified::coords::Coordinate;
use singular_core_verified::pdf::needle_budget::WindowSlice;
use singular_core_verified::pdf::oracle_gate::{OracleGateConfig, OracleSignals};
use singular_core_verified::tokens::TokenKind;

use crate::ocr_pipeline::{
    classify_region, pack_all_windows, MirageOcrBackend, NeedleBackend,
};
use crate::parser::{inspect_pdf_bytes, PageRasterizer, PdfAccessError};
use crate::tiler::{extract_tile_rgb, map_ocr_box, plan_page_tiles};

/// Configuration for Layer 2 PDF rasterization, tiling, Needle windowing, and Oracle admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfEngineConfig {
    pub tile_size: u32,
    pub overlap: u32,
    pub max_tiles_per_page: usize,
    pub schema_overhead: u32,
    pub system_tokens: u32,
    pub oracle_gate: OracleGateConfig,
}

/// Extracted and admitted PDF region ready for Layer 2 indexing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPdfRegion {
    pub coord: Coordinate,
    pub token_kind: TokenKind,
    pub windows: Vec<WindowSlice>,
}

/// Layer 2 PDF engine orchestrating bounds checks, tiling, OCR, Needle 3, and Oracle admission.
pub struct SingularPdfEngine<R, O, N> {
    pub config: PdfEngineConfig,
    pub rasterizer: R,
    pub ocr: O,
    pub needle: N,
}

impl<R, O, N> SingularPdfEngine<R, O, N>
where
    R: PageRasterizer,
    O: MirageOcrBackend,
    N: NeedleBackend,
{
    /// Processes a PDF byte payload into admitted `ExtractedPdfRegion` entries, failing closed on invalid inputs.
    pub fn process_document(
        &self,
        bytes: &[u8],
        has_encrypt_dict: bool,
        xref_span: Option<(u64, u64)>,
    ) -> Result<Vec<ExtractedPdfRegion>, PdfAccessError> {
        inspect_pdf_bytes(bytes, has_encrypt_dict, xref_span)?;
        let pages = self.rasterizer.page_count(bytes)?;
        let mut out = Vec::new();

        for page_index in 0..pages {
            let page = self.rasterizer.rasterize_page(bytes, page_index)?;
            let tiles = plan_page_tiles(
                page.dims,
                self.config.tile_size,
                self.config.overlap,
                self.config.max_tiles_per_page,
            )
            .ok_or(PdfAccessError::InvalidPageBuffer)?;

            for tile in tiles {
                let tile_rgb =
                    extract_tile_rgb(&page, tile).ok_or(PdfAccessError::InvalidPageBuffer)?;
                let ocr_regions = self.ocr.recognize_tile(&tile_rgb, tile)?;

                for region in ocr_regions {
                    let coord = map_ocr_box(page_index, tile, region.raw_bbox, page.dims)
                        .ok_or(PdfAccessError::InvalidPageBuffer)?;

                    let Some(windows) = pack_all_windows(
                        &region.line_tokens,
                        self.config.schema_overhead,
                        self.config.system_tokens,
                    ) else {
                        out.push(ExtractedPdfRegion {
                            coord,
                            token_kind: TokenKind::OpaqueTransport,
                            windows: Vec::new(),
                        });
                        continue;
                    };

                    let mut min_needle: Option<u16> = None;
                    let mut missing_needle = windows.is_empty();
                    for window in &windows {
                        match self.needle.infer_window(*window, &region.line_tokens)? {
                            Some(bps) if !missing_needle => {
                                min_needle = Some(match min_needle {
                                    Some(prev) => prev.min(bps),
                                    None => bps,
                                });
                            }
                            _ => {
                                missing_needle = true;
                                min_needle = None;
                            }
                        }
                    }

                    let token_kind = classify_region(
                        self.config.oracle_gate,
                        OracleSignals {
                            ocr_bps: region.ocr_bps,
                            needle_bps: min_needle,
                            has_ungrounded_fields: region.has_ungrounded_fields,
                            has_non_latin_fallback: region.has_non_latin_fallback,
                        },
                    );
                    out.push(ExtractedPdfRegion {
                        coord,
                        token_kind,
                        windows,
                    });
                }
            }
        }

        Ok(out)
    }
}

/// Layer 2 PDF engine smoke boundary delegating span arithmetic to Layer 1.
pub fn validate_pdf_span(offset: u32, len: u32, file_len: u32) -> bool {
    match checked_span_end(offset, len) {
        Some(end) => end <= file_len,
        None => false,
    }
}

#[cfg(kani)]
#[kani::proof]
fn verify_pdf_span_no_panic() {
    let offset: u32 = kani::any();
    let len: u32 = kani::any();
    let file_len: u32 = kani::any();
    let ok = validate_pdf_span(offset, len, file_len);
    if ok {
        assert!(offset <= file_len);
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_pdf_span, PdfEngineConfig, SingularPdfEngine};
    use crate::ocr_pipeline::{MirageOcrBackend, MirageOcrResult, NeedleBackend};
    use crate::parser::{PageRasterizer, PdfAccessError, RasterPage};
    use singular_core_verified::pdf::needle_budget::WindowSlice;
    use singular_core_verified::pdf::oracle_gate::OracleGateConfig;
    use singular_core_verified::pdf::tile_geom::{MirageBBox, PageDims, TileRect};
    use singular_core_verified::tokens::TokenKind;

    struct MockRasterizer;
    impl PageRasterizer for MockRasterizer {
        fn page_count(&self, _bytes: &[u8]) -> Result<u32, PdfAccessError> {
            Ok(1)
        }
        fn rasterize_page(
            &self,
            _bytes: &[u8],
            _page_index: u32,
        ) -> Result<RasterPage, PdfAccessError> {
            let dims = PageDims {
                width: 4,
                height: 4,
            };
            RasterPage::new(dims, vec![0u8; 4 * 4 * 3])
        }
    }

    struct MockOcr;
    impl MirageOcrBackend for MockOcr {
        fn recognize_tile(
            &self,
            _tile_rgb: &[u8],
            tile: TileRect,
        ) -> Result<Vec<MirageOcrResult>, PdfAccessError> {
            if tile.x == 0 && tile.y == 0 {
                Ok(vec![
                    MirageOcrResult {
                        raw_bbox: MirageBBox {
                            x1: 0,
                            y1: 0,
                            x2: 500,
                            y2: 500,
                        },
                        line_tokens: vec![200, 300],
                        ocr_bps: 9200,
                        has_ungrounded_fields: false,
                        has_non_latin_fallback: false,
                    },
                    MirageOcrResult {
                        raw_bbox: MirageBBox {
                            x1: 0,
                            y1: 500,
                            x2: 1000,
                            y2: 1000,
                        },
                        line_tokens: vec![200],
                        ocr_bps: 9200,
                        has_ungrounded_fields: true,
                        has_non_latin_fallback: false,
                    },
                ])
            } else {
                Ok(Vec::new())
            }
        }
    }

    struct MockNeedle;
    impl NeedleBackend for MockNeedle {
        fn infer_window(
            &self,
            _window: WindowSlice,
            _line_tokens: &[u32],
        ) -> Result<Option<u16>, PdfAccessError> {
            Ok(Some(8800))
        }
    }

    #[test]
    fn smoke_validate_pdf_span() {
        assert!(validate_pdf_span(16, 32, 64));
        assert!(!validate_pdf_span(u32::MAX, 1, u32::MAX));
    }

    #[test]
    fn processes_synthetic_pdf_document_end_to_end() {
        let engine = SingularPdfEngine {
            config: PdfEngineConfig {
                tile_size: 4,
                overlap: 0,
                max_tiles_per_page: 4,
                schema_overhead: 100,
                system_tokens: 20,
                oracle_gate: OracleGateConfig {
                    min_ocr_bps: 8000,
                    min_needle_bps: 7500,
                    allow_none_needle_conf: false,
                },
            },
            rasterizer: MockRasterizer,
            ocr: MockOcr,
            needle: MockNeedle,
        };

        assert_eq!(
            engine.process_document(b"%PDF-1.7\n", true, None),
            Err(PdfAccessError::EncryptedPdf)
        );

        let regions = engine
            .process_document(b"%PDF-1.7\n", false, Some((0, 9)))
            .unwrap();
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].token_kind, TokenKind::Semantic);
        assert_eq!(regions[1].token_kind, TokenKind::OpaqueTransport);
    }
}
