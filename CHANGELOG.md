# Changelog

All notable releases for `holix` follow Semantic Versioning 2.0.0.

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
