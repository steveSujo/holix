use singular_core_verified::checked_span_end;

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
    use super::validate_pdf_span;

    #[test]
    fn smoke_validate_pdf_span() {
        assert!(validate_pdf_span(16, 32, 64));
        assert!(!validate_pdf_span(u32::MAX, 1, u32::MAX));
    }
}
