use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static E2E_SEQ: AtomicU64 = AtomicU64::new(0);

fn oa_bin() -> &'static str {
    env!("CARGO_BIN_EXE_oa")
}

fn run_oa(args: &[&str]) -> Output {
    Command::new(oa_bin())
        .args(args)
        .output()
        .expect("failed to execute oa binary")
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
    panic!("python3 or python is required to run CLI e2e tests");
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("oa_cli_e2e_{label}_{}_{}", std::process::id(), seq));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.path)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git_repo(&self) {
        self.git(&["init"]);
        self.git(&["config", "user.name", "OA CLI Test"]);
        self.git(&["config", "user.email", "oa-cli@example.com"]);
        self.git(&["config", "core.autocrlf", "false"]);
    }

    fn write(&self, name: &str, content: &str) {
        let p = self.path.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(p, content).expect("write file");
    }

    fn path_str(&self) -> String {
        self.path.to_string_lossy().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn cli_version_help_subcommand_doctor_and_completions() {
    // --version
    let ver = run_oa(&["--version"]);
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert_eq!(ver_out.trim(), format!("oa {}", env!("CARGO_PKG_VERSION")));

    // `oa help compare` prints subcommand help, not top-level help
    let help_cmp = run_oa(&["help", "compare"]);
    assert!(help_cmp.status.success());
    let cmp_txt = String::from_utf8_lossy(&help_cmp.stdout);
    assert!(cmp_txt.contains("oa compare <CMD_A> <CMD_B>"));
    assert!(cmp_txt.contains("--fail-on-regression"));
    assert!(!cmp_txt.contains("oa - Optimize Anything"));

    // `oa help completions` prints completions help
    let help_comp = run_oa(&["help", "completions"]);
    assert!(help_comp.status.success());
    assert!(String::from_utf8_lossy(&help_comp.stdout)
        .contains("oa completions <bash|zsh|fish|powershell>"));

    // `oa help unknown` fails cleanly
    let help_bad = run_oa(&["help", "nonexistent-subcmd"]);
    assert!(!help_bad.status.success());
    assert!(String::from_utf8_lossy(&help_bad.stderr).contains("unknown command"));

    // `oa doctor --json`
    let doc = run_oa(&["doctor", "--json"]);
    assert!(
        doc.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let doc_json: serde_json::Value =
        serde_json::from_slice(&doc.stdout).expect("valid doctor JSON");
    assert_eq!(doc_json["version"], env!("CARGO_PKG_VERSION"));
    assert!(doc_json["checks"].is_array());
    assert!(doc_json["agents"].is_array());

    // `oa completions bash|zsh|fish|powershell` + `--out=<file>`
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = run_oa(&["completions", shell]);
        assert!(
            out.status.success(),
            "completions {shell} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let script = String::from_utf8_lossy(&out.stdout);
        assert!(script.contains("completions"));
        assert!(script.contains("pareto"));
        assert!(script.contains("heaptrack"));
    }

    let tmp = TempDir::new("completions_out");
    let out_file = tmp.path.join("oa.bash");
    let out_flag = format!("--out={}", out_file.display());
    let written = run_oa(&["completions", "bash", &out_flag]);
    assert!(
        written.status.success(),
        "completions --out failed: {}",
        String::from_utf8_lossy(&written.stderr)
    );
    let file_contents = fs::read_to_string(&out_file).expect("read written completions");
    assert!(file_contents.contains("_oa_completions"));

    let bad_shell = run_oa(&["completions", "tcsh"]);
    assert!(!bad_shell.status.success());
    assert!(String::from_utf8_lossy(&bad_shell.stderr).contains("unsupported shell"));

    // `oa help man`, `oa man --help`, `oa man`, and `oa man -o <file>`
    let help_man = run_oa(&["help", "man"]);
    assert!(help_man.status.success());
    assert!(String::from_utf8_lossy(&help_man.stdout).contains("oa man [-o|--out <FILE>]"));

    let man_help = run_oa(&["man", "--help"]);
    assert!(man_help.status.success());
    assert!(String::from_utf8_lossy(&man_help.stdout).contains("oa man [-o|--out <FILE>]"));

    let man_stdout = run_oa(&["man"]);
    assert!(man_stdout.status.success());
    let man_txt = String::from_utf8_lossy(&man_stdout.stdout);
    assert!(man_txt.starts_with(".TH OA 1 "));
    assert!(man_txt.contains(".SH COMMANDS"));
    assert!(man_txt.contains("bisect"));

    let man_file = tmp.path.join("oa.1");
    let man_written = run_oa(&["man", "-o", &man_file.to_string_lossy()]);
    assert!(
        man_written.status.success(),
        "oa man -o failed: {}",
        String::from_utf8_lossy(&man_written.stderr)
    );
    let man_file_txt = fs::read_to_string(&man_file).expect("read written manpage");
    assert_eq!(man_file_txt, man_txt.as_ref());
}

#[test]
fn cli_compare_equals_flags_env_csv_svg_and_markdown() {
    let py = python_bin();
    let tmp = TempDir::new("compare_equals");
    tmp.write(
        "bench.py",
        "import os, sys\nassert os.environ.get('OA_TEST') == '1', 'missing OA_TEST'\nprint('ok')\n",
    );

    let cmd = format!("{py} bench.py");
    let path_flag = format!("--path={}", tmp.path_str());
    let csv_file = tmp.path.join("samples.csv");
    let svg_file = tmp.path.join("chart.svg");
    let csv_flag = format!("--csv={}", csv_file.display());
    let svg_flag = format!("--svg={}", svg_file.display());

    // Run compare with --flag=value options + --json + --csv + --svg
    let out = run_oa(&[
        "compare",
        "--pairs=2",
        "--warmup=0",
        "--env=OA_TEST=1",
        "--metric=wall",
        "--theme=light",
        "--check-output",
        "--json",
        &csv_flag,
        &svg_flag,
        &path_flag,
        "--",
        &cmd,
        &cmd,
    ]);
    assert!(
        out.status.success(),
        "compare --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid compare JSON");
    assert_eq!(parsed["outputs_identical"], true);
    assert_eq!(parsed["pair_samples"].as_array().map(Vec::len), Some(3));

    let csv_text = fs::read_to_string(&csv_file).expect("read CSV");
    assert!(csv_text.lines().count() >= 4, "expected header + 3 rows");
    let svg_text = fs::read_to_string(&svg_file).expect("read SVG");
    assert!(svg_text.contains("<svg") && svg_text.contains("</svg>"));

    // Run compare with --markdown --no-footer
    let md_out = run_oa(&[
        "compare",
        "--pairs=2",
        "--warmup=0",
        "--env=OA_TEST=1",
        "--markdown",
        "--no-footer",
        &path_flag,
        &cmd,
        &cmd,
    ]);
    assert!(
        md_out.status.success(),
        "compare --markdown failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_txt = String::from_utf8_lossy(&md_out.stdout);
    assert!(md_txt.contains("| Metric |"));
    assert!(!md_txt.contains("Measured with"));
}

#[test]
fn cli_rejects_bool_values_avoids_help_hijack_and_runs_init_status_clean() {
    // Boolean flags must reject =value cleanly.
    for args in [
        vec!["doctor", "--json=true"],
        vec!["status", "--json=false"],
        vec!["init", "--allow-dirty=1", "--bench=echo"],
        vec!["compare", "--check-output=yes", "echo a", "echo b"],
        vec!["completions", "bash", "--help=1"],
    ] {
        let out = run_oa(&args);
        assert!(
            !out.status.success(),
            "expected failure for {args:?}, got success"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("does not accept a value"),
            "unexpected stderr for {args:?}: {stderr}"
        );
    }

    let py = python_bin();
    let repo = TempDir::new("init_status_clean");
    repo.init_git_repo();
    repo.write(
        "bench.py",
        "import time\nprint('--help ts=' + str(time.time_ns()))\nprint('result=42')\n",
    );
    repo.git(&["add", "bench.py"]);
    repo.git(&["commit", "-m", "initial"]);

    // `-h` passed as value to `--hypothesis` must NOT be hijacked as help.
    let cp_out = run_oa(&[
        "checkpoint",
        "--revert",
        "--hypothesis",
        "-h",
        &format!("--path={}", repo.path_str()),
    ]);
    assert!(!cp_out.status.success());
    assert!(
        !String::from_utf8_lossy(&cp_out.stdout).contains("USAGE:"),
        "checkpoint --hypothesis -h was hijacked as help"
    );

    // `--ignore-line --help` must treat `--help` as the ignored substring, NOT print help!
    let bench_flag = format!("--bench={py} bench.py");
    let path_flag = format!("--path={}", repo.path_str());
    let init_out = run_oa(&[
        "init",
        &bench_flag,
        "--ignore-line",
        "--help",
        "--pairs=3",
        "--warmup=0",
        "--min-speedup=1.05",
        "--alpha=0.05",
        &path_flag,
        "--json",
    ]);
    assert!(
        init_out.status.success(),
        "oa init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let init_stdout = String::from_utf8_lossy(&init_out.stdout);
    assert!(
        !init_stdout.starts_with("USAGE:"),
        "--ignore-line --help was hijacked as help"
    );
    let init_json: serde_json::Value = serde_json::from_str(&init_stdout).expect("valid init JSON");
    assert!(!init_json["baseline_commit"]
        .as_str()
        .unwrap_or("")
        .is_empty());

    let cfg_text = fs::read_to_string(repo.path.join(".oa").join("config.json"))
        .expect("read .oa/config.json");
    let cfg_json: serde_json::Value = serde_json::from_str(&cfg_text).expect("parse config.json");
    let ignored = cfg_json["equivalence"]["ignore_substrings"]
        .as_array()
        .expect("ignore_substrings array");
    assert!(
        ignored.iter().any(|v| v.as_str() == Some("--help")),
        "expected '--help' in ignore_substrings, got {ignored:?}"
    );

    // `oa status --path=<repo> --json`
    let status_out = run_oa(&["status", &path_flag, "--json"]);
    assert!(
        status_out.status.success(),
        "oa status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("valid status JSON");
    assert_eq!(status_json["cheat_guard_ok"], true);

    // `oa report --format=svg --theme=light --out=<file>`
    let report_svg = repo.path.join("report.svg");
    let report_out = run_oa(&[
        "report",
        "--format=svg",
        "--theme=light",
        &format!("--out={}", report_svg.display()),
        &path_flag,
    ]);
    assert!(
        report_out.status.success(),
        "oa report failed: {}",
        String::from_utf8_lossy(&report_out.stderr)
    );
    let rep_svg_txt = fs::read_to_string(&report_svg).expect("read report svg");
    assert!(rep_svg_txt.contains("<svg"));

    // `oa clean --refs --path=<repo> --json`
    let clean_out = run_oa(&["clean", "--refs", &path_flag, "--json"]);
    assert!(
        clean_out.status.success(),
        "oa clean failed: {}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    let clean_json: serde_json::Value =
        serde_json::from_slice(&clean_out.stdout).expect("valid clean JSON");
    assert_eq!(clean_json["removed_oa_dir"], true);
    assert!(!repo.path.join(".oa").exists());
}

#[test]
fn cli_compare_matrix_json_markdown_html_and_two_way_html() {
    let py = python_bin();
    let tmp = TempDir::new("compare_matrix_html");
    tmp.write("c0.py", "print('result=42')\n");
    tmp.write("c1.py", "print('result=42')\n");
    tmp.write("c2.py", "print('result=42')\n");

    let cmd0 = format!("{py} c0.py");
    let cmd1 = format!("{py} c1.py");
    let cmd2 = format!("{py} c2.py");
    let path_flag = format!("--path={}", tmp.path_str());

    let html_file = tmp.path.join("matrix.html");
    let svg_file = tmp.path.join("matrix.svg");
    let csv_file = tmp.path.join("matrix.csv");

    // 3-command matrix with --json, --html, --svg, --csv, --theme=light, --check-output
    let out = run_oa(&[
        "compare",
        "--pairs=3",
        "--warmup=1",
        "--theme=light",
        "--check-output",
        "--json",
        &format!("--html={}", html_file.display()),
        &format!("--svg={}", svg_file.display()),
        &format!("--csv={}", csv_file.display()),
        &path_flag,
        &cmd0,
        &cmd1,
        &cmd2,
    ]);
    assert!(
        out.status.success(),
        "3-way compare matrix --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid matrix JSON");
    assert_eq!(parsed["rounds"], 3);
    assert_eq!(parsed["all_outputs_identical"], true);
    let cands = parsed["candidates"].as_array().expect("candidates array");
    assert_eq!(cands.len(), 3);
    assert_eq!(cands[0]["rank"], 1);
    assert_eq!(cands[1]["rank"], 2);
    assert_eq!(cands[2]["rank"], 3);

    let rounds = parsed["round_samples"]
        .as_array()
        .expect("round_samples array");
    assert_eq!(rounds.len(), 3);
    assert_eq!(rounds[0]["order"], serde_json::json!([0, 1, 2]));
    assert_eq!(rounds[1]["order"], serde_json::json!([1, 2, 0]));
    assert_eq!(rounds[2]["order"], serde_json::json!([2, 0, 1]));

    let html_text = fs::read_to_string(&html_file).expect("read matrix HTML");
    assert!(html_text.starts_with("<!DOCTYPE html>"));
    assert!(html_text.contains("data-theme=\"light\""));
    assert!(html_text.contains("#ffffff"));
    assert!(html_text.contains("<svg ") && html_text.contains("</svg>"));
    assert!(html_text.contains("Interleaved Round Samples"));
    let html_no_ns = html_text.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!html_no_ns.contains("http://") && !html_no_ns.contains("https://"));

    let svg_text = fs::read_to_string(&svg_file).expect("read matrix SVG");
    assert!(svg_text.starts_with("<svg ") && svg_text.contains("</svg>"));

    let csv_text = fs::read_to_string(&csv_file).expect("read matrix CSV");
    let csv_lines: Vec<&str> = csv_text.lines().collect();
    assert_eq!(csv_lines.len(), 4);
    assert_eq!(csv_lines[0], "round,order,cand_0_ms,cand_1_ms,cand_2_ms");
    assert!(csv_lines[1].starts_with("1,0-1-2,"));
    assert!(csv_lines[2].starts_with("2,1-2-0,"));
    assert!(csv_lines[3].starts_with("3,2-0-1,"));

    // 3-command matrix with --markdown --no-footer
    let md_out = run_oa(&[
        "compare",
        "--pairs=3",
        "--warmup=0",
        "--markdown",
        "--no-footer",
        &path_flag,
        &cmd0,
        &cmd1,
        &cmd2,
    ]);
    assert!(
        md_out.status.success(),
        "3-way compare matrix --markdown failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_text = String::from_utf8_lossy(&md_out.stdout);
    assert!(md_text.contains("### oa compare matrix"));
    assert!(md_text.contains("| Rank | Candidate |"));
    assert!(!md_text.contains("Measured with"));

    // 2-way compare also exports self-contained HTML with --html
    let two_way_html = tmp.path.join("two_way.html");
    let two_out = run_oa(&[
        "compare",
        "--pairs=3",
        "--warmup=0",
        "--theme=dark",
        &format!("--html={}", two_way_html.display()),
        &path_flag,
        &cmd0,
        &cmd1,
    ]);
    assert!(
        two_out.status.success(),
        "2-way compare --html failed: {}",
        String::from_utf8_lossy(&two_out.stderr)
    );
    let two_html_text = fs::read_to_string(&two_way_html).expect("read 2-way HTML");
    assert!(two_html_text.starts_with("<!DOCTYPE html>"));
    assert!(two_html_text.contains("data-theme=\"dark\""));
    assert!(two_html_text.contains("#0d1117"));
    assert!(two_html_text.contains("<svg ") && two_html_text.contains("</svg>"));
    assert!(two_html_text.contains("Interleaved Pair Samples"));
}

#[test]
fn cli_report_html_and_git_refs_matrix_cleanup() {
    let py = python_bin();
    let repo = TempDir::new("report_html_and_git_refs");
    repo.init_git_repo();

    // Commit 1
    repo.write("bench.py", "print('ver=ok')\n");
    repo.git(&["add", "bench.py"]);
    repo.git(&["commit", "-m", "v1"]);

    // Commit 2
    repo.write("bench.py", "x = 1 + 1\nprint('ver=ok')\n");
    repo.git(&["add", "bench.py"]);
    repo.git(&["commit", "-m", "v2"]);

    // Commit 3
    repo.write("bench.py", "x = 2 + 2\nprint('ver=ok')\n");
    repo.git(&["add", "bench.py"]);
    repo.git(&["commit", "-m", "v3"]);

    let path_flag = format!("--path={}", repo.path_str());
    let bench_flag = format!("--bench={py} bench.py");
    let git_html = repo.path.join("git_matrix.html");

    // Compare 3 git revisions via --git-refs and verify RAII worktree cleanup.
    let gm_out = run_oa(&[
        "compare",
        "--git-refs=HEAD~2,HEAD~1,HEAD",
        &bench_flag,
        "--pairs=3",
        "--warmup=0",
        "--check-output",
        "--json",
        &format!("--html={}", git_html.display()),
        &path_flag,
    ]);
    assert!(
        gm_out.status.success(),
        "compare --git-refs failed: {}",
        String::from_utf8_lossy(&gm_out.stderr)
    );
    let gm_json: serde_json::Value =
        serde_json::from_slice(&gm_out.stdout).expect("valid git-refs matrix JSON");
    assert_eq!(gm_json["all_outputs_identical"], true);
    let gm_cands = gm_json["candidates"].as_array().expect("candidates");
    assert_eq!(gm_cands.len(), 3);
    let labels: Vec<&str> = gm_cands
        .iter()
        .filter_map(|c| c["label"].as_str())
        .collect();
    assert!(labels.iter().any(|l| l.starts_with("HEAD~2 ")));
    assert!(labels.iter().any(|l| l.starts_with("HEAD~1 ")));
    assert!(labels.iter().any(|l| l.starts_with("HEAD ")));

    let gm_html_txt = fs::read_to_string(&git_html).expect("read git matrix html");
    assert!(gm_html_txt.starts_with("<!DOCTYPE html>"));
    assert!(gm_html_txt.contains("<svg ") && gm_html_txt.contains("</svg>"));

    // Remove the generated untracked file before checking worktrees and initializing oa session.
    let _ = fs::remove_file(&git_html);

    let wt_out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo.path)
        .output()
        .expect("git worktree list");
    assert!(wt_out.status.success());
    let wt_count = String::from_utf8_lossy(&wt_out.stdout)
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count();
    assert_eq!(
        wt_count, 1,
        "all temporary shadow worktrees from --git-refs must be cleaned up via RAII"
    );

    // Initialize a session and export `oa report --format=html` in dark and light themes.
    let init_out = run_oa(&[
        "init",
        &bench_flag,
        "--pairs=3",
        "--warmup=0",
        &path_flag,
        "--json",
    ]);
    assert!(
        init_out.status.success(),
        "oa init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let dark_report = repo.path.join("report_dark.html");
    let rep_dark = run_oa(&[
        "report",
        "--format=html",
        "--theme=dark",
        &format!("--out={}", dark_report.display()),
        &path_flag,
    ]);
    assert!(
        rep_dark.status.success(),
        "oa report --format=html --theme=dark failed: {}",
        String::from_utf8_lossy(&rep_dark.stderr)
    );
    let dark_txt = fs::read_to_string(&dark_report).expect("read dark html report");
    assert!(dark_txt.starts_with("<!DOCTYPE html>"));
    assert!(dark_txt.contains("data-theme=\"dark\""));
    assert!(dark_txt.contains("#0d1117"));
    assert!(dark_txt.contains("<svg ") && dark_txt.contains("</svg>"));
    assert!(dark_txt.contains("Equivalence SHA-256"));
    assert!(dark_txt.contains("Experiment Ledger"));
    let dark_no_ns = dark_txt.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!dark_no_ns.contains("http://") && !dark_no_ns.contains("https://"));

    let rep_light = run_oa(&["report", "--format", "html", "--theme", "light", &path_flag]);
    assert!(
        rep_light.status.success(),
        "oa report --format html --theme light failed: {}",
        String::from_utf8_lossy(&rep_light.stderr)
    );
    let light_txt = String::from_utf8_lossy(&rep_light.stdout);
    assert!(light_txt.starts_with("<!DOCTYPE html>"));
    assert!(light_txt.contains("data-theme=\"light\""));
    assert!(light_txt.contains("#ffffff"));
    assert!(light_txt.contains("<svg ") && light_txt.contains("</svg>"));
}

#[test]
fn cli_report_csv_and_sarif_and_compare_sarif() {
    let py = python_bin();
    let tmp = TempDir::new("csv_and_sarif");
    tmp.write("fast.py", "print('done')\n");
    tmp.write(
        "slow.py",
        "_ = sum(i * i for i in range(3000000))\nprint('done')\n",
    );
    tmp.write("diff.py", "print('different')\n");

    let path_flag = format!("--path={}", tmp.path_str());
    let fast_cmd = format!("{py} fast.py");
    let slow_cmd = format!("{py} slow.py");
    let diff_cmd = format!("{py} diff.py");

    // 1. Compare regression emits OA001 in SARIF 2.1.0.
    let reg_sarif = tmp.path.join("reg.sarif");
    let reg_out = run_oa(&[
        "compare",
        "--pairs=5",
        "--warmup=0",
        "--min-speedup=1.1",
        "--alpha=0.05",
        &format!("--sarif={}", reg_sarif.display()),
        &path_flag,
        &fast_cmd,
        &slow_cmd,
    ]);
    assert!(
        reg_out.status.success(),
        "compare --sarif regression failed: {}",
        String::from_utf8_lossy(&reg_out.stderr)
    );
    let reg_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&reg_sarif).expect("read reg.sarif"))
            .expect("valid SARIF JSON");
    assert_eq!(reg_json["version"], "2.1.0");
    assert_eq!(reg_json["runs"][0]["tool"]["driver"]["name"], "oa");
    let reg_rules: Vec<&str> = reg_json["runs"][0]["results"]
        .as_array()
        .expect("results array")
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    assert!(
        reg_rules.contains(&"OA001"),
        "expected OA001 in {reg_rules:?}"
    );

    // 2. Compare matrix with output mismatch emits OA003 in SARIF 2.1.0.
    let mat_sarif = tmp.path.join("matrix.sarif");
    let mat_out = run_oa(&[
        "compare",
        "--pairs=3",
        "--warmup=0",
        &format!("--sarif={}", mat_sarif.display()),
        &path_flag,
        &fast_cmd,
        &fast_cmd,
        &diff_cmd,
    ]);
    assert!(
        mat_out.status.success(),
        "matrix compare --sarif failed: {}",
        String::from_utf8_lossy(&mat_out.stderr)
    );
    let mat_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mat_sarif).expect("read matrix.sarif"))
            .expect("valid matrix SARIF JSON");
    let mat_rules: Vec<&str> = mat_json["runs"][0]["results"]
        .as_array()
        .expect("results array")
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    assert!(
        mat_rules.contains(&"OA003"),
        "expected OA003 in {mat_rules:?}"
    );

    // 3. Session `oa report --format=csv` and `oa report --format=sarif` (clean + OA004 Cheat Guard violation).
    let repo = TempDir::new("session_csv_sarif");
    repo.init_git_repo();
    repo.write("bench.py", "print('ok')\n");
    repo.write("test_core.py", "assert 1 + 1 == 2\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "initial"]);

    let repo_path = format!("--path={}", repo.path_str());
    let init_out = run_oa(&[
        "init",
        &format!("--bench={py} bench.py"),
        "--pairs=3",
        "--warmup=0",
        &repo_path,
        "--json",
    ]);
    assert!(
        init_out.status.success(),
        "oa init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let csv_file = repo.path.join("report.csv");
    let csv_out = run_oa(&[
        "report",
        "--format=csv",
        &format!("--out={}", csv_file.display()),
        &repo_path,
    ]);
    assert!(
        csv_out.status.success(),
        "oa report --format=csv failed: {}",
        String::from_utf8_lossy(&csv_out.stderr)
    );
    let csv_txt = fs::read_to_string(&csv_file).expect("read report.csv");
    let csv_lines: Vec<&str> = csv_txt.lines().collect();
    assert!(csv_lines.len() >= 2);
    assert_eq!(
        csv_lines[0],
        "id,label,commit,wall_median_ms,wall_iqr_ms,peak_rss_kb,wall_speedup,rss_delta_pct,p_value,verdict,equivalent,stdout_sha256"
    );
    assert!(csv_lines[1].starts_with("0,baseline,"));

    let clean_sarif_out = run_oa(&["report", "--format=sarif", &repo_path]);
    assert!(clean_sarif_out.status.success());
    let clean_sarif: serde_json::Value =
        serde_json::from_slice(&clean_sarif_out.stdout).expect("valid clean session SARIF");
    assert_eq!(clean_sarif["version"], "2.1.0");
    assert_eq!(
        clean_sarif["runs"][0]["results"].as_array().unwrap().len(),
        0
    );

    // Tamper with auto-locked test_core.py -> SARIF must emit OA004 pointing at test_core.py.
    repo.write("test_core.py", "assert True\n");
    let tamper_sarif_file = repo.path.join("tamper.sarif");
    let tamper_out = run_oa(&[
        "report",
        "--format=sarif",
        &format!("--out={}", tamper_sarif_file.display()),
        &repo_path,
    ]);
    assert!(tamper_out.status.success());
    let tamper_sarif: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&tamper_sarif_file).expect("read tamper.sarif"))
            .expect("valid tamper SARIF");
    let tamper_results = tamper_sarif["runs"][0]["results"].as_array().unwrap();
    assert!(
        tamper_results.iter().any(|r| r["ruleId"] == "OA004"
            && r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] == "test_core.py"),
        "expected OA004 for test_core.py, got {tamper_results:?}"
    );
}

