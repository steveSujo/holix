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
  payload : List UInt8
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

@[simp] def Coordinate.isValid : Coordinate → Bool
  | .textRange s e => s ≤ e
  | .pdfRegion _ _ => true
  | .mediaTimestamp s e => s ≤ e
  | .binarySpan _ _ => true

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
    a.contentHash = b.contentHash → a.payload = b.payload

theorem coordinate_validity_text (s e : Nat)
    (h : (Coordinate.textRange s e).isValid = true) : s ≤ e := by
  simp_all

theorem coordinate_validity_media (s e : Nat)
    (h : (Coordinate.mediaTimestamp s e).isValid = true) : s ≤ e := by
  apply coordinate_validity_text <;> assumption

theorem asset_immutability (store : AssetStore) (h_ca : store.isContentAddressed)
    (a b : Asset) (ha : a ∈ store.assets) (hb : b ∈ store.assets)
    (h_hash : a.contentHash = b.contentHash) :
    a.payload = b.payload := by
  apply h_ca <;> assumption

end singular
