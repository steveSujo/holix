import Aeneas
import SingularSpec.UnifiedConceptLattice
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Lattice

open singular_core_verified

@[step]
theorem validate_upward_edge_spec
    (src_rank dst_rank : Std.U32) (is_only_opaque is_projection : Bool) :
    lattice.validate_upward_edge src_rank dst_rank is_only_opaque is_projection ⦃ res =>
      (is_projection = true → res = !is_only_opaque) ∧
      (is_projection = false → res = decide (src_rank.val < dst_rank.val)) ⦄ := by
  unfold lattice.validate_upward_edge
  cases is_projection <;> simp

theorem validate_upward_edge_no_panic
    (src_rank dst_rank : Std.U32) (is_only_opaque is_projection : Bool) :
    ∃ res, lattice.validate_upward_edge src_rank dst_rank is_only_opaque is_projection = ok res := by
  have h := validate_upward_edge_spec src_rank dst_rank is_only_opaque is_projection
  cases hm : lattice.validate_upward_edge src_rank dst_rank is_only_opaque is_projection with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

theorem validate_upward_edge_opaque_exclusion
    (src_rank dst_rank : Std.U32) :
    lattice.validate_upward_edge src_rank dst_rank true true = ok false := by
  unfold lattice.validate_upward_edge
  simp

theorem validate_upward_edge_rank_strict
    (src_rank dst_rank : Std.U32) (is_only_opaque : Bool)
    (h_ok : lattice.validate_upward_edge src_rank dst_rank is_only_opaque false = ok true) :
    src_rank.val < dst_rank.val := by
  unfold lattice.validate_upward_edge at h_ok
  simp_all

@[step]
theorem is_cross_document_intersection_spec
    (asset_a asset_b : Std.U64) (target_a target_b : Std.U32) :
    lattice.is_cross_document_intersection asset_a asset_b target_a target_b ⦃ res =>
      res = true ↔ asset_a ≠ asset_b ∧ target_a = target_b ⦄ := by
  unfold lattice.is_cross_document_intersection
  split_ifs with hdiff
  · simp_all
  · simp_all

theorem is_cross_document_intersection_no_panic
    (asset_a asset_b : Std.U64) (target_a target_b : Std.U32) :
    ∃ res, lattice.is_cross_document_intersection asset_a asset_b target_a target_b = ok res := by
  have h := is_cross_document_intersection_spec asset_a asset_b target_a target_b
  cases hm : lattice.is_cross_document_intersection asset_a asset_b target_a target_b with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

end SingularProofs.Lattice
