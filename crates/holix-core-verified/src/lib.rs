//! Formally verified `#![no_std]` kernel invariants for `holix`.
//!
//! This crate isolates pure arithmetic, coordinate validation, token-budget
//! packing, concept-DAG acyclicity, residual patching, and fail-closed hydration
//! gates so Charon and Aeneas can extract every function to Lean 4 without I/O.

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
    clippy::cast_possible_wrap,
    clippy::cast_lossless
)]
#![allow(
    clippy::needless_range_loop,
    clippy::manual_swap,
    clippy::while_let_loop,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::manual_range_contains,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::question_mark
)]

pub mod codec;
pub mod coords;
pub mod lattice;
pub mod pdf;
pub mod retrieval;
pub mod store_compat;
pub mod tokens;

/// Checked `u32` span end helper for Layer 2 boundary smoke checks.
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
