use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::git;
use crate::session::{escape_csv_field, format_md_code_span};

/// A candidate benchmark or workload command discovered in a repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchCandidate {
    pub cmd: String,
    pub kind: String,
    pub source: String,
    pub confidence: String,
}

/// Zero-config repository discovery report returned by `oa discover` / `oa_discover`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverReport {
    pub repo_root: String,
    pub languages: Vec<String>,
    pub build_system: Option<String>,
    pub suggested_build_cmd: Option<String>,
    pub suggested_test_cmd: Option<String>,
    pub bench_candidates: Vec<BenchCandidate>,
    pub recommended_init_cmd: String,
    pub recommended_run_cmd: String,
    pub notes: Vec<String>,
}

fn push_unique(vec: &mut Vec<String>, val: &str) {
    if !vec.iter().any(|x| x == val) {
        vec.push(val.to_string());
    }
}

fn find_files_matching(
    root: &Path,
    subdir: &str,
    max_depth: usize,
    predicate: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let start = if subdir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(subdir)
    };
    let start_is_valid = if subdir.is_empty() {
        start.is_dir()
    } else {
        fs::symlink_metadata(&start)
            .map(|m| m.is_dir())
            .unwrap_or(false)
    };
    if !start_is_valid {
        return Vec::new();
    }
    let mut results = Vec::new();
    let mut stack = vec![(start, 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.')
                || matches!(
                    name_str.as_ref(),
                    "target"
                        | "node_modules"
                        | "vendor"
                        | "build"
                        | "dist"
                        | "__pycache__"
                        | ".venv"
                        | "venv"
                        | "third_party"
                        | "external"
                )
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < max_depth {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() && predicate(&path) {
                results.push(path);
                if results.len() >= 12 {
                    results.sort();
                    return results;
                }
            }
        }
    }
    results.sort();
    results
}

fn rel_str(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn detect_python_bin() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

pub(crate) fn find_local_pytest(root: &Path) -> Option<String> {
    let local_candidates: &[(&[&str], &str)] = if cfg!(windows) {
        &[
            (
                &[".venv", "Scripts", "pytest.exe"],
                ".venv/Scripts/pytest.exe",
            ),
            (
                &["venv", "Scripts", "pytest.exe"],
                "venv/Scripts/pytest.exe",
            ),
        ]
    } else {
        &[
            (&[".venv", "bin", "pytest"], ".venv/bin/pytest"),
            (&["venv", "bin", "pytest"], "venv/bin/pytest"),
        ]
    };
    for (parts, label) in local_candidates {
        let candidate = parts.iter().fold(root.to_path_buf(), |acc, p| acc.join(p));
        if candidate.is_file() {
            return Some((*label).to_string());
        }
    }
    if crate::runner::command_exists("pytest") {
        return Some("pytest".to_string());
    }
    let py = detect_python_bin();
    if let Ok(out) = std::process::Command::new(py)
        .args(["-m", "pytest", "--version"])
        .output()
    {
        if out.status.success() {
            return Some(format!("{py} -m pytest"));
        }
    }
    None
}

fn is_python_test_file(p: &Path) -> bool {
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".py")
        && (name.starts_with("test_") || name.ends_with("_test.py") || name == "test.py")
}

pub(crate) fn has_python_unittest_files(root: &Path) -> bool {
    let files = find_files_matching(root, "", 2, is_python_test_file);
    for f in files {
        if let Ok(txt) = fs::read_to_string(&f) {
            if txt.contains("unittest") || txt.contains("TestCase") {
                return true;
            }
        }
    }
    false
}

fn select_python_test_cmd(
    root: &Path,
    pytest_bin: Option<String>,
    has_py_tests: bool,
    py_test_files: &[PathBuf],
) -> (Option<String>, Option<String>) {
    if !has_py_tests {
        return (None, None);
    }
    if let Some(bin) = pytest_bin {
        return (Some(format!("{bin} -q")), None);
    }
    if has_python_unittest_files(root) {
        let has_test_prefix = py_test_files.iter().any(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase().starts_with("test"))
                .unwrap_or(false)
        });
        let py = detect_python_bin();
        let cmd = if has_test_prefix || root.join("tests").is_dir() {
            format!("{py} -m unittest discover -q")
        } else {
            format!("{py} -m unittest discover -p \"*_test.py\" -q")
        };
        return (Some(cmd), None);
    }
    (
        None,
        Some(
            "Detected Python tests, but pytest is not installed in PATH or .venv; install pytest or pass --test explicitly."
                .to_string(),
        ),
    )
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    while i < bytes.len() {
        if in_double {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_double = false;
            }
        } else if in_single {
            if bytes[i] == b'\'' {
                in_single = false;
            }
        } else {
            match bytes[i] {
                b'#' => return &line[..i],
                b'"' => in_double = true,
                b'\'' => in_single = true,
                _ => {}
            }
        }
        i += 1;
    }
    line
}

fn parse_toml_string_value(rhs: &str) -> Option<String> {
    let trimmed = rhs.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next()? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else {
        trimmed
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .map(str::to_string)
    }
}