#[test]
fn cli_bisect_pinpoints_regressing_commit_and_writes_reports() {
    // Verify `oa help bisect`
    let help_out = run_oa(&["help", "bisect"]);
    assert!(help_out.status.success());
    let help_txt = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_txt.contains("oa bisect --good <REF> --bad <REF> --bench <CMD>"));

    let py = python_bin();
    let repo = TempDir::new("bisect_e2e");
    repo.init_git_repo();

    let mut shas = Vec::new();
    let fast_body = "print(sum(range(100)))\n";
    let slow_body = "_ = sum(i * i for i in range(3000000))\nprint(sum(range(100)))\n";

    // Commit 1 (good) -> Commit 2 (good) -> Commit 3 (CULPRIT) -> Commit 4 (bad) -> Commit 5 (bad / HEAD)
    let commit_specs = [
        ("commit 1: baseline fast", format!("# c1\n{fast_body}")),
        ("commit 2: harmless comment", format!("# c2\n{fast_body}")),
        ("commit 3: introduce slowdown", format!("# c3\n{slow_body}")),
        ("commit 4: unrelated tweak", format!("# c4\n{slow_body}")),
        ("commit 5: final head", format!("# c5\n{slow_body}")),
    ];
    for (msg, body) in &commit_specs {
        repo.write("work.py", body);
        repo.git(&["add", "work.py"]);
        repo.git(&["commit", "-m", msg]);
        let rev = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo.path)
            .output()
            .expect("rev-parse HEAD");
        assert!(rev.status.success());
        shas.push(String::from_utf8_lossy(&rev.stdout).trim().to_string());
    }

    let md_file = repo.path.join("bisect.md");
    let csv_file = repo.path.join("bisect.csv");
    let html_file = repo.path.join("bisect.html");
    let out = run_oa(&[
        "bisect",
        &format!("--good={}", shas[0]),
        "--bad=HEAD",
        &format!("--bench={py} work.py"),
        "--runs=5",
        "--warmup=0",
        "--threshold=25",
        "--check-output",
        "--json",
        &format!("--markdown={}", md_file.display()),
        &format!("--csv={}", csv_file.display()),
        &format!("--html={}", html_file.display()),
        &format!("--path={}", repo.path_str()),
    ]);
    assert!(
        out.status.success(),
        "oa bisect failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid bisect JSON");
    assert_eq!(parsed["regression_found"], true);
    assert_eq!(parsed["total_commits"], 4);
    assert_eq!(
        parsed["culprit"]["sha"].as_str(),
        Some(shas[2].as_str()),
        "expected commit #3 ({}) as culprit, got {:?}",
        shas[2],
        parsed["culprit"]
    );
    assert_eq!(
        parsed["culprit"]["subject"].as_str(),
        Some("commit 3: introduce slowdown")
    );
    let steps = parsed["steps"].as_array().expect("steps array");
    assert!(
        steps.len() <= 3,
        "expected O(log N) <= 3 steps for 4 commits, got {}",
        steps.len()
    );

    let md_txt = fs::read_to_string(&md_file).expect("read bisect.md");
    assert!(md_txt.contains("## oa bisect Regression Report"));
    assert!(md_txt.contains("### Culprit Commit"));
    assert!(md_txt.contains("commit 3: introduce slowdown"));

    let html_txt = fs::read_to_string(&html_file).expect("read bisect.html");
    assert!(html_txt.starts_with("<!DOCTYPE html>"));
    assert!(html_txt.contains("<svg ") && html_txt.contains("</svg>"));
    assert!(html_txt.contains("commit 3: introduce slowdown"));
    assert!(html_txt.contains("CULPRIT"));
    let html_no_ns = html_txt.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!html_no_ns.contains("http://") && !html_no_ns.contains("https://"));

    let csv_txt = fs::read_to_string(&csv_file).expect("read bisect.csv");
    assert!(csv_txt.starts_with("step,commit_index,short_sha,sha,"));
    assert!(csv_txt.contains("commit 3: introduce slowdown"));

    // Verify `--format=csv -o <FILE>` over a single-commit range.
    let out_csv_path = repo.path.join("out_only.csv");
    let out_fmt = run_oa(&[
        "bisect",
        &format!("--good={}", shas[1]),
        &format!("--bad={}", shas[2]),
        &format!("--bench={py} work.py"),
        "--runs=4",
        "--warmup=0",
        "--threshold=25",
        "--check-output",
        "--format=csv",
        "-o",
        &out_csv_path.to_string_lossy(),
        &format!("--path={}", repo.path_str()),
    ]);
    assert!(out_fmt.status.success());
    let out_csv = fs::read_to_string(&out_csv_path).expect("read out_only.csv");
    assert!(out_csv.contains("commit 3: introduce slowdown"));

    // Verify RAII cleanup of all temporary shadow worktrees and untouched HEAD.
    let wt_out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo.path)
        .output()
        .expect("git worktree list");
    let wt_count = String::from_utf8_lossy(&wt_out.stdout)
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count();
    assert_eq!(
        wt_count, 1,
        "all temporary shadow worktrees from oa bisect must be cleaned up via RAII"
    );

    let head_after = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo.path)
        .output()
        .expect("rev-parse HEAD");
    assert_eq!(
        String::from_utf8_lossy(&head_after.stdout).trim(),
        shas[4],
        "oa bisect must not modify the user's working tree HEAD"
    );
}

#[test]
fn cli_compare_save_and_baseline_snapshot_all_formats_and_check_output() {
    let py = python_bin();
    let tmp = TempDir::new("compare_snapshots");
    tmp.write("fast.py", "print('snap_ok')\n");
    tmp.write(
        "slow.py",
        "import time\ntime.sleep(0.12)\nprint('snap_ok')\n",
    );
    tmp.write("diff.py", "print('snap_diff')\n");

    let path_flag = format!("--path={}", tmp.path_str());
    let fast_cmd = format!("{py} fast.py");
    let slow_cmd = format!("{py} slow.py");
    let diff_cmd = format!("{py} diff.py");

    // 1. Single-command baseline snapshot capture with `--save-snapshot` and `--`.
    let base_snap = tmp.path.join("snaps").join("main.json");
    let cap_out = run_oa(&[
        "compare",
        &format!("--save-snapshot={}", base_snap.display()),
        "--label=main-v1",
        "--pairs=6",
        "--warmup=0",
        "--json",
        &path_flag,
        "--",
        &fast_cmd,
    ]);
    assert!(
        cap_out.status.success(),
        "single-command --save-snapshot failed: {}",
        String::from_utf8_lossy(&cap_out.stderr)
    );
    let cap_json: serde_json::Value =
        serde_json::from_slice(&cap_out.stdout).expect("valid snapshot JSON on stdout");
    assert_eq!(cap_json["schema_version"], 1);
    assert_eq!(cap_json["label"], "main-v1");
    assert_eq!(cap_json["wall_ms"].as_array().unwrap().len(), 6);
    assert!(cap_json["stdout_sha256"].as_str().unwrap().len() == 64);
    assert!(base_snap.is_file(), "snapshot file must be written");

    // 2. Compare slower candidate against saved snapshot across HTML, SVG, CSV, SARIF, JSON,
    //    and also save the candidate snapshot in one pass; --fail-on-regression must exit 2.
    let cand_snap = tmp.path.join("snaps").join("pr.json");
    let html_out = tmp.path.join("snap_cmp.html");
    let svg_out = tmp.path.join("snap_cmp.svg");
    let csv_out = tmp.path.join("snap_cmp.csv");
    let sarif_out = tmp.path.join("snap_cmp.sarif");

    let cmp_out = run_oa(&[
        "compare",
        &format!("--baseline-snapshot={}", base_snap.display()),
        &format!("--save-snapshot={}", cand_snap.display()),
        "--label=pr-slow",
        "--pairs=6",
        "--warmup=0",
        "--check-output",
        "--fail-on-regression",
        &format!("--html={}", html_out.display()),
        &format!("--svg={}", svg_out.display()),
        &format!("--csv={}", csv_out.display()),
        &format!("--sarif={}", sarif_out.display()),
        "--json",
        &path_flag,
        "--",
        &slow_cmd,
    ]);
    assert_eq!(
        cmp_out.status.code(),
        Some(2),
        "regression vs snapshot under --fail-on-regression must exit 2; stderr={}",
        String::from_utf8_lossy(&cmp_out.stderr)
    );
    let cmp_json: serde_json::Value =
        serde_json::from_slice(&cmp_out.stdout).expect("valid compare JSON");
    assert_eq!(cmp_json["verdict"], "SLOWER");
    assert_eq!(cmp_json["outputs_identical"], true);
    assert_eq!(cmp_json["cmd_a"], "snapshot:main-v1");
    assert_eq!(cmp_json["cmd_b"], "pr-slow");
    assert!(cand_snap.is_file(), "candidate snapshot must be saved");

    let html_txt = fs::read_to_string(&html_out).expect("read snap_cmp.html");
    assert!(html_txt.starts_with("<!DOCTYPE html>") && html_txt.contains("<svg "));
    let svg_txt = fs::read_to_string(&svg_out).expect("read snap_cmp.svg");
    assert!(svg_txt.starts_with("<svg ") && svg_txt.ends_with("</svg>\n"));
    let csv_txt = fs::read_to_string(&csv_out).expect("read snap_cmp.csv");
    assert!(csv_txt.contains(",SNAP,"));
    let sarif_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sarif_out).expect("read sarif"))
            .expect("valid SARIF");
    assert_eq!(sarif_val["version"], "2.1.0");
    assert_eq!(sarif_val["runs"][0]["results"][0]["ruleId"], "OA001");

    // 3. --check-output fails when candidate stdout SHA-256 differs from snapshot hash.
    let mismatch_out = run_oa(&[
        "compare",
        &format!("--baseline-snapshot={}", base_snap.display()),
        "--pairs=3",
        "--warmup=0",
        "--check-output",
        &path_flag,
        "--",
        &diff_cmd,
    ]);
    assert!(
        !mismatch_out.status.success(),
        "divergent stdout under --check-output must fail"
    );
    assert!(
        String::from_utf8_lossy(&mismatch_out.stderr).contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch message, got: {}",
        String::from_utf8_lossy(&mismatch_out.stderr)
    );

    // 4. Markdown output works seamlessly with --baseline-snapshot.
    let md_out = run_oa(&[
        "compare",
        &format!("--baseline-snapshot={}", base_snap.display()),
        "--pairs=3",
        "--warmup=0",
        "--markdown",
        "--no-footer",
        &path_flag,
        "--",
        &fast_cmd,
    ]);
    assert!(
        md_out.status.success(),
        "markdown compare vs snapshot failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    assert!(String::from_utf8_lossy(&md_out.stdout).contains("| Metric |"));
}

