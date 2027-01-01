use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::benchgen::{generate_benchmark, BenchGenParams};
use crate::bisect::{
    bisect_regression, render_bisect_csv, render_bisect_markdown, render_bisect_text, BisectFormat,
    BisectParams,
};
use crate::discover::{
    discover_repo, render_discover_csv, render_discover_markdown, render_discover_text,
    DiscoverFormat,
};
use crate::doctor::{
    render_doctor_csv, render_doctor_markdown, render_doctor_text, run_doctor, DoctorFormat,
};
use crate::guard::EquivalencePolicy;
use crate::html::{
    render_bisect_html, render_compare_html, render_profile_diff_html, render_suite_html,
    render_trend_html,
};
use crate::junit::{
    render_compare_junit, render_matrix_junit, render_suite_junit, render_trend_junit,
    render_verify_junit,
};
use crate::profile_diff::{
    render_profile_diff_csv, render_profile_diff_markdown, render_profile_diff_text,
    run_profile_diff, ProfileDiffFormat, ProfileDiffParams,
};
use crate::runner::{
    normalize_cleanup_cmd, normalize_prepare_cmd, validate_timeout_secs, ScopedCommandTimeout,
};
use crate::session::{
    checkpoint_session, clean_session, compare_commands_with_snapshot, compare_git_matrix,
    compare_git_revs_with_snapshot, compare_matrix, evaluate_session, export_diff,
    filter_ledger_response, get_ledger, init_session, profile_session, render_compare_csv,
    render_compare_markdown_with_footer, render_compare_sarif, render_ledger_csv,
    render_ledger_markdown, render_ledger_text, render_markdown_report,
    render_matrix_markdown_with_footer, render_matrix_sarif, render_matrix_summary_csv,
    render_svg_report, render_verify_csv, render_verify_markdown_with_footer, render_verify_sarif,
    render_verify_text, session_status, verify_session, CheckpointAction, CheckpointParams,
    CompareGitMatrixParams, CompareGitParams, CompareMatrixParams, CompareParams, EvaluateParams,
    InitParams, LedgerDecision, LedgerFormat, LedgerQuery, MetricTarget, ProfileParams,
    VerifyFormat, VerifyParams,
};
use crate::suite::{
    list_suite, render_suite_csv, render_suite_list_csv, render_suite_list_markdown,
    render_suite_list_text, render_suite_markdown, render_suite_sarif, render_suite_summary_csv,
    render_suite_summary_markdown, render_suite_summary_text, render_suite_text, run_suite,
    summarize_suite, SuiteFormat, SuiteRunParams,
};
use crate::svg::{render_compare_svg, SvgTheme};
use crate::trend::{
    capture_snapshot, compare_against_snapshot, diff_snapshots, render_snapshot_diff_text,
    render_trend_csv, render_trend_markdown, render_trend_sarif, render_trend_text, run_trend,
    save_snapshot, CaptureSnapshotParams, CompareSnapshotParams, SnapshotDiffFormat,
    SnapshotDiffParams, TrendFormat, TrendParams, TrendSort,
};

/// Maximum allowed `Content-Length` payload size (16 MiB) to prevent OOM on corrupt framing.
const MAX_RPC_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
const MAX_RPC_HEADERS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Ndjson,
    ContentLength,
}

enum RpcInput {
    Message(Value, Framing),
    ParseError { framing: Framing, detail: String },
}

fn parse_header_line(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (name, value) = line.split_once(':')?;
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphabetic()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return None;
    }
    Some((name, value.trim()))
}

fn parse_content_length_value(val: &str) -> io::Result<usize> {
    let content_len: usize = val
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header"))?;
    if content_len > MAX_RPC_CONTENT_LENGTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Content-Length {content_len} exceeds maximum allowed size of {MAX_RPC_CONTENT_LENGTH} bytes"
            ),
        ));
    }
    Ok(content_len)
}

fn read_rpc_message<R: BufRead>(reader: &mut R) -> io::Result<Option<RpcInput>> {
    let mut first_line = String::new();
    loop {
        first_line.clear();
        let n = reader.read_line(&mut first_line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((first_name, first_val)) = parse_header_line(trimmed) {
            let mut content_len: Option<usize> = None;
            if first_name.eq_ignore_ascii_case("content-length") {
                content_len = Some(parse_content_length_value(first_val)?);
            }

            let mut header_count = 1usize;
            let mut header_line = String::new();
            loop {
                header_line.clear();
                let hn = reader.read_line(&mut header_line)?;
                if hn == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF while reading MCP headers",
                    ));
                }
                let h_trimmed = header_line.trim();
                if h_trimmed.is_empty() {
                    break;
                }
                header_count += 1;
                if header_count > MAX_RPC_HEADERS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("too many MCP headers (max {MAX_RPC_HEADERS})"),
                    ));
                }
                let Some((name, val)) = parse_header_line(h_trimmed) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("malformed MCP header line: {h_trimmed}"),
                    ));
                };
                if name.eq_ignore_ascii_case("content-length") {
                    let parsed = parse_content_length_value(val)?;
                    if let Some(prev) = content_len {
                        if prev != parsed {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "conflicting Content-Length headers",
                            ));
                        }
                    }
                    content_len = Some(parsed);
                }
            }

            let content_len = content_len.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
            })?;
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body)?;
            return match serde_json::from_slice(&body) {
                Ok(val) => Ok(Some(RpcInput::Message(val, Framing::ContentLength))),
                Err(e) => Ok(Some(RpcInput::ParseError {
                    framing: Framing::ContentLength,
                    detail: e.to_string(),
                })),
            };
        }

        return match serde_json::from_str(trimmed) {
            Ok(val) => Ok(Some(RpcInput::Message(val, Framing::Ndjson))),
            Err(e) => Ok(Some(RpcInput::ParseError {
                framing: Framing::Ndjson,
                detail: e.to_string(),
            })),
        };
    }
}