fn normalize_toml_table_key(raw: &str) -> Vec<String> {
    raw.split('.')
        .map(|seg| {
            let t = seg.trim();
            t.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(t)
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CargoManifestInfo {
    pub(crate) package_name: Option<String>,
    pub(crate) bin_names: Vec<String>,
    pub(crate) bench_targets: Vec<(String, Option<String>)>,
    pub(crate) uses_criterion: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CargoSection {
    None,
    Package,
    Bin,
    Bench(usize),
    Deps,
    Other,
}

pub(crate) fn parse_cargo_toml(raw: &str) -> CargoManifestInfo {
    let mut info = CargoManifestInfo::default();
    let mut pending_benches: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut section = CargoSection::None;

    for line in raw.lines() {
        let trimmed = strip_toml_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(inner) = trimmed
            .strip_prefix("[[")
            .and_then(|s| s.strip_suffix("]]"))
        {
            let segs = normalize_toml_table_key(inner);
            section = match segs.as_slice() {
                [s] if s == "bench" => {
                    let idx = pending_benches.len();
                    pending_benches.push((None, None));
                    CargoSection::Bench(idx)
                }
                [s] if s == "bin" => CargoSection::Bin,
                _ => CargoSection::Other,
            };
            continue;
        }
        if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let segs = normalize_toml_table_key(inner);
            let is_dep_header = segs.iter().any(|s| {
                matches!(
                    s.as_str(),
                    "dependencies" | "dev-dependencies" | "build-dependencies"
                )
            });
            if is_dep_header && segs.last().map(String::as_str) == Some("criterion") {
                info.uses_criterion = true;
            }
            section = match segs.as_slice() {
                [s] if s == "package" => CargoSection::Package,
                _ if is_dep_header => CargoSection::Deps,
                _ => CargoSection::Other,
            };
            continue;
        }

        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        let key = lhs
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                lhs.trim()
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or_else(|| lhs.trim());

        match section {
            CargoSection::Package => {
                if key == "name" {
                    if let Some(name) = parse_toml_string_value(rhs) {
                        info.package_name = Some(name);
                    }
                }
            }
            CargoSection::Bin => {
                if key == "name" {
                    if let Some(name) = parse_toml_string_value(rhs) {
                        info.bin_names.push(name);
                    }
                }
            }
            CargoSection::Bench(idx) => {
                if key == "name" {
                    pending_benches[idx].0 = parse_toml_string_value(rhs);
                } else if key == "path" {
                    pending_benches[idx].1 = parse_toml_string_value(rhs);
                }
            }
            CargoSection::Deps => {
                if key == "criterion"
                    || rhs.contains("package = \"criterion\"")
                    || rhs.contains("package = 'criterion'")
                {
                    info.uses_criterion = true;
                }
            }
            CargoSection::None | CargoSection::Other => {}
        }
    }

    for (name, path) in pending_benches {
        if let Some(name) = name {
            info.bench_targets.push((name, path));
        }
    }
    info
}

fn parse_meson_project_languages(raw: &str) -> Vec<&'static str> {
    let mut cleaned = String::with_capacity(raw.len());
    for line in raw.lines() {
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_single = false;
        let mut cut = bytes.len();
        while i < bytes.len() {
            if in_single {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    in_single = false;
                }
            } else if bytes[i] == b'\'' {
                in_single = true;
            } else if bytes[i] == b'#' {
                cut = i;
                break;
            }
            i += 1;
        }
        cleaned.push_str(&line[..cut]);
        cleaned.push('\n');
    }

    // Locate `project(` ensuring it is not part of another identifier like `subproject(`.
    let bytes = cleaned.as_bytes();
    let mut start = None;
    let mut search_from = 0;
    while let Some(rel) = cleaned[search_from..].find("project") {
        let pos = search_from + rel;
        let prev_ok =
            pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
        let after = pos + "project".len();
        let rest = &cleaned[after..];
        let ws = rest.len() - rest.trim_start().len();
        if prev_ok && rest[ws..].starts_with('(') {
            start = Some(after + ws + 1);
            break;
        }
        search_from = after;
    }

    let Some(args_start) = start else {
        return Vec::new();
    };

    // Split top-level arguments inside `project(...)` until the matching `)`.
    let mut args = Vec::new();
    let mut current = String::new();
    let mut paren_depth = 1usize;
    let mut bracket_depth = 0usize;
    let mut in_single = false;
    let mut chars = cleaned[args_start..].chars().peekable();
    while let Some(ch) = chars.next() {
        if in_single {
            current.push(ch);
            if ch == '\\' {
                if let Some(esc) = chars.next() {
                    current.push(esc);
                }
            } else if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            '(' => {
                paren_depth += 1;
                current.push(ch);
            }
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    args.push(current);
                    break;
                }
                current.push(ch);
            }
            '[' => {
                bracket_depth += 1;
                current.push(ch);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if paren_depth == 1 && bracket_depth == 0 => {
                args.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }

    let mut langs = Vec::new();
    // Skip arg 0 (the project name) and keyword args (containing `:` outside quotes).
    for arg in args.into_iter().skip(1) {
        let mut has_colon = false;
        let mut in_q = false;
        let mut tokens = Vec::new();
        let mut tok = String::new();
        let mut it = arg.chars();
        while let Some(ch) = it.next() {
            if in_q {
                if ch == '\\' {
                    if let Some(esc) = it.next() {
                        tok.push(esc);
                    }
                } else if ch == '\'' {
                    in_q = false;
                    tokens.push(std::mem::take(&mut tok));
                } else {
                    tok.push(ch);
                }
            } else if ch == '\'' {
                in_q = true;
            } else if ch == ':' {
                has_colon = true;
            }
        }
        if has_colon {
            continue;
        }
        for t in tokens {
            let mapped = match t.trim().to_ascii_lowercase().as_str() {
                "c" => Some("c"),
                "cpp" | "c++" => Some("cpp"),
                "rust" => Some("rust"),
                _ => None,
            };
            if let Some(lang) = mapped {
                if !langs.contains(&lang) {
                    langs.push(lang);
                }
            }
        }
    }
    langs
}

fn strip_makefile_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn parse_makefile_targets(raw: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut continued = false;

    for line in raw.lines() {
        let was_continued = continued;
        let no_comment = strip_makefile_comment(line).trim_end();
        continued = no_comment.ends_with('\\');
        if was_continued || line.starts_with('\t') || line.starts_with(' ') || no_comment.is_empty()
        {
            continue;
        }
        let Some((lhs, rhs)) = no_comment.split_once(':') else {
            continue;
        };
        // Exclude variable assignments: =, :=, ::=, :::=, ?=, +=, !=
        if lhs.contains('=') || rhs.trim_start_matches(':').starts_with('=') {
            continue;
        }
        for tok in lhs.split_whitespace() {
            if tok.is_empty() || tok.starts_with('.') || tok.contains('$') {
                continue;
            }
            push_unique(&mut targets, tok);
        }
    }
    targets
}

struct MakefileInfo {
    test_cmd: Option<String>,
    bench_cmd: Option<String>,
    built_test_bin: Option<String>,
}

fn parse_makefile_info(root: &Path) -> MakefileInfo {
    let mf = if root.join("Makefile").is_file() {
        root.join("Makefile")
    } else if root.join("GNUmakefile").is_file() {
        root.join("GNUmakefile")
    } else {
        return MakefileInfo {
            test_cmd: None,
            bench_cmd: None,
            built_test_bin: None,
        };
    };
    let Ok(raw) = fs::read_to_string(&mf) else {
        return MakefileInfo {
            test_cmd: None,
            bench_cmd: None,
            built_test_bin: None,
        };
    };

    let targets = parse_makefile_targets(&raw);
    let has_test = targets.iter().any(|t| t == "test");
    let has_check = targets.iter().any(|t| t == "check");
    let bench_cmd = if targets.iter().any(|t| t == "bench") {
        Some("make bench".to_string())
    } else if targets.iter().any(|t| t == "benchmark") {
        Some("make benchmark".to_string())
    } else {
        None
    };

    let mut built_test_bin: Option<String> = None;
    for line in raw.lines() {
        let trimmed = strip_makefile_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if built_test_bin.is_none() {
            let toks: Vec<&str> = trimmed.split_whitespace().collect();
            for win in toks.windows(2) {
                if win[0] == "-o" {
                    let candidate = win[1].trim_matches('"').trim_matches('\'');
                    let lower = candidate.to_ascii_lowercase();
                    if !candidate.starts_with('$')
                        && !candidate.contains('/')
                        && (lower.contains("test") || lower.contains("bench"))
                    {
                        built_test_bin = Some(format!("./{candidate}"));
                        break;
                    }
                }
            }
        }
    }

    let test_cmd = if has_test {
        Some("make test".to_string())
    } else if has_check {
        Some("make check".to_string())
    } else {
        built_test_bin.clone()
    };

    MakefileInfo {
        test_cmd,
        bench_cmd,
        built_test_bin,
    }
}

pub(crate) fn parse_makefile_test_target(root: &Path) -> (Option<String>, Option<String>) {
    let info = parse_makefile_info(root);
    (info.test_cmd, info.built_test_bin)
}

pub(crate) fn is_timing_benchmark_runner(cmd: &str) -> bool {
    let low = cmd.to_ascii_lowercase();
    low.contains("cargo bench")
        || (low.contains("go test") && low.contains("-bench"))
        || low.contains("pytest-benchmark")
        || low.contains("--benchmark-only")
}

fn shell_quote_arg(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\\\""))
}