#[test]
fn cli_trend_analyzes_files_and_dirs_across_formats_and_regression_exit() {
    let tmp = TempDir::new("trend_cli");
    let dir = tmp.path.join("history");
    fs::create_dir_all(&dir).expect("create history dir");

    let write_snap = |name: &str, label: &str, ts: u64, wall: Vec<f64>, rss: Vec<u64>| {
        let wall_sum = oa::stats::summarize(&wall);
        let rss_f64: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
        let rss_sum = oa::stats::summarize(&rss_f64);
        let snap = serde_json::json!({
            "schema_version": 1,
            "created_at": oa::trend::format_unix_iso8601(ts),
            "created_at_unix": ts,
            "label": label,
            "command": "python3 bench.py",
            "git_sha": format!("00000000{ts:08x}"),
            "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI CPU", "logical_cpus": 4 },
            "wall_ms": wall,
            "peak_rss_kib": rss,
            "wall_summary": wall_sum,
            "peak_rss_summary": rss_sum,
            "peak_rss_median_kib": rss[0],
            "stdout_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        });
        fs::write(dir.join(name), serde_json::to_string_pretty(&snap).unwrap())
            .expect("write snapshot");
    };

    // Intentionally name files out of chronological order to test --sort time vs name vs none.
    write_snap(
        "03_latest.json",
        "v1.2-regressed",
        1_700_003_000,
        vec![130.0, 131.0, 129.0, 130.5, 129.5, 130.2],
        vec![15_000; 6],
    );
    write_snap(
        "01_first.json",
        "v1.0-base",
        1_700_001_000,
        vec![100.0, 100.5, 99.5, 100.2, 99.8, 100.0],
        vec![12_000; 6],
    );
    write_snap(
        "02_middle.json",
        "v1.1-fast",
        1_700_002_000,
        vec![85.0, 85.4, 84.6, 85.2, 84.8, 85.0],
        vec![11_000; 6],
    );

    // Help works via both `oa trend --help` and `oa help trend`.
    assert!(run_oa(&["trend", "--help"]).status.success());
    assert!(run_oa(&["help", "trend"]).status.success());

    // Directory input with --sort=time, --format=json, and --fail-on-regression -> exit 2.
    let dir_str = dir.to_string_lossy().to_string();
    let reg_out = run_oa(&[
        "trend",
        &dir_str,
        "--sort=time",
        "--threshold=5",
        "--fail-on-regression",
        "--format=json",
    ]);
    assert_eq!(
        reg_out.status.code(),
        Some(2),
        "trend with regression under --fail-on-regression must exit 2; stderr={}",
        String::from_utf8_lossy(&reg_out.stderr)
    );
    let rep: serde_json::Value = serde_json::from_slice(&reg_out.stdout).expect("valid trend JSON");
    assert_eq!(rep["snapshot_count"], 3);
    assert_eq!(rep["regressed"], true);
    assert_eq!(rep["regression_count"], 1);
    assert_eq!(rep["points"][0]["label"], "v1.0-base");
    assert_eq!(rep["points"][1]["label"], "v1.1-fast");
    assert_eq!(rep["points"][2]["label"], "v1.2-regressed");
    assert_eq!(rep["points"][2]["regressed"], true);

    // Explicit 2-file input without regression passes --fail-on-regression with exit 0.
    let f1 = dir.join("01_first.json").to_string_lossy().to_string();
    let f2 = dir.join("02_middle.json").to_string_lossy().to_string();
    let ok_out = run_oa(&[
        "trend",
        &f1,
        &f2,
        "--sort=none",
        "--threshold=5",
        "--fail-on-regression",
    ]);
    assert!(
        ok_out.status.success(),
        "non-regressing trend must exit 0; stderr={}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert!(String::from_utf8_lossy(&ok_out.stdout).contains("FASTER"));

    // Markdown, CSV, and self-contained HTML (with inline SVG sparkline) exports.
    let md_out = run_oa(&["trend", &dir_str, "--format=md"]);
    assert!(md_out.status.success());
    let md_txt = String::from_utf8_lossy(&md_out.stdout);
    assert!(md_txt.contains("# oa Performance Trend Report") && md_txt.contains("v1.2-regressed"));

    let csv_out = run_oa(&["trend", &dir_str, "--format=csv"]);
    assert!(csv_out.status.success());
    let csv_txt = String::from_utf8_lossy(&csv_out.stdout);
    assert!(csv_txt.starts_with("index,label,created_at,"));
    assert_eq!(csv_txt.lines().count(), 4);

    let html_file = tmp.path.join("trend.html");
    let html_out = run_oa(&[
        "trend",
        &dir_str,
        "--format=html",
        "--theme=light",
        &format!("--out={}", html_file.display()),
    ]);
    assert!(
        html_out.status.success(),
        "trend HTML failed: {}",
        String::from_utf8_lossy(&html_out.stderr)
    );
    let html_txt = fs::read_to_string(&html_file).expect("read trend.html");
    assert!(html_txt.starts_with("<!DOCTYPE html>"));
    assert!(html_txt.contains("data-theme=\"light\""));
    assert!(html_txt.contains("<polyline") && html_txt.contains("</svg>"));
    assert!(html_txt.contains("REGRESSION"));
    let html_no_ns = html_txt.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!html_no_ns.contains("http://") && !html_no_ns.contains("https://"));
}

#[test]
fn cli_profile_diff_folded_and_json_all_formats_and_doctor_env_audit() {
    let py = python_bin();
    let tmp = TempDir::new("profile_diff_cli");

    // 1. Compare two folded stack files (Windows-safe filenames; XSS payload inside symbol name).
    let base_folded = tmp.path.join("base_profile.folded");
    let cand_folded = tmp.path.join("cand_profile.folded");
    fs::write(
        &base_folded,
        "# baseline capture\n\
         main;parse;lex 60\n\
         main;parse;parse 20\n\
         main;render 20\n",
    )
    .unwrap();
    fs::write(
        &cand_folded,
        "main;parse;lex 20\n\
         main;parse;parse 10\n\
         main;render 20\n\
         main;fast_<script>alert(1)</script> 50\n",
    )
    .unwrap();

    let base_arg = base_folded.to_string_lossy().into_owned();
    let cand_arg = cand_folded.to_string_lossy().into_owned();

    // Text output
    let txt_out = run_oa(&[
        "profile-diff",
        &base_arg,
        &cand_arg,
        "--top=10",
        "--min-delta=1",
    ]);
    assert!(
        txt_out.status.success(),
        "profile-diff text failed: {}",
        String::from_utf8_lossy(&txt_out.stderr)
    );
    let txt = String::from_utf8_lossy(&txt_out.stdout);
    assert!(txt.contains("oa profile-diff (self share"));
    assert!(txt.contains("ADDED") && txt.contains("IMPROVED"));
    assert!(txt.contains("-40.00pp") && txt.contains("+50.00pp"));

    // Inclusive JSON output
    let json_out = run_oa(&[
        "profile-diff",
        &base_arg,
        &cand_arg,
        "--inclusive",
        "--json",
    ]);
    assert!(
        json_out.status.success(),
        "profile-diff --inclusive --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let diff_json: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("valid profile-diff JSON");
    assert_eq!(diff_json["inclusive"], true);
    assert_eq!(diff_json["base_format"], "folded_stacks");
    let entries = diff_json["entries"].as_array().unwrap();
    let parse_entry = entries
        .iter()
        .find(|e| e["function"] == "parse")
        .expect("parse entry");
    assert_eq!(parse_entry["status"], "improved");
    assert!((parse_entry["delta_pp"].as_f64().unwrap() - (-50.0)).abs() < 0.01);

    // Markdown output
    let md_out = run_oa(&["profile-diff", &base_arg, &cand_arg, "--format=md"]);
    assert!(md_out.status.success());
    let md = String::from_utf8_lossy(&md_out.stdout);
    assert!(md.contains("### oa profile-diff") && md.contains("| Status | Function |"));

    // Light HTML output to nested directory (verifies XSS escaping & inline SVG delta bars)
    let html_file = tmp.path.join("nested").join("diff.html");
    let html_out = run_oa(&[
        "profile-diff",
        &base_arg,
        &cand_arg,
        "--format=html",
        "--theme=light",
        "-o",
        &html_file.to_string_lossy(),
    ]);
    assert!(
        html_out.status.success(),
        "profile-diff HTML failed: {}",
        String::from_utf8_lossy(&html_out.stderr)
    );
    let html = fs::read_to_string(&html_file).expect("read diff.html");
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("data-theme=\"light\""));
    assert!(html.contains("<svg ") && html.contains("viewBox=\"0 0 120 14\""));
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    let html_no_ns = html.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!html_no_ns.contains("http://") && !html_no_ns.contains("https://"));

    // 2. Compare two live `oa profile --json` outputs directly!
    let script_a = tmp.path.join("bench_a.py");
    let script_b = tmp.path.join("bench_b.py");
    fs::write(
        &script_a,
        "def slow_a():\n    return sum(i * i for i in range(40000))\nprint(slow_a())\n",
    )
    .unwrap();
    fs::write(
        &script_b,
        "def fast_b():\n    return sum(i * i for i in range(40000))\nprint(fast_b())\n",
    )
    .unwrap();
    let script_a_str = script_a.to_string_lossy();
    let cmd_a = if script_a_str.contains(' ') {
        format!("{py} \"{script_a_str}\"")
    } else {
        format!("{py} {script_a_str}")
    };
    let prof_a = run_oa(&["profile", "--json", "--cmd", &cmd_a]);
    assert!(
        prof_a.status.success(),
        "oa profile A failed: {}",
        String::from_utf8_lossy(&prof_a.stderr)
    );
    let prof_b = run_oa(&[
        "profile",
        "--json",
        "--cmd",
        &format!("{py} \"{}\"", script_b.display()),
    ]);
    assert!(
        prof_b.status.success(),
        "oa profile B failed: {}",
        String::from_utf8_lossy(&prof_b.stderr)
    );
    let prof_a_path = tmp.path.join("prof_a.json");
    let prof_b_path = tmp.path.join("prof_b.json");
    fs::write(&prof_a_path, &prof_a.stdout).unwrap();
    fs::write(&prof_b_path, &prof_b.stdout).unwrap();

    let json_diff_out = run_oa(&[
        "profile-diff",
        &prof_a_path.to_string_lossy(),
        &prof_b_path.to_string_lossy(),
        "--min-delta=0",
        "--json",
    ]);
    assert!(
        json_diff_out.status.success(),
        "profile-diff on oa profile JSON failed: {}",
        String::from_utf8_lossy(&json_diff_out.stderr)
    );
    let json_diff: serde_json::Value =
        serde_json::from_slice(&json_diff_out.stdout).expect("valid JSON profile diff");
    assert_eq!(json_diff["base_format"], "oa_profile_json");
    assert_eq!(json_diff["cand_format"], "oa_profile_json");
    assert_eq!(json_diff["unit"], "ms");

    // 3. `oa doctor` surfaces environment stability audit in both text and JSON modes.
    let doc_txt_out = run_oa(&["doctor"]);
    assert!(doc_txt_out.status.success());
    let doc_txt = String::from_utf8_lossy(&doc_txt_out.stdout);
    assert!(
        doc_txt.contains("Environment stability audit"),
        "oa doctor missing stability audit section: {doc_txt}"
    );

    let doc_json_out = run_oa(&["doctor", "--json"]);
    assert!(doc_json_out.status.success());
    let doc_json: serde_json::Value =
        serde_json::from_slice(&doc_json_out.stdout).expect("valid doctor JSON");
    assert!(doc_json["env_audit"]["stable"].is_boolean());
    assert!(doc_json["env_audit"]["findings"].is_array());
    assert!(doc_json["env_audit"]["warnings"].is_array());
}

