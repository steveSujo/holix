namespace HolixProofs.StoreCompatProofs

inductive CompatAction where
  | reuse
  | migrateInPlace
  | cleanRebuild
  | isolateDowngrade
  deriving DecidableEq, Repr

inductive RouterAction where
  | reuseRouter
  | rebuildRouterOnly
  deriving DecidableEq, Repr

def storeCompatDecision
    (storedEpoch curEpoch storedSchema curSchema storedSlicer curSlicer : Nat)
    (complete : Bool) : CompatAction :=
  if !complete then
    CompatAction.cleanRebuild
  else if storedEpoch > curEpoch || storedSchema > curSchema || storedSlicer > curSlicer then
    CompatAction.isolateDowngrade
  else if storedEpoch < curEpoch || storedSlicer < curSlicer then
    CompatAction.cleanRebuild
  else if storedSchema < curSchema then
    CompatAction.migrateInPlace
  else
    CompatAction.reuse

def routerCompatDecision
    (storedEmbedderHash curEmbedderHash storedDim curDim : Nat)
    (routerComplete : Bool) : RouterAction :=
  if !routerComplete || storedEmbedderHash != curEmbedderHash || storedDim != curDim then
    RouterAction.rebuildRouterOnly
  else
    RouterAction.reuseRouter

def subspanWithinParent (sigStart sigEnd declStart declEnd maxBytes : Nat) : Bool :=
  sigStart <= sigEnd &&
  declStart <= declEnd &&
  declStart <= sigStart &&
  sigEnd <= declEnd &&
  declEnd - declStart <= maxBytes

theorem incomplete_store_always_rebuilds
    (se ce ss cs sl cl : Nat) :
    storeCompatDecision se ce ss cs sl cl false = CompatAction.cleanRebuild := by
  rfl

theorem downgrade_never_wipes_newer_store
    (se ce ss cs sl cl : Nat)
    (h : se > ce ∨ ss > cs ∨ sl > cl) :
    storeCompatDecision se ce ss cs sl cl true = CompatAction.isolateDowngrade := by
  simp only [storeCompatDecision, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rcases h with h1 | h2 | h3 <;> simp_all

theorem router_mismatch_rebuilds_router_only
    (sh ch sd cd : Nat) (rc : Bool)
    (h : rc = false ∨ sh ≠ ch ∨ sd ≠ cd) :
    routerCompatDecision sh ch sd cd rc = RouterAction.rebuildRouterOnly := by
  rcases h with rfl | h1 | h2 <;> simp [routerCompatDecision, *]

theorem subspan_within_parent_implies_contained
    (sigStart sigEnd declStart declEnd maxBytes : Nat)
    (h : subspanWithinParent sigStart sigEnd declStart declEnd maxBytes = true) :
    declStart ≤ sigStart ∧ sigEnd ≤ declEnd ∧ declEnd - declStart ≤ maxBytes := by
  simp only [subspanWithinParent, Bool.and_eq_true, decide_eq_true_eq] at h
  exact ⟨h.1.1.2, h.1.2, h.2⟩

end HolixProofs.StoreCompatProofs
