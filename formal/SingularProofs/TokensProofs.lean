import Aeneas
import SingularSpec.FoldedTokenProjections
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Tokens

open singular_core_verified

@[simp]
def sumU32List : List Std.U32 → Nat
  | [] => 0
  | x :: xs => x.val + sumU32List xs

@[simp]
def sumRange (xs : List Std.U32) (start stop : Nat) : Nat :=
  sumU32List ((xs.take stop).drop start)

private theorem sumRange_mono (xs : List Std.U32) (d1 d2 : Nat) (h : d1 ≤ d2) :
    sumRange xs 0 d1 ≤ sumRange xs 0 d2 := by
  simp only [sumRange, List.drop_zero]
  induction xs generalizing d1 d2 with
  | nil => simp
  | cons x xs ih =>
    cases d1 with
    | zero => simp
    | succ d1' =>
      cases d2 with
      | zero => omega
      | succ d2' =>
        simp [List.take_succ_cons]
        have := ih d1' d2' (by omega)
        omega

private theorem sumRange_empty (xs : List Std.U32) (n : Nat) :
    sumRange xs n n = 0 := by
  simp [sumRange]

private theorem sumRange_step (xs : List Std.U32) (i stop : Nat) (hi : i < stop) (hstop : stop ≤ xs.length) :
    sumRange xs i stop = (xs[i]'(by omega)).val + sumRange xs (i + 1) stop := by
  simp only [sumRange]
  have htake : (xs.take stop).length = stop := by simp [List.length_take]; omega
  have hdrop : (xs.take stop).drop i = (xs.take stop)[i]'(by omega) :: (xs.take stop).drop (i + 1) := by
    exact List.drop_eq_getElem_cons (by omega)
  rw [hdrop, sumU32List, List.getElem_take]

@[step]
theorem unfold_token_count_loop_spec
    (layer_lens : Slice Std.U32) (limit : Std.Usize) (total : Std.U32) (i : Std.Usize)
    (hi : i.val ≤ limit.val) (hlimit : limit.val ≤ layer_lens.val.length) :
    tokens.unfold_token_count_loop layer_lens limit total i ⦃ res =>
      match res with
      | none => total.val + sumRange layer_lens.val i.val limit.val > U32.max
      | some v => v.val = total.val + sumRange layer_lens.val i.val limit.val ⦄ := by
  unfold tokens.unfold_token_count_loop
  apply loop.spec_decr_nat
    (measure := fun (_, i1) => limit.val - i1.val)
    (inv := fun (total1, i1) =>
      i1.val ≤ limit.val ∧
      total1.val + sumRange layer_lens.val i1.val limit.val =
        total.val + sumRange layer_lens.val i.val limit.val)
  · intro ⟨total1, i1⟩ ⟨hi1, hsum⟩
    unfold tokens.unfold_token_count_loop.body
    by_cases hlt : i1 < limit
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < limit.val := by scalar_tac
      have hi1_len : i1.val < layer_lens.val.length := by omega
      have hstep := sumRange_step layer_lens.val i1.val limit.val hi1_lt hlimit
      simp only [core.slice.Slice.get, core.num.Usize.saturating_add]
      step*
      · simp_all
      · simp_all; omega
      · simp only [lift]
        step*
        have hmax : i1.val < UScalar.max UScalarTy.Usize := by scalar_tac
        have h1 : (1#usize).val = 1 := rfl
        have hs : (UScalar.saturating_add i1 1#usize).val = i1.val + 1 := by
          simp only [UScalar.saturating_add, UScalar.val, BitVec.toNat_ofNat]
          rw [Nat.mod_eq_of_lt (by scalar_tac)]
          simp only [UScalar.bv_toNat, h1] at *; omega
        rw [hs]
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        simp_all
        omega
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have heq : i1.val = limit.val := by scalar_tac
      rw [heq, sumRange_empty] at hsum
      omega
  · exact ⟨hi, rfl⟩

@[step]
theorem unfold_token_count_spec
    (layer_lens : Slice Std.U32) (depth : Std.Usize) :
    tokens.unfold_token_count layer_lens depth ⦃ res =>
      match res with
      | none => sumRange layer_lens.val 0 (min depth.val layer_lens.val.length) > U32.max
      | some v => v.val = sumRange layer_lens.val 0 (min depth.val layer_lens.val.length) ⦄ := by
  unfold tokens.unfold_token_count
  by_cases hlt : depth < Slice.len layer_lens
  · simp only [hlt, ↓reduceIte]
    have hmin : min depth.val layer_lens.val.length = depth.val := by scalar_tac
    simpa [hmin] using unfold_token_count_loop_spec layer_lens depth 0#u32 0#usize (by scalar_tac) (by scalar_tac)
  · simp only [hlt, ↓reduceIte]
    have hmin : min depth.val layer_lens.val.length = layer_lens.val.length := by scalar_tac
    simpa [hmin] using unfold_token_count_loop_spec layer_lens (Slice.len layer_lens) 0#u32 0#usize (by scalar_tac) (by scalar_tac)

theorem unfold_token_count_no_panic
    (layer_lens : Slice Std.U32) (depth : Std.Usize) :
    ∃ res, tokens.unfold_token_count layer_lens depth = ok res := by
  have h := unfold_token_count_spec layer_lens depth
  cases hm : tokens.unfold_token_count layer_lens depth with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

theorem unfold_token_count_mono
    (layer_lens : Slice Std.U32) (d1 d2 : Std.Usize) (hd : d1.val ≤ d2.val)
    (v1 v2 : Std.U32)
    (h1 : tokens.unfold_token_count layer_lens d1 = ok (some v1))
    (h2 : tokens.unfold_token_count layer_lens d2 = ok (some v2)) :
    v1.val ≤ v2.val := by
  have s1 := unfold_token_count_spec layer_lens d1
  have s2 := unfold_token_count_spec layer_lens d2
  simp [h1] at s1
  simp [h2] at s2
  rw [s1, s2]
  exact sumRange_mono layer_lens.val _ _ (by omega)

@[step]
theorem projection_is_only_opaque_loop_spec
    (kinds : Slice tokens.TokenKind) (i : Std.Usize)
    (hi : i.val ≤ kinds.val.length) :
    tokens.projection_is_only_opaque_loop kinds i ⦃ res =>
      res = true ↔ ∀ j (_hj : i.val ≤ j) (hj2 : j < kinds.val.length),
        kinds.val[j]'hj2 = tokens.TokenKind.OpaqueTransport ⦄ := by
  unfold tokens.projection_is_only_opaque_loop
  apply loop.spec_decr_nat
    (measure := fun i1 => kinds.val.length - i1.val)
    (inv := fun i1 =>
      i.val ≤ i1.val ∧ i1.val ≤ kinds.val.length ∧
      (∀ j, i.val ≤ j → j < i1.val →
        kinds.val[j]? = some tokens.TokenKind.OpaqueTransport))
  · intro i1 ⟨hge_i, hi1, hprev⟩
    unfold tokens.projection_is_only_opaque_loop.body
    by_cases hlt : i1 < Slice.len kinds
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < kinds.val.length := by scalar_tac
      simp only [core.slice.Slice.get, core.num.Usize.saturating_add]
      step*
      · simp_all
      · simp only [Bool.false_eq_true, false_iff, not_forall]
        refine ⟨i1.val, by omega, hi1_lt, ?_⟩
        simp_all
      · simp only [lift]
        step*
        have hmax : i1.val < UScalar.max UScalarTy.Usize := by scalar_tac
        have h1 : (1#usize).val = 1 := rfl
        have hs : (UScalar.saturating_add i1 1#usize).val = i1.val + 1 := by
          simp only [UScalar.saturating_add, UScalar.val, BitVec.toNat_ofNat]
          rw [Nat.mod_eq_of_lt (by scalar_tac)]
          simp only [UScalar.bv_toNat, h1] at *; omega
        rw [hs]
        refine ⟨by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
        intro j hj1 hj2
        by_cases heq : j = i1.val
        · subst heq; simp_all
        · exact hprev j hj1 (by omega)
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have heq : i1.val = kinds.val.length := by scalar_tac
      constructor
      · intro _ j hj1 hj2
        have hp := hprev j hj1 (by omega)
        simp [hj2] at hp
        exact hp
      · intro _; exact True.intro
  · exact ⟨by omega, hi, fun _ _ _ => by omega⟩

@[step]
theorem projection_is_only_opaque_spec
    (kinds : Slice tokens.TokenKind) :
    tokens.projection_is_only_opaque kinds ⦃ res =>
      res = true ↔ ∀ t ∈ kinds.val, t = tokens.TokenKind.OpaqueTransport ⦄ := by
  unfold tokens.projection_is_only_opaque
  have h := projection_is_only_opaque_loop_spec kinds 0#usize (by simp)
  apply WP.spec_mono h
  intro res hres
  rw [hres]
  constructor
  · intro hall t ht
    obtain ⟨j, hj, rfl⟩ := List.mem_iff_getElem.mp ht
    exact hall j (Nat.zero_le _) hj
  · intro hall j _ hj2
    exact hall _ (List.getElem_mem hj2)

theorem projection_is_only_opaque_no_panic
    (kinds : Slice tokens.TokenKind) :
    ∃ res, tokens.projection_is_only_opaque kinds = ok res := by
  have h := projection_is_only_opaque_spec kinds
  cases hm : tokens.projection_is_only_opaque kinds with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

end SingularProofs.Tokens
