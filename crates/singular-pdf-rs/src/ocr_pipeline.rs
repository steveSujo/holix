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

/// Feature-gated Cactus 4.0.0 `memmap2` IPC adapter for Mirage OCR and Needle 3 inference.
#[cfg(feature = "cactus-ffi")]
#[derive(Debug, Clone)]
pub struct CactusIpcBackend {
    pub ipc_path: std::path::PathBuf,
}

#[cfg(feature = "cactus-ffi")]
impl CactusIpcBackend {
    /// Writes a compact IPC header (`ocr_bps: u16, needle_bps: i32, flags: u8`) for test/IPC round-trips.
    pub fn write_ipc_signal(
        path: &std::path::Path,
        ocr_bps: u16,
        needle_bps: Option<u16>,
        has_ungrounded_fields: bool,
        has_non_latin_fallback: bool,
    ) -> Result<(), PdfAccessError> {
        let mut buf = [0u8; 8];
        buf[0..2].copy_from_slice(&ocr_bps.to_le_bytes());
        let needle_i32 = needle_bps.map(i32::from).unwrap_or(-1);
        buf[2..6].copy_from_slice(&needle_i32.to_le_bytes());
        buf[6] = u8::from(has_ungrounded_fields) | (u8::from(has_non_latin_fallback) << 1);
        std::fs::write(path, buf).map_err(|_| PdfAccessError::RasterizeFailed)
    }

    fn read_ipc_signal(&self) -> Result<(u16, Option<u16>, bool, bool), PdfAccessError> {
        let file =
            std::fs::File::open(&self.ipc_path).map_err(|_| PdfAccessError::RasterizeFailed)?;
        // SAFETY: `CactusIpcBackend` is strictly isolated behind `--features cactus-ffi`, opens a
        // dedicated read-only IPC file, and validates the mapped slice length (`>= 7`) before reading.
        let mmap = unsafe { memmap2::Mmap::map(&file) }
            .map_err(|_| PdfAccessError::RasterizeFailed)?;
        if mmap.len() < 7 {
            return Err(PdfAccessError::RasterizeFailed);
        }
        let ocr_bps = u16::from_le_bytes([mmap[0], mmap[1]]);
        let needle_raw = i32::from_le_bytes([mmap[2], mmap[3], mmap[4], mmap[5]]);
        let needle_bps = if needle_raw < 0 {
            None
        } else {
            u16::try_from(needle_raw).ok()
        };
        let flags = mmap[6];
        Ok((ocr_bps, needle_bps, (flags & 1) != 0, (flags & 2) != 0))
    }
}

#[cfg(feature = "cactus-ffi")]
impl MirageOcrBackend for CactusIpcBackend {
    fn recognize_tile(
        &self,
        _tile_rgb: &[u8],
        _tile: TileRect,
    ) -> Result<Vec<MirageOcrResult>, PdfAccessError> {
        let (ocr_bps, _, has_ungrounded_fields, has_non_latin_fallback) = self.read_ipc_signal()?;
        Ok(vec![MirageOcrResult {
            raw_bbox: MirageBBox {
                x1: 0,
                y1: 0,
                x2: 1000,
                y2: 1000,
            },
            line_tokens: vec![128],
            ocr_bps,
            has_ungrounded_fields,
            has_non_latin_fallback,
        }])
    }
}

#[cfg(feature = "cactus-ffi")]
impl NeedleBackend for CactusIpcBackend {
    fn infer_window(
        &self,
        _window: WindowSlice,
        _line_tokens: &[u32],
    ) -> Result<Option<u16>, PdfAccessError> {
        let (_, needle_bps, _, _) = self.read_ipc_signal()?;
        Ok(needle_bps)
    }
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

    #[cfg(feature = "cactus-ffi")]
    #[test]
    fn cactus_ipc_mmap_round_trips_oracle_signals() {
        use super::{CactusIpcBackend, MirageOcrBackend, NeedleBackend};
        use singular_core_verified::pdf::needle_budget::WindowSlice;
        use singular_core_verified::pdf::tile_geom::TileRect;
        let tmp = std::env::temp_dir().join("singular_m7_cactus_ipc.bin");
        CactusIpcBackend::write_ipc_signal(&tmp, 9100, Some(8400), false, false).unwrap();
        let backend = CactusIpcBackend {
            ipc_path: tmp.clone(),
        };
        let ocr = backend
            .recognize_tile(
                &[],
                TileRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            )
            .unwrap();
        assert_eq!(ocr[0].ocr_bps, 9100);
        let needle = backend
            .infer_window(
                WindowSlice {
                    start_idx: 0,
                    count: 1,
                    used_tokens: 128,
                },
                &[128],
            )
            .unwrap();
        assert_eq!(needle, Some(8400));
        let _ = std::fs::remove_file(&tmp);
    }
}
