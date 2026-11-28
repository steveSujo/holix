use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use singular_core_verified::coords::{Coordinate, Modality};
use singular_core_verified::lattice::{EdgeRole, NodeRefCore};
use singular_core_verified::retrieval::{MetadataFilterCore, RetrievalQueryCore};
use singular_core_verified::tokens::TokenKind;
use singular_rs::blackboard::{retrieve_context_filtered, BlackboardEntry};
use singular_rs::hydrate::{hydrate_projection, DEFAULT_MAX_HYDRATE_BYTES};
use singular_rs::ingest::ingest_markdown_or_code;
use singular_rs::lattice_index::{ConceptLatticeIndex, ConceptNode};
use singular_rs::persist::{content_hash_64, load_snapshot, save_snapshot, IndexSnapshot};
use singular_rs::store::{AssetRecord, FoldedProjection, IndexStore};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

fn ok_resp(id: Value, result: Value) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: Some(result),
        error: None,
    }
}

fn err_resp(id: Value, code: i32, message: impl Into<String>) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.into(),
        }),
    }
}

pub(crate) fn collect_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let p = entry.path();
            if p.file_name().is_some_and(|n| {
                n == ".singular" || n == "target" || n == ".lake" || n == ".git" || n == "SingularGenerated"
            }) {
                continue;
            }
            collect_files(&p, out)?;
        }
    }
    Ok(())
}

/// Ingests one already-read file into `snap`, assigning `forced_asset_id` or a fresh ID.
pub(crate) fn ingest_single_file_into_snapshot(
    snap: &mut IndexSnapshot,
    file_path: &Path,
    forced_asset_id: Option<u64>,
    bytes: &[u8],
    mtime_ms: u64,
) -> Result<(), String> {
    let uri = file_path.to_string_lossy().replace('\\', "/");
    let hash = content_hash_64(bytes);
    let (mut store, _, _, mut next_proj_id) = snap.restore().map_err(|e| format!("{e:?}"))?;
    let next_asset_id = snap.assets.keys().copied().max().unwrap_or(0).saturating_add(1);
    let asset_id = forced_asset_id.unwrap_or(next_asset_id);

    let is_pdf = file_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    let new_ids = if is_pdf {
        store
            .register_asset(AssetRecord {
                asset_id,
                modality: Modality::Pdf,
                payload_len: bytes.len() as u64,
                uri: uri.clone(),
                mtime_ms,
            })
            .map_err(|e| format!("{e:?}"))?;
        let proj_id = next_proj_id;
        let kind = if singular_core_verified::pdf::pdf_bounds::has_pdf_header(bytes) {
            TokenKind::Semantic
        } else {
            TokenKind::OpaqueTransport
        };
        store
            .insert_projection(FoldedProjection {
                id: proj_id,
                asset_id,
                modality: Modality::Pdf,
                extractor_id: 2,
                coord: Coordinate::BinarySpan {
                    byte_offset: 0,
                    length: bytes.len() as u64,
                },
                layer_tokens: vec![16],
                kinds: vec![kind],
                label: format!(
                    "pdf:{} ({} bytes)",
                    file_path.file_name().and_then(|n| n.to_str()).unwrap_or("doc.pdf"),
                    bytes.len()
                ),
            })
            .map_err(|e| format!("{e:?}"))?;
        vec![proj_id]
    } else {
        let text = String::from_utf8_lossy(bytes);
        ingest_markdown_or_code(
            &mut store,
            asset_id,
            uri.clone(),
            Modality::Text,
            1,
            &text,
            &mut next_proj_id,
        )
        .map_err(|e| format!("{e:?}"))?
    };

    if let Some(mut asset) = store.asset(asset_id).cloned() {
        asset.mtime_ms = mtime_ms;
        snap.assets.insert(asset_id, (asset, hash));
    }
    for pid in new_ids {
        if let Some(proj) = store.projection(pid) {
            snap.projections.insert(pid, proj.clone());
        }
    }
    Ok(())
}

