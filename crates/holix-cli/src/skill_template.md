---
name: holix
description: Use Holix's index-only MCP tools to search, progressively unfold, lazily hydrate, annotate, and report cross-repo issues within strict token budgets.
version: {version}
---

# Holix Tooling Skill (v{version})

Holix is an index-only context engine (`.holix/index.db`) with federated read-only mounts and a read-write Global DMZ. It stores structural coordinates, folded token layers, concept links, and portable `holix://` URIs without duplicating raw files.

## Core Workflow (Progressive Disclosure)

Follow this order on any workspace or mounted dependency:

1. **Passive Delta Sync & Ingest (`holix_ingest`):**
   - `holix_discover`, `holix_unfold`, and `holix_hydrate` automatically re-index changed local files on read.
   - Run `holix_ingest` explicitly only when adding a brand-new root directory.
2. **Search Without Reading Disk (`holix_discover`):**
   - Start here instead of grepping or opening whole files.
   - Pass `query` and a tight `max_token_budget` (`256` to `512`), plus optional `repo` or `include_mounts: true` to search mounted upstream crates and DMZ notes.
   - Returns `proj_id`, `repo`, `ref` (`holix://<repo>/<rel-path>#<anchor>`), `uri`, `coord`, `label`, `layers`, and compact `concepts` / `blackboard` notes.
3. **Expand Context Within Budget (`holix_unfold`):**
   - When `label` alone is insufficient, call `holix_unfold` with `query`, `ref`, or `asset_id` plus `requested_depth` (`1`, `2`, ...) and `max_token_budget`. Depth `2` lazily attaches AST `control_flow` (guards, locks, error paths) without storing raw bodies in `index.db`.
4. **Read Exact Spans (`holix_hydrate`):**
   - Hydrate using `ref: "holix://<repo>/<rel-path>#<anchor>"` (preferred across repos and self-heals on local edits) or `proj_id`.
   - Pass `discovery_mode: false` (`discovery_mode: true` fails closed with `DiscoveryModeBlocked`).
   - Supported anchors: `#b:<start>-<end>` (byte span), `#p:<page>` (0-based PDF page), `#t:<start_ms>-<end_ms>`, `#<symbol>`, and `@concept/<label>`.
5. **Persist Findings (`holix_annotate` & `holix_report`):**
   - Use `holix_annotate` to store local `Blackboard` notes and upward `ConceptLattice` links.
   - Use `holix_report` to write atomic Markdown notes (with quoted YAML frontmatter `id`, `target: "holix://..."`, `reported_from`, `status: "open" | "workaround" | "fixed"`) into a `readonly = false` DMZ mount (`holix dmz init <path>` + `holix mount dmz <path> --rw`). Writes to `readonly = true` mounts fail closed.

## Tool Reference

| Tool | Key Parameters | Purpose |
| :--- | :--- | :--- |
| `holix_ingest` | `path` | Index a file or directory root into `.holix/index.db`. |
| `holix_discover` | `query`, `max_token_budget`, `repo`, `include_mounts`, `ref` | Zero-disk-read discovery emitting `holix://` refs and compact notes. |
| `holix_unfold` | `query`, `requested_depth`, `max_token_budget`, `repo`, `include_mounts`, `ref` | Budget-capped deeper folded layers across local or mounted repos. |
| `holix_hydrate` | `ref` or `proj_id`, `repo`, `discovery_mode` (`false`), `max_bytes` | Lazy disk read of an exact verified span with `ref` self-healing. |
| `holix_annotate` | `summary`, `asset_id`, `concept_node_id`, `evidence_proj_ids` | Write validated notes or upward links to the local blackboard. |
| `holix_concepts` | `query`, `concept_node_id`, `repo`, `include_mounts`, `ref`, `limit` | Inspect full ConceptNode gists, upward edges, evidence IDs, and blackboard notes. |
| `holix_report` | `target`, `body`, `title`, `reported_from`, `status`, `repo`, `id` | Write and auto-ingest a DMZ Markdown report into a `--rw` mount. |

## Operating Rules

- **Prefer `ref` URIs over raw `proj_id`:** Portable `holix://` references survive local edits (`reindexed: true`) and resolve across mounted workspaces.
- **Keep discovery budgets tight:** Prefer `max_token_budget: 256` with a specific `query`.
- **Never write to upstream mounts:** Upstream crates are mounted read-only; target the `--rw` DMZ mount via `holix_report`.