/// Scans a repository and infers languages, build/test commands, and benchmark candidates.
pub fn discover_repo(path: Option<&str>) -> Result<DiscoverReport, String> {
    let start = match path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
    };
    let root = git::repo_root(&start)
        .unwrap_or_else(|_| fs::canonicalize(&start).unwrap_or(start.clone()));

    let mut languages = Vec::new();
    let mut build_system: Option<String> = None;
    let mut suggested_build_cmd: Option<String> = None;
    let mut suggested_test_cmd: Option<String> = None;
    let mut bench_candidates: Vec<BenchCandidate> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // 1. Rust (Cargo.toml)
    let cargo_toml = root.join("Cargo.toml");
    if cargo_toml.is_file() {
        push_unique(&mut languages, "rust");
        build_system = Some("cargo".to_string());
        suggested_build_cmd =
            Some("CARGO_PROFILE_RELEASE_DEBUG=true cargo build --release".to_string());
        suggested_test_cmd = Some("cargo test".to_string());

        let cargo_txt = fs::read_to_string(&cargo_toml).unwrap_or_default();
        let cargo_info = parse_cargo_toml(&cargo_txt);
        let pkg_name = cargo_info
            .package_name
            .clone()
            .or_else(|| cargo_info.bin_names.first().cloned());

        let uses_criterion = cargo_info.uses_criterion;
        let mut seen_bench_names = Vec::new();
        let mut seen_bench_sources = Vec::new();
        for (bench_name, opt_path) in &cargo_info.bench_targets {
            let source_rel = opt_path
                .as_deref()
                .map(|p| p.replace('\\', "/"))
                .unwrap_or_else(|| format!("benches/{bench_name}.rs"));
            let bench_path = source_rel
                .split('/')
                .filter(|s| !s.is_empty())
                .fold(root.clone(), |acc, p| acc.join(p));
            let bench_src = fs::read_to_string(&bench_path).unwrap_or_default();
            let is_criterion = bench_src.contains("criterion_main")
                || bench_src.contains("criterion::")
                || (uses_criterion && bench_src.contains("Criterion"));
            let cmd = if is_criterion {
                format!(
                    "cargo bench --bench {bench_name} -- --sample-size 10 --warm-up-time 0.1 --measurement-time 0.3 --noplot"
                )
            } else {
                format!("cargo bench --bench {bench_name}")
            };
            bench_candidates.push(BenchCandidate {
                cmd,
                kind: "cargo-bench".to_string(),
                source: source_rel.clone(),
                confidence: "high".to_string(),
            });
            seen_bench_names.push(bench_name.clone());
            seen_bench_sources.push(source_rel);
        }
        for bench_file in find_files_matching(&root, "benches", 1, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("rs")
        }) {
            if let Some(stem) = bench_file.file_stem().and_then(|s| s.to_str()) {
                let rel = rel_str(&root, &bench_file);
                if seen_bench_names.iter().any(|n| n == stem)
                    || seen_bench_sources.iter().any(|s| s == &rel)
                {
                    continue;
                }
                let bench_src = fs::read_to_string(&bench_file).unwrap_or_default();
                let is_criterion = bench_src.contains("criterion_main")
                    || bench_src.contains("criterion::")
                    || (uses_criterion && bench_src.contains("Criterion"));
                let cmd = if is_criterion {
                    format!(
                        "cargo bench --bench {stem} -- --sample-size 10 --warm-up-time 0.1 --measurement-time 0.3 --noplot"
                    )
                } else {
                    format!("cargo bench --bench {stem}")
                };
                bench_candidates.push(BenchCandidate {
                    cmd,
                    kind: "cargo-bench".to_string(),
                    source: rel,
                    confidence: "high".to_string(),
                });
            }
        }
        if root.join("src").join("main.rs").is_file() {
            if let Some(name) = pkg_name {
                bench_candidates.push(BenchCandidate {
                    cmd: format!("./target/release/{name} --help"),
                    kind: "rust-binary".to_string(),
                    source: "src/main.rs".to_string(),
                    confidence: "low".to_string(),
                });
                notes.push(format!(
                    "Replace '--help' with a real workload input for ./target/release/{name} (>= 30 ms wall time)."
                ));
            }
        }
    }

    // 2. C / C++ / Native (CMakeLists.txt, meson.build, or Makefile)
    let cmake_lists = root.join("CMakeLists.txt");
    let meson_build = root.join("meson.build");
    if cmake_lists.is_file() {
        push_unique(&mut languages, "cpp");
        if build_system.is_none() {
            build_system = Some("cmake".to_string());
        }
        let build_dir = [
            (&["build"][..], "build"),
            (&["out", "build"][..], "out/build"),
            (&["cmake-build-release"][..], "cmake-build-release"),
        ]
        .into_iter()
        .find(|(parts, _)| {
            parts
                .iter()
                .fold(root.clone(), |acc, p| acc.join(p))
                .is_dir()
        })
        .map(|(_, label)| label);
        if let Some(bd) = build_dir {
            if suggested_build_cmd.is_none() {
                suggested_build_cmd = Some(format!("cmake --build {bd} --parallel"));
            }
            if suggested_test_cmd.is_none() {
                suggested_test_cmd = Some(format!("ctest --test-dir {bd} --output-on-failure"));
            }
        } else {
            if suggested_build_cmd.is_none() {
                suggested_build_cmd = Some(
                    "cmake -B build -DCMAKE_BUILD_TYPE=RelWithDebInfo && cmake --build build --parallel"
                        .to_string(),
                );
            }
            if suggested_test_cmd.is_none() {
                suggested_test_cmd = Some("ctest --test-dir build --output-on-failure".to_string());
            }
        }
        notes.push(
            "Build C/C++ with -DCMAKE_BUILD_TYPE=RelWithDebInfo so oa profile resolves ELF file:line hotspots and pahole DWARF struct padding."
                .to_string(),
        );
    } else if meson_build.is_file() {
        let meson_raw = fs::read_to_string(&meson_build).unwrap_or_default();
        let mut meson_langs = parse_meson_project_languages(&meson_raw);
        let has_cpp = !find_files_matching(&root, "", 2, |p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("cpp" | "cc" | "cxx" | "hpp" | "hh")
            )
        })
        .is_empty();
        let has_c = !find_files_matching(&root, "", 2, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("c")
        })
        .is_empty();
        let has_rs = !find_files_matching(&root, "", 2, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("rs")
        })
        .is_empty();
        if has_cpp && !meson_langs.contains(&"cpp") {
            meson_langs.push("cpp");
        }
        if has_c && !meson_langs.contains(&"c") {
            meson_langs.push("c");
        }
        if has_rs && !meson_langs.contains(&"rust") {
            meson_langs.push("rust");
        }
        if meson_langs.is_empty() {
            meson_langs.push("c");
        }
        for lang in meson_langs {
            push_unique(&mut languages, lang);
        }
        if build_system.is_none() {
            build_system = Some("meson".to_string());
        }
        let build_dir = ["builddir", "build", "_build"]
            .into_iter()
            .find(|d| root.join(d).is_dir());
        if let Some(bd) = build_dir {
            if suggested_build_cmd.is_none() {
                suggested_build_cmd = Some(format!("meson compile -C {bd}"));
            }
            if suggested_test_cmd.is_none() {
                suggested_test_cmd = Some(format!("meson test -C {bd} --print-errorlogs"));
            }
        } else {
            if suggested_build_cmd.is_none() {
                suggested_build_cmd = Some(
                    "meson setup builddir --buildtype=debugoptimized && meson compile -C builddir"
                        .to_string(),
                );
            }
            if suggested_test_cmd.is_none() {
                suggested_test_cmd = Some("meson test -C builddir --print-errorlogs".to_string());
            }
        }
        notes.push(
            "Build Meson targets with --buildtype=debugoptimized so oa profile resolves file:line hotspots and DWARF struct padding."
                .to_string(),
        );
    } else if (root.join("Makefile").is_file() || root.join("GNUmakefile").is_file())
        && build_system.is_none()
    {
        build_system = Some("make".to_string());
        suggested_build_cmd = Some("make -j".to_string());

        let has_cpp = !find_files_matching(&root, "", 2, |p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("cpp" | "cc" | "cxx" | "hpp" | "hh")
            )
        })
        .is_empty();
        let has_c = !find_files_matching(&root, "", 2, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("c")
        })
        .is_empty();
        if has_cpp {
            push_unique(&mut languages, "cpp");
        }
        if has_c {
            push_unique(&mut languages, "c");
        }

        let mf_info = parse_makefile_info(&root);
        if let Some(tcmd) = mf_info.test_cmd {
            suggested_test_cmd = Some(tcmd);
        }
        if let Some(bcmd) = mf_info.bench_cmd {
            bench_candidates.push(BenchCandidate {
                cmd: bcmd,
                kind: "make-bench".to_string(),
                source: "Makefile".to_string(),
                confidence: "high".to_string(),
            });
        }
        if let Some(bin_cmd) = mf_info.built_test_bin {
            bench_candidates.push(BenchCandidate {
                cmd: bin_cmd,
                kind: "make-test-bin".to_string(),
                source: "Makefile".to_string(),
                confidence: "medium".to_string(),
            });
        }
    }

    // 3. Go (go.mod)
    if root.join("go.mod").is_file() {
        push_unique(&mut languages, "go");
        if build_system.is_none() {
            build_system = Some("go".to_string());
        }
        if suggested_test_cmd.is_none() {
            suggested_test_cmd = Some("go test ./...".to_string());
        }
        let go_tests = find_files_matching(&root, "", 2, |p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with("_test.go"))
                .unwrap_or(false)
        });
        for tf in go_tests {
            if let Ok(txt) = fs::read_to_string(&tf) {
                if txt.contains("func Benchmark") {
                    bench_candidates.push(BenchCandidate {
                        cmd: "go test -bench=. -benchmem -run=^$ ./...".to_string(),
                        kind: "go-bench".to_string(),
                        source: rel_str(&root, &tf),
                        confidence: "high".to_string(),
                    });
                    break;
                }
            }
        }
    }

    // 4. Node.js / TypeScript (package.json)
    let pkg_json = root.join("package.json");
    if pkg_json.is_file() {
        let is_ts = root.join("tsconfig.json").is_file();
        push_unique(
            &mut languages,
            if is_ts { "typescript" } else { "javascript" },
        );
        if build_system.is_none() {
            build_system = Some("npm".to_string());
        }
        if let Ok(raw) = fs::read_to_string(&pkg_json) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(scripts) = val.get("scripts").and_then(|s| s.as_object()) {
                    if suggested_build_cmd.is_none() && scripts.contains_key("build") {
                        suggested_build_cmd = Some("npm run build".to_string());
                    }
                    if suggested_test_cmd.is_none() && scripts.contains_key("test") {
                        suggested_test_cmd = Some("npm test".to_string());
                    }
                    for key in ["bench", "benchmark", "perf"] {
                        if scripts.contains_key(key) {
                            bench_candidates.push(BenchCandidate {
                                cmd: format!("npm run {key}"),
                                kind: "npm-script".to_string(),
                                source: format!("package.json#scripts.{key}"),
                                confidence: "high".to_string(),
                            });
                        }
                    }
                }
            }
        }
        for js_bench in find_files_matching(&root, "", 2, |p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            (name.ends_with(".js") || name.ends_with(".mjs"))
                && (name.contains("bench") || name.contains("perf"))
        }) {
            let rel = rel_str(&root, &js_bench);
            bench_candidates.push(BenchCandidate {
                cmd: format!("node {rel}"),
                kind: "node-script".to_string(),
                source: rel,
                confidence: "medium".to_string(),
            });
        }
    }

    // 5. Python (pyproject.toml, setup.py, pytest, or bench/tools scripts)
    let has_py_manifest = root.join("pyproject.toml").is_file()
        || root.join("setup.py").is_file()
        || root.join("pytest.ini").is_file()
        || root.join("requirements.txt").is_file();
    let py_benches = find_files_matching(&root, "", 2, |p| {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        name.ends_with(".py") && (name.starts_with("bench") || name.contains("_bench"))
    });
    let py_tools = find_files_matching(&root, "tools", 1, |p| {
        p.extension().and_then(|e| e.to_str()) == Some("py")
    });
    let py_test_files = find_files_matching(&root, "", 2, is_python_test_file);
    let has_py_tests = root.join("tests").is_dir()
        || root.join("test").is_dir()
        || root.join("pytest.ini").is_file()
        || !py_test_files.is_empty();
    let has_py_files = has_py_manifest
        || !py_benches.is_empty()
        || !py_tools.is_empty()
        || !py_test_files.is_empty()
        || !find_files_matching(&root, "", 1, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("py")
        })
        .is_empty();

    if has_py_files {
        push_unique(&mut languages, "python");
        if build_system.is_none() && has_py_manifest {
            build_system = Some("python".to_string());
        }
        if suggested_test_cmd.is_none() && has_py_tests {
            let (cmd, note) = select_python_test_cmd(
                &root,
                find_local_pytest(&root),
                has_py_tests,
                &py_test_files,
            );
            if let Some(tcmd) = cmd {
                suggested_test_cmd = Some(tcmd);
            }
            if let Some(n) = note {
                notes.push(n);
            }
        }
        let py = detect_python_bin();
        for pb in py_benches {
            let rel = rel_str(&root, &pb);
            bench_candidates.push(BenchCandidate {
                cmd: format!("{py} {rel}"),
                kind: "python-bench".to_string(),
                source: rel,
                confidence: "high".to_string(),
            });
        }
        for pt in py_tools.into_iter().take(4) {
            let rel = rel_str(&root, &pt);
            bench_candidates.push(BenchCandidate {
                cmd: format!("{py} {rel}"),
                kind: "python-tool".to_string(),
                source: rel,
                confidence: "medium".to_string(),
            });
        }
    }

    // Sort candidates: high > medium > low.
    bench_candidates.sort_by_key(|c| match c.confidence.as_str() {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    });

    let primary_bench = bench_candidates
        .first()
        .map(|c| c.cmd.clone())
        .unwrap_or_else(|| "<BENCH_CMD>".to_string());

    let mut init_parts = vec![
        "oa init".to_string(),
        format!("--bench {}", shell_quote_arg(&primary_bench)),
        "--metric pareto".to_string(),
    ];
    let mut run_parts = vec![
        "oa run".to_string(),
        format!("--bench {}", shell_quote_arg(&primary_bench)),
        "--metric pareto".to_string(),
    ];
    if let Some(ref b) = suggested_build_cmd {
        init_parts.push(format!("--build {}", shell_quote_arg(b)));
        run_parts.push(format!("--build {}", shell_quote_arg(b)));
    }
    if let Some(ref t) = suggested_test_cmd {
        init_parts.push(format!("--test {}", shell_quote_arg(t)));
        run_parts.push(format!("--test {}", shell_quote_arg(t)));
        if is_timing_benchmark_runner(&primary_bench) {
            init_parts.push(format!("--oracle {}", shell_quote_arg(t)));
        }
    }

    if bench_candidates.is_empty() {
        notes.push(
            "No benchmark script found automatically; pass a deterministic >= 30 ms workload via --bench."
                .to_string(),
        );
    }

    Ok(DiscoverReport {
        repo_root: root.to_string_lossy().to_string(),
        languages,
        build_system,
        suggested_build_cmd,
        suggested_test_cmd,
        bench_candidates,
        recommended_init_cmd: init_parts.join(" "),
        recommended_run_cmd: run_parts.join(" "),
        notes,
    })
}

