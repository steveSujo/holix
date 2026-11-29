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
        .current_dir(&mount_dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(bin)
        .args(["ingest", "."])
        .current_dir(&local_dir)
        .status()
        .unwrap()
        .success());

    // Mount mount_docs into local_dir via `holix mount`
    assert!(Command::new(bin)
        .args(["mount", "docs", mount_dir.to_str().unwrap()])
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
