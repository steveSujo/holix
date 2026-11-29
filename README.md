# holix

`holix` (Holographic + Index) is a local-first, formally verified context-folding engine and MCP server written in Rust. Raw source files stay on disk behind an event horizon so that agents only see bounded projections until they explicitly hydrate a byte span.

## Core Problem

LLM agents burn through context windows when they read raw files directly into prompts. `holix` avoids that by slicing `.rs`, `.py`, `.md`, `.yml`, and `.pdf` files into folded projections inside a local `.holix/index.db` SQLite WAL database. Every query enforces a strict `max_token_budget` and keeps raw disk reads behind a fail-closed hydration gate capped at 4 MiB with FNV-1a content hash checks, which gives predictable token usage without losing exact byte-level provenance.

## Architecture

The workspace splits formal invariants, runtime indexing, and transport into three layers so that proof obligations stay isolated from I/O and FFI.

| Layer | Crates / Modules | Responsibility | Verification |
| :--- | :--- | :--- | :--- |
| Layer 1 | `holix-core-verified` | Pure `#![no_std]` math for coordinate bounds, token packing, concept DAG acyclicity (`src_rank < dst_rank`), and hydration gates | Charon/Aeneas extraction into Lean 4 (`HolixSpec`, `HolixProofs`, `--wfail`, 0 `sorry`) |
| Layer 2 | `holix-rs`, `holix-pdf-rs` | SQLite WAL index persistence, lazy disk hydration, Tree-sitter AST slicer, YAML `TASK-*`/`STORY-*` slicer, PDF tile rasterizer (`hayro-raster` + `cactus-ffi` mmap IPC) | Unit tests and Kani bounded model checking (`default-unwind = 1`) |
| Layer 3 | `holix-cli` | CLI binary (`holix`) and MCP `2026-07-28` JSON-RPC stdio server (`holix serve`) | Integration and piped stdio E2E tests |

## Key Features

- **Federated Mounts:** Upstream repositories mount read-only (`ro`) and a global Markdown DMZ repository mounts read-write (`rw`) through `~/.holix/registry.toml` and `.holix/mounts.toml`. Each mount keeps its own SQLite connection and namespace, which prevents asset ID collisions and `SQLITE_BUSY` contention.
- **Portable `holix://` URIs:** References use `holix://<repo>/<rel-path>#<anchor>` with `#b:start-end`, `#p:page`, `#t:start-end`, `#symbol`, and `@concept/<label>` anchors. Path normalization strips Windows verbatim prefixes and matches relative paths across Windows and WSL2, with `stale_anchor` fallback when line offsets drift.
- **Passive Delta Sync:** Reads run lazy `mtime_ms` and root checks on disk instead of spawning background daemons or `notify` watcher threads. Edits, new files, and deletions sync on the next MCP read, and `ref`-based hydration self-heals when a file changes on disk.
- **Concept Graph and Blackboard:** Agents store stratified `ConceptNode` DAGs (`Task -> Story -> Epic`), upward evidence edges, and persistent blackboard notes inside SQLite so architectural context survives session compaction.
- **Global DMZ Issue Tracking:** `holix dmz init <path>` scaffolds a Git-ready Markdown repository, and `holix_report` atomically writes YAML-frontmatter `.md` reports into an `rw` DMZ mount before indexing them locally. Writes to `ro` mounts fail closed with `ReadOnlyMountBlocked`.

## MCP Tools (`holix serve`)

| Tool | Purpose |
| :--- | :--- |
| `holix_ingest` | Index files or directories into `.holix/index.db` |
| `holix_discover` | Run token-budgeted search across local and mounted repos (`repo`, `include_mounts`, `ref`) |
| `holix_unfold` | Expand folded projection layers within `max_token_budget` |
| `holix_hydrate` | Perform fail-closed raw byte reads from disk (`discovery_mode: false`, `ref` self-healing) |
| `holix_annotate` | Write `ConceptNode` entries, upward edges, and blackboard notes |
| `holix_concepts` | Query full concept `gist`, upward edges, `evidence_proj_ids`, and blackboard notes |
| `holix_report` | Write and auto-ingest cross-repo bug or workaround `.md` reports to an `rw` DMZ mount |

## CLI Reference and Quickstart

Install the CLI from the workspace:

```bash
cargo install --path crates/holix-cli --locked
```

| Command | Action |
| :--- | :--- |
| `holix ingest .` | Slice and index the current repository into `.holix/index.db` |
| `holix status` | Print indexed asset, projection, concept, edge, and blackboard counts |
| `holix dmz init <dmz-path>` | Initialize a Git-ready DMZ Markdown repository |
| `holix mount dmz <dmz-path> --rw --global` | Register the DMZ mount read-write in `~/.holix/registry.toml` |
| `holix mount <alias> <upstream-path> --global` | Register an upstream repository mount read-only |
| `holix mounts` | List merged global and local mounts |
| `holix serve` | Start the MCP `2026-07-28` stdio server |
| `holix skill` | Emit the `SKILL.md` agent usage prompt |

## NIAH Benchmark (`mcp_e2e`)

`niah_benchmark_measures_recall_at_budget_and_self_heal` plants needles across local `.csv`, `.eml` (with base64 attachment stripping), and a mounted `.md` repository surrounded by noisy local decoys, then tests `Recall@128` and drifted-anchor self-healing:

| Metric | Measured Value |
| :--- | :--- |
| Raw corpus tokens | `3144` |
| `holix` folded tokens (3 queries) | `35` (`98.9%` reduction) |
| `Recall@128` (local + mounted) | `3 / 3` (`100%`) |
| Drifted-anchor self-heal | Pass (`holix://crm/addendum.md#b:0-10`) |

## Verification

Run Rust lints and workspace tests:

```bash
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
```

Run the WSL2 formal verification pipeline (`HolixSpec`, `HolixProofs`, Charon/Aeneas sync, and Kani):

```powershell
scripts\verify.ps1 -Mode dev
scripts\verify.ps1 -Mode release
```
