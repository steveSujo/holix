import SingularSpec.AssetsAndSlices
import SingularSpec.FoldedTokenProjections

namespace singular

structure LiteralSlot where
  offset : Nat
  bytes : List UInt8
  deriving DecidableEq, Repr, Inhabited

structure HardTokenEntry where
  token : Token
  escape : Option LiteralSlot
  deriving DecidableEq, Repr

structure HardTokenStream where
  entries : List HardTokenEntry
  deriving DecidableEq, Repr, Inhabited

structure ResidualDelta where
  bytes : List UInt8
  deriving DecidableEq, Repr, Inhabited

def ResidualDelta.isEmpty (delta : ResidualDelta) : Bool :=
  delta.bytes.isEmpty

structure Codec where
  encode : List UInt8 → HardTokenStream
  decode : HardTokenStream → List UInt8
  patchWithResidual : List UInt8 → ResidualDelta → List UInt8
  isStructuredBinary : List UInt8 → Prop
  isStoredResidualFor : List UInt8 → HardTokenStream → ResidualDelta → Prop
  structured_law : ∀ raw delta,
    isStructuredBinary raw → delta.isEmpty = true →
    patchWithResidual (decode (encode raw)) delta = raw
  residual_law : ∀ raw stream delta,
    isStoredResidualFor raw stream delta →
    patchWithResidual (decode stream) delta = raw

theorem structured_binary_exactness (c : Codec) (raw : List UInt8) (delta : ResidualDelta)
    (h_struct : c.isStructuredBinary raw) (h_empty : delta.isEmpty = true) :
    c.patchWithResidual (c.decode (c.encode raw)) delta = raw := by
  apply Codec.structured_law <;> assumption

theorem perceptual_exactness_with_residual (c : Codec) (raw : List UInt8)
    (stream : HardTokenStream) (delta : ResidualDelta)
    (h_stored : c.isStoredResidualFor raw stream delta) :
    c.patchWithResidual (c.decode stream) delta = raw := by
  apply Codec.residual_law <;> assumption

end singular
