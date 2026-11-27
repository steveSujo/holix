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
  (∀ proj ∈ res.projections, proj.isConsistent) ∧
  (∀ proj ∈ res.projections, ∀ a ∈ assets,
    proj.slice.assetId = a.id →
      q.filter.matches proj.slice a = true ∧
      proj.slice.coordinate.isValidFor a.payloadLen = true)

theorem strict_token_budget_safety (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (h_valid : isValidRetrieval q res assets) :
    res.totalTokens ≤ q.maxTokenBudget := by
  exact h_valid.1

theorem filter_first_soundness (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (proj : Projection) (asset : Asset)
    (h_valid : isValidRetrieval q res assets)
    (h_mem : proj ∈ res.projections)
    (h_asset : asset ∈ assets)
    (h_id : proj.slice.assetId = asset.id) :
    q.filter.matches proj.slice asset = true := by
  exact (h_valid.2.2.2 proj h_mem asset h_asset h_id).1

theorem retrieval_projection_consistent (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (proj : Projection)
    (h_valid : isValidRetrieval q res assets)
    (h_mem : proj ∈ res.projections) :
    proj.isConsistent := by
  exact h_valid.2.2.1 proj h_mem

theorem retrieval_coordinate_valid (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (proj : Projection) (asset : Asset)
    (h_valid : isValidRetrieval q res assets)
    (h_mem : proj ∈ res.projections)
    (h_asset : asset ∈ assets)
    (h_id : proj.slice.assetId = asset.id) :
    proj.slice.coordinate.isValidFor asset.payloadLen = true := by
  exact (h_valid.2.2.2 proj h_mem asset h_asset h_id).2

theorem lazy_hydration_invariant (q : RetrievalQuery) (res : RetrievalResult)
    (assets : List Asset) (h_valid : isValidRetrieval q res assets)
    (h_disc : q.discoveryMode = true) :
    res.rawPayload = none := by
  exact h_valid.2.1 h_disc

end singular
