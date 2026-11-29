# holix

[![Crates.io](https://img.shields.io/crates/v/holix-cli.svg)](https://crates.io/crates/holix-cli)
[![Docs.rs](https://docs.rs/holix-rs/badge.svg)](https://docs.rs/holix-rs)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Verified: Lean 4 + Kani](https://img.shields.io/badge/verified-Lean%204%20%2B%20Kani-success.svg)](formal/)

`holix` (Holographic + Index) is a local-first context-folding engine and semantic memory MCP server in Rust for code, prose, tables, email, and PDFs, backed by SQLite FTS5, Orion HNSW, and Lean 4/Kani proofs. Raw source files stay on disk or in object storage behind an event horizon so that agents only see bounded projections until they explicitly hydrate a byte span.

## Core Problem

LLM agents burn through context windows when they read raw files directly into prompts. `holix` avoids that by slicing `.rs`, `.py`, `.md`, `.yml`, `.pdf`, `.csv`, `.xlsx`, and `.eml` files into folded projections inside a `.holix/index.db` SQLite WAL and `FTS5` database. Every query enforces a strict `max_token_budget` and keeps raw byte reads behind a fail-closed hydration gate capped at 4 MiB with FNV-1a content hash checks, which gives predictable token usage without losing exact byte provenance.

## Architecture

The workspace splits formal invariants, runtime indexing, and transport into three layers so that proof obligations stay isolated from I/O and FFI.

| Layer | Crates / Modules | Responsibility | Verification |
| :--- | :--- | :--- | :--- |
| Layer 1 | `holix-core-verified` | Pure `#![no_std]` math for coordinate bounds, token packing, concept DAG acyclicity (`src_rank < dst_rank`), and hydration gates | Charon/Aeneas extraction into Lean 4 (`HolixSpec`, `HolixProofs`, `--wfail`, 0 `sorry`) |
| Layer 2 | `holix-rs`, `holix-pdf-rs` | SQLite WAL + `FTS5` index persistence, `BlobSource` lazy hydration, push `ingest_bytes`, Tree-sitter AST, YAML, CSV/XLSX, EML slicers, and PDF tile rasterizer | Unit tests and Kani bounded model checking (`default-unwind = 1`) |
| Layer 3 | `holix-cli` | CLI binary (`holix`) and MCP `2026-07-28` JSON-RPC stdio server (`holix serve`) | Integration and piped stdio E2E tests |

## Storage Decoupling (`BlobSource` and `ingest_bytes`)

When `holix-rs` runs inside a backend or object-store pipeline, it should not assume files live on a local filesystem. `holix_rs::ingest_bytes` accepts an in-memory byte slice, a logical URI, an optional external `locator`, an `immutable` flag, and faceted `BTreeMap` tags. Later reads hydrate exact byte ranges through `&dyn BlobSource` (`content_len`, `read_range`, `read_all`), skipping full-blob FNV-1a hashing on immutable blobs so hydrating a 200-byte span never buffers a 50 MB PDF in RAM.

```rust
use std::collections::BTreeMap;
use holix_rs::hydrate::{hydrate_projection_with_source, BlobSource, HydrateError};
use holix_rs::ingest::ingest_bytes;
use holix_rs::persist::IndexSnapshot;
use holix_rs::store::AssetRecord;

struct MemoryStore(Vec<u8>);

impl BlobSource for MemoryStore {
    fn content_len(&self, _asset: &AssetRecord) -> Result<u64, HydrateError> {
        Ok(self.0.len() as u64)
    }
    fn read_range(&self, _asset: &AssetRecord, offset: u64, len: usize) -> Result<Vec<u8>, HydrateError> {
        let start = offset as usize;
        Ok(self.0[start..start + len].to_vec())
    }
    fn read_all(&self, _asset: &AssetRecord) -> Result<Vec<u8>, HydrateError> {
        Ok(self.0.clone())
    }
}

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let payload = b"# Agreement\n\nClause 4: Net 30 payment terms.\n";
    let mut snap = IndexSnapshot::default();
    let mut tags = BTreeMap::new();
    tags.insert("project".into(), "core".into());

    let asset_id = ingest_bytes(
        &mut snap,
        "workspace/core/agreement.md".into(),
        Some("s3://workspace/core/agreement.md".into()),
        "md",
        payload,
        true,
        tags,
    )?;

    let (store, _, _, _) = snap.restore()?;
    let proj_id = store.projections_for_asset(asset_id)[0].id;
    let slice = hydrate_projection_with_source(&store, &MemoryStore(payload.to_vec()), proj_id, false, 4096, None)?;
    assert!(!slice.bytes.is_empty());
    Ok(())
}
```

## Feature Flags

| Crate | Feature | Purpose |
| :--- | :--- | :--- |
| `holix-rs` | `sqlite` | Enables SQLite WAL snapshot persistence and `FTS5` `projections_fts` search |
| `holix-rs` | `tree-sitter-ast` | Slices `.rs`, `.py`, and `.md` via Tree-sitter syntax trees |
| `holix-rs` | `csv-xlsx` | Slices `.csv` and `.xlsx` (`calamine`) into 50-row chunks with searchable header and cell previews |
| `holix-rs` | `email` | Slices `.eml` headers (folded RFC 5322 lines) and text bodies while stubbing base64 MIME attachments |
| `holix-pdf-rs` | `hayro-raster` | Enables pure-Rust PDF page rasterization via `hayro` |
| `holix-pdf-rs` | `cactus-ffi` | Enables `memmap2` IPC bindings for external OCR workers |

## Key Features

- **Federated Mounts:** Upstream repositories mount read-only (`ro`) and a global Markdown DMZ repository mounts read-write (`rw`) through `~/.holix/registry.toml` and `.holix/mounts.toml`. Each mount keeps its own SQLite connection and namespace, which prevents asset ID collisions and `SQLITE_BUSY` contention.
- **Portable `holix://` URIs:** References use `holix://<repo>/<rel-path>#<anchor>` with `#b:start-end`, `#p:page`, `#t:start-end`, `#symbol`, and `@concept/<label>` anchors. Path normalization strips Windows verbatim prefixes and matches relative paths across Windows and WSL2, with `stale_anchor` fallback when line offsets drift.
- **Passive Delta Sync:** Reads run lazy `mtime_ms` and root checks on disk instead of spawning background daemons or `notify` watcher threads. Edits, new files, and deletions sync on the next MCP read, and `immutable == true` object-store assets skip filesystem `metadata` checks altogether.
- **Sub-2 ms `FTS5` and Faceted Tag Filtering:** `projections_fts` indexes projection labels and asset URIs atomically inside SQLite transactions using quoted prefix queries (`"SKU-9042"*`) and key-value `tags` filters.
- **Global DMZ Issue Tracking:** `holix dmz init <path>` scaffolds a Git-ready Markdown repository, and `holix_report` atomically writes YAML-frontmatter `.md` reports into an `rw` DMZ mount before indexing them locally. Writes to `ro` mounts fail closed with `ReadOnlyMountBlocked`.

## MCP Tools (`holix serve`)

| Tool | Purpose |
| :--- | :--- |
| `holix_ingest` | Index files or directories into `.holix/index.db` |
| `holix_discover` | Run token-budgeted search across local and mounted repos (`repo`, `include_mounts`, `tags`, `ref`) |
| `holix_unfold` | Expand folded projection layers within `max_token_budget` |
| `holix_hydrate` | Perform fail-closed raw byte reads from disk (`discovery_mode: false`, `ref` self-healing) |
| `holix_annotate` | Write `ConceptNode` entries, upward edges, and blackboard notes |
| `holix_concepts` | Query full concept `gist`, upward edges, `evidence_proj_ids`, and blackboard notes |
| `holix_report` | Write and auto-ingest cross-repo bug or workaround `.md` reports to an `rw` DMZ mount |

## CLI Reference and Quickstart

Install the CLI from crates.io or from the workspace:

```bash
cargo install holix-cli --locked
```

Or from a local checkout:

```bash
cargo install --path crates/holix-cli --locked
```

| Command | Action |
| :--- | :--- |
| `holix ingest .` | Slice and index the current repository into `.holix/index.db` |
| `holix find <query> [--prefix <p>] [--tag k=v] [--json]` | Run one-shot `FTS5` + tag queries without starting MCP JSON-RPC |
| `holix status` | Print indexed asset, projection, concept, edge, and blackboard counts |
| `holix dmz init <dmz-path>` | Initialize a Git-ready DMZ Markdown repository |
| `holix mount dmz <dmz-path> --rw --global` | Register the DMZ mount read-write in `~/.holix/registry.toml` |
| `holix mount <alias> <upstream-path> --global` | Register an upstream repository mount read-only |
| `holix mounts` | List merged global and local mounts |
| `holix serve` | Start the MCP `2026-07-28` stdio server |
| `holix skill` | Emit the `SKILL.md` agent usage prompt |

Quick CLI walkthrough:

```bash
holix ingest .
holix find "SKU-9042" --json
```

Example output:

```json
[{"proj_id":42,"uri":"catalog.csv","label":"csv rows:1-2 | sku,supplier,price_usd,lead_days | SKU-9042,ApexForge,1420,14","coord":{"kind":"text_range","start_char":0,"end_char":72}}]
```

## Needle-in-a-Haystack Benchmark

The benchmark measures end-to-end discovery, exact span hydration, and drifted-anchor self-healing across a `168,287`-token corpus built from `40` noisy local Markdown decoys alongside planted needles in local `.csv`, local `.eml` (with a base64 PDF attachment), and a mounted `.md` repository (`docs`). Each query enforces `max_token_budget = 128` with `include_mounts = true`, then hydrates the matched `holix://` span and verifies recovery after prepending `20` lines to the mounted file.

| Metric | Measured Value (`--release`) |
| :--- | :--- |
| Raw corpus tokens | `168,287` |
| `holix_discover` tokens (3 queries) | `124` |
| `holix_hydrate` tokens (3 spans) | `37` |
| Total `holix` tokens (`discover + hydrate`) | `161` (`99.90%` reduction) |
| `Recall@128` (local + mounted) | `3 / 3` (`100%`) |
| Total latency (6 stdio MCP `holix serve` round-trips) | `884 ms` |
| Drifted-anchor self-heal | Pass (`holix://docs/addendum.md#b:0-10`) |

Reproduce the live release benchmark locally:

```bash
cargo test --release -p holix-cli --test mcp_e2e niah_benchmark_measures_recall_at_budget_and_self_heal -- --nocapture
```

## Verification

Run Rust lints, default-feature checks, and workspace tests:

```bash
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
cargo test -p holix-rs --no-default-features
```

Run the WSL2 formal verification pipeline (`HolixSpec`, `HolixProofs`, Charon/Aeneas sync, and Kani):

```powershell
scripts\verify.ps1 -Mode dev
scripts\verify.ps1 -Mode release
```

The WSL2 formal pipeline expects `elan`, `cargo-kani`, `charon`, and `aeneas` (default `$HOME/aeneas`, overridable via `AENEAS_ROOT`).

## License and Author

Dual-licensed under `MIT OR Apache-2.0` ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

Written by Steve Sujo Pulikottil.
