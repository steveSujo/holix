import Aeneas
import SingularSpec.HardTokenRoundTripping
import SingularProofs.AeneasHelpers
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Codec

open singular_core_verified

@[simp]
def applyOps (buf : List Std.U8) : List codec.ResidualOp → List Std.U8
  | [] => buf
  | op :: rest => applyOps (buf.set op.offset.val op.byte) rest

theorem applyOps_length (buf : List Std.U8) (ops : List codec.ResidualOp) :
    (applyOps buf ops).length = buf.length := by
  induction ops generalizing buf with
  | nil => rfl
  | cons op rest ih => simp [applyOps, ih, List.length_set]

theorem applyOps_take_succ (buf : List Std.U8) (ops : List codec.ResidualOp)
    (i : Nat) (hi : i < ops.length) :
    applyOps buf (ops.take (i + 1)) =
      (applyOps buf (ops.take i)).set (ops[i]'hi).offset.val (ops[i]'hi).byte := by
  rw [List.take_add_one, List.getElem?_eq_getElem hi]
  simp only [Option.toList_some]
  induction ops generalizing buf i with
  | nil => simp at hi
  | cons op rest ih =>
    cases i with
    | zero => simp [applyOps]
    | succ i' =>
      simp only [List.take_succ_cons, List.getElem_cons_succ, applyOps]
      exact ih (buf.set op.offset.val op.byte) i' (by simp only [List.length_cons] at hi; omega)

@[step]
theorem validate_residual_offsets_loop_spec
    (buf_len : Std.Usize) (ops : Slice codec.ResidualOp) (i : Std.Usize)
    (hi : i.val ≤ ops.val.length) :
    codec.validate_residual_offsets_loop buf_len ops i ⦃ res =>
      res = true ↔ ∀ j (_hj : i.val ≤ j) (hj2 : j < ops.val.length),
        (ops.val[j]'hj2).offset.val < buf_len.val ⦄ := by
  unfold codec.validate_residual_offsets_loop
  apply loop.spec_decr_nat
    (measure := fun i1 => ops.val.length - i1.val)
    (inv := fun i1 =>
      i.val ≤ i1.val ∧ i1.val ≤ ops.val.length ∧
      (∀ j, i.val ≤ j → j < i1.val →
        ∃ (hj2 : j < ops.val.length), (ops.val[j]'hj2).offset.val < buf_len.val))
  · intro i1 ⟨hge_i, hi1, hprev⟩
    unfold codec.validate_residual_offsets_loop.body
    by_cases hlt : i1 < Slice.len ops
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < ops.val.length := by scalar_tac
      simp only [core.slice.Slice.get, core.num.Usize.saturating_add, lift]
      step*
      · simp_all
      case h1 =>
        simp only [Bool.false_eq_true, false_iff, not_forall]
        refine ⟨i1.val, by omega, hi1_lt, ?_⟩
        simp_all
      case h2 =>
        have hs := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
        rw [hs]
        refine ⟨by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
        intro j hj1 hj2
        by_cases heq : j = i1.val
        · subst heq; refine ⟨hi1_lt, ?_⟩; simp_all
        · have hj_prev : j < i1.val := by omega
          exact hprev j hj1 hj_prev
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have heq : i1.val = ops.val.length := by scalar_tac
      constructor
      · intro _ j hj1 hj2
        rw [← heq] at hj2
        exact (hprev j hj1 hj2).2
      · intro _; exact True.intro
  · exact ⟨by omega, hi, fun _ _ _ => by omega⟩

@[step]
theorem validate_residual_offsets_spec
    (buf_len : Std.Usize) (ops : Slice codec.ResidualOp) :
    codec.validate_residual_offsets buf_len ops ⦃ res =>
      res = true ↔ ∀ op ∈ ops.val, op.offset.val < buf_len.val ⦄ := by
  unfold codec.validate_residual_offsets
  have h := validate_residual_offsets_loop_spec buf_len ops 0#usize (by simp)
  apply WP.spec_mono h
  intro res hres
  rw [hres]
  constructor
  · intro hall op hop
    obtain ⟨j, hj, rfl⟩ := List.mem_iff_getElem.mp hop
    exact hall j (Nat.zero_le _) hj
  · intro hall j _ hj2
    exact hall _ (List.getElem_mem hj2)

@[step]
theorem apply_residual_patch_loop_spec
    (buf : Slice Std.U8) (ops : Slice codec.ResidualOp)
    (h_valid : ∀ op ∈ ops.val, op.offset.val < buf.val.length) :
    codec.apply_residual_patch_loop buf ops 0#usize ⦃ res =>
      res.1 = true ∧ res.2.val = applyOps buf.val ops.val ⦄ := by
  unfold codec.apply_residual_patch_loop
  apply loop.spec_decr_nat
    (measure := fun (_, i1) => ops.val.length - i1.val)
    (inv := fun (buf1, i1) =>
      i1.val ≤ ops.val.length ∧
      buf1.val.length = buf.val.length ∧
      buf1.val = applyOps buf.val (ops.val.take i1.val))
  · intro ⟨buf1, i1⟩ ⟨hi1, hlen, hval⟩
    unfold codec.apply_residual_patch_loop.body
    by_cases hlt : i1 < Slice.len ops
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < ops.val.length := by scalar_tac
      simp only [core.slice.Slice.get, core.slice.Slice.get_mut, core.num.Usize.saturating_add]
      step*
      · simp_all
      · have := h_valid (ops.val[i1.val]'hi1_lt) (List.getElem_mem hi1_lt)
        simp_all; omega
      · simp only [lift]
        step*
        have hs := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
        rw [hs]
        refine ⟨by scalar_tac, ?_, ?_, by scalar_tac⟩
        · simp_all [Slice.set_opt]
        · simp [Slice.set_opt, SingularProofs.Helpers.list_set_opt_some, hval]
          rw [applyOps_take_succ buf.val ops.val i1.val hi1_lt]
          simp_all
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have heq : i1.val = ops.val.length := by scalar_tac
      rw [heq, List.take_length] at hval
      exact ⟨trivial, hval⟩
  · exact ⟨by simp, rfl, by simp [applyOps]⟩

@[step]
theorem apply_residual_patch_spec
    (buf : Slice Std.U8) (ops : Slice codec.ResidualOp) :
    codec.apply_residual_patch buf ops ⦃ res =>
      (res.1 = true ↔ ∀ op ∈ ops.val, op.offset.val < buf.val.length) ∧
      (res.1 = false → res.2 = buf) ∧
      (res.1 = true → res.2.val = applyOps buf.val ops.val) ⦄ := by
  unfold codec.apply_residual_patch
  step*

theorem apply_residual_patch_no_panic
    (buf : Slice Std.U8) (ops : Slice codec.ResidualOp) :
    ∃ res, codec.apply_residual_patch buf ops = ok res := by
  have h := apply_residual_patch_spec buf ops
  cases hm : codec.apply_residual_patch buf ops with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

end SingularProofs.Codec
