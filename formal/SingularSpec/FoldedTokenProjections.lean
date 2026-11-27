import SingularSpec.AssetsAndSlices

namespace singular

inductive Token where
  | semantic (id : Nat) (label : String)
  | opaqueTransport (id : Nat) (payload : List UInt8)
  deriving DecidableEq, Repr

def Token.isSemantic : Token → Bool
  | .semantic _ _ => true
  | .opaqueTransport _ _ => false

def Token.isOpaque : Token → Bool
  | .semantic _ _ => false
  | .opaqueTransport _ _ => true

structure FoldedTokenStack where
  layers : List (List Token)
  deriving DecidableEq, Repr

def FoldedTokenStack.unfold (stack : FoldedTokenStack) (depth : Nat) : List Token :=
  (stack.layers.take depth).flatten

structure Projection where
  slice : Slice
  stack : FoldedTokenStack
  tokenCount : Nat
  deriving DecidableEq, Repr

def Projection.isOnlyOpaque (proj : Projection) : Prop :=
  ∀ layer ∈ proj.stack.layers, ∀ t ∈ layer, t.isOpaque = true

@[simp] def Projection.isConsistent (proj : Projection) : Prop :=
  proj.tokenCount = (proj.stack.unfold proj.stack.layers.length).length

theorem list_take_flatten_length_mono (xs : List (List Token)) (d1 d2 : Nat) (h : d1 ≤ d2) :
    (xs.take d1).flatten.length ≤ (xs.take d2).flatten.length := by
  induction xs generalizing d1 d2 <;> cases d1 <;> cases d2 <;> simp_all <;> omega

theorem list_take_flatten_length_le_full (xs : List (List Token)) (d : Nat) :
    (xs.take d).flatten.length ≤ xs.flatten.length := by
  induction xs generalizing d <;> cases d <;> simp_all <;> omega

theorem progressive_unfolding_monotonicity (stack : FoldedTokenStack) (d1 d2 : Nat)
    (h : d1 ≤ d2) :
    (stack.unfold d1).length ≤ (stack.unfold d2).length := by
  dsimp only [Token.isSemantic, Token.isOpaque, FoldedTokenStack.unfold, Projection.isOnlyOpaque]
  apply list_take_flatten_length_mono <;> assumption

theorem consistent_unfold_le_token_count (proj : Projection)
    (h_cons : proj.isConsistent) (d : Nat) :
    (proj.stack.unfold d).length ≤ proj.tokenCount := by
  rw [h_cons]
  dsimp only [FoldedTokenStack.unfold]
  rw [List.take_length]
  exact list_take_flatten_length_le_full proj.stack.layers d

theorem namespace_isolation (id : Nat) (payload : List UInt8)
    (semId : Nat) (label : String) :
    Token.opaqueTransport id payload ≠ Token.semantic semId label := by
  simp

end singular
