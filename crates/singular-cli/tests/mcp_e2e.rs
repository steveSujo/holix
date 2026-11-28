use std::io::{BufReader, Cursor, Write};
use std::process::{Command, Stdio};

use serde_json::Value;

#[test]
fn e2e_mcp_stdio_ingest_discover_unfold_hydrate_annotate() {
    let base = std::env::temp_dir().join("singular_m7_e2e_workspace");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let rs_path = base.join("lib.rs");
    let md_path = base.join("notes.md");
    let pdf_path = base.join("paper.pdf");
    let db_path = base.join(".singular").join("index.db");

    std::fs::write(&rs_path, "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
    std::fs::write(&md_path, "# Spec\nAnswer is 42.\n").unwrap();
    std::fs::write(&pdf_path, b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n").unwrap();

    let exe = env!("CARGO_BIN_EXE_singular");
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
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"singular_ingest","arguments":{"path":base}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"singular_discover","arguments":{"query":"answer","max_token_budget":512}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"singular_unfold","arguments":{"requested_depth":2,"max_token_budget":512}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"singular_hydrate","arguments":{"proj_id":1}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"singular_hydrate","arguments":{"proj_id":1,"discovery_mode":true}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"singular_annotate","arguments":{"author":"e2e","summary":"Verified","concept_node_id":1,"concept_rank":1,"concept_label":"Answer","evidence_proj_ids":[1]}}}),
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
    assert_eq!(tools.len(), 5);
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