/// Ingests a file or directory into `snap`, skipping unchanged content hashes.
pub fn ingest_path_into_snapshot(snap: &mut IndexSnapshot, target: &Path) -> Result<(usize, usize), String> {
    if target.is_dir() {
        if let Ok(norm_root) = crate::registry::normalize_mount_path(target) {
            snap.roots.insert(norm_root);
        }
    }
    let mut files = Vec::new();
    collect_files(target, &mut files).map_err(|e| e.to_string())?;
    files.sort();

    let mut ingested = 0usize;
    let mut skipped = 0usize;

    for file_path in files {
        let uri = file_path.to_string_lossy().replace('\\', "/");
        let bytes = std::fs::read(&file_path).map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            continue;
        }
        let hash = content_hash_64(&bytes);
        let existing_id = snap
            .assets
            .values()
            .find(|(a, _)| a.uri == uri)
            .map(|(a, _)| a.asset_id);

        if let Some(aid) = existing_id {
            if snap.is_unchanged(aid, hash) {
                skipped += 1;
                continue;
            }
            snap.drop_asset(aid);
        }

        let mtime_ms = crate::sync::file_mtime_ms(&file_path);
        ingest_single_file_into_snapshot(snap, &file_path, existing_id, &bytes, mtime_ms)?;
        ingested += 1;
    }

    Ok((ingested, skipped))
}

fn load_or_default(db_path: &Path) -> Result<IndexSnapshot, String> {
    if db_path.exists() {
        load_snapshot(db_path).map_err(|e| format!("{e:?}"))
    } else {
        Ok(IndexSnapshot::default())
    }
}

type DbStamp = (Option<SystemTime>, Option<SystemTime>);

#[derive(Default)]
pub(crate) struct ServeCache {
    loaded: bool,
    stamp: Option<DbStamp>,
    pub(crate) last_sync: Option<Instant>,
    pub(crate) snap: IndexSnapshot,
    pub(crate) store: IndexStore,
    pub(crate) lattice: ConceptLatticeIndex,
}

fn db_stamp(db_path: &Path) -> DbStamp {
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    (mtime(db_path), mtime(&wal_path))
}

