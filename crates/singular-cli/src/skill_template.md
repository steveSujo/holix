---
name: singular
description: Use Singular's index-only MCP tools to search, progressively unfold, lazily hydrate, annotate, and report cross-repo issues within strict token budgets.
version: {version}
---

# Singular Tooling Skill (v{version})

Singular is an index-only context engine (`.singular/index.db`) with federated read-only mounts and a read-write Global DMZ. It stores structural coordinates, folded token layers, concept links, and portable `singular://` URIs without duplicating raw files.

## Core Workflow (Progressive Disclosure)

Follow this order on any workspace or mounted dependency:

1. **Passive Delta Sync & Ingest (`singular_ingest`):**
   - `singular_discover`, `singular_unfold`, and `singular_hydrate` automatically re-index changed local files on read.
   - Run `singular_ingest` explicitly only when adding a brand-new root directory.
2. **Search Without Reading Disk (`singular_discover`):**
   - Start here instead of grepping or opening whole files.
   - Pass `query` and a tight `max_token_budget` (`256` to `512`), plus optional `repo` or `include_mounts: true` to search mounted upstream crates and DMZ notes.
   - Returns `proj_id`, `repo`, `ref` (`singular://<repo>/<rel-path>#<anchor>`), `uri`, `coord`, `label`, `layers`, and compact `concepts` / `blackboard` notes.
3. **Expand Context Within Budget (`singular_unfold`):**
   - When `label` alone is insufficient, call `singular_unfold` with `query`, `ref`, or `asset_id` plus `requested_depth` (`1`, `2`, ...) and `max_token_budget`.
4. **Read Exact Spans (`singular_hydrate`):**
   - Hydrate using `ref: "singular://<repo>/<rel-path>#<anchor>"` (preferred across repos and self-heals on local edits) or `proj_id`.
   - Pass `discovery_mode: false` (`discovery_mode: true` fails closed with `DiscoveryModeBlocked`).
   - Supported anchors: `#b:<start>-<end>` (byte span), `#p:<page>` (0-based PDF page), `#t:<start_ms>-<end_ms>`, `#<symbol>`, and `@concept/<label>`.
5. **Persist Findings (`singular_annotate` & `singular_report`):**
   - Use `singular_annotate` to store local `Blackboard` notes and upward `ConceptLattice` links.
   - Use `singular_report` to write atomic Markdown notes (with quoted YAML frontmatter `id`, `target: "singular://..."`, `reported_from`, `status: "open" | "workaround" | "fixed"`) into a `readonly = false` DMZ mount (`singular dmz init <path>` + `singular mount dmz <path> --rw`). Writes to `readonly = true` mounts fail closed.

## Tool Reference

| Tool | Key Parameters | Purpose |
| :--- | :--- | :--- |
| `singular_ingest` | `path` | Index a file or directory root into `.singular/index.db`. |
| `singular_discover` | `query`, `max_token_budget`, `repo`, `include_mounts`, `ref` | Zero-disk-read discovery emitting `singular://` refs and compact notes. |
| `singular_unfold` | `query`, `requested_depth`, `max_token_budget`, `repo`, `include_mounts`, `ref` | Budget-capped deeper folded layers across local or mounted repos. |
| `singular_hydrate` | `ref` or `proj_id`, `repo`, `discovery_mode` (`false`), `max_bytes` | Lazy disk read of an exact verified span with `ref` self-healing. |
| `singular_annotate` | `summary`, `asset_id`, `concept_node_id`, `evidence_proj_ids` | Write validated notes or upward links to the local blackboard. |
| `singular_concepts` | `query`, `concept_node_id`, `repo`, `include_mounts`, `ref`, `limit` | Inspect full ConceptNode gists, upward edges, evidence IDs, and blackboard notes. |
| `singular_report` | `target`, `body`, `title`, `reported_from`, `status`, `repo`, `id` | Write and auto-ingest a DMZ Markdown report into a `--rw` mount. |

## Operating Rules

- **Prefer `ref` URIs over raw `proj_id`:** Portable `singular://` references survive local edits (`reindexed: true`) and resolve across mounted workspaces.
- **Keep discovery budgets tight:** Prefer `max_token_budget: 256` with a specific `query`.
- **Never write to upstream mounts:** Upstream crates are mounted read-only; target the `--rw` DMZ mount via `singular_report`.
