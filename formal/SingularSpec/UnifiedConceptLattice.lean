import SingularSpec.AssetsAndSlices
import SingularSpec.FoldedTokenProjections

namespace singular

structure ConceptNode where
  id : String
  rank : Nat
  gistTokens : List Token
  deriving DecidableEq, Repr

inductive EdgeRole where
  | defines
  | overrides
  | illustrates
  | evidences
  deriving DecidableEq, Repr

inductive NodeRef where
  | projection (projId : String) (proj : Projection)
  | concept (nodeId : String)
  deriving DecidableEq, Repr

structure UpwardEdge where
  source : NodeRef
  targetNodeId : String
  role : EdgeRole
  deriving DecidableEq, Repr

structure ConceptLattice where
  nodes : List ConceptNode
  edges : List UpwardEdge
  deriving Repr

inductive ReachesNode (lattice : ConceptLattice) : String → String → Nat → Prop where
  | step (src mid dst : String) (r : EdgeRole) (n : Nat)
      (h_edge : UpwardEdge.mk (.concept src) mid r ∈ lattice.edges)
      (h_rest : ReachesNode lattice mid dst n) :
      ReachesNode lattice src dst (n + 1)
  | direct (src dst : String) (r : EdgeRole)
      (h_edge : UpwardEdge.mk (.concept src) dst r ∈ lattice.edges) :
      ReachesNode lattice src dst 1

def ConceptLattice.isAcyclic (lattice : ConceptLattice) : Prop :=
  ∀ nodeId steps, steps > 0 → ¬ ReachesNode lattice nodeId nodeId steps

@[simp] def ConceptLattice.hasUniqueNodeIds (lattice : ConceptLattice) : Prop :=
  ∀ n1 ∈ lattice.nodes, ∀ n2 ∈ lattice.nodes, n1.id = n2.id → n1.rank = n2.rank

@[simp] def ConceptLattice.respectsRankOrder (lattice : ConceptLattice) : Prop :=
  lattice.hasUniqueNodeIds ∧
  ∀ srcId dstId role,
    UpwardEdge.mk (.concept srcId) dstId role ∈ lattice.edges →
    ∃ srcNode ∈ lattice.nodes, ∃ dstNode ∈ lattice.nodes,
      srcNode.id = srcId ∧ dstNode.id = dstId ∧ srcNode.rank < dstNode.rank

@[simp] def ConceptLattice.connectedInTwoHops (lattice : ConceptLattice)
    (a b : NodeRef) (intersectionId : String) : Prop :=
  (∃ r1, UpwardEdge.mk a intersectionId r1 ∈ lattice.edges) ∧
  (∃ r2, UpwardEdge.mk b intersectionId r2 ∈ lattice.edges)

@[simp] def ConceptLattice.crossDocConnected (lattice : ConceptLattice)
    (id1 : String) (p1 : Projection) (id2 : String) (p2 : Projection) (intersectionId : String) : Prop :=
  p1.slice.assetId ≠ p2.slice.assetId ∧
  lattice.connectedInTwoHops (.projection id1 p1) (.projection id2 p2) intersectionId

@[simp] def ConceptLattice.respectsOpaqueExclusion (lattice : ConceptLattice) : Prop :=
  ∀ projId proj targetId role,
    UpwardEdge.mk (.projection projId proj) targetId role ∈ lattice.edges →
    ¬ proj.isOnlyOpaque

theorem reaches_increases_rank (lattice : ConceptLattice)
    (h_rank : lattice.respectsRankOrder)
    (src dst : String) (steps : Nat)
    (h_reach : ReachesNode lattice src dst steps) :
    ∃ srcNode ∈ lattice.nodes, ∃ dstNode ∈ lattice.nodes,
      srcNode.id = src ∧ dstNode.id = dst ∧ srcNode.rank < dstNode.rank := by
  induction h_reach with
  | direct s d r h_edge =>
    exact h_rank.2 s d r h_edge
  | step s m d r n h_edge _ ih =>
    obtain ⟨sNode, hs, mNode1, hm1, hsid, hmid1, hlt1⟩ := h_rank.2 s m r h_edge
    obtain ⟨mNode2, hm2, dNode, hd, hmid2, hdid, hlt2⟩ := ih
    have heq : mNode1.rank = mNode2.rank := h_rank.1 mNode1 hm1 mNode2 hm2 (hmid1.trans hmid2.symm)
    exact ⟨sNode, hs, dNode, hd, hsid, hdid, Nat.lt_trans hlt1 (heq ▸ hlt2)⟩

theorem rank_order_implies_acyclic (lattice : ConceptLattice)
    (h_rank : lattice.respectsRankOrder) :
    lattice.isAcyclic := by
  intro nodeId steps _ h_reach
  obtain ⟨n1, hn1, n2, hn2, hid1, hid2, hlt⟩ :=
    reaches_increases_rank lattice h_rank nodeId nodeId steps h_reach
  have heq : n1.rank = n2.rank := h_rank.1 n1 hn1 n2 hn2 (hid1.trans hid2.symm)
  omega

theorem lattice_acyclicity (lattice : ConceptLattice) (h_dag : lattice.isAcyclic)
    (nodeId : String) (steps : Nat) (h_pos : steps > 0) :
    ¬ ReachesNode lattice nodeId nodeId steps := by
  exact h_dag nodeId steps h_pos

theorem cross_document_intersection (lattice : ConceptLattice)
    (p1 p2 : Projection) (id1 id2 targetId : String) (r1 r2 : EdgeRole)
    (h_diff : p1.slice.assetId ≠ p2.slice.assetId)
    (h_e1 : UpwardEdge.mk (.projection id1 p1) targetId r1 ∈ lattice.edges)
    (h_e2 : UpwardEdge.mk (.projection id2 p2) targetId r2 ∈ lattice.edges) :
    lattice.crossDocConnected id1 p1 id2 p2 targetId := by
  exact ⟨h_diff, ⟨r1, h_e1⟩, ⟨r2, h_e2⟩⟩

theorem opaque_exclusion (lattice : ConceptLattice)
    (h_valid : lattice.respectsOpaqueExclusion)
    (projId targetId : String) (proj : Projection) (role : EdgeRole)
    (h_opaque : proj.isOnlyOpaque) :
    UpwardEdge.mk (.projection projId proj) targetId role ∉ lattice.edges := by
  intro h_mem
  exact h_valid projId proj targetId role h_mem h_opaque

end singular