impl ServeCache {
    fn ensure_loaded(&mut self, db_path: &Path) -> Result<(), String> {
        let current = db_stamp(db_path);
        if self.loaded && self.stamp.as_ref() == Some(&current) {
            return Ok(());
        }
        let snap = load_or_default(db_path)?;
        let (store, lattice, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
        self.snap = snap;
        self.store = store;
        self.lattice = lattice;
        self.stamp = Some(current);
        self.loaded = true;
        Ok(())
    }

    pub(crate) fn refresh_after_save(&mut self, db_path: &Path) -> Result<(), String> {
        let (store, lattice, _, _) = self.snap.restore().map_err(|e| format!("{e:?}"))?;
        self.store = store;
        self.lattice = lattice;
        self.stamp = Some(db_stamp(db_path));
        self.loaded = true;
        Ok(())
    }
}

fn coord_to_json(coord: Coordinate) -> Value {
    match coord {
        Coordinate::TextRange { start_char, end_char } => {
            json!({ "kind": "text_range", "start_char": start_char, "end_char": end_char })
        }
        Coordinate::BinarySpan { byte_offset, length } => {
            json!({ "kind": "binary_span", "byte_offset": byte_offset, "length": length })
        }
        other => json!({ "debug": format!("{other:?}") }),
    }
}

fn projection_item_json(store: &IndexStore, p: &FoldedProjection, extra_unfolded: Option<Option<u32>>) -> Value {
    let uri = store.asset(p.asset_id).map(|a| a.uri.as_str()).unwrap_or("");
    let mut obj = json!({
        "proj_id": p.id,
        "asset_id": p.asset_id,
        "uri": uri,
        "coord": coord_to_json(p.coord),
        "label": p.label,
        "layers": p.layer_tokens,
    });
    if let Some(unfolded) = extra_unfolded {
        if let Some(map) = obj.as_object_mut() {
            map.insert("unfolded_tokens".to_string(), json!(unfolded));
        }
    }
    obj
}

pub(crate) fn handle_tool_call(
    db_path: &Path,
    cache: &mut ServeCache,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    match name {
        "singular_ingest" => {
            let target = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing path".to_string())?;
            cache.ensure_loaded(db_path)?;
            let (ingested, skipped) = ingest_path_into_snapshot(&mut cache.snap, Path::new(target))?;
            save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
            cache.refresh_after_save(db_path)?;
            Ok(json!({
                "ingested": ingested,
                "skipped": skipped,
                "assets": cache.snap.assets.len(),
                "projections": cache.snap.projections.len(),
            }))
        }
        "singular_discover" => {
            let budget = args
                .get("max_token_budget")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(512);
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let query = args.get("query").and_then(Value::as_str);
            cache.ensure_loaded(db_path)?;
            crate::sync::sync_dirty_assets(cache, db_path, Duration::from_millis(500))?;
            let bundle = retrieve_context_filtered(
                &cache.store,
                RetrievalQueryCore {
                    filter: MetadataFilterCore {
                        required_asset_id: asset_id,
                        required_modality: None,
                        required_extractor: None,
                    },
                    requested_depth: 1,
                    max_token_budget: budget,
                    discovery_mode: true,
                },
                64,
                query,
            )
            .ok_or_else(|| "budget packing failed".to_string())?;
            let intersections = cache.lattice.find_cross_document_intersections(&cache.store);
            let items: Vec<Value> = bundle
                .projections
                .iter()
                .map(|p| projection_item_json(&cache.store, p, None))
                .collect();
            Ok(json!({
                "raw_hydration_allowed": bundle.raw_hydration_allowed,
                "selected_count": bundle.summary.selected_count,
                "total_tokens": bundle.summary.total_tokens,
                "projections": items,
                "cross_document_intersections": intersections,
            }))
        }
        "singular_unfold" => {
            let depth = args
                .get("requested_depth")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(2);
            let budget = args
                .get("max_token_budget")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1024);
            let query = args.get("query").and_then(Value::as_str);
            cache.ensure_loaded(db_path)?;
            crate::sync::sync_dirty_assets(cache, db_path, Duration::from_millis(500))?;
            let bundle = retrieve_context_filtered(
                &cache.store,
                RetrievalQueryCore {
                    filter: MetadataFilterCore {
                        required_asset_id: args.get("asset_id").and_then(Value::as_u64),
                        required_modality: None,
                        required_extractor: None,
                    },
                    requested_depth: depth,
                    max_token_budget: budget,
                    discovery_mode: true,
                },
                64,
                query,
            )
            .ok_or_else(|| "unfold budget failed".to_string())?;
            let items: Vec<Value> = bundle
                .projections
                .iter()
                .map(|p| projection_item_json(&cache.store, p, Some(p.unfolded_tokens(depth as usize))))
                .collect();
            Ok(json!({
                "selected_count": bundle.summary.selected_count,
                "total_tokens": bundle.summary.total_tokens,
                "projections": items,
            }))
        }
        "singular_hydrate" => {
            let proj_id = args
                .get("proj_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "missing proj_id".to_string())?;
            let discovery_mode = args
                .get("discovery_mode")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_bytes = args
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MAX_HYDRATE_BYTES);
            cache.ensure_loaded(db_path)?;
            let target_asset_id = cache
                .store
                .projection(proj_id)
                .map(|p| p.asset_id)
                .ok_or_else(|| "unknown proj_id".to_string())?;
            if crate::sync::sync_single_asset(cache, db_path, target_asset_id)? {
                return Err(format!(
                    "StaleProjectionReindexed: asset {target_asset_id} changed on disk and was re-indexed; re-run singular_discover"
                ));
            }
            let proj = cache
                .store
                .projection(proj_id)
                .ok_or_else(|| "unknown proj_id".to_string())?;
            let expected_hash = cache.snap.assets.get(&proj.asset_id).map(|(_, h)| *h);
            let bytes = hydrate_projection(&cache.store, proj_id, discovery_mode, max_bytes, expected_hash)
                .map_err(|e| format!("{e:?}"))?;
            Ok(json!({
                "proj_id": proj_id,
                "byte_len": bytes.len(),
                "text": String::from_utf8_lossy(&bytes),
            }))
        }
        "singular_annotate" => {
            let author = args
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or("agent")
                .to_string();
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing summary".to_string())?
                .to_string();
            let concept_node_id = args
                .get("concept_node_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let evidence_proj_ids: Vec<u32> = args
                .get("evidence_proj_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();

            cache.ensure_loaded(db_path)?;
            if let Some(cid) = concept_node_id {
                let rank = args
                    .get("concept_rank")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(1);
                let label = args
                    .get("concept_label")
                    .and_then(Value::as_str)
                    .unwrap_or("Concept")
                    .to_string();
                let gist = args
                    .get("concept_gist")
                    .and_then(Value::as_str)
                    .unwrap_or(&summary)
                    .to_string();
                cache.snap.concept_nodes.entry(cid).or_insert((
                    ConceptNode {
                        node_id: cid,
                        rank,
                        label,
                    },
                    gist,
                ));
                for &pid in &evidence_proj_ids {
                    let is_opaque = cache
                        .snap
                        .projections
                        .get(&pid)
                        .map(|p| p.is_only_opaque())
                        .unwrap_or(true);
                    cache.snap.edges.push((
                        NodeRefCore::Projection {
                            proj_id: pid,
                            is_only_opaque: is_opaque,
                        },
                        cid,
                        EdgeRole::Evidences,
                    ));
                }
            }
            cache.snap.blackboard.push(BlackboardEntry {
                author,
                concept_node_id,
                asset_id,
                summary,
                evidence_proj_ids,
            });
            save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
            cache.refresh_after_save(db_path)?;
            Ok(json!({
                "blackboard_len": cache.snap.blackboard.len(),
                "edges_len": cache.snap.edges.len(),
            }))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "singular_ingest",
                "description": "Ingest a file or directory into .singular/index.db",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File or directory path to ingest" }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "singular_discover",
                "description": "Context-lean discovery over Fold Layer 1 without raw hydration",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Optional case-insensitive substring filter over asset URI and projection label" },
                        "max_token_budget": { "type": "integer", "minimum": 1, "description": "Maximum token budget for packed Fold Layer 1 results (default 512)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional asset_id filter" }
                    },
                    "required": []
                }
            },
            {
                "name": "singular_unfold",
                "description": "Unfold deeper token layers within max_token_budget",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "requested_depth": { "type": "integer", "minimum": 1, "description": "Number of folded token layers to unfold (default 2)" },
                        "max_token_budget": { "type": "integer", "minimum": 1, "description": "Maximum token budget across unfolded results (default 1024)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional asset_id filter" },
                        "query": { "type": "string", "description": "Optional case-insensitive substring filter over asset URI and projection label" }
                    },
                    "required": []
                }
            },
            {
                "name": "singular_hydrate",
                "description": "Lazily hydrate an exact source span from disk",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "proj_id": { "type": "integer", "minimum": 1, "description": "1-based projection ID to hydrate" },
                        "discovery_mode": { "type": "boolean", "description": "When true, fails closed with DiscoveryModeBlocked (default false)" },
                        "max_bytes": { "type": "integer", "minimum": 1, "description": "Maximum byte cap for disk read" }
                    },
                    "required": ["proj_id"]
                }
            },
            {
                "name": "singular_annotate",
                "description": "Append Blackboard notes or validated ConceptLattice edges",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "Observation or hypothesis summary" },
                        "author": { "type": "string", "description": "Author identifier (default agent)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional related asset_id" },
                        "concept_node_id": { "type": "integer", "minimum": 1, "description": "Optional ConceptNode ID to create or link" },
                        "concept_rank": { "type": "integer", "minimum": 1, "description": "ConceptNode rank for acyclic ordering" },
                        "concept_label": { "type": "string", "description": "ConceptNode label" },
                        "concept_gist": { "type": "string", "description": "ConceptNode gist (defaults to summary)" },
                        "evidence_proj_ids": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1 },
                            "description": "Projection IDs evidencing the concept node"
                        }
                    },
                    "required": ["summary"]
                }
            }
        ]
    })
}

