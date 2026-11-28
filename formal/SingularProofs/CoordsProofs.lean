import Aeneas
import SingularSpec.AssetsAndSlices
import SingularCoreVerified.Types
import SingularCoreVerified.Funs

open Aeneas Aeneas.Std Aeneas.Std.WP Result

namespace SingularProofs.Coords

open singular_core_verified

@[simp]
def toSpecBBox (b : coords.BoundingBox) : singular.BoundingBox :=
  { x := b.x.val, y := b.y.val, width := b.width.val, height := b.height.val }

@[simp]
def toSpecCoord : coords.Coordinate → singular.Coordinate
  | .TextRange s e => .textRange s.val e.val
  | .PdfRegion page bbox => .pdfRegion page.val (toSpecBBox bbox)
  | .MediaTimestamp s e => .mediaTimestamp s.val e.val
  | .BinarySpan off len => .binarySpan off.val len.val

@[step]
theorem validate_coordinate_spec
    (coord : coords.Coordinate) (payload_len : Std.U64) :
    coords.validate_coordinate coord payload_len ⦃ res =>
      res = (toSpecCoord coord).isValidFor payload_len.val ⦄ := by
  cases coord with
  | TextRange s e =>
    unfold coords.validate_coordinate
    simp [toSpecCoord, singular.Coordinate.isValidFor]
  | PdfRegion page bbox =>
    unfold coords.validate_coordinate
    simp [toSpecCoord, singular.Coordinate.isValidFor]
    split_ifs with hw
    · simp; omega
    · simp; omega
  | MediaTimestamp s e =>
    unfold coords.validate_coordinate
    simp [toSpecCoord, singular.Coordinate.isValidFor]
  | BinarySpan off len =>
    unfold coords.validate_coordinate
    step*
    · simp only [toSpecCoord, singular.Coordinate.isValidFor]
      apply Bool.eq_iff_iff.mpr
      simp only [decide_eq_true_eq]
      constructor <;> scalar_tac
    · simp only [toSpecCoord, singular.Coordinate.isValidFor]
      scalar_tac

theorem validate_coordinate_no_panic
    (coord : coords.Coordinate) (payload_len : Std.U64) :
    ∃ res, coords.validate_coordinate coord payload_len = ok res := by
  have h := validate_coordinate_spec coord payload_len
  cases hm : coords.validate_coordinate coord payload_len with
  | ret r => exact ⟨r, rfl⟩
  | vis _ _ => simp [hm] at h
  | div => simp [hm] at h

end SingularProofs.Coords