fn write_rpc_message<W: Write>(writer: &mut W, msg: &Value, framing: Framing) -> io::Result<()> {
    let payload = serde_json::to_string(msg).map_err(io::Error::other)?;
    match framing {
        Framing::ContentLength => {
            write!(
                writer,
                "Content-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )?;
        }
        Framing::Ndjson => {
            writeln!(writer, "{payload}")?;
        }
    }
    writer.flush()
}

fn tool_schemas() -> Value {
    Value::Array(vec![
        json!({
            "name": "oa_init",
            "description": "Initialize an oa optimization session in a git repository: locks protected test/bench files, snapshots baseline/best shadow worktrees, captures baseline timing and output SHA-256, and returns the initial hotspot profile.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository path (defaults to current working directory)." },
                    "bench_cmd": { "type": "string", "description": "Deterministic command whose wall time will be optimized." },
                    "test_cmd": { "type": "string", "description": "Optional test suite command required to pass before accepting changes." },
                    "build_cmd": { "type": "string", "description": "Optional build command executed before benchmarking or profiling." },
                    "prepare_cmd": { "type": "string", "description": "Optional shell command executed before each warmup and timed run (not timed)." },
                    "cleanup_cmd": { "type": "string", "description": "Optional shell command executed after each warmup and timed run (not timed)." },
                    "profile_cmd": { "type": "string", "description": "Optional profiler command (defaults to bench_cmd)." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"], "description": "Primary optimization target: wall (median latency ms, default), rss (peak memory KiB), or pareto (joint wall+RSS without regressions)." },
                    "max_rss_regression": { "type": "number", "description": "Optional guardrail ratio rejecting candidate if peak RSS exceeds ratio x reference (e.g. 1.05 allows +5%). Defaults to 1.05 under pareto." },
                    "max_wall_regression": { "type": "number", "description": "Optional guardrail ratio rejecting candidate if wall time exceeds ratio x reference (e.g. 1.05 allows +5%). Defaults to 1.05 under pareto." },
                    "output_files": { "type": "array", "items": { "type": "string" }, "description": "Relative output file paths whose SHA-256 must match baseline." },
                    "lock_files": { "type": "array", "items": { "type": "string" }, "description": "Extra file paths locked by Cheat Guard against edits." },
                    "auto_lock_tests": { "type": "boolean", "description": "Automatically lock tracked test/bench files (default true)." },
                    "ignore_substrings": { "type": "array", "items": { "type": "string" }, "description": "Optional line substrings to ignore in normalized stdout/file equivalence mode." },
                    "oracle_cmd": { "type": "string", "description": "Optional external oracle command used instead of exact SHA-256 matching." },
                    "min_speedup": { "type": "number", "description": "Minimum 95% CI lower-bound speedup ratio to accept (default 1.03)." },
                    "alpha": { "type": "number", "description": "Mann-Whitney U two-sided significance threshold (default 0.01)." },
                    "warmup": { "type": "integer", "description": "Interleaved warmup pairs before timed pairs (default 2)." },
                    "pairs": { "type": "integer", "description": "Number of measured interleaved A/B pairs (default 10)." },
                    "pin_core": { "type": "integer", "description": "Optional Linux CPU core ID for taskset pinning." },
                    "allow_dirty": { "type": "boolean", "description": "Allow starting on a dirty working tree by snapshotting refs/oa/pre-session." }
                },
                "required": ["bench_cmd"]
            }
        }),
        json!({
            "name": "oa_profile",
            "description": "Profile an active session or any standalone command (via cmd) and return ranked hotspots with source snippets, allocation sites, bottleneck classification, and optional hotspot deltas vs baseline or best.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "cmd": { "type": "string", "description": "Optional standalone command to profile without initializing a session." },
                    "mode": { "type": "string", "enum": ["auto", "python", "node", "go", "perf", "sample", "native", "heaptrack"] },
                    "top_k": { "type": "integer", "description": "Maximum number of hotspots to return (default 10)." },
                    "diff_from": { "type": "string", "enum": ["baseline", "best"], "description": "Optional baseline or best profile to diff hotspots against." },
                    "skip_build": { "type": "boolean" },
                    "heap_track": { "type": "boolean", "description": "Linux only: attach native LD_PRELOAD peak-live heap interposer for exact file:line allocation attribution." }
                }
            }
        }),
        json!({
            "name": "oa_evaluate",
            "description": "Evaluate the current working tree: enforces Cheat Guard locks, runs build/tests/equivalence gate, then runs balanced interleaved A/B pairs against best or baseline to return a statistically grounded verdict.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "compare_against": { "type": "string", "enum": ["best", "baseline"], "description": "Reference worktree to interleave against (default best)." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"], "description": "Optional metric override for this evaluation (wall, rss, or pareto)." },
                    "max_rss_regression": { "type": "number" },
                    "max_wall_regression": { "type": "number" },
                    "pairs": { "type": "integer" },
                    "warmup": { "type": "integer" },
                    "min_speedup": { "type": "number" },
                    "alpha": { "type": "number" },
                    "timeout_secs": { "type": "number", "description": "Optional per-run command timeout in seconds (must be > 0)." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "markdown", "csv", "sarif", "junit"], "description": "Output format: json (default), text, md, csv, sarif, or junit." },
                    "no_footer": { "type": "boolean", "description": "Omit the one-line attribution footer when format is 'md' or 'markdown'." }
                }
            }
        }),
        json!({
            "name": "oa_checkpoint",
            "description": "Keep a verified optimization (advancing refs/oa/best and the shadow worktree) or revert the working tree to refs/oa/best and record the dead end in the experiment ledger.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "action": { "type": "string", "enum": ["keep", "revert"] },
                    "hypothesis": { "type": "string", "description": "Concise description of the optimization attempt." },
                    "dead_end": { "type": "string", "description": "Optional explanation of why a reverted attempt failed." },
                    "force": { "type": "boolean", "description": "Override a non-KEEP_RECOMMENDED verdict when keeping (never overrides Cheat Guard)." }
                },
                "required": ["action", "hypothesis"]
            }
        }),
        json!({
            "name": "oa_ledger",
            "description": "Return the optimization experiment ledger, Pareto frontier IDs, cumulative speedup, and ruled-out dead ends, with optional decision/Pareto filtering and format export.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "format": { "type": "string", "enum": ["json", "text", "markdown", "md", "csv"], "description": "Output format (default json)." },
                    "decision": { "type": "string", "enum": ["all", "keep", "revert"], "description": "Filter ledger entries by decision (default all)." },
                    "pareto_only": { "type": "boolean", "description": "Keep only Pareto-frontier experiments." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of entries to return." }
                }
            }
        }),
        json!({
            "name": "oa_report",
            "description": "Generate a PR-ready Markdown, JSON, or shareable dark/light SVG optimization report with host specs, verified SHA-256 equivalence, experiment table, and reproduce command.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "format": { "type": "string", "enum": ["markdown", "json", "svg"] },
                    "theme": { "type": "string", "enum": ["dark", "light"], "description": "SVG color theme when format is 'svg' (default dark)." }
                }
            }
        }),
        json!({
            "name": "oa_status",
            "description": "Inspect live session status: metric target, cumulative gain, Cheat Guard lock health, modified files vs best, and diff stat vs baseline.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "oa_compare",
            "description": "Run a standalone balanced interleaved A/B comparison of two commands (cmd_a + cmd_b), two git revisions (git_a + optional git_b + bench_cmd), a candidate vs a saved baseline snapshot (baseline_snapshot + cmd_b/bench_cmd), or capture a portable single-command baseline snapshot (save_snapshot + cmd_a/bench_cmd).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "cmd_a": { "type": "string", "description": "Baseline/reference shell command (when not using git_a or baseline_snapshot)." },
                    "cmd_b": { "type": "string", "description": "Candidate shell command (when not using git_a)." },
                    "git_a": { "type": "string", "description": "Base git revision (e.g. 'main' or commit SHA) for detached worktree comparison." },
                    "git_b": { "type": "string", "description": "Optional candidate git revision (defaults to current working tree)." },
                    "bench_cmd": { "type": "string", "description": "Benchmark command executed in both revisions (when git_a is set) or snapshot mode." },
                    "build_cmd": { "type": "string", "description": "Optional build command executed once per worktree when git_a is set." },
                    "prepare_cmd": { "type": "string", "description": "Optional shell command executed before each warmup and timed run (not timed)." },
                    "cleanup_cmd": { "type": "string", "description": "Optional shell command executed after each warmup and timed run (not timed)." },
                    "copy_files": { "type": "array", "items": { "type": "string" }, "description": "Optional untracked relative files to copy into detached worktrees." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional environment variables (KEY -> VALUE) applied to build and benchmark runs." },
                    "baseline_snapshot": { "type": "string", "description": "Optional path to a saved baseline JSON snapshot file to compare a candidate command against." },
                    "save_snapshot": { "type": "string", "description": "Optional path to save the captured baseline (or single-command) portable JSON snapshot." },
                    "label": { "type": "string", "description": "Optional label stored in saved snapshot or candidate output." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"] },
                    "max_rss_regression": { "type": "number" },
                    "max_wall_regression": { "type": "number" },
                    "pairs": { "type": "integer", "description": "Interleaved A/B pairs or snapshot runs (default 10)." },
                    "warmup": { "type": "integer", "description": "Warmup runs/pairs (default 2)." },
                    "min_speedup": { "type": "number" },
                    "alpha": { "type": "number" },
                    "pin_core": { "type": "integer" },
                    "timeout_secs": { "type": "number", "description": "Optional per-run command timeout in seconds (must be > 0)." },
                    "check_output": { "type": "boolean", "description": "Fail if stdout SHA-256 differs between baseline/snapshot and candidate." },
                    "heap_track": { "type": "boolean", "description": "Linux: capture native LD_PRELOAD peak-live heap diff across A and B." }
                }
            }
        }),
        json!({
            "name": "oa_compare_matrix",
            "description": "Run a multi-candidate cyclic round-robin interleaved matrix comparison across 2+ shell commands (candidates) or 2+ git revisions (git_refs + bench) to cancel host drift and rank implementations statistically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Working directory or git repository path." },
                    "candidates": { "type": "array", "items": { "type": "string" }, "description": "Array of 2+ shell commands to compare in cyclic round-robin order (first entry is the baseline)." },
                    "git_refs": { "type": "array", "items": { "type": "string" }, "description": "Array of 2+ git revisions to benchmark in detached shadow worktrees (requires bench)." },
                    "bench": { "type": "string", "description": "Benchmark command executed in each revision when git_refs is set." },
                    "build_cmd": { "type": "string", "description": "Optional build command executed once per worktree when git_refs is set." },
                    "prepare_cmd": { "type": "string", "description": "Optional shell command executed before each warmup and timed run (not timed)." },
                    "cleanup_cmd": { "type": "string", "description": "Optional shell command executed after each warmup and timed run (not timed)." },
                    "copy_files": { "type": "array", "items": { "type": "string" }, "description": "Optional untracked relative files to copy into detached worktrees." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional environment variables (KEY -> VALUE)." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"] },
                    "max_rss_regression": { "type": "number" },
                    "max_wall_regression": { "type": "number" },
                    "pairs": { "type": "integer", "description": "Number of round-robin rounds (default 10)." },
                    "warmup": { "type": "integer", "description": "Warmup rounds (default 2)." },
                    "min_speedup": { "type": "number" },
                    "alpha": { "type": "number" },
                    "pin_core": { "type": "integer" },
                    "timeout_secs": { "type": "number", "description": "Optional per-run command timeout in seconds (must be > 0)." },
                    "check_output": { "type": "boolean", "description": "Fail if any candidate stdout SHA-256 differs from baseline." },
                    "format": { "type": "string", "enum": ["json", "md", "csv", "sarif", "junit"], "description": "Output format (default json; 'csv' returns ranked RFC 4180 summary rows)." },
                    "no_footer": { "type": "boolean", "description": "Omit attribution footer when format is 'md'." }
                }
            }
        }),
        json!({
            "name": "oa_bisect",
            "description": "Statistically bisect the first-parent git commit range good..bad in O(log N) interleaved evaluations using detached shadow worktrees to pinpoint the exact first regressing commit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Git repository path (defaults to current working directory)." },
                    "good": { "type": "string", "description": "Known-good ancestor git revision." },
                    "bad": { "type": "string", "description": "Known-bad descendant git revision." },
                    "bench": { "type": "string", "description": "Benchmark command executed per candidate commit." },
                    "build_cmd": { "type": "string", "description": "Optional build command executed once per checked-out commit." },
                    "prepare_cmd": { "type": "string", "description": "Optional shell command executed before each warmup and timed run (not timed)." },
                    "cleanup_cmd": { "type": "string", "description": "Optional shell command executed after each warmup and timed run (not timed)." },
                    "copy_files": { "type": "array", "items": { "type": "string" }, "description": "Optional untracked relative files to copy into detached worktrees." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional environment variables (KEY -> VALUE)." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"], "description": "Optional metric mode (wall default; rss/pareto also enables peak RSS regression checks at threshold percent)." },
                    "threshold": { "type": "number", "description": "Regression threshold in percent (default 5.0)." },
                    "max_rss_regression": { "type": "number", "description": "Optional peak RSS regression threshold in percent." },
                    "pairs": { "type": "integer", "description": "Interleaved good-vs-commit runs per step (default 7, min 4)." },
                    "warmup": { "type": "integer", "description": "Interleaved warmup pairs per step (default 1)." },
                    "alpha": { "type": "number", "description": "Mann-Whitney U two-sided alpha threshold (default 0.05)." },
                    "pin_core": { "type": "integer" },
                    "timeout_secs": { "type": "number", "description": "Optional per-run command timeout in seconds (must be > 0)." },
                    "check_output": { "type": "boolean", "description": "Flag stdout SHA-256 divergence from good as a regression." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "csv", "html"], "description": "Output format (default json)." },
                    "theme": { "type": "string", "enum": ["dark", "light"], "description": "HTML color theme when format is 'html' (default dark)." }
                },
                "required": ["good", "bad", "bench"]
            }
        }),
        json!({
            "name": "oa_trend",
            "description": "Analyze longitudinal wall-time and Peak RSS trends across 2+ saved benchmark snapshot JSON files or snapshot directories, returning baseline-relative and step-to-step deltas, Mann-Whitney U p-values, regression flags, and optional CSV/HTML/SARIF/JUnit output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Array of 2+ snapshot JSON file paths or 1+ directory path(s) containing .json snapshots." },
                    "sort": { "type": "string", "enum": ["time", "name", "none"], "description": "Snapshot ordering: time (default), name, or none (input order)." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"], "description": "Metric tracked for regressions: wall (default), rss, or pareto." },
                    "threshold": { "type": "number", "description": "Regression threshold in percent (default 5.0)." },
                    "alpha": { "type": "number", "description": "Mann-Whitney U two-sided alpha threshold (default 0.05)." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "csv", "html", "sarif", "junit"], "description": "Output format (default json)." },
                    "theme": { "type": "string", "enum": ["dark", "light"], "description": "HTML color theme when format is 'html' (default dark)." }
                },
                "required": ["paths"]
            }
        }),
        json!({
            "name": "oa_snapshot_diff",
            "description": "Compare two saved benchmark snapshot JSON files offline without executing commands, returning Mann-Whitney U p-value, bootstrap 95% CI, Peak RSS delta, guardrail verdicts, and optional JSON/text/Markdown/HTML/JUnit/SARIF/CSV/SVG output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "baseline": { "type": "string", "description": "Path to baseline benchmark snapshot JSON file." },
                    "candidate": { "type": "string", "description": "Path to candidate benchmark snapshot JSON file." },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"], "description": "Metric to compare: wall (ms, default), rss (peak KiB), or pareto." },
                    "min_speedup": { "type": "number", "description": "Minimum 95% CI lower-bound ratio (default 1.03)." },
                    "min_effect_pct": { "type": "number", "description": "Minimum effect size in percent (alternative to min_speedup; converts to 1 + pct/100)." },
                    "max_regression_pct": { "type": "number", "description": "Wall regression guardrail in percent (alternative to max_wall_regression)." },
                    "max_wall_regression": { "type": "number", "description": "Wall regression guardrail ratio vs baseline (e.g. 1.05 allows +5%)." },
                    "max_rss_pct": { "type": "number", "description": "Peak RSS regression guardrail in percent (alternative to max_rss_regression)." },
                    "max_rss_regression": { "type": "number", "description": "Peak RSS regression guardrail ratio vs baseline (e.g. 1.05 allows +5%)." },
                    "alpha": { "type": "number", "description": "Mann-Whitney U two-sided alpha threshold (default 0.01)." },
                    "check_output": { "type": "boolean", "description": "Fail if baseline and candidate stdout SHA-256 hashes differ." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "html", "junit", "sarif", "csv", "svg"], "description": "Output format (default json)." },
                    "theme": { "type": "string", "enum": ["auto", "dark", "light"], "description": "Color theme for html/svg output (default dark)." },
                    "no_footer": { "type": "boolean", "description": "Omit attribution footer when format is 'md'." }
                },
                "required": ["baseline", "candidate"]
            }
        }),
        json!({
            "name": "oa_profile_diff",
            "description": "Compare two profile artifacts side-by-side (oa profile JSON reports or collapsed/folded stack files) and classify hotspot shifts as regressed, improved, added, removed, or unchanged.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "base": { "type": "string", "description": "Path to baseline profile artifact (oa profile JSON or folded stacks)." },
                    "cand": { "type": "string", "description": "Path to candidate profile artifact (oa profile JSON or folded stacks)." },
                    "top": { "type": "integer", "description": "Maximum number of hotspots to return (default 20)." },
                    "min_delta": { "type": "number", "description": "Minimum absolute percentage-point delta to display (default 0.5)." },
                    "inclusive": { "type": "boolean", "description": "Compare inclusive/cumulative share instead of self share (default false)." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "csv", "html"], "description": "Output format (default json)." },
                    "theme": { "type": "string", "enum": ["auto", "dark", "light"], "description": "HTML color theme when format is 'html' (default dark)." }
                },
                "required": ["base", "cand"]
            }
        }),
        json!({
            "name": "oa_suite",
            "description": "Run a declarative multi-benchmark suite from oa.toml with per-benchmark regression thresholds, absolute max_wall_ms / max_rss_kib budgets, stdout SHA-256 equivalence gates, optional snapshot export, and unified JSON/text/Markdown/CSV/HTML/SARIF/JUnit XML output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "config": { "type": "string", "description": "Path to oa.toml suite configuration (defaults to 'oa.toml')." },
                    "filters": { "type": "array", "items": { "type": "string" }, "description": "Optional benchmark name or glob filters." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional benchmark tags to select." },
                    "dry_run": { "type": "boolean", "description": "Validate oa.toml and return execution plan without running benchmarks." },
                    "list_only": { "type": "boolean", "description": "Validate oa.toml and list configured benchmark manifest entries without executing commands (supports json, text, md, and csv)." },
                    "fail_fast": { "type": "boolean", "description": "Stop executing remaining benchmarks after the first failure." },
                    "timeout_secs": { "type": "number", "description": "Optional fallback per-run command timeout in seconds (oa.toml timeout_secs takes precedence)." },
                    "prepare_cmd": { "type": "string", "description": "Optional fallback per-run prepare command executed before each warmup and timed run (oa.toml prepare takes precedence)." },
                    "cleanup_cmd": { "type": "string", "description": "Optional fallback per-run cleanup command executed after each warmup and timed run (oa.toml cleanup takes precedence)." },
                    "summary": { "type": "boolean", "description": "Emit compact summary (counts, geometric mean speedup across passing benchmarks, worst regression, and max RSS delta)." },
                    "save_snapshots": { "type": "string", "description": "Optional directory path to save candidate snapshots (<dir>/<name>.json) for oa trend." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "csv", "html", "sarif", "junit"], "description": "Output format (default json)." },
                    "theme": { "type": "string", "enum": ["auto", "dark", "light"], "description": "HTML color theme when format is 'html' (default dark)." }
                }
            }
        }),
        json!({
            "name": "oa_verify",
            "description": "Run a fresh end-to-end verification of HEAD against refs/oa/baseline (Cheat Guard locks, tests, SHA-256 equivalence, and 15 interleaved A/B pairs) and return a pass/fail verification badge.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "metric": { "type": "string", "enum": ["wall", "rss", "pareto"] },
                    "max_rss_regression": { "type": "number" },
                    "max_wall_regression": { "type": "number" },
                    "pairs": { "type": "integer", "description": "Interleaved A/B pairs (default 15)." },
                    "warmup": { "type": "integer" },
                    "min_speedup": { "type": "number" },
                    "alpha": { "type": "number" },
                    "timeout_secs": { "type": "number", "description": "Optional per-run command timeout in seconds (must be > 0)." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "markdown", "csv", "sarif", "junit"], "description": "Output format: json (default), text, md, csv, sarif, or junit." },
                    "no_footer": { "type": "boolean", "description": "Omit the one-line attribution footer when format is 'md' or 'markdown'." }
                }
            }
        }),
        json!({
            "name": "oa_diff",
            "description": "Return the clean unified patch and diff stat between refs/oa/baseline and refs/oa/best.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "format": { "type": "string", "enum": ["json", "patch"], "description": "Output format: json (default, includes changed_files, diff_stat, patch) or raw unified patch." }
                }
            }
        }),
        json!({
            "name": "oa_discover",
            "description": "Zero-config repository scanner: detects languages, build system, test suite, and benchmark candidates, returning ready-to-run oa init and oa run commands.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository path (defaults to current working directory)." },
                    "format": { "type": "string", "enum": ["json", "text", "md", "markdown", "csv"], "description": "Output format: json (default), text, md/markdown, or csv." }
                }
            }
        }),
        json!({
            "name": "oa_benchgen",
            "description": "Synthesize a deterministic, output-hashed benchmark harness under .oa/ when a repository has no benchmark script, and verify 3-run SHA-256 stability.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository path (defaults to current working directory)." },
                    "target_ms": { "type": "integer", "description": "Target workload duration in milliseconds (default 200)." },
                    "out_path": { "type": "string", "description": "Optional relative path for the generated harness." },
                    "force": { "type": "boolean", "description": "Generate a fresh harness even if an existing benchmark was discovered." },
                    "skip_verify": { "type": "boolean", "description": "Skip 3-run determinism verification." }
                }
            }
        }),
        json!({
            "name": "oa_doctor",
            "description": "Inspect local host hardware, profilers (Python, Node, Go, Cargo, perf, pahole, sample), peak RSS support, and coding agent MCP/SKILL.md configs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["json", "text", "md", "markdown", "csv"], "description": "Output format: json (default), text, md/markdown, or csv." }
                }
            }
        }),
        json!({
            "name": "oa_clean",
            "description": "Remove .oa/ shadow worktrees and session state (and optionally refs/oa/* git references) without modifying working tree edits. Requires confirm=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository path (defaults to current working directory)." },
                    "delete_refs": { "type": "boolean", "description": "Also delete refs/oa/* git references (default false)." },
                    "confirm": { "type": "boolean", "description": "Must be set to true to confirm removing .oa/ session state." }
                },
                "required": ["confirm"]
            }
        }),
    ])
}

