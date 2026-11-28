use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use singular_core_verified::coords::{Coordinate, Modality};
use singular_core_verified::lattice::{EdgeRole, NodeRefCore};
use singular_core_verified::retrieval::{MetadataFilterCore, RetrievalQueryCore};
use singular_core_verified::tokens::TokenKind;
use singular_rs::blackboard::{retrieve_context, BlackboardEntry};
use singular_rs::hydrate::{hydrate_projection, DEFAULT_MAX_HYDRATE_BYTES};
use singular_rs::ingest::ingest_markdown_or_code;
use singular_rs::lattice_index::ConceptNode;
use singular_rs::persist::{content_hash_64, load_snapshot, save_snapshot, IndexSnapshot};
use singular_rs::store::{AssetRecord, FoldedProjection};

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

fn collect_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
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

/// Ingests a file or directory into `snap`, skipping unchanged content hashes.
pub fn ingest_path_into_snapshot(snap: &mut IndexSnapshot, target: &Path) -> Result<(usize, usize), String> {
    let mut files = Vec::new();
    collect_files(target, &mut files).map_err(|e| e.to_string())?;
    files.sort();

    let (mut store, _, _, mut next_proj_id) = snap.restore().map_err(|e| format!("{e:?}"))?;
    let mut next_asset_id = snap.assets.keys().copied().max().unwrap_or(0).saturating_add(1);
    let mut ingested = 0usize;
    let mut skipped = 0usize;

    for file_path in files {
        let uri = file_path.to_string_lossy().into_owned();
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
            let (rebuilt_store, _, _, np) = snap.restore().map_err(|e| format!("{e:?}"))?;
            store = rebuilt_store;
            next_proj_id = np;
        }

        let asset_id = existing_id.unwrap_or_else(|| {
            let id = next_asset_id;
            next_asset_id = next_asset_id.saturating_add(1);
            id
        });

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
                })
                .map_err(|e| format!("{e:?}"))?;
            let proj_id = next_proj_id;
            next_proj_id = next_proj_id.saturating_add(1);
            let kind = if singular_core_verified::pdf::pdf_bounds::has_pdf_header(&bytes) {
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
                })
                .map_err(|e| format!("{e:?}"))?;
            vec![proj_id]
        } else {
            let text = String::from_utf8_lossy(&bytes);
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

        if let Some(asset) = store.asset(asset_id) {
            snap.assets.insert(asset_id, (asset.clone(), hash));
        }
        for pid in new_ids {
            if let Some(proj) = store.projection(pid) {
                snap.projections.insert(pid, proj.clone());
            }
        }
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

fn handle_tool_call(db_path: &Path, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "singular_ingest" => {
            let target = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing path".to_string())?;
            let mut snap = load_or_default(db_path)?;
            let (ingested, skipped) = ingest_path_into_snapshot(&mut snap, Path::new(target))?;
            save_snapshot(db_path, &snap).map_err(|e| format!("{e:?}"))?;
            Ok(json!({ "ingested": ingested, "skipped": skipped, "assets": snap.assets.len(), "projections": snap.projections.len() }))
        }
        "singular_discover" => {
            let budget = args
                .get("max_token_budget")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(512);
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let snap = load_or_default(db_path)?;
            let (store, lattice, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
            let bundle = retrieve_context(
                &store,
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
            )
            .ok_or_else(|| "budget packing failed".to_string())?;
            let intersections = lattice.find_cross_document_intersections(&store);
            let items: Vec<Value> = bundle
                .projections
                .iter()
                .map(|p| json!({ "proj_id": p.id, "asset_id": p.asset_id, "layers": p.layer_tokens }))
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
            let snap = load_or_default(db_path)?;
            let (store, _, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
            let bundle = retrieve_context(
                &store,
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
            )
            .ok_or_else(|| "unfold budget failed".to_string())?;
            let items: Vec<Value> = bundle
                .projections
                .iter()
                .map(|p| json!({ "proj_id": p.id, "asset_id": p.asset_id, "unfolded_tokens": p.unfolded_tokens(depth as usize) }))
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
            let max_bytes = args
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MAX_HYDRATE_BYTES);
            let snap = load_or_default(db_path)?;
            let (store, _, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
            let proj = store
                .projection(proj_id)
                .ok_or_else(|| "unknown proj_id".to_string())?;
            let expected_hash = snap.assets.get(&proj.asset_id).map(|(_, h)| *h);
            let bytes = hydrate_projection(&store, proj_id, false, max_bytes, expected_hash)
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

            let mut snap = load_or_default(db_path)?;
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
                snap.concept_nodes.entry(cid).or_insert((
                    ConceptNode {
                        node_id: cid,
                        rank,
                        label,
                    },
                    gist,
                ));
                for &pid in &evidence_proj_ids {
                    let is_opaque = snap
                        .projections
                        .get(&pid)
                        .map(|p| p.is_only_opaque())
                        .unwrap_or(true);
                    snap.edges.push((
                        NodeRefCore::Projection {
                            proj_id: pid,
                            is_only_opaque: is_opaque,
                        },
                        cid,
                        EdgeRole::Evidences,
                    ));
                }
            }
            snap.blackboard.push(BlackboardEntry {
                author,
                concept_node_id,
                asset_id,
                summary,
                evidence_proj_ids,
            });
            snap.restore().map_err(|e| format!("{e:?}"))?;
            save_snapshot(db_path, &snap).map_err(|e| format!("{e:?}"))?;
            Ok(json!({ "blackboard_len": snap.blackboard.len(), "edges_len": snap.edges.len() }))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

/// Runs the newline-delimited MCP `2026-07-28` JSON-RPC 2.0 stdio loop, flushing after every response.
pub fn run_stdio_loop<R: BufRead, W: Write>(
    db_path: &Path,
    reader: R,
    mut writer: W,
) -> std::io::Result<()> {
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
            "tools/list" => ok_resp(
                id,
                json!({
                    "tools": [
                        { "name": "singular_ingest", "description": "Ingest a file or directory into .singular/index.db" },
                        { "name": "singular_discover", "description": "Context-lean discovery over Fold Layer 1 without raw hydration" },
                        { "name": "singular_unfold", "description": "Unfold deeper token layers within max_token_budget" },
                        { "name": "singular_hydrate", "description": "Lazily hydrate an exact source span from disk" },
                        { "name": "singular_annotate", "description": "Append Blackboard notes or validated ConceptLattice edges" }
                    ]
                }),
            ),
            "tools/call" => {
                let tool_name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tool_args = req.params.get("arguments").unwrap_or(&Value::Null);
                match handle_tool_call(db_path, tool_name, tool_args) {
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
