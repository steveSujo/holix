use crate::tokens::TokenKind;

/// Maximum confidence in basis points (`100.00%`).
pub const BPS_MAX: u16 = 10_000;

/// Thresholds governing promotion of PDF extractions into semantic tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleGateConfig {
    pub min_ocr_bps: u16,
    pub min_needle_bps: u16,
    pub allow_none_needle_conf: bool,
}

/// Signals emitted by Mirage OCR and Needle 3 for a single region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleSignals {
    pub ocr_bps: u16,
    pub needle_bps: Option<u16>,
    pub has_ungrounded_fields: bool,
    pub has_non_latin_fallback: bool,
}

/// Admits clean grounded extractions as `Semantic` and downgrades failures to `OpaqueTransport`.
pub fn admit_extraction(cfg: OracleGateConfig, sig: OracleSignals) -> TokenKind {
    if sig.ocr_bps > BPS_MAX
        || sig.ocr_bps < cfg.min_ocr_bps
        || sig.has_ungrounded_fields
        || sig.has_non_latin_fallback
    {
        return TokenKind::OpaqueTransport;
    }

    match sig.needle_bps {
        Some(bps) => {
            if bps <= BPS_MAX && bps >= cfg.min_needle_bps {
                TokenKind::Semantic
            } else {
                TokenKind::OpaqueTransport
            }
        }
        None => {
            if cfg.allow_none_needle_conf {
                TokenKind::Semantic
            } else {
                TokenKind::OpaqueTransport
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{admit_extraction, OracleGateConfig, OracleSignals};
    use crate::tokens::TokenKind;

    #[test]
    fn downgrades_ungrounded_non_latin_and_oob_bps() {
        let cfg = OracleGateConfig {
            min_ocr_bps: 8000,
            min_needle_bps: 7500,
            allow_none_needle_conf: false,
        };
        let base = OracleSignals {
            ocr_bps: 9000,
            needle_bps: Some(8500),
            has_ungrounded_fields: false,
            has_non_latin_fallback: false,
        };
        assert_eq!(admit_extraction(cfg, base), TokenKind::Semantic);

        assert_eq!(
            admit_extraction(
                cfg,
                OracleSignals {
                    has_ungrounded_fields: true,
                    ..base
                }
            ),
            TokenKind::OpaqueTransport
        );
        assert_eq!(
            admit_extraction(
                cfg,
                OracleSignals {
                    has_non_latin_fallback: true,
                    ..base
                }
            ),
            TokenKind::OpaqueTransport
        );
        assert_eq!(
            admit_extraction(
                cfg,
                OracleSignals {
                    ocr_bps: 10_001,
                    ..base
                }
            ),
            TokenKind::OpaqueTransport
        );
    }

    #[test]
    fn gates_none_needle_confidence_for_local_lora() {
        let sig = OracleSignals {
            ocr_bps: 9000,
            needle_bps: None,
            has_ungrounded_fields: false,
            has_non_latin_fallback: false,
        };
        assert_eq!(
            admit_extraction(
                OracleGateConfig {
                    min_ocr_bps: 8000,
                    min_needle_bps: 7500,
                    allow_none_needle_conf: false,
                },
                sig
            ),
            TokenKind::OpaqueTransport
        );
        assert_eq!(
            admit_extraction(
                OracleGateConfig {
                    min_ocr_bps: 8000,
                    min_needle_bps: 7500,
                    allow_none_needle_conf: true,
                },
                sig
            ),
            TokenKind::Semantic
        );
    }
}
