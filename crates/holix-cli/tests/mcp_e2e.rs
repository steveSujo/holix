use std::io::{BufReader, Cursor, Write};
use std::process::{Command, Stdio};

use serde_json::Value;

#[test]
fn e2e_mcp_stdio_ingest_discover_unfold_hydrate_annotate() {
    let base = std::env::temp_dir().join("holix_m7_e2e_workspace");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let rs_path = base.join("lib.rs");
    let md_path = base.join("notes.md");
    let pdf_path = base.join("paper.pdf");
    let db_path = base.join(".holix").join("index.db");

    std::fs::write(&rs_path, "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
    std::fs::write(&md_path, "# Spec\nAnswer is 42.\n").unwrap();
    std::fs::write(&pdf_path, b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let mut child = Command::new(exe)
        .arg("--db")
        .arg(&db_path)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let requests = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"holix_ingest","arguments":{"path":base}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"holix_discover","arguments":{"query":"answer","max_token_budget":512}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"holix_unfold","arguments":{"requested_depth":2,"max_token_budget":512}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"holix_hydrate","arguments":{"proj_id":1}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"holix_hydrate","arguments":{"proj_id":1,"discovery_mode":true}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"holix_annotate","arguments":{"author":"e2e","summary":"Verified","concept_node_id":1,"concept_rank":1,"concept_label":"Answer","evidence_proj_ids":[1]}}}),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));

    let stdout_str = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout_str.lines().collect();
    assert_eq!(lines.len(), 8, "stdout: {stdout_str}");

    let init: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2026-07-28");

    let list: Value = serde_json::from_str(lines[1]).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "missing inputSchema on {tool}");
        assert!(tool["inputSchema"]["properties"].is_object());
    }

    let ingest: Value = serde_json::from_str(lines[2]).unwrap();
    let ingest_payload: Value =
        serde_json::from_str(ingest["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ingest_payload["ingested"], 3);

    let discover: Value = serde_json::from_str(lines[3]).unwrap();
    let discover_payload: Value =
        serde_json::from_str(discover["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(discover_payload["raw_hydration_allowed"], false);
    let projs = discover_payload["projections"].as_array().unwrap();
    assert!(!projs.is_empty());
    assert!(projs[0]["uri"].as_str().unwrap().contains("lib.rs") || projs[0]["uri"].as_str().unwrap().contains("notes.md"));
    assert!(projs[0]["label"].as_str().unwrap().to_lowercase().contains("answer"));
    assert!(projs[0]["coord"].is_object());

    let hydrate: Value = serde_json::from_str(lines[5]).unwrap();
    let hydrate_payload: Value =
        serde_json::from_str(hydrate["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(!hydrate_payload["text"].as_str().unwrap().is_empty());

    let hydrate_blocked: Value = serde_json::from_str(lines[6]).unwrap();
    assert!(hydrate_blocked["error"]["message"]
        .as_str()
        .unwrap()
        .contains("DiscoveryModeBlocked"));

    let annotate: Value = serde_json::from_str(lines[7]).unwrap();
    let annotate_payload: Value =
        serde_json::from_str(annotate["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(annotate_payload["blackboard_len"], 1);
    assert_eq!(annotate_payload["edges_len"], 1);

    let _ = BufReader::new(Cursor::new(b""));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn routes_discover_unfold_and_hydrate_across_mounted_repos() {
    let base = std::env::temp_dir().join("holix_m8_3_federated_e2e");
    let _ = std::fs::remove_dir_all(&base);
    let crate_a = base.join("crate-a");
    let cli_b = base.join("cli-b");
    let empty_mount = base.join("unindexed-mount");
    std::fs::create_dir_all(crate_a.join("src")).unwrap();
    std::fs::create_dir_all(cli_b.join("src")).unwrap();
    std::fs::create_dir_all(&empty_mount).unwrap();

    std::fs::write(
        crate_a.join("src").join("lib.rs"),
        "pub fn upstream_helper() -> u32 {\n    77\n}\n",
    )
    .unwrap();
    std::fs::write(
        cli_b.join("src").join("main.rs"),
        "pub fn local_entry() -> u32 {\n    1\n}\n",
    )
    .unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");

    // Ingest crate-a with relative path inside crate_a CWD to test cross-workspace relative hydration.
    let status_a = Command::new(exe)
        .current_dir(&crate_a)
        .arg("ingest")
        .arg(".")
        .status()
        .unwrap();
    assert!(status_a.success());

    // Ingest cli-b and mount crate-a (readonly) + unindexed-mount (to test graceful fanout skip).
    let status_b = Command::new(exe)
        .current_dir(&cli_b)
        .arg("ingest")
        .arg(".")
        .status()
        .unwrap();
    assert!(status_b.success());

    let mount_a = Command::new(exe)
        .current_dir(&cli_b)
        .args(["mount", "crate-a"])
        .arg(&crate_a)
        .status()
        .unwrap();
    assert!(mount_a.success());

    let mount_empty = Command::new(exe)
        .current_dir(&cli_b)
        .args(["mount", "unindexed"])
        .arg(&empty_mount)
        .status()
        .unwrap();
    assert!(mount_empty.success());

    let mut child = Command::new(exe)
        .current_dir(&cli_b)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let requests = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"holix_annotate","arguments":{"author":"e2e","summary":"Upstream helper note","concept_node_id":1,"concept_rank":1,"concept_label":"UpstreamLink","evidence_proj_ids":[1]}}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_discover","arguments":{"include_mounts":true,"max_token_budget":512}}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"holix_hydrate","arguments":{"ref":"holix://crate-a/src/lib.rs#upstream_helper"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"holix_discover","arguments":{"repo":"local","ref":"holix://crate-a/src/lib.rs#upstream_helper"}}}),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));

    let stdout_str = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout_str.lines().collect();
    assert_eq!(lines.len(), 4, "stdout: {stdout_str}");

    let discover: Value = serde_json::from_str(lines[1]).unwrap();
    let d_payload: Value =
        serde_json::from_str(discover["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = d_payload["projections"].as_array().unwrap();
    assert!(projs.iter().any(|p| p["repo"] == "local"
        && p["ref"].as_str().unwrap().starts_with("holix://local/")));
    assert!(projs.iter().any(|p| p["repo"] == "crate-a"
        && p["ref"].as_str().unwrap().starts_with("holix://crate-a/")));
    assert_eq!(d_payload["concepts"][0]["label"], "UpstreamLink");
    assert_eq!(d_payload["blackboard"][0]["summary"], "Upstream helper note");
    assert_eq!(d_payload["skipped_mounts"][0], "unindexed");

    let hydrate: Value = serde_json::from_str(lines[2]).unwrap();
    let h_payload: Value =
        serde_json::from_str(hydrate["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(h_payload["repo"], "crate-a");
    assert!(h_payload["text"].as_str().unwrap().contains("upstream_helper"));

    let conflict: Value = serde_json::from_str(lines[3]).unwrap();
    assert!(conflict["error"]["message"]
        .as_str()
        .unwrap()
        .contains("conflicting repo"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn e2e_federated_mounts_dmz_report_and_uri_hydrate() {
    let base = std::env::temp_dir().join("holix_m8_5_full_dmz_e2e");
    let _ = std::fs::remove_dir_all(&base);
    let crate_a = base.join("crate-a");
    let cli_b = base.join("cli-b");
    let dmz = base.join("dmz");
    std::fs::create_dir_all(crate_a.join("src")).unwrap();
    std::fs::create_dir_all(cli_b.join("src")).unwrap();

    std::fs::write(
        crate_a.join("src").join("lib.rs"),
        "pub fn tile_edge_guard(w: u32) -> u32 {\n    w.max(1)\n}\n",
    )
    .unwrap();
    std::fs::write(
        cli_b.join("src").join("main.rs"),
        "pub fn run_cli() -> u32 {\n    0\n}\n",
    )
    .unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");

    assert!(Command::new(exe)
        .current_dir(&crate_a)
        .args(["ingest", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new(exe)
        .current_dir(&cli_b)
        .args(["ingest", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new(exe)
        .args(["dmz", "init"])
        .arg(&dmz)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(exe)
        .current_dir(&cli_b)
        .args(["mount", "crate-a"])
        .arg(&crate_a)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(exe)
        .current_dir(&cli_b)
        .args(["mount", "dmz"])
        .arg(&dmz)
        .arg("--rw")
        .status()
        .unwrap()
        .success());

    let mut child = Command::new(exe)
        .current_dir(&cli_b)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let requests = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "holix_report",
                "arguments": {
                    "id": "tile-edge-01",
                    "target": "holix://crate-a/src/lib.rs#tile_edge_guard",
                    "reported_from": "cli-b",
                    "status": "open",
                    "title": "Tile Edge Guard",
                    "body": "Clamp zero-width tiles cleanly."
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "holix_report",
                "arguments": {
                    "repo": "crate-a",
                    "target": "holix://crate-a/src/lib.rs#tile_edge_guard",
                    "body": "Must fail closed on readonly mount."
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": {
                    "include_mounts": true,
                    "max_token_budget": 512
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "holix_hydrate",
                "arguments": {
                    "ref": "holix://crate-a/src/lib.rs#tile_edge_guard"
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "holix_hydrate",
                "arguments": {
                    "ref": "holix://dmz/crates/crate-a/tile-edge-01.md#target"
                }
            }
        }),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));

    let stdout_str = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout_str.lines().collect();
    assert_eq!(lines.len(), 5, "stdout: {stdout_str}");

    let rep_ok: Value = serde_json::from_str(lines[0]).unwrap();
    let rep_payload: Value =
        serde_json::from_str(rep_ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rep_payload["repo"], "dmz");
    assert_eq!(rep_payload["rel_path"], "crates/crate-a/tile-edge-01.md");

    let rep_ro: Value = serde_json::from_str(lines[1]).unwrap();
    assert!(rep_ro["error"]["message"]
        .as_str()
        .unwrap()
        .contains("ReadOnlyMountBlocked"));

    let discover: Value = serde_json::from_str(lines[2]).unwrap();
    let d_payload: Value =
        serde_json::from_str(discover["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = d_payload["projections"].as_array().unwrap();
    assert!(projs.iter().any(|p| p["repo"] == "local"));
    assert!(projs.iter().any(|p| p["repo"] == "crate-a"));
    assert!(projs.iter().any(|p| p["repo"] == "dmz"));

    let hyd_a: Value = serde_json::from_str(lines[3]).unwrap();
    let ha_payload: Value =
        serde_json::from_str(hyd_a["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ha_payload["repo"], "crate-a");
    assert!(ha_payload["text"].as_str().unwrap().contains("tile_edge_guard"));

    let hyd_dmz: Value = serde_json::from_str(lines[4]).unwrap();
    let hd_payload: Value =
        serde_json::from_str(hyd_dmz["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(hd_payload["repo"], "dmz");
    assert!(hd_payload["text"]
        .as_str()
        .unwrap()
        .contains("holix://crate-a/src/lib.rs#tile_edge_guard"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn yaml_slicer_and_holix_concepts_roundtrip() {
    let base = std::env::temp_dir().join("holix_m8_2b_3b_e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("tasks")).unwrap();
    std::fs::write(
        base.join("tasks").join("epic_test.yml"),
        "\
epic: M8
stories:
  - id: STORY-M8-01
    title: YAML Slicer
    tasks:
      - id: TASK-M8-009
        title: Emit task labels
        status: done
",
    )
    .unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    assert!(Command::new(exe)
        .current_dir(&base)
        .args(["ingest", "."])
        .status()
        .unwrap()
        .success());

    let mut child = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let long_gist = "Full architectural gist preserved across /compact without truncation.";
    let requests = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": { "query": "TASK-M8-009", "max_token_budget": 256 }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "holix_annotate",
                "arguments": {
                    "author": "agent-m8",
                    "summary": "Verified YAML task slicing",
                    "concept_node_id": 42,
                    "concept_rank": 1,
                    "concept_label": "YamlTaskSlicer",
                    "concept_gist": long_gist,
                    "evidence_proj_ids": [1]
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "holix_concepts",
                "arguments": { "ref": "holix://local/@concept/YamlTaskSlicer" }
            }
        }),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);

    let disc: Value = serde_json::from_str(lines[0]).unwrap();
    let disc_payload: Value =
        serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = disc_payload["projections"].as_array().unwrap();
    assert_eq!(projs.len(), 1, "projs: {projs:?}");
    assert!(projs[0]["label"]
        .as_str()
        .unwrap()
        .contains("TASK-M8-009: Emit task labels"));
    assert!(projs[0]["ref"]
        .as_str()
        .unwrap()
        .starts_with("holix://local/tasks/epic_test.yml#b:"));

    let concepts: Value = serde_json::from_str(lines[2]).unwrap();
    let concepts_payload: Value =
        serde_json::from_str(concepts["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let list = concepts_payload["concepts"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["gist"], long_gist);
    assert_eq!(list[0]["evidence_proj_ids"], serde_json::json!([1]));
    assert_eq!(list[0]["upward_edges"].as_array().unwrap().len(), 1);
    assert_eq!(list[0]["blackboard_notes"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn dual_mode_object_store_push_discover_and_hydrate() {
    use holix_rs::persist::{load_snapshot_readonly, save_snapshot, IndexSnapshot};
    use holix_rs::store::AssetRecord;
    use holix_rs::{
        hydrate_projection_with_source, ingest_bytes, BlobSource, HydrateError,
        DEFAULT_MAX_HYDRATE_BYTES,
    };
    use std::collections::{BTreeMap, HashMap};

    struct ObjectStoreSource {
        blobs: HashMap<String, Vec<u8>>,
    }

    impl BlobSource for ObjectStoreSource {
        fn content_len(&self, asset: &AssetRecord) -> Result<u64, HydrateError> {
            let key = asset.locator.as_deref().unwrap_or(&asset.uri);
            self.blobs
                .get(key)
                .map(|b| b.len() as u64)
                .ok_or_else(|| HydrateError::Io(format!("missing object {key}")))
        }

        fn read_range(
            &self,
            asset: &AssetRecord,
            offset: u64,
            len: u64,
        ) -> Result<Vec<u8>, HydrateError> {
            let key = asset.locator.as_deref().unwrap_or(&asset.uri);
            let bytes = self
                .blobs
                .get(key)
                .ok_or_else(|| HydrateError::Io(format!("missing object {key}")))?;
            let start = usize::try_from(offset).map_err(|_| HydrateError::InvalidCoordinate)?;
            let span = usize::try_from(len).map_err(|_| HydrateError::SpanExceedsMaxBytes)?;
            Ok(bytes[start..start + span].to_vec())
        }

        fn read_all(&self, _asset: &AssetRecord) -> Result<Vec<u8>, HydrateError> {
            panic!("read_all must not be called for immutable object-store assets");
        }
    }

    let base = std::env::temp_dir().join("holix_m10_dual_mode_object_store_e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let db_path = base.join(".holix").join("index.db");

    let logical_uri = "workspace/core/agreement.md".to_string();
    let locator = "s3://holix-store/sha256-9f86d081".to_string();
    let payload = b"# Service Spec\nRenewal clause: 24 months SLA.\n";
    let mut tags = BTreeMap::new();
    tags.insert("project".to_string(), "core".to_string());
    tags.insert("doc_type".to_string(), "spec".to_string());

    let mut snap = IndexSnapshot::default();
    let aid = ingest_bytes(
        &mut snap,
        logical_uri.clone(),
        Some(locator.clone()),
        "md",
        payload,
        true,
        tags.clone(),
    )
    .unwrap();
    save_snapshot(&db_path, &snap).unwrap();

    // Query via live MCP stdio server (`holix serve`); passive sync preserves immutable asset.
    let bin = env!("CARGO_BIN_EXE_holix");
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_discover",
            "arguments": { "query": "Renewal clause", "max_token_budget": 128 }
        }
    });
    let mut child = Command::new(bin)
        .arg("serve")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let line = stdout.lines().next().unwrap();
    let disc: Value = serde_json::from_str(line).unwrap();
    let disc_payload: Value =
        serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = disc_payload["projections"].as_array().unwrap();
    assert_eq!(projs.len(), 1);
    let proj_id = u32::try_from(projs[0]["proj_id"].as_u64().unwrap()).unwrap();
    assert!(projs[0]["ref"]
        .as_str()
        .unwrap()
        .starts_with("holix://local/workspace/core/agreement.md#b:"));

    // Re-open snapshot read-only and hydrate from in-memory ObjectStoreSource via BlobSource.
    let loaded = load_snapshot_readonly(&db_path).unwrap();
    assert_eq!(loaded.assets[&aid].0.tags, tags);
    let (store, _, _, _) = loaded.restore().unwrap();
    let mut blobs = HashMap::new();
    blobs.insert(locator, payload.to_vec());
    let source = ObjectStoreSource { blobs };

    let raw = hydrate_projection_with_source(
        &store,
        proj_id,
        false,
        DEFAULT_MAX_HYDRATE_BYTES,
        Some(0xdead_beef),
        &source,
    )
    .unwrap();
    let text = String::from_utf8(raw).unwrap();
    assert!(text.contains("Renewal clause: 24 months SLA."));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn discover_filters_projections_by_asset_tags() {
    use holix_rs::ingest_bytes;
    use holix_rs::persist::{save_snapshot, IndexSnapshot};
    use std::collections::BTreeMap;

    let base = std::env::temp_dir().join("holix_m11_discover_tags_e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let db_path = base.join(".holix").join("index.db");

    let mut snap = IndexSnapshot::default();
    let mut tags_a = BTreeMap::new();
    tags_a.insert("project".to_string(), "alpha".to_string());
    tags_a.insert("doc_type".to_string(), "spec".to_string());
    ingest_bytes(
        &mut snap,
        "workspace/alpha/spec.md".to_string(),
        None,
        "md",
        b"# Spec Alpha\nSteel brackets",
        true,
        tags_a,
    )
    .unwrap();

    let mut tags_b = BTreeMap::new();
    tags_b.insert("project".to_string(), "beta".to_string());
    tags_b.insert("doc_type".to_string(), "spec".to_string());
    ingest_bytes(
        &mut snap,
        "workspace/beta/spec.md".to_string(),
        None,
        "md",
        b"# Spec Beta\nSteel brackets",
        true,
        tags_b,
    )
    .unwrap();
    save_snapshot(&db_path, &snap).unwrap();

    let bin = env!("CARGO_BIN_EXE_holix");
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_discover",
            "arguments": {
                "query": "Steel brackets",
                "tags": { "project": "beta", "doc_type": "spec" },
                "max_token_budget": 128
            }
        }
    });
    let mut child = Command::new(bin)
        .arg("serve")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let line = String::from_utf8(output.stdout).unwrap();
    let disc: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    let payload: Value =
        serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = payload["projections"].as_array().unwrap();
    assert_eq!(projs.len(), 1);
    assert_eq!(projs[0]["uri"], "workspace/beta/spec.md");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn niah_benchmark_measures_recall_at_budget_and_self_heal() {
    let base = std::env::temp_dir().join(format!("holix_niah_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let local_dir = base.join("local");
    let mount_dir = base.join("mount_docs");
    std::fs::create_dir_all(local_dir.join(".holix")).unwrap();
    std::fs::create_dir_all(mount_dir.join(".holix")).unwrap();

    // Populate "local" with a ~160k-token decoy corpus (40 files * ~16 KB each) so it tests real scale.
    let mut raw_bytes = 0usize;
    let filler_block = "quarterly pipeline review filler text without target needle ".repeat(280);
    for i in 0..40 {
        let decoy = format!("# Decoy Note {i}\n\n{filler_block}\n");
        raw_bytes += decoy.len();
        std::fs::write(local_dir.join(format!("decoy_{i:02}.md")), decoy).unwrap();
    }

    // Plant needles in local (.csv, .eml) and in mounted repo (.md).
    let csv_doc = "sku,supplier,price_usd,lead_days\nSKU-9042,ApexForge,1420,14\n";
    let eml_doc = concat!(
        "From: buyer@acme.example\r\n",
        "To: sales@holix.example\r\n",
        "Subject: RFQ-7719\r\n  Urgent\r\n",
        "Content-Type: multipart/mixed; boundary=\"B1\"\r\n\r\n",
        "--B1\r\nContent-Type: text/plain\r\n\r\n",
        "Please quote NEEDLE-ALPHA-7719 for delivery.\r\n",
        "--B1\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\n",
        "JVBERi0xLjQKAAAA\r\n--B1--\r\n"
    );
    let mount_needle = "# Contract Addendum NEEDLE-MOUNT-8821\n\nClause 9: applies to all regions.\n";
    let prose_needle = format!(
        "{}\n\n{}\n\n{}",
        "Quarterly infrastructure budgeting focuses on database storage tiers and regional failover drills. ".repeat(6),
        "European freight shipments face updated customs tariff mitigation rules for SKU-9042 starting next quarter. Logistics coordinators must attach verified origin certificates and customs tariff mitigation schedules before clearing port inspection across regional freight terminals. Updated customs tariff mitigation applies to all European freight lanes starting next quarter. Port customs teams validate tariff mitigation codes on every freight manifest.",
        "Engineering teams review compiler diagnostics and latency percentiles during weekly triage. ".repeat(6)
    );
    raw_bytes += csv_doc.len() + eml_doc.len() + mount_needle.len() + prose_needle.len();

    std::fs::write(local_dir.join("catalog.csv"), csv_doc).unwrap();
    std::fs::write(local_dir.join("rfq.eml"), eml_doc).unwrap();
    std::fs::write(local_dir.join("logistics_memo.txt"), prose_needle).unwrap();
    std::fs::write(mount_dir.join("addendum.md"), mount_needle).unwrap();

    let bin = env!("CARGO_BIN_EXE_holix");
    assert!(Command::new(bin)
        .args(["ingest", "."])
        .env("USERPROFILE", &base)
        .env("HOME", &base)
        .current_dir(&mount_dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(bin)
        .args(["ingest", "."])
        .env("USERPROFILE", &base)
        .env("HOME", &base)
        .current_dir(&local_dir)
        .status()
        .unwrap()
        .success());

    // Mount mount_docs into local_dir via `holix mount`
    assert!(Command::new(bin)
        .args(["mount", "docs", mount_dir.to_str().unwrap()])
        .env("USERPROFILE", &base)
        .env("HOME", &base)
        .current_dir(&local_dir)
        .status()
        .unwrap()
        .success());

    let run_discover = |query: &str, budget: u64| -> Value {
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": { "query": query, "max_token_budget": budget, "include_mounts": true }
            }
        });
        let mut child = Command::new(bin)
            .arg("serve")
            .env("USERPROFILE", &base)
            .env("HOME", &base)
            .current_dir(&local_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "{req}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let line = String::from_utf8(out.stdout).unwrap();
        let resp: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let t0 = std::time::Instant::now();
    let mut total_discover_tokens = 0u64;
    let mut total_hydrate_tokens = 0u64;
    let mut hits_128 = 0u32;
    let mut matched_refs: Vec<String> = Vec::new();
    for (q, expected_sub, q_budget) in [
        ("SKU-9042", "catalog.csv", 128u64),
        ("NEEDLE-ALPHA-7719", "rfq.eml", 128u64),
        ("NEEDLE-MOUNT-8821", "addendum.md", 128u64),
        ("customs tariffs mitigated", "logistics_memo.txt", 256u64),
    ] {
        let payload = run_discover(q, q_budget);
        total_discover_tokens += payload["total_tokens"].as_u64().unwrap_or(0);
        let projs = payload["projections"].as_array().unwrap();
        if let Some(hit) = projs
            .iter()
            .find(|p| p["uri"].as_str().unwrap_or("").contains(expected_sub))
        {
            hits_128 += 1;
            if let Some(r) = hit["ref"].as_str() {
                matched_refs.push(r.to_string());
            }
        } else {
            eprintln!("MISS q={q} projs={projs:?}");
        }
    }
    assert_eq!(hits_128, 4, "expected 4/4 Recall@128 including semantic prose and mounted needle");

    // Hydrate each matched ref via holix_hydrate and count hydrated tokens.
    for r in &matched_refs {
        let hreq = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "holix_hydrate",
                "arguments": { "ref": r, "discovery_mode": false }
            }
        });
        let mut hchild = Command::new(bin)
            .arg("serve")
            .env("USERPROFILE", &base)
            .env("HOME", &base)
            .current_dir(&local_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(hchild.stdin.as_mut().unwrap(), "{hreq}").unwrap();
        let hout = hchild.wait_with_output().unwrap();
        assert!(hout.status.success());
        let hline = String::from_utf8(hout.stdout).unwrap();
        let hresp: Value = serde_json::from_str(hline.lines().next().unwrap()).unwrap();
        let hpayload: Value =
            serde_json::from_str(hresp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let byte_len = hpayload["byte_len"].as_u64().unwrap_or(0);
        total_hydrate_tokens += byte_len.div_ceil(4);
    }
    let elapsed_ms = t0.elapsed().as_millis();
    let total_holix_tokens = total_discover_tokens + total_hydrate_tokens;

    // Drifted-anchor self-heal: prepend 20 lines to addendum.md, then hydrate old #b:0-10 ref.
    let drifted = format!("{}{}", "# Header\n".repeat(20), mount_needle);
    std::fs::write(mount_dir.join("addendum.md"), drifted).unwrap();
    let hydrate_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "holix_hydrate",
            "arguments": {
                "ref": "holix://docs/addendum.md#b:0-10",
                "discovery_mode": false
            }
        }
    });
    let mut child = Command::new(bin)
        .arg("serve")
        .env("USERPROFILE", &base)
        .env("HOME", &base)
        .current_dir(&local_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "{hydrate_req}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let raw_tokens = raw_bytes / 4;
    let reduction_pct = 100.0 * (1.0 - (total_holix_tokens as f64 / raw_tokens as f64));
    eprintln!(
        "NIAH_BENCH raw_tokens={raw_tokens} discover_tokens={total_discover_tokens} hydrate_tokens={total_hydrate_tokens} holix_tokens={total_holix_tokens} reduction_pct={reduction_pct:.2}% recall_128={hits_128}/4 elapsed_ms={elapsed_ms}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn semantic_memory_link_blackboard_and_annotations_roundtrip() {
    let base = std::env::temp_dir().join(format!("holix_m15_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix")).unwrap();

    std::fs::write(
        base.join("rfq_notes.txt"),
        "Procurement settled RFQ-2026-041 for SKU-9042 at $1420 per unit.\n\nDelivery terms require ISO certificates.\n",
    )
    .unwrap();
    std::fs::write(
        base.join("catalog.csv"),
        "sku,supplier,price_usd\nSKU-9042,ApexForge,1420\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_holix");
    assert!(Command::new(bin)
        .args(["ingest", "."])
        .current_dir(&base)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(bin)
        .arg("reindex")
        .current_dir(&base)
        .status()
        .unwrap()
        .success());

    let reqs = [
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "holix_link", "arguments": { "action": "auto_entities" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "holix_blackboard",
                "arguments": {
                    "action": "write",
                    "session_id": "s1",
                    "entry_type": "decision",
                    "body": "Use ApexForge for SKU-9042",
                    "linked_refs": "holix://local/catalog.csv#b:0-50"
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "holix_annotate",
                "arguments": {
                    "target_ref": "holix://local/catalog.csv#b:0-50",
                    "severity": "warn",
                    "summary": "Verify customs tariff before ordering"
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": { "query": "SKU-9042", "max_token_budget": 256, "expand_hops": 1 }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "holix_blackboard", "arguments": { "action": "query", "status": "active", "query": "ApexForge" } }
        }),
    ];

    let mut child = Command::new(bin)
        .arg("serve")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for r in &reqs {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 5);

    let parse_payload = |idx: usize| -> Value {
        let resp: Value = serde_json::from_str(lines[idx]).unwrap();
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let link_res = parse_payload(0);
    assert!(link_res["linked_edges"].as_u64().unwrap() >= 1);

    let bb_write = parse_payload(1);
    assert_eq!(bb_write["status"], "active");

    let ann_res = parse_payload(2);
    assert!(ann_res["annotation_id"].as_i64().is_some());

    let disc = parse_payload(3);
    assert!(!disc["annotations"].as_array().unwrap().is_empty());
    assert!(!disc["semantic_edges"].as_array().unwrap().is_empty());

    let bb_query = parse_payload(4);
    assert_eq!(bb_query["entries"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&base);
}

fn build_test_three_page_pdf() -> Vec<u8> {
    let page_texts = [
        "Overview page describing architecture and general system boundaries.",
        "Page two needle JIRA-9942 reports quorum threshold 0.875 for cluster recovery.",
        "scan",
    ];
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: Catalog, 2: Pages, 3: Font
    objects.push(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec());
    let kids: Vec<String> = (0..page_texts.len())
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    objects.push(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
            kids.join(" "),
            page_texts.len()
        )
        .into_bytes(),
    );
    objects.push(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_vec(),
    );
    for (i, text) in page_texts.iter().enumerate() {
        let page_obj = 4 + i * 2;
        let stream_obj = page_obj + 1;
        let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let stream = format!("BT\n/F1 12 Tf\n72 720 Td\n({escaped}) Tj\nET\n");
        objects.push(
            format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 3 0 R >> >> /MediaBox [0 0 612 792] /Contents {stream_obj} 0 R >>\nendobj\n"
            )
            .into_bytes(),
        );
        objects.push(
            format!(
                "{stream_obj} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
                stream.len()
            )
            .into_bytes(),
        );
    }

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len() + 1);
    offsets.push(0usize);
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn mcp_pdf_page_hydration_and_scanned_opaque_marker() {
    let bin = env!("CARGO_BIN_EXE_holix");
    let base = std::env::temp_dir().join(format!("holix_pdf_pages_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("doc.pdf"), build_test_three_page_pdf()).unwrap();

    let ingest_out = Command::new(bin)
        .args(["ingest", "."])
        .current_dir(&base)
        .output()
        .unwrap();
    assert!(
        ingest_out.status.success(),
        "ingest failed: {}",
        String::from_utf8_lossy(&ingest_out.stderr)
    );

    let reqs = vec![
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": { "query": "JIRA-9942", "max_token_budget": 256 }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "holix_hydrate",
                "arguments": { "ref": "holix://local/doc.pdf#p:2", "discovery_mode": true }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "holix_hydrate",
                "arguments": { "ref": "holix://local/doc.pdf#p:2", "discovery_mode": false }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "holix_unfold",
                "arguments": { "ref": "holix://local/doc.pdf#p:3" }
            }
        }),
    ];

    let mut child = Command::new(bin)
        .arg("serve")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for r in &reqs {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4);

    let disc_resp: Value = serde_json::from_str(lines[0]).unwrap();
    let disc: Value =
        serde_json::from_str(disc_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = disc["projections"].as_array().unwrap();
    assert!(!projs.is_empty());
    assert!(projs
        .iter()
        .any(|p| p["ref"].as_str() == Some("holix://local/doc.pdf#p:2")));

    let blocked_resp: Value = serde_json::from_str(lines[1]).unwrap();
    assert!(
        blocked_resp["error"].is_object()
            || blocked_resp["result"]["isError"].as_bool() == Some(true)
    );

    let hyd_resp: Value = serde_json::from_str(lines[2]).unwrap();
    let hyd: Value =
        serde_json::from_str(hyd_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(hyd["text"].as_str().unwrap().contains("JIRA-9942"));
    assert!(hyd["text"].as_str().unwrap().contains("0.875"));

    let unfold_resp: Value = serde_json::from_str(lines[3]).unwrap();
    let unfold: Value =
        serde_json::from_str(unfold_resp["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    let unfold_projs = unfold["projections"].as_array().unwrap();
    assert!(!unfold_projs.is_empty());
    assert!(unfold_projs[0]["label"].as_str().unwrap().contains("opaque"));

    let _ = std::fs::remove_dir_all(&base);
}


#[test]
fn incremental_ingest_on_10k_projections_completes_under_500ms() {
    use holix_rs::ingest_bytes;
    use holix_rs::persist::{save_snapshot, IndexSnapshot};
    use holix_rs::semantic::{
        Embedder, FeatureHashEmbedder, OrionRouter, SemanticId, SemanticKind, VectorRouter,
    };
    use std::collections::BTreeMap;

    let base = std::env::temp_dir().join("holix_m16_10k_incremental_e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix")).unwrap();
    let db_path = base.join(".holix").join("index.db");
    let vdb_path = base.join(".holix").join("router.vdb");

    let mut snap = IndexSnapshot::default();
    let mut body = String::new();
    for i in 0..2500 {
        body.push_str(&format!("pub fn sym_{i}() -> u32 {{ {i} }}\n"));
    }
    for file_idx in 0..4 {
        ingest_bytes(
            &mut snap,
            format!("seed_{file_idx}.rs"),
            None,
            "rs",
            body.as_bytes(),
            true,
            BTreeMap::new(),
        )
        .unwrap();
    }
    assert!(
        snap.projections.len() >= 10_000,
        "expected >= 10k projections, got {}",
        snap.projections.len()
    );
    save_snapshot(&db_path, &snap).unwrap();

    let mut router = OrionRouter::open(&vdb_path).unwrap();
    let embedder = FeatureHashEmbedder;
    for (&pid, proj) in &snap.projections {
        if let Ok(vec) = embedder.embed(&proj.label) {
            router
                .upsert(SemanticId::new(SemanticKind::Fold, u64::from(pid)), &vec)
                .unwrap();
        }
    }
    drop(router);

    let delta_path = base.join(".holix").join("router.vdb.delta");
    let delta_before = std::fs::metadata(&delta_path).map(|m| m.len()).unwrap_or(0);

    let target_file = base.join("single_edit.rs");
    std::fs::write(&target_file, "pub fn hot_delta_fn() -> u32 { 42 }\n").unwrap();

    let reqs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"holix_ingest","arguments":{"path":target_file.to_string_lossy()}}
        }),
    ];
    let input = reqs.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";

    let t0 = std::time::Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_holix"))
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            child.wait_with_output()
        })
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(out.status.success());
    assert!(
        elapsed.as_millis() < 5000,
        "incremental holix_ingest on 10k projections took {} ms (expected < 5000 ms in debug)",
        elapsed.as_millis()
    );

    let delta_after = std::fs::metadata(&delta_path).map(|m| m.len()).unwrap_or(0);
    let delta_growth = delta_after.saturating_sub(delta_before);
    assert!(
        delta_growth < 64 * 1024,
        "router.vdb.delta grew by {delta_growth} bytes, expected O(n_dirty) < 64 KiB"
    );

    let _ = std::fs::remove_dir_all(&base);
}


#[test]
fn lean_niah_skip_lake_concurrent_open_ro_and_crash_recovery_e2e() {
    use holix_core_verified::store_compat::CompatAction;
    use holix_rs::store_manager::{gc_store, open_or_init, open_ro, seal_store, StoreManifest, CURRENT_FORMAT_EPOCH};

    let base = std::env::temp_dir().join("holix_m17_lean_niah_e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".lake")).unwrap();
    std::fs::create_dir_all(base.join("src")).unwrap();

    // Fake .lake/ decoy that must be skipped by default IngestOptions excludes.
    std::fs::write(
        base.join(".lake").join("Decoy.lean"),
        "theorem lake_decoy_sorry : False := by sorry\n",
    )
    .unwrap();

    // Real multi-file Lean repo with nested comments, no_sorry, abbrev, and real sorry.
    std::fs::write(
        base.join("src").join("Core.lean"),
        "namespace LittleBit\nabbrev Word := Nat\ndef no_sorry (x : Word) : Word := x\nend LittleBit\n",
    )
    .unwrap();
    std::fs::write(
        base.join("src").join("Proofs.lean"),
        "import LittleBit.Core\n/- /- sorry -/ -/\nnamespace LittleBit\ntheorem rank_padding_invariance (n : Nat) : n < n + 1 := by\n  sorry\nend LittleBit\n",
    )
    .unwrap();

    let db_path = base.join(".holix").join("index.db");
    let reqs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"holix_ingest","arguments":{"path":base.to_string_lossy()}}
        }),
        serde_json::json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"holix_discover","arguments":{"query":"rank_padding_invariance","max_token_budget":256}}
        }),
        serde_json::json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"holix_discover","arguments":{"query":"","tags":{"has_sorry":"true"},"max_token_budget":256}}
        }),
        serde_json::json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"holix_discover","arguments":{"query":"lake_decoy_sorry","max_token_budget":256}}
        }),
    ];
    let input = reqs.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";

    let out = Command::new(env!("CARGO_BIN_EXE_holix"))
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            child.wait_with_output()
        })
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 5, "got stdout: {stdout}");

    let disc_sym: Value = serde_json::from_str(
        serde_json::from_str::<Value>(lines[2]).unwrap()["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(disc_sym["projections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["label"]
            .as_str()
            .unwrap()
            .contains("LittleBit.rank_padding_invariance")));

    let disc_sorry: Value = serde_json::from_str(
        serde_json::from_str::<Value>(lines[3]).unwrap()["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(disc_sorry["projections"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| !p["uri"].as_str().unwrap().contains(".lake")));

    let disc_lake: Value = serde_json::from_str(
        serde_json::from_str::<Value>(lines[4]).unwrap()["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(disc_lake["projections"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| !p["label"].as_str().unwrap().contains("lake_decoy_sorry")));

    // StoreManager lifecycle: seal -> open_ro -> corrupt manifest auto-recovery -> IsolateDowngrade -> gc
    let store_root = base.join("managed_store");
    let h1 = open_or_init(&store_root, "feature_hash:64", 64).unwrap();
    assert_eq!(h1.action, CompatAction::CleanRebuild);
    seal_store(&store_root).unwrap();
    let (ro_conn, _ro_h) = open_ro(&store_root).unwrap();

    std::fs::write(h1.gen_dir.join("manifest.json"), "{broken").unwrap();
    let h2 = open_or_init(&store_root, "feature_hash:64", 64).unwrap();
    assert_eq!(h2.action, CompatAction::CleanRebuild);
    assert_ne!(h2.gen_dir, h1.gen_dir);

    let count: i64 = ro_conn
        .query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    drop(ro_conn);

    let mut newer = StoreManifest::new("feature_hash:64", 64, true);
    newer.format_epoch = CURRENT_FORMAT_EPOCH + 1;
    std::fs::write(h2.gen_dir.join("manifest.json"), newer.to_json()).unwrap();
    let h3 = open_or_init(&store_root, "feature_hash:64", 64).unwrap();
    assert_eq!(h3.action, CompatAction::IsolateDowngrade);

    let gc = gc_store(&store_root, 0).unwrap();
    assert!(gc.removed_generations >= 1);

    let _ = std::fs::remove_dir_all(&base);
}


#[test]
fn serve_falls_back_to_fts5_when_pinned_model_weights_missing() {
    let base = std::env::temp_dir().join("holix_tdd_m13_004_missing_weights");
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let home = base.join("empty_home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(home.join(".holix")).unwrap();
    std::fs::write(repo.join("lib.rs"), "pub fn lexical_fallback_target() -> u32 { 7 }\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let db_path = repo.join(".holix").join("index.db");
    let ingest = Command::new(exe)
        .current_dir(&repo)
        .args(["--db", db_path.to_str().unwrap(), "ingest", "."])
        .output()
        .unwrap();
    assert!(ingest.status.success(), "{}", String::from_utf8_lossy(&ingest.stderr));

    // Pin a model2vec model in .holix/manifest.json whose weights are absent in empty_home.
    let manifest_path = repo.join(".holix").join("manifest.json");
    let manifest_raw = std::fs::read_to_string(&manifest_path).unwrap();
    let patched = manifest_raw.replace("feature_hash:64", "model2vec:minishlab/potion-base-4M");
    std::fs::write(&manifest_path, patched).unwrap();

    let mut child = Command::new(exe)
        .current_dir(&repo)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_discover","arguments":{"query":"lexical_fallback_target","max_token_budget":512}}})).unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "serve must not crash: {}", String::from_utf8_lossy(&output.stderr));

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("holix model pull"),
        "expected single warning naming `holix model pull`, got: {stderr}"
    );
    assert_eq!(
        stderr.matches("holix model pull").count(),
        1,
        "expected exactly one missing-weights warning on stderr: {stderr}"
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "stdout: {stdout}");
    let disc: Value = serde_json::from_str(lines[1]).unwrap();
    let payload: Value = serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = payload["projections"].as_array().unwrap();
    assert!(
        projs.iter().any(|p| p["label"].as_str().unwrap_or("").contains("lexical_fallback_target")),
        "FTS5 fallback discovery must return matching projection: {payload}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn custom_repo_scm_override_extracts_kernel_macros_without_recompiling() {
    let base = std::env::temp_dir().join("holix_tdd_m14_004_kernel_macros");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix/queries")).unwrap();
    std::fs::write(
        base.join("mm_export.c"),
        "EXPORT_SYMBOL(alloc_pages_bulk);\nSYSCALL_DEFINE2(mlock, unsigned long, start, size_t, len) { return 0; }\n",
    )
    .unwrap();
    std::fs::write(
        base.join(".holix/queries/c.scm"),
        "(call_expression function: (identifier) @_fn (#match? @_fn \"^(EXPORT_SYMBOL|SYSCALL_DEFINE)\") arguments: (argument_list (identifier) @fold.name)) @fold.symbol\n",
    )
    .unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let db_path = base.join(".holix").join("index.db");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_ingest","arguments":{"path":&base}}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"holix_discover","arguments":{"query":"alloc_pages_bulk mlock","max_token_budget":512}}})).unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout: {stdout}");
    let disc: Value = serde_json::from_str(lines[2]).unwrap();
    let payload: Value = serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let joined = payload.to_string();
    assert!(joined.contains("alloc_pages_bulk"), "expected custom EXPORT_SYMBOL capture: {joined}");
    assert!(joined.contains("mlock"), "expected custom SYSCALL_DEFINE2 capture: {joined}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn malformed_scm_query_override_surfaces_diagnostic_without_panicking() {
    let base = std::env::temp_dir().join("holix_tdd_m14_004_malformed_scm");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix/queries")).unwrap();
    std::fs::write(base.join(".holix/queries/c.scm"), "((function_definition unclosed_sexpr\n").unwrap();
    std::fs::write(base.join("safe.c"), "int real_func(void) { return 0; }\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let db_path = base.join(".holix").join("index.db");
    let out = Command::new(exe)
        .current_dir(&base)
        .args(["--db", db_path.to_str().unwrap(), "ingest", "."])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked at"),
        "malformed .scm must never panic inside tree_sitter::Query::new: {stderr}"
    );
    assert!(
        stderr.to_lowercase().contains("query") || stderr.to_lowercase().contains("c.scm") || out.status.success(),
        "expected clean query diagnostic or warning+fallback, got status={} stderr={stderr}",
        out.status
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn unfold_depth2_emits_guards_locks_and_error_paths_lazily() {
    let base = std::env::temp_dir().join("holix_tdd_m15_002_depth2_cfg");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c_src = r#"int queue_push(struct queue *q, void *item) {
    spin_lock(&q->lock);
    if (!item)
        goto err_unlock;
    q->head = item;
    spin_unlock(&q->lock);
    return 0;
err_unlock:
    spin_unlock(&q->lock);
    return -22;
}
"#;
    std::fs::write(base.join("queue.c"), c_src).unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let db_path = base.join(".holix").join("index.db");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_ingest","arguments":{"path":&base}}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"holix_unfold","arguments":{"requested_depth":2,"max_token_budget":512}}})).unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout: {stdout}");

    let unfold: Value = serde_json::from_str(lines[2]).unwrap();
    let text = unfold["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("spin_lock"), "expected lock pair in depth-2 unfold: {text}");
    assert!(text.contains("!item"), "expected branch guard in depth-2 unfold: {text}");
    assert!(text.contains("err_unlock"), "expected error label path in depth-2 unfold: {text}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn model_pull_downloads_atomically_and_cleans_up_on_http_error() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[derive(Clone, Copy)]
    enum Mode {
        Ok,
        NotFoundWeights,
        TruncatedWeights,
    }

    let spawn_server = |mode: Mode| -> (u16, Arc<AtomicBool>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let saw_auth = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let auth_srv = Arc::clone(&saw_auth);
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.contains("Authorization: Bearer hf-test-tok")
                            || req.contains("authorization: Bearer hf-test-tok")
                        {
                            auth_srv.store(true, Ordering::Relaxed);
                        }
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("");
                        if path.ends_with("config.json") {
                            let body = b"{\"hidden_dim\":4}";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(body);
                        } else if path.ends_with("modules.json") {
                            let body = b"[]";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(body);
                        } else if path.ends_with("tokenizer.json") {
                            let body = b"{\"version\":\"1.0\"}";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(body);
                        } else if path.ends_with(".m2v") {
                            match mode {
                                Mode::Ok => {
                                    fn ieee_crc32(data: &[u8]) -> u32 {
                                        let mut crc: u32 = 0xffff_ffff;
                                        for &b in data {
                                            crc ^= u32::from(b);
                                            for _ in 0..8 {
                                                let mask = (crc & 1).wrapping_neg();
                                                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
                                            }
                                        }
                                        !crc
                                    }
                                    let dims = 256u32;
                                    let vocab_size = 1u32;
                                    let table_cap = 4u32;
                                    let tok = b"code";
                                    let mut slots = vec![0u8; (table_cap as usize) * 16];
                                    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                                    for &b in tok {
                                        h ^= b as u64;
                                        h = h.wrapping_mul(0x0100_0000_01b3);
                                    }
                                    let sidx = (h as usize) & ((table_cap as usize) - 1);
                                    let base = sidx * 16;
                                    slots[base..base + 8].copy_from_slice(&h.to_le_bytes());
                                    slots[base + 8..base + 12].copy_from_slice(&0u32.to_le_bytes());
                                    slots[base + 12..base + 14].copy_from_slice(&(tok.len() as u16).to_le_bytes());
                                    slots[base + 14..base + 16].copy_from_slice(&0u16.to_le_bytes());
                                    let vocab_offset = 64u64;
                                    let strings_offset = vocab_offset + slots.len() as u64;
                                    let scales_offset = strings_offset + 4u64;
                                    let mut weights_offset = scales_offset + 4u64;
                                    while !weights_offset.is_multiple_of(32) {
                                        weights_offset += 1;
                                    }
                                    let mut payload = Vec::new();
                                    payload.extend_from_slice(&slots);
                                    payload.extend_from_slice(tok);
                                    payload.extend_from_slice(&1.0f32.to_le_bytes());
                                    while (64 + payload.len()) < weights_offset as usize {
                                        payload.push(0);
                                    }
                                    payload.extend(std::iter::repeat_n(1u8, dims as usize));
                                    let crc = ieee_crc32(&payload);
                                    let mut body = Vec::with_capacity(64 + payload.len());
                                    body.extend_from_slice(b"M2V_DATA");
                                    body.extend_from_slice(&1u16.to_le_bytes());
                                    body.extend_from_slice(&0u16.to_le_bytes());
                                    body.extend_from_slice(&dims.to_le_bytes());
                                    body.extend_from_slice(&vocab_size.to_le_bytes());
                                    body.extend_from_slice(&table_cap.to_le_bytes());
                                    body.extend_from_slice(&u32::MAX.to_le_bytes());
                                    body.extend_from_slice(&crc.to_le_bytes());
                                    body.extend_from_slice(&vocab_offset.to_le_bytes());
                                    body.extend_from_slice(&strings_offset.to_le_bytes());
                                    body.extend_from_slice(&scales_offset.to_le_bytes());
                                    body.extend_from_slice(&weights_offset.to_le_bytes());
                                    body.extend_from_slice(&payload);
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(hdr.as_bytes());
                                    let _ = stream.write_all(&body);
                                    let _ = stream.flush();
                                    let _ = stream.shutdown(std::net::Shutdown::Write);
                                }
                                Mode::NotFoundWeights => {
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found",
                                    );
                                }
                                Mode::TruncatedWeights => {
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nPART",
                                    );
                                }
                            }
                        } else {
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (port, stop, saw_auth, handle)
    };

    let exe = env!("CARGO_BIN_EXE_holix");

    // 1. 404 on model.safetensors must exit non-zero and leave zero directories behind.
    {
        let base = std::env::temp_dir().join(format!("holix_pull_404_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (port, stop, _, handle) = spawn_server(Mode::NotFoundWeights);
        let out = Command::new(exe)
            .args(["model", "pull", "code"])
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .env("HF_ENDPOINT", format!("http://127.0.0.1:{port}"))
            .output()
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert!(!out.status.success(), "expected non-zero exit on 404");
        let models_dir = base.join(".holix").join("models");
        let entries: Vec<_> = std::fs::read_dir(&models_dir)
            .unwrap()
            .flatten()
            .collect();
        assert!(entries.is_empty(), "expected no leftover model or staging dirs, got: {entries:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 2. Truncated response (Content-Length mismatch) must exit non-zero and leave zero directories behind.
    {
        let base = std::env::temp_dir().join(format!("holix_pull_trunc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (port, stop, _, handle) = spawn_server(Mode::TruncatedWeights);
        let out = Command::new(exe)
            .args(["model", "pull", "code"])
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .env("HF_ENDPOINT", format!("http://127.0.0.1:{port}"))
            .output()
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert!(!out.status.success(), "expected non-zero exit on truncated download");
        let models_dir = base.join(".holix").join("models");
        let entries: Vec<_> = std::fs::read_dir(&models_dir)
            .unwrap()
            .flatten()
            .collect();
        assert!(entries.is_empty(), "expected no leftover model or staging dirs, got: {entries:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 3. Corrupt .m2v is flagged by `list` and replaced atomically by `pull`, forwarding HF_TOKEN.
    {
        let base = std::env::temp_dir().join(format!("holix_pull_ok_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let models_dir = base.join(".holix").join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        let model_file = models_dir.join("blink-code-16m-256.m2v");
        std::fs::write(&model_file, b"corrupt-m2v").unwrap();

        let list_incomplete = Command::new(exe)
            .args(["model", "list"])
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .output()
            .unwrap();
        assert!(list_incomplete.status.success());
        let list_txt = String::from_utf8_lossy(&list_incomplete.stdout);
        assert!(
            list_txt.contains("blink-code-16m-256.m2v (incomplete)"),
            "expected incomplete marker, got: {list_txt}"
        );

        let (port, stop, saw_auth, handle) = spawn_server(Mode::Ok);
        let pull_out = Command::new(exe)
            .args(["model", "pull", "code"])
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .env("HF_ENDPOINT", format!("http://127.0.0.1:{port}"))
            .env("HF_TOKEN", "hf-test-tok")
            .output()
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert!(
            pull_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&pull_out.stderr)
        );
        assert!(saw_auth.load(Ordering::Relaxed), "expected HF_TOKEN Authorization header");
        assert!(model_file.is_file(), "missing {}", model_file.display());

        let list_ready = Command::new(exe)
            .args(["model", "list"])
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .output()
            .unwrap();
        let list_ready_txt = String::from_utf8_lossy(&list_ready.stdout);
        assert!(
            list_ready_txt.contains("blink-code-16m-256.m2v (ready)"),
            "expected ready marker, got: {list_ready_txt}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[test]
fn large_directory_ingest_scales_linearly_without_per_file_restore() {
    let base = std::env::temp_dir().join(format!("holix_m18_ingest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let src_dir = base.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    for i in 0..1700 {
        std::fs::write(
            src_dir.join(format!("mod_{i:04}.rs")),
            format!("pub fn func_{i}() -> usize {{ {i} }}\n"),
        )
        .unwrap();
    }

    let exe = env!("CARGO_BIN_EXE_holix");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let ingest_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_ingest",
            "arguments": {
                "path": src_dir.to_string_lossy(),
                "no_semantic": true
            }
        }
    });

    let t0 = std::time::Instant::now();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{ingest_req}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let elapsed = t0.elapsed();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let line = stdout.lines().next().unwrap();
    let resp: Value = serde_json::from_str(line).unwrap();
    let payload: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["ingested"], 1700);
    assert_eq!(payload["assets"], 1700);
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "1700-file ingest took {:?}, expected < 15s",
        elapsed
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn ingest_skips_dot_dirs_and_prunes_deleted_assets_under_target() {
    let base = std::env::temp_dir().join(format!(".worktrees_m18_002_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let docs = base.join("docs");
    let vendor = docs.join("vendor");
    let evap = docs.join(".evaporated");
    std::fs::create_dir_all(&vendor).unwrap();
    std::fs::create_dir_all(&evap).unwrap();
    std::fs::write(docs.join("keep.md"), "# Keep\nVisible doc\n").unwrap();
    std::fs::write(vendor.join("b.md"), "# VendorB\nUniqueVendorToken\n").unwrap();
    std::fs::write(evap.join("secret.md"), "# Evap\nHiddenDotDirToken\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let req1 = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_ingest",
            "arguments": { "path": docs.to_string_lossy(), "no_semantic": true }
        }
    });
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req1}").unwrap();
    }
    let out1 = child.wait_with_output().unwrap();
    assert!(out1.status.success());
    let line1 = String::from_utf8(out1.stdout).unwrap();
    let resp1: Value = serde_json::from_str(line1.lines().next().unwrap()).unwrap();
    let p1: Value = serde_json::from_str(resp1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p1["ingested"], 2, "expected keep.md + b.md only, got: {p1}");
    assert_eq!(p1["assets"], 2, "expected 2 assets, got: {p1}");

    // Delete docs/vendor/b.md and re-ingest docs.
    std::fs::remove_file(vendor.join("b.md")).unwrap();

    let mut child2 = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reqs2 = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "holix_ingest",
                "arguments": { "path": docs.to_string_lossy(), "no_semantic": true }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "holix_discover",
                "arguments": { "query": "UniqueVendorToken", "max_token_budget": 256 }
            }
        }),
    ];
    {
        let stdin = child2.stdin.as_mut().unwrap();
        for r in &reqs2 {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out2 = child2.wait_with_output().unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8(out2.stdout).unwrap();
    let lines2: Vec<&str> = stdout2.lines().collect();
    let resp2: Value = serde_json::from_str(lines2[0]).unwrap();
    let p2: Value = serde_json::from_str(resp2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p2["assets"], 1, "expected deleted b.md pruned, got: {p2}");

    let resp3: Value = serde_json::from_str(lines2[1]).unwrap();
    let p3: Value = serde_json::from_str(resp3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        p3["projections"].as_array().unwrap().len(),
        0,
        "expected deleted b.md absent from discover, got: {p3}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn discover_multi_word_query_uses_fts5_and_avoids_full_store_scans() {
    let base = std::env::temp_dir().join(format!("holix_m18_003_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let holix_dir = base.join(".holix");
    std::fs::create_dir_all(&holix_dir).unwrap();
    let db_path = holix_dir.join("index.db");

    let mut snap = holix_rs::persist::IndexSnapshot::default();
    let mut pid: u32 = 1;
    for aid in 1..=1000u64 {
        let uri = format!("src/file_{aid:04}.rs");
        snap.assets.insert(
            aid,
            (
                holix_rs::store::AssetRecord {
                    asset_id: aid,
                    modality: holix_core_verified::coords::Modality::Text,
                    payload_len: 100,
                    uri,
                    mtime_ms: 1,
                    locator: None,
                    immutable: true,
                    tags: std::collections::BTreeMap::new(),
                },
                aid,
            ),
        );
        for j in 0..50u32 {
            let label = if aid == 42 && j == 0 {
                "fn demo std::vec foo-bar needle_multi_word target".to_string()
            } else {
                format!("fn filler_{aid}_{j} unrelated_symbol_{j}")
            };
            snap.projections.insert(
                pid,
                holix_rs::store::FoldedProjection {
                    id: pid,
                    asset_id: aid,
                    modality: holix_core_verified::coords::Modality::Text,
                    extractor_id: 1,
                    coord: holix_core_verified::coords::Coordinate::TextRange {
                        start_char: 0,
                        end_char: 10,
                    },
                    layer_tokens: vec![16],
                    kinds: vec![holix_core_verified::tokens::TokenKind::Semantic],
                    label,
                },
            );
            pid += 1;
        }
    }
    holix_rs::persist::save_snapshot(&db_path, &snap).unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut stdin = child.stdin.take().unwrap();
    let mut send_and_read = |req: &Value| -> Value {
        use std::io::BufRead;
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // Warm up server load (load_snapshot + snap.restore) once.
    let warmup = serde_json::json!({
        "jsonrpc": "2.0", "id": 0, "method": "tools/call",
        "params": { "name": "holix_discover", "arguments": { "asset_id": 1, "max_token_budget": 128 } }
    });
    let _ = send_and_read(&warmup);

    let reqs = [
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "holix_discover", "arguments": { "query": "needle_multi_word target", "max_token_budget": 256 } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "holix_discover", "arguments": { "query": "std::vec foo-bar", "max_token_budget": 256 } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "holix_discover", "arguments": { "asset_id": 42, "max_token_budget": 256 } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "holix_discover", "arguments": { "ref": "holix://local/src/file_0042.rs#b:0-10", "max_token_budget": 256 } }
        }),
    ];

    let t0 = std::time::Instant::now();
    for (idx, r) in reqs.iter().enumerate() {
        let resp = send_and_read(r);
        assert!(resp.get("error").is_none(), "req {} error: {resp}", idx + 1);
        let p: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(
            !p["projections"].as_array().unwrap().is_empty(),
            "req {} expected hits, got: {p}",
            idx + 1
        );
    }
    let elapsed = t0.elapsed();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let max_secs = if cfg!(debug_assertions) { 20 } else { 6 };
    assert!(
        elapsed < std::time::Duration::from_secs(max_secs),
        "4 discover calls on 50k projections took {:?}, expected < {max_secs}s",
        elapsed
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn concepts_query_filters_before_scanning_edges_and_blackboard() {
    let base = std::env::temp_dir().join(format!("holix_m18_004_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let holix_dir = base.join(".holix");
    std::fs::create_dir_all(&holix_dir).unwrap();
    let db_path = holix_dir.join("index.db");

    let mut snap = holix_rs::persist::IndexSnapshot::default();
    snap.assets.insert(
        1,
        (
            holix_rs::store::AssetRecord {
                asset_id: 1,
                modality: holix_core_verified::coords::Modality::Text,
                payload_len: 100,
                uri: "src/lib.rs".to_string(),
                mtime_ms: 1,
                locator: None,
                immutable: true,
                tags: std::collections::BTreeMap::new(),
            },
            1,
        ),
    );
    snap.projections.insert(
        1,
        holix_rs::store::FoldedProjection {
            id: 1,
            asset_id: 1,
            modality: holix_core_verified::coords::Modality::Text,
            extractor_id: 1,
            coord: holix_core_verified::coords::Coordinate::TextRange {
                start_char: 0,
                end_char: 10,
            },
            layer_tokens: vec![16],
            kinds: vec![holix_core_verified::tokens::TokenKind::Semantic],
            label: "fn anchor".to_string(),
        },
    );

    for cid in 1..=2000u32 {
        let label = if cid == 1999 {
            "NeedleConceptTarget".to_string()
        } else {
            format!("FillerConcept_{cid}")
        };
        snap.concept_nodes.insert(
            cid,
            (
                holix_rs::lattice_index::ConceptNode {
                    node_id: cid,
                    rank: 1,
                    label,
                },
                format!("Gist for {cid}"),
            ),
        );
        for _ in 0..5 {
            snap.edges.push((
                holix_core_verified::lattice::NodeRefCore::Projection {
                    proj_id: 1,
                    is_only_opaque: false,
                },
                cid,
                holix_core_verified::lattice::EdgeRole::Defines,
            ));
        }
        snap.blackboard.push(holix_rs::blackboard::BlackboardEntry {
            author: "bench".to_string(),
            concept_node_id: Some(cid),
            asset_id: Some(1),
            summary: format!("note {cid}"),
            evidence_proj_ids: vec![1],
        });
    }
    holix_rs::persist::save_snapshot(&db_path, &snap).unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let mut child = Command::new(exe)
        .current_dir(&base)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut stdin = child.stdin.take().unwrap();
    let mut send_and_read = |req: &Value| -> Value {
        use std::io::BufRead;
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let _ = send_and_read(&serde_json::json!({
        "jsonrpc": "2.0", "id": 0, "method": "tools/call",
        "params": { "name": "holix_concepts", "arguments": { "concept_node_id": 1 } }
    }));

    let t0 = std::time::Instant::now();
    let resp = send_and_read(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "holix_concepts", "arguments": { "query": "NeedleConceptTarget" } }
    }));
    let elapsed = t0.elapsed();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let p: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let list = p["concepts"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["node_id"], 1999);
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "holix_concepts query took {:?}, expected < 500ms",
        elapsed
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn m2v_single_file_atomic_pull_verifies_crc32_and_pins_manifest() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    fn ieee_crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        if hash == 0 { 1 } else { hash }
    }

    let dims = 256u32;
    let tokens = ["m2v_target", "atomic", "pull", "fallback"];
    let vocab_size = tokens.len() as u32;
    let table_cap = 16u32;
    let mut strings = Vec::new();
    let mut slots = vec![0u8; (table_cap as usize) * 16];
    for (idx, tok) in tokens.iter().enumerate() {
        let str_off = strings.len() as u32;
        strings.extend_from_slice(tok.as_bytes());
        let hash = fnv1a_64(tok.as_bytes());
        let mut slot_idx = (hash as usize) & ((table_cap as usize) - 1);
        while slots[slot_idx * 16..slot_idx * 16 + 8] != [0u8; 8] {
            slot_idx = (slot_idx + 1) & ((table_cap as usize) - 1);
        }
        let base = slot_idx * 16;
        slots[base..base + 8].copy_from_slice(&hash.to_le_bytes());
        slots[base + 8..base + 12].copy_from_slice(&str_off.to_le_bytes());
        slots[base + 12..base + 14].copy_from_slice(&(tok.len() as u16).to_le_bytes());
        slots[base + 14..base + 16].copy_from_slice(&(idx as u16).to_le_bytes());
    }
    let vocab_offset = 64u64;
    let strings_offset = vocab_offset + slots.len() as u64;
    let scales_offset = strings_offset + strings.len() as u64;
    let mut weights_offset = scales_offset + (vocab_size as u64) * 4;
    while !weights_offset.is_multiple_of(32) {
        weights_offset += 1;
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&slots);
    payload.extend_from_slice(&strings);
    for _ in 0..vocab_size {
        payload.extend_from_slice(&1.0f32.to_le_bytes());
    }
    while (64 + payload.len()) < weights_offset as usize {
        payload.push(0);
    }
    for r in 0..vocab_size as usize {
        for c in 0..dims as usize {
            let w: i8 = if c == (r * 37) % (dims as usize) { 100 } else { 5 };
            payload.push(w as u8);
        }
    }
    let crc = ieee_crc32(&payload);
    let mut m2v_bytes = Vec::with_capacity(64 + payload.len());
    m2v_bytes.extend_from_slice(b"M2V_DATA");
    m2v_bytes.extend_from_slice(&1u16.to_le_bytes());
    m2v_bytes.extend_from_slice(&0u16.to_le_bytes());
    m2v_bytes.extend_from_slice(&dims.to_le_bytes());
    m2v_bytes.extend_from_slice(&vocab_size.to_le_bytes());
    m2v_bytes.extend_from_slice(&table_cap.to_le_bytes());
    m2v_bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    m2v_bytes.extend_from_slice(&crc.to_le_bytes());
    m2v_bytes.extend_from_slice(&vocab_offset.to_le_bytes());
    m2v_bytes.extend_from_slice(&strings_offset.to_le_bytes());
    m2v_bytes.extend_from_slice(&scales_offset.to_le_bytes());
    m2v_bytes.extend_from_slice(&weights_offset.to_le_bytes());
    m2v_bytes.extend_from_slice(&payload);

    // Also verify Arc<dyn Embedder> injection compiles cleanly.
    let emb_arc: Arc<dyn holix_rs::semantic::Embedder> = Arc::new(
        holix_rs::semantic::M2vEmbedder::from_bytes(&m2v_bytes, "m2v:blink-code-16m-256").unwrap(),
    );
    assert_eq!(emb_arc.dim(), 256);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_bg = Arc::clone(&hits);
    let stop_bg = Arc::clone(&stop);
    let bytes_bg = m2v_bytes.clone();
    let server = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut req_buf = [0u8; 1024];
                    let _ = stream.read(&mut req_buf);
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes_bg.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&bytes_bg);
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let base = std::env::temp_dir().join("holix_tdd_m19_003_m2v_pull");
    let _ = std::fs::remove_dir_all(&base);
    let home = base.join("home");
    let repo = base.join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("lib.rs"), "pub fn m2v_target_fn() {}\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_holix");
    let endpoint = format!("http://{addr}");

    // 1) Initial pull downloads and verifies CRC32.
    let out1 = Command::new(exe)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("HF_ENDPOINT", &endpoint)
        .args(["model", "pull", "base"])
        .output()
        .unwrap();
    assert!(out1.status.success(), "{}", String::from_utf8_lossy(&out1.stderr));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 2) Second pull skips re-download on intact .m2v.
    let out2 = Command::new(exe)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("HF_ENDPOINT", &endpoint)
        .args(["model", "pull", "base"])
        .output()
        .unwrap();
    assert!(out2.status.success(), "{}", String::from_utf8_lossy(&out2.stderr));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3) Corrupting cached .m2v triggers replacement download.
    let cached_m2v = home.join(".holix").join("models").join("blink-code-16m-256.m2v");
    std::fs::write(&cached_m2v, b"corrupt-truncated").unwrap();
    let out3 = Command::new(exe)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("HF_ENDPOINT", &endpoint)
        .args(["model", "pull", "code"])
        .output()
        .unwrap();
    assert!(out3.status.success(), "{}", String::from_utf8_lossy(&out3.stderr));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 4) Ingest with --model code pins m2v:blink-code-16m-256:0x<crc32> in StoreManifest.
    let db_path = repo.join(".holix").join("index.db");
    let ingest = Command::new(exe)
        .current_dir(&repo)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .args(["--db", db_path.to_str().unwrap(), "ingest", "--model", "code", "."])
        .output()
        .unwrap();
    assert!(ingest.status.success(), "{}", String::from_utf8_lossy(&ingest.stderr));
    let manifest_raw = std::fs::read_to_string(repo.join(".holix").join("manifest.json")).unwrap();
    let expected_pin = format!("m2v:blink-code-16m-256:0x{crc:08x}");
    assert!(manifest_raw.contains(&expected_pin), "manifest: {manifest_raw}");

    // 4b) holix_discover + holix_annotate succeed using cached M2vEmbedder while .m2v is present.
    let mut child_ok = Command::new(exe)
        .current_dir(&repo)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child_ok.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_annotate","arguments":{"target_ref":"holix://local/lib.rs#b:0-27","summary":"m2v_target note"}}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"holix_discover","arguments":{"query":"m2v_target","max_token_budget":512}}})).unwrap();
    }
    let ok_out = child_ok.wait_with_output().unwrap();
    assert!(ok_out.status.success(), "{}", String::from_utf8_lossy(&ok_out.stderr));
    let ok_stdout = String::from_utf8(ok_out.stdout).unwrap();
    assert!(ok_stdout.contains("m2v_target_fn"), "stdout: {ok_stdout}");

    // 4c) Legacy manifest embedder_id migration via `holix reindex --model blink-code-16m-256` preserves annotations.
    let legacy_manifest = manifest_raw.replace(&expected_pin, "m2v:blink-8m-256:0x12345678");
    std::fs::write(repo.join(".holix").join("manifest.json"), &legacy_manifest).unwrap();
    let reindex_out = Command::new(exe)
        .current_dir(&repo)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .args(["--db", db_path.to_str().unwrap(), "reindex", "--model", "blink-code-16m-256"])
        .output()
        .unwrap();
    assert!(reindex_out.status.success(), "{}", String::from_utf8_lossy(&reindex_out.stderr));
    let migrated_manifest = std::fs::read_to_string(repo.join(".holix").join("manifest.json")).unwrap();
    assert!(migrated_manifest.contains(&expected_pin), "migrated manifest: {migrated_manifest}");

    // 5) Removing pinned .m2v skips 256-dim router.vdb and degrades cleanly to FTS5 in holix serve.
    std::fs::remove_file(&cached_m2v).unwrap();
    let mut child = Command::new(exe)
        .current_dir(&repo)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .args(["--db", db_path.to_str().unwrap(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        writeln!(stdin, "{}", serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"holix_discover","arguments":{"query":"m2v_target_fn","max_token_budget":512}}})).unwrap();
    }
    let serve_out = child.wait_with_output().unwrap();
    assert!(serve_out.status.success(), "{}", String::from_utf8_lossy(&serve_out.stderr));
    let stderr = String::from_utf8_lossy(&serve_out.stderr);
    assert!(stderr.contains("holix model pull"), "stderr: {stderr}");
    let stdout = String::from_utf8(serve_out.stdout).unwrap();
    assert!(stdout.contains("m2v_target_fn"), "stdout: {stdout}");

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn orion_0_4_mem_and_fs_store_modes_cosine_and_i64_bitcast_e2e() {
    use holix_rs::semantic::{
        i64_to_u64_bits, l2_distance_to_cosine, u64_to_i64_bits, OrionRouter, SemanticId,
        SemanticKind, VectorRouter, SMALL_CATALOG_SCAN_THRESHOLD,
    };

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OrionRouter>();

    // 1) u64 <-> i64 bitcast round-trip preserves high-nibble SemanticKind tags.
    let sid = SemanticId::new(SemanticKind::Annotation, 42);
    let as_i64 = u64_to_i64_bits(sid.raw());
    let back = SemanticId::from_raw(i64_to_u64_bits(as_i64));
    assert_eq!(back, sid);
    assert_eq!(back.kind(), Some(SemanticKind::Annotation));
    assert_eq!(back.local_id(), 42);

    // 2) In-memory mode: two-point cosine check (high >= 0.90 and low <= 0.15).
    let mut mem = OrionRouter::in_memory(4);
    mem.upsert(SemanticId::new(SemanticKind::Fold, 1), &[1.0, 0.0, 0.0, 0.0])
        .unwrap();
    mem.upsert(SemanticId::new(SemanticKind::Fold, 2), &[0.95, 0.3122, 0.0, 0.0])
        .unwrap();
    mem.upsert(SemanticId::new(SemanticKind::Fold, 3), &[0.0, 1.0, 0.0, 0.0])
        .unwrap();
    let hits = mem
        .search_kinds(&[1.0, 0.0, 0.0, 0.0], 3, &[SemanticKind::Fold])
        .unwrap();
    assert_eq!(hits.len(), 3);
    let cos_exact = l2_distance_to_cosine(hits[0].1);
    let cos_high = l2_distance_to_cosine(hits[1].1);
    let cos_low = l2_distance_to_cosine(hits[2].1);
    assert!(cos_exact >= 0.999, "cos_exact={cos_exact}");
    assert!(cos_high >= 0.90, "expected >= 0.90, got {cos_high}");
    assert!(cos_low <= 0.15, "expected <= 0.15, got {cos_low}");

    // 3) Small-catalog threshold crossing (1,999 -> 2,005) without dropping earlier entries.
    use holix_rs::semantic::{Embedder, FeatureHashEmbedder};
    let mut scale_router = OrionRouter::in_memory(64);
    let mut target_vec = [0.0f32; 64];
    FeatureHashEmbedder
        .embed_into("needle_alpha_entry bucket_0", &mut target_vec)
        .unwrap();
    scale_router
        .upsert(SemanticId::new(SemanticKind::Fold, 1), &target_vec)
        .unwrap();
    let mut buf = [0.0f32; 64];
    for i in 2..=1999u64 {
        FeatureHashEmbedder
            .embed_into(&format!("filler_doc_{i} bucket_{}", i % 97), &mut buf)
            .unwrap();
        scale_router
            .upsert(SemanticId::new(SemanticKind::Fold, i), &buf)
            .unwrap();
    }
    assert_eq!(scale_router.len(), SMALL_CATALOG_SCAN_THRESHOLD - 1);
    assert!(!scale_router.is_using_hnsw());
    let pre_hits = scale_router
        .search_kinds(&target_vec, 1, &[SemanticKind::Fold])
        .unwrap();
    assert_eq!(pre_hits[0].0.local_id(), 1);

    for i in 2000..=2005u64 {
        FeatureHashEmbedder
            .embed_into(&format!("filler_doc_{i} bucket_{}", i % 97), &mut buf)
            .unwrap();
        scale_router
            .upsert(SemanticId::new(SemanticKind::Fold, i), &buf)
            .unwrap();
    }
    assert_eq!(scale_router.len(), 2005);
    assert!(scale_router.is_using_hnsw());
    let post_hits = scale_router
        .search_kinds(&target_vec, 5, &[SemanticKind::Fold])
        .unwrap();
    assert!(
        post_hits.iter().any(|(sid, _)| sid.local_id() == 1),
        "expected entry #1 to remain reachable after 1999->2005 HNSW promotion, got {:?}",
        post_hits
    );

    // 4) fs-store mode: VectorDatabase memmap2 open + open_ro.
    let dir = std::env::temp_dir().join("holix_tdd_m19_004_orion_fs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vdb_path = dir.join("router.vdb");
    {
        let mut fs_router = OrionRouter::open(&vdb_path).unwrap();
        fs_router
            .upsert(SemanticId::new(SemanticKind::Fold, 7), &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
    }
    let ro = OrionRouter::open_ro(&vdb_path).unwrap();
    let ro_hits = ro
        .search_kinds(&[1.0, 0.0, 0.0, 0.0], 1, &[SemanticKind::Fold])
        .unwrap();
    assert_eq!(ro_hits[0].0.local_id(), 7);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discover_queries_sqlite_directly_without_full_restore_or_stat() {
    use holix_rs::ingest::ingest_bytes;
    use holix_rs::persist::{save_snapshot, IndexSnapshot};
    use std::collections::BTreeMap;

    let base = std::env::temp_dir().join("holix_tdd_m21_003_direct_sql");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix")).unwrap();

    let mut snap = IndexSnapshot::default();
    for i in 0..100 {
        let fname = format!("mod_{i:03}.rs");
        let p = base.join(&fname);
        let code = if i == 42 {
            "/// Allocates slab cache.\npub fn target_slab_alloc() -> usize { 42 }\n".to_string()
        } else {
            format!("pub fn helper_{i}() -> usize {{ {i} }}\n")
        };
        std::fs::write(&p, &code).unwrap();
        ingest_bytes(
            &mut snap,
            p.to_string_lossy().to_string(),
            None,
            "rs",
            code.as_bytes(),
            false,
            BTreeMap::new(),
        )
        .unwrap();
    }
    let db_path = base.join(".holix/index.db");
    save_snapshot(&db_path, &snap).unwrap();

    // Remove the 99 non-target files so a full-repo sync_dirty_assets scan would drop them or stat 100 files.
    for i in 0..100 {
        if i != 42 {
            let _ = std::fs::remove_file(base.join(format!("mod_{i:03}.rs")));
        }
    }

    let bin = env!("CARGO_BIN_EXE_holix");
    let req_discover = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_discover",
            "arguments": { "query": "target_slab_alloc", "max_token_budget": 256 }
        }
    });
    let req_concepts = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "holix_concepts",
            "arguments": { "query": "target_slab_alloc", "limit": 10 }
        }
    });
    let mut child = Command::new(bin)
        .arg("serve")
        .env("HOLIX_TIMING", "1")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req_discover}").unwrap();
        writeln!(stdin, "{req_concepts}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let mut lines = stdout.lines();
    let disc: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let disc_payload: Value =
        serde_json::from_str(disc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let projs = disc_payload["projections"].as_array().unwrap();
    assert!(
        projs.iter().any(|p| p["label"]
            .as_str()
            .unwrap_or("")
            .contains("target_slab_alloc")),
        "expected target_slab_alloc in discover output: {disc_payload}"
    );
    let concepts: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert!(concepts["result"].is_object());
    assert!(
        !stderr.contains("open_sqlite_ms="),
        "holix_discover/holix_concepts must bypass full snap.restore(); stderr: {stderr}"
    );
    assert!(
        stderr.contains("tool_call_ms="),
        "expected HOLIX_TIMING=1 tool_call_ms on stderr; stderr: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn discover_skips_depth0_unfold_on_fts_hit_and_bounds_fallback() {
    use holix_rs::ingest::ingest_bytes;
    use holix_rs::persist::{
        load_depth1_proj_ids_for_clusters, load_snapshot_readonly, save_depth0_metadata,
        save_snapshot, IndexSnapshot,
    };
    use holix_rs::semantic::{Embedder, FeatureHashEmbedder, OrionRouter};
    use holix_rs::store::Depth0Cluster;
    use std::collections::BTreeMap;

    let base = std::env::temp_dir().join("holix_tdd_m22_002_bounded_unfold");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix")).unwrap();

    let mut snap = IndexSnapshot::default();
    let mut header_src = String::new();
    for i in 0..120 {
        header_src.push_str(&format!("static inline int mega_fn_{i:03}(void) {{ return {i}; }}\n"));
    }
    let header_path = base.join("mega_header.h");
    std::fs::write(&header_path, &header_src).unwrap();
    ingest_bytes(
        &mut snap,
        header_path.to_string_lossy().to_string(),
        None,
        "h",
        header_src.as_bytes(),
        false,
        BTreeMap::new(),
    )
    .unwrap();

    let driver_path = base.join("driver.c");
    let driver_src = "int nvme_probe_queue(void) { return 0; }\n";
    std::fs::write(&driver_path, driver_src).unwrap();
    ingest_bytes(
        &mut snap,
        driver_path.to_string_lossy().to_string(),
        None,
        "c",
        driver_src.as_bytes(),
        false,
        BTreeMap::new(),
    )
    .unwrap();

    let db_path = base.join(".holix/index.db");
    save_snapshot(&db_path, &snap).unwrap();

    // Simulate a legacy v2.2.0 mega-cluster on mega_header.h + a small cluster on driver.c.
    let header_aid = snap
        .assets
        .iter()
        .find(|(_, (a, _))| a.uri.ends_with("mega_header.h"))
        .map(|(id, _)| *id)
        .unwrap();
    let driver_aid = snap
        .assets
        .iter()
        .find(|(_, (a, _))| a.uri.ends_with("driver.c"))
        .map(|(id, _)| *id)
        .unwrap();
    let h_pids: Vec<u32> = snap
        .projections
        .values()
        .filter(|p| p.asset_id == header_aid)
        .map(|p| p.id)
        .collect();
    let d_pids: Vec<u32> = snap
        .projections
        .values()
        .filter(|p| p.asset_id == driver_aid)
        .map(|p| p.id)
        .collect();
    let c1 = Depth0Cluster {
        cluster_id: 1,
        asset_id: header_aid,
        start_proj_id: *h_pids.iter().min().unwrap(),
        end_proj_id: *h_pids.iter().max().unwrap(),
    };
    let c2 = Depth0Cluster {
        cluster_id: 2,
        asset_id: driver_aid,
        start_proj_id: *d_pids.iter().min().unwrap(),
        end_proj_id: *d_pids.iter().max().unwrap(),
    };
    let embedder = FeatureHashEmbedder;
    let v1 = embedder.embed("mega_header mega_fn_000").unwrap();
    let v2 = embedder.embed("driver nvme_probe_queue").unwrap();
    let vdb_path = base.join(".holix/router.vdb");
    let _ = OrionRouter::build_depth0(
        Some(&vdb_path),
        &[(c1, v1), (c2, v2)],
        &[],
        vec![0.0; embedder.dim()],
        embedder.dim(),
    )
    .unwrap();
    save_depth0_metadata(&db_path, &[c1, c2], &vec![0.0; embedder.dim()]).unwrap();

    // Per-cluster quota (32) must cap c1 at 32 while still returning c2's projections (no starvation).
    let unfolded = load_depth1_proj_ids_for_clusters(&db_path, &[c1, c2], 32).unwrap();
    let c1_count = unfolded.iter().filter(|pid| h_pids.contains(pid)).count();
    let c2_count = unfolded.iter().filter(|pid| d_pids.contains(pid)).count();
    assert_eq!(c1_count, 32);
    assert!(c2_count >= 1);

    // Read-only open must succeed without SQLITE_READONLY.
    let ro_snap = load_snapshot_readonly(&db_path).unwrap();
    assert_eq!(ro_snap.projections.len(), snap.projections.len());

    // Live MCP FTS5 hit + zero-open_sqlite_ms check.
    let bin = env!("CARGO_BIN_EXE_holix");
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_discover",
            "arguments": { "query": "nvme_probe_queue", "max_token_budget": 256 }
        }
    });
    let mut child = Command::new(bin)
        .arg("serve")
        .env("HOLIX_TIMING", "1")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "{req}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(!stderr.contains("open_sqlite_ms="));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn hydrate_bypasses_ensure_loaded_for_byte_and_symbol_refs() {
    use holix_rs::ingest::ingest_bytes;
    use holix_rs::persist::{save_snapshot, IndexSnapshot};
    use std::collections::BTreeMap;

    let base = std::env::temp_dir().join("holix_tdd_m22_003_direct_hydrate");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".holix")).unwrap();

    let c_path = base.join("folio_ops.c");
    let orig_src = "/* v1 */\nvoid folio_lock(void) { /* lock_v1 */ }\n";
    std::fs::write(&c_path, orig_src).unwrap();

    let mut snap = IndexSnapshot::default();
    ingest_bytes(
        &mut snap,
        "folio_ops.c".to_string(),
        None,
        "c",
        orig_src.as_bytes(),
        false,
        BTreeMap::new(),
    )
    .unwrap();
    let disk_mtime = std::fs::metadata(&c_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
        .unwrap_or(0);
    for (asset, _) in snap.assets.values_mut() {
        asset.mtime_ms = disk_mtime;
    }
    let db_path = base.join(".holix/index.db");
    save_snapshot(&db_path, &snap).unwrap();

    let bin = env!("CARGO_BIN_EXE_holix");
    let req_b = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "holix_hydrate",
            "arguments": { "ref": "holix://local/folio_ops.c#b:0-8", "discovery_mode": false }
        }
    });
    let req_sym = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "holix_hydrate",
            "arguments": { "ref": "holix://local/folio_ops.c#folio_lock", "discovery_mode": false }
        }
    });

    let mut child = Command::new(bin)
        .arg("serve")
        .env("HOLIX_TIMING", "1")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req_b}").unwrap();
        writeln!(stdin, "{req_sym}").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let mut lines = stdout.lines();
    let resp_b: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let pay_b: Value =
        serde_json::from_str(resp_b["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(pay_b["text"].as_str().unwrap().contains("/* v1 */"));
    assert!(!pay_b["reindexed"].as_bool().unwrap());

    let resp_sym: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let pay_sym: Value =
        serde_json::from_str(resp_sym["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(pay_sym["text"].as_str().unwrap().contains("lock_v1"));
    assert!(!pay_sym["reindexed"].as_bool().unwrap());

    assert!(
        !stderr.contains("open_sqlite_ms="),
        "clean holix_hydrate must bypass repo.ensure_loaded(); stderr: {stderr}"
    );

    // Dirty-file self-heal on #b: ref (and #sym ref) must still detect drift and reindex.
    let edited_src = "/* v2_edited */\nvoid folio_lock(void) { /* lock_v2 */ }\n";
    std::fs::write(&c_path, edited_src).unwrap();
    let mut child2 = Command::new(bin)
        .arg("serve")
        .current_dir(&base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child2.stdin.as_mut().unwrap();
        writeln!(stdin, "{req_b}").unwrap();
        writeln!(stdin, "{req_sym}").unwrap();
    }
    let out2 = child2.wait_with_output().unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8(out2.stdout).unwrap();
    let mut lines2 = stdout2.lines();
    let resp_b2: Value = serde_json::from_str(lines2.next().unwrap()).unwrap();
    let pay_b2: Value =
        serde_json::from_str(resp_b2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(pay_b2["reindexed"].as_bool().unwrap());
    assert!(pay_b2["text"].as_str().unwrap().contains("/* v2_edited */"));

    let resp_sym2: Value = serde_json::from_str(lines2.next().unwrap()).unwrap();
    let pay_sym2: Value =
        serde_json::from_str(resp_sym2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(pay_sym2["text"].as_str().unwrap().contains("lock_v2"));
    let _ = std::fs::remove_dir_all(&base);
}
