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
    assert!(String::from_utf8_lossy(&help_comp.stdout).contains("oa completions <bash|zsh|fish>"));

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

    // `oa completions bash|zsh|fish` + `--out=<file>`
    for shell in ["bash", "zsh", "fish"] {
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