#[test]
fn cli_suite_toml_dry_run_filters_budgets_snapshots_and_all_formats() {
    let py = python_bin();
    let tmp = TempDir::new("suite_cli");

    let fast_py = tmp.path.join("fast.py");
    let slow_py = tmp.path.join("slow.py");
    let diff_py = tmp.path.join("diff.py");
    fs::write(&fast_py, "print(42)\n").unwrap();
    fs::write(&slow_py, "import time\ntime.sleep(0.35)\nprint(42)\n").unwrap();
    fs::write(&diff_py, "print(99)\n").unwrap();

    // 1. Clean passing suite with 2 benchmarks, tags, env, generous wall/RSS budgets,
    //    and --save-snapshots. Use warmup = 1, threshold = 200.0, and alpha = 0.01 so
    //    identical fast.py commands cannot trigger a statistical false-positive regression
    //    under noisy CI runner jitter (with runs = 4, min Mann-Whitney p is 0.0304 > 0.01).
    let pass_toml = tmp.path.join("pass.toml");
    fs::write(
        &pass_toml,
        format!(
            "[defaults]\n\
             runs = 4\n\
             warmup = 1\n\
             metric = \"wall\"\n\
             threshold = 200.0\n\
             alpha = 0.01\n\
             check_output = true\n\
             env = {{ SUITE_MARKER = \"ok\" }}\n\
             \n\
             [[bench]]\n\
             name = \"parse_fast\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n\
             max_wall_ms = 60000.0\n\
             max_rss_kib = 524288\n\
             tags = [\"parser\", \"fast\"]\n\
             \n\
             [[bench]]\n\
             name = \"render_fast\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n\
             tags = [\"render\"]\n"
        ),
    )
    .unwrap();

    // --dry-run with --filter and --tag
    let dry_out = run_oa(&[
        "suite",
        &pass_toml.to_string_lossy(),
        "--dry-run",
        "--filter=parse*",
        "--tag=parser",
        "--json",
    ]);
    assert!(
        dry_out.status.success(),
        "suite --dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_json: serde_json::Value =
        serde_json::from_slice(&dry_out.stdout).expect("valid dry-run JSON");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["passed"], true);
    assert_eq!(dry_json["total_benches"], 2);
    assert_eq!(dry_json["selected_benches"], 1);
    assert_eq!(dry_json["executed_benches"], 0);
    assert_eq!(dry_json["results"][0]["name"], "parse_fast");
    assert_eq!(dry_json["results"][0]["status"], "skipped");

    // Live passing suite + --save-snapshots <DIR>
    let snap_dir = tmp.path.join("snaps");
    let pass_out = run_oa(&[
        "suite",
        &pass_toml.to_string_lossy(),
        &format!("--save-snapshots={}", snap_dir.display()),
        "--json",
    ]);
    assert!(
        pass_out.status.success(),
        "passing suite failed (code {:?}):\nstdout={}\nstderr={}",
        pass_out.status.code(),
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let pass_json: serde_json::Value =
        serde_json::from_slice(&pass_out.stdout).expect("valid pass suite JSON");
    assert_eq!(pass_json["passed"], true);
    assert_eq!(pass_json["executed_benches"], 2);
    let saved_parse = snap_dir.join("parse_fast.json");
    let saved_render = snap_dir.join("render_fast.json");
    assert!(saved_parse.is_file(), "parse_fast.json snapshot must exist");
    assert!(
        saved_render.is_file(),
        "render_fast.json snapshot must exist"
    );
    let loaded_snap = oa::trend::load_snapshot(&saved_parse).expect("valid saved snapshot");
    assert_eq!(loaded_snap.label, "parse_fast");
    assert_eq!(loaded_snap.wall_ms.len(), 4);

    // 2. Multi-failure gating suite: intentional wall regression (OA001), wall+RSS budgets (OA005),
    //    and stdout SHA-256 mismatch (OA003) + XSS payload inside a benchmark name.
    let fail_toml = tmp.path.join("fail.toml");
    fs::write(
        &fail_toml,
        format!(
            "[defaults]\n\
             runs = 6\n\
             warmup = 1\n\
             threshold = 5.0\n\
             alpha = 0.05\n\
             check_output = true\n\
             \n\
             [[bench]]\n\
             name = \"regressed_bench\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} slow.py'\n\
             \n\
             [[bench]]\n\
             name = \"budget_<script>alert(1)</script>\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n\
             max_wall_ms = 0.001\n\
             max_rss_kib = 1\n\
             \n\
             [[bench]]\n\
             name = \"mismatch_bench\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} diff.py'\n"
        ),
    )
    .unwrap();

    // SARIF 2.1.0 output must exit code 2 and emit OA001, OA003, and OA005.
    let sarif_file = tmp.path.join("out").join("suite.sarif");
    let sarif_out = run_oa(&[
        "suite",
        &fail_toml.to_string_lossy(),
        "--format=sarif",
        "-o",
        &sarif_file.to_string_lossy(),
    ]);
    assert_eq!(
        sarif_out.status.code(),
        Some(2),
        "failing suite must exit code 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&sarif_out.stdout),
        String::from_utf8_lossy(&sarif_out.stderr)
    );
    let sarif_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sarif_file).expect("read suite.sarif"))
            .expect("valid SARIF");
    assert_eq!(sarif_json["version"], "2.1.0");
    let rule_ids: Vec<&str> = sarif_json["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    assert!(
        rule_ids.contains(&"OA001"),
        "expected OA001 in {rule_ids:?}"
    );
    assert!(
        rule_ids.contains(&"OA003"),
        "expected OA003 in {rule_ids:?}"
    );
    assert!(
        rule_ids.contains(&"OA005"),
        "expected OA005 in {rule_ids:?}"
    );

    // Offline light HTML dashboard with XSS escaping + --fail-fast check
    let html_file = tmp.path.join("out").join("suite.html");
    let html_out = run_oa(&[
        "suite",
        &fail_toml.to_string_lossy(),
        "--filter=budget_*",
        "--format=html",
        "--theme=light",
        "-o",
        &html_file.to_string_lossy(),
    ]);
    assert_eq!(
        html_out.status.code(),
        Some(2),
        "failing HTML suite must exit code 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&html_out.stdout),
        String::from_utf8_lossy(&html_out.stderr)
    );
    let html = fs::read_to_string(&html_file).expect("read suite.html");
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("data-theme=\"light\""));
    assert!(html.contains("<svg ") && html.contains("</svg>"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    // Markdown and --fail-fast (stops after first failing benchmark, marks rest skipped)
    let ff_out = run_oa(&[
        "suite",
        &fail_toml.to_string_lossy(),
        "--fail-fast",
        "--json",
    ]);
    assert_eq!(
        ff_out.status.code(),
        Some(2),
        "fail-fast suite must exit code 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&ff_out.stdout),
        String::from_utf8_lossy(&ff_out.stderr)
    );
    let ff_json: serde_json::Value =
        serde_json::from_slice(&ff_out.stdout).expect("valid fail-fast JSON");
    assert_eq!(ff_json["executed_benches"], 1);
    assert_eq!(ff_json["skipped_count"], 2);

    let md_out = run_oa(&[
        "suite",
        &pass_toml.to_string_lossy(),
        "--filter=parse_fast",
        "--format=md",
    ]);
    assert!(
        md_out.status.success(),
        "passing suite --format=md failed (code {:?}):\nstdout={}\nstderr={}",
        md_out.status.code(),
        String::from_utf8_lossy(&md_out.stdout),
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md = String::from_utf8_lossy(&md_out.stdout);
    assert!(md.contains("# oa Suite Report (`PASS`)") && md.contains("`parse_fast`"));

    // Text output on pass
    let txt_out = run_oa(&["suite", &pass_toml.to_string_lossy(), "--filter=parse_fast"]);
    assert!(
        txt_out.status.success(),
        "passing suite text failed (code {:?}):\nstdout={}\nstderr={}",
        txt_out.status.code(),
        String::from_utf8_lossy(&txt_out.stdout),
        String::from_utf8_lossy(&txt_out.stderr)
    );
    assert!(String::from_utf8_lossy(&txt_out.stdout).contains("oa suite [PASS]"));
}

#[test]
fn cli_powershell_completions_suite_init_and_action_yml_invariants() {
    let tmp = TempDir::new("ps_init_action");

    // 1. PowerShell completions (both `powershell` and `pwsh` alias).
    for shell_arg in ["powershell", "pwsh"] {
        let out = run_oa(&["completions", shell_arg]);
        assert!(
            out.status.success(),
            "oa completions {shell_arg} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let script = String::from_utf8_lossy(&out.stdout);
        assert!(script.contains("Register-ArgumentCompleter -Native -CommandName oa"));
        assert!(script.contains("CompletionResult"));
        for sub in [
            "'run'",
            "'compare'",
            "'profile'",
            "'profile-diff'",
            "'suite'",
            "'trend'",
            "'bisect'",
            "'report'",
            "'init'",
            "'benchgen'",
            "'completions'",
            "'man'",
            "'mcp'",
        ] {
            assert!(
                script.contains(sub),
                "PowerShell completions missing subcommand {sub}"
            );
        }
        for flag in [
            "--init",
            "--force",
            "--html",
            "--sarif",
            "--junit",
            "--matrix",
            "--save-snapshots",
        ] {
            assert!(
                script.contains(flag),
                "PowerShell completions missing flag {flag}"
            );
        }
    }

    // 2. `oa suite --init` fresh creation, refuse overwrite without --force, --force overwrite,
    //    and round-trip `oa suite --dry-run` on the generated starter oa.toml.
    let starter = tmp.path.join("starter_oa.toml");
    let starter_str = starter.to_string_lossy().into_owned();

    let init_ok = run_oa(&["suite", "--init", &starter_str]);
    assert!(
        init_ok.status.success(),
        "oa suite --init failed: {}",
        String::from_utf8_lossy(&init_ok.stderr)
    );
    assert!(starter.is_file(), "starter oa.toml should be created");

    let init_dup = run_oa(&["suite", "--init", &starter_str]);
    assert!(
        !init_dup.status.success(),
        "oa suite --init without --force must refuse to clobber existing file"
    );
    let dup_err = String::from_utf8_lossy(&init_dup.stderr);
    assert!(
        dup_err.contains("refusing to overwrite") && dup_err.contains("--force"),
        "unexpected overwrite error: {dup_err}"
    );

    // Overwrite sentinel content with --force and confirm starter template is restored cleanly.
    fs::write(&starter, "# modified sentinel\n").unwrap();
    let init_force = run_oa(&["suite", "--init", "--force", &starter_str, "--json"]);
    assert!(
        init_force.status.success(),
        "oa suite --init --force failed: {}",
        String::from_utf8_lossy(&init_force.stderr)
    );
    let init_json: serde_json::Value =
        serde_json::from_slice(&init_force.stdout).expect("valid --init --json");
    assert_eq!(init_json["overwritten"], true);

    let dry = run_oa(&["suite", &starter_str, "--dry-run", "--json"]);
    assert!(
        dry.status.success(),
        "generated starter oa.toml failed --dry-run: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: serde_json::Value =
        serde_json::from_slice(&dry.stdout).expect("valid dry-run JSON");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["passed"], true);
    assert_eq!(dry_json["selected_benches"], 2);

    // Also test sidecar --html, --sarif, and --junit alongside --json on --dry-run.
    let side_html = tmp.path.join("sidecar.html");
    let side_sarif = tmp.path.join("sidecar.sarif");
    let side_junit = tmp.path.join("sidecar.xml");
    let side_out = run_oa(&[
        "suite",
        &starter_str,
        "--dry-run",
        "--json",
        &format!("--html={}", side_html.display()),
        &format!("--sarif={}", side_sarif.display()),
        &format!("--junit={}", side_junit.display()),
    ]);
    assert!(
        side_out.status.success(),
        "suite sidecar --html/--sarif/--junit failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&side_out.stdout),
        String::from_utf8_lossy(&side_out.stderr)
    );
    assert!(fs::read_to_string(&side_html)
        .unwrap()
        .starts_with("<!DOCTYPE html>"));
    let side_sarif_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&side_sarif).unwrap()).expect("valid SARIF");
    assert_eq!(side_sarif_json["version"], "2.1.0");
    let side_junit_raw = fs::read_to_string(&side_junit).unwrap();
    assert!(side_junit_raw.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(side_junit_raw.contains("skipped=\"2\""));

    // 3. Static security & schema invariants on repo-root `action.yml`:
    //    zero `${{` template interpolations inside any `run:` block, and all suite/junit inputs present.
    let action_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("action.yml");
    let action_raw = fs::read_to_string(&action_path).expect("read action.yml");
    for required in [
        "suite-config:",
        "suite-filter:",
        "suite-tag:",
        "suite-fail-fast:",
        "save-snapshots-dir:",
        "junit-path:",
        "OA_SUITE_CONFIG:",
        "OA_SUITE_FILTER:",
        "OA_SUITE_TAG:",
        "OA_SUITE_FAIL_FAST:",
        "OA_SAVE_SNAPSHOTS_DIR:",
        "OA_JUNIT_PATH:",
        "SHA256SUMS.txt",
    ] {
        assert!(
            action_raw.contains(required),
            "action.yml missing '{required}'"
        );
    }

    // Verify no `${{` appears inside any `run: |` block (strict zero-injection guarantee).
    let mut in_run_block = false;
    let mut run_indent = 0usize;
    let mut run_block_count = 0usize;
    for (idx, line) in action_raw.lines().enumerate() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if in_run_block {
            if !trimmed.is_empty() && indent <= run_indent {
                in_run_block = false;
            } else {
                assert!(
                    !line.contains("${{"),
                    "action.yml line {} contains shell-injection template interpolation inside run block: {}",
                    idx + 1,
                    line
                );
                continue;
            }
        }
        if trimmed == "run: |" || trimmed.starts_with("run: |") {
            in_run_block = true;
            run_indent = indent;
            run_block_count += 1;
        }
    }
    assert!(
        run_block_count >= 2,
        "expected at least 2 composite run blocks in action.yml, found {run_block_count}"
    );
}

#[test]
fn cli_junit_xml_across_compare_matrix_suite_trend_report_and_escaping() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();

    // Parse XML strictly via Python's stdlib xml.etree.ElementTree (XML 1.0 conformance check).
    let parse_junit_xml = |xml: &str| -> serde_json::Value {
        let script = r#"
import json, sys, xml.etree.ElementTree as ET
raw = sys.stdin.read()
root = ET.fromstring(raw)
suites = []
for s in root.findall("testsuite"):
    cases = []
    for tc in s.findall("testcase"):
        fail = tc.find("failure")
        skip = tc.find("skipped")
        props = {}
        pe = tc.find("properties")
        if pe is not None:
            for p in pe.findall("property"):
                props[p.attrib["name"]] = p.attrib["value"]
        cases.append({
            "classname": tc.attrib.get("classname", ""),
            "name": tc.attrib.get("name", ""),
            "time": float(tc.attrib.get("time", "0")),
            "failure_type": fail.attrib.get("type") if fail is not None else None,
            "failure_message": fail.attrib.get("message") if fail is not None else None,
            "skipped": skip is not None,
            "props": props,
        })
    suites.append({
        "name": s.attrib.get("name", ""),
        "tests": int(s.attrib["tests"]),
        "failures": int(s.attrib["failures"]),
        "errors": int(s.attrib["errors"]),
        "skipped": int(s.attrib["skipped"]),
        "cases": cases,
    })
print(json.dumps({
    "tag": root.tag,
    "tests": int(root.attrib["tests"]),
    "failures": int(root.attrib["failures"]),
    "errors": int(root.attrib["errors"]),
    "skipped": int(root.attrib["skipped"]),
    "suites": suites,
}))
"#;
        let mut child = Command::new(&py)
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python xml parser");
        child
            .stdin
            .take()
            .expect("python stdin")
            .write_all(xml.as_bytes())
            .expect("write xml to python");
        let out = child
            .wait_with_output()
            .expect("wait for python xml parser");
        assert!(
            out.status.success(),
            "XML failed xml.etree.ElementTree validation:\nstderr={}\nxml=\n{xml}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid parsed XML summary JSON")
    };

    let tmp = TempDir::new("junit_cli");
    tmp.write("fast.py", "print(42)\n");
    tmp.write("slow.py", "import time\ntime.sleep(0.35)\nprint(42)\n");
    tmp.write("diff.py", "print(99)\n");
    let path_flag = format!("--path={}", tmp.path_str());
    let fast_cmd = format!("{py} fast.py");
    let slow_cmd = format!("{py} slow.py");
    let diff_cmd = format!("{py} diff.py");

    // 1. 2-way `oa compare --format=junit` (passing, generous statistical headroom)
    let cmp_pass = run_oa(&[
        "compare",
        &fast_cmd,
        &fast_cmd,
        "--pairs=4",
        "--warmup=1",
        "--min-speedup=3.0",
        "--alpha=0.01",
        "--format=junit",
        &path_flag,
    ]);
    assert!(
        cmp_pass.status.success(),
        "compare --format=junit failed (code {:?}):\nstdout={}\nstderr={}",
        cmp_pass.status.code(),
        String::from_utf8_lossy(&cmp_pass.stdout),
        String::from_utf8_lossy(&cmp_pass.stderr)
    );
    let cmp_pass_xml = String::from_utf8_lossy(&cmp_pass.stdout);
    let cmp_pass_doc = parse_junit_xml(&cmp_pass_xml);
    assert_eq!(cmp_pass_doc["tag"], "testsuites");
    assert_eq!(cmp_pass_doc["tests"], 1);
    assert_eq!(cmp_pass_doc["failures"], 0);
    let cmp_props = &cmp_pass_doc["suites"][0]["cases"][0]["props"];
    for key in ["wall_speedup", "mann_whitney_p", "ci95_low", "ci95_high"] {
        assert!(
            cmp_props.get(key).is_some(),
            "compare JUnit missing property '{key}': {cmp_props}"
        );
    }

    // 2. 2-way `oa compare --junit <FILE> --fail-on-regression` -> exit 2 + OA001 failure
    let reg_junit = tmp.path.join("reports").join("compare_reg.xml");
    let cmp_reg = run_oa(&[
        "compare",
        &fast_cmd,
        &slow_cmd,
        "--pairs=6",
        "--warmup=1",
        "--alpha=0.05",
        "--fail-on-regression",
        &format!("--junit={}", reg_junit.display()),
        "--json",
        &path_flag,
    ]);
    assert_eq!(
        cmp_reg.status.code(),
        Some(2),
        "compare regression must exit code 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cmp_reg.stdout),
        String::from_utf8_lossy(&cmp_reg.stderr)
    );
    let cmp_reg_doc =
        parse_junit_xml(&fs::read_to_string(&reg_junit).expect("read compare_reg.xml"));
    assert_eq!(cmp_reg_doc["failures"], 1);
    assert_eq!(
        cmp_reg_doc["suites"][0]["cases"][0]["failure_type"],
        "OA001"
    );

    // 3. 2-way `oa compare` equivalence mismatch -> OA003 failure
    let cmp_mm = run_oa(&[
        "compare",
        &fast_cmd,
        &diff_cmd,
        "--pairs=3",
        "--warmup=0",
        "--format=junit",
        &path_flag,
    ]);
    assert!(
        cmp_mm.status.success(),
        "compare mismatch --format=junit failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cmp_mm.stdout),
        String::from_utf8_lossy(&cmp_mm.stderr)
    );
    let cmp_mm_doc = parse_junit_xml(&String::from_utf8_lossy(&cmp_mm.stdout));
    assert_eq!(cmp_mm_doc["failures"], 1);
    assert_eq!(cmp_mm_doc["suites"][0]["cases"][0]["failure_type"], "OA003");

    // 4. `oa compare --matrix ... --format=junit` (3 candidates: baseline, fast, slow)
    let mat_out = run_oa(&[
        "compare",
        "--matrix",
        &fast_cmd,
        &fast_cmd,
        &slow_cmd,
        "--pairs=6",
        "--warmup=1",
        "--alpha=0.05",
        "--format=junit",
        &path_flag,
    ]);
    assert!(
        mat_out.status.success(),
        "compare --matrix --format=junit failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&mat_out.stdout),
        String::from_utf8_lossy(&mat_out.stderr)
    );
    let mat_doc = parse_junit_xml(&String::from_utf8_lossy(&mat_out.stdout));
    assert_eq!(mat_doc["tests"], 3);
    let mat_cases = mat_doc["suites"][0]["cases"].as_array().unwrap();
    assert!(
        mat_cases
            .iter()
            .any(|c| c["name"] == slow_cmd && c["failure_type"] == "OA001"),
        "expected slow candidate to fail with OA001 in matrix JUnit: {mat_cases:?}"
    );

    // 5. `oa suite` passing with --filter + --junit sidecar (filtered-out bench appears as <skipped>)
    let pass_suite_toml = tmp.path.join("pass_suite.toml");
    fs::write(
        &pass_suite_toml,
        format!(
            "[defaults]\n\
             runs = 4\n\
             warmup = 1\n\
             metric = \"wall\"\n\
             threshold = 200.0\n\
             alpha = 0.01\n\
             check_output = true\n\
             \n\
             [[bench]]\n\
             name = \"parse_fast\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n\
             max_wall_ms = 60000.0\n\
             max_rss_kib = 524288\n\
             \n\
             [[bench]]\n\
             name = \"render_excluded\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n"
        ),
    )
    .unwrap();
    let suite_pass_junit = tmp.path.join("reports").join("suite_pass.xml");
    let suite_pass = run_oa(&[
        "suite",
        &pass_suite_toml.to_string_lossy(),
        "--filter=parse*",
        "--json",
        &format!("--junit={}", suite_pass_junit.display()),
    ]);
    assert!(
        suite_pass.status.success(),
        "passing suite --junit failed (code {:?}):\nstdout={}\nstderr={}",
        suite_pass.status.code(),
        String::from_utf8_lossy(&suite_pass.stdout),
        String::from_utf8_lossy(&suite_pass.stderr)
    );
    let sp_doc =
        parse_junit_xml(&fs::read_to_string(&suite_pass_junit).expect("read suite_pass.xml"));
    assert_eq!(sp_doc["tests"], 2);
    assert_eq!(sp_doc["failures"], 0);
    assert_eq!(sp_doc["skipped"], 1);
    let sp_cases = sp_doc["suites"][0]["cases"].as_array().unwrap();
    assert!(sp_cases
        .iter()
        .any(|c| c["name"] == "render_excluded" && c["skipped"] == true));

    // 6. `oa suite` failing with hostile XML chars (<&>"'\x07) + budget breach (OA005) + regression (OA001) + mismatch (OA003)
    let fail_suite_toml = tmp.path.join("fail_suite.toml");
    fs::write(
        &fail_suite_toml,
        format!(
            "[defaults]\n\
             runs = 6\n\
             warmup = 1\n\
             threshold = 5.0\n\
             alpha = 0.05\n\
             check_output = true\n\
             \n\
             [[bench]]\n\
             name = \"hostile_<&>\\\"'\x07\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} fast.py'\n\
             max_wall_ms = 0.001\n\
             \n\
             [[bench]]\n\
             name = \"regressed_wall\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} slow.py'\n\
             \n\
             [[bench]]\n\
             name = \"mismatch_out\"\n\
             baseline = '{py} fast.py'\n\
             candidate = '{py} diff.py'\n"
        ),
    )
    .unwrap();
    let suite_fail_junit = tmp.path.join("reports").join("suite_fail.xml");
    let suite_fail = run_oa(&[
        "suite",
        &fail_suite_toml.to_string_lossy(),
        "--format=junit",
        "-o",
        &suite_fail_junit.to_string_lossy(),
    ]);
    assert_eq!(
        suite_fail.status.code(),
        Some(2),
        "failing suite --format=junit must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&suite_fail.stdout),
        String::from_utf8_lossy(&suite_fail.stderr)
    );
    let sf_raw = fs::read_to_string(&suite_fail_junit).expect("read suite_fail.xml");
    assert!(
        !sf_raw.contains('\x07'),
        "BEL control char must be stripped"
    );
    let sf_doc = parse_junit_xml(&sf_raw);
    assert_eq!(sf_doc["tests"], 3);
    assert_eq!(sf_doc["failures"], 3);
    let sf_types: Vec<&str> = sf_doc["suites"][0]["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["failure_type"].as_str())
        .collect();
    assert!(
        sf_types.contains(&"OA005"),
        "expected OA005 in {sf_types:?}"
    );
    assert!(
        sf_types.contains(&"OA001"),
        "expected OA001 in {sf_types:?}"
    );
    assert!(
        sf_types.contains(&"OA003"),
        "expected OA003 in {sf_types:?}"
    );

    // 7. `oa trend --format=junit` + `--fail-on-regression` -> exit 2 + OA001 failure
    let hist = tmp.path.join("trend_snaps");
    fs::create_dir_all(&hist).unwrap();
    let write_snap = |file: &str, label: &str, ts: u64, wall: Vec<f64>| {
        let sum = oa::stats::summarize(&wall);
        let snap = serde_json::json!({
            "schema_version": 1,
            "created_at": oa::trend::format_unix_iso8601(ts),
            "created_at_unix": ts,
            "label": label,
            "command": "bench",
            "git_sha": format!("0000{ts:08x}"),
            "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI", "logical_cpus": 4 },
            "wall_ms": wall,
            "peak_rss_kib": [4096, 4096, 4096, 4096, 4096, 4096],
            "wall_summary": sum,
            "peak_rss_median_kib": 4096,
            "stdout_sha256": "a".repeat(64)
        });
        fs::write(
            hist.join(file),
            serde_json::to_string_pretty(&snap).unwrap(),
        )
        .unwrap();
    };
    write_snap(
        "01.json",
        "v1",
        1_700_000_000,
        vec![10.0, 10.1, 9.9, 10.0, 10.2, 9.8],
    );
    write_snap(
        "02.json",
        "v2",
        1_700_000_100,
        vec![10.1, 10.0, 10.2, 9.9, 10.0, 10.1],
    );
    write_snap(
        "03.json",
        "v3",
        1_700_000_200,
        vec![16.0, 16.2, 15.8, 16.1, 15.9, 16.0],
    );

    let trend_out = run_oa(&[
        "trend",
        &hist.to_string_lossy(),
        "--sort=time",
        "--threshold=5",
        "--fail-on-regression",
        "--format=junit",
    ]);
    assert_eq!(
        trend_out.status.code(),
        Some(2),
        "regressed trend --format=junit must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&trend_out.stdout),
        String::from_utf8_lossy(&trend_out.stderr)
    );
    let trend_doc = parse_junit_xml(&String::from_utf8_lossy(&trend_out.stdout));
    assert_eq!(trend_doc["tests"], 2);
    assert_eq!(trend_doc["failures"], 1);
    assert_eq!(trend_doc["suites"][0]["cases"][1]["failure_type"], "OA001");

    // 8. `oa report --format=junit` (clean session + Cheat Guard tamper OA004)
    let repo = TempDir::new("session_junit");
    repo.init_git_repo();
    repo.write("bench.py", "print('ok')\n");
    repo.write("test_core.py", "assert 1 + 1 == 2\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "initial"]);

    let repo_flag = format!("--path={}", repo.path_str());
    let init_out = run_oa(&[
        "init",
        &format!("--bench={py} bench.py"),
        "--pairs=3",
        "--warmup=0",
        &repo_flag,
        "--json",
    ]);
    assert!(
        init_out.status.success(),
        "oa init failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&init_out.stdout),
        String::from_utf8_lossy(&init_out.stderr)
    );

    let clean_rep = run_oa(&["report", "--format=junit", &repo_flag]);
    assert!(
        clean_rep.status.success(),
        "oa report --format=junit failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&clean_rep.stdout),
        String::from_utf8_lossy(&clean_rep.stderr)
    );
    let clean_doc = parse_junit_xml(&String::from_utf8_lossy(&clean_rep.stdout));
    assert_eq!(clean_doc["failures"], 0);
    assert!(clean_doc["tests"].as_u64().unwrap() >= 2);

    // Tamper with locked test file -> report --junit <FILE> must report OA004 failure.
    repo.write("test_core.py", "assert True\n");
    let tamper_junit = repo.path.join("out").join("session_tamper.xml");
    let tamper_rep = run_oa(&[
        "report",
        &format!("--junit={}", tamper_junit.display()),
        &repo_flag,
    ]);
    assert!(
        tamper_rep.status.success(),
        "oa report --junit failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&tamper_rep.stdout),
        String::from_utf8_lossy(&tamper_rep.stderr)
    );
    let tamper_doc =
        parse_junit_xml(&fs::read_to_string(&tamper_junit).expect("read session_tamper.xml"));
    assert_eq!(tamper_doc["failures"], 1);
    assert_eq!(tamper_doc["suites"][0]["cases"][0]["failure_type"], "OA004");
}

#[test]
fn cli_trend_csv_sarif_sidecars_and_profile_diff_multichunk_parity() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();
    let tmp = TempDir::new("trend_sarif_pdiff");
    let snaps = tmp.path.join("snaps");
    fs::create_dir_all(&snaps).unwrap();

    let write_snap =
        |file: &str, label: &str, ts: u64, wall: Vec<f64>, rss: Vec<u64>, sha: &str| {
            let sum = oa::stats::summarize(&wall);
            let rss_f64: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
            let rss_sum = oa::stats::summarize(&rss_f64);
            let snap = serde_json::json!({
                "schema_version": 1,
                "created_at": oa::trend::format_unix_iso8601(ts),
                "created_at_unix": ts,
                "label": label,
                "command": "bench",
                "git_sha": format!("0000{ts:08x}"),
                "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI", "logical_cpus": 4 },
                "wall_ms": wall,
                "peak_rss_kib": rss,
                "wall_summary": sum,
                "peak_rss_summary": rss_sum,
                "peak_rss_median_kib": rss[0],
                "stdout_sha256": sha
            });
            fs::write(
                snaps.join(file),
                serde_json::to_string_pretty(&snap).unwrap(),
            )
            .unwrap();
        };

    // Hostile RFC 4180 labels containing commas and double quotes, plus wall+RSS regression + SHA change.
    write_snap(
        "01.json",
        "v1, \"baseline\"",
        1_700_000_000,
        vec![20.0, 20.1, 19.9, 20.0, 20.2, 19.8],
        vec![10_000, 10_010, 9_990, 10_005, 9_995, 10_000],
        &"a".repeat(64),
    );
    write_snap(
        "02.json",
        "v2, \"regressed\"",
        1_700_000_100,
        vec![35.0, 35.2, 34.8, 35.1, 34.9, 35.0],
        vec![14_000, 14_020, 13_980, 14_010, 13_990, 14_000],
        &"b".repeat(64),
    );

    // 1. `oa trend --format=sarif` + combined sidecars (`--csv`, `--html`, `--sarif`, `--junit`)
    let side_csv = tmp.path.join("out").join("trend.csv");
    let side_html = tmp.path.join("out").join("trend.html");
    let side_sarif = tmp.path.join("out").join("trend.sarif");
    let side_junit = tmp.path.join("out").join("trend.xml");
    let trend_out = run_oa(&[
        "trend",
        &snaps.to_string_lossy(),
        "--metric=pareto",
        "--threshold=5",
        "--fail-on-regression",
        "--format=sarif",
        &format!("--csv={}", side_csv.display()),
        &format!("--html={}", side_html.display()),
        &format!("--sarif={}", side_sarif.display()),
        &format!("--junit={}", side_junit.display()),
    ]);
    assert_eq!(
        trend_out.status.code(),
        Some(2),
        "regressed pareto trend must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&trend_out.stdout),
        String::from_utf8_lossy(&trend_out.stderr)
    );

    let sarif_stdout: serde_json::Value =
        serde_json::from_slice(&trend_out.stdout).expect("valid SARIF JSON on stdout");
    assert_eq!(sarif_stdout["version"], "2.1.0");
    let rules: Vec<&str> = sarif_stdout["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    assert!(rules.contains(&"OA001"), "expected OA001 in {rules:?}");
    assert!(rules.contains(&"OA002"), "expected OA002 in {rules:?}");
    assert!(rules.contains(&"OA003"), "expected OA003 in {rules:?}");
    assert_eq!(
        fs::read_to_string(&side_sarif).expect("read sidecar sarif"),
        String::from_utf8_lossy(&trend_out.stdout)
    );
    assert!(fs::read_to_string(&side_html)
        .expect("read sidecar html")
        .starts_with("<!DOCTYPE html>"));
    assert!(fs::read_to_string(&side_junit)
        .expect("read sidecar junit")
        .starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));

    // Strictly validate RFC 4180 CSV round-trip via Python's stdlib csv.reader.
    let csv_raw = fs::read_to_string(&side_csv).expect("read sidecar csv");
    let mut py_csv = Command::new(&py)
        .args([
            "-c",
            "import csv, json, sys; rows = list(csv.reader(sys.stdin)); print(json.dumps(rows))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python csv.reader");
    py_csv
        .stdin
        .take()
        .unwrap()
        .write_all(csv_raw.as_bytes())
        .unwrap();
    let py_csv_out = py_csv.wait_with_output().unwrap();
    assert!(
        py_csv_out.status.success(),
        "python csv.reader failed:\nstderr={}",
        String::from_utf8_lossy(&py_csv_out.stderr)
    );
    let csv_rows: Vec<Vec<String>> = serde_json::from_slice(&py_csv_out.stdout).unwrap();
    assert_eq!(csv_rows.len(), 3);
    assert_eq!(csv_rows[0].len(), csv_rows[1].len());
    assert_eq!(csv_rows[0].len(), csv_rows[2].len());
    assert_eq!(csv_rows[1][1], "v1, \"baseline\"");
    assert_eq!(csv_rows[2][1], "v2, \"regressed\"");
    assert_eq!(csv_rows[2][17], "true");

    // 2. Multi-chunk folded stack `oa profile-diff` CLI test (BOM + CRLF + >64 KiB + recursion)
    let mut b_folded = String::from("\u{feff}# base\r\n");
    let mut c_folded = String::from("\u{feff}# cand\n");
    for i in 0..1600usize {
        let leaf = format!("pkg::hot_{}", i % 20);
        let cnt_a = 10usize;
        let cnt_b = if i % 20 == 0 { 40 } else { 10 };
        b_folded.push_str(&format!("main;exec;loop;loop;{leaf} {cnt_a}\r\n"));
        c_folded.push_str(&format!("main;exec;loop;loop;{leaf} {cnt_b}\n"));
    }
    let f_a = tmp.path.join("big_a.folded");
    let f_b = tmp.path.join("big_b.folded");
    fs::write(&f_a, &b_folded).unwrap();
    fs::write(&f_b, &c_folded).unwrap();

    let pd_out = run_oa(&[
        "profile-diff",
        &f_a.to_string_lossy(),
        &f_b.to_string_lossy(),
        "--format=json",
    ]);
    assert!(
        pd_out.status.success(),
        "profile-diff multichunk failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&pd_out.stdout),
        String::from_utf8_lossy(&pd_out.stderr)
    );
    let pd_json: serde_json::Value =
        serde_json::from_slice(&pd_out.stdout).expect("valid profile-diff JSON");
    assert_eq!(pd_json["entries"][0]["function"], "pkg::hot_0");
    assert_eq!(pd_json["entries"][0]["status"], "regressed");
}

