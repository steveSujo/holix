import Aeneas
import SingularSpec.ContextLeanRetrieval
import SingularProofs.AeneasHelpers
import SingularProofs.CoordsProofs
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Retrieval

open singular_core_verified

@[step]
theorem matches_filter_spec
    (filter : retrieval.MetadataFilterCore) (cand : retrieval.CandidateCore) :
    retrieval.matches_filter filter cand ⦃ res =>
      res = true ↔
        (match filter.required_asset_id with
          | none => True
          | some req_id => cand.asset_id = req_id) ∧
        (match filter.required_modality with
          | none => True
          | some req_mod => cand.modality = req_mod) ∧
        (match filter.required_extractor with
          | none => True
          | some req_ext => cand.extractor_id = req_ext) ⦄ := by
  unfold retrieval.matches_filter
  cases filter.required_asset_id <;>
  cases filter.required_modality <;>
  cases filter.required_extractor <;>
  simp_all [coords.Modality.Insts.CoreCmpPartialEqModality.eq]
  all_goals
    (try (cases cand.modality <;> cases ‹coords.Modality› <;> simp_all [coords.Modality.read_discriminant]))
  all_goals
    split_ifs <;> simp_all

theorem matches_filter_no_panic
    (filter : retrieval.MetadataFilterCore) (cand : retrieval.CandidateCore) :
    ∃ res, retrieval.matches_filter filter cand = ok res := by
  have h := matches_filter_spec filter cand
  cases hm : retrieval.matches_filter filter cand with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

@[step]
theorem allow_raw_hydration_spec (discovery_mode : Bool) :
    retrieval.allow_raw_hydration discovery_mode ⦃ res =>
      res = !discovery_mode ⦄ := by
  unfold retrieval.allow_raw_hydration
  cases discovery_mode <;> simp

theorem allow_raw_hydration_discovery_false :
    retrieval.allow_raw_hydration true = ok false := by
  unfold retrieval.allow_raw_hydration
  simp

theorem allow_raw_hydration_no_panic (discovery_mode : Bool) :
    ∃ res, retrieval.allow_raw_hydration discovery_mode = ok res := by
  exact ⟨!discovery_mode, by unfold retrieval.allow_raw_hydration; cases discovery_mode <;> rfl⟩

