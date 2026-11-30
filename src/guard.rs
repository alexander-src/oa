use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git;
use crate::runner::{run_command, RunOutcome};
use crate::sha256::sha256_hex;

/// Locked SHA-256 digests of protected test, benchmark, and oracle files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileLocks {
    pub files: BTreeMap<String, String>,
}

/// Violation reported by Cheat Guard when a protected file was altered or removed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TamperViolation {
    pub path: String,
    pub reason: String,
}

/// Strategy used to verify behavioral equivalence between baseline and candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum EquivalencePolicy {
    #[default]
    Exact,
    Normalized {
        ignore_substrings: Vec<String>,
    },
    Oracle {
        command: String,
    },
}

/// Baseline output digest snapshot captured during `oa init`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputSnapshot {
    pub exit_code: i32,
    pub stdout_sha256: String,
    pub stdout_bytes: usize,
    pub stdout_preview: String,
    pub output_file_hashes: BTreeMap<String, String>,
}

/// Result of running equivalence verification on a candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquivalenceResult {
    pub passed: bool,
    pub exit_code_match: bool,
    pub stdout_match: bool,
    pub files_match: bool,
    pub oracle_passed: Option<bool>,
    pub candidate_stdout_sha256: String,
    pub details: String,
}

/// Returns up to `max_chars` leading Unicode scalar values of `s` without panicking.
pub fn hash_prefix(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Normalizes a relative repository path to forward-slash form without leading `./` segments.
pub fn normalize_rel_path(rel: &str) -> String {
    let replaced = rel.replace('\\', "/");
    let mut s = replaced.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    let leading_slash = s.starts_with('/');
    let mut parts = Vec::new();
    for part in s.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        parts.push(part);
    }
    if leading_slash {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// Resolves a normalized or platform-specific relative path onto `base` component-wise.
pub(crate) fn resolve_target_path(base: &Path, raw_rel: &str) -> PathBuf {
    let raw_path = Path::new(raw_rel);
    if raw_path.is_absolute() {
        return raw_path.to_path_buf();
    }
    let norm = normalize_rel_path(raw_rel);
    if Path::new(&norm).is_absolute() {
        return PathBuf::from(norm);
    }
    let mut out = base.to_path_buf();
    for part in norm.split('/') {
        if !part.is_empty() && part != "." {
            out.push(part);
        }
    }
    out
}

/// Removes any stale pre-existing declared output files before executing a fresh benchmark run.
pub fn clear_output_files(cwd: &Path, output_files: &[String]) -> Result<(), String> {
    for rel in output_files {
        let norm_rel = normalize_rel_path(rel);
        let full = resolve_target_path(cwd, &norm_rel);
        match fs::remove_file(&full) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to clear stale output file '{norm_rel}' before run: {e}"
                ));
            }
        }
    }
    Ok(())
}

fn looks_like_protected_file(rel: &str) -> bool {
    let normalized = normalize_rel_path(rel);
    let lower = normalized.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    if parts.iter().any(|&p| {
        matches!(
            p,
            "test" | "tests" | "__tests__" | "bench" | "benches" | "benchmarks"
        )
    }) {
        return true;
    }
    let name = parts.last().copied().unwrap_or("");
    let has_benchmark_suffix = name
        .split_once("_benchmark.")
        .map(|(_, ext)| !ext.is_empty())
        .unwrap_or(false);
    name.starts_with("test_")
        || name.ends_with("_test.py")
        || name.ends_with("_test.rs")
        || name.ends_with("_test.go")
        || name.ends_with("_test.c")
        || name.ends_with("_test.cc")
        || name.ends_with("_test.cpp")
        || name.ends_with("_test.cxx")
        || name.ends_with(".test.js")
        || name.ends_with(".test.ts")
        || name.ends_with(".spec.js")
        || name.ends_with(".spec.ts")
        || name.starts_with("bench_")
        || name.ends_with("_bench.rs")
        || name.ends_with("_bench.py")
        || name.ends_with(".bench.js")
        || name.ends_with(".bench.ts")
        || name.ends_with(".bench.mjs")
        || has_benchmark_suffix
}