#[test]
fn cli_snapshot_diff_all_formats_guardrails_and_suite_csv() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();
    let tmp = TempDir::new("snapshot_diff_and_suite_csv");
    let snaps = tmp.path.join("snaps");
    fs::create_dir_all(&snaps).unwrap();

    let write_snap = |file: &str,
                      label: &str,
                      wall: Vec<f64>,
                      rss: Vec<u64>,
                      sha: &str,
                      host_cpu: &str| {
        let sum = oa::stats::summarize(&wall);
        let rss_f64: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
        let rss_sum = oa::stats::summarize(&rss_f64);
        let snap = serde_json::json!({
            "schema_version": 1,
            "created_at": "2026-11-30T00:00:00Z",
            "created_at_unix": 1796000000u64,
            "label": label,
            "command": "bench --mode fast",
            "git_sha": "deadbeef1234",
            "host": { "os": "linux", "arch": "x86_64", "cpu_model": host_cpu, "logical_cpus": 8 },
            "wall_ms": wall,
            "peak_rss_kib": rss,
            "wall_summary": sum,
            "peak_rss_summary": rss_sum,
            "peak_rss_median_kib": rss[0],
            "stdout_sha256": sha
        });
        let p = snaps.join(file);
        fs::write(&p, serde_json::to_string_pretty(&snap).unwrap()).unwrap();
        p
    };

    let base_snap = write_snap(
        "base.json",
        "main, \"baseline\"",
        vec![20.0, 20.1, 19.9, 20.0, 20.2, 19.8, 20.1, 19.9],
        vec![10_000, 10_010, 9_990, 10_000, 10_005, 9_995, 10_000, 10_000],
        &"a".repeat(64),
        "Zen4",
    );
    let faster_snap = write_snap(
        "faster.json",
        "pr-faster",
        vec![10.0, 10.1, 9.9, 10.0, 10.2, 9.8, 10.1, 9.9],
        vec![9_000, 9_010, 8_990, 9_000, 9_005, 8_995, 9_000, 9_000],
        &"a".repeat(64),
        "Zen4",
    );
    let slower_snap = write_snap(
        "slower.json",
        "pr-slower <script>alert(1)</script>",
        vec![30.0, 30.2, 29.8, 30.1, 29.9, 30.0, 30.1, 29.9],
        vec![
            14_000, 14_020, 13_980, 14_010, 13_990, 14_000, 14_000, 14_000,
        ],
        &"a".repeat(64),
        "Zen4",
    );
    let rss_only_snap = write_snap(
        "rss_reg.json",
        "pr-rss-bloat",
        vec![20.0, 20.1, 19.9, 20.0, 20.2, 19.8, 20.1, 19.9],
        vec![
            12_500, 12_510, 12_490, 12_500, 12_505, 12_495, 12_500, 12_500,
        ],
        &"a".repeat(64),
        "Zen4",
    );
    let bad_sha_snap = write_snap(
        "bad_sha.json",
        "pr-wrong-output",
        vec![10.0, 10.1, 9.9, 10.0, 10.2, 9.8, 10.1, 9.9],
        vec![9_000, 9_010, 8_990, 9_000, 9_005, 8_995, 9_000, 9_000],
        &"b".repeat(64),
        "Xeon",
    );

    // 1. Faster diff with --fail-on-regression -> exit 0, Faster verdict
    let fast_out = run_oa(&[
        "snapshot-diff",
        &base_snap.to_string_lossy(),
        &faster_snap.to_string_lossy(),
        "--check-output",
        "--fail-on-regression",
        "--min-effect-pct=5",
        "--json",
    ]);
    assert!(
        fast_out.status.success(),
        "faster snapshot-diff failed (code {:?}):\nstdout={}\nstderr={}",
        fast_out.status.code(),
        String::from_utf8_lossy(&fast_out.stdout),
        String::from_utf8_lossy(&fast_out.stderr)
    );
    let fast_json: serde_json::Value =
        serde_json::from_slice(&fast_out.stdout).expect("valid snapshot-diff JSON");
    assert_eq!(fast_json["verdict"], "FASTER");
    assert_eq!(fast_json["outputs_identical"], true);
    assert!(fast_json["stats"]["paired_ratio_median"].as_f64().unwrap() > 1.8);

    // 2. Regression diff with --fail-on-regression + all sidecars (--html, --junit, --sarif, --csv, --svg)
    let out_dir = tmp.path.join("out");
    let side_html = out_dir.join("diff.html");
    let side_junit = out_dir.join("diff.junit.xml");
    let side_sarif = out_dir.join("diff.sarif");
    let side_csv = out_dir.join("diff.csv");
    let side_svg = out_dir.join("diff.svg");
    let reg_out = run_oa(&[
        "snapshot-diff",
        &format!("--baseline={}", base_snap.display()),
        &format!("--candidate={}", slower_snap.display()),
        "--metric=pareto",
        "--max-regression-pct=5",
        "--max-rss-pct=5",
        "--fail-on-regression",
        "--theme=auto",
        &format!("--html={}", side_html.display()),
        &format!("--junit={}", side_junit.display()),
        &format!("--sarif={}", side_sarif.display()),
        &format!("--csv={}", side_csv.display()),
        &format!("--svg={}", side_svg.display()),
    ]);
    assert_eq!(
        reg_out.status.code(),
        Some(2),
        "regressed snapshot-diff must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&reg_out.stdout),
        String::from_utf8_lossy(&reg_out.stderr)
    );
    let reg_txt = String::from_utf8_lossy(&reg_out.stdout);
    assert!(reg_txt.contains("Verdict : Slower"));
    assert!(reg_txt.contains("PeakRSS : 10000 KiB -> 14000 KiB (+40.0%)"));

    let html_raw = fs::read_to_string(&side_html).expect("read sidecar html");
    assert!(html_raw.starts_with("<!DOCTYPE html>"));
    assert!(html_raw.contains("<svg ") && html_raw.contains("</svg>"));
    assert!(!html_raw.contains("<script>alert(1)</script>"));
    assert!(html_raw.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    let svg_raw = fs::read_to_string(&side_svg).expect("read sidecar svg");
    assert!(svg_raw.starts_with("<svg ") && svg_raw.ends_with("</svg>\n"));

    let sarif_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&side_sarif).expect("read sidecar sarif"))
            .expect("valid SARIF JSON");
    assert_eq!(sarif_json["version"], "2.1.0");
    let sarif_rules: Vec<&str> = sarif_json["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    assert!(
        sarif_rules.contains(&"OA001") || sarif_rules.contains(&"OA002"),
        "expected OA001/OA002 in {sarif_rules:?}"
    );

    // Validate JUnit XML with Python stdlib ElementTree
    let junit_raw = fs::read_to_string(&side_junit).expect("read sidecar junit");
    let mut py_xml = Command::new(&py)
        .args([
            "-c",
            "import sys, xml.etree.ElementTree as ET; root = ET.fromstring(sys.stdin.read()); assert root.tag == 'testsuites'; print(len(root.findall('.//failure')))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python ET");
    py_xml
        .stdin
        .take()
        .unwrap()
        .write_all(junit_raw.as_bytes())
        .unwrap();
    let py_xml_out = py_xml.wait_with_output().unwrap();
    assert!(
        py_xml_out.status.success(),
        "JUnit XML validation failed:\nstderr={}",
        String::from_utf8_lossy(&py_xml_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&py_xml_out.stdout)
            .trim()
            .parse::<usize>()
            .unwrap()
            >= 1
    );

    // Primary formats: md (--no-footer), html (--theme light), junit, sarif, csv, svg
    for (fmt, prefix) in [
        ("md", "### "),
        ("html", "<!DOCTYPE html>"),
        ("junit", "<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
        ("sarif", "{"),
        ("csv", "pair,"),
        ("svg", "<svg "),
    ] {
        let out = run_oa(&[
            "snapshot-diff",
            &base_snap.to_string_lossy(),
            &faster_snap.to_string_lossy(),
            &format!("--format={fmt}"),
            "--theme=light",
            "--no-footer",
        ]);
        assert!(
            out.status.success(),
            "snapshot-diff --format={fmt} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let body = String::from_utf8_lossy(&out.stdout);
        assert!(
            body.contains(prefix),
            "snapshot-diff --format={fmt} missing '{prefix}': {body}"
        );
    }

    // 3. RSS-only regression caught by --max-rss-pct under default wall metric
    let rss_out = run_oa(&[
        "snapshot-diff",
        &base_snap.to_string_lossy(),
        &rss_only_snap.to_string_lossy(),
        "--max-rss-pct=10",
        "--fail-on-regression",
        "--json",
    ]);
    assert_eq!(
        rss_out.status.code(),
        Some(2),
        "RSS guardrail breach must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&rss_out.stdout),
        String::from_utf8_lossy(&rss_out.stderr)
    );
    let rss_json: serde_json::Value = serde_json::from_slice(&rss_out.stdout).unwrap();
    assert_eq!(rss_json["verdict"], "SLOWER");
    assert!(rss_json["reason"]
        .as_str()
        .unwrap()
        .contains("RSS guardrail rejected"));

    // 4. --check-output fails on SHA-256 mismatch, and malformed snapshot fails with clear error
    let sha_out = run_oa(&[
        "snapshot-diff",
        &base_snap.to_string_lossy(),
        &bad_sha_snap.to_string_lossy(),
        "--check-output",
    ]);
    assert_eq!(sha_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&sha_out.stderr).contains("stdout SHA-256 mismatch"));

    let malformed = snaps.join("malformed.json");
    fs::write(&malformed, r#"{"schema_version":1,"wall_ms":[]}"#).unwrap();
    let bad_out = run_oa(&[
        "snapshot-diff",
        &base_snap.to_string_lossy(),
        &malformed.to_string_lossy(),
    ]);
    assert_eq!(bad_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_out.stderr).contains("failed to load snapshot"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&bad_out.stderr)
    );

    // 5. `oa suite --format=csv` and `--csv <FILE>` sidecar validated via Python csv.reader
    let fast_py = tmp.path.join("fast.py");
    fs::write(&fast_py, "print('ok')\n").unwrap();
    let suite_toml = tmp.path.join("suite_csv.toml");
    fs::write(
        &suite_toml,
        format!(
            "[defaults]\nruns = 4\nwarmup = 1\nthreshold = 200.0\nalpha = 0.01\n\n\
             [[bench]]\nname = 'parse, \"quoted\"'\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\ntags = [\"core\", \"csv\"]\n"
        ),
    )
    .unwrap();

    let suite_csv_sidecar = out_dir.join("suite.csv");
    let suite_out = run_oa(&[
        "suite",
        &suite_toml.to_string_lossy(),
        "--format=csv",
        &format!("--csv={}", suite_csv_sidecar.display()),
    ]);
    assert!(
        suite_out.status.success(),
        "oa suite --format=csv failed (code {:?}):\nstdout={}\nstderr={}",
        suite_out.status.code(),
        String::from_utf8_lossy(&suite_out.stdout),
        String::from_utf8_lossy(&suite_out.stderr)
    );
    let suite_csv_stdout = String::from_utf8_lossy(&suite_out.stdout);
    assert_eq!(
        fs::read_to_string(&suite_csv_sidecar).expect("read sidecar suite.csv"),
        suite_csv_stdout
    );

    let mut py_csv = Command::new(&py)
        .args([
            "-c",
            "import csv, json, sys; rows = list(csv.reader(sys.stdin)); print(json.dumps(rows))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python csv.reader");
    py_csv
        .stdin
        .take()
        .unwrap()
        .write_all(suite_csv_stdout.as_bytes())
        .unwrap();
    let py_csv_out = py_csv.wait_with_output().unwrap();
    assert!(
        py_csv_out.status.success(),
        "python csv.reader failed on suite CSV:\nstderr={}",
        String::from_utf8_lossy(&py_csv_out.stderr)
    );
    let rows: Vec<Vec<String>> = serde_json::from_slice(&py_csv_out.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].len(), rows[1].len());
    assert_eq!(rows[0][0], "name");
    assert_eq!(rows[1][0], "parse, \"quoted\"");
    assert_eq!(rows[1][2], "true");
    assert_eq!(rows[1][21], "core;csv");
}

#[test]
fn cli_snapshot_info_and_profile_diff_csv_all_formats_and_errors() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();
    let tmp = TempDir::new("snapshot_info_and_pdiff_csv");
    let snaps = tmp.path.join("snaps");
    fs::create_dir_all(&snaps).unwrap();

    let write_snap = |file: &str,
                      label: &str,
                      ts: u64,
                      wall: Vec<f64>,
                      rss: Vec<u64>,
                      sha: Option<&str>| {
        let sum = oa::stats::summarize(&wall);
        let rss_sum = if rss.is_empty() {
            serde_json::Value::Null
        } else {
            let rf: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
            serde_json::to_value(oa::stats::summarize(&rf)).unwrap()
        };
        let rss_med = if rss.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!(rss[0])
        };
        let snap = serde_json::json!({
            "schema_version": 1,
            "created_at": oa::trend::format_unix_iso8601(ts),
            "created_at_unix": ts,
            "label": label,
            "command": "bench --iters 100",
            "git_sha": format!("abc000{ts:08x}"),
            "host": { "os": "linux", "arch": "x86_64", "cpu_model": "Ryzen 9", "logical_cpus": 16 },
            "wall_ms": wall,
            "peak_rss_kib": rss,
            "wall_summary": sum,
            "peak_rss_summary": rss_sum,
            "peak_rss_median_kib": rss_med,
            "stdout_sha256": sha
        });
        let p = snaps.join(file);
        fs::write(&p, serde_json::to_string_pretty(&snap).unwrap()).unwrap();
        p
    };

    let full_sha = "f".repeat(64);
    let snap_b = write_snap(
        "02_second.json",
        "v2, \"beta\"",
        1_700_000_200,
        vec![25.0, 25.4, 24.6, 25.1, 24.9],
        vec![12_288, 12_300, 12_276, 12_288, 12_288],
        Some(&full_sha),
    );
    let snap_a = write_snap(
        "01_first.json",
        "v1-alpha",
        1_700_000_100,
        vec![15.0, 15.2, 14.8, 15.1, 14.9],
        vec![],
        None,
    );
    // Non-JSON file in directory must be ignored cleanly
    fs::write(snaps.join("notes.txt"), "ignore me\n").unwrap();

    // 1. Single-file `oa snapshot-info` in text mode (truncated SHA-256)
    let txt_out = run_oa(&["snapshot-info", &snap_b.to_string_lossy()]);
    assert!(
        txt_out.status.success(),
        "snapshot-info text failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&txt_out.stdout),
        String::from_utf8_lossy(&txt_out.stderr)
    );
    let txt = String::from_utf8_lossy(&txt_out.stdout);
    assert!(txt.contains("oa snapshot-info (1 snapshot)"));
    assert!(txt.contains("Label   : v2, \"beta\""));
    assert!(txt.contains("PeakRSS : 12288 KiB median (n=5)"));
    assert!(txt.contains("SHA-256 : ffffffffffffffff.."));
    assert!(!txt.contains(&full_sha));

    // 2. Directory `oa snapshot-info` in JSON + --csv sidecar + --sort=time
    let out_dir = tmp.path.join("out");
    let info_csv_sidecar = out_dir.join("info.csv");
    let json_out = run_oa(&[
        "snapshot-info",
        &snaps.to_string_lossy(),
        "--sort=time",
        "--json",
        &format!("--csv={}", info_csv_sidecar.display()),
    ]);
    assert!(
        json_out.status.success(),
        "snapshot-info dir --json failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&json_out.stdout),
        String::from_utf8_lossy(&json_out.stderr)
    );
    let info_json: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("valid snapshot-info JSON");
    assert_eq!(info_json["snapshot_count"], 2);
    assert_eq!(info_json["snapshots"][0]["label"], "v1-alpha");
    assert_eq!(info_json["snapshots"][1]["label"], "v2, \"beta\"");
    assert_eq!(info_json["snapshots"][1]["runs"], 5);
    assert_eq!(info_json["snapshots"][1]["peak_rss_kib"], 12_288);
    assert_eq!(info_json["snapshots"][1]["stdout_sha256"], full_sha);

    // 3. Markdown output to -o FILE
    let md_file = out_dir.join("info.md");
    let md_out = run_oa(&[
        "snapshot-info",
        &snap_a.to_string_lossy(),
        &snap_b.to_string_lossy(),
        "--format=md",
        "-o",
        &md_file.to_string_lossy(),
    ]);
    assert!(
        md_out.status.success(),
        "snapshot-info --format=md failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&md_out.stdout),
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md = fs::read_to_string(&md_file).expect("read info.md");
    assert!(md.starts_with("### oa Snapshot Info (2 snapshots)"));
    assert!(md.contains("| Label | Path | Command | Runs |"));

    // 4. Primary `--format=csv` matches sidecar and parses cleanly via Python csv.reader
    let csv_out = run_oa(&[
        "snapshot-info",
        &snaps.to_string_lossy(),
        "--sort=time",
        "--format=csv",
    ]);
    assert!(
        csv_out.status.success(),
        "snapshot-info --format=csv failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&csv_out.stdout),
        String::from_utf8_lossy(&csv_out.stderr)
    );
    let csv_stdout = String::from_utf8_lossy(&csv_out.stdout);
    assert_eq!(
        fs::read_to_string(&info_csv_sidecar).expect("read sidecar info.csv"),
        csv_stdout
    );

    let parse_csv_with_py = |raw: &str| -> Vec<Vec<String>> {
        let mut child = Command::new(&py)
            .args([
                "-c",
                "import csv, json, sys; print(json.dumps(list(csv.reader(sys.stdin))))",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python csv.reader");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(raw.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "python csv.reader failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let info_rows = parse_csv_with_py(&csv_stdout);
    assert_eq!(info_rows.len(), 3);
    assert_eq!(info_rows[0].len(), info_rows[1].len());
    assert_eq!(info_rows[0].len(), info_rows[2].len());
    assert_eq!(info_rows[0][0], "label");
    assert_eq!(info_rows[1][0], "v1-alpha");
    assert_eq!(info_rows[2][0], "v2, \"beta\"");
    assert_eq!(info_rows[2][13], "12288");
    assert_eq!(info_rows[2][14], full_sha);

    // 5. Error guards for `oa snapshot-info` (missing args, empty dir, malformed snapshot)
    let empty_args = run_oa(&["snapshot-info"]);
    assert_eq!(empty_args.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&empty_args.stderr).contains("requires at least 1"));

    let empty_dir = tmp.path.join("empty_snaps");
    fs::create_dir_all(&empty_dir).unwrap();
    let empty_dir_out = run_oa(&["snapshot-info", &empty_dir.to_string_lossy()]);
    assert_eq!(empty_dir_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&empty_dir_out.stderr).contains("requires at least 1"));

    let bad_snap = tmp.path.join("bad.json");
    fs::write(&bad_snap, r#"{"schema_version":1,"wall_ms":[]}"#).unwrap();
    let bad_out = run_oa(&["snapshot-info", &bad_snap.to_string_lossy()]);
    assert_eq!(bad_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_out.stderr).contains("failed to load snapshot"));

    // 6. `oa profile-diff --format=csv` and `--csv <FILE>` sidecar with hostile frame names
    let pf_a = tmp.path.join("pf_a.folded");
    let pf_b = tmp.path.join("pf_b.folded");
    fs::write(&pf_a, "main;parse, \"quoted\" 20\nmain;old_hot 80\n").unwrap();
    fs::write(
        &pf_b,
        "main;parse, \"quoted\" 70\nmain;old_hot 20\nmain;new_fn 10\n",
    )
    .unwrap();

    let pd_csv_sidecar = out_dir.join("pdiff.csv");
    let pd_out = run_oa(&[
        "profile-diff",
        &pf_a.to_string_lossy(),
        &pf_b.to_string_lossy(),
        "--format=csv",
        &format!("--csv={}", pd_csv_sidecar.display()),
    ]);
    assert!(
        pd_out.status.success(),
        "oa profile-diff --format=csv failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&pd_out.stdout),
        String::from_utf8_lossy(&pd_out.stderr)
    );
    let pd_csv_stdout = String::from_utf8_lossy(&pd_out.stdout);
    assert_eq!(
        fs::read_to_string(&pd_csv_sidecar).expect("read sidecar pdiff.csv"),
        pd_csv_stdout
    );

    let pd_rows = parse_csv_with_py(&pd_csv_stdout);
    assert_eq!(
        pd_rows[0],
        vec![
            "frame",
            "baseline_pct",
            "candidate_pct",
            "delta_pct",
            "baseline_samples",
            "candidate_samples",
            "status"
        ]
    );
    assert_eq!(pd_rows.len(), 4);
    assert_eq!(pd_rows[1][0], "old_hot");
    assert_eq!(pd_rows[1][6], "improved");
    assert_eq!(pd_rows[2][0], "parse, \"quoted\"");
    assert_eq!(pd_rows[2][1], "20.00");
    assert_eq!(pd_rows[2][2], "70.00");
    assert_eq!(pd_rows[2][3], "50.00");
    assert_eq!(pd_rows[2][4], "20");
    assert_eq!(pd_rows[2][5], "70");
    assert_eq!(pd_rows[2][6], "regressed");
    assert_eq!(pd_rows[3][0], "new_fn");
    assert_eq!(pd_rows[3][6], "added");
}

#[test]
fn cli_matrix_csv_and_suite_summary_with_fail_fast() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();
    let tmp = TempDir::new("matrix_csv_and_suite_summary");
    let out_dir = tmp.path.join("out");

    let parse_csv_with_py = |raw: &str| -> Vec<Vec<String>> {
        let mut child = Command::new(&py)
            .args([
                "-c",
                "import csv, json, sys; print(json.dumps(list(csv.reader(sys.stdin))))",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python csv.reader");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(raw.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "python csv.reader failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. `oa compare --matrix` with `--format=csv`, `--summary-csv`, and raw `--csv`
    let sum_csv_file = out_dir.join("matrix_summary.csv");
    let raw_csv_file = out_dir.join("matrix_raw.csv");
    let mat_out = run_oa(&[
        "compare",
        "--matrix",
        &format!("{py} -c \"print(1, 2)\""),
        &format!("{py} -c \"print(1, 1+1)\""),
        &format!("{py} -c \"print(1, 4//2)\""),
        "--pairs=3",
        "--warmup=0",
        "--check-output",
        "--format=csv",
        &format!("--summary-csv={}", sum_csv_file.display()),
        &format!("--csv={}", raw_csv_file.display()),
    ]);
    assert!(
        mat_out.status.success(),
        "oa compare --matrix --format=csv failed (code {:?}):\nstdout={}\nstderr={}",
        mat_out.status.code(),
        String::from_utf8_lossy(&mat_out.stdout),
        String::from_utf8_lossy(&mat_out.stderr)
    );
    let mat_csv_stdout = String::from_utf8_lossy(&mat_out.stdout);
    assert_eq!(
        fs::read_to_string(&sum_csv_file).expect("read matrix_summary.csv"),
        mat_csv_stdout
    );
    let raw_csv = fs::read_to_string(&raw_csv_file).expect("read matrix_raw.csv");
    assert!(raw_csv.starts_with("round,order,cand_0_ms,cand_1_ms,cand_2_ms\n"));

    let mat_rows = parse_csv_with_py(&mat_csv_stdout);
    assert_eq!(
        mat_rows[0],
        vec![
            "rank",
            "label",
            "command",
            "median_ms",
            "p95_ms",
            "iqr_ms",
            "cv_pct",
            "peak_rss_kib",
            "speedup_vs_baseline",
            "ci95_low",
            "ci95_high",
            "mann_whitney_p",
            "verdict",
            "rss_delta_pct",
            "outputs_identical"
        ]
    );
    assert_eq!(mat_rows.len(), 4);
    for row in &mat_rows[1..] {
        assert_eq!(row.len(), 15);
        assert_eq!(row[14], "true");
    }
    assert!(mat_rows[1..].iter().any(|r| r[12] == "BASELINE"));

    // 2. `oa compare --git-refs` with `--format=csv`
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success());
    }
    let commit_rev = |body: &str, msg: &str| -> String {
        fs::write(repo.join("app.py"), body).unwrap();
        assert!(Command::new("git")
            .args(["add", "app.py"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success());
        assert!(Command::new("git")
            .args(["commit", "-m", msg])
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success());
        let out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let r1 = commit_rev("print(42)\n", "rev1");
    let r2 = commit_rev("print(40 + 2)\n", "rev2");
    let bench_cmd = format!("{py} app.py");
    let git_mat_out = run_oa(&[
        "compare",
        &format!("--git-refs={r1},{r2}"),
        "--bench",
        &bench_cmd,
        "--path",
        &repo.to_string_lossy(),
        "--pairs=3",
        "--warmup=0",
        "--check-output",
        "--format=csv",
    ]);
    assert!(
        git_mat_out.status.success(),
        "oa compare --git-refs --format=csv failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&git_mat_out.stdout),
        String::from_utf8_lossy(&git_mat_out.stderr)
    );
    let git_rows = parse_csv_with_py(&String::from_utf8_lossy(&git_mat_out.stdout));
    assert_eq!(git_rows.len(), 3);
    assert_eq!(git_rows[1][2], bench_cmd);
    assert_eq!(git_rows[2][2], bench_cmd);

    // 3. `oa suite --summary` across text/json/md/csv + `--fail-fast` exit semantics
    let fast_py = tmp.path.join("fast.py");
    fs::write(&fast_py, "print('ok')\n").unwrap();
    let pass_toml = tmp.path.join("pass_summary.toml");
    fs::write(
        &pass_toml,
        format!(
            "[defaults]\nruns = 4\nwarmup = 1\nthreshold = 200.0\nalpha = 0.01\n\n\
             [[bench]]\nname = \"alpha\"\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\n\n\
             [[bench]]\nname = \"beta\"\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\n"
        ),
    )
    .unwrap();

    let sum_json_out = run_oa(&["suite", &pass_toml.to_string_lossy(), "--summary", "--json"]);
    assert!(
        sum_json_out.status.success(),
        "passing suite --summary --json failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&sum_json_out.stdout),
        String::from_utf8_lossy(&sum_json_out.stderr)
    );
    let sum_json: serde_json::Value =
        serde_json::from_slice(&sum_json_out.stdout).expect("valid SuiteSummary JSON");
    assert_eq!(sum_json["passed"], true);
    assert_eq!(sum_json["passed_total"], 2);
    assert_eq!(sum_json["failed_total"], 0);
    assert_eq!(sum_json["geomean_passing_count"], 2);
    assert!(sum_json["geomean_speedup_passing"].as_f64().unwrap() > 0.0);

    let sum_txt_out = run_oa(&["suite", &pass_toml.to_string_lossy(), "--summary"]);
    assert!(sum_txt_out.status.success());
    let sum_txt = String::from_utf8_lossy(&sum_txt_out.stdout);
    assert!(sum_txt.contains("oa suite summary [PASS]"));
    assert!(sum_txt.contains("Geomean  :"));

    let sum_md_out = run_oa(&[
        "suite",
        &pass_toml.to_string_lossy(),
        "--summary",
        "--format=md",
    ]);
    assert!(sum_md_out.status.success());
    assert!(
        String::from_utf8_lossy(&sum_md_out.stdout).starts_with("### oa Suite Summary (`PASS`)")
    );

    // Failing suite with --fail-fast + --summary --format=csv -> exit code 2, stops after 1st failure
    let fail_toml = tmp.path.join("fail_summary.toml");
    fs::write(
        &fail_toml,
        format!(
            "[defaults]\nruns = 4\nwarmup = 1\nthreshold = 200.0\nalpha = 0.01\n\n\
             [[bench]]\nname = \"first_budget_fail\"\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\nmax_wall_ms = 0.0001\n\n\
             [[bench]]\nname = \"second_skipped\"\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\n\n\
             [[bench]]\nname = \"third_skipped\"\nbaseline = '{py} fast.py'\ncandidate = '{py} fast.py'\n"
        ),
    )
    .unwrap();
    let fail_sum_csv = out_dir.join("suite_summary.csv");
    let ff_sum_out = run_oa(&[
        "suite",
        &fail_toml.to_string_lossy(),
        "--fail-fast",
        "--summary",
        "--format=csv",
        &format!("--csv={}", fail_sum_csv.display()),
    ]);
    assert_eq!(
        ff_sum_out.status.code(),
        Some(2),
        "failing suite --fail-fast --summary must exit 2;\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&ff_sum_out.stdout),
        String::from_utf8_lossy(&ff_sum_out.stderr)
    );
    let ff_csv_stdout = String::from_utf8_lossy(&ff_sum_out.stdout);
    assert_eq!(
        fs::read_to_string(&fail_sum_csv).expect("read suite_summary.csv"),
        ff_csv_stdout
    );
    let ff_rows = parse_csv_with_py(&ff_csv_stdout);
    assert_eq!(ff_rows.len(), 2);
    assert_eq!(ff_rows[0].len(), ff_rows[1].len());
    assert_eq!(ff_rows[0][0], "config_path");
    assert_eq!(ff_rows[1][1], "false"); // passed
    assert_eq!(ff_rows[1][5], "1"); // executed_benches (stopped after first!)
    assert_eq!(ff_rows[1][7], "1"); // failed_total
    assert_eq!(ff_rows[1][11], "1"); // budget_exceeded_count
    assert_eq!(ff_rows[1][14], "2"); // skipped_count
}

#[test]
fn cli_suite_list_and_snapshot_info_sort_by() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let py = python_bin();
    let tmp = TempDir::new("suite_list_and_snapshot_sort_by");
    let out_dir = tmp.path.join("out");

    let parse_csv_with_py = |raw: &str| -> Vec<Vec<String>> {
        let mut child = Command::new(&py)
            .args([
                "-c",
                "import csv, json, sys; print(json.dumps(list(csv.reader(sys.stdin))))",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python csv.reader");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(raw.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "python csv.reader failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. `oa suite --list` across text, json, md, csv (without executing commands!)
    //    Use intentionally nonexistent commands to PROVE `--list` never executes any benchmark!
    let list_toml = tmp.path.join("manifest.toml");
    fs::write(
        &list_toml,
        "[defaults]\nruns = 8\nwarmup = 2\nthreshold = 7.5\ncheck_output = true\n\n\
         [[bench]]\nname = 'parse, \"v2\"'\nbaseline = \"nonexistent_base_cmd\"\ncandidate = \"nonexistent_cand_cmd\"\nmax_wall_ms = 120.5\nmax_rss_kib = 65536\ntags = [\"core\", \"ci\"]\n\n\
         [[bench]]\nname = \"snap_only\"\nbaseline_snapshot = \"base.json\"\ncandidate = \"nonexistent_snap_cmd\"\ncheck_output = false\ntags = [\"nightly\"]\n",
    )
    .unwrap();

    let list_txt_out = run_oa(&["suite", "--list", &list_toml.to_string_lossy()]);
    assert!(
        list_txt_out.status.success(),
        "oa suite --list text failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&list_txt_out.stdout),
        String::from_utf8_lossy(&list_txt_out.stderr)
    );
    let list_txt = String::from_utf8_lossy(&list_txt_out.stdout);
    assert!(list_txt.contains("oa suite list [VALID]"));
    assert!(list_txt.contains("parse, \"v2\""));
    assert!(list_txt.contains("snap_only"));

    let list_json_out = run_oa(&[
        "suite",
        "--list",
        &list_toml.to_string_lossy(),
        "--tag=core",
        "--json",
    ]);
    assert!(list_json_out.status.success());
    let list_json: serde_json::Value =
        serde_json::from_slice(&list_json_out.stdout).expect("valid suite --list JSON");
    assert_eq!(list_json["valid"], true);
    assert_eq!(list_json["total_benches"], 2);
    assert_eq!(list_json["selected_benches"], 1);
    assert_eq!(list_json["benches"][0]["name"], "parse, \"v2\"");
    assert_eq!(list_json["benches"][0]["runs"], 8);
    assert_eq!(list_json["benches"][0]["verify_equivalence"], true);
    assert_eq!(list_json["benches"][0]["max_rss_kib"], 65536);

    let list_md_out = run_oa(&[
        "suite",
        "--list",
        &list_toml.to_string_lossy(),
        "--format=md",
    ]);
    assert!(list_md_out.status.success());
    assert!(String::from_utf8_lossy(&list_md_out.stdout).starts_with("### oa Suite Manifest (2/2)"));

    let list_csv_sidecar = out_dir.join("manifest.csv");
    let list_csv_out = run_oa(&[
        "suite",
        "--list",
        &list_toml.to_string_lossy(),
        "--format=csv",
        &format!("--csv={}", list_csv_sidecar.display()),
    ]);
    assert!(list_csv_out.status.success());
    let list_csv_stdout = String::from_utf8_lossy(&list_csv_out.stdout);
    assert_eq!(
        fs::read_to_string(&list_csv_sidecar).expect("read sidecar manifest.csv"),
        list_csv_stdout
    );
    let list_rows = parse_csv_with_py(&list_csv_stdout);
    assert_eq!(list_rows.len(), 3);
    assert_eq!(list_rows[0].len(), list_rows[1].len());
    assert_eq!(list_rows[0][0], "name");
    assert_eq!(list_rows[1][0], "parse, \"v2\"");
    assert_eq!(list_rows[1][10], "120.50");
    assert_eq!(list_rows[1][11], "65536");
    assert_eq!(list_rows[1][12], "true");
    assert_eq!(list_rows[2][0], "snap_only");
    assert_eq!(list_rows[2][2], "base.json");
    assert_eq!(list_rows[2][12], "false");

    // Invalid manifest must exit non-zero with clear error
    let bad_toml = tmp.path.join("bad.toml");
    fs::write(
        &bad_toml,
        "[[bench]]\nname = \"dup\"\nbaseline = \"a\"\ncandidate = \"b\"\nmax_wall_ms = -5.0\n",
    )
    .unwrap();
    let bad_list = run_oa(&["suite", "--list", &bad_toml.to_string_lossy()]);
    assert!(!bad_list.status.success());
    assert!(
        !String::from_utf8_lossy(&bad_list.stderr).trim().is_empty(),
        "invalid manifest must print clear error"
    );

    // 2. `oa snapshot-info --sort-by <name|median|rss|timestamp>` across text/json/md/csv
    let snaps = tmp.path.join("snaps");
    fs::create_dir_all(&snaps).unwrap();
    let write_snap = |file: &str, label: &str, ts: u64, wall: Vec<f64>, rss: Vec<u64>| {
        let sum = oa::stats::summarize(&wall);
        let rss_sum = if rss.is_empty() {
            serde_json::Value::Null
        } else {
            let rf: Vec<f64> = rss.iter().map(|&v| v as f64).collect();
            serde_json::to_value(oa::stats::summarize(&rf)).unwrap()
        };
        let rss_med = if rss.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!(rss[0])
        };
        fs::write(
            snaps.join(file),
            serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": 1,
                "created_at": oa::trend::format_unix_iso8601(ts),
                "created_at_unix": ts,
                "label": label,
                "command": "bench",
                "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI", "logical_cpus": 4 },
                "wall_ms": wall,
                "peak_rss_kib": rss,
                "wall_summary": sum,
                "peak_rss_summary": rss_sum,
                "peak_rss_median_kib": rss_med
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_snap(
        "s1.json",
        "zeta",
        1_700_000_300,
        vec![12.0, 12.1, 11.9],
        vec![16384, 16384, 16384],
    );
    write_snap(
        "s2.json",
        "alpha",
        1_700_000_100,
        vec![35.0, 35.1, 34.9],
        vec![],
    );
    write_snap(
        "s3.json",
        "middle",
        1_700_000_200,
        vec![22.0, 22.1, 21.9],
        vec![4096, 4096, 4096],
    );

    for (sort_key, expected_order) in [
        ("name", vec!["alpha", "middle", "zeta"]),
        ("median", vec!["zeta", "middle", "alpha"]),
        ("rss", vec!["middle", "zeta", "alpha"]),
        ("timestamp", vec!["alpha", "middle", "zeta"]),
    ] {
        let out = run_oa(&[
            "snapshot-info",
            &snaps.to_string_lossy(),
            &format!("--sort-by={sort_key}"),
            "--json",
        ]);
        assert!(
            out.status.success(),
            "snapshot-info --sort-by={sort_key} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(j["sort_by"], sort_key);
        let labels: Vec<&str> = j["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels, expected_order,
            "unexpected order for --sort-by={sort_key}"
        );
    }

    // Verify CSV ordering matches `--sort-by=rss` via Python csv.reader
    let rss_csv_out = run_oa(&[
        "snapshot-info",
        &snaps.to_string_lossy(),
        "--sort-by=rss",
        "--format=csv",
    ]);
    assert!(rss_csv_out.status.success());
    let rss_rows = parse_csv_with_py(&String::from_utf8_lossy(&rss_csv_out.stdout));
    assert_eq!(rss_rows.len(), 4);
    assert_eq!(rss_rows[1][0], "middle");
    assert_eq!(rss_rows[2][0], "zeta");
    assert_eq!(rss_rows[3][0], "alpha");

    // Reject bogus --sort-by value cleanly
    let bad_sort = run_oa(&["snapshot-info", &snaps.to_string_lossy(), "--sort-by=bogus"]);
    assert_eq!(bad_sort.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_sort.stderr).contains("invalid --sort-by"));
}

#[test]
fn cli_timeout_aborts_hung_compare_and_suite_and_rejects_invalid_values() {
    let py = python_bin();
    let slow_cmd = format!("{py} -c \"import time; time.sleep(10)\"");

    // 1. Invalid --timeout values are rejected cleanly across CLI commands
    let bad_zero = run_oa(&[
        "compare",
        &slow_cmd,
        &slow_cmd,
        "--timeout",
        "0",
        "--pairs",
        "3",
    ]);
    assert_eq!(bad_zero.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_zero.stderr).contains("invalid --timeout"),
        "stderr={}",
        String::from_utf8_lossy(&bad_zero.stderr)
    );

    let bad_unit = run_oa(&["suite", "--timeout=abc"]);
    assert_eq!(bad_unit.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_unit.stderr).contains("invalid --timeout"),
        "stderr={}",
        String::from_utf8_lossy(&bad_unit.stderr)
    );

    // 2. oa compare --timeout 250ms aborts a hanging command quickly
    let started = std::time::Instant::now();
    let cmp_out = run_oa(&[
        "compare",
        &slow_cmd,
        &slow_cmd,
        "--warmup",
        "0",
        "--pairs",
        "3",
        "--timeout",
        "250ms",
    ]);
    let elapsed = started.elapsed();
    assert_eq!(
        cmp_out.status.code(),
        Some(1),
        "expected exit 1 on timed-out compare, stdout={}, stderr={}",
        String::from_utf8_lossy(&cmp_out.stdout),
        String::from_utf8_lossy(&cmp_out.stderr)
    );
    assert!(
        elapsed.as_secs_f64() < 6.0,
        "compare --timeout 250ms took too long: {elapsed:?}"
    );
    assert!(
        String::from_utf8_lossy(&cmp_out.stderr).contains("timed out"),
        "expected 'timed out' in stderr, got: {}",
        String::from_utf8_lossy(&cmp_out.stderr)
    );

    // 3. oa suite --timeout aborts a hanging benchmark cleanly without hanging CI
    let tmp = TempDir::new("suite_timeout");
    let snap = tmp.path.join("base.json");
    let base_sum = serde_json::to_value(oa::stats::summarize(&[10.0, 10.1, 9.9])).unwrap();
    fs::write(
        &snap,
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "created_at": "2026-12-02T00:00:00Z",
            "created_at_unix": 1_796_169_600u64,
            "label": "base",
            "command": "bench",
            "host": { "os": "linux", "arch": "x86_64", "cpu_model": "CI", "logical_cpus": 4 },
            "wall_ms": [10.0, 10.1, 9.9],
            "peak_rss_kib": [],
            "wall_summary": base_sum,
            "peak_rss_summary": null,
            "peak_rss_median_kib": null
        }))
        .unwrap(),
    )
    .unwrap();
    let toml_cfg = tmp.path.join("oa.toml");
    let slow_toml_escaped = slow_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    fs::write(
        &toml_cfg,
        format!(
            "[defaults]\nwarmup = 0\nruns = 3\n\n[[bench]]\nname = \"hang\"\nbaseline_snapshot = \"base.json\"\ncandidate = \"{slow_toml_escaped}\"\n"
        ),
    )
    .unwrap();

    let suite_started = std::time::Instant::now();
    let suite_out = run_oa(&[
        "suite",
        &toml_cfg.to_string_lossy(),
        "--timeout=0.25",
        "--json",
    ]);
    let suite_elapsed = suite_started.elapsed();
    assert_eq!(
        suite_out.status.code(),
        Some(2),
        "expected exit 2 on timed-out suite bench, stdout={}, stderr={}",
        String::from_utf8_lossy(&suite_out.stdout),
        String::from_utf8_lossy(&suite_out.stderr)
    );
    assert!(
        suite_elapsed.as_secs_f64() < 6.0,
        "suite --timeout=0.25 took too long: {suite_elapsed:?}"
    );
    let suite_json: serde_json::Value = serde_json::from_slice(&suite_out.stdout).unwrap();
    assert_eq!(suite_json["passed"], false);
    assert_eq!(suite_json["error_count"], 1);
    assert_eq!(suite_json["results"][0]["status"], "error");
    assert!(
        suite_json["results"][0]["failure_reasons"][0]
            .as_str()
            .unwrap_or("")
            .contains("timed out"),
        "expected timeout error in suite JSON: {suite_json}"
    );

    // 4. All 4 shell completion scripts include --timeout
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let comp = run_oa(&["completions", shell]);
        assert!(comp.status.success());
        let text = String::from_utf8_lossy(&comp.stdout);
        assert!(
            text.contains("timeout"),
            "{shell} completions missing timeout flag"
        );
    }
}

