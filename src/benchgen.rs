use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::discover::{
    discover_repo, find_local_pytest, has_python_unittest_files, is_timing_benchmark_runner,
    parse_cargo_toml, parse_makefile_test_target,
};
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

const MAX_GO_BENCH_SCAN_DEPTH: usize = 8;

fn detect_go_benchmarks(root: &Path) -> bool {
    detect_go_benchmarks_with_max_depth(root, MAX_GO_BENCH_SCAN_DEPTH)
}

fn detect_go_benchmarks_with_max_depth(root: &Path, max_depth: usize) -> bool {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut checked = 0usize;
    while let Some((dir, depth)) = stack.pop() {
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
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < max_depth {
                    stack.push((p, depth + 1));
                }
            } else if ft.is_file() && name_s.ends_with("_test.go") {
                checked += 1;
                if let Ok(raw) = fs::read_to_string(&p) {
                    if raw.contains("func Benchmark") {
                        return true;
                    }
                }
                if checked >= 200 {
                    break;
                }
            }
        }
    }
    false
}

fn venv_python_from_pytest_path(pytest_bin: &Path) -> PathBuf {
    let is_exe = pytest_bin
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);
    let target_name = if is_exe { "python.exe" } else { "python" };
    pytest_bin.with_file_name(target_name)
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
        let (mf_test, mf_bin) = parse_makefile_test_target(root);
        if let Some(bin_cmd) = mf_bin {
            return (
                "c:make-test-bin".to_string(),
                None,
                bin_cmd.clone(),
                format!(
                    "Makefile project detected: using built test binary `{bin_cmd}` as starting workload; swap --bench for a targeted corpus if needed."
                ),
            );
        }
        let cmd = mf_test
            .or_else(|| suggested_test.map(str::to_string))
            .unwrap_or_else(|| "make test".to_string());
        return (
            "cpp:make-test".to_string(),
            None,
            cmd.clone(),
            format!(
                "Makefile project detected: using `{cmd}` as starting workload; swap --bench for a targeted binary + corpus."
            ),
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
    let info = parse_cargo_toml(&raw);
    info.package_name
        .or_else(|| info.bin_names.into_iter().next())
}

fn generate_python_harness(root: &Path, use_pytest: bool) -> String {
    let has_src = root.join("src").is_dir();
    let src_insert = if has_src {
        "sys.path.insert(0, os.path.join(ROOT, 'src'))"
    } else {
        "sys.path.insert(0, ROOT)"
    };
    let pytest_flag = if use_pytest { "True" } else { "False" };
    format!(
        r#"import hashlib, os, sys, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), os.pardir)) if ("__file__" in globals() and os.path.isfile(__file__)) else os.getcwd()
{src_insert}
PREFER_PYTEST = {pytest_flag}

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

def run_pytest_workload():
    try:
        import pytest
    except ImportError:
        return None
    passed = []
    class Collector:
        def pytest_runtest_logreport(self, report):
            if report.when == "call" and report.passed:
                passed.append(report.nodeid)
    rc = pytest.main(["-q", "--tb=no", "--no-header", "-o", "addopts="], plugins=[Collector()])
    if rc != 0:
        raise SystemExit(f"pytest workload failed (exit {{rc}})")
    passed.sort()
    return hashlib.sha256("\n".join(passed).encode("utf-8")).hexdigest(), len(passed)

out = run_pytest_workload() if PREFER_PYTEST else run_unittest_workload()
if out is None:
    out = run_unittest_workload() if PREFER_PYTEST else run_pytest_workload()
if out is None:
    raise SystemExit("no runnable unittest or pytest suite found; pass a real workload via --bench")
digest, count = out
print(f"OA_BENCH_OK count={{count}} sha256={{digest}}")
"#
    )
}

fn wrap_shell_harness(interpreter: &str, script_body: &str) -> String {
    format!("#!/usr/bin/env sh\nset -eu\nexec {interpreter} - <<'OA_HARNESS_EOF'\n{script_body}\nOA_HARNESS_EOF\n")
}

fn extract_cargo_bench_prebuild(cmd: &str) -> Option<String> {
    let before_sep = cmd.split("--").next().unwrap_or(cmd).trim();
    if !before_sep.starts_with("cargo bench") {
        return None;
    }
    Some(format!("{before_sep} --no-run"))
}

