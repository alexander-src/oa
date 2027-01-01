use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

static MCP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = MCP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("oa_mcp_{label}_{}_{}", std::process::id(), seq));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn python_bin() -> String {
    for bin in ["python3", "python"] {
        if matches!(
            Command::new(bin).arg("--version").output(),
            Ok(out) if out.status.success()
        ) {
            return bin.to_string();
        }
    }
    panic!("python3 or python is required to run MCP tests");
}

fn oa_bin() -> &'static str {
    env!("CARGO_BIN_EXE_oa")
}

fn read_content_length_response(reader: &mut impl BufRead) -> Value {
    let mut header = String::new();
    let mut content_len: Option<usize> = None;
    loop {
        header.clear();
        let n = reader.read_line(&mut header).expect("read response header");
        assert!(n > 0, "unexpected EOF reading Content-Length response");
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_len = Some(val.trim().parse().expect("numeric Content-Length"));
            }
        }
    }
    let len = content_len.expect("Content-Length response header");
    let mut resp_buf = vec![0u8; len];
    reader.read_exact(&mut resp_buf).expect("read framed body");
    serde_json::from_slice(&resp_buf).expect("valid JSON-RPC response")
}

#[test]
fn mcp_ndjson_roundtrip_and_tools() {
    let py = python_bin();
    let tmp = TempDir::new("ndjson");
    let dir = &tmp.path;

    for args in [
        &["init"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success());
    }
    fs::write(
        dir.join("app.py"),
        "print(sum(i * i for i in range(5000)))\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success());

    let mut child = Command::new(oa_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn oa mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    fn send_recv(stdin: &mut impl Write, reader: &mut impl BufRead, req: Value) -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("valid JSON-RPC response")
    }

    // 1. initialize
    let init_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    );
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "oa");

    // Notification (no response expected)
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    // 2. tools/list
    let list_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
    );
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "oa_init",
            "oa_profile",
            "oa_evaluate",
            "oa_checkpoint",
            "oa_ledger",
            "oa_report",
            "oa_status",
            "oa_compare",
            "oa_compare_matrix",
            "oa_bisect",
            "oa_trend",
            "oa_snapshot_diff",
            "oa_profile_diff",
            "oa_suite",
            "oa_verify",
            "oa_diff",
            "oa_discover",
            "oa_benchgen",
            "oa_doctor",
            "oa_clean",
        ]
    );
    assert_eq!(tools.len(), 20);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(
            !tool["description"].as_str().unwrap_or_default().is_empty(),
            "tool '{name}' missing description"
        );
        assert_eq!(
            tool["inputSchema"]["type"], "object",
            "tool '{name}' inputSchema must have type=object"
        );
        assert!(
            tool["inputSchema"]["properties"].is_object(),
            "tool '{name}' inputSchema missing properties object"
        );
    }
    let find_tool = |target: &str| {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(target))
            .unwrap_or_else(|| panic!("missing tool {target}"))
    };
    let compare_props = find_tool("oa_compare")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "baseline_snapshot",
        "save_snapshot",
        "label",
        "timeout_secs",
    ] {
        assert!(
            compare_props.contains_key(key),
            "oa_compare schema missing '{key}'"
        );
    }
    let matrix_props = find_tool("oa_compare_matrix")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "candidates",
        "git_refs",
        "bench",
        "pairs",
        "metric",
        "check_output",
        "timeout_secs",
    ] {
        assert!(
            matrix_props.contains_key(key),
            "oa_compare_matrix schema missing '{key}'"
        );
    }
    let bisect_props = find_tool("oa_bisect")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "good",
        "bad",
        "bench",
        "metric",
        "threshold",
        "pairs",
        "alpha",
        "timeout_secs",
        "format",
        "theme",
    ] {
        assert!(
            bisect_props.contains_key(key),
            "oa_bisect schema missing '{key}'"
        );
    }
    for tool_name in ["oa_evaluate", "oa_verify"] {
        let props = find_tool(tool_name)["inputSchema"]["properties"]
            .as_object()
            .unwrap();
        assert!(
            props.contains_key("timeout_secs"),
            "{tool_name} schema missing 'timeout_secs'"
        );
    }
    let verify_props = find_tool("oa_verify")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in ["format", "no_footer"] {
        assert!(
            verify_props.contains_key(key),
            "oa_verify schema missing '{key}'"
        );
    }
    let trend_props = find_tool("oa_trend")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in ["paths", "sort", "metric", "threshold", "alpha"] {
        assert!(
            trend_props.contains_key(key),
            "oa_trend schema missing '{key}'"
        );
    }
    let pdiff_props = find_tool("oa_profile_diff")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "base",
        "cand",
        "top",
        "min_delta",
        "inclusive",
        "format",
        "theme",
    ] {
        assert!(
            pdiff_props.contains_key(key),
            "oa_profile_diff schema missing '{key}'"
        );
    }
    let suite_props = find_tool("oa_suite")["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "config",
        "filters",
        "tags",
        "dry_run",
        "fail_fast",
        "save_snapshots",
        "format",
        "theme",
        "timeout_secs",
    ] {
        assert!(
            suite_props.contains_key(key),
            "oa_suite schema missing '{key}'"
        );
    }

    // 3. Call oa_discover via MCP
    let discover_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "oa_discover",
                "arguments": { "path": dir.to_string_lossy() }
            }
        }),
    );
    assert_eq!(discover_tool["result"]["isError"], false);
    let discover_json: Value = serde_json::from_str(
        discover_tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let langs = discover_json["languages"].as_array().unwrap();
    assert!(
        langs.iter().any(|l| l.as_str() == Some("python")),
        "expected python in discovered languages: {langs:?}"
    );

    // 4. Call oa_init via MCP
    let init_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "oa_init",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "bench_cmd": format!("{py} app.py"),
                    "warmup": 1,
                    "pairs": 3
                }
            }
        }),
    );
    assert_eq!(init_tool["result"]["isError"], false);
    let init_text = init_tool["result"]["content"][0]["text"].as_str().unwrap();
    let init_json: Value = serde_json::from_str(init_text).unwrap();
    assert_eq!(
        init_json["profile"]["profiler"],
        "python:cProfile+tracemalloc"
    );

    // 5. Call oa_status and oa_ledger via MCP
    let status_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "oa_status",
                "arguments": { "path": dir.to_string_lossy() }
            }
        }),
    );
    assert_eq!(status_tool["result"]["isError"], false);
    let status_json: Value = serde_json::from_str(
        status_tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status_json["cheat_guard_ok"], true);

    let ledger_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "oa_ledger",
                "arguments": { "path": dir.to_string_lossy() }
            }
        }),
    );
    assert_eq!(ledger_tool["result"]["isError"], false);

    let ledger_md_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 61,
            "method": "tools/call",
            "params": {
                "name": "oa_ledger",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "format": "markdown",
                    "decision": "keep",
                    "limit": 1
                }
            }
        }),
    );
    assert_eq!(ledger_md_tool["result"]["isError"], false);
    assert!(ledger_md_tool["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("# oa Optimization Ledger"));

    let ledger_csv_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 62,
            "method": "tools/call",
            "params": {
                "name": "oa_ledger",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "format": "csv",
                    "pareto_only": true
                }
            }
        }),
    );
    assert_eq!(ledger_csv_tool["result"]["isError"], false);
    assert!(ledger_csv_tool["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("id,timestamp_unix,action,verdict,pareto,"));

    // 6. Call oa_report for markdown, json, svg, and invalid format
    let report_md = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "oa_report",
                "arguments": { "path": dir.to_string_lossy(), "format": "markdown" }
            }
        }),
    );
    assert_eq!(report_md["result"]["isError"], false);
    assert!(report_md["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("# oa Optimization Report"));

    let report_json = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "oa_report",
                "arguments": { "path": dir.to_string_lossy(), "format": "json" }
            }
        }),
    );
    assert_eq!(report_json["result"]["isError"], false);
    let ledger_from_report: Value = serde_json::from_str(
        report_json["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(ledger_from_report["baseline_median_ms"].is_number());

    let report_svg = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "oa_report",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "format": "svg",
                    "theme": "light"
                }
            }
        }),
    );
    assert_eq!(report_svg["result"]["isError"], false);
    let svg_text = report_svg["result"]["content"][0]["text"].as_str().unwrap();
    assert!(svg_text.starts_with("<svg ") && svg_text.contains("</svg>"));

    let report_invalid = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "oa_report",
                "arguments": { "path": dir.to_string_lossy(), "format": "pdf" }
            }
        }),
    );
    assert_eq!(report_invalid["result"]["isError"], true);
    assert!(report_invalid["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("invalid format 'pdf'"));

    // 7. Call oa_diff (default json, patch, and invalid format)
    let diff_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "oa_diff",
                "arguments": { "path": dir.to_string_lossy() }
            }
        }),
    );
    assert_eq!(diff_tool["result"]["isError"], false);
    let diff_json: Value =
        serde_json::from_str(diff_tool["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(diff_json["changed_files"].as_array().unwrap().is_empty());

    let diff_patch = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 111,
            "method": "tools/call",
            "params": {
                "name": "oa_diff",
                "arguments": { "path": dir.to_string_lossy(), "format": "patch" }
            }
        }),
    );
    assert_eq!(diff_patch["result"]["isError"], false);
    assert_eq!(diff_patch["result"]["content"][0]["text"], "");

    let diff_invalid = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "oa_diff",
                "arguments": { "path": dir.to_string_lossy(), "format": "yaml" }
            }
        }),
    );
    assert_eq!(diff_invalid["result"]["isError"], true);
    assert!(diff_invalid["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("invalid format 'yaml'"));

    // 8. Call oa_verify (md, csv, sarif, junit, and invalid format)
    let verify_md = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 120,
            "method": "tools/call",
            "params": {
                "name": "oa_verify",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "pairs": 2,
                    "warmup": 0,
                    "format": "md",
                    "no_footer": true
                }
            }
        }),
    );
    assert_eq!(verify_md["result"]["isError"], false);
    let verify_md_text = verify_md["result"]["content"][0]["text"].as_str().unwrap();
    assert!(verify_md_text.contains("### oa verify ("));
    assert!(!verify_md_text.contains("Verified with"));

    let verify_csv = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 121,
            "method": "tools/call",
            "params": {
                "name": "oa_verify",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "pairs": 2,
                    "warmup": 0,
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(verify_csv["result"]["isError"], false);
    assert!(verify_csv["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("passed,verdict,metric,reference_commit,"));

    let verify_junit = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 122,
            "method": "tools/call",
            "params": {
                "name": "oa_verify",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "pairs": 2,
                    "warmup": 0,
                    "format": "junit"
                }
            }
        }),
    );
    assert_eq!(verify_junit["result"]["isError"], false);
    assert!(verify_junit["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("name=\"oa.verify\""));

    let verify_invalid = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 123,
            "method": "tools/call",
            "params": {
                "name": "oa_verify",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "format": "toml"
                }
            }
        }),
    );
    assert_eq!(verify_invalid["result"]["isError"], true);
    assert!(verify_invalid["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("invalid --format 'toml' for verify"));

    // 8b. Call oa_compare standalone via MCP
    let compare_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "oa_compare",
                "arguments": {
                    "cmd_a": format!("{py} -c \"print(42)\""),
                    "cmd_b": format!("{py} -c \"print(42)\""),
                    "warmup": 1,
                    "pairs": 3,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(compare_tool["result"]["isError"], false);
    let cmp_json: Value = serde_json::from_str(
        compare_tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cmp_json["outputs_identical"], true);
    assert!(cmp_json["stats"]["paired_ratio_median"].is_number());

    // 9. Call oa_doctor via MCP
    let doctor_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 140,
            "method": "tools/call",
            "params": {
                "name": "oa_doctor",
                "arguments": {}
            }
        }),
    );
    assert_eq!(doctor_tool["result"]["isError"], false);
    let doc_json: Value = serde_json::from_str(
        doctor_tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doc_json["version"], env!("CARGO_PKG_VERSION"));
    assert!(doc_json["env_audit"]["stable"].is_boolean());
    assert!(doc_json["env_audit"]["findings"].is_array());
    let doc_checks = doc_json["checks"].as_array().unwrap();
    assert!(doc_checks
        .iter()
        .any(|c| c["name"] == "rust:cargo" && c["available"] == true));

    // 10. Call oa_clean without confirm=true (must fail safely and keep .oa/)
    let clean_unconfirmed = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 141,
            "method": "tools/call",
            "params": {
                "name": "oa_clean",
                "arguments": { "path": dir.to_string_lossy() }
            }
        }),
    );
    assert_eq!(clean_unconfirmed["result"]["isError"], true);
    assert!(clean_unconfirmed["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("confirm=true"));
    assert!(dir.join(".oa").exists());

    // 11. Call oa_clean with confirm=true and delete_refs=true
    let clean_ok = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 142,
            "method": "tools/call",
            "params": {
                "name": "oa_clean",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "confirm": true,
                    "delete_refs": true
                }
            }
        }),
    );
    assert_eq!(clean_ok["result"]["isError"], false);
    let clean_json: Value =
        serde_json::from_str(clean_ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(clean_json["removed_oa_dir"], true);
    assert!(!dir.join(".oa").exists());

    // 12. Unknown tool returns isError: true
    let unknown_tool = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "oa_does_not_exist",
                "arguments": {}
            }
        }),
    );
    assert_eq!(unknown_tool["result"]["isError"], true);
    assert!(unknown_tool["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unknown tool"));

    // 10. Malformed JSON returns -32700 and keeps the server alive
    writeln!(stdin, "{{malformed json").unwrap();
    stdin.flush().unwrap();
    let mut err_line = String::new();
    reader.read_line(&mut err_line).unwrap();
    let err_resp: Value = serde_json::from_str(&err_line).unwrap();
    assert_eq!(err_resp["id"], Value::Null);
    assert_eq!(err_resp["error"]["code"], -32700);

    let ping_after = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "ping"
        }),
    );
    assert_eq!(ping_after["id"], 15);
    assert_eq!(ping_after["result"], json!({}));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn mcp_content_length_framing() {
    let mut child = Command::new(oa_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn oa mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    // Send Content-Type BEFORE Content-Length (LSP/MCP multi-header style).
    let body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "ping"
    }))
    .unwrap();
    write!(
        stdin,
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
    stdin.flush().unwrap();

    let resp = read_content_length_response(&mut reader);
    assert_eq!(resp["id"], 42);
    assert_eq!(resp["result"], json!({}));

    // Send malformed JSON inside a Content-Length frame and verify -32700 recovery.
    let bad_body = "{not json";
    write!(
        stdin,
        "Content-Length: {}\r\n\r\n{}",
        bad_body.len(),
        bad_body
    )
    .unwrap();
    stdin.flush().unwrap();

    let err_resp = read_content_length_response(&mut reader);
    assert_eq!(err_resp["id"], Value::Null);
    assert_eq!(err_resp["error"]["code"], -32700);

    // Follow with a valid Content-Length request to confirm server stayed synchronized.
    let body2 = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 43,
        "method": "ping"
    }))
    .unwrap();
    write!(stdin, "Content-Length: {}\r\n\r\n{}", body2.len(), body2).unwrap();
    stdin.flush().unwrap();

    let resp2 = read_content_length_response(&mut reader);
    assert_eq!(resp2["id"], 43);
    assert_eq!(resp2["result"], json!({}));

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn cli_mcp_help_and_strict_format_validation() {
    let help_out = Command::new(oa_bin())
        .args(["mcp", "--help"])
        .output()
        .expect("run oa mcp --help");
    assert!(help_out.status.success());
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    for tool in [
        "oa_init",
        "oa_profile",
        "oa_evaluate",
        "oa_checkpoint",
        "oa_ledger",
        "oa_report",
        "oa_status",
        "oa_compare",
        "oa_compare_matrix",
        "oa_bisect",
        "oa_trend",
        "oa_snapshot_diff",
        "oa_profile_diff",
        "oa_suite",
        "oa_verify",
        "oa_diff",
        "oa_discover",
        "oa_benchgen",
        "oa_doctor",
        "oa_clean",
    ] {
        assert!(
            help_stdout.contains(tool),
            "oa mcp --help missing tool '{tool}': {help_stdout}"
        );
    }

    let report_bad = Command::new(oa_bin())
        .args(["report", "--format", "pdf"])
        .output()
        .expect("run oa report --format pdf");
    assert!(!report_bad.status.success());
    let report_stderr = String::from_utf8_lossy(&report_bad.stderr);
    assert!(
        report_stderr.contains("invalid --format 'pdf'"),
        "unexpected stderr: {report_stderr}"
    );

    let diff_bad = Command::new(oa_bin())
        .args(["diff", "--format", "yaml"])
        .output()
        .expect("run oa diff --format yaml");
    assert!(!diff_bad.status.success());
    let diff_stderr = String::from_utf8_lossy(&diff_bad.stderr);
    assert!(
        diff_stderr.contains("invalid --format 'yaml'"),
        "unexpected stderr: {diff_stderr}"
    );
}