#[test]
fn cli_prepare_hook_resets_state_across_compare_matrix_snapshot_and_suite() {
    let py = python_bin();
    let tmp = TempDir::new("cli_prepare_hook");
    let state_file = tmp.path.join("state.txt");
    let count_file = tmp.path.join("prep_count.txt");
    let prep_py = tmp.path.join("prep.py");
    let consume_py = tmp.path.join("consume.py");

    // Prepare script recreates state.txt and increments prep_count.txt.
    fs::write(
        &prep_py,
        "import pathlib, sys\n\
         state = pathlib.Path(sys.argv[1])\n\
         cnt = pathlib.Path(sys.argv[2])\n\
         n = int(cnt.read_text(encoding='utf-8')) + 1 if cnt.exists() else 1\n\
         cnt.write_text(str(n), encoding='utf-8')\n\
         state.write_text('fresh-payload', encoding='utf-8')\n",
    )
    .unwrap();

    // Benchmark consumes state.txt; fails immediately if prepare did not run right before it.
    fs::write(
        &consume_py,
        r#"import pathlib, sys
state = pathlib.Path(sys.argv[1])
if not state.exists():
    sys.stderr.write('state file missing\n')
    sys.exit(9)
payload = state.read_text(encoding='utf-8')
state.unlink()
print(payload)
"#,
    )
    .unwrap();

    let state_s = state_file.display().to_string().replace('\\', "/");
    let count_s = count_file.display().to_string().replace('\\', "/");
    let prep_cmd = format!(
        "{py} \"{}\" \"{}\" \"{}\"",
        prep_py.display().to_string().replace('\\', "/"),
        state_s,
        count_s
    );
    let consume_cmd = format!(
        "{py} \"{}\" \"{}\"",
        consume_py.display().to_string().replace('\\', "/"),
        state_s
    );

    // 1. Empty --prepare is rejected cleanly
    let bad_empty = run_oa(&[
        "compare",
        &consume_cmd,
        &consume_cmd,
        "--prepare",
        "   ",
        "--pairs",
        "3",
    ]);
    assert_eq!(bad_empty.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_empty.stderr).contains("--prepare"),
        "stderr={}",
        String::from_utf8_lossy(&bad_empty.stderr)
    );

    // 2. Failing --prepare aborts cleanly with exit 1 and context
    let fail_prep = run_oa(&[
        "compare",
        &consume_cmd,
        &consume_cmd,
        "--prepare",
        &format!("{py} -c \"import sys; sys.stderr.write('prep-fail\\n'); sys.exit(5)\""),
        "--warmup",
        "0",
        "--pairs",
        "3",
    ]);
    assert_eq!(fail_prep.status.code(), Some(1));
    let fail_stderr = String::from_utf8_lossy(&fail_prep.stderr);
    assert!(
        fail_stderr.contains("prepare command failed") && fail_stderr.contains("prep-fail"),
        "stderr={fail_stderr}"
    );

    // 3. oa compare --prepare resets state before probe + warmup + every measured pair
    //    2 probes + 2*1 warmups + 2*3 timed = 10 executions of prepare.
    let cmp_out = run_oa(&[
        "compare",
        &consume_cmd,
        &consume_cmd,
        "--prepare",
        &prep_cmd,
        "--warmup",
        "1",
        "--pairs",
        "3",
        "--check-output",
        "--json",
    ]);
    assert!(
        cmp_out.status.success(),
        "compare --prepare failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cmp_out.stdout),
        String::from_utf8_lossy(&cmp_out.stderr)
    );
    let cmp_json: serde_json::Value = serde_json::from_slice(&cmp_out.stdout).unwrap();
    assert_eq!(cmp_json["outputs_identical"], true);
    let prep_runs: usize = fs::read_to_string(&count_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(
        prep_runs, 10,
        "expected 2 probes + 2 warmups + 6 timed runs"
    );

    // 4. oa compare --matrix --prepare across 3 commands
    let _ = fs::remove_file(&count_file);
    let mat_out = run_oa(&[
        "compare",
        &consume_cmd,
        &consume_cmd,
        &consume_cmd,
        "--prepare",
        &prep_cmd,
        "--warmup",
        "0",
        "--pairs",
        "3",
        "--check-output",
        "--json",
    ]);
    assert!(
        mat_out.status.success(),
        "matrix --prepare failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&mat_out.stdout),
        String::from_utf8_lossy(&mat_out.stderr)
    );
    let mat_runs: usize = fs::read_to_string(&count_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(mat_runs, 12, "expected 3 probes + 3*3 timed runs");

    // 5. oa compare --save-snapshot and --baseline-snapshot with --prepare
    let snap_file = tmp.path.join("snap.json");
    let save_out = run_oa(&[
        "compare",
        "--save-snapshot",
        &snap_file.to_string_lossy(),
        "--prepare",
        &prep_cmd,
        "--warmup",
        "0",
        "--pairs",
        "3",
        "--bench",
        &consume_cmd,
    ]);
    assert!(
        save_out.status.success(),
        "save-snapshot --prepare failed:\nstderr={}",
        String::from_utf8_lossy(&save_out.stderr)
    );
    let cmp_snap_out = run_oa(&[
        "compare",
        "--baseline-snapshot",
        &snap_file.to_string_lossy(),
        "--prepare",
        &prep_cmd,
        "--warmup",
        "0",
        "--pairs",
        "3",
        "--check-output",
        "--bench",
        &consume_cmd,
    ]);
    assert!(
        cmp_snap_out.status.success(),
        "baseline-snapshot --prepare failed:\nstderr={}",
        String::from_utf8_lossy(&cmp_snap_out.stderr)
    );

    // 6. oa suite --prepare CLI fallback runs when oa.toml has no prepare key
    let toml_cfg = tmp.path.join("oa.toml");
    let consume_esc = consume_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    fs::write(
        &toml_cfg,
        format!(
            "[defaults]\nruns = 3\nwarmup = 0\n\n\
             [[bench]]\nname = \"stateful\"\nbaseline = \"{consume_esc}\"\ncandidate = \"{consume_esc}\"\n"
        ),
    )
    .unwrap();
    let suite_out = run_oa(&[
        "suite",
        &toml_cfg.to_string_lossy(),
        "--prepare",
        &prep_cmd,
        "--json",
    ]);
    assert!(
        suite_out.status.success(),
        "suite --prepare failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&suite_out.stdout),
        String::from_utf8_lossy(&suite_out.stderr)
    );
    let suite_json: serde_json::Value = serde_json::from_slice(&suite_out.stdout).unwrap();
    assert_eq!(suite_json["passed"], true);

    // 7. All 4 shell completion scripts include --prepare
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let comp = run_oa(&["completions", shell]);
        assert!(comp.status.success());
        let text = String::from_utf8_lossy(&comp.stdout);
        assert!(
            text.contains("prepare"),
            "{shell} completions missing prepare flag"
        );
    }
}