/// Output format for `oa discover`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverFormat {
    Text,
    Json,
    Markdown,
    Csv,
}

impl DiscoverFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid --format '{other}' for discover: expected text, json, md, markdown, or csv"
            )),
        }
    }
}

fn md_table_cell(raw: &str) -> String {
    raw.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// Renders an `oa discover` report in human-readable plain text.
pub fn render_discover_text(rep: &DiscoverReport) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(out, "Discovered repository: {}", rep.repo_root);
    let _ = writeln!(out, "  Languages   : {}", rep.languages.join(", "));
    if let Some(ref bs) = rep.build_system {
        let _ = writeln!(out, "  Build system: {bs}");
    }
    if let Some(ref b) = rep.suggested_build_cmd {
        let _ = writeln!(out, "  Build cmd   : {b}");
    }
    if let Some(ref t) = rep.suggested_test_cmd {
        let _ = writeln!(out, "  Test cmd    : {t}");
    }
    if !rep.bench_candidates.is_empty() {
        out.push_str("  Bench candidates:\n");
        for c in &rep.bench_candidates {
            let _ = writeln!(
                out,
                "    - [{}] {}  ({} from {})",
                c.confidence, c.cmd, c.kind, c.source
            );
        }
    }
    let _ = writeln!(out, "  Init cmd    : {}", rep.recommended_init_cmd);
    let _ = writeln!(out, "  Auto run    : {}", rep.recommended_run_cmd);
    for n in &rep.notes {
        let _ = writeln!(out, "  Note: {n}");
    }
    out
}

