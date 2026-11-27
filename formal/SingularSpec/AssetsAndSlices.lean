namespace singular

inductive Modality where
  | text
  | pdf
  | audio
  | video
  | binary
  deriving DecidableEq, Repr

structure Asset where
  id : String
  contentHash : String
  modality : Modality
  payloadLen : Nat
  deriving DecidableEq, Repr

structure BoundingBox where
  x : Nat
  y : Nat
  width : Nat
  height : Nat
  deriving DecidableEq, Repr

inductive Coordinate where
  | textRange (startChar endChar : Nat)
  | pdfRegion (page : Nat) (bbox : BoundingBox)
  | mediaTimestamp (startMs endMs : Nat)
  | binarySpan (byteOffset length : Nat)
  deriving DecidableEq, Repr

@[simp] def Coordinate.isValidFor (payloadLen : Nat) : Coordinate → Bool
  | .textRange s e => s ≤ e
  | .pdfRegion _ bbox => bbox.width > 0 && bbox.height > 0
  | .mediaTimestamp s e => s ≤ e
  | .binarySpan byteOffset length => byteOffset + length ≤ payloadLen

structure Provenance where
  extractorName : String
  extractorVersion : String
  deriving DecidableEq, Repr

structure Slice where
  assetId : String
  coordinate : Coordinate
  provenance : Provenance
  deriving DecidableEq, Repr

structure AssetStore where
  assets : List Asset
  deriving Repr

@[simp] def AssetStore.isContentAddressed (store : AssetStore) : Prop :=
  ∀ a b, a ∈ store.assets → b ∈ store.assets →
    a.contentHash = b.contentHash → a.payloadLen = b.payloadLen ∧ a.modality = b.modality

theorem coordinate_validity_text (payloadLen s e : Nat)
    (h : (Coordinate.textRange s e).isValidFor payloadLen = true) : s ≤ e := by
  simp_all

theorem coordinate_validity_media (payloadLen s e : Nat)
    (h : (Coordinate.mediaTimestamp s e).isValidFor payloadLen = true) : s ≤ e := by
  simp_all

theorem coordinate_validity_pdf (payloadLen page : Nat) (bbox : BoundingBox)
    (h : (Coordinate.pdfRegion page bbox).isValidFor payloadLen = true) :
    bbox.width > 0 ∧ bbox.height > 0 := by
  simp_all

theorem coordinate_validity_binary (payloadLen byteOffset length : Nat)
    (h : (Coordinate.binarySpan byteOffset length).isValidFor payloadLen = true) :
    byteOffset + length ≤ payloadLen := by
  simp_all

theorem asset_immutability (store : AssetStore) (h_ca : store.isContentAddressed)
    (a b : Asset) (ha : a ∈ store.assets) (hb : b ∈ store.assets)
    (h_hash : a.contentHash = b.contentHash) :
    a.payloadLen = b.payloadLen ∧ a.modality = b.modality := by
  exact h_ca a b ha hb h_hash

end singular
