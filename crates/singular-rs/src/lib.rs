use singular_core_verified::checked_span_end;

/// Layer 2 runtime smoke boundary delegating span arithmetic to Layer 1.
pub fn validate_runtime_span(offset: u32, len: u32, total: u32) -> bool {
    matches!(checked_span_end(offset, len), Some(end) if end <= total)
}

#[cfg(kani)]
#[kani::proof]
fn verify_runtime_span_no_panic() {
    let offset: u32 = kani::any();
    let len: u32 = kani::any();
    let total: u32 = kani::any();
    let ok = validate_runtime_span(offset, len, total);
    if ok {
        assert!(len <= total);
    }
}

#[cfg(test)]
mod tests {
    use super::validate_runtime_span;

    #[test]
    fn smoke_validate_runtime_span() {
        assert!(validate_runtime_span(0, 10, 10));
        assert!(!validate_runtime_span(5, 10, 10));
    }
}