/// Renders an `oa discover` report as GitHub-Flavored Markdown.
pub fn render_discover_markdown(rep: &DiscoverReport) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("### oa discover\n\n");
    let _ = writeln!(
        out,
        "- Repository: {}",
        format_md_code_span(&rep.repo_root, false)
    );
    let langs = if rep.languages.is_empty() {
        "none".to_string()
    } else {
        rep.languages.join(", ")
    };
    let _ = writeln!(out, "- Languages: `{}`", md_table_cell(&langs));
    if let Some(ref bs) = rep.build_system {
        let _ = writeln!(out, "- Build system: {}", format_md_code_span(bs, false));
    }
    if let Some(ref b) = rep.suggested_build_cmd {
        let _ = writeln!(out, "- Build cmd: {}", format_md_code_span(b, false));
    }
    if let Some(ref t) = rep.suggested_test_cmd {
        let _ = writeln!(out, "- Test cmd: {}", format_md_code_span(t, false));
    }
    let _ = writeln!(
        out,
        "- Init cmd: {}",
        format_md_code_span(&rep.recommended_init_cmd, false)
    );
    let _ = writeln!(
        out,
        "- Auto run: {}",
        format_md_code_span(&rep.recommended_run_cmd, false)
    );

    if !rep.bench_candidates.is_empty() {
        out.push_str("\n#### Benchmark Candidates\n\n| Confidence | Command | Kind | Source |\n| --- | --- | --- | --- |\n");
        for c in &rep.bench_candidates {
            let _ = writeln!(
                out,
                "| `{}` | {} | `{}` | {} |",
                md_table_cell(&c.confidence),
                format_md_code_span(&c.cmd, true),
                md_table_cell(&c.kind),
                format_md_code_span(&c.source, true)
            );
        }
    }
    if !rep.notes.is_empty() {
        out.push_str("\n#### Notes\n\n");
        for n in &rep.notes {
            let _ = writeln!(out, "- {}", md_table_cell(n));
        }
    }
    out
}

