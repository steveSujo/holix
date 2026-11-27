/// Namespace tag isolating semantic tokens from opaque transport tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Semantic,
    OpaqueTransport,
}

/// Token metadata descriptor matching `SingularSpec.Token`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenMeta {
    pub id: u32,
    pub kind: TokenKind,
}

/// Counts tokens unfolded up to `depth` layers using overflow-safe addition.
pub fn unfold_token_count(layer_lens: &[u32], depth: usize) -> Option<u32> {
    let limit = if depth < layer_lens.len() {
        depth
    } else {
        layer_lens.len()
    };
    let mut total: u32 = 0;
    let mut i: usize = 0;
    while i < limit {
        match layer_lens.get(i) {
            Some(layer_len) => match total.checked_add(*layer_len) {
                Some(next) => total = next,
                None => return None,
            },
            None => return None,
        }
        i = i.saturating_add(1);
    }
    Some(total)
}

/// Returns `true` when every token in `kinds` is `OpaqueTransport` (vacuously `true` if empty).
pub fn projection_is_only_opaque(kinds: &[TokenKind]) -> bool {
    let mut i: usize = 0;
    while i < kinds.len() {
        match kinds.get(i) {
            Some(TokenKind::OpaqueTransport) => {}
            _ => return false,
        }
        i = i.saturating_add(1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{projection_is_only_opaque, unfold_token_count, TokenKind};

    #[test]
    fn unfold_monotonic_and_capped() {
        let layers = [3, 5, 8];
        let c0 = unfold_token_count(&layers, 0);
        let c1 = unfold_token_count(&layers, 1);
        let c2 = unfold_token_count(&layers, 2);
        let c99 = unfold_token_count(&layers, 99);
        assert_eq!(c0, Some(0));
        assert_eq!(c1, Some(3));
        assert_eq!(c2, Some(8));
        assert_eq!(c99, Some(16));
    }

    #[test]
    fn unfold_overflow_returns_none() {
        let layers = [u32::MAX, 1];
        assert_eq!(unfold_token_count(&layers, 2), None);
    }

    #[test]
    fn opaque_projection_semantics() {
        assert!(projection_is_only_opaque(&[]));
        assert!(projection_is_only_opaque(&[
            TokenKind::OpaqueTransport,
            TokenKind::OpaqueTransport
        ]));
        assert!(!projection_is_only_opaque(&[
            TokenKind::OpaqueTransport,
            TokenKind::Semantic
        ]));
    }
}