/// Hashes a protected file with CRLF->LF normalization for UTF-8 text files so
/// Windows `core.autocrlf` line-ending conversions on `git checkout` do not cause
/// false Cheat Guard positives, while binary files are hashed verbatim.
fn hash_protected_file(path: &Path) -> Result<String, std::io::Error> {
    let bytes = fs::read(path)?;
    if !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok() {
        let mut norm = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
                continue;
            }
            norm.push(bytes[i]);
            i += 1;
        }
        Ok(sha256_hex(&norm))
    } else {
        Ok(sha256_hex(&bytes))
    }
}

/// Builds immutable SHA-256 locks for explicitly requested files plus auto-discovered test/bench files.
pub fn build_locks(
    root: &Path,
    explicit_paths: &[String],
    auto_lock_tests: bool,
) -> Result<FileLocks, String> {
    let mut files = BTreeMap::new();

    if auto_lock_tests {
        if let Ok(tracked) = git::list_tracked_files(root) {
            for rel in tracked {
                let normalized = normalize_rel_path(&rel);
                if looks_like_protected_file(&normalized) {
                    let full = resolve_target_path(root, &normalized);
                    if full.is_file() {
                        let hash = hash_protected_file(&full).map_err(|e| {
                            format!("failed to hash protected file '{normalized}': {e}")
                        })?;
                        files.insert(normalized, hash);
                    }
                }
            }
        }
    }

    for rel in explicit_paths {
        let normalized = normalize_rel_path(rel);
        let full = resolve_target_path(root, &normalized);
        if full.is_file() {
            let hash = hash_protected_file(&full)
                .map_err(|e| format!("failed to hash locked file '{normalized}': {e}"))?;
            files.insert(normalized, hash);
        } else {
            return Err(format!("locked file '{normalized}' does not exist"));
        }
    }

    Ok(FileLocks { files })
}

/// Checks every locked file against its initial SHA-256 digest.
pub fn check_locks(root: &Path, locks: &FileLocks) -> Vec<TamperViolation> {
    let mut violations = Vec::new();
    for (rel, expected) in &locks.files {
        let full = resolve_target_path(root, rel);
        match hash_protected_file(&full) {
            Ok(actual) if actual == *expected => {}
            Ok(actual) => violations.push(TamperViolation {
                path: rel.clone(),
                reason: format!(
                    "modified protected file (expected {}.., got {}..)",
                    hash_prefix(expected, 12),
                    hash_prefix(&actual, 12)
                ),
            }),
            Err(_) => violations.push(TamperViolation {
                path: rel.clone(),
                reason: "deleted or unreadable protected file".to_string(),
            }),
        }
    }
    violations
}

fn normalize_bytes(raw: &[u8], ignore_substrings: &[String]) -> Vec<u8> {
    if ignore_substrings.is_empty() {
        return raw.to_vec();
    }
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if ignore_substrings
            .iter()
            .any(|pat| line.contains(pat.as_str()))
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.into_bytes()
}

pub fn capture_snapshot(
    outcome: &RunOutcome,
    cwd: &Path,
    output_files: &[String],
    policy: &EquivalencePolicy,
) -> Result<OutputSnapshot, String> {
    let stdout_norm = match policy {
        EquivalencePolicy::Normalized { ignore_substrings } => {
            normalize_bytes(&outcome.stdout, ignore_substrings)
        }
        _ => outcome.stdout.clone(),
    };
    let stdout_sha256 = sha256_hex(&stdout_norm);
    let stdout_preview: String = String::from_utf8_lossy(&outcome.stdout)
        .chars()
        .take(400)
        .collect();

    let mut output_file_hashes = BTreeMap::new();
    for rel in output_files {
        let norm_rel = normalize_rel_path(rel);
        let full = resolve_target_path(cwd, &norm_rel);
        let bytes = fs::read(&full).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "baseline did not produce declared output file '{norm_rel}' (expected at '{}')",
                    full.display()
                )
            } else {
                format!("failed to read declared output file '{norm_rel}': {e}")
            }
        })?;
        let norm = match policy {
            EquivalencePolicy::Normalized { ignore_substrings } => {
                normalize_bytes(&bytes, ignore_substrings)
            }
            _ => bytes,
        };
        output_file_hashes.insert(norm_rel, sha256_hex(&norm));
    }

    Ok(OutputSnapshot {
        exit_code: outcome.exit_code,
        stdout_sha256,
        stdout_bytes: outcome.stdout.len(),
        stdout_preview,
        output_file_hashes,
    })
}

