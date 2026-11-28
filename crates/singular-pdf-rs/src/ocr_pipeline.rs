use singular_core_verified::pdf::needle_budget::{pack_needle_window, WindowSlice};
use singular_core_verified::pdf::oracle_gate::{
    admit_extraction, OracleGateConfig, OracleSignals,
};
use singular_core_verified::pdf::tile_geom::{MirageBBox, TileRect};
use singular_core_verified::tokens::TokenKind;

use crate::parser::PdfAccessError;

/// OCR output emitted for a single detected region inside a page tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirageOcrResult {
    pub raw_bbox: MirageBBox,
    pub line_tokens: Vec<u32>,
    pub ocr_bps: u16,
    pub has_ungrounded_fields: bool,
    pub has_non_latin_fallback: bool,
}

/// Trait boundary for Mirage OCR inference over an RGB24 tile buffer.
pub trait MirageOcrBackend {
    fn recognize_tile(
        &self,
        tile_rgb: &[u8],
        tile: TileRect,
    ) -> Result<Vec<MirageOcrResult>, PdfAccessError>;
}

/// Trait boundary for Needle 3 inference (e.g., Cactus 4.0.0 FFI) over a packed token window.
pub trait NeedleBackend {
    fn infer_window(
        &self,
        window: WindowSlice,
        line_tokens: &[u32],
    ) -> Result<Option<u16>, PdfAccessError>;
}

/// Partitions `line_tokens` into contiguous Needle 3 windows (`<= 1024` tokens each).
pub fn pack_all_windows(
    line_tokens: &[u32],
    schema_overhead: u32,
    system_tokens: u32,
) -> Option<Vec<WindowSlice>> {
    if line_tokens.is_empty() {
        return Some(Vec::new());
    }
    let mut windows = Vec::new();
    let mut start_idx: usize = 0;

    while start_idx < line_tokens.len() {
        let slice = pack_needle_window(line_tokens, start_idx, schema_overhead, system_tokens)?;
        if slice.count == 0 {
            return None;
        }
        windows.push(slice);
        start_idx = start_idx.checked_add(slice.count)?;
    }

    Some(windows)
}

/// Evaluates Mirage and Needle signals against `OracleGateConfig`, failing closed to `OpaqueTransport`.
pub fn classify_region(cfg: OracleGateConfig, sig: OracleSignals) -> TokenKind {
    admit_extraction(cfg, sig)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn verify_ocr_pipeline_no_panic() {
    use singular_core_verified::pdf::needle_budget::NEEDLE_MAX_WINDOW;
    let lines: [u32; 4] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= lines.len());
    let schema_overhead: u32 = kani::any();
    let system_tokens: u32 = kani::any();

    if let Some(windows) = pack_all_windows(&lines[..len], schema_overhead, system_tokens) {
        for w in windows {
            assert!(w.used_tokens <= NEEDLE_MAX_WINDOW);
            assert!(w.count > 0);
        }
    }

    let cfg = OracleGateConfig {
        min_ocr_bps: kani::any(),
        min_needle_bps: kani::any(),
        allow_none_needle_conf: kani::any(),
    };
    let sig = OracleSignals {
        ocr_bps: kani::any(),
        needle_bps: if kani::any() {
            Some(kani::any())
        } else {
            None
        },
        has_ungrounded_fields: kani::any(),
        has_non_latin_fallback: kani::any(),
    };
    let kind = classify_region(cfg, sig);
    if sig.has_ungrounded_fields || sig.has_non_latin_fallback {
        assert!(kind == TokenKind::OpaqueTransport);
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_region, pack_all_windows};
    use singular_core_verified::pdf::needle_budget::NEEDLE_MAX_WINDOW;
    use singular_core_verified::pdf::oracle_gate::{OracleGateConfig, OracleSignals};
    use singular_core_verified::tokens::TokenKind;

    #[test]
    fn packs_needle_windows_and_enforces_oracle_gate() {
        let windows = pack_all_windows(&[400, 500, 400], 100, 20).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].count, 2);
        assert_eq!(windows[0].used_tokens, 1020);
        assert_eq!(windows[1].count, 1);
        assert!(windows.iter().all(|w| w.used_tokens <= NEEDLE_MAX_WINDOW));

        // Oversized single line fails closed instead of looping.
        assert!(pack_all_windows(&[1000], 50, 0).is_none());

        let cfg = OracleGateConfig {
            min_ocr_bps: 8000,
            min_needle_bps: 7500,
            allow_none_needle_conf: false,
        };
        assert_eq!(
            classify_region(
                cfg,
                OracleSignals {
                    ocr_bps: 9000,
                    needle_bps: Some(8500),
                    has_ungrounded_fields: false,
                    has_non_latin_fallback: false,
                }
            ),
            TokenKind::Semantic
        );
        assert_eq!(
            classify_region(
                cfg,
                OracleSignals {
                    ocr_bps: 9000,
                    needle_bps: None,
                    has_ungrounded_fields: false,
                    has_non_latin_fallback: false,
                }
            ),
            TokenKind::OpaqueTransport
        );
    }
}