fn str_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn str_vec_arg(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn env_map_arg(args: &Value) -> Vec<(String, String)> {
    args.get("env")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn optional_prepare_arg(args: &Value) -> Result<Option<String>, String> {
    let raw = match args.get("prepare_cmd").or_else(|| args.get("prepare")) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            return Err("invalid 'prepare_cmd': expected non-empty string".to_string());
        }
    };
    normalize_prepare_cmd(raw).map(Some)
}

fn optional_cleanup_arg(args: &Value) -> Result<Option<String>, String> {
    let raw = match args.get("cleanup_cmd").or_else(|| args.get("cleanup")) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            return Err("invalid 'cleanup_cmd': expected non-empty string".to_string());
        }
    };
    normalize_cleanup_cmd(raw).map(Some)
}

fn handle_tool_call(name: &str, args: &Value) -> Result<String, String> {
    let timeout_secs = match args.get("timeout_secs") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let secs = v
                .as_f64()
                .ok_or_else(|| "invalid 'timeout_secs': expected positive number".to_string())?;
            Some(validate_timeout_secs(secs)?)
        }
    };
    let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
    match name {
        "oa_init" => {
            let bench_cmd = str_arg(args, "bench_cmd")
                .ok_or_else(|| "missing required argument 'bench_cmd'".to_string())?;
            let ignore_substrings = str_vec_arg(args, "ignore_substrings");
            let equivalence = if let Some(cmd) = str_arg(args, "oracle_cmd") {
                EquivalencePolicy::Oracle { command: cmd }
            } else if !ignore_substrings.is_empty() {
                EquivalencePolicy::Normalized { ignore_substrings }
            } else {
                EquivalencePolicy::Exact
            };

            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };

            let prepare_cmd = optional_prepare_arg(args)?;
            let cleanup_cmd = optional_cleanup_arg(args)?;
            let params = InitParams {
                path: str_arg(args, "path"),
                bench_cmd,
                test_cmd: str_arg(args, "test_cmd"),
                build_cmd: str_arg(args, "build_cmd"),
                prepare_cmd,
                cleanup_cmd,
                profile_cmd: str_arg(args, "profile_cmd"),
                metric,
                max_rss_regression: args.get("max_rss_regression").and_then(|v| v.as_f64()),
                max_wall_regression: args.get("max_wall_regression").and_then(|v| v.as_f64()),
                output_files: str_vec_arg(args, "output_files"),
                lock_files: str_vec_arg(args, "lock_files"),
                auto_lock_tests: args
                    .get("auto_lock_tests")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                equivalence,
                min_speedup: args
                    .get("min_speedup")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.03),
                alpha: args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.01),
                warmup: args
                    .get("warmup")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                    .unwrap_or(2),
                pairs: args
                    .get("pairs")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                    .unwrap_or(10),
                pin_core: args
                    .get("pin_core")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                allow_dirty: args
                    .get("allow_dirty")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            let report = init_session(params)?;
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
        }
        "oa_profile" => {
            let params = ProfileParams {
                path: str_arg(args, "path"),
                cmd: str_arg(args, "cmd"),
                mode: str_arg(args, "mode"),
                top_k: args
                    .get("top_k")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                diff_from: str_arg(args, "diff_from"),
                skip_build: args
                    .get("skip_build")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                heap_track: args
                    .get("heap_track")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            let res = profile_session(params)?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_evaluate" => {
            let metric = match str_arg(args, "metric") {
                Some(m) => Some(MetricTarget::parse_str(&m)?),
                None => None,
            };
            let params = EvaluateParams {
                path: str_arg(args, "path"),
                compare_against: str_arg(args, "compare_against"),
                metric,
                max_rss_regression: args.get("max_rss_regression").and_then(|v| v.as_f64()),
                max_wall_regression: args.get("max_wall_regression").and_then(|v| v.as_f64()),
                pairs: args
                    .get("pairs")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                warmup: args
                    .get("warmup")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                min_speedup: args.get("min_speedup").and_then(|v| v.as_f64()),
                alpha: args.get("alpha").and_then(|v| v.as_f64()),
            };
            let res = evaluate_session(params)?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_checkpoint" => {
            let action_str = str_arg(args, "action")
                .ok_or_else(|| "missing required argument 'action'".to_string())?;
            let action = match action_str.as_str() {
                "keep" => CheckpointAction::Keep,
                "revert" => CheckpointAction::Revert,
                other => {
                    return Err(format!(
                        "invalid action '{other}': expected 'keep' or 'revert'"
                    ));
                }
            };
            let hypothesis = str_arg(args, "hypothesis")
                .ok_or_else(|| "missing required argument 'hypothesis'".to_string())?;
            let params = CheckpointParams {
                path: str_arg(args, "path"),
                action,
                hypothesis,
                dead_end: str_arg(args, "dead_end"),
                force: args.get("force").and_then(|v| v.as_bool()).unwrap_or(false),
            };
            let res = checkpoint_session(params)?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_ledger" => {
            let path = str_arg(args, "path");
            let format = match str_arg(args, "format") {
                Some(f) => LedgerFormat::parse_str(&f)?,
                None => LedgerFormat::Json,
            };
            let decision = match str_arg(args, "decision") {
                Some(d) => LedgerDecision::parse_str(&d)?,
                None => LedgerDecision::All,
            };
            let pareto_only = args
                .get("pareto_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let limit = match args.get("limit") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let n = v
                        .as_u64()
                        .and_then(|u| usize::try_from(u).ok())
                        .ok_or_else(|| "limit must be a positive integer".to_string())?;
                    if n == 0 {
                        return Err("limit must be at least 1".to_string());
                    }
                    Some(n)
                }
            };
            let raw = get_ledger(path.as_deref())?;
            let filtered = filter_ledger_response(
                &raw,
                &LedgerQuery {
                    decision,
                    pareto_only,
                    limit,
                },
            );
            match format {
                LedgerFormat::Json => {
                    serde_json::to_string_pretty(&filtered).map_err(|e| e.to_string())
                }
                LedgerFormat::Text => Ok(render_ledger_text(&filtered)),
                LedgerFormat::Markdown => Ok(render_ledger_markdown(&filtered)),
                LedgerFormat::Csv => Ok(render_ledger_csv(&filtered)),
            }
        }
        "oa_report" => {
            let path = str_arg(args, "path");
            let format = match args.get("format") {
                None | Some(Value::Null) => "markdown".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(other) => {
                    return Err(format!(
                        "invalid format {other}: expected markdown, md, json, or svg"
                    ));
                }
            };
            match format.to_ascii_lowercase().as_str() {
                "json" => {
                    let res = get_ledger(path.as_deref())?;
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
                }
                "svg" => {
                    let theme = match str_arg(args, "theme") {
                        Some(t) => SvgTheme::parse_str(&t)?,
                        None => SvgTheme::Dark,
                    };
                    render_svg_report(path.as_deref(), theme)
                }
                "markdown" | "md" => render_markdown_report(path.as_deref()),
                _ => Err(format!(
                    "invalid format '{format}': expected markdown, md, json, or svg"
                )),
            }
        }
        "oa_status" => {
            let path = str_arg(args, "path");
            let res = session_status(path.as_deref())?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_compare" => {
            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };
            let pairs = args
                .get("pairs")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(10);
            let warmup = args
                .get("warmup")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(2);
            let min_speedup = args
                .get("min_speedup")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.03);
            let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.01);
            let pin_core = args
                .get("pin_core")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize);
            let check_output = args
                .get("check_output")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let heap_track = args
                .get("heap_track")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let env_vars = env_map_arg(args);
            let prepare_cmd = optional_prepare_arg(args)?;
            let cleanup_cmd = optional_cleanup_arg(args)?;

            let max_rss_regression = args.get("max_rss_regression").and_then(|v| v.as_f64());
            let max_wall_regression = args.get("max_wall_regression").and_then(|v| v.as_f64());
            let baseline_snapshot = str_arg(args, "baseline_snapshot");
            let save_snapshot_path = str_arg(args, "save_snapshot");
            let label = str_arg(args, "label");

            // Single-command baseline snapshot capture mode via MCP:
            // save_snapshot + (cmd_a or bench_cmd) without cmd_b, git_a, or baseline_snapshot.
            if let Some(ref snap_file) = save_snapshot_path {
                if baseline_snapshot.is_none()
                    && str_arg(args, "git_a").is_none()
                    && str_arg(args, "cmd_b").is_none()
                {
                    if let Some(single_cmd) =
                        str_arg(args, "cmd_a").or_else(|| str_arg(args, "bench_cmd"))
                    {
                        let require_rss =
                            metric == MetricTarget::Rss || metric == MetricTarget::Pareto;
                        let snap = capture_snapshot(CaptureSnapshotParams {
                            path: str_arg(args, "path"),
                            cmd: single_cmd,
                            prepare_cmd,
                            cleanup_cmd,
                            label,
                            env_vars,
                            pairs,
                            warmup,
                            pin_core,
                            require_rss,
                        })?;
                        save_snapshot(Path::new(snap_file), &snap)?;
                        return serde_json::to_string_pretty(&snap).map_err(|e| e.to_string());
                    }
                }
            }

            let (res, mut captured_snap) = if let Some(base_snap) = baseline_snapshot {
                if str_arg(args, "git_a").is_some() {
                    return Err("cannot combine 'baseline_snapshot' with 'git_a'".to_string());
                }
                if heap_track {
                    return Err(
                        "'heap_track' is not supported with 'baseline_snapshot'".to_string()
                    );
                }
                let cand_cmd = str_arg(args, "cmd_b")
                    .or_else(|| str_arg(args, "bench_cmd"))
                    .or_else(|| str_arg(args, "cmd_a"))
                    .ok_or_else(|| {
                        "missing required candidate command ('cmd_b' or 'bench_cmd') when 'baseline_snapshot' is provided"
                            .to_string()
                    })?;
                compare_against_snapshot(CompareSnapshotParams {
                    path: str_arg(args, "path"),
                    baseline_snapshot: base_snap,
                    cmd: cand_cmd,
                    prepare_cmd,
                    cleanup_cmd,
                    label: label.clone(),
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                })?
            } else if let Some(git_a) = str_arg(args, "git_a") {
                let bench_cmd = str_arg(args, "bench_cmd").ok_or_else(|| {
                    "missing required argument 'bench_cmd' when 'git_a' is provided".to_string()
                })?;
                compare_git_revs_with_snapshot(CompareGitParams {
                    path: str_arg(args, "path"),
                    git_a,
                    git_b: str_arg(args, "git_b"),
                    bench_cmd,
                    build_cmd: str_arg(args, "build_cmd"),
                    prepare_cmd,
                    cleanup_cmd,
                    copy_files: str_vec_arg(args, "copy_files"),
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                    heap_track,
                })?
            } else {
                let cmd_a = str_arg(args, "cmd_a")
                    .ok_or_else(|| "missing required argument 'cmd_a' (or 'git_a')".to_string())?;
                let cmd_b = str_arg(args, "cmd_b")
                    .ok_or_else(|| "missing required argument 'cmd_b'".to_string())?;
                compare_commands_with_snapshot(CompareParams {
                    path: str_arg(args, "path"),
                    cmd_a,
                    cmd_b,
                    prepare_cmd,
                    cleanup_cmd,
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                    heap_track,
                })?
            };

            if let Some(ref snap_file) = save_snapshot_path {
                if let Some(ref lbl) = label {
                    if !lbl.trim().is_empty() {
                        captured_snap.label = lbl.clone();
                    }
                }
                save_snapshot(Path::new(snap_file), &captured_snap)?;
            }
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_compare_matrix" => {
            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };
            let pairs = args
                .get("pairs")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(10);
            let warmup = args
                .get("warmup")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(2);
            let min_speedup = args
                .get("min_speedup")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.03);
            let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.01);
            let pin_core = args
                .get("pin_core")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize);
            let check_output = args
                .get("check_output")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let env_vars = env_map_arg(args);
            let prepare_cmd = optional_prepare_arg(args)?;
            let cleanup_cmd = optional_cleanup_arg(args)?;
            let max_rss_regression = args.get("max_rss_regression").and_then(|v| v.as_f64());
            let max_wall_regression = args.get("max_wall_regression").and_then(|v| v.as_f64());

            let git_refs = str_vec_arg(args, "git_refs");
            let mut candidates = str_vec_arg(args, "candidates");
            if candidates.is_empty() {
                candidates = str_vec_arg(args, "commands");
            }

            if !git_refs.is_empty() && !candidates.is_empty() {
                return Err(
                    "cannot combine 'git_refs' and 'candidates' in oa_compare_matrix".to_string(),
                );
            }
            let format_raw = str_arg(args, "format").unwrap_or_else(|| "json".to_string());
            let format_lc = format_raw.trim().to_ascii_lowercase();
            if !matches!(
                format_lc.as_str(),
                "json" | "md" | "markdown" | "csv" | "sarif" | "junit"
            ) {
                return Err(format!(
                    "invalid format '{format_raw}' for oa_compare_matrix: expected json, md, markdown, csv, sarif, or junit"
                ));
            }
            let no_footer = args
                .get("no_footer")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let res = if !git_refs.is_empty() {
                if git_refs.len() < 2 {
                    return Err(
                        "oa_compare_matrix requires at least 2 entries in 'git_refs'".to_string(),
                    );
                }
                let bench_cmd = str_arg(args, "bench")
                    .or_else(|| str_arg(args, "bench_cmd"))
                    .ok_or_else(|| {
                        "missing required argument 'bench' when 'git_refs' is provided".to_string()
                    })?;
                compare_git_matrix(CompareGitMatrixParams {
                    path: str_arg(args, "path"),
                    git_refs,
                    bench_cmd,
                    build_cmd: str_arg(args, "build_cmd"),
                    prepare_cmd,
                    cleanup_cmd,
                    copy_files: str_vec_arg(args, "copy_files"),
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                })?
            } else {
                if candidates.len() < 2 {
                    return Err(
                        "oa_compare_matrix requires at least 2 commands in 'candidates' (or 2+ 'git_refs' + 'bench')"
                            .to_string(),
                    );
                }
                compare_matrix(CompareMatrixParams {
                    path: str_arg(args, "path"),
                    commands: candidates,
                    prepare_cmd,
                    cleanup_cmd,
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                })?
            };
            match format_lc.as_str() {
                "json" => serde_json::to_string_pretty(&res).map_err(|e| e.to_string()),
                "md" | "markdown" => Ok(render_matrix_markdown_with_footer(&res, !no_footer)),
                "csv" => Ok(render_matrix_summary_csv(&res)),
                "sarif" => Ok(render_matrix_sarif(&res)),
                "junit" => Ok(render_matrix_junit(&res)),
                _ => unreachable!(),
            }
        }
        "oa_bisect" => {
            let good_ref = str_arg(args, "good")
                .or_else(|| str_arg(args, "good_ref"))
                .ok_or_else(|| "missing required argument 'good'".to_string())?;
            let bad_ref = str_arg(args, "bad")
                .or_else(|| str_arg(args, "bad_ref"))
                .ok_or_else(|| "missing required argument 'bad'".to_string())?;
            let bench_cmd = str_arg(args, "bench")
                .or_else(|| str_arg(args, "bench_cmd"))
                .ok_or_else(|| "missing required argument 'bench'".to_string())?;
            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };
            let threshold_pct = args
                .get("threshold")
                .and_then(|v| v.as_f64())
                .unwrap_or(5.0);
            let mut max_rss_regression_pct =
                args.get("max_rss_regression").and_then(|v| v.as_f64());
            if max_rss_regression_pct.is_none()
                && matches!(metric, MetricTarget::Rss | MetricTarget::Pareto)
            {
                max_rss_regression_pct = Some(threshold_pct);
            }
            let runs = args
                .get("pairs")
                .or_else(|| args.get("runs"))
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(7);
            let warmup = args
                .get("warmup")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(1);
            let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.05);
            let pin_core = args
                .get("pin_core")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize);
            let check_output = args
                .get("check_output")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let env_vars = env_map_arg(args);
            let prepare_cmd = optional_prepare_arg(args)?;
            let cleanup_cmd = optional_cleanup_arg(args)?;
            let format = match str_arg(args, "format") {
                Some(f) => BisectFormat::parse_str(&f)?,
                None => BisectFormat::Json,
            };
            let theme = match str_arg(args, "theme") {
                Some(t) => SvgTheme::parse_str(&t)?,
                None => SvgTheme::Dark,
            };

            let res = bisect_regression(BisectParams {
                path: str_arg(args, "path"),
                good_ref,
                bad_ref,
                bench_cmd,
                build_cmd: str_arg(args, "build_cmd"),
                prepare_cmd,
                cleanup_cmd,
                copy_files: str_vec_arg(args, "copy_files"),
                env_vars,
                runs,
                warmup,
                threshold_pct,
                alpha,
                max_rss_regression_pct,
                pin_core,
                check_output,
            })?;
            match format {
                BisectFormat::Json => serde_json::to_string_pretty(&res).map_err(|e| e.to_string()),
                BisectFormat::Text => Ok(render_bisect_text(&res)),
                BisectFormat::Markdown => Ok(render_bisect_markdown(&res)),
                BisectFormat::Csv => Ok(render_bisect_csv(&res)),
                BisectFormat::Html => Ok(render_bisect_html(&res, theme)),
            }
        }
        "oa_trend" => {
            let paths = str_vec_arg(args, "paths");
            if paths.is_empty() {
                return Err(
                    "missing required argument 'paths' (array of 2+ snapshot files or snapshot directories)"
                        .to_string(),
                );
            }
            let sort = match str_arg(args, "sort") {
                Some(s) => TrendSort::parse_str(&s)?,
                None => TrendSort::Time,
            };
            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };
            let threshold_pct = args
                .get("threshold")
                .and_then(|v| v.as_f64())
                .unwrap_or(5.0);
            let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.05);
            let format = match str_arg(args, "format") {
                Some(f) => TrendFormat::parse_str(&f)?,
                None => TrendFormat::Json,
            };
            let theme = match str_arg(args, "theme") {
                Some(t) => SvgTheme::parse_str(&t)?,
                None => SvgTheme::Dark,
            };

            let res = run_trend(TrendParams {
                inputs: paths,
                sort,
                metric,
                threshold_pct,
                alpha,
            })?;
            match format {
                TrendFormat::Json => serde_json::to_string_pretty(&res).map_err(|e| e.to_string()),
                TrendFormat::Text => Ok(render_trend_text(&res)),
                TrendFormat::Markdown => Ok(render_trend_markdown(&res)),
                TrendFormat::Csv => Ok(render_trend_csv(&res)),
                TrendFormat::Html => Ok(render_trend_html(&res, theme)),
                TrendFormat::Sarif => Ok(render_trend_sarif(&res)),
                TrendFormat::Junit => Ok(render_trend_junit(&res)),
            }
        }
        "oa_snapshot_diff" => {
            let baseline_snapshot = str_arg(args, "baseline")
                .or_else(|| str_arg(args, "baseline_snapshot"))
                .ok_or_else(|| "missing required argument 'baseline'".to_string())?;
            let candidate_snapshot = str_arg(args, "candidate")
                .or_else(|| str_arg(args, "candidate_snapshot"))
                .ok_or_else(|| "missing required argument 'candidate'".to_string())?;
            let metric = match str_arg(args, "metric") {
                Some(m) => MetricTarget::parse_str(&m)?,
                None => MetricTarget::Wall,
            };

            let parse_non_neg = |key: &str| -> Result<Option<f64>, String> {
                match args.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => {
                        let n = v.as_f64().ok_or_else(|| {
                            format!("invalid argument '{key}': expected number, got {v}")
                        })?;
                        if !n.is_finite() || n < 0.0 {
                            return Err(format!(
                                "invalid argument '{key}': must be a finite number >= 0"
                            ));
                        }
                        Ok(Some(n))
                    }
                }
            };

            let min_speedup_arg = args.get("min_speedup").and_then(|v| v.as_f64());
            let min_effect_pct = parse_non_neg("min_effect_pct")?;
            if min_speedup_arg.is_some() && min_effect_pct.is_some() {
                return Err("cannot specify both 'min_speedup' and 'min_effect_pct'".to_string());
            }
            let min_speedup = match (min_speedup_arg, min_effect_pct) {
                (Some(r), _) => r,
                (None, Some(pct)) => 1.0 + pct / 100.0,
                (None, None) => 1.03,
            };

            let max_wall_arg = args.get("max_wall_regression").and_then(|v| v.as_f64());
            let max_reg_pct = parse_non_neg("max_regression_pct")?;
            if max_wall_arg.is_some() && max_reg_pct.is_some() {
                return Err(
                    "cannot specify both 'max_wall_regression' and 'max_regression_pct'"
                        .to_string(),
                );
            }
            let max_wall_regression = match (max_wall_arg, max_reg_pct) {
                (Some(r), _) => Some(r),
                (None, Some(pct)) => Some(1.0 + pct / 100.0),
                (None, None) => None,
            };

            let max_rss_arg = args.get("max_rss_regression").and_then(|v| v.as_f64());
            let max_rss_pct = parse_non_neg("max_rss_pct")?;
            if max_rss_arg.is_some() && max_rss_pct.is_some() {
                return Err(
                    "cannot specify both 'max_rss_regression' and 'max_rss_pct'".to_string()
                );
            }
            let max_rss_regression = match (max_rss_arg, max_rss_pct) {
                (Some(r), _) => Some(r),
                (None, Some(pct)) => Some(1.0 + pct / 100.0),
                (None, None) => None,
            };

            let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.01);
            let check_output = args
                .get("check_output")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let no_footer = args
                .get("no_footer")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let format = match str_arg(args, "format") {
                Some(f) => SnapshotDiffFormat::parse_str(&f)?,
                None => SnapshotDiffFormat::Json,
            };
            let theme = match str_arg(args, "theme") {
                Some(t) => SvgTheme::parse_str(&t)?,
                None => SvgTheme::Dark,
            };

            let res = diff_snapshots(SnapshotDiffParams {
                baseline_snapshot,
                candidate_snapshot,
                metric,
                max_rss_regression,
                max_wall_regression,
                min_speedup,
                alpha,
                check_output,
            })?;
            match format {
                SnapshotDiffFormat::Json => {
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
                }
                SnapshotDiffFormat::Text => Ok(render_snapshot_diff_text(&res)),
                SnapshotDiffFormat::Markdown => {
                    Ok(render_compare_markdown_with_footer(&res, !no_footer))
                }
                SnapshotDiffFormat::Html => Ok(render_compare_html(&res, theme)),
                SnapshotDiffFormat::Junit => Ok(render_compare_junit(&res)),
                SnapshotDiffFormat::Sarif => Ok(render_compare_sarif(&res)),
                SnapshotDiffFormat::Csv => Ok(render_compare_csv(&res)),
                SnapshotDiffFormat::Svg => Ok(render_compare_svg(&res, theme)),
            }
        }
        "oa_profile_diff" => {
            let base_path = str_arg(args, "base")
                .or_else(|| str_arg(args, "base_path"))
                .ok_or_else(|| "missing required argument 'base'".to_string())?;
            let cand_path = str_arg(args, "cand")
                .or_else(|| str_arg(args, "cand_path"))
                .ok_or_else(|| "missing required argument 'cand'".to_string())?;
            let top = args
                .get("top")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(20);
            let min_delta_pp = args
                .get("min_delta")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.5);
            let inclusive = args
                .get("inclusive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let format = match str_arg(args, "format") {
                Some(f) => ProfileDiffFormat::parse_str(&f)?,
                None => ProfileDiffFormat::Json,
            };
            let theme = match str_arg(args, "theme") {
                Some(t) => SvgTheme::parse_str(&t)?,
                None => SvgTheme::Dark,
            };

            let rep = run_profile_diff(ProfileDiffParams {
                base_path,
                cand_path,
                top,
                min_delta_pp,
                inclusive,
            })?;
            match format {
                ProfileDiffFormat::Json => {
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())
                }
                ProfileDiffFormat::Text => Ok(render_profile_diff_text(&rep)),
                ProfileDiffFormat::Markdown => Ok(render_profile_diff_markdown(&rep)),
                ProfileDiffFormat::Csv => Ok(render_profile_diff_csv(&rep)),
                ProfileDiffFormat::Html => Ok(render_profile_diff_html(&rep, theme)),
            }
        }
        "oa_suite" => {
            let config_path = str_arg(args, "config")
                .or_else(|| str_arg(args, "path"))
                .unwrap_or_else(|| "oa.toml".to_string());
            let mut filters = str_vec_arg(args, "filters");
            if let Some(single) = str_arg(args, "filter") {
                filters.push(single);
            }
            let mut tags = str_vec_arg(args, "tags");
            if let Some(single) = str_arg(args, "tag") {
                tags.push(single);
            }
            let dry_run = args
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let list_only = args
                .get("list_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let fail_fast = args
                .get("fail_fast")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let summary = args
                .get("summary")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let save_snapshots_dir = str_arg(args, "save_snapshots");
            let format = match str_arg(args, "format") {
                Some(f) => SuiteFormat::parse_str(&f)?,
                None => SuiteFormat::Json,
            };
            let theme = match str_arg(args, "theme") {
                Some(t) => SvgTheme::parse_str(&t)?,
                None => SvgTheme::Dark,
            };

            if list_only {
                let list_rep = list_suite(&config_path, &filters, &tags)?;
                return match format {
                    SuiteFormat::Json => {
                        serde_json::to_string_pretty(&list_rep).map_err(|e| e.to_string())
                    }
                    SuiteFormat::Text => Ok(render_suite_list_text(&list_rep)),
                    SuiteFormat::Markdown => Ok(render_suite_list_markdown(&list_rep)),
                    SuiteFormat::Csv => Ok(render_suite_list_csv(&list_rep)),
                    SuiteFormat::Html | SuiteFormat::Sarif | SuiteFormat::Junit => Err(
                        "oa_suite list_only=true supports format json, text, md, or csv"
                            .to_string(),
                    ),
                };
            }

            let prepare_cmd = optional_prepare_arg(args)?;
            let cleanup_cmd = optional_cleanup_arg(args)?;
            let rep = run_suite(SuiteRunParams {
                config_path,
                filters,
                tags,
                dry_run,
                fail_fast,
                save_snapshots_dir,
                timeout_secs,
                prepare_cmd,
                cleanup_cmd,
            })?;
            match (format, summary) {
                (SuiteFormat::Json, true) => {
                    serde_json::to_string_pretty(&summarize_suite(&rep)).map_err(|e| e.to_string())
                }
                (SuiteFormat::Json, false) => {
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())
                }
                (SuiteFormat::Text, true) => Ok(render_suite_summary_text(&rep)),
                (SuiteFormat::Text, false) => Ok(render_suite_text(&rep)),
                (SuiteFormat::Markdown, true) => Ok(render_suite_summary_markdown(&rep)),
                (SuiteFormat::Markdown, false) => Ok(render_suite_markdown(&rep)),
                (SuiteFormat::Csv, true) => Ok(render_suite_summary_csv(&rep)),
                (SuiteFormat::Csv, false) => Ok(render_suite_csv(&rep)),
                (SuiteFormat::Html, _) => Ok(render_suite_html(&rep, theme)),
                (SuiteFormat::Sarif, _) => Ok(render_suite_sarif(&rep)),
                (SuiteFormat::Junit, _) => Ok(render_suite_junit(&rep)),
            }
        }
        "oa_verify" => {
            let metric = match str_arg(args, "metric") {
                Some(m) => Some(MetricTarget::parse_str(&m)?),
                None => None,
            };
            let format = match args.get("format") {
                None | Some(Value::Null) => VerifyFormat::Json,
                Some(Value::String(s)) => VerifyFormat::parse_str(s)?,
                Some(other) => {
                    return Err(format!(
                        "invalid format {other}: expected json, text, md, markdown, csv, sarif, or junit"
                    ));
                }
            };
            let no_footer = args
                .get("no_footer")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let params = VerifyParams {
                path: str_arg(args, "path"),
                metric,
                max_rss_regression: args.get("max_rss_regression").and_then(|v| v.as_f64()),
                max_wall_regression: args.get("max_wall_regression").and_then(|v| v.as_f64()),
                pairs: args
                    .get("pairs")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                warmup: args
                    .get("warmup")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                min_speedup: args.get("min_speedup").and_then(|v| v.as_f64()),
                alpha: args.get("alpha").and_then(|v| v.as_f64()),
            };
            let res = verify_session(params)?;
            match format {
                VerifyFormat::Json => serde_json::to_string_pretty(&res).map_err(|e| e.to_string()),
                VerifyFormat::Text => Ok(render_verify_text(&res)),
                VerifyFormat::Markdown => Ok(render_verify_markdown_with_footer(&res, !no_footer)),
                VerifyFormat::Csv => Ok(render_verify_csv(&res)),
                VerifyFormat::Sarif => Ok(render_verify_sarif(&res)),
                VerifyFormat::Junit => Ok(render_verify_junit(&res)),
            }
        }
        "oa_diff" => {
            let path = str_arg(args, "path");
            let format = match args.get("format") {
                None | Some(Value::Null) => "json".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(other) => {
                    return Err(format!("invalid format {other}: expected json or patch"));
                }
            };
            let format_lower = format.to_ascii_lowercase();
            if !matches!(format_lower.as_str(), "json" | "patch") {
                return Err(format!("invalid format '{format}': expected json or patch"));
            }
            let res = export_diff(path.as_deref())?;
            if format_lower == "patch" {
                Ok(res.patch)
            } else {
                serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
            }
        }
        "oa_discover" => {
            let path = str_arg(args, "path");
            let fmt = match str_arg(args, "format") {
                Some(raw) => DiscoverFormat::parse_str(&raw)?,
                None => DiscoverFormat::Json,
            };
            let res = discover_repo(path.as_deref())?;
            match fmt {
                DiscoverFormat::Json => {
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
                }
                DiscoverFormat::Text => Ok(render_discover_text(&res)),
                DiscoverFormat::Markdown => Ok(render_discover_markdown(&res)),
                DiscoverFormat::Csv => Ok(render_discover_csv(&res)),
            }
        }
        "oa_benchgen" => {
            let params = BenchGenParams {
                path: str_arg(args, "path"),
                target_ms: args.get("target_ms").and_then(|v| v.as_u64()),
                out_path: str_arg(args, "out_path"),
                force: args.get("force").and_then(|v| v.as_bool()).unwrap_or(false),
                skip_verify: args
                    .get("skip_verify")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            let res = generate_benchmark(params)?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        "oa_doctor" => {
            let fmt = match str_arg(args, "format") {
                Some(raw) => DoctorFormat::parse_str(&raw)?,
                None => DoctorFormat::Json,
            };
            let res = run_doctor();
            match fmt {
                DoctorFormat::Json => serde_json::to_string_pretty(&res).map_err(|e| e.to_string()),
                DoctorFormat::Text => Ok(render_doctor_text(&res)),
                DoctorFormat::Markdown => Ok(render_doctor_markdown(&res)),
                DoctorFormat::Csv => Ok(render_doctor_csv(&res)),
            }
        }
        "oa_clean" => {
            let confirm = match args.get("confirm") {
                Some(Value::Bool(b)) => *b,
                Some(other) => {
                    return Err(format!(
                        "invalid argument 'confirm': expected boolean true, got {other}"
                    ));
                }
                None => false,
            };
            if !confirm {
                return Err(
                    "oa_clean requires confirm=true to remove .oa/ shadow worktrees and session state"
                        .to_string(),
                );
            }
            let delete_refs = match args.get("delete_refs") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(other) => {
                    return Err(format!(
                        "invalid argument 'delete_refs': expected boolean, got {other}"
                    ));
                }
            };
            let path = str_arg(args, "path");
            let res = clean_session(path.as_deref(), delete_refs)?;
            serde_json::to_string_pretty(&res).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown tool '{other}'")),
    }
}

