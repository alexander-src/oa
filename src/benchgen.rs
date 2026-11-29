use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::discover::discover_repo;
use crate::git;
use crate::runner;

/// Parameters for `oa benchgen` / `oa_benchgen`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchGenParams {
    pub path: Option<String>,
    pub target_ms: Option<u64>,
    pub out_path: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub skip_verify: bool,
}

/// Result returned by `oa benchgen`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchGenReport {
    pub repo_root: String,
    pub language: String,
    pub strategy: String,
    pub harness_path: Option<String>,
    pub bench_cmd: String,
    pub build_cmd: Option<String>,
    pub test_cmd: Option<String>,
    pub verified: bool,
    pub deterministic: bool,
    pub median_ms: Option<f64>,
    pub peak_rss_kb: Option<u64>,
    pub stdout_sha256: Option<String>,
    pub recommended_run_cmd: String,
    pub notes: Vec<String>,
}

fn detect_python_bin() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn detect_python_package(root: &Path) -> Option<String> {
    for base in [root.join("src"), root.to_path_buf()] {
        if let Ok(entries) = fs::read_dir(&base) {
            let mut dirs: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if p.is_dir() && p.join("__init__.py").is_file() {
                        let name = e.file_name().to_string_lossy().to_string();
                        if !matches!(name.as_str(), "tests" | "test" | "docs" | "scripts" | ".oa")
                            && !name.starts_with('.')
                        {
                            return Some(name);
                        }
                    }
                    None
                })
                .collect();
            dirs.sort();
            if let Some(first) = dirs.into_iter().next() {
                return Some(first);
            }
        }
    }
    None
}

