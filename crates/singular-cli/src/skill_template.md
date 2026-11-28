---
name: singular
description: Use Singular's index-only MCP tools to search, progressively unfold, lazily hydrate, and annotate any repository (code, Markdown, PDFs) within strict token budgets.
version: {version}
---

# Singular Tooling Skill (v{version})

Singular is a local, index-only context engine (`.singular/index.db`). It stores structural coordinates, folded token layers, and concept links without duplicating raw files. Use it to locate exact spans before reading files from disk.

## Core Workflow (Progressive Disclosure)

Follow this order on any unfamiliar or large repository:

1. **Ensure Index Is Fresh (`singular_ingest`):**
   - Run once on a new workspace or after editing files on disk.
   - Pass `path` (e.g., `"src"`, `"docs"`, or a specific file). Unchanged files are skipped automatically via content hash.
2. **Search Without Reading Disk (`singular_discover`):**
   - Start here instead of grepping or opening whole files.
   - Pass `query` (symbol, keyword, or path fragment) and a tight `max_token_budget` (e.g., `256`–`512`).
   - Returns `proj_id`, `asset_id`, `uri`, `coord`, `label`, and `layers` with `raw_hydration_allowed: false`.
3. **Expand Context Within Budget (`singular_unfold`):**
   - When `label` alone is not enough, call `singular_unfold` with `query` (or `asset_id`), `requested_depth` (`1`, `2`, ...), and `max_token_budget` to inspect deeper folded layers before touching raw bytes.
4. **Read Exact Spans (`singular_hydrate`):**
   - Only hydrate the specific `proj_id` values returned by `singular_discover` or `singular_unfold`.
   - Pass `proj_id` and `discovery_mode: false` (setting `discovery_mode: true` intentionally fails closed with `DiscoveryModeBlocked`).
   - Returns only the exact validated byte/character span from disk.
5. **Persist Findings (`singular_annotate`):**
   - Record cross-file insights, architectural links, or hypotheses on the shared blackboard using `summary` (and optional `asset_id`, `concept_node_id`, `evidence_proj_ids`) so later turns or agents do not re-derive them.

## Tool Reference

| Tool | Key Parameters | Purpose |
| :--- | :--- | :--- |
| `singular_ingest` | `path` | Index or refresh a file or directory into `.singular/index.db`. |
| `singular_discover` | `query`, `max_token_budget`, `asset_id` | Zero-disk-read discovery returning `proj_id`, `uri`, `coord`, `label`. |
| `singular_unfold` | `query`, `requested_depth`, `max_token_budget`, `asset_id` | Budget-capped deeper folded layers. |
| `singular_hydrate` | `proj_id`, `discovery_mode` (`false`), `max_bytes` | Lazy disk read of one exact verified span. |
| `singular_annotate` | `summary`, `asset_id`, `concept_node_id`, `evidence_proj_ids` | Write validated notes or upward links to the blackboard. |

## Operating Rules

- **Never guess `proj_id`:** IDs are 1-based and come from `singular_discover` or `singular_unfold`.
- **Keep discovery budgets tight:** Prefer `max_token_budget: 256` with a specific `query` over broad, high-budget dumps.
- **Re-ingest on stale-file errors:** If `singular_hydrate` rejects a span because the file changed on disk, call `singular_ingest` on that file and re-discover.
- **Prefer Singular over full-file reads:** Use `singular_discover` -> `singular_hydrate` to pull targeted definitions, sections, or PDF regions instead of loading entire files into context.
