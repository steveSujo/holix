import Aeneas
import SingularProofs.AeneasHelpers
import SingularProofs.CoordsProofs
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Pdf

open singular_core_verified

/-! ## 1. `pdf_bounds` -/

@[step]
theorem has_pdf_header_loop_spec
    (header : Slice Std.U8) (magic : Array Std.U8 5#usize) (i : Std.Usize)
    (hheader : 5 ≤ header.val.length) (hi : i.val ≤ 5) :
    pdf.pdf_bounds.has_pdf_header_loop header magic i ⦃ _ => True ⦄ := by
  unfold pdf.pdf_bounds.has_pdf_header_loop
  apply loop.spec_decr_nat
    (measure := fun i1 => 5 - i1.val)
    (inv := fun i1 => i1.val ≤ 5)
  · intro i1 hi1
    unfold pdf.pdf_bounds.has_pdf_header_loop.body
    by_cases hlt : i1 < 5#usize
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < 5 := by scalar_tac
      have hi1_hdr : i1.val < header.val.length := by omega
      simp only [Array.to_slice, core.slice.Slice.get, core.num.Usize.saturating_add, lift]
      step*
      have hs := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
      rw [hs]
      exact ⟨by scalar_tac, by scalar_tac⟩
    · simp [hlt, WP.spec_ok]
  · exact hi

@[step]
theorem has_pdf_header_spec (header : Slice Std.U8) :
    pdf.pdf_bounds.has_pdf_header header ⦃ _ => True ⦄ := by
  unfold pdf.pdf_bounds.has_pdf_header
  by_cases hlt : Slice.len header < 5#usize
  · simp [hlt, WP.spec_ok]
  · simp only [hlt, ↓reduceIte]
    have hlen : 5 ≤ header.val.length := by scalar_tac
    exact has_pdf_header_loop_spec header _ 0#usize hlen (by simp)

theorem has_pdf_header_no_panic (header : Slice Std.U8) :
    ∃ res, pdf.pdf_bounds.has_pdf_header header = ok res := by
  have h := has_pdf_header_spec header
  cases hm : pdf.pdf_bounds.has_pdf_header header with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

@[step]
theorem validate_pdf_span_spec (offset len file_len : Std.U64) :
    pdf.pdf_bounds.validate_pdf_span offset len file_len ⦃ res =>
      res = decide (offset.val + len.val ≤ file_len.val) ⦄ := by
  unfold pdf.pdf_bounds.validate_pdf_span
  have h := SingularProofs.Coords.validate_coordinate_spec
    (coords.Coordinate.BinarySpan offset len) file_len
  simpa [SingularProofs.Coords.toSpecCoord, singular.Coordinate.isValidFor] using h

theorem validate_pdf_span_no_panic (offset len file_len : Std.U64) :
    ∃ res, pdf.pdf_bounds.validate_pdf_span offset len file_len = ok res := by
  have h := validate_pdf_span_spec offset len file_len
  cases hm : pdf.pdf_bounds.validate_pdf_span offset len file_len with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

@[step]
theorem check_pdf_access_spec (has_encrypt_dict : Bool) :
    pdf.pdf_bounds.check_pdf_access has_encrypt_dict ⦃ res =>
      (has_encrypt_dict = true → res = pdf.pdf_bounds.PdfAccessVerdict.EncryptedRejected) ∧
      (has_encrypt_dict = false → res = pdf.pdf_bounds.PdfAccessVerdict.Allowed) ⦄ := by
  unfold pdf.pdf_bounds.check_pdf_access
  cases has_encrypt_dict <;> simp

theorem check_pdf_access_no_panic (has_encrypt_dict : Bool) :
    ∃ res, pdf.pdf_bounds.check_pdf_access has_encrypt_dict = ok res := by
  exact ⟨if has_encrypt_dict then .EncryptedRejected else .Allowed,
    by unfold pdf.pdf_bounds.check_pdf_access; cases has_encrypt_dict <;> rfl⟩

/-! ## 2. `tile_geom` -/

private theorem u64_checked_mul_some (a b c : Std.U64)
    (h : core.num.checked_mul_UScalar a b = some c) : c.val = a.val * b.val := by
  simp only [core.num.checked_mul_UScalar, UScalar.mul, Option.ofResult, UScalar.tryMk,
    Result.ofOption, UScalar.tryMkOpt] at h
  split_ifs at h with hb
  · cases h; rfl
  · cases h

private theorem u64_checked_div_some (a b c : Std.U64)
    (h : core.num.checked_div_UScalar a b = some c) : c.val = a.val / b.val := by
  simp only [core.num.checked_div_UScalar, UScalar.div, Option.ofResult] at h
  split_ifs at h with hb
  · cases h
  · cases h; simp [UScalar.val, BitVec.toNat_udiv]

private theorem u64_checked_add_some (a b c : Std.U64)
    (h : core.num.checked_add_UScalar a b = some c) : c.val = a.val + b.val := by
  simp only [core.num.checked_add_UScalar, HAdd.hAdd, Add.add, UScalar.add, Option.ofResult,
    UScalar.tryMk, Result.ofOption, UScalar.tryMkOpt] at h
  split_ifs at h with hb
  · cases h; rfl
  · cases h

@[step]
theorem checked_rgb_len_spec (width height : Std.U32) :
    pdf.tile_geom.checked_rgb_len width height ⦃ res =>
      match res with
      | none => True
      | some n => n.val = 3 * width.val * height.val ⦄ := by
  unfold pdf.tile_geom.checked_rgb_len
  simp only [core.convert.num.FromU64U32.from, lift]
  step*
  cases hmul : U64.checked_mul v 3#u64 with
  | none => simp
  | some n =>
    rename_i h_mul
    have hv : v.val = width.val * height.val := by
      have h1 := u64_checked_mul_some _ _ v h_mul
      simpa [UScalar.val, BitVec.toNat_setWidth] using h1
    have hn : n.val = v.val * 3 := by
      have h2 := u64_checked_mul_some v 3#u64 n hmul
      simpa [UScalar.val, BitVec.toNat_ofNat] using h2
    simp only
    rw [hn, hv]; ac_rfl

theorem checked_rgb_len_no_panic (width height : Std.U32) :
    ∃ res, pdf.tile_geom.checked_rgb_len width height = ok res := by
  have h := checked_rgb_len_spec width height
  cases hm : pdf.tile_geom.checked_rgb_len width height with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

@[step]
theorem compute_tile_grid_loop_spec
    (w h tile_size : Std.U32) (out : Slice pdf.tile_geom.TileRect)
    (step_sz x y : Std.U32) (count : Std.Usize)
    (htile : 0 < tile_size.val)
    (hw : 0 < w.val) (hh : 0 < h.val)
    (hx : x.val < w.val)
    (hcount : count.val ≤ out.val.length)
    (hprev : ∀ j, j < count.val →
      ∃ (hj : j < out.val.length),
        (out.val[j]'hj).width.val > 0 ∧
        (out.val[j]'hj).height.val > 0 ∧
        (out.val[j]'hj).x.val + (out.val[j]'hj).width.val ≤ w.val ∧
        (out.val[j]'hj).y.val + (out.val[j]'hj).height.val ≤ h.val) :
    pdf.tile_geom.compute_tile_grid_loop w h tile_size out step_sz x y count ⦃ res =>
      match res.1 with
      | none => True
      | some n =>
        n.val ≤ res.2.val.length ∧
        ∀ j, j < n.val →
          ∃ (hj : j < res.2.val.length),
            (res.2.val[j]'hj).width.val > 0 ∧
            (res.2.val[j]'hj).height.val > 0 ∧
            (res.2.val[j]'hj).x.val + (res.2.val[j]'hj).width.val ≤ w.val ∧
            (res.2.val[j]'hj).y.val + (res.2.val[j]'hj).height.val ≤ h.val ⦄ := by
  unfold pdf.tile_geom.compute_tile_grid_loop
  apply loop.spec_decr_nat
    (measure := fun (out1, _, _, count1) => out1.val.length - count1.val)
    (inv := fun (out1, x1, y1, count1) =>
      out1.val.length = out.val.length ∧
      count1.val ≤ out1.val.length ∧
      x1.val < w.val ∧
      ∀ j, j < count1.val →
        ∃ (hj : j < out1.val.length),
          (out1.val[j]'hj).width.val > 0 ∧
          (out1.val[j]'hj).height.val > 0 ∧
          (out1.val[j]'hj).x.val + (out1.val[j]'hj).width.val ≤ w.val ∧
          (out1.val[j]'hj).y.val + (out1.val[j]'hj).height.val ≤ h.val)
  · intro ⟨out1, x1, y1, count1⟩ ⟨hlen1, hcount1, hx1, hprev1⟩
    unfold pdf.tile_geom.compute_tile_grid_loop.body
    by_cases hy : y1 < h
    · simp only [hy, ↓reduceIte]
      have hy1_lt : y1.val < h.val := by scalar_tac
      by_cases hcap : count1 >= Slice.len out1
      · simp only [hcap, ↓reduceIte, WP.spec_ok]
      · simp only [hcap, ↓reduceIte]
        have hcount1_lt : count1.val < out1.val.length := by scalar_tac
        simp only [core.slice.Slice.get_mut, core.num.Usize.saturating_add, core.num.U32.saturating_sub, lift]
        step*
        all_goals try (split_ifs <;> step*)
        all_goals try (split_ifs <;> step*)
        all_goals
          cases hx_add : x1.checked_add step_sz <;> step* <;>
          (try split_ifs) <;> step* <;>
          (try (cases hy_add : y1.checked_add step_sz <;> step*))
        all_goals
          try (
            simp only [WP.spec_ok]
            refine ⟨by simp [Slice.set_opt]; scalar_tac, ?_⟩
            intro j hj
            have hj_len : j < out2.val.length := by simp [Slice.set_opt]; scalar_tac
            refine ⟨hj_len, ?_⟩
            by_cases heq : j = count1.val
            · subst heq
              simp [Slice.set_opt]
              scalar_tac
            · have hj_prev : j < count1.val := by scalar_tac
              have : out2.val[j]'hj_len = out1.val[j]'(by omega) := by
                simp [Slice.set_opt, List.getElem_set_ne (by omega : count1.val ≠ j)]
              simp only [this]
              exact (hprev1 j hj_prev).2)
        all_goals
          try (
            have hs := SingularProofs.Helpers.usize_saturating_add_one count1 (by scalar_tac)
            rw [hs]
            refine ⟨by simp [Slice.set_opt], by simp [Slice.set_opt]; scalar_tac, ?_, ?_, by simp [Slice.set_opt]; scalar_tac⟩
            · first | scalar_tac | exact hw
            · intro j hj
              have hj_len : j < out2.val.length := by simp [Slice.set_opt]; scalar_tac
              refine ⟨hj_len, ?_⟩
              by_cases heq : j = count1.val
              · subst heq
                simp [Slice.set_opt]
                scalar_tac
              · have hj_prev : j < count1.val := by scalar_tac
                have : out2.val[j]'hj_len = out1.val[j]'(by omega) := by
                  simp [Slice.set_opt, List.getElem_set_ne (by omega : count1.val ≠ j)]
                simp only [this]
                exact (hprev1 j hj_prev).2)
    · simp only [hy, ↓reduceIte, WP.spec_ok]
      exact ⟨hcount1, hprev1⟩
  · exact ⟨rfl, hcount, hx, hprev⟩

@[step]
theorem compute_tile_grid_spec
    (page : pdf.tile_geom.PageDims) (tile_size overlap : Std.U32)
    (out : Slice pdf.tile_geom.TileRect) :
    pdf.tile_geom.compute_tile_grid page tile_size overlap out ⦃ res =>
      match res.1 with
      | none => True
      | some n =>
        n.val ≤ res.2.val.length ∧
        ∀ j, j < n.val →
          ∃ (hj : j < res.2.val.length),
            (res.2.val[j]'hj).width.val > 0 ∧
            (res.2.val[j]'hj).height.val > 0 ∧
            (res.2.val[j]'hj).x.val + (res.2.val[j]'hj).width.val ≤ page.width.val ∧
            (res.2.val[j]'hj).y.val + (res.2.val[j]'hj).height.val ≤ page.height.val ⦄ := by
  unfold pdf.tile_geom.compute_tile_grid
  split_ifs with hts hov hpw hph
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · step*

theorem compute_tile_grid_no_panic
    (page : pdf.tile_geom.PageDims) (tile_size overlap : Std.U32)
    (out : Slice pdf.tile_geom.TileRect) :
    ∃ res, pdf.tile_geom.compute_tile_grid page tile_size overlap out = ok res := by
  have h := compute_tile_grid_spec page tile_size overlap out
  cases hm : pdf.tile_geom.compute_tile_grid page tile_size overlap out with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

@[step]
theorem scale_coord_spec (origin span : Std.U32) (norm : Std.U16) :
    pdf.tile_geom.scale_coord origin span norm ⦃ res =>
      match res with
      | none => True
      | some v => v.val = origin.val + (span.val * norm.val) / 1000 ⦄ := by
  unfold pdf.tile_geom.scale_coord
  simp only [core.convert.num.FromU64U32.from, core.convert.num.FromU64U16.from, lift]
  step*
  all_goals try (simp; done)
  · rename_i h_mul h_div h_add h_max
    simp only [UScalar.cast, UScalar.val, BitVec.toNat_setWidth]
    have hmax : core.num.U32.MAX.val = 4294967295 := by unfold core.num.U32.MAX; rfl
    unfold core.num.U32.MAX at h_max
    have hle : v2.bv.toNat < 2 ^ 32 := by scalar_tac
    change (v2.bv.toNat % 2 ^ 32) = _
    rw [Nat.mod_eq_of_lt hle]
    have hv : v.val = span.val * norm.val := by
      have h1 := u64_checked_mul_some _ _ v h_mul
      simpa [UScalar.val, BitVec.toNat_setWidth] using h1
    have hv1 : v1.val = v.val / 1000 := by
      have h2 := u64_checked_div_some v 1000#u64 v1 h_div
      simpa [UScalar.val, BitVec.toNat_ofNat] using h2
    have hv2 : v2.val = origin.val + v1.val := by
      have h3 := u64_checked_add_some _ v1 v2 h_add
      simpa [UScalar.val, BitVec.toNat_setWidth] using h3
    change v2.val = origin.val + (span.val * norm.val) / 1000
    omega

@[step]
theorem map_tile_bbox_spec
    (tile : pdf.tile_geom.TileRect) (raw : pdf.tile_geom.MirageBBox)
    (page : pdf.tile_geom.PageDims) :
    pdf.tile_geom.map_tile_bbox tile raw page ⦃ res =>
      ((raw.x1.val ≥ raw.x2.val ∨ raw.y1.val ≥ raw.y2.val ∨
        raw.x2.val > 1000 ∨ raw.y2.val > 1000) → res = none) ∧
      (∀ bbox, res = some bbox →
        bbox.width.val > 0 ∧ bbox.height.val > 0 ∧
        bbox.x.val + bbox.width.val ≤ page.width.val ∧
        bbox.y.val + bbox.height.val ≤ page.height.val) ⦄ := by
  unfold pdf.tile_geom.map_tile_bbox
  split_ifs
  · step*; refine ⟨fun _ => rfl, fun _ h => by cases h⟩
  · step*; refine ⟨fun _ => rfl, fun _ h => by cases h⟩
  · step*; refine ⟨fun _ => rfl, fun _ h => by cases h⟩
  · step*; refine ⟨fun _ => rfl, fun _ h => by cases h⟩
  · step*
    all_goals
      try (simp only [WP.spec_ok]; refine ⟨fun _ => rfl, fun _ h => by cases h⟩; done)
    all_goals
      try (dsimp only; split_ifs <;> simp only [WP.spec_ok] <;> try (refine ⟨fun _ => rfl, fun _ h => by cases h⟩; done))
    refine ⟨fun h => by omega, fun bbox h => ?_⟩
    cases h
    refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, by scalar_tac⟩

theorem map_tile_bbox_no_panic
    (tile : pdf.tile_geom.TileRect) (raw : pdf.tile_geom.MirageBBox)
    (page : pdf.tile_geom.PageDims) :
    ∃ res, pdf.tile_geom.map_tile_bbox tile raw page = ok res := by
  have h := map_tile_bbox_spec tile raw page
  cases hm : pdf.tile_geom.map_tile_bbox tile raw page with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

/-! ## 3. `needle_budget` -/

@[step]
theorem pack_needle_window_loop_spec
    (line_tokens : Slice Std.U32) (start_idx : Std.Usize)
    (used : Std.U32) (count i : Std.Usize)
    (hi : i.val ≤ line_tokens.val.length)
    (hused : used.val ≤ 1024) :
    pdf.needle_budget.pack_needle_window_loop line_tokens start_idx used count i ⦃ res =>
      match res with
      | none => True
      | some w => w.used_tokens.val ≤ 1024 ⦄ := by
  unfold pdf.needle_budget.pack_needle_window_loop
  apply loop.spec_decr_nat
    (measure := fun (_, _, i1) => line_tokens.val.length - i1.val)
    (inv := fun (used1, _, i1) => i1.val ≤ line_tokens.val.length ∧ used1.val ≤ 1024)
  · intro ⟨used1, count1, i1⟩ ⟨hi1, hused1⟩
    unfold pdf.needle_budget.pack_needle_window_loop.body
    by_cases hlt : i1 < Slice.len line_tokens
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < line_tokens.val.length := by scalar_tac
      simp only [core.slice.Slice.get, core.num.Usize.saturating_add, lift]
      step*
      · by_cases hgt : next > pdf.needle_budget.NEEDLE_MAX_WINDOW
        · simp_all
        · have hs := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
          rw [hs]
          have h1024 : pdf.needle_budget.NEEDLE_MAX_WINDOW.val = 1024 := by
            unfold pdf.needle_budget.NEEDLE_MAX_WINDOW; rfl
          refine ⟨by scalar_tac, ?_, by scalar_tac⟩
          scalar_tac
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      exact hused1
  · exact ⟨hi, hused⟩

@[step]
theorem pack_needle_window_spec
    (line_tokens : Slice Std.U32) (start_idx : Std.Usize)
    (schema_overhead system_tokens : Std.U32) :
    pdf.needle_budget.pack_needle_window line_tokens start_idx schema_overhead system_tokens ⦃ res =>
      match res with
      | none => True
      | some w => w.used_tokens.val ≤ 1024 ⦄ := by
  unfold pdf.needle_budget.pack_needle_window
  have h1024 : pdf.needle_budget.NEEDLE_MAX_WINDOW = 1024#u32 := by
    unfold pdf.needle_budget.NEEDLE_MAX_WINDOW; rfl
  simp only [h1024]
  step*

theorem pack_needle_window_no_panic
    (line_tokens : Slice Std.U32) (start_idx : Std.Usize)
    (schema_overhead system_tokens : Std.U32) :
    ∃ res, pdf.needle_budget.pack_needle_window line_tokens start_idx schema_overhead system_tokens = ok res := by
  have h := pack_needle_window_spec line_tokens start_idx schema_overhead system_tokens
  cases hm : pdf.needle_budget.pack_needle_window line_tokens start_idx schema_overhead system_tokens with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

/-! ## 4. `oracle_gate` -/

@[step]
theorem admit_extraction_spec
    (cfg : pdf.oracle_gate.OracleGateConfig)
    (sig : pdf.oracle_gate.OracleSignals) :
    pdf.oracle_gate.admit_extraction cfg sig ⦃ res =>
      (sig.ocr_bps.val > 10000 ∨
       sig.ocr_bps.val < cfg.min_ocr_bps.val ∨
       sig.has_ungrounded_fields = true ∨
       sig.has_non_latin_fallback = true) →
      res = tokens.TokenKind.OpaqueTransport ⦄ := by
  unfold pdf.oracle_gate.admit_extraction
  have hbps : pdf.oracle_gate.BPS_MAX.val = 10000 := by simp [pdf.oracle_gate.BPS_MAX]
  split_ifs with h1 h2 h3 h4
  · step*
  · step*
  · step*
  · step*
  · cases sig.needle_bps <;> dsimp only <;> (try split_ifs) <;> step*
  · cases sig.needle_bps <;> dsimp only <;> (try split_ifs) <;> step*

theorem admit_extraction_no_panic
    (cfg : pdf.oracle_gate.OracleGateConfig)
    (sig : pdf.oracle_gate.OracleSignals) :
    ∃ res, pdf.oracle_gate.admit_extraction cfg sig = ok res := by
  have h := admit_extraction_spec cfg sig
  cases hm : pdf.oracle_gate.admit_extraction cfg sig with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

theorem admit_extraction_none_disallowed
    (cfg : pdf.oracle_gate.OracleGateConfig)
    (sig : pdf.oracle_gate.OracleSignals)
    (h_none : sig.needle_bps = none)
    (h_dis : cfg.allow_none_needle_conf = false) :
    pdf.oracle_gate.admit_extraction cfg sig = ok tokens.TokenKind.OpaqueTransport := by
  unfold pdf.oracle_gate.admit_extraction
  simp only [h_none, h_dis, Bool.false_eq_true, ↓reduceIte]
  split_ifs <;> rfl

end SingularProofs.Pdf
