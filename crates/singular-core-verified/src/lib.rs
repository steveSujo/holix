#![no_std]
#![forbid(unsafe_code)]
#![deny(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable,
    clippy::integer_division,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
#![allow(clippy::needless_range_loop, clippy::manual_swap)]

/// Layer 1 workspace smoke check proving checked addition compiles under Aeneas constraints.
pub fn checked_span_end(offset: u32, len: u32) -> Option<u32> {
    offset.checked_add(len)
}

#[cfg(test)]
mod tests {
    use super::checked_span_end;

    #[test]
    fn smoke_checked_span_end() {
        assert_eq!(checked_span_end(10, 5), Some(15));
        assert_eq!(checked_span_end(u32::MAX, 1), None);
    }
}
