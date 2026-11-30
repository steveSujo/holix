# Changelog

All notable releases for `holix` follow Semantic Versioning 2.0.0.

## [1.5.0] - 2026-11-30

### Added
- Offline-first `model2vec-rs` static embeddings (`feature = "model2vec"`, `quantize_int8`) with `holix model pull|list|use`, `--model` flag on `ingest` and `reindex`, and atomic staged Hugging Face weight downloads (`ureq` + `rustls`, `HF_ENDPOINT`, `HF_TOKEN`) in `holix-cli`.
- Bundled `arborium-*` AST grammars (`ast-core`, `lang-c`, `lang-rust`, `lang-python`, `lang-typescript`, `ast-bundle`) with runtime `.holix/queries/<lang>.scm` and `~/.holix/queries/<lang>.scm` overrides and non-panicking malformed query fallback.
- FTS5 camelCase/snake_case identifier splitting (`split_identifier_fts_text`) in `projections_fts`, lazy Depth-2 `control_flow` extraction in `holix_unfold`, and bottom-up `promote_concept_lattice` Rank 1/2/3 concept promotion skipping `TokenKind::OpaqueTransport`.

### Changed
- Enforced fail-closed `ingest` model mismatch errors with `holix reindex --model <name>` recovery hints and single-warning FTS5 fallback in `holix serve` when pinned model weights are absent locally.
- Shared `is_model_complete` validation across `holix model pull`, `holix model list` (`ready`/`incomplete`), and `load_embedder_offline`.

## [1.4.0] - 2026-11-29

### Added
- Pure-Rust per-page PDF text extraction via `lopdf` (`default-features = false`) behind `feature = "pdf"` in `holix-rs`, enabled by default in `holix-cli`.
- Structural `Depth 0` PDF outlines (`pdf:outline`) and `prose.rs` TextTiling folds per page, emitting fail-closed `TokenKind::OpaqueTransport` markers when a page fails text decoding or yields fewer than 32 non-whitespace characters.
- Per-page `#p:N` hydration in `holix_hydrate` routed through Layer 1's `allow_raw_hydration` gate and disk staleness checks, flipping `AmazonScience/document-haystack` (`54.14 MB`) to `6/6` recall and `6/6` hydrated in `2,121` tokens with zero `SpanExceedsMaxBytes` failures.
- `[profile.release]` LTO configuration and `.github/workflows/release.yml` publishing cross-platform binaries and `.sha256` checksums for Linux, macOS, and Windows.

### Changed
- Detached `crates/holix-pdf-rs` (`hayro-raster`, `cactus-ffi`) from workspace members, `holix-rs`, and `holix-cli` so release builds stay pure Rust while keeping `holix-core-verified/src/pdf/` and `PdfProofs.lean` untouched.

## [1.3.0] - 2026-11-29

### Added
- Enabled `default = ["sqlite", "semantic"]` on `holix-rs` while keeping `--no-default-features` strictly zero-dependency.
- Automatic `.holix/router.vdb` updates and stale `proj_id` pruning during `holix ingest` and `holix_ingest`, with `--no-semantic` and `no_semantic: true` opt-outs plus `holix reindex` for clean rebuilds.

### Changed
- Cached a warm `OrionRouter` handle inside `holix serve` and guarded mounted lexical matches against local vector fallback starvation.
- Generalized pinned entity extraction to `[A-Z]{2,8}-[A-Za-z0-9-]+` and removed domain-specific framing across docs and benchmarks.

## [1.2.0] - 2026-11-29

### Added
- Unified semantic graph, `semantic_edges`, `annotations_fts`, and `blackboard_fts` persistence in SQLite alongside `holix_link`, `holix_blackboard`, and anchored `holix_annotate` notes.
- Hybrid RRF retrieval (`retrieve_context_hybrid`) with bounded `expand_hops` traversal in `holix_discover`.

## [1.1.0] - 2026-11-29

### Added
- Deterministic `TextTiling` prose slicing and extractive entity-anchored labeling in `crates/holix-rs/src/prose.rs`.
- `orion-vdb` HNSW semantic router (`OrionRouter`) and `FeatureHashEmbedder` behind `feature = "semantic"`.

## [1.0.0] - 2026-11-29

### Added
- `csv-xlsx` feature in `holix-rs` slicing `.csv` and `.xlsx` (`calamine`) into 50-row chunks with header and cell previews in projection labels so spreadsheet values stay searchable.
- `email` feature in `holix-rs` parsing folded RFC 5322 headers and text bodies while stubbing `Content-Transfer-Encoding: base64` MIME parts.
- Automated Needle-in-a-Haystack E2E benchmark (`niah_benchmark_measures_recall_at_budget_and_self_heal`) proving `99.90%` token reduction (`168,287 -> 161` tokens across `discover + hydrate`), `3 / 3` `Recall@128` across local and mounted repos in `884 ms` (`--release`), and drifted-anchor self-healing.
- Root `LICENSE-MIT` and `LICENSE-APACHE` files plus `crates.io` package metadata across all workspace crates.

## [0.12.0] - 2026-11-28

### Added
- Atomic SQLite `FTS5` virtual table (`projections_fts`) with quoted prefix search (`"tok"*`) and pre-M11 read-only fallback.
- Faceted `tags` filtering on `retrieve_context_with_tags` and `holix_discover`.
- One-shot `holix find <query> [--prefix <p>] [--tag k=v] [--json] [--limit N]` CLI command.

## [0.11.0] - 2026-11-28

### Added
- `BlobSource` trait (`content_len`, `read_range`, `read_all`) and `FsBlobSource` with optional workspace root, skipping whole-blob hashing when `immutable == true`.
- `locator`, `immutable`, and `tags` columns on `AssetRecord` and SQLite `assets` with automatic `ALTER TABLE` migration.
- `holix_rs::ingest_bytes` push ingestion API decoupled from local filesystem reads, plus dual-mode object-store E2E test.

## [0.10.0] - 2026-11-28

### Changed
- Renamed workspace crates, CLI binary, `.holix/` config directories, `holix://` URI scheme, `holix_*` MCP tools, and Lean 4 modules (`HolixSpec`, `HolixProofs`) from `singular` to `holix`.

## [0.9.0] - 2026-11-28

### Added
- Federated read-only upstream mounts and read-write global DMZ repository (`~/.holix/registry.toml`, `.holix/mounts.toml`).
- Portable `holix://` URI parser and anchor resolver with `stale_anchor` fallback.
- Passive stat-on-read delta sync, YAML slicer, `holix_concepts`, and `holix_report`.

## [0.8.0] - 2026-11-28

### Added
- SQLite WAL index persistence, lazy 4 MiB fail-closed hydration, and MCP `2026-07-28` JSON-RPC stdio server (`holix serve`).

## [0.5.0] - 2026-11-27

### Added
- Lean 4 proofs (`HolixProofs`, `AxiomAudit`) over Charon and Aeneas extraction of `holix-core-verified` with zero `sorry` axioms.

## [0.1.0] - 2026-11-27

### Added
- Initial Rust workspace, Lean 4 formal specifications, and 5-gate WSL2 verification pipeline.