#[test]
fn cli_ledger_filters_formats_and_writes_csv_and_markdown_files() {
    let dir = TempDir::new("ledger_formats");
    dir.init_git_repo();
    let py = python_bin();

    dir.write(
        "work.py",
        "import sys\nval = sum(i * i for i in range(1000))\nprint(val)\n",
    );
    dir.git(&["add", "work.py"]);
    dir.git(&["commit", "-m", "add work.py"]);

    let bench_cmd = format!("{py} work.py");
    let init = run_oa(&[
        "init",
        "--path",
        &dir.path.to_string_lossy(),
        "--bench",
        &bench_cmd,
        "--pairs",
        "3",
        "--warmup",
        "0",
        "--json",
    ]);
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    dir.write("work.py", "import sys\nprint(332833500)\n");
    let eval_keep = run_oa(&[
        "evaluate",
        "--path",
        &dir.path.to_string_lossy(),
        "--pairs",
        "3",
        "--warmup",
        "0",
        "--json",
    ]);
    assert!(
        eval_keep.status.success(),
        "evaluate before keep failed: {}",
        String::from_utf8_lossy(&eval_keep.stderr)
    );
    let cp_keep = run_oa(&[
        "checkpoint",
        "--path",
        &dir.path.to_string_lossy(),
        "--keep",
        "--force",
        "--hypothesis",
        "precompute sum, \"fast\"",
        "--json",
    ]);
    assert!(
        cp_keep.status.success(),
        "checkpoint keep failed: {}",
        String::from_utf8_lossy(&cp_keep.stderr)
    );

    let cp_rev = run_oa(&[
        "checkpoint",
        "--path",
        &dir.path.to_string_lossy(),
        "--revert",
        "--hypothesis",
        "try | pipe\nvariant",
        "--dead-end",
        "slower path",
        "--json",
    ]);
    assert!(
        cp_rev.status.success(),
        "checkpoint revert failed: {}",
        String::from_utf8_lossy(&cp_rev.stderr)
    );

    // Filter kept + pareto and write Markdown to nested output path
    let md_out = dir.path.join("reports/ledger.md");
    let csv_sidecar = dir.path.join("reports/ledger.csv");
    let res_md = run_oa(&[
        "ledger",
        "--path",
        &dir.path.to_string_lossy(),
        "--kept",
        "--pareto",
        "--limit",
        "1",
        "--format",
        "md",
        "--csv",
        &csv_sidecar.to_string_lossy(),
        "--out",
        &md_out.to_string_lossy(),
    ]);
    assert!(
        res_md.status.success(),
        "ledger md failed: stderr={}",
        String::from_utf8_lossy(&res_md.stderr)
    );
    let md_text = fs::read_to_string(&md_out).unwrap();
    assert!(md_text.contains("# oa Optimization Ledger"));
    assert!(md_text.contains("precompute sum, \"fast\""));
    assert!(!md_text.contains("slower path"));

    let csv_text = fs::read_to_string(&csv_sidecar).unwrap();
    assert!(csv_text.starts_with("id,timestamp_unix,action,verdict,pareto,"));
    assert!(csv_text.contains("\"precompute sum, \"\"fast\"\"\""));
    assert!(!csv_text.contains("variant"));

    // Filter reverted in CSV format to stdout
    let res_rev = run_oa(&[
        "ledger",
        "--path",
        &dir.path.to_string_lossy(),
        "--reverted",
        "--format",
        "csv",
    ]);
    assert!(res_rev.status.success());
    let rev_csv = String::from_utf8_lossy(&res_rev.stdout);
    assert!(rev_csv.contains("REVERTED"));
    assert!(rev_csv.contains("\"try | pipe\nvariant\""));
    assert!(!rev_csv.contains("precompute sum"));

    // Invalid --limit 0 returns error exit code
    let bad = run_oa(&[
        "ledger",
        "--path",
        &dir.path.to_string_lossy(),
        "--limit",
        "0",
    ]);
    assert!(!bad.status.success());
}

