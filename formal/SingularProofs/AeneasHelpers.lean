import Aeneas

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Helpers

theorem usize_saturating_add_one (i : Std.Usize) (hi : i.val < UScalar.max UScalarTy.Usize) :
    (UScalar.saturating_add i 1#usize).val = i.val + 1 := by
  have h1 : (1#usize).val = 1 := rfl
  simp only [UScalar.saturating_add, UScalar.val, BitVec.toNat_ofNat]
  rw [Nat.mod_eq_of_lt (by scalar_tac)]
  simp only [UScalar.bv_toNat, h1] at *
  omega

@[simp]
theorem list_set_opt_some {α : Type _} (l : List α) (i : Nat) (v : α) :
    l.set_opt i (some v) = l.set i v := by
  induction l generalizing i with
  | nil => rfl
  | cons hd tl ih =>
    cases i with
    | zero => rfl
    | succ i' => simp [List.set_opt, List.set, ih]

macro "step_aeneas" : tactic =>
  `(tactic| ((try simp only [lift, core.slice.Slice.get, core.slice.Slice.get_mut, Array.to_slice]); step*))

end SingularProofs.Helpers