/// Runs the newline-delimited MCP `2026-07-28` JSON-RPC 2.0 stdio loop, flushing after every response.
pub fn run_stdio_loop<R: BufRead, W: Write>(
    db_path: &Path,
    reader: R,
    mut writer: W,
) -> std::io::Result<()> {
    let mut cache = ServeCache::default();
    for line_res in reader.lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = err_resp(Value::Null, -32700, format!("parse error: {e}"));
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
        };
        let Some(id) = req.id else {
            // Notification; no response expected.
            continue;
        };

        let resp = match req.method.as_str() {
            "initialize" => ok_resp(
                id,
                json!({
                    "protocolVersion": "2026-07-28",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "singular", "version": env!("CARGO_PKG_VERSION") }
                }),
            ),
            "tools/list" => ok_resp(id, tools_list_json()),
            "tools/call" => {
                let tool_name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tool_args = req.params.get("arguments").unwrap_or(&Value::Null);
                match handle_tool_call(db_path, &mut cache, tool_name, tool_args) {
                    Ok(val) => ok_resp(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": val.to_string() }]
                        }),
                    ),
                    Err(msg) => err_resp(id, -32602, msg),
                }
            }
            other => err_resp(id, -32601, format!("method not found: {other}")),
        };

        serde_json::to_writer(&mut writer, &resp)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}
