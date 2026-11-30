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
            "oa_verify",
            "oa_diff",
            "oa_discover",
            "oa_benchgen",
            "oa_doctor",
            "oa_clean",
        ]
    );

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

    // 8. Call oa_compare standalone via MCP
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