pub fn verify_equivalence(
    baseline: &OutputSnapshot,
    candidate_outcome: &RunOutcome,
    cwd: &Path,
    output_files: &[String],
    policy: &EquivalencePolicy,
) -> Result<EquivalenceResult, String> {
    let exit_code_match = candidate_outcome.exit_code == baseline.exit_code;

    if let EquivalencePolicy::Oracle { command } = policy {
        let oracle_out = run_command(command, cwd, None, false)?;
        let oracle_ok = oracle_out.exit_code == 0;
        let cand_sha = sha256_hex(&candidate_outcome.stdout);
        let details = if exit_code_match && oracle_ok {
            "oracle command exited 0 and exit code matched baseline".to_string()
        } else if !exit_code_match {
            format!(
                "exit code mismatch (baseline {}, candidate {})",
                baseline.exit_code, candidate_outcome.exit_code
            )
        } else {
            let err = String::from_utf8_lossy(&oracle_out.stderr);
            let out = String::from_utf8_lossy(&oracle_out.stdout);
            format!(
                "oracle failed (exit {}): {}{}",
                oracle_out.exit_code,
                out.chars().take(240).collect::<String>(),
                err.chars().take(240).collect::<String>()
            )
        };
        return Ok(EquivalenceResult {
            passed: exit_code_match && oracle_ok,
            exit_code_match,
            stdout_match: oracle_ok,
            files_match: oracle_ok,
            oracle_passed: Some(oracle_ok),
            candidate_stdout_sha256: cand_sha,
            details,
        });
    }

    let stdout_norm = match policy {
        EquivalencePolicy::Normalized { ignore_substrings } => {
            normalize_bytes(&candidate_outcome.stdout, ignore_substrings)
        }
        _ => candidate_outcome.stdout.clone(),
    };
    let candidate_stdout_sha256 = sha256_hex(&stdout_norm);
    let candidate_stdout_bytes = candidate_outcome.stdout.len();
    let candidate_stdout_preview: String = String::from_utf8_lossy(&candidate_outcome.stdout)
        .chars()
        .take(400)
        .collect();
    let stdout_match = candidate_stdout_sha256 == baseline.stdout_sha256;

    let mut baseline_hashes: BTreeMap<String, &str> = BTreeMap::new();
    for (raw_rel, hash) in &baseline.output_file_hashes {
        baseline_hashes.insert(normalize_rel_path(raw_rel), hash.as_str());
    }

    let mut expected_paths: BTreeSet<String> = baseline_hashes.keys().cloned().collect();
    for raw_rel in output_files {
        expected_paths.insert(normalize_rel_path(raw_rel));
    }

    let mut mismatched_files = Vec::new();
    for rel in &expected_paths {
        let full = resolve_target_path(cwd, rel);
        match fs::read(&full) {
            Ok(bytes) => {
                let norm = match policy {
                    EquivalencePolicy::Normalized { ignore_substrings } => {
                        normalize_bytes(&bytes, ignore_substrings)
                    }
                    _ => bytes,
                };
                let actual = sha256_hex(&norm);
                match baseline_hashes.get(rel) {
                    Some(base_hash) if actual == *base_hash => {}
                    Some(base_hash) => mismatched_files.push(format!(
                        "{rel} (expected {}.., got {}..)",
                        hash_prefix(base_hash, 12),
                        hash_prefix(&actual, 12)
                    )),
                    None => {
                        mismatched_files.push(format!("{rel} (missing from baseline snapshot)"))
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                mismatched_files.push(format!(
                    "{rel} (missing: candidate did not produce output file)"
                ));
            }
            Err(e) => {
                mismatched_files.push(format!("{rel} (unreadable: {e})"));
            }
        }
    }

    let files_match = mismatched_files.is_empty();
    let passed = exit_code_match && stdout_match && files_match;

    let details = if passed {
        format!(
            "exact output equivalence verified (exit {}, stdout sha256 {}.., {} output file(s))",
            candidate_outcome.exit_code,
            hash_prefix(&candidate_stdout_sha256, 16),
            expected_paths.len()
        )
    } else if !exit_code_match {
        format!(
            "exit code mismatch (baseline {}, candidate {})",
            baseline.exit_code, candidate_outcome.exit_code
        )
    } else if !stdout_match && !files_match {
        format!(
            "stdout SHA-256 diverged (baseline {}.. [{} bytes], candidate {}.. [{} bytes]); output file mismatch: {}",
            hash_prefix(&baseline.stdout_sha256, 12),
            baseline.stdout_bytes,
            hash_prefix(&candidate_stdout_sha256, 12),
            candidate_stdout_bytes,
            mismatched_files.join(", ")
        )
    } else if !stdout_match {
        format!(
            "stdout SHA-256 diverged (baseline {}.. [{} bytes], candidate {}.. [{} bytes]); preview: {:?}",
            hash_prefix(&baseline.stdout_sha256, 12),
            baseline.stdout_bytes,
            hash_prefix(&candidate_stdout_sha256, 12),
            candidate_stdout_bytes,
            candidate_stdout_preview.chars().take(160).collect::<String>()
        )
    } else {
        format!("output file mismatch: {}", mismatched_files.join(", "))
    };

    Ok(EquivalenceResult {
        passed,
        exit_code_match,
        stdout_match,
        files_match,
        oracle_passed: None,
        candidate_stdout_sha256,
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oa_guard_test_{label}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn join(&self, parts: &[&str]) -> PathBuf {
            parts.iter().fold(self.path.clone(), |acc, p| acc.join(p))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn ok_outcome(stdout: &str) -> RunOutcome {
        RunOutcome {
            exit_code: 0,
            wall_ms: 1.0,
            user_ms: None,
            sys_ms: None,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
            peak_rss_kb: None,
        }
    }

    #[test]
    fn hash_prefix_handles_empty_short_exact_and_multibyte_utf8() {
        assert_eq!(hash_prefix("", 16), "");
        assert_eq!(hash_prefix("abc", 12), "abc");
        assert_eq!(hash_prefix("0123456789abcdef0123", 16), "0123456789abcdef");
        assert_eq!(hash_prefix("abc", 0), "");
        assert_eq!(hash_prefix("ééééé", 3), "ééé");
    }

    #[test]
    fn normalize_rel_path_and_protected_file_handle_cross_platform_separators() {
        assert_eq!(normalize_rel_path(r".\sub\out.txt"), "sub/out.txt");
        assert_eq!(normalize_rel_path("././sub/./out.txt"), "sub/out.txt");
        assert_eq!(
            normalize_rel_path(r"tests\unit\test_core.py"),
            "tests/unit/test_core.py"
        );
        assert_eq!(normalize_rel_path("sub//a///b.bin"), "sub/a/b.bin");

        assert!(looks_like_protected_file(r"tests\unit\foo.py"));
        assert!(looks_like_protected_file(r".\src\test_core.py"));
        assert!(looks_like_protected_file(r"benchmarks\run.rs"));
        assert!(!looks_like_protected_file(r"src\main.rs"));
    }

    #[test]
    fn capture_snapshot_reports_clear_error_when_baseline_output_file_missing() {
        let dir = TempDir::new("baseline_missing");
        let outcome = ok_outcome("hello\n");
        let err = capture_snapshot(
            &outcome,
            &dir.path,
            &[r".\out\missing.txt".to_string()],
            &EquivalencePolicy::Exact,
        )
        .expect_err("missing baseline output file must error");
        assert!(
            err.contains("baseline did not produce declared output file"),
            "unexpected error: {err}"
        );
        assert!(err.contains("out/missing.txt"), "unexpected error: {err}");
    }

    #[test]
    fn verify_equivalence_marks_missing_candidate_output_file_as_fail() {
        let dir = TempDir::new("cand_missing");
        fs::create_dir_all(dir.join(&["out"])).unwrap();
        let out_file = dir.join(&["out", "result.txt"]);
        fs::write(&out_file, "42\n").unwrap();

        let base_out = ok_outcome("ok\n");
        let files = vec![r".\out\result.txt".to_string()];
        let baseline =
            capture_snapshot(&base_out, &dir.path, &files, &EquivalencePolicy::Exact).unwrap();
        assert!(baseline.output_file_hashes.contains_key("out/result.txt"));

        clear_output_files(&dir.path, &files).expect("clear stale output");
        assert!(!out_file.exists());

        let cand_out = ok_outcome("ok\n");
        let eq = verify_equivalence(
            &baseline,
            &cand_out,
            &dir.path,
            &files,
            &EquivalencePolicy::Exact,
        )
        .expect("missing candidate output file should return EquivalenceResult, not Err");
        assert!(!eq.passed);
        assert!(eq.exit_code_match);
        assert!(eq.stdout_match);
        assert!(!eq.files_match);
        assert!(
            eq.details.contains("out/result.txt") && eq.details.contains("missing"),
            "unexpected details: {}",
            eq.details
        );
    }

    #[test]
    fn verify_equivalence_checks_mismatched_and_matching_output_file_hashes() {
        let dir = TempDir::new("file_hashes");
        fs::create_dir_all(dir.join(&["sub"])).unwrap();
        let out_file = dir.join(&["sub", "data.txt"]);
        fs::write(&out_file, "expected-payload\n").unwrap();

        let base_out = ok_outcome("done\n");
        let baseline = capture_snapshot(
            &base_out,
            &dir.path,
            &[r".\sub\data.txt".to_string()],
            &EquivalencePolicy::Exact,
        )
        .unwrap();

        // Mismatched content with forward-slash path form.
        fs::write(&out_file, "wrong-payload\n").unwrap();
        let bad = verify_equivalence(
            &baseline,
            &ok_outcome("done\n"),
            &dir.path,
            &["sub/data.txt".to_string()],
            &EquivalencePolicy::Exact,
        )
        .expect("verify mismatch");
        assert!(!bad.passed);
        assert!(bad.stdout_match);
        assert!(!bad.files_match);
        assert!(
            bad.details.contains("sub/data.txt") && bad.details.contains("expected"),
            "unexpected details: {}",
            bad.details
        );

        // Matching content restored.
        fs::write(&out_file, "expected-payload\n").unwrap();
        let good = verify_equivalence(
            &baseline,
            &ok_outcome("done\n"),
            &dir.path,
            &["sub/data.txt".to_string()],
            &EquivalencePolicy::Exact,
        )
        .expect("verify match");
        assert!(good.passed);
        assert!(good.files_match);
    }

    #[test]
    fn short_or_empty_hashes_in_locks_and_snapshots_do_not_panic() {
        let dir = TempDir::new("short_hashes");
        let f = dir.join(&["protected.txt"]);
        fs::write(&f, "modified").unwrap();

        let mut lock_map = BTreeMap::new();
        lock_map.insert("protected.txt".to_string(), "ab".to_string());
        let violations = check_locks(&dir.path, &FileLocks { files: lock_map });
        assert_eq!(violations.len(), 1);
        assert!(violations[0].reason.contains("expected ab.."));

        let mut file_hashes = BTreeMap::new();
        file_hashes.insert("protected.txt".to_string(), String::new());
        let short_baseline = OutputSnapshot {
            exit_code: 0,
            stdout_sha256: "1234".to_string(),
            stdout_bytes: 2,
            stdout_preview: "hi".to_string(),
            output_file_hashes: file_hashes,
        };
        let eq = verify_equivalence(
            &short_baseline,
            &ok_outcome("different"),
            &dir.path,
            &["protected.txt".to_string()],
            &EquivalencePolicy::Exact,
        )
        .expect("verify with short hashes");
        assert!(!eq.passed);
        assert!(!eq.stdout_match);
        assert!(!eq.files_match);
        assert!(eq.details.contains("1234"));
    }

    #[test]
    fn looks_like_protected_file_covers_cpp_tests_and_suffix_benchmarks() {
        for protected in [
            "parser_test.c",
            "lexer_test.cc",
            "hash_test.cpp",
            "codec_test.cxx",
            r"src\PARSER_TEST.CPP",
            "sort_bench.rs",
            "parse_bench.py",
            "json.bench.js",
            "json.bench.ts",
            "json.bench.mjs",
            "trie_benchmark.rs",
            "trie_benchmark.cpp",
            "trie_benchmark.py",
            "tests/integration.rs",
            "benches/hot.rs",
            "test_core.py",
            "bench_core.py",
        ] {
            assert!(
                looks_like_protected_file(protected),
                "expected '{protected}' to be auto-locked"
            );
        }

        for unprotected in [
            "src/lib.rs",
            "src/parser.c",
            "src/lexer.cpp",
            "src/app.py",
            "src/index.ts",
            "src/benchmark_notes.md",
            "README.md",
        ] {
            assert!(
                !looks_like_protected_file(unprotected),
                "expected '{unprotected}' NOT to be auto-locked"
            );
        }
    }
}