fn verify_harness_cmd(
    cmd: &str,
    root: &Path,
    build_cmd: Option<&str>,
) -> Result<(bool, f64, Option<u64>, String), String> {
    if let Some(prebuild) = extract_cargo_bench_prebuild(cmd) {
        let _ = runner::run_command(&prebuild, root, None, false);
    } else if let Some(bin_tok) = cmd.split_whitespace().next() {
        if let Some(rel) = bin_tok.strip_prefix("./") {
            if !root.join(rel).is_file() {
                if let Some(bcmd) = build_cmd {
                    let b = runner::run_command(bcmd, root, None, false)?;
                    if b.exit_code != 0 {
                        return Err(format!(
                            "build command failed (exit {}): {}",
                            b.exit_code,
                            String::from_utf8_lossy(&b.stderr)
                                .chars()
                                .take(240)
                                .collect::<String>()
                        ));
                    }
                }
            }
        }
    }

    let is_framework = is_timing_benchmark_runner(cmd);
    let mut times = Vec::with_capacity(3);
    let mut rss_samples = Vec::new();
    let mut digests = Vec::with_capacity(3);

    for run_idx in 0..3 {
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

        // Cap slow benchmark frameworks or >4s commands to 2 verification runs instead of blocking 90s+.
        if run_idx == 1 && (is_framework || times[0] > 4_000.0) {
            break;
        }
    }

    times.sort_by(|a, b| a.total_cmp(b));
    let median_ms = (times[times.len() / 2] * 100.0).round() / 100.0;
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
    let _target_ms = params.target_ms.unwrap_or(200).clamp(20, 5_000);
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
                match verify_harness_cmd(&high.cmd, &root, disc.suggested_build_cmd.as_deref()) {
                    Ok((det, med, rss, sha)) => {
                        report.verified = true;
                        report.deterministic = det;
                        report.median_ms = Some(med);
                        report.peak_rss_kb = rss;
                        report.stdout_sha256 = Some(sha);
                        if !det && is_timing_benchmark_runner(&high.cmd) {
                            report.notes.push(
                                "Benchmark framework prints per-run timings to stdout; oa run automatically uses --test as the correctness oracle."
                                    .to_string(),
                            );
                        }
                    }
                    Err(e) => {
                        report.notes.push(format!("Verification failed: {e}"));
                    }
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
            let local_pytest = find_local_pytest(&root);
            let has_unittest = has_python_unittest_files(&root);
            if local_pytest.is_none() && !has_unittest {
                return Err(
                    "could not synthesize a real Python workload: neither pytest (in .venv or PATH) nor stdlib unittest suites were found. Install pytest or pass a real workload with --bench \"python3 -c '...'\""
                        .to_string(),
                );
            }
            let use_pytest = local_pytest.is_some() && !has_unittest;
            let rel = params
                .out_path
                .clone()
                .unwrap_or_else(|| ".oa/bench_harness.py".to_string());
            let abs = root.join(&rel);
            if let Some(parent) = abs.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            let py = detect_python_bin();
            let py_src = generate_python_harness(&root, use_pytest);
            let (written_src, cmd) = if rel.ends_with(".sh") {
                let interp = if let Some(ref pbin) = local_pytest {
                    if pbin.starts_with(".venv/") || pbin.starts_with("venv/") {
                        let venv_py_rel = venv_python_from_pytest_path(Path::new(pbin));
                        if root.join(&venv_py_rel).is_file() {
                            venv_py_rel.to_string_lossy().replace('\\', "/")
                        } else {
                            py.to_string()
                        }
                    } else {
                        py.to_string()
                    }
                } else {
                    py.to_string()
                };
                (wrap_shell_harness(&interp, &py_src), format!("sh {rel}"))
            } else {
                (py_src, format!("{py} {rel}"))
            };
            fs::write(&abs, written_src)
                .map_err(|e| format!("failed to write {}: {e}", abs.display()))?;
            let strat = if use_pytest {
                "python:pytest-harness"
            } else {
                "python:unittest-harness"
            };
            notes.push(
                "Generated deterministic Python test harness under .oa/ (replace with a domain workload for larger CPU/RSS gains)."
                    .to_string(),
            );
            (strat.to_string(), Some(rel), cmd)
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
            if let Some(ref tcmd) = disc.suggested_test_cmd {
                notes.push(
                    "No JS/TS benchmark script found: using `npm test` as starting workload (pass --bench \"node bench.mjs\" for tighter inner-loop profiling)."
                        .to_string(),
                );
                ("node:npm-test".to_string(), None, tcmd.clone())
            } else {
                return Err(
                    "could not synthesize a real JS/TS workload: no bench or test script found in package.json; pass --bench \"node <script>\" explicitly"
                        .to_string(),
                );
            }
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
        match verify_harness_cmd(&bench_cmd, &root, disc.suggested_build_cmd.as_deref()) {
            Ok((det, med, rss, sha)) => {
                verified = true;
                deterministic = det;
                median_ms = Some(med);
                peak_rss_kb = rss;
                stdout_sha256 = Some(sha);
                if !det {
                    if is_timing_benchmark_runner(&bench_cmd) {
                        notes.push(
                            "Benchmark framework prints per-run timings to stdout; oa run automatically uses --test as the correctness oracle."
                                .to_string(),
                        );
                    } else {
                        notes.push(
                            "Warning: stdout SHA-256 varied across runs; pass --ignore-line or --oracle to check equivalence."
                                .to_string(),
                        );
                    }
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

    #[test]
    fn detects_c_makefile_test_binary_and_wraps_sh_python_harness() {
        let pid = std::process::id();

        let c_dir = std::env::temp_dir().join(format!("oa_benchgen_c_mk_{pid}"));
        let _ = fs::remove_dir_all(&c_dir);
        fs::create_dir_all(&c_dir).unwrap();
        fs::write(c_dir.join("sds.c"), "int main(void) { return 0; }\n").unwrap();
        fs::write(
            c_dir.join("Makefile"),
            "all: sds-test\nsds-test: sds.c\n\tcc -o sds-test sds.c\n",
        )
        .unwrap();
        let c_rep = generate_benchmark(BenchGenParams {
            path: Some(c_dir.to_string_lossy().to_string()),
            target_ms: Some(50),
            out_path: None,
            force: true,
            skip_verify: true,
        })
        .expect("c makefile benchgen succeeds");
        assert_eq!(c_rep.language, "c");
        assert_eq!(c_rep.strategy, "c:make-test-bin");
        assert_eq!(c_rep.bench_cmd, "./sds-test");
        let _ = fs::remove_dir_all(&c_dir);

        let sh_dir = std::env::temp_dir().join(format!("oa_benchgen_sh_{pid}"));
        let _ = fs::remove_dir_all(&sh_dir);
        fs::create_dir_all(&sh_dir).unwrap();
        fs::write(
            sh_dir.join("test_demo.py"),
            "import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(2 + 2, 4)\n",
        )
        .unwrap();
        let sh_rep = generate_benchmark(BenchGenParams {
            path: Some(sh_dir.to_string_lossy().to_string()),
            target_ms: Some(50),
            out_path: Some(".oa/generated_bench.sh".to_string()),
            force: true,
            skip_verify: cfg!(windows),
        })
        .expect("sh-wrapped python harness succeeds");
        assert!(sh_rep.bench_cmd.starts_with("sh "));
        if !cfg!(windows) {
            assert!(sh_rep.verified && sh_rep.deterministic, "sh_rep={sh_rep:?}");
        }
        let raw_sh = fs::read_to_string(sh_dir.join(".oa/generated_bench.sh")).unwrap();
        assert!(raw_sh.starts_with("#!/usr/bin/env sh"));
        let _ = fs::remove_dir_all(&sh_dir);
    }

    #[test]
    fn venv_python_from_pytest_path_only_replaces_filename() {
        let unix_pytest = Path::new("/work/pytest-bench/.venv/bin/pytest");
        assert_eq!(
            venv_python_from_pytest_path(unix_pytest),
            PathBuf::from("/work/pytest-bench/.venv/bin/python")
        );

        let rel_pytest = Path::new(".venv/bin/pytest");
        assert_eq!(
            venv_python_from_pytest_path(rel_pytest),
            PathBuf::from(".venv/bin/python")
        );

        let win_pytest = Path::new("/work/pytest-bench/.venv/Scripts/pytest.exe");
        assert_eq!(
            venv_python_from_pytest_path(win_pytest),
            PathBuf::from("/work/pytest-bench/.venv/Scripts/python.exe")
        );

        let upper_exe = Path::new(".venv/Scripts/PYTEST.EXE");
        assert_eq!(
            venv_python_from_pytest_path(upper_exe),
            PathBuf::from(".venv/Scripts/python.exe")
        );
    }

    #[test]
    fn detect_go_benchmarks_respects_max_depth_cap() {
        let root = std::env::temp_dir().join(format!("oa_go_depth_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut cur = root.clone();
        for lvl in 0..10 {
            cur = cur.join(format!("d{lvl}"));
        }
        fs::create_dir_all(&cur).expect("create deep dirs");
        fs::write(
            cur.join("deep_test.go"),
            "package deep\nimport \"testing\"\nfunc BenchmarkDeep(b *testing.B) {}\n",
        )
        .expect("write deep go test");

        // Beyond default depth cap (8), deep file is not scanned.
        assert!(!detect_go_benchmarks(&root));
        // With an explicit deeper cap, it is found.
        assert!(detect_go_benchmarks_with_max_depth(&root, 12));

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detect_go_benchmarks_ignores_directory_symlink_cycles() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("oa_go_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sub = root.join("pkg");
        fs::create_dir_all(&sub).expect("create pkg dir");
        // Cyclic symlink back to root.
        symlink(&root, sub.join("loop")).expect("create cyclic symlink");

        // Must terminate immediately and return false when no real benchmark exists.
        assert!(!detect_go_benchmarks(&root));

        // Adding a real Go benchmark inside pkg is still detected cleanly.
        fs::write(
            sub.join("calc_test.go"),
            "package pkg\nimport \"testing\"\nfunc BenchmarkCalc(b *testing.B) {}\n",
        )
        .expect("write calc_test.go");
        assert!(detect_go_benchmarks(&root));

        let _ = fs::remove_dir_all(&root);
    }
}