fn detect_go_benchmarks(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    let mut checked = 0usize;
    while let Some(dir) = stack.pop() {
        if checked >= 200 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if name_s.starts_with('.') || matches!(name_s.as_ref(), "vendor" | "node_modules") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if name_s.ends_with("_test.go") {
                checked += 1;
                if let Ok(raw) = fs::read_to_string(&p) {
                    if raw.contains("func Benchmark") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn detect_cpp_strategy(
    root: &Path,
    suggested_test: Option<&str>,
) -> (String, Option<String>, String, String) {
    if root.join("CMakeLists.txt").is_file() {
        let cmd = suggested_test
            .map(str::to_string)
            .unwrap_or_else(|| "ctest --test-dir build --output-on-failure".to_string());
        return (
            "cpp:cmake-ctest".to_string(),
            None,
            cmd,
            "CMake project detected: using CTest as starting workload; pass --bench for a specific release binary + input corpus.".to_string(),
        );
    }
    if root.join("meson.build").is_file() {
        let cmd = suggested_test
            .map(str::to_string)
            .unwrap_or_else(|| "meson test -C builddir".to_string());
        return (
            "cpp:meson-test".to_string(),
            None,
            cmd,
            "Meson project detected: using meson test as starting workload; swap --bench for a targeted binary + corpus.".to_string(),
        );
    }
    if root.join("Makefile").is_file() || root.join("GNUmakefile").is_file() {
        let cmd = suggested_test
            .map(str::to_string)
            .unwrap_or_else(|| "make test".to_string());
        return (
            "cpp:make-test".to_string(),
            None,
            cmd,
            "Makefile project detected: using `make test` as starting workload; swap --bench for a targeted binary + corpus.".to_string(),
        );
    }
    let cmd = suggested_test
        .map(str::to_string)
        .unwrap_or_else(|| "ctest --test-dir build --output-on-failure".to_string());
    (
        "cpp:ctest".to_string(),
        None,
        cmd,
        "C/C++ repo: using CTest suite as starting workload; swap --bench for a specific binary + input file for targeted profiling.".to_string(),
    )
}

fn detect_rust_bin_name(root: &Path) -> Option<String> {
    let raw = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    raw.lines().find_map(|line| {
        let t = line.trim();
        t.strip_prefix("name")
            .and_then(|r| r.trim_start().strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
    })
}

fn generate_python_harness(root: &Path, pkg: Option<&str>, target_ms: u64) -> String {
    let pkg_literal = pkg
        .map(|s| format!("\"{}\"", s.replace('"', "")))
        .unwrap_or_else(|| "None".to_string());
    let has_src = root.join("src").is_dir();
    let src_insert = if has_src {
        "sys.path.insert(0, os.path.join(ROOT, 'src'))"
    } else {
        "sys.path.insert(0, ROOT)"
    };
    format!(
        r#"import hashlib, importlib, inspect, os, sys, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), os.pardir))
{src_insert}
PKG_NAME = {pkg_literal}
TARGET_MS = {target_ms}

def run_unittest_workload():
    loader = unittest.TestLoader()
    suite = loader.discover(ROOT, pattern="test*.py")
    if suite.countTestCases() == 0:
        return None
    buf = []
    class QuietResult(unittest.TestResult):
        def addSuccess(self, test):
            super().addSuccess(test)
            buf.append(test.id())
    res = QuietResult()
    suite.run(res)
    if not res.wasSuccessful():
        raise SystemExit(f"unittest workload failed: errors={{len(res.errors)}} failures={{len(res.failures)}}")
    buf.sort()
    return hashlib.sha256("\n".join(buf).encode("utf-8")).hexdigest(), len(buf)

def run_import_workload():
    h = hashlib.sha256()
    count = 0
    if PKG_NAME:
        mod = importlib.import_module(PKG_NAME)
        attrs = sorted(a for a in dir(mod) if not a.startswith("_"))
        for _ in range(max(1, TARGET_MS // 2)):
            for a in attrs:
                obj = getattr(mod, a, None)
                h.update(f"{{a}}:{{type(obj).__name__}}\n".encode("utf-8"))
                count += 1
        return h.hexdigest(), count
    py_files = []
    for dp, dns, fns in os.walk(ROOT):
        dns[:] = [d for d in dns if not d.startswith(".") and d not in ("__pycache__", "venv", ".venv", "build", "dist")]
        for fn in sorted(fns):
            if fn.endswith(".py"):
                py_files.append(os.path.join(dp, fn))
    for _ in range(max(1, TARGET_MS // 10)):
        for p in sorted(py_files):
            with open(p, "rb") as f:
                h.update(f.read())
                count += 1
    return h.hexdigest(), count

out = run_unittest_workload()
if out is None:
    out = run_import_workload()
digest, count = out
print(f"OA_BENCH_OK count={{count}} sha256={{digest}}")
"#
    )
}

fn generate_node_harness(target_ms: u64) -> String {
    format!(
        r#"import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
const entry = pkg.main || "index.js";
const entryPath = path.join(root, entry);
const h = crypto.createHash("sha256");
let count = 0;
const loops = Math.max(10, Math.floor({target_ms} / 2));
if (fs.existsSync(entryPath)) {{
  const src = fs.readFileSync(entryPath);
  for (let i = 0; i < loops; i++) {{
    h.update(src);
    count++;
  }}
}} else {{
  const meta = JSON.stringify(pkg);
  for (let i = 0; i < loops * 10; i++) {{
    h.update(meta);
    count++;
  }}
}}
console.log(`OA_BENCH_OK count=${{count}} sha256=${{h.digest("hex")}}`);
"#
    )
}

fn verify_harness_cmd(cmd: &str, root: &Path) -> Result<(bool, f64, Option<u64>, String), String> {
    let mut times = Vec::with_capacity(3);
    let mut rss_samples = Vec::new();
    let mut digests = Vec::with_capacity(3);
    for _ in 0..3 {
        let out = runner::run_command(cmd, root, None, true)?;
        if out.exit_code != 0 {
            return Err(format!(
                "generated harness failed verification (exit {}): {}",
                out.exit_code,
                String::from_utf8_lossy(&out.stderr)
                    .chars()
                    .take(240)
                    .collect::<String>()
            ));
        }
        times.push(out.wall_ms);
        if let Some(r) = out.peak_rss_kb {
            rss_samples.push(r);
        }
        digests.push(crate::sha256::sha256_hex(&out.stdout));
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let median_ms = (times[1] * 100.0).round() / 100.0;
    rss_samples.sort_unstable();
    let peak_rss_kb = if rss_samples.is_empty() {
        None
    } else {
        Some(rss_samples[rss_samples.len() / 2])
    };
    let deterministic = digests.windows(2).all(|w| w[0] == w[1]);
    Ok((deterministic, median_ms, peak_rss_kb, digests[0].clone()))
}

/// Synthesizes a deterministic benchmark harness when a repository has no benchmark script,
/// and verifies 3-run output SHA-256 stability.
pub fn generate_benchmark(params: BenchGenParams) -> Result<BenchGenReport, String> {
    let disc = discover_repo(params.path.as_deref())?;
    let root = PathBuf::from(&disc.repo_root);
    let target_ms = params.target_ms.unwrap_or(200).clamp(20, 5_000);
    let mut notes = Vec::new();

    if !params.force {
        if let Some(high) = disc
            .bench_candidates
            .iter()
            .find(|c| c.confidence == "high")
        {
            let mut report = BenchGenReport {
                repo_root: disc.repo_root.clone(),
                language: disc
                    .languages
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string()),
                strategy: format!("existing:{}", high.kind),
                harness_path: None,
                bench_cmd: high.cmd.clone(),
                build_cmd: disc.suggested_build_cmd.clone(),
                test_cmd: disc.suggested_test_cmd.clone(),
                verified: false,
                deterministic: false,
                median_ms: None,
                peak_rss_kb: None,
                stdout_sha256: None,
                recommended_run_cmd: disc.recommended_run_cmd.clone(),
                notes: vec![format!(
                    "Reused existing high-confidence benchmark from '{}' (pass --force to synthesize a fresh harness).",
                    high.source
                )],
            };
            if !params.skip_verify {
                if let Ok((det, med, rss, sha)) = verify_harness_cmd(&high.cmd, &root) {
                    report.verified = true;
                    report.deterministic = det;
                    report.median_ms = Some(med);
                    report.peak_rss_kb = rss;
                    report.stdout_sha256 = Some(sha);
                }
            }
            return Ok(report);
        }
    }

    let oa_dir = root.join(".oa");
    fs::create_dir_all(&oa_dir).map_err(|e| format!("failed to create .oa directory: {e}"))?;

    let primary_lang = disc
        .languages
        .first()
        .map(String::as_str)
        .unwrap_or("unknown");

    let (strategy, harness_rel, bench_cmd) = match primary_lang {
        "python" => {
            let pkg = detect_python_package(&root);
            let rel = params
                .out_path
                .clone()
                .unwrap_or_else(|| ".oa/bench_harness.py".to_string());
            let abs = root.join(&rel);
            let src = generate_python_harness(&root, pkg.as_deref(), target_ms);
            fs::write(&abs, src).map_err(|e| format!("failed to write {}: {e}", abs.display()))?;
            let py = detect_python_bin();
            notes.push(
                "Generated deterministic Python harness under .oa/ (replace with a domain workload for larger CPU/RSS gains)."
                    .to_string(),
            );
            (
                "python:unittest-or-module".to_string(),
                Some(rel.clone()),
                format!("{py} {rel}"),
            )
        }
        "rust" => {
            let bin = detect_rust_bin_name(&root);
            if root.join("src/main.rs").is_file() {
                let name = bin.unwrap_or_else(|| "app".to_string());
                let corpus_rel = ".oa/bench_input.txt";
                let mut corpus = String::with_capacity(64 * 1024);
                for idx in 0..2000 {
                    corpus.push_str(&format!(
                        "line_{idx:05}: alpha beta gamma delta epsilon 0x{idx:04x}\n"
                    ));
                }
                fs::write(root.join(corpus_rel), corpus)
                    .map_err(|e| format!("failed to write synthetic corpus: {e}"))?;
                let cmd = format!("./target/release/{name} {corpus_rel}");
                notes.push(format!(
                    "Created synthetic 120 KiB input at {corpus_rel}. Adjust arguments if {name} expects flags."
                ));
                (
                    "rust:release-binary-corpus".to_string(),
                    Some(corpus_rel.to_string()),
                    cmd,
                )
            } else {
                let cmd = "cargo test --release --quiet -- --test-threads=1".to_string();
                notes.push(
                    "Rust library crate without benches/: using single-threaded release test suite as deterministic baseline workload."
                        .to_string(),
                );
                ("rust:release-tests".to_string(), None, cmd)
            }
        }
        "javascript" | "typescript" => {
            let rel = params
                .out_path
                .clone()
                .unwrap_or_else(|| ".oa/bench_harness.mjs".to_string());
            let abs = root.join(&rel);
            fs::write(&abs, generate_node_harness(target_ms))
                .map_err(|e| format!("failed to write {}: {e}", abs.display()))?;
            (
                "node:entry-harness".to_string(),
                Some(rel.clone()),
                format!("node {rel}"),
            )
        }
        "go" => {
            if detect_go_benchmarks(&root) {
                notes.push(
                    "Detected Go Benchmark* functions: running `go test -run=^$ -bench=. -benchmem -count=1 ./...`."
                        .to_string(),
                );
                (
                    "go:benchmark".to_string(),
                    None,
                    "go test -run=^$ -bench=. -benchmem -count=1 ./...".to_string(),
                )
            } else {
                notes.push(
                    "No Go Benchmark* functions found: using `go test -count=1 ./...` (add a Benchmark* function for tighter inner-loop profiling)."
                        .to_string(),
                );
                (
                    "go:test".to_string(),
                    None,
                    "go test -count=1 ./...".to_string(),
                )
            }
        }
        "cpp" | "c" => {
            let (strat, rel, cmd, note) =
                detect_cpp_strategy(&root, disc.suggested_test_cmd.as_deref());
            notes.push(note);
            (strat, rel, cmd)
        }
        _ => {
            return Err(
                "could not synthesize a benchmark for this repository; pass --bench <CMD> explicitly"
                    .to_string(),
            );
        }
    };

    let mut verified = false;
    let mut deterministic = false;
    let mut median_ms = None;
    let mut peak_rss_kb = None;
    let mut stdout_sha256 = None;

    if !params.skip_verify {
        match verify_harness_cmd(&bench_cmd, &root) {
            Ok((det, med, rss, sha)) => {
                verified = true;
                deterministic = det;
                median_ms = Some(med);
                peak_rss_kb = rss;
                stdout_sha256 = Some(sha);
                if !det {
                    notes.push(
                        "Warning: stdout SHA-256 varied across 3 runs; pass --ignore-line or make the harness output deterministic."
                            .to_string(),
                    );
                }
            }
            Err(e) => {
                notes.push(format!(
                    "Verification did not pass yet (build may be required first): {e}"
                ));
            }
        }
    }

    let mut run_cmd = format!(
        "oa run --metric pareto --bench \"{}\"",
        bench_cmd.replace('"', "\\\"")
    );
    if let Some(ref b) = disc.suggested_build_cmd {
        run_cmd.push_str(&format!(" --build \"{}\"", b.replace('"', "\\\"")));
    }
    if let Some(ref t) = disc.suggested_test_cmd {
        run_cmd.push_str(&format!(" --test \"{}\"", t.replace('"', "\\\"")));
    }
    if git::repo_root(&root).is_err() {
        notes.push("Directory is not a git repo yet; run `git init && git add -A && git commit -m init` before `oa run`.".to_string());
    }

    Ok(BenchGenReport {
        repo_root: disc.repo_root,
        language: primary_lang.to_string(),
        strategy,
        harness_path: harness_rel,
        bench_cmd,
        build_cmd: disc.suggested_build_cmd,
        test_cmd: disc.suggested_test_cmd,
        verified,
        deterministic,
        median_ms,
        peak_rss_kb,
        stdout_sha256,
        recommended_run_cmd: run_cmd,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_verifies_deterministic_python_harness() {
        let dir = std::env::temp_dir().join(format!("oa_benchgen_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("mypkg")).unwrap();
        fs::write(
            dir.join("mypkg/__init__.py"),
            "def compute(n):\n    return sum(i * i for i in range(n))\n",
        )
        .unwrap();
        fs::write(
            dir.join("test_mypkg.py"),
            "import unittest\nfrom mypkg import compute\nclass T(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(compute(100), 328350)\n",
        )
        .unwrap();

        let rep = generate_benchmark(BenchGenParams {
            path: Some(dir.to_string_lossy().to_string()),
            target_ms: Some(50),
            out_path: None,
            force: false,
            skip_verify: false,
        })
        .expect("benchgen succeeds");

        assert_eq!(rep.language, "python");
        assert!(rep.harness_path.as_deref() == Some(".oa/bench_harness.py"));
        assert!(rep.verified);
        assert!(rep.deterministic);
        assert!(rep.stdout_sha256.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_go_benchmark_and_cpp_cmake_and_rust_corpus_strategies() {
        let pid = std::process::id();

        let go_dir = std::env::temp_dir().join(format!("oa_benchgen_go_{pid}"));
        let _ = fs::remove_dir_all(&go_dir);
        fs::create_dir_all(&go_dir).unwrap();
        fs::write(
            go_dir.join("go.mod"),
            "module example.com/demo\n\ngo 1.22\n",
        )
        .unwrap();
        fs::write(
            go_dir.join("parse_test.go"),
            "package demo\nimport \"testing\"\nfunc BenchmarkParse(b *testing.B) {}\n",
        )
        .unwrap();
        let go_rep = generate_benchmark(BenchGenParams {
            path: Some(go_dir.to_string_lossy().to_string()),
            target_ms: Some(100),
            out_path: None,
            force: true,
            skip_verify: true,
        })
        .expect("go benchgen succeeds");
        assert_eq!(go_rep.language, "go");
        assert_eq!(go_rep.strategy, "go:benchmark");
        assert!(go_rep.bench_cmd.contains("-bench=."));
        let _ = fs::remove_dir_all(&go_dir);

        let cpp_dir = std::env::temp_dir().join(format!("oa_benchgen_cpp_{pid}"));
        let _ = fs::remove_dir_all(&cpp_dir);
        fs::create_dir_all(&cpp_dir).unwrap();
        fs::write(
            cpp_dir.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.16)\nproject(demo)\n",
        )
        .unwrap();
        let cpp_rep = generate_benchmark(BenchGenParams {
            path: Some(cpp_dir.to_string_lossy().to_string()),
            target_ms: Some(100),
            out_path: None,
            force: true,
            skip_verify: true,
        })
        .expect("cpp benchgen succeeds");
        assert_eq!(cpp_rep.strategy, "cpp:cmake-ctest");
        assert!(cpp_rep.bench_cmd.contains("ctest"));
        let _ = fs::remove_dir_all(&cpp_dir);

        let rust_dir = std::env::temp_dir().join(format!("oa_benchgen_rust_{pid}"));
        let _ = fs::remove_dir_all(&rust_dir);
        fs::create_dir_all(rust_dir.join("src")).unwrap();
        fs::write(
            rust_dir.join("Cargo.toml"),
            "[package]\nname = \"fasttool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(rust_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        let rust_rep = generate_benchmark(BenchGenParams {
            path: Some(rust_dir.to_string_lossy().to_string()),
            target_ms: Some(100),
            out_path: None,
            force: true,
            skip_verify: true,
        })
        .expect("rust benchgen succeeds");
        assert_eq!(rust_rep.language, "rust");
        assert_eq!(rust_rep.strategy, "rust:release-binary-corpus");
        assert!(rust_rep.bench_cmd.contains("fasttool"));
        assert!(rust_dir.join(".oa/bench_input.txt").is_file());
        let _ = fs::remove_dir_all(&rust_dir);
    }
}