#[test]
fn mcp_matrix_bisect_trend_and_snapshots() {
    let py = python_bin();
    let tmp = TempDir::new("matrix_bisect_trend");
    let dir = &tmp.path;

    // Create a tiny 3-commit git repo where commit 2 introduces a deterministic output change.
    for args in [
        &["init"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success());
    }

    let commit_script = |body: &str, msg: &str| -> String {
        fs::write(dir.join("app.py"), body).unwrap();
        assert!(Command::new("git")
            .args(["add", "app.py"])
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success());
        assert!(Command::new("git")
            .args(["commit", "-m", msg])
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success());
        let out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let c1 = commit_script("print(42)\n", "baseline good");
    let c2 = commit_script("print(99)\n", "break output");
    let c3 = commit_script("print(99)\n# noop\n", "followup after break");

    let mut child = Command::new(oa_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn oa mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    fn send_recv(stdin: &mut impl Write, reader: &mut impl BufRead, req: Value) -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("valid JSON-RPC response")
    }

    let _ = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    );

    // 1. Live oa_compare_matrix with 3 candidate commands
    let matrix_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "oa_compare_matrix",
                "arguments": {
                    "candidates": [
                        format!("{py} -c \"print(42)\""),
                        format!("{py} -c \"print(40 + 2)\""),
                        format!("{py} -c \"print(21 * 2)\"")
                    ],
                    "pairs": 3,
                    "warmup": 0,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(matrix_resp["result"]["isError"], false);
    let matrix_json: Value = serde_json::from_str(
        matrix_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(matrix_json["all_outputs_identical"], true);
    assert_eq!(matrix_json["rounds"], 3);
    assert_eq!(matrix_json["candidates"].as_array().unwrap().len(), 3);

    // 1b. Live oa_compare_matrix returning ranked RFC 4180 CSV
    let matrix_csv_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 201,
            "method": "tools/call",
            "params": {
                "name": "oa_compare_matrix",
                "arguments": {
                    "candidates": [
                        format!("{py} -c \"print(42)\""),
                        format!("{py} -c \"print(40 + 2)\"")
                    ],
                    "pairs": 3,
                    "warmup": 0,
                    "check_output": true,
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(matrix_csv_resp["result"]["isError"], false);
    let matrix_csv_txt = matrix_csv_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        matrix_csv_txt.starts_with(
            "rank,label,command,median_ms,p95_ms,iqr_ms,cv_pct,peak_rss_kib,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,verdict,rss_delta_pct,outputs_identical\n"
        ) && matrix_csv_txt.contains("BASELINE"),
        "unexpected oa_compare_matrix csv: {matrix_csv_txt}"
    );

    // 2. Live oa_compare single-command save_snapshot x2 + baseline_snapshot comparison
    let snap1 = dir.join("snap1.json");
    let snap2 = dir.join("snap2.json");

    let save1_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "oa_compare",
                "arguments": {
                    "cmd_a": format!("{py} -c \"print(42)\""),
                    "save_snapshot": snap1.to_string_lossy(),
                    "label": "v1",
                    "pairs": 4,
                    "warmup": 0
                }
            }
        }),
    );
    assert_eq!(save1_resp["result"]["isError"], false);
    assert!(snap1.is_file(), "snap1.json should be written");
    let snap1_json: Value =
        serde_json::from_str(save1_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(snap1_json["label"], "v1");
    assert_eq!(snap1_json["wall_ms"].as_array().unwrap().len(), 4);

    let save2_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "oa_compare",
                "arguments": {
                    "cmd_a": format!("{py} -c \"print(42)\""),
                    "save_snapshot": snap2.to_string_lossy(),
                    "label": "v2",
                    "pairs": 4,
                    "warmup": 0
                }
            }
        }),
    );
    assert_eq!(save2_resp["result"]["isError"], false);
    assert!(snap2.is_file(), "snap2.json should be written");

    let vs_snap_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "oa_compare",
                "arguments": {
                    "baseline_snapshot": snap1.to_string_lossy(),
                    "cmd_b": format!("{py} -c \"print(42)\""),
                    "label": "cand",
                    "pairs": 4,
                    "warmup": 0,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(vs_snap_resp["result"]["isError"], false);
    let vs_snap_json: Value = serde_json::from_str(
        vs_snap_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(vs_snap_json["outputs_identical"], true);
    assert!(vs_snap_json["stats"]["paired_ratio_median"].is_number());

    // 3. Live oa_trend across the 2 saved snapshots
    let trend_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "oa_trend",
                "arguments": {
                    "paths": [
                        snap1.to_string_lossy(),
                        snap2.to_string_lossy()
                    ],
                    "sort": "none",
                    "metric": "wall",
                    "threshold": 5.0,
                    "alpha": 0.05
                }
            }
        }),
    );
    assert_eq!(trend_resp["result"]["isError"], false);
    let trend_json: Value =
        serde_json::from_str(trend_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(trend_json["snapshot_count"], 2);
    assert_eq!(trend_json["baseline_label"], "v1");
    assert_eq!(trend_json["latest_label"], "v2");
    assert_eq!(trend_json["points"].as_array().unwrap().len(), 2);

    // 3b. Live oa_trend with format="csv" and format="sarif"
    let trend_csv_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 601,
            "method": "tools/call",
            "params": {
                "name": "oa_trend",
                "arguments": {
                    "paths": [snap1.to_string_lossy(), snap2.to_string_lossy()],
                    "sort": "none",
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(trend_csv_resp["result"]["isError"], false);
    let trend_csv = trend_csv_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(trend_csv.starts_with("index,label,created_at,git_sha,"));
    assert_eq!(trend_csv.lines().count(), 3);

    let trend_sarif_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 602,
            "method": "tools/call",
            "params": {
                "name": "oa_trend",
                "arguments": {
                    "paths": [snap1.to_string_lossy(), snap2.to_string_lossy()],
                    "sort": "none",
                    "format": "sarif"
                }
            }
        }),
    );
    assert_eq!(trend_sarif_resp["result"]["isError"], false);
    let trend_sarif: Value = serde_json::from_str(
        trend_sarif_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(trend_sarif["version"], "2.1.0");
    assert!(trend_sarif["runs"][0]["results"].is_array());

    // 4. Live oa_bisect over the 3-commit repo (deterministic check_output culprit)
    let bisect_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "oa_bisect",
                "arguments": {
                    "path": dir.to_string_lossy(),
                    "good": c1,
                    "bad": c3,
                    "bench": format!("{py} app.py"),
                    "pairs": 4,
                    "warmup": 0,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(bisect_resp["result"]["isError"], false);
    let bisect_json: Value = serde_json::from_str(
        bisect_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bisect_json["regression_found"], true);
    assert_eq!(bisect_json["culprit"]["sha"], c2);
    assert_eq!(bisect_json["culprit"]["subject"], "break output");
    assert_eq!(bisect_json["culprit"]["outputs_identical"], false);

    // 4b. Live oa_profile_diff over two folded stack files
    let pf_base = dir.join("base.folded");
    let pf_cand = dir.join("cand.folded");
    fs::write(&pf_base, "main;parse 70\nmain;emit 30\n").unwrap();
    fs::write(&pf_cand, "main;parse 30\nmain;emit 50\nmain;cache 20\n").unwrap();
    let pdiff_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 75,
            "method": "tools/call",
            "params": {
                "name": "oa_profile_diff",
                "arguments": {
                    "base": pf_base.to_string_lossy(),
                    "cand": pf_cand.to_string_lossy(),
                    "top": 10,
                    "min_delta": 1.0
                }
            }
        }),
    );
    assert_eq!(pdiff_resp["result"]["isError"], false);
    let pdiff_json: Value =
        serde_json::from_str(pdiff_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pdiff_json["regressed_count"], 1);
    assert_eq!(pdiff_json["improved_count"], 1);
    assert_eq!(pdiff_json["added_count"], 1);

    let pdiff_csv_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 750,
            "method": "tools/call",
            "params": {
                "name": "oa_profile_diff",
                "arguments": {
                    "base": pf_base.to_string_lossy(),
                    "cand": pf_cand.to_string_lossy(),
                    "top": 10,
                    "min_delta": 1.0,
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(pdiff_csv_resp["result"]["isError"], false);
    let pdiff_csv_txt = pdiff_csv_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        pdiff_csv_txt.starts_with(
            "frame,baseline_pct,candidate_pct,delta_pct,baseline_samples,candidate_samples,status\n"
        ) && pdiff_csv_txt.contains("parse,70.00,30.00,-40.00,70,30,improved\n"),
        "unexpected oa_profile_diff csv: {pdiff_csv_txt}"
    );

    // 4c. Live oa_suite via MCP (dry_run and live execution)
    let suite_cfg = dir.join("oa.toml");
    fs::write(
        &suite_cfg,
        format!(
            "[defaults]\nruns = 3\nwarmup = 0\n\n\
             [[bench]]\nname = \"mcp_smoke\"\nbaseline = '{py} app.py'\ncandidate = '{py} app.py'\n"
        ),
    )
    .unwrap();
    let suite_dry = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 76,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy(),
                    "dry_run": true
                }
            }
        }),
    );
    assert_eq!(suite_dry["result"]["isError"], false);
    let suite_dry_json: Value =
        serde_json::from_str(suite_dry["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(suite_dry_json["dry_run"], true);
    assert_eq!(suite_dry_json["selected_benches"], 1);

    let suite_live = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(suite_live["result"]["isError"], false);
    let suite_live_json: Value =
        serde_json::from_str(suite_live["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(suite_live_json["passed"], true);
    assert_eq!(suite_live_json["executed_benches"], 1);

    let suite_csv = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 78,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy(),
                    "dry_run": true,
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(suite_csv["result"]["isError"], false);
    let suite_csv_txt = suite_csv["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        suite_csv_txt.starts_with("name,status,passed,metric,")
            && suite_csv_txt.contains("mcp_smoke,SKIPPED,true,"),
        "unexpected oa_suite csv output: {suite_csv_txt}"
    );

    let suite_sum = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 780,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy(),
                    "dry_run": true,
                    "summary": true
                }
            }
        }),
    );
    assert_eq!(suite_sum["result"]["isError"], false);
    let suite_sum_json: Value =
        serde_json::from_str(suite_sum["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(suite_sum_json["passed"], true);
    assert_eq!(suite_sum_json["skipped_count"], 1);
    assert_eq!(suite_sum_json["failed_total"], 0);

    let suite_list_json_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 781,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy(),
                    "list_only": true
                }
            }
        }),
    );
    assert_eq!(suite_list_json_resp["result"]["isError"], false);
    let suite_list_json: Value = serde_json::from_str(
        suite_list_json_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(suite_list_json["valid"], true);
    assert_eq!(suite_list_json["selected_benches"], 1);
    assert_eq!(suite_list_json["benches"][0]["name"], "mcp_smoke");
    assert_eq!(suite_list_json["benches"][0]["runs"], 3);

    let suite_list_csv_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 782,
            "method": "tools/call",
            "params": {
                "name": "oa_suite",
                "arguments": {
                    "config": suite_cfg.to_string_lossy(),
                    "list_only": true,
                    "format": "csv"
                }
            }
        }),
    );
    assert_eq!(suite_list_csv_resp["result"]["isError"], false);
    let suite_list_csv = suite_list_csv_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        suite_list_csv.starts_with("name,baseline,baseline_snapshot,candidate,")
            && suite_list_csv.contains("mcp_smoke,"),
        "unexpected oa_suite list_only csv: {suite_list_csv}"
    );

    // 4d. Live oa_snapshot_diff via MCP (JSON + JUnit + SARIF + CSV)
    let diff_base = dir.join("diff_base.json");
    let diff_cand = dir.join("diff_cand.json");
    let write_diff_snap = |p: &std::path::Path, label: &str, wall: Vec<f64>, rss: Vec<u64>| {
        let sum = oa::stats::summarize(&wall);
        let rss_f64: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
        let rss_sum = oa::stats::summarize(&rss_f64);
        fs::write(
            p,
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "created_at": "2026-11-30T00:00:00Z",
                "created_at_unix": 1796000000u64,
                "label": label,
                "command": "bench",
                "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI", "logical_cpus": 4 },
                "wall_ms": wall,
                "peak_rss_kib": rss,
                "wall_summary": sum,
                "peak_rss_summary": rss_sum,
                "peak_rss_median_kib": rss[0],
                "stdout_sha256": "a".repeat(64)
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_diff_snap(
        &diff_base,
        "v1",
        vec![20.0, 20.1, 19.9, 20.0, 20.2, 19.8, 20.0, 20.1],
        vec![8000, 8010, 7990, 8000, 8005, 7995, 8000, 8000],
    );
    write_diff_snap(
        &diff_cand,
        "v2",
        vec![30.0, 30.2, 29.8, 30.1, 29.9, 30.0, 30.1, 29.9],
        vec![10000, 10010, 9990, 10000, 10005, 9995, 10000, 10000],
    );
    let sdiff_json_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 79,
            "method": "tools/call",
            "params": {
                "name": "oa_snapshot_diff",
                "arguments": {
                    "baseline": diff_base.to_string_lossy(),
                    "candidate": diff_cand.to_string_lossy(),
                    "max_regression_pct": 5.0,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(sdiff_json_resp["result"]["isError"], false);
    let sdiff_json: Value = serde_json::from_str(
        sdiff_json_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sdiff_json["verdict"], "SLOWER");
    assert_eq!(sdiff_json["outputs_identical"], true);

    let sdiff_junit_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 80,
            "method": "tools/call",
            "params": {
                "name": "oa_snapshot_diff",
                "arguments": {
                    "baseline": diff_base.to_string_lossy(),
                    "candidate": diff_cand.to_string_lossy(),
                    "format": "junit"
                }
            }
        }),
    );
    assert_eq!(sdiff_junit_resp["result"]["isError"], false);
    let sdiff_junit = sdiff_junit_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(sdiff_junit.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(sdiff_junit.contains("OA001"));

    // 5. Invalid-argument JSON-RPC tool error checks
    for (id, tool_name, arguments, expected_substr) in [
        (
            8,
            "oa_compare_matrix",
            json!({ "candidates": ["echo only_one"] }),
            "at least 2",
        ),
        (
            801,
            "oa_compare_matrix",
            json!({ "candidates": ["echo a", "echo b"], "format": "xml" }),
            "invalid format",
        ),
        (
            9,
            "oa_bisect",
            json!({ "good": "HEAD~1", "bad": "HEAD" }),
            "bench",
        ),
        (
            901,
            "oa_bisect",
            json!({ "good": "HEAD~1", "bad": "HEAD", "bench": "echo hi", "format": "xml" }),
            "invalid --format",
        ),
        (10, "oa_trend", json!({ "paths": [] }), "paths"),
        (
            11,
            "oa_compare",
            json!({ "baseline_snapshot": snap1.to_string_lossy(), "git_a": "HEAD", "bench_cmd": "echo hi" }),
            "baseline_snapshot",
        ),
        (
            12,
            "oa_profile_diff",
            json!({ "base": pf_base.to_string_lossy() }),
            "cand",
        ),
        (
            13,
            "oa_snapshot_diff",
            json!({ "baseline": diff_base.to_string_lossy() }),
            "candidate",
        ),
        (
            14,
            "oa_snapshot_diff",
            json!({
                "baseline": diff_base.to_string_lossy(),
                "candidate": diff_cand.to_string_lossy(),
                "min_speedup": 1.05,
                "min_effect_pct": 5.0
            }),
            "min_speedup",
        ),
        (
            15,
            "oa_compare",
            json!({
                "cmd_a": "echo a",
                "cmd_b": "echo b",
                "timeout_secs": 0.0
            }),
            "timeout",
        ),
        (
            16,
            "oa_compare",
            json!({
                "cmd_a": format!("{py} -c \"import time; time.sleep(10)\""),
                "cmd_b": format!("{py} -c \"import time; time.sleep(10)\""),
                "warmup": 0,
                "pairs": 3,
                "timeout_secs": 0.25
            }),
            "timed out",
        ),
        (
            17,
            "oa_compare",
            json!({
                "cmd_a": "echo a",
                "cmd_b": "echo b",
                "prepare_cmd": "   "
            }),
            "--prepare",
        ),
    ] {
        let err_resp = send_recv(
            &mut stdin,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": arguments
                }
            }),
        );
        assert_eq!(
            err_resp["result"]["isError"], true,
            "expected isError=true for {tool_name}"
        );
        let msg = err_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg.contains(expected_substr),
            "expected '{expected_substr}' in error for {tool_name}, got: {msg}"
        );
    }

    // Live oa_compare with prepare_cmd resetting a consumed state file before every sample
    let mcp_state = dir.join("mcp_prep_state.txt");
    let mcp_prep = dir.join("mcp_prep.py");
    let mcp_work = dir.join("mcp_work.py");
    fs::write(
        &mcp_prep,
        "import pathlib, sys\npathlib.Path(sys.argv[1]).write_text('ok', encoding='utf-8')\n",
    )
    .unwrap();
    fs::write(
        &mcp_work,
        "import pathlib, sys\np = pathlib.Path(sys.argv[1])\nassert p.exists()\nprint(p.read_text(encoding='utf-8'))\np.unlink()\n",
    )
    .unwrap();
    let st_arg = mcp_state.display().to_string().replace('\\', "/");
    let prep_call = format!(
        "{py} \"{}\" \"{}\"",
        mcp_prep.display().to_string().replace('\\', "/"),
        st_arg
    );
    let work_call = format!(
        "{py} \"{}\" \"{}\"",
        mcp_work.display().to_string().replace('\\', "/"),
        st_arg
    );
    let prep_ok_resp = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 18,
            "method": "tools/call",
            "params": {
                "name": "oa_compare",
                "arguments": {
                    "cmd_a": work_call,
                    "cmd_b": work_call,
                    "prepare_cmd": prep_call,
                    "warmup": 0,
                    "pairs": 3,
                    "check_output": true
                }
            }
        }),
    );
    assert_eq!(prep_ok_resp["result"]["isError"], false);
    let prep_ok_json: Value = serde_json::from_str(
        prep_ok_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(prep_ok_json["outputs_identical"], true);

    // oa_discover and oa_doctor optional format (md, csv, and invalid rejection)
    let disc_md = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 19,
            "method": "tools/call",
            "params": {
                "name": "oa_discover",
                "arguments": { "path": dir.to_string_lossy(), "format": "md" }
            }
        }),
    );
    assert_eq!(disc_md["result"]["isError"], false);
    assert!(disc_md["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("### oa discover"));

    let doc_csv = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "oa_doctor",
                "arguments": { "format": "csv" }
            }
        }),
    );
    assert_eq!(doc_csv["result"]["isError"], false);
    assert!(doc_csv["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("section,name,status,available,detail\n"));

    let doc_bad = send_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "oa_doctor",
                "arguments": { "format": "xml" }
            }
        }),
    );
    assert_eq!(doc_bad["result"]["isError"], true);

    drop(stdin);
    assert!(child.wait().unwrap().success());
}
