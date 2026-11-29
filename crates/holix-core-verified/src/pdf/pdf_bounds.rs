use crate::coords::{validate_coordinate, Coordinate};

/// Access verdict after checking `/Encrypt` dictionary presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfAccessVerdict {
    Allowed,
    EncryptedRejected,
}

/// Checks that `header` begins with the 5-byte `%PDF-` signature.
pub fn has_pdf_header(header: &[u8]) -> bool {
    if header.len() < 5 {
        return false;
    }
    let magic = b"%PDF-";
    let mut i: usize = 0;
    while i < 5 {
        match (header.get(i), magic.get(i)) {
            (Some(actual), Some(expected)) => {
                if *actual != *expected {
                    return false;
                }
            }
            _ => return false,
        }
        i = i.saturating_add(1);
    }
    true
}

/// Validates an XRef or object byte span against `file_len` using Layer 1 coordinate checks.
pub fn validate_pdf_span(offset: u64, len: u64, file_len: u64) -> bool {
    validate_coordinate(
        Coordinate::BinarySpan {
            byte_offset: offset,
            length: len,
        },
        file_len,
    )
}

/// Fails closed whenever a PDF carries an `/Encrypt` dictionary.
pub fn check_pdf_access(has_encrypt_dict: bool) -> PdfAccessVerdict {
    if has_encrypt_dict {
        PdfAccessVerdict::EncryptedRejected
    } else {
        PdfAccessVerdict::Allowed
    }
}

#[cfg(test)]
mod tests {
    use super::{check_pdf_access, has_pdf_header, validate_pdf_span, PdfAccessVerdict};

    #[test]
    fn validates_pdf_header_bytes() {
        assert!(has_pdf_header(b"%PDF-1.7\n"));
        assert!(!has_pdf_header(b"%PDF"));
        assert!(!has_pdf_header(b"NOTPDF"));
    }

    #[test]
    fn rejects_pdf_span_overflow() {
        assert!(!validate_pdf_span(u64::MAX, 1, u64::MAX));
        assert!(validate_pdf_span(128, 64, 192));
    }

    #[test]
    fn rejects_encrypted_pdf() {
        assert_eq!(check_pdf_access(true), PdfAccessVerdict::EncryptedRejected);
        assert_eq!(check_pdf_access(false), PdfAccessVerdict::Allowed);
    }
}