@[step]
theorem pack_within_budget_loop_spec
    (candidates : Slice retrieval.CandidateCore)
    (query : retrieval.RetrievalQueryCore)
    (out_indices : Slice Std.Usize)
    (total_tokens : Std.U32) (selected_count i : Std.Usize)
    (hi : i.val ≤ candidates.val.length)
    (hsel : selected_count.val ≤ out_indices.val.length)
    (hbud : total_tokens.val ≤ query.max_token_budget.val)
    (hprev : ∀ j, j < selected_count.val →
      ∃ (hj : j < out_indices.val.length)
        (hidx : (out_indices.val[j]'hj).val < candidates.val.length),
        retrieval.matches_filter query.filter (candidates.val[(out_indices.val[j]'hj).val]'hidx) = ok true ∧
        coords.validate_coordinate (candidates.val[(out_indices.val[j]'hj).val]'hidx).coord
          (candidates.val[(out_indices.val[j]'hj).val]'hidx).payload_len = ok true) :
    retrieval.pack_within_budget_loop candidates query out_indices total_tokens selected_count i ⦃ res =>
      match res.1 with
      | none => True
      | some summary =>
        summary.selected_count.val ≤ res.2.val.length ∧
        summary.total_tokens.val ≤ query.max_token_budget.val ∧
        ∀ j, j < summary.selected_count.val →
          ∃ (hj : j < res.2.val.length)
            (hidx : (res.2.val[j]'hj).val < candidates.val.length),
            retrieval.matches_filter query.filter (candidates.val[(res.2.val[j]'hj).val]'hidx) = ok true ∧
            coords.validate_coordinate (candidates.val[(res.2.val[j]'hj).val]'hidx).coord
              (candidates.val[(res.2.val[j]'hj).val]'hidx).payload_len = ok true ⦄ := by
  unfold retrieval.pack_within_budget_loop
  apply loop.spec_decr_nat
    (measure := fun (_, _, _, i1) => candidates.val.length - i1.val)
    (inv := fun (out1, tot1, sel1, i1) =>
      i1.val ≤ candidates.val.length ∧
      sel1.val ≤ out1.val.length ∧
      tot1.val ≤ query.max_token_budget.val ∧
      ∀ j, j < sel1.val →
        ∃ (hj : j < out1.val.length)
          (hidx : (out1.val[j]'hj).val < candidates.val.length),
          retrieval.matches_filter query.filter (candidates.val[(out1.val[j]'hj).val]'hidx) = ok true ∧
          coords.validate_coordinate (candidates.val[(out1.val[j]'hj).val]'hidx).coord
            (candidates.val[(out1.val[j]'hj).val]'hidx).payload_len = ok true)
  · intro ⟨out1, tot1, sel1, i1⟩ ⟨hi1, hsel1, htot1, hprev1⟩
    unfold retrieval.pack_within_budget_loop.body
    by_cases hlt : i1 < Slice.len candidates
    · simp only [hlt, ↓reduceIte]
      have hi1_lt : i1.val < candidates.val.length := by scalar_tac
      by_cases hfull : sel1 >= Slice.len out1
      · simp only [hfull, ↓reduceIte, WP.spec_ok]
        exact ⟨hsel1, htot1, hprev1⟩
      · simp only [hfull, ↓reduceIte]
        have hsel1_lt : sel1.val < out1.val.length := by scalar_tac
        step_aeneas
        by_cases hb : b = true
        · simp [hb]
          step*
          all_goals try (simp_all; done)
          · simp only [core.num.Usize.saturating_add]
            have hs := SingularProofs.Helpers.usize_saturating_add_one sel1 (by scalar_tac)
            have hi_s := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
            rw [hs, hi_s]
            refine ⟨by scalar_tac, ?_, by scalar_tac, ?_, by scalar_tac⟩
            · simp_all [Slice.set_opt]
            · intro j hj
              have hj_len : j < (out1.set_opt sel1 (some i1)).val.length := by simp [Slice.set_opt]; scalar_tac
              refine ⟨hj_len, ?_⟩
              by_cases heq : j = sel1.val
              · subst heq
                have : (out1.set_opt sel1 (some i1)).val[sel1.val]'hj_len = i1 := by simp [Slice.set_opt]
                simp only [this]
                refine ⟨hi1_lt, ?_, ?_⟩
                · have hm := matches_filter_spec query.filter (candidates.val[i1.val]'hi1_lt)
                  simp_all
                  cases hret : retrieval.matches_filter query.filter cand with
                  | ret r => simp only [hret, WP.spec_ok] at hm; simp [hm]
                  | vis _ _ => simp [hret] at hm
                  | div => simp [hret] at hm
                · have hv' := SingularProofs.Coords.validate_coordinate_spec
                    (candidates.val[i1.val]'hi1_lt).coord
                    (candidates.val[i1.val]'hi1_lt).payload_len
                  simp_all
                  cases hret : coords.validate_coordinate cand.coord cand.payload_len with
                  | ret r => simp only [hret, WP.spec_ok] at hv'; simp [hv']
                  | vis _ _ => simp [hret] at hv'
                  | div => simp [hret] at hv'
              · have hj_prev : j < sel1.val := by scalar_tac
                have : (out1.set_opt sel1 (some i1)).val[j]'hj_len = out1.val[j]'(by omega) := by
                  simp [Slice.set_opt, List.getElem_set_ne (by omega : sel1.val ≠ j)]
                simp only [this]
                exact (hprev1 j hj_prev).2
          all_goals
            simp only [core.num.Usize.saturating_add]
            have hi_s := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
            rw [hi_s]
            refine ⟨by scalar_tac, hsel1, htot1, hprev1, by scalar_tac⟩
        · simp [hb]
          simp only [core.num.Usize.saturating_add]
          have hi_s := SingularProofs.Helpers.usize_saturating_add_one i1 (by scalar_tac)
          rw [hi_s]
          refine ⟨by scalar_tac, hsel1, htot1, hprev1, by scalar_tac⟩
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      exact ⟨hsel1, htot1, hprev1⟩
  · exact ⟨hi, hsel, hbud, hprev⟩

@[step]
theorem pack_within_budget_spec
    (candidates : Slice retrieval.CandidateCore)
    (query : retrieval.RetrievalQueryCore)
    (out_indices : Slice Std.Usize) :
    retrieval.pack_within_budget candidates query out_indices ⦃ res =>
      match res.1 with
      | none => True
      | some summary =>
        summary.selected_count.val ≤ res.2.val.length ∧
        summary.total_tokens.val ≤ query.max_token_budget.val ∧
        ∀ j, j < summary.selected_count.val →
          ∃ (hj : j < res.2.val.length)
            (hidx : (res.2.val[j]'hj).val < candidates.val.length),
            retrieval.matches_filter query.filter (candidates.val[(res.2.val[j]'hj).val]'hidx) = ok true ∧
            coords.validate_coordinate (candidates.val[(res.2.val[j]'hj).val]'hidx).coord
              (candidates.val[(res.2.val[j]'hj).val]'hidx).payload_len = ok true ⦄ := by
  unfold retrieval.pack_within_budget
  exact pack_within_budget_loop_spec candidates query out_indices 0#u32 0#usize 0#usize
    (by simp) (by simp) (by simp) (fun _ hj => by simp at hj)

theorem pack_within_budget_no_panic
    (candidates : Slice retrieval.CandidateCore)
    (query : retrieval.RetrievalQueryCore)
    (out_indices : Slice Std.Usize) :
    ∃ res, retrieval.pack_within_budget candidates query out_indices = ok res := by
  have h := pack_within_budget_spec candidates query out_indices
  cases hm : retrieval.pack_within_budget candidates query out_indices with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

end SingularProofs.Retrieval