/// Serves JSON-RPC 2.0 MCP requests from `reader` and writes responses to `writer` until EOF.
pub fn serve_rpc<R: BufRead, W: Write>(reader: &mut R, writer: &mut W) -> Result<(), String> {
    while let Some(input) = read_rpc_message(reader).map_err(|e| format!("MCP read error: {e}"))? {
        let (msg, framing) = match input {
            RpcInput::ParseError { framing, detail } => {
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("parse error: {detail}")
                    }
                });
                write_rpc_message(writer, &response, framing)
                    .map_err(|e| format!("MCP write error: {e}"))?;
                continue;
            }
            RpcInput::Message(msg, framing) => (msg, framing),
        };

        if !msg.is_object() {
            let response = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32600,
                    "message": "invalid request: expected JSON object"
                }
            });
            write_rpc_message(writer, &response, framing)
                .map_err(|e| format!("MCP write error: {e}"))?;
            continue;
        }

        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

        // JSON-RPC notifications have no id and expect no response.
        if id.is_none() {
            continue;
        }
        let req_id = id.unwrap_or(Value::Null);

        let response = match method {
            "initialize" => {
                let client_proto = msg
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": client_proto,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": "oa",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": tool_schemas()
                }
            }),
            "tools/call" => {
                let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let tool_args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match handle_tool_call(tool_name, &tool_args) {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }),
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": err_msg }],
                            "isError": true
                        }
                    }),
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {other}")
                }
            }),
        };

        write_rpc_message(writer, &response, framing)
            .map_err(|e| format!("MCP write error: {e}"))?;
    }

    Ok(())
}