/// Renders an `oa discover` report as strict RFC 4180 CSV (`repo_root,languages,build_system,confidence,kind,source,cmd,suggested_build_cmd,suggested_test_cmd,recommended_init_cmd,recommended_run_cmd`).
pub fn render_discover_csv(rep: &DiscoverReport) -> String {
    let mut out = String::with_capacity(512);
    out.push_str(
        "repo_root,languages,build_system,confidence,kind,source,cmd,suggested_build_cmd,suggested_test_cmd,recommended_init_cmd,recommended_run_cmd\n",
    );
    let langs = rep.languages.join(";");
    let bs = rep.build_system.as_deref().unwrap_or("");
    let bcmd = rep.suggested_build_cmd.as_deref().unwrap_or("");
    let tcmd = rep.suggested_test_cmd.as_deref().unwrap_or("");

    if rep.bench_candidates.is_empty() {
        let _ = writeln!(
            out,
            "{},{},{},,,,,{},{},{},{}",
            escape_csv_field(&rep.repo_root),
            escape_csv_field(&langs),
            escape_csv_field(bs),
            escape_csv_field(bcmd),
            escape_csv_field(tcmd),
            escape_csv_field(&rep.recommended_init_cmd),
            escape_csv_field(&rep.recommended_run_cmd),
        );
    } else {
        for c in &rep.bench_candidates {
            let _ = writeln!(
                out,
                "{},{},{},{},{},{},{},{},{},{},{}",
                escape_csv_field(&rep.repo_root),
                escape_csv_field(&langs),
                escape_csv_field(bs),
                escape_csv_field(&c.confidence),
                escape_csv_field(&c.kind),
                escape_csv_field(&c.source),
                escape_csv_field(&c.cmd),
                escape_csv_field(bcmd),
                escape_csv_field(tcmd),
                escape_csv_field(&rep.recommended_init_cmd),
                escape_csv_field(&rep.recommended_run_cmd),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempRepoDir {
        path: PathBuf,
    }

    impl TempRepoDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oa_discover_test_{label}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp repo dir");
            Self { path }
        }

        fn join(&self, parts: &[&str]) -> PathBuf {
            parts.iter().fold(self.path.clone(), |acc, p| acc.join(p))
        }

        fn write(&self, parts: &[&str], content: &str) {
            let full = self.join(parts);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, content).expect("write fixture file");
        }

        fn path_str(&self) -> String {
            self.path.to_string_lossy().to_string()
        }
    }

    impl Drop for TempRepoDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn discovers_meson_c_cpp_and_rust_projects() {
        // 1. Fresh Meson C repo without pre-existing builddir.
        let c_repo = TempRepoDir::new("meson_c");
        c_repo.write(
            &["meson.build"],
            "# demo meson build\nproject('fast_c', 'c', version: '0.1.0')\nexecutable('app', 'src/main.c')\n",
        );
        c_repo.write(&["src", "main.c"], "int main(void) { return 0; }\n");

        let rep = discover_repo(Some(&c_repo.path_str())).expect("discover meson c");
        assert_eq!(rep.build_system.as_deref(), Some("meson"));
        assert_eq!(rep.languages, vec!["c"]);
        assert_eq!(
            rep.suggested_build_cmd.as_deref(),
            Some("meson setup builddir --buildtype=debugoptimized && meson compile -C builddir")
        );
        assert_eq!(
            rep.suggested_test_cmd.as_deref(),
            Some("meson test -C builddir --print-errorlogs")
        );

        let bg = crate::benchgen::generate_benchmark(crate::benchgen::BenchGenParams {
            path: Some(c_repo.path_str()),
            target_ms: Some(50),
            out_path: None,
            force: true,
            skip_verify: true,
        })
        .expect("benchgen routes meson repo cleanly");
        assert_eq!(bg.strategy, "cpp:meson-test");
        assert_eq!(bg.bench_cmd, "meson test -C builddir --print-errorlogs");

        // 2. Meson C++ repo with existing build/ dir and misleading project name 'rust'.
        let cpp_repo = TempRepoDir::new("meson_cpp");
        cpp_repo.write(
            &["meson.build"],
            "project('rust', ['cpp'], default_options: ['cpp_std=c++20'])\n",
        );
        cpp_repo.write(&["src", "engine.cpp"], "int main() { return 0; }\n");
        fs::create_dir_all(cpp_repo.join(&["build"])).unwrap();

        let cpp_rep = discover_repo(Some(&cpp_repo.path_str())).expect("discover meson cpp");
        assert_eq!(cpp_rep.build_system.as_deref(), Some("meson"));
        assert_eq!(cpp_rep.languages, vec!["cpp"]);
        assert_eq!(
            cpp_rep.suggested_build_cmd.as_deref(),
            Some("meson compile -C build")
        );
        assert_eq!(
            cpp_rep.suggested_test_cmd.as_deref(),
            Some("meson test -C build --print-errorlogs")
        );

        // 3. Meson Rust repo without Cargo.toml.
        let rs_repo = TempRepoDir::new("meson_rust");
        rs_repo.write(
            &["meson.build"],
            "project('meson_rs', 'rust', version: '1.0')\n",
        );
        rs_repo.write(&["src", "lib.rs"], "pub fn answer() -> i32 { 42 }\n");

        let rs_rep = discover_repo(Some(&rs_repo.path_str())).expect("discover meson rust");
        assert_eq!(rs_rep.build_system.as_deref(), Some("meson"));
        assert_eq!(rs_rep.languages, vec!["rust"]);
        assert_eq!(
            rs_rep.suggested_test_cmd.as_deref(),
            Some("meson test -C builddir --print-errorlogs")
        );
    }

    #[test]
    fn parses_cargo_toml_with_inline_comments_and_sections() {
        let raw = "\
# [package]
# name = \"commented-out\"
[lib] # library section before package
name = \"internal_lib\" # should not override package name

[package] # crate metadata
name = \"fast-cli\" # primary binary name
version = '0.2.0' # version

[dev-dependencies] # benchmark deps
# criterion = \"0.5\"
criterion = { version = \"0.5\", features = [\"html_reports\"] } # active criterion

[[bench]] # microbenchmarks
name = \"hot_parse\" # bench target name
path = \"benches/custom_parse.rs\" # custom path
harness = false
";
        let info = parse_cargo_toml(raw);
        assert_eq!(info.package_name.as_deref(), Some("fast-cli"));
        assert!(info.uses_criterion);
        assert_eq!(
            info.bench_targets,
            vec![(
                "hot_parse".to_string(),
                Some("benches/custom_parse.rs".to_string())
            )]
        );

        // Commented-out criterion dependency must not set uses_criterion.
        let commented_only = "\
[package]
name = 'plain-tool' # comment with \"quotes\"

[dev-dependencies]
# criterion = \"0.5\"
";
        let info2 = parse_cargo_toml(commented_only);
        assert_eq!(info2.package_name.as_deref(), Some("plain-tool"));
        assert!(!info2.uses_criterion);

        // End-to-end discover_repo on a Cargo repo with inline comments.
        let repo = TempRepoDir::new("cargo_comments");
        repo.write(&["Cargo.toml"], raw);
        repo.write(&["src", "main.rs"], "fn main() {}\n");
        repo.write(
            &["benches", "custom_parse.rs"],
            "use criterion::Criterion;\nfn main() {}\n",
        );

        let disc = discover_repo(Some(&repo.path_str())).expect("discover cargo");
        assert_eq!(disc.build_system.as_deref(), Some("cargo"));
        assert!(disc.languages.contains(&"rust".to_string()));
        assert!(
            disc.bench_candidates
                .iter()
                .any(|c| c.cmd.contains("cargo bench --bench hot_parse")
                    && c.cmd.contains("--sample-size 10")
                    && c.source == "benches/custom_parse.rs"),
            "expected criterion bench candidate, got {:?}",
            disc.bench_candidates
        );
        assert!(
            disc.bench_candidates
                .iter()
                .any(|c| c.cmd == "./target/release/fast-cli --help"),
            "expected clean binary name without inline comment, got {:?}",
            disc.bench_candidates
        );
    }

    #[test]
    fn makefile_distinguishes_variable_assignments_from_real_targets() {
        let vars_only = "\
# test: commented target
# bench: commented bench
test := 1
check ::= 2
bench :::= 3
bench ?= foo:bar
check += baz:qux
test = value:with:colons
export test := enabled
.PHONY: test check bench

all: app
app: main.c
\tcc -O2 -o app main.c
";
        let targets = parse_makefile_targets(vars_only);
        assert_eq!(targets, vec!["all", "app"]);

        let repo_vars = TempRepoDir::new("make_vars_only");
        repo_vars.write(&["Makefile"], vars_only);
        repo_vars.write(&["main.c"], "int main(void) { return 0; }\n");
        let rep_vars = discover_repo(Some(&repo_vars.path_str())).expect("discover make vars");
        assert_eq!(rep_vars.build_system.as_deref(), Some("make"));
        assert_eq!(rep_vars.languages, vec!["c"]);
        assert_eq!(rep_vars.suggested_test_cmd, None);
        assert!(
            rep_vars.bench_candidates.is_empty(),
            "variable assignments must not produce bench candidates: {:?}",
            rep_vars.bench_candidates
        );

        let real_rules = "\
test := 1
bench ?= default
.PHONY: all test bench

all: app
app: main.c
\tcc -O2 -o app main.c

test: app # run suite
\t./app --test

bench:: app
\t./app --bench
";
        let real_targets = parse_makefile_targets(real_rules);
        assert!(real_targets.contains(&"test".to_string()));
        assert!(real_targets.contains(&"bench".to_string()));

        let repo_real = TempRepoDir::new("make_real_targets");
        repo_real.write(&["Makefile"], real_rules);
        repo_real.write(&["main.c"], "int main(void) { return 0; }\n");
        let rep_real = discover_repo(Some(&repo_real.path_str())).expect("discover make real");
        assert_eq!(rep_real.suggested_test_cmd.as_deref(), Some("make test"));
        assert!(
            rep_real
                .bench_candidates
                .iter()
                .any(|c| c.cmd == "make bench" && c.confidence == "high"),
            "expected make bench candidate, got {:?}",
            rep_real.bench_candidates
        );
    }

    #[test]
    fn discovers_root_level_python_test_files_for_pytest_and_unittest() {
        // 1. Root-level test_*.py without tests/ subdir or pyproject.toml.
        let root_test = TempRepoDir::new("py_root_test_prefix");
        root_test.write(&["calc.py"], "def add(a, b):\n    return a + b\n");
        root_test.write(
            &["test_calc.py"],
            "import unittest\nfrom calc import add\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(1, 2), 3)\n",
        );

        let rep = discover_repo(Some(&root_test.path_str())).expect("discover root test_*.py");
        assert!(rep.languages.contains(&"python".to_string()));
        let tcmd = rep
            .suggested_test_cmd
            .as_deref()
            .expect("should discover test command for root test_*.py");
        assert!(
            tcmd.contains("pytest") || tcmd.contains("unittest discover"),
            "unexpected python test cmd: {tcmd}"
        );

        // Deterministic helper checks for both pytest present and unittest fallback.
        let files = find_files_matching(&root_test.path, "", 2, is_python_test_file);
        let (with_pytest, note1) =
            select_python_test_cmd(&root_test.path, Some("pytest".to_string()), true, &files);
        assert_eq!(with_pytest.as_deref(), Some("pytest -q"));
        assert!(note1.is_none());

        let (without_pytest, note2) = select_python_test_cmd(&root_test.path, None, true, &files);
        assert_eq!(
            without_pytest.as_deref(),
            Some(format!("{} -m unittest discover -q", detect_python_bin()).as_str())
        );
        assert!(note2.is_none());

        // 2. Root-level *_test.py (suffix style) with unittest.
        let suffix_test = TempRepoDir::new("py_root_test_suffix");
        suffix_test.write(&["parser.py"], "def parse(s):\n    return s.strip()\n");
        suffix_test.write(
            &["parser_test.py"],
            "import unittest\nclass P(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n",
        );

        let rep2 = discover_repo(Some(&suffix_test.path_str())).expect("discover root *_test.py");
        assert!(rep2.suggested_test_cmd.is_some());
        let suffix_files = find_files_matching(&suffix_test.path, "", 2, is_python_test_file);
        let (suffix_fallback, _) =
            select_python_test_cmd(&suffix_test.path, None, true, &suffix_files);
        assert_eq!(
            suffix_fallback.as_deref(),
            Some(
                format!(
                    "{} -m unittest discover -p \"*_test.py\" -q",
                    detect_python_bin()
                )
                .as_str()
            )
        );
    }

    #[test]
    fn discovers_multi_ecosystem_go_and_typescript_repo() {
        let repo = TempRepoDir::new("multi_eco");
        repo.write(&["go.mod"], "module example.com/multi\n\ngo 1.22\n");
        repo.write(
            &["hash_test.go"],
            "package multi\nimport \"testing\"\nfunc BenchmarkHash(b *testing.B) {}\n",
        );
        repo.write(
            &["package.json"],
            r#"{"name":"web","scripts":{"build":"tsc","test":"vitest","bench":"node bench.mjs"}}"#,
        );
        repo.write(&["tsconfig.json"], "{}\n");

        let rep = discover_repo(Some(&repo.path_str())).expect("discover multi-ecosystem");
        assert!(rep.languages.contains(&"go".to_string()));
        assert!(rep.languages.contains(&"typescript".to_string()));
        assert_eq!(rep.build_system.as_deref(), Some("go"));
        assert_eq!(rep.suggested_test_cmd.as_deref(), Some("go test ./..."));
        assert_eq!(rep.suggested_build_cmd.as_deref(), Some("npm run build"));
        assert!(rep
            .bench_candidates
            .iter()
            .any(|c| c.kind == "go-bench" && c.confidence == "high"));
        assert!(rep
            .bench_candidates
            .iter()
            .any(|c| c.cmd == "npm run bench" && c.confidence == "high"));
    }

    #[cfg(unix)]
    #[test]
    fn find_files_matching_ignores_directory_symlink_cycles() {
        use std::os::unix::fs::symlink;

        let repo = TempRepoDir::new("symlink_cycle");
        repo.write(&["src", "real_test.py"], "pass\n");
        let sub = repo.path.join("src");
        // Create a symlink pointing back to the repository root (cycle) and a symlinked subdir.
        symlink(&repo.path, sub.join("loop_to_root")).expect("create cyclic symlink");
        symlink(&sub, repo.path.join("benches")).expect("create symlinked benches dir");

        let found = find_files_matching(&repo.path, "", 8, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("py")
        });
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("real_test.py"));

        // Starting directly on a symlinked subdir must not traverse it.
        let via_symlink_subdir = find_files_matching(&repo.path, "benches", 4, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("py")
        });
        assert!(via_symlink_subdir.is_empty());
    }

    #[test]
    fn discover_format_renders_text_markdown_and_csv() {
        let repo = TempRepoDir::new("render_fmt");
        repo.write(
            &["Cargo.toml"],
            "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
        );
        repo.write(&["benches", "bench.py"], "print('ok')\n");
        let rep = discover_repo(Some(&repo.path_str())).expect("discover");

        assert_eq!(
            DiscoverFormat::parse_str("MD"),
            Ok(DiscoverFormat::Markdown)
        );
        assert_eq!(DiscoverFormat::parse_str("csv"), Ok(DiscoverFormat::Csv));
        assert!(DiscoverFormat::parse_str("yaml").is_err());

        let text = render_discover_text(&rep);
        assert!(text.contains("Discovered repository:"));

        let md = render_discover_markdown(&rep);
        assert!(md.contains("### oa discover"));
        assert!(md.contains("#### Benchmark Candidates"));

        let csv = render_discover_csv(&rep);
        assert!(csv.starts_with("repo_root,languages,build_system,"));
        assert!(csv.contains("rust"));
    }
}