#[test]
fn cli_verify_exports_markdown_csv_sarif_junit_and_preserves_exit_code() {
    let dir = TempDir::new("verify_formats");
    dir.init_git_repo();
    let py = python_bin();

    dir.write(
        "work.py",
        "val = sum(i * i for i in range(500))\nprint(val)\n",
    );
    dir.git(&["add", "work.py"]);
    dir.git(&["commit", "-m", "add work.py"]);

    let bench_cmd = format!("{py} work.py");
    let init = run_oa(&[
        "init",
        "--path",
        &dir.path.to_string_lossy(),
        "--bench",
        &bench_cmd,
        "--pairs",
        "3",
        "--warmup",
        "0",
        "--json",
    ]);
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // Break stdout equivalence so verify fails (exit code 2) and emits structured failure artifacts
    dir.write("work.py", "print(0)\n");
    let md_out = dir.path.join("ci/verify.md");
    let csv_sidecar = dir.path.join("ci/verify.csv");
    let sarif_sidecar = dir.path.join("ci/verify.sarif");
    let junit_sidecar = dir.path.join("ci/verify.xml");

    let verify_fail = run_oa(&[
        "verify",
        "--path",
        &dir.path.to_string_lossy(),
        "--pairs",
        "3",
        "--warmup",
        "0",
        "--format",
        "md",
        "--no-footer",
        "--csv",
        &csv_sidecar.to_string_lossy(),
        "--sarif",
        &sarif_sidecar.to_string_lossy(),
        "--junit",
        &junit_sidecar.to_string_lossy(),
        "-o",
        &md_out.to_string_lossy(),
    ]);
    assert_eq!(verify_fail.status.code(), Some(2));

    let md_text = fs::read_to_string(&md_out).unwrap();
    assert!(md_text.contains("### oa verify (`FAILED`)"));
    assert!(md_text.contains("`EQUIVALENCE_FAIL`"));
    assert!(!md_text.contains("Verified with"));

    let csv_text = fs::read_to_string(&csv_sidecar).unwrap();
    assert!(csv_text.starts_with("passed,verdict,metric,reference_commit,"));
    assert!(csv_text.contains("false,EQUIVALENCE_FAIL,wall,"));

    let sarif: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sarif_sidecar).unwrap()).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "OA003");

    let junit_text = fs::read_to_string(&junit_sidecar).unwrap();
    assert!(junit_text.contains("name=\"oa.verify\""));
    assert!(junit_text.contains("<failure type=\"OA003\""));

    // Emit JUnit directly to stdout via --format junit
    let verify_junit_stdout = run_oa(&[
        "verify",
        "--path",
        &dir.path.to_string_lossy(),
        "--pairs",
        "3",
        "--warmup",
        "0",
        "--format",
        "junit",
    ]);
    assert_eq!(verify_junit_stdout.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&verify_junit_stdout.stdout).contains("name=\"equivalence\""));

    // Invalid --format returns usage error (exit 1)
    let bad_fmt = run_oa(&[
        "verify",
        "--path",
        &dir.path.to_string_lossy(),
        "--format",
        "toml",
    ]);
    assert_eq!(bad_fmt.status.code(), Some(1));
}

#[test]
fn cli_doctor_and_discover_export_markdown_csv_and_out_files() {
    let dir = TempDir::new("doctor_discover_formats");
    dir.write(
        "Cargo.toml",
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
    );
    dir.write("benches/bench.py", "print('ok')\n");

    let disc_md = dir.path.join("out/discover.md");
    let disc_csv = dir.path.join("out/discover.csv");
    let disc_out = run_oa(&[
        "discover",
        "--path",
        &dir.path.to_string_lossy(),
        "--format",
        "md",
        "--csv",
        &disc_csv.to_string_lossy(),
        "-o",
        &disc_md.to_string_lossy(),
    ]);
    assert!(
        disc_out.status.success(),
        "discover failed: {}",
        String::from_utf8_lossy(&disc_out.stderr)
    );
    let d_md = fs::read_to_string(&disc_md).unwrap();
    assert!(d_md.contains("### oa discover"));
    assert!(d_md.contains("#### Benchmark Candidates"));
    let d_csv = fs::read_to_string(&disc_csv).unwrap();
    assert!(d_csv.starts_with("repo_root,languages,build_system,"));
    assert!(d_csv.contains("rust"));

    let doc_md = dir.path.join("out/doctor.md");
    let doc_csv = dir.path.join("out/doctor.csv");
    let doc_out = run_oa(&[
        "doctor",
        "--markdown",
        "--csv",
        &doc_csv.to_string_lossy(),
        "--out",
        &doc_md.to_string_lossy(),
    ]);
    assert!(
        doc_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_md_raw = fs::read_to_string(&doc_md).unwrap();
    assert!(doc_md_raw.contains("#### Tooling & Profilers"));
    assert!(doc_md_raw.contains("| `rust:cargo` | `ok` |"));
    let doc_csv_raw = fs::read_to_string(&doc_csv).unwrap();
    assert!(doc_csv_raw.starts_with("section,name,status,available,detail\n"));
    assert!(doc_csv_raw.contains("check,rust:cargo,ok,true,"));

    let bad_doc = run_oa(&["doctor", "--format", "sarif"]);
    assert_eq!(bad_doc.status.code(), Some(1));
}