/// Runs the stdio JSON-RPC 2.0 MCP server loop until EOF.
pub fn run_stdio_server() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    serve_rpc(&mut reader, &mut writer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse_content_length_responses(raw: &[u8]) -> Vec<Value> {
        let mut reader = Cursor::new(raw);
        let mut out = Vec::new();
        while let Some(input) = read_rpc_message(&mut reader).expect("read framed response") {
            match input {
                RpcInput::Message(val, Framing::ContentLength) => out.push(val),
                RpcInput::Message(_, Framing::Ndjson) => {
                    panic!("expected Content-Length framing in response")
                }
                RpcInput::ParseError { detail, .. } => {
                    panic!("invalid JSON in response: {detail}")
                }
            }
        }
        out
    }

    fn parse_ndjson_responses(raw: &[u8]) -> Vec<Value> {
        let text = String::from_utf8(raw.to_vec()).expect("utf8 ndjson");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid ndjson response"))
            .collect()
    }

    #[test]
    fn content_length_accepts_content_type_before_and_after_content_length() {
        let body1 = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping"
        }))
        .unwrap();
        let body2 = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }))
        .unwrap();

        let input = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}\
             content-length: {}\nX-Request-Id: req-2\ncontent-type: application/json\n\n{}",
            body1.len(),
            body1,
            body2.len(),
            body2
        );

        let mut reader = Cursor::new(input.into_bytes());
        let mut output = Vec::new();
        serve_rpc(&mut reader, &mut output).expect("serve multi-header frames");

        let resps = parse_content_length_responses(&output);
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["id"], 1);
        assert_eq!(resps[0]["result"], json!({}));
        assert_eq!(resps[1]["id"], 2);
        assert_eq!(resps[1]["result"], json!({}));
    }

    #[test]
    fn rejects_oversized_content_length_before_allocating() {
        for input in [
            format!("Content-Length: {}\r\n\r\n", MAX_RPC_CONTENT_LENGTH + 1),
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 999999999999\r\n\r\n"
                .to_string(),
        ] {
            let mut reader = Cursor::new(input.into_bytes());
            let mut output = Vec::new();
            let err = serve_rpc(&mut reader, &mut output).expect_err("oversized must fail");
            assert!(
                err.contains("exceeds maximum allowed size"),
                "unexpected error: {err}"
            );
            assert!(output.is_empty());
        }
    }

    #[test]
    fn rejects_missing_invalid_and_conflicting_content_length_headers() {
        for (input, expected) in [
            (
                "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n",
                "missing Content-Length",
            ),
            ("Content-Length: abc\r\n\r\n", "invalid Content-Length"),
            (
                "Content-Length: 10\r\nContent-Length: 20\r\n\r\n",
                "conflicting Content-Length",
            ),
        ] {
            let mut reader = Cursor::new(input.as_bytes());
            let mut output = Vec::new();
            let err = serve_rpc(&mut reader, &mut output).expect_err("bad headers must fail");
            assert!(
                err.contains(expected),
                "expected '{expected}' in error: {err}"
            );
        }
    }

    #[test]
    fn recovers_from_malformed_json_with_32700_in_ndjson_and_content_length() {
        let ndjson_in = "{not valid json\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n";
        let mut reader = Cursor::new(ndjson_in.as_bytes());
        let mut output = Vec::new();
        serve_rpc(&mut reader, &mut output).expect("ndjson loop should survive parse error");

        let resps = parse_ndjson_responses(&output);
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["id"], Value::Null);
        assert_eq!(resps[0]["error"]["code"], -32700);
        assert!(resps[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("parse error"));
        assert_eq!(resps[1]["id"], 7);
        assert_eq!(resps[1]["result"], json!({}));

        let bad_body = "{bad json";
        let good_body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "ping"
        }))
        .unwrap();
        let framed_in = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}\
             Content-Length: {}\r\n\r\n{}",
            bad_body.len(),
            bad_body,
            good_body.len(),
            good_body
        );
        let mut reader = Cursor::new(framed_in.into_bytes());
        let mut output = Vec::new();
        serve_rpc(&mut reader, &mut output).expect("framed loop should survive parse error");

        let resps = parse_content_length_responses(&output);
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["id"], Value::Null);
        assert_eq!(resps[0]["error"]["code"], -32700);
        assert_eq!(resps[1]["id"], 8);
        assert_eq!(resps[1]["result"], json!({}));
    }

    #[test]
    fn unknown_method_returns_32601_and_notifications_emit_nothing() {
        let input = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 9, "method": "unknown/method" }),
            json!({ "jsonrpc": "2.0", "id": 10, "method": "ping" }),
        );
        let mut reader = Cursor::new(input.into_bytes());
        let mut output = Vec::new();
        serve_rpc(&mut reader, &mut output).expect("serve unknown method");

        let resps = parse_ndjson_responses(&output);
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["id"], 9);
        assert_eq!(resps[0]["error"]["code"], -32601);
        assert!(resps[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown/method"));
        assert_eq!(resps[1]["id"], 10);
        assert_eq!(resps[1]["result"], json!({}));
    }

    #[test]
    fn tool_calls_validate_required_arguments_and_formats() {
        let requests = [
            (1, "oa_init", json!({}), "bench_cmd"),
            (2, "oa_checkpoint", json!({}), "action"),
            (
                3,
                "oa_checkpoint",
                json!({ "action": "bogus", "hypothesis": "x" }),
                "invalid action",
            ),
            (
                4,
                "oa_checkpoint",
                json!({ "action": "keep" }),
                "hypothesis",
            ),
            (5, "oa_compare", json!({}), "cmd_a"),
            (6, "oa_compare", json!({ "cmd_a": "echo a" }), "cmd_b"),
            (7, "oa_compare", json!({ "git_a": "HEAD" }), "bench_cmd"),
            (
                8,
                "oa_report",
                json!({ "format": "pdf" }),
                "invalid format 'pdf'",
            ),
            (
                9,
                "oa_report",
                json!({ "format": "yaml" }),
                "invalid format 'yaml'",
            ),
            (10, "oa_report", json!({ "format": 123 }), "invalid format"),
            (
                11,
                "oa_diff",
                json!({ "format": "yaml" }),
                "invalid format 'yaml'",
            ),
            (
                12,
                "oa_diff",
                json!({ "format": "pdf" }),
                "invalid format 'pdf'",
            ),
            (13, "oa_clean", json!({}), "confirm=true"),
            (14, "oa_clean", json!({ "confirm": false }), "confirm=true"),
            (
                15,
                "oa_clean",
                json!({ "confirm": "yes" }),
                "invalid argument 'confirm'",
            ),
            (
                16,
                "oa_clean",
                json!({ "confirm": true, "delete_refs": "yes" }),
                "invalid argument 'delete_refs'",
            ),
            (17, "oa_nonexistent", json!({}), "unknown tool"),
            (18, "oa_compare_matrix", json!({}), "candidates"),
            (
                19,
                "oa_compare_matrix",
                json!({ "candidates": ["echo a"] }),
                "at least 2",
            ),
            (
                20,
                "oa_compare_matrix",
                json!({ "git_refs": ["HEAD~1", "HEAD"] }),
                "bench",
            ),
            (
                21,
                "oa_compare_matrix",
                json!({ "git_refs": ["HEAD~1", "HEAD"], "candidates": ["a", "b"] }),
                "cannot combine",
            ),
            (22, "oa_bisect", json!({}), "good"),
            (23, "oa_bisect", json!({ "good": "HEAD~1" }), "bad"),
            (
                24,
                "oa_bisect",
                json!({ "good": "HEAD~1", "bad": "HEAD" }),
                "bench",
            ),
            (25, "oa_trend", json!({}), "paths"),
            (
                26,
                "oa_trend",
                json!({ "paths": ["a.json"], "sort": "bogus" }),
                "invalid --sort",
            ),
            (
                27,
                "oa_compare",
                json!({ "baseline_snapshot": "base.json" }),
                "candidate command",
            ),
            (
                28,
                "oa_compare",
                json!({ "baseline_snapshot": "base.json", "git_a": "main", "bench_cmd": "echo hi" }),
                "cannot combine",
            ),
            (29, "oa_profile_diff", json!({}), "base"),
            (30, "oa_profile_diff", json!({ "base": "a.folded" }), "cand"),
            (
                31,
                "oa_profile_diff",
                json!({ "base": "a.folded", "cand": "b.folded", "format": "pdf" }),
                "invalid --format",
            ),
            (
                32,
                "oa_suite",
                json!({ "config": "nonexistent_suite_file.toml", "format": "pdf" }),
                "invalid --format",
            ),
            (
                33,
                "oa_suite",
                json!({ "config": "nonexistent_suite_file_xyz.toml" }),
                "failed to read suite config",
            ),
        ];

        let mut input = String::new();
        for (id, name, arguments, _) in &requests {
            let line = serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments
                }
            }))
            .unwrap();
            input.push_str(&line);
            input.push('\n');
        }

        let mut reader = Cursor::new(input.into_bytes());
        let mut output = Vec::new();
        serve_rpc(&mut reader, &mut output).expect("serve validation calls");

        let resps = parse_ndjson_responses(&output);
        assert_eq!(resps.len(), requests.len());
        for (resp, (id, name, _, expected_substr)) in resps.iter().zip(requests.iter()) {
            assert_eq!(resp["id"], *id);
            assert_eq!(
                resp["result"]["isError"], true,
                "tool {name} (id={id}) should set isError=true"
            );
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains(expected_substr),
                "tool {name} (id={id}) expected '{expected_substr}' in '{text}'"
            );
        }
    }
}
