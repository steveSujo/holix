/// Asset modality matching `SingularSpec.Modality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modality {
    Text,
    Pdf,
    Audio,
    Video,
    Binary,
}

/// Pixel bounding box matching `SingularSpec.BoundingBox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundingBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Slice coordinate matching `SingularSpec.Coordinate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coordinate {
    TextRange { start_char: u64, end_char: u64 },
    PdfRegion { page: u32, bbox: BoundingBox },
    MediaTimestamp { start_ms: u64, end_ms: u64 },
    BinarySpan { byte_offset: u64, length: u64 },
}

/// Validates a coordinate against an asset payload length using overflow-safe arithmetic.
pub fn validate_coordinate(coord: Coordinate, payload_len: u64) -> bool {
    match coord {
        Coordinate::TextRange {
            start_char,
            end_char,
        } => start_char <= end_char,
        Coordinate::PdfRegion { page: _, bbox } => bbox.width > 0 && bbox.height > 0,
        Coordinate::MediaTimestamp { start_ms, end_ms } => start_ms <= end_ms,
        Coordinate::BinarySpan {
            byte_offset,
            length,
        } => match byte_offset.checked_add(length) {
            Some(end) => end <= payload_len,
            None => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_coordinate, BoundingBox, Coordinate};

    #[test]
    fn rejects_zero_area_pdf_bbox() {
        let zero_w = Coordinate::PdfRegion {
            page: 0,
            bbox: BoundingBox {
                x: 1,
                y: 2,
                width: 0,
                height: 10,
            },
        };
        let zero_h = Coordinate::PdfRegion {
            page: 0,
            bbox: BoundingBox {
                x: 1,
                y: 2,
                width: 10,
                height: 0,
            },
        };
        assert!(!validate_coordinate(zero_w, 100));
        assert!(!validate_coordinate(zero_h, 100));
    }

    #[test]
    fn rejects_binary_span_overflow_and_oob() {
        let overflow = Coordinate::BinarySpan {
            byte_offset: u64::MAX,
            length: 1,
        };
        let oob = Coordinate::BinarySpan {
            byte_offset: 90,
            length: 11,
        };
        assert!(!validate_coordinate(overflow, u64::MAX));
        assert!(!validate_coordinate(oob, 100));
    }

    #[test]
    fn accepts_valid_boundary_coordinates() {
        assert!(validate_coordinate(
            Coordinate::TextRange {
                start_char: 5,
                end_char: 5
            },
            0
        ));
        assert!(validate_coordinate(
            Coordinate::MediaTimestamp {
                start_ms: 10,
                end_ms: 20
            },
            0
        ));
        assert!(validate_coordinate(
            Coordinate::PdfRegion {
                page: 1,
                bbox: BoundingBox {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                }
            },
            0
        ));
        assert!(validate_coordinate(
            Coordinate::BinarySpan {
                byte_offset: 50,
                length: 50
            },
            100
        ));
    }
}
