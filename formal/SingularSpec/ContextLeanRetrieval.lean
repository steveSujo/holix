import SingularSpec.AssetsAndSlices
import SingularSpec.FoldedTokenProjections
import SingularSpec.UnifiedConceptLattice

namespace singular

structure MetadataFilter where
  requiredAssetId : Option String
  requiredModality : Option Modality
  requiredExtractor : Option String
  deriving DecidableEq, Repr

def MetadataFilter.matches (f : MetadataFilter) (s : Slice) (a : Asset) : Bool :=
  let assetOk := match f.requiredAssetId with
    | none => true
    | some id => s.assetId == id && a.id == id
  let modalityOk := match f.requiredModality with
    | none => true
    | some m => a.modality == m
  let extractorOk := match f.requiredExtractor with
    | none => true
    | some ext => s.provenance.extractorName == ext
  assetOk && modalityOk && extractorOk

structure RetrievalQuery where
  filter : MetadataFilter
  requestedDepth : Nat
  maxTokenBudget : Nat
  discoveryMode : Bool
  deriving DecidableEq, Repr

structure RetrievalResult where
  projections : List Projection
  rawPayload : Option (List UInt8)
  deriving DecidableEq, Repr

def RetrievalResult.totalTokens (res : RetrievalResult) : Nat :=
  res.projections.foldl (fun acc p => acc + p.tokenCount) 0

@[simp] def isValidRetrieval (q : RetrievalQuery) (res : RetrievalResult) (assets : List Asset) : Prop :=
  res.totalTokens ≤ q.maxTokenBudget ∧
  (q.discoveryMode = true → res.rawPayload = none) ∧
  (∀ proj ∈ res.projections, ∀ a ∈ assets,
    proj.slice.assetId = a.id → q.filter.matches proj.slice a = true)

theorem strict_token_budget_safety (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (h_valid : isValidRetrieval q res assets) :
    res.totalTokens ≤ q.maxTokenBudget := by
  induction assets <;> simp_all [MetadataFilter.matches, RetrievalResult.totalTokens, isValidRetrieval]

theorem filter_first_soundness (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (proj : Projection) (asset : Asset)
    (h_valid : isValidRetrieval q res assets)
    (h_mem : proj ∈ res.projections)
    (h_asset : asset ∈ assets)
    (h_id : proj.slice.assetId = asset.id) :
    q.filter.matches proj.slice asset = true := by
  simp_all [MetadataFilter.matches, RetrievalResult.totalTokens]; grind

theorem lazy_hydration_invariant (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (h_valid : isValidRetrieval q res assets)
    (h_disc : q.discoveryMode = true) :
    res.rawPayload = none := by
  induction assets generalizing h_disc <;> simp_all [MetadataFilter.matches, RetrievalResult.totalTokens, isValidRetrieval]

end singular
