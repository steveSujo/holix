/// Literal escape slot metadata matching `SingularSpec.LiteralSlot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSlotMeta {
    pub offset: usize,
    pub len: usize,
}

/// Deterministic byte-level patch operation matching `SingularSpec.ResidualDelta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidualOp {
    pub offset: usize,
    pub byte: u8,
}

/// Checks that every residual patch offset is strictly inside `buf_len`.
pub fn validate_residual_offsets(buf_len: usize, ops: &[ResidualOp]) -> bool {
    let mut i: usize = 0;
    while i < ops.len() {
        match ops.get(i) {
            Some(op) => {
                if op.offset >= buf_len {
                    return false;
                }
            }
            None => return false,
        }
        i = i.saturating_add(1);
    }
    true
}

/// Atomically applies sparse byte overwrites to `buf`, returning `false` without mutating `buf` if any offset is out of bounds.
pub fn apply_residual_patch(buf: &mut [u8], ops: &[ResidualOp]) -> bool {
    if !validate_residual_offsets(buf.len(), ops) {
        return false;
    }

    let mut i: usize = 0;
    while i < ops.len() {
        match ops.get(i) {
            Some(op) => match buf.get_mut(op.offset) {
                Some(slot) => *slot = op.byte,
                None => return false,
            },
            None => return false,
        }
        i = i.saturating_add(1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{apply_residual_patch, ResidualOp};

    #[test]
    fn empty_ops_is_identity() {
        let mut buf = [1, 2, 3, 4];
        assert!(apply_residual_patch(&mut buf, &[]));
        assert_eq!(buf, [1, 2, 3, 4]);
    }

    #[test]
    fn valid_patch_round_trips() {
        let mut buf = [10, 20, 30, 40];
        let ops = [
            ResidualOp {
                offset: 1,
                byte: 99,
            },
            ResidualOp {
                offset: 3,
                byte: 77,
            },
        ];
        assert!(apply_residual_patch(&mut buf, &ops));
        assert_eq!(buf, [10, 99, 30, 77]);
    }

    #[test]
    fn out_of_bounds_fails_atomically() {
        let mut buf = [10, 20, 30];
        let ops = [
            ResidualOp {
                offset: 0,
                byte: 99,
            },
            ResidualOp {
                offset: 3,
                byte: 77,
            },
        ];
        assert!(!apply_residual_patch(&mut buf, &ops));
        assert_eq!(buf, [10, 20, 30]);
    }
}
