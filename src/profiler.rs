use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::runner::command_exists;
use crate::runner::run_command;

static PROF_SEQ: AtomicU64 = AtomicU64::new(0);

/// A single profiled hotspot mapped back to source location and snippet when available.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hotspot {
    pub function: String,
    pub file: String,
    pub line: usize,
    pub self_ms: f64,
    pub cum_ms: f64,
    pub self_pct: f64,
    pub cum_pct: f64,
    pub calls: u64,
    pub in_project: bool,
    pub snippet: Option<String>,
}

/// Top memory allocation site (Python `tracemalloc`, Node V8 `--heap-prof`, Go `pprof -alloc_space`, or Linux `perf page-faults`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllocSite {
    pub file: String,
    pub line: usize,
    pub size_kb: f64,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
}

/// Packable struct layout candidate detected via DWARF inspection (`pahole -P`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructPadding {
    pub name: String,
    pub current_bytes: u64,
    pub packed_bytes: u64,
    pub saved_bytes: u64,
    pub savings_pct: f64,
}

/// Optional Linux hardware performance counters from `perf stat`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareCounters {
    pub cycles: Option<u64>,
    pub instructions: Option<u64>,
    pub ipc: Option<f64>,
    pub branches: Option<u64>,
    pub branch_misses: Option<u64>,
    pub branch_miss_pct: Option<f64>,
    pub cache_references: Option<u64>,
    pub cache_misses: Option<u64>,
    pub cache_miss_pct: Option<f64>,
}

/// Structured, token-efficient hotspot dossier returned by `oa profile`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileReport {
    pub profiler: String,
    pub wall_ms: f64,
    pub user_ms: Option<f64>,
    pub sys_ms: Option<f64>,
    pub peak_rss_kb: Option<u64>,
    pub peak_alloc_kb: Option<f64>,
    pub bottleneck_class: String,
    pub diagnosis: String,
    pub counters: Option<HardwareCounters>,
    pub hotspots: Vec<Hotspot>,
    pub alloc_sites: Vec<AllocSite>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub struct_padding: Vec<StructPadding>,
    pub notes: Vec<String>,
}

/// Per-hotspot change between two profiles (`diff_from`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotspotDelta {
    pub function: String,
    pub file: String,
    pub before_self_ms: f64,
    pub after_self_ms: f64,
    pub delta_ms: f64,
    pub delta_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDiff {
    pub before_wall_ms: f64,
    pub after_wall_ms: f64,
    pub wall_delta_pct: f64,
    pub new_top_hotspot: Option<String>,
    pub changes: Vec<HotspotDelta>,
}

fn read_source_snippet(root: &Path, file: &str, line: usize, radius: usize) -> Option<String> {
    if line == 0 || file.is_empty() || file.starts_with('<') {
        return None;
    }
    let path = if Path::new(file).is_absolute() {
        Path::new(file).to_path_buf()
    } else {
        root.join(file)
    };
    let content = fs::read_to_string(path).ok()?;
    let lines: Vec<&str> = content.lines().collect();
    if line > lines.len() {
        return None;
    }
    let start = line.saturating_sub(radius + 1);
    let end = (line + radius).min(lines.len());
    let mut out = String::new();
    for (idx, text) in lines[start..end].iter().enumerate() {
        let lineno = start + idx + 1;
        let marker = if lineno == line { ">" } else { " " };
        out.push_str(&format!("{marker}{lineno:>5} | {text}\n"));
    }
    Some(out)
}

fn contains_unquoted_shell_operator_for(cmd: &str, windows_paths: bool) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if windows_paths {
                    let mut bs = 1usize;
                    while chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                        bs += 1;
                    }
                    if chars.peek() == Some(&'"') && bs % 2 == 1 {
                        let _ = chars.next();
                    }
                } else if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) {
                    let _ = chars.next();
                }
            }
            continue;
        }
        match c {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => {
                if !windows_paths || matches!(chars.peek(), Some('|' | ';' | '&' | '>' | '<' | '`'))
                {
                    let _ = chars.next();
                }
            }
            '|' | ';' | '&' | '>' | '<' | '`' => return true,
            '$' if chars.peek() == Some(&'(') => return true,
            _ => {}
        }
    }
    false
}

fn contains_unquoted_shell_operator(cmd: &str) -> bool {
    contains_unquoted_shell_operator_for(cmd, cfg!(windows))
}

fn split_shell_words_for(cmd: &str, windows_paths: bool) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if windows_paths {
                    let mut bs = 1usize;
                    while chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                        bs += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        for _ in 0..(bs / 2) {
                            cur.push('\\');
                        }
                        if bs % 2 == 1 {
                            cur.push(chars.next().unwrap());
                        }
                    } else {
                        for _ in 0..bs {
                            cur.push('\\');
                        }
                    }
                } else if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            '\\' => {
                in_token = true;
                if windows_paths {
                    cur.push('\\');
                } else if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '|' | ';' | '&' | '>' | '<' | '`' => return None,
            '$' if chars.peek() == Some(&'(') => return None,
            ch if ch.is_whitespace() => {
                if in_token {
                    words.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            _ => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if in_single || in_double {
        return None;
    }
    if in_token {
        words.push(cur);
    }
    Some(words)
}

fn split_shell_words(cmd: &str) -> Option<Vec<String>> {
    split_shell_words_for(cmd, cfg!(windows))
}

fn detect_python_invocation(cmd: &str) -> Option<(String, Vec<String>)> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || contains_unquoted_shell_operator(trimmed) {
        return None;
    }
    let tokens = split_shell_words(trimmed)?;
    if tokens.len() < 2 {
        return None;
    }
    let bin = Path::new(&tokens[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        bin.as_str(),
        "python" | "python3" | "python.exe" | "python3.exe"
    ) {
        return None;
    }
    // Skip simple boolean interpreter flags (-u, -O, -B, -E, -I, -s) before -c/-m/script.
    let mut idx = 1usize;
    while idx < tokens.len()
        && matches!(
            tokens[idx].as_str(),
            "-u" | "-O" | "-OO" | "-B" | "-E" | "-I" | "-s"
        )
    {
        idx += 1;
    }
    if idx >= tokens.len() {
        return None;
    }
    let rest = &tokens[idx..];
    if rest[0] == "-c" || rest[0] == "-m" {
        if rest.len() < 2 {
            return None;
        }
        return Some((tokens[0].clone(), rest.to_vec()));
    }
    if rest[0].starts_with('-') {
        return None;
    }
    Some((tokens[0].clone(), rest.to_vec()))
}

const PYTHON_PROFILE_HARNESS: &str = r#"
import cProfile, json, os, pstats, runpy, sys, time, tracemalloc

out_path = sys.argv[1]
project_root = os.path.realpath(sys.argv[2])
project_root_norm = os.path.normcase(project_root)
project_prefix = project_root_norm if project_root_norm.endswith(os.sep) else project_root_norm + os.sep
target_args = sys.argv[3:]

def _is_in_project(path):
    if not path or path.startswith("<"):
        return False
    norm = os.path.normcase(path)
    return norm == project_root_norm or norm.startswith(project_prefix)

tracemalloc.start()
pr = cProfile.Profile()
t0 = time.perf_counter()
exit_code = 0
pr.enable()
try:
    if target_args[0] == "-c":
        code_str = target_args[1]
        sys.argv = ["-c"] + target_args[2:]
        if project_root not in sys.path:
            sys.path.insert(0, project_root)
        ns = {"__name__": "__main__", "__file__": "<string>"}
        exec(compile(code_str, "<string>", "exec"), ns)
    elif target_args[0] == "-m":
        mod = target_args[1]
        sys.argv = [mod] + target_args[2:]
        runpy.run_module(mod, run_name="__main__", alter_sys=True)
    else:
        script = target_args[0]
        sys.argv = target_args
        sys.path.insert(0, os.path.dirname(os.path.realpath(script)))
        runpy.run_path(script, run_name="__main__")
except SystemExit as exc:
    code = exc.code
    if code is None:
        exit_code = 0
    elif isinstance(code, int):
        exit_code = code
    else:
        sys.stderr.write(str(code) + "\n")
        exit_code = 1
finally:
    pr.disable()
if exit_code != 0:
    sys.exit(exit_code)
wall_ms = (time.perf_counter() - t0) * 1000.0
curr_mem, peak_mem = tracemalloc.get_traced_memory()
snap = tracemalloc.take_snapshot()
tracemalloc.stop()

stats = pstats.Stats(pr)
total_tt = sum(v[2] for v in stats.stats.values()) or 1e-9
rows = []
for (filename, lineno, func), (cc, nc, tt, ct, callers) in stats.stats.items():
    real = os.path.realpath(filename) if filename and not filename.startswith("<") else filename
    in_proj = _is_in_project(real)
    display_file = os.path.relpath(real, project_root) if in_proj else filename
    rows.append({
        "function": func,
        "file": display_file,
        "line": lineno,
        "self_ms": round(tt * 1000.0, 3),
        "cum_ms": round(ct * 1000.0, 3),
        "self_pct": round((tt / total_tt) * 100.0, 2),
        "cum_pct": round((ct / total_tt) * 100.0, 2),
        "calls": nc,
        "in_project": in_proj,
    })
rows.sort(key=lambda r: (r["self_ms"], r["cum_ms"]), reverse=True)

allocs = []
for st in snap.statistics("lineno")[:10]:
    fr = st.traceback[0]
    real = os.path.realpath(fr.filename) if fr.filename and not fr.filename.startswith("<") else fr.filename
    in_proj = _is_in_project(real)
    display_file = os.path.relpath(real, project_root) if in_proj else fr.filename
    allocs.append({
        "file": display_file,
        "line": fr.lineno,
        "size_kb": round(st.size / 1024.0, 2),
        "count": st.count,
    })

peak_rss_kb = None
try:
    import resource
    r = resource.getrusage(resource.RUSAGE_SELF)
    peak_rss_kb = int(r.ru_maxrss // 1024) if sys.platform == "darwin" else int(r.ru_maxrss)
except Exception:
    peak_rss_kb = None

payload = {
    "wall_ms": round(wall_ms, 3),
    "peak_rss_kb": peak_rss_kb,
    "peak_alloc_kb": round(peak_mem / 1024.0, 2),
    "hotspots": rows[:15],
    "alloc_sites": allocs,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f)
"#;

#[derive(Deserialize)]
struct RawPyProfile {
    wall_ms: f64,
    #[serde(default)]
    peak_rss_kb: Option<u64>,
    peak_alloc_kb: f64,
    hotspots: Vec<RawPyHotspot>,
    alloc_sites: Vec<AllocSite>,
}

#[derive(Deserialize)]
struct RawPyHotspot {
    function: String,
    file: String,
    line: usize,
    self_ms: f64,
    cum_ms: f64,
    self_pct: f64,
    cum_pct: f64,
    calls: u64,
    in_project: bool,
}

fn profile_python(
    python_bin: &str,
    target_args: &[String],
    cwd: &Path,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_file =
        std::env::temp_dir().join(format!("oa_pyprof_{}_{}.json", std::process::id(), seq));

    let mut args = vec![
        "-c".to_string(),
        PYTHON_PROFILE_HARNESS.to_string(),
        out_file.to_string_lossy().to_string(),
        cwd.to_string_lossy().to_string(),
    ];
    args.extend(target_args.iter().cloned());

    let output = Command::new(python_bin)
        .args(&args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("failed to run Python profiler: {e}"))?;

    if !output.status.success() {
        let _ = fs::remove_file(&out_file);
        return Err(format!(
            "Python profiler exited {}: {}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }

    let raw_json = fs::read_to_string(&out_file)
        .map_err(|e| format!("failed to read Python profile output: {e}"))?;
    let _ = fs::remove_file(&out_file);

    let parsed: RawPyProfile = serde_json::from_str(&raw_json)
        .map_err(|e| format!("failed to parse Python profile JSON: {e}"))?;

    let mut hotspots = Vec::new();
    for h in parsed.hotspots.into_iter().take(top_k) {
        let snippet = if h.in_project && hotspots.len() < 5 {
            read_source_snippet(cwd, &h.file, h.line, 5)
        } else {
            None
        };
        hotspots.push(Hotspot {
            function: h.function,
            file: h.file,
            line: h.line,
            self_ms: h.self_ms,
            cum_ms: h.cum_ms,
            self_pct: h.self_pct,
            cum_pct: h.cum_pct,
            calls: h.calls,
            in_project: h.in_project,
            snippet,
        });
    }

    let (bottleneck_class, diagnosis) = classify_python_profile(&hotspots, parsed.peak_alloc_kb);

    Ok(ProfileReport {
        profiler: "python:cProfile+tracemalloc".to_string(),
        wall_ms: parsed.wall_ms,
        user_ms: None,
        sys_ms: None,
        peak_rss_kb: parsed.peak_rss_kb,
        peak_alloc_kb: Some(parsed.peak_alloc_kb),
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots,
        alloc_sites: parsed.alloc_sites,
        struct_padding: Vec::new(),
        notes: vec![
            "cProfile + tracemalloc add profiling overhead; use oa_evaluate for unbiased wall-time speedups."
                .to_string(),
        ],
    })
}

fn classify_python_profile(hotspots: &[Hotspot], peak_alloc_kb: f64) -> (String, String) {
    if let Some(top) = hotspots.first() {
        let lower_fn = top.function.to_ascii_lowercase();
        let lower_file = top.file.to_ascii_lowercase();
        if lower_file.contains("re/")
            || lower_fn.contains("compile")
            || lower_fn.contains("search")
            || lower_fn.contains("match")
        {
            return (
                "REGEX_BOUND".to_string(),
                format!(
                    "Top hotspot {} ({:.1}% self time, {} calls) is in regex matching/compilation; consider precompiling patterns or literal-anchored str.find prechecks.",
                    top.function, top.self_pct, top.calls
                ),
            );
        }
        if lower_fn.contains("read")
            || lower_fn.contains("stat")
            || lower_fn.contains("scandir")
            || lower_fn.contains("open")
        {
            return (
                "IO_BOUND".to_string(),
                format!(
                    "Top hotspot {} ({:.1}% self time, {} calls) is filesystem/I/O bound; reduce redundant walks or batch reads.",
                    top.function, top.self_pct, top.calls
                ),
            );
        }
        if top.calls > 50_000 && top.self_pct >= 20.0 {
            return (
                "CALL_OVERHEAD_BOUND".to_string(),
                format!(
                    "Top hotspot {} ({:.1}% self time across {} calls) is dominated by high call frequency; vectorize, hoist, or eliminate inner-loop calls.",
                    top.function, top.self_pct, top.calls
                ),
            );
        }
        if peak_alloc_kb > 64_000.0 {
            return (
                "ALLOC_PRESSURE".to_string(),
                format!(
                    "Peak traced allocations reached {:.1} MiB while {} accounts for {:.1}% self time; reduce temporary copies or stream iterators.",
                    peak_alloc_kb / 1024.0, top.function, top.self_pct
                ),
            );
        }
        return (
            "CPU_ALGORITHMIC".to_string(),
            format!(
                "Top hotspot {} at {}:{} accounts for {:.1}% self / {:.1}% cumulative time ({} calls).",
                top.function, top.file, top.line, top.self_pct, top.cum_pct, top.calls
            ),
        );
    }
    (
        "UNKNOWN".to_string(),
        "No significant Python hotspots captured.".to_string(),
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn normalize_perf_event(raw: &str) -> &str {
    let mut s = raw.trim();
    for prefix in ["cpu_core/", "cpu_atom/", "cpu/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash;
    }
    if let Some((before_colon, _)) = s.split_once(':') {
        s = before_colon;
    }
    s.trim()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn accumulate_counter(slot: &mut Option<u64>, value: u64) {
    *slot = Some(slot.unwrap_or(0).saturating_add(value));
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_perf_stat_csv(stderr: &str) -> Option<HardwareCounters> {
    let mut counters = HardwareCounters::default();
    let mut found_any = false;
    for line in stderr.lines() {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 {
            continue;
        }
        let raw_val = cols[0].trim();
        if raw_val.is_empty()
            || raw_val.eq_ignore_ascii_case("<not counted>")
            || raw_val.eq_ignore_ascii_case("<not supported>")
        {
            continue;
        }
        let Ok(v) = raw_val.parse::<u64>() else {
            continue;
        };
        let event = normalize_perf_event(cols[2]);
        match event {
            "cycles" | "cpu-cycles" => {
                accumulate_counter(&mut counters.cycles, v);
                found_any = true;
            }
            "instructions" => {
                accumulate_counter(&mut counters.instructions, v);
                found_any = true;
            }
            "branch-misses" => {
                accumulate_counter(&mut counters.branch_misses, v);
                found_any = true;
            }
            "branches" | "branch-instructions" => {
                accumulate_counter(&mut counters.branches, v);
                found_any = true;
            }
            "cache-misses" => {
                accumulate_counter(&mut counters.cache_misses, v);
                found_any = true;
            }
            "cache-references" => {
                accumulate_counter(&mut counters.cache_references, v);
                found_any = true;
            }
            _ => {}
        }
    }
    if !found_any {
        return None;
    }
    if let (Some(c), Some(i)) = (counters.cycles, counters.instructions) {
        if c > 0 {
            counters.ipc = Some((i as f64) / (c as f64));
        }
    }
    if let (Some(b), Some(bm)) = (counters.branches, counters.branch_misses) {
        if b > 0 {
            counters.branch_miss_pct = Some((bm as f64) * 100.0 / (b as f64));
        }
    }
    if let (Some(cr), Some(cm)) = (counters.cache_references, counters.cache_misses) {
        if cr > 0 {
            counters.cache_miss_pct = Some((cm as f64) * 100.0 / (cr as f64));
        }
    }
    Some(counters)
}

fn strip_perf_sym_prefix(raw: &str) -> String {
    let t = raw.trim();
    for prefix in ["[.] ", "[k] ", "[g] ", "[u] ", "[H] ", "[G] "] {
        if let Some(rest) = t.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    t.to_string()
}

fn parse_perf_srcline<'a>(
    srcline: &'a str,
    cwd: &Path,
    canon_cwd: &Path,
    file_cache: &mut HashMap<&'a str, (String, bool)>,
) -> Option<(String, usize, bool)> {
    let t = srcline.trim();
    if t.is_empty()
        || t == "-"
        || t.starts_with("??")
        || t.starts_with("[unknown]")
        || t.contains("+0x")
    {
        return None;
    }
    let (file_part, line_part) = t.rsplit_once(':')?;
    let trimmed_line = line_part.trim();
    let digit_end = trimmed_line
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let line_no = trimmed_line[..digit_end].parse::<usize>().ok()?;
    if line_no == 0 {
        return None;
    }

    let file_trimmed = file_part.trim();
    if file_trimmed.is_empty() {
        return None;
    }

    let (display_file, in_project) = file_cache.entry(file_trimmed).or_insert_with(|| {
        let p = Path::new(file_trimmed);
        if p.is_absolute() {
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            if let Ok(rel) = canon.strip_prefix(canon_cwd) {
                (rel.to_string_lossy().to_string(), true)
            } else {
                (file_trimmed.to_string(), false)
            }
        } else {
            let in_project = cwd.join(p).is_file();
            (file_trimmed.to_string(), in_project)
        }
    });
    Some((display_file.clone(), line_no, *in_project))
}

/// Parses `perf report --stdio --no-children -s dso,symbol,srcline --full-source-path -t '\t'`
/// (or standard whitespace `perf report`) into ranked `Hotspot` entries with source snippets.
pub fn parse_perf_report_srcline(
    raw: &str,
    wall_ms: f64,
    cwd: &Path,
    top_k: usize,
) -> Vec<Hotspot> {
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut file_cache: HashMap<&str, (String, bool)> = HashMap::new();
    let mut hotspots = Vec::with_capacity(top_k.min(64));
    let mut snippet_count = 0usize;

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }

        if line.contains('\t') {
            let mut cols = line.split('\t').map(str::trim);
            let (Some(col0), Some(col1), Some(col2)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let srcline = cols.next().unwrap_or("");
            if col0.ends_with('%') {
                if let Ok(pct) = col0.trim_end_matches('%').parse::<f64>() {
                    let sym = strip_perf_sym_prefix(col2);
                    let (file, line_no, in_project) =
                        parse_perf_srcline(srcline, cwd, &canon_cwd, &mut file_cache)
                            .unwrap_or_else(|| (col1.to_string(), 0, false));
                    let snippet = if in_project && line_no > 0 && snippet_count < 5 {
                        let s = read_source_snippet(cwd, &file, line_no, 5);
                        if s.is_some() {
                            snippet_count += 1;
                        }
                        s
                    } else {
                        None
                    };
                    hotspots.push(Hotspot {
                        function: sym,
                        file,
                        line: line_no,
                        self_ms: ((wall_ms * pct) / 100.0 * 1000.0).round() / 1000.0,
                        cum_ms: ((wall_ms * pct) / 100.0 * 1000.0).round() / 1000.0,
                        self_pct: pct,
                        cum_pct: pct,
                        calls: 0,
                        in_project,
                        snippet,
                    });
                    if hotspots.len() >= top_k {
                        break;
                    }
                }
            }
            continue;
        }

        let cols: Vec<&str> = t.split_whitespace().collect();
        if cols.len() >= 5 && cols[0].ends_with('%') {
            if let Ok(pct) = cols[0].trim_end_matches('%').parse::<f64>() {
                let dso = cols[2].to_string();
                let sym = strip_perf_sym_prefix(&cols[4..].join(" "));
                hotspots.push(Hotspot {
                    function: sym,
                    file: dso,
                    line: 0,
                    self_ms: ((wall_ms * pct) / 100.0 * 1000.0).round() / 1000.0,
                    cum_ms: ((wall_ms * pct) / 100.0 * 1000.0).round() / 1000.0,
                    self_pct: pct,
                    cum_pct: pct,
                    calls: 0,
                    in_project: false,
                    snippet: None,
                });
                if hotspots.len() >= top_k {
                    break;
                }
            }
        }
    }

    hotspots
}

/// Parses `perf report --stdio --no-children -n --show-total-period -s dso,symbol,srcline --full-source-path -t '\t'`
/// from a `page-faults` / `page-faults:u` capture into estimated RSS-growth `AllocSite` entries (4 KiB per fault).
pub fn parse_perf_page_faults(
    raw: &str,
    cwd: &Path,
    top_k: usize,
) -> (Option<f64>, Vec<AllocSite>) {
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut file_cache: HashMap<&str, (String, bool)> = HashMap::new();
    let mut agg: BTreeMap<(String, usize, String, bool), (u64, f64)> = BTreeMap::new();
    let mut total_kb = 0.0f64;

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || !line.contains('\t') {
            continue;
        }
        // Format: Overhead, Samples, Period, DSO, Symbol, Source:Line [, IPC]
        let mut cols = line.split('\t').map(str::trim);
        let (Some(col0), Some(_col1), Some(col2), Some(dso), Some(col4), Some(srcline)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            continue;
        };
        if !col0.ends_with('%') {
            continue;
        }
        let Ok(period) = col2.parse::<u64>() else {
            continue;
        };
        if period == 0 {
            continue;
        }
        if dso.starts_with("ld-linux") || dso.starts_with("ld-musl") {
            continue;
        }
        let sym = strip_perf_sym_prefix(col4);
        let (file, line_no, in_project) =
            parse_perf_srcline(srcline, cwd, &canon_cwd, &mut file_cache)
                .unwrap_or_else(|| (dso.to_string(), 0, false));
        let kb = (period as f64) * 4.0;
        total_kb += kb;
        let entry = agg
            .entry((file, line_no, sym, in_project))
            .or_insert((0, 0.0));
        entry.0 += period;
        entry.1 += kb;
    }

    let mut rows: Vec<(String, usize, String, bool, u64, f64)> = agg
        .into_iter()
        .map(|((file, line, sym, in_proj), (count, kb))| (file, line, sym, in_proj, count, kb))
        .collect();
    // Prefer in-project sites first when sizes are comparable, otherwise largest byte impact.
    rows.sort_unstable_by(|a, b| {
        b.5.total_cmp(&a.5)
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.cmp(&a.4))
    });

    let sites: Vec<AllocSite> = rows
        .into_iter()
        .take(top_k)
        .map(|(file, line, sym, _in_proj, count, kb)| AllocSite {
            file,
            line,
            size_kb: (kb * 100.0).round() / 100.0,
            count,
            function: if sym.is_empty() { None } else { Some(sym) },
        })
        .collect();

    let total = if total_kb > 0.0 {
        Some((total_kb * 100.0).round() / 100.0)
    } else {
        None
    };
    (total, sites)
}

/// Parses tab-separated `pahole -P <binary>` output (`<struct>\t<current>\t<packed>\t<saved>`)
/// to highlight structs that can shrink by reordering fields.
pub fn parse_pahole_packable(raw: &str, top_k: usize) -> Vec<StructPadding> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = t.split('\t').map(str::trim).collect();
        if cols.len() < 4 {
            continue;
        }
        let name = cols[0];
        if name.is_empty()
            || name.starts_with('_')
            || name.starts_with("std::")
            || name.starts_with("core::")
            || name.starts_with("alloc::")
            || name.starts_with("__")
            || matches!(name, "_IO_FILE" | "pthread_mutex_t" | "stat" | "sigaction")
        {
            continue;
        }
        let Ok(current_bytes) = cols[1].parse::<u64>() else {
            continue;
        };
        let Ok(packed_bytes) = cols[2].parse::<u64>() else {
            continue;
        };
        let Ok(saved_bytes) = cols[3].parse::<u64>() else {
            continue;
        };
        if current_bytes < 16 || saved_bytes < 8 || packed_bytes >= current_bytes {
            continue;
        }
        let savings_pct = ((saved_bytes as f64 / current_bytes as f64) * 1000.0).round() / 10.0;
        rows.push(StructPadding {
            name: name.to_string(),
            current_bytes,
            packed_bytes,
            saved_bytes,
            savings_pct,
        });
    }
    rows.sort_by(|a, b| {
        b.saved_bytes
            .cmp(&a.saved_bytes)
            .then_with(|| b.savings_pct.total_cmp(&a.savings_pct))
            .then_with(|| a.name.cmp(&b.name))
    });
    rows.truncate(top_k);
    rows
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn detect_local_elf_binary(cmd: &str, cwd: &Path) -> Option<std::path::PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || contains_unquoted_shell_operator(trimmed) {
        return None;
    }
    let tokens = split_shell_words(trimmed)?;
    for tok in &tokens {
        // Skip leading KEY=VAL env prefixes.
        if is_env_assignment(tok) {
            continue;
        }
        let candidate = if Path::new(tok).is_absolute() {
            std::path::PathBuf::from(tok)
        } else {
            cwd.join(tok)
        };
        if candidate.is_file() {
            if let Ok(mut f) = fs::File::open(&candidate) {
                use std::io::Read;
                let mut magic = [0u8; 4];
                if f.read_exact(&mut magic).is_ok() && magic == *b"\x7fELF" {
                    return Some(candidate);
                }
            }
        }
        break;
    }
    None
}

#[cfg(target_os = "linux")]
fn profile_linux_native(cmd: &str, cwd: &Path, top_k: usize) -> Result<ProfileReport, String> {
    let base = run_command(cmd, cwd, None, true)?;
    let mut notes = Vec::new();
    let mut counters = None;
    let mut hotspots = Vec::new();
    let mut alloc_sites = Vec::new();
    let mut peak_alloc_kb = None;
    let mut struct_padding = Vec::new();
    let mut profiler = "linux:rusage".to_string();

    if command_exists("perf") {
        let full_events =
            "cycles,instructions,branches,branch-misses,cache-references,cache-misses";
        let user_events =
            "cycles:u,instructions:u,branches:u,branch-misses:u,cache-references:u,cache-misses:u";

        let mut used_user_only = false;
        let mut parsed_counters = None;
        let mut saw_paranoid = false;

        for (events, is_user) in [(full_events, false), (user_events, true)] {
            if let Ok(out) = Command::new("perf")
                .args(["stat", "-x", ",", "-e", events, "--", "sh", "-c", cmd])
                .current_dir(cwd)
                .output()
            {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if let Some(parsed) = parse_perf_stat_csv(&stderr) {
                    parsed_counters = Some(parsed);
                    used_user_only = is_user;
                    break;
                }
                if stderr.contains("paranoid")
                    || stderr.contains("Access to performance monitoring")
                {
                    saw_paranoid = true;
                }
            }
        }

        if let Some(parsed) = parsed_counters {
            counters = Some(parsed);
            profiler = if used_user_only {
                notes.push(
                    "Used rootless user-space hardware counters (:u) because kernel.perf_event_paranoid restricts kernel samples."
                        .to_string(),
                );
                "linux:perf(user)".to_string()
            } else {
                "linux:perf".to_string()
            };

            let seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
            let perf_data =
                std::env::temp_dir().join(format!("oa_perf_{}_{}.data", std::process::id(), seq));
            let rec_event = if used_user_only { "cycles:u" } else { "cycles" };
            let rec = Command::new("perf")
                .args([
                    "record",
                    "-q",
                    "-e",
                    rec_event,
                    "-o",
                    &perf_data.to_string_lossy(),
                    "--",
                    "sh",
                    "-c",
                    cmd,
                ])
                .current_dir(cwd)
                .output();
            if matches!(rec, Ok(ref r) if r.status.success()) {
                let perf_path = perf_data.to_string_lossy().to_string();
                let arg_variants: [&[&str]; 3] = [
                    &[
                        "report",
                        "--stdio",
                        "--no-children",
                        "--percent-limit",
                        "1.0",
                        "-s",
                        "dso,symbol,srcline",
                        "--full-source-path",
                        "-t",
                        "\t",
                        "-i",
                        &perf_path,
                    ],
                    &[
                        "report",
                        "--stdio",
                        "--no-children",
                        "--percent-limit",
                        "1.0",
                        "-s",
                        "dso,symbol,srcline",
                        "-t",
                        "\t",
                        "-i",
                        &perf_path,
                    ],
                    &[
                        "report",
                        "--stdio",
                        "--no-children",
                        "--percent-limit",
                        "1.0",
                        "-i",
                        &perf_path,
                    ],
                ];
                for args in arg_variants {
                    if let Ok(rep) = Command::new("perf").args(args).current_dir(cwd).output() {
                        if rep.status.success() {
                            let rep_txt = String::from_utf8_lossy(&rep.stdout);
                            let parsed_hs =
                                parse_perf_report_srcline(&rep_txt, base.wall_ms, cwd, top_k);
                            if !parsed_hs.is_empty() {
                                hotspots = parsed_hs;
                                break;
                            }
                        }
                    }
                }
                if !hotspots.is_empty() && hotspots.iter().all(|h| h.line == 0) {
                    notes.push(
                        "Compile native targets with debug info (-g or CARGO_PROFILE_RELEASE_DEBUG=true) to resolve ELF source file:line snippets."
                            .to_string(),
                    );
                }
            }
            let _ = fs::remove_file(&perf_data);

            // Sample physical page-fault allocation sites (`page-faults[:u]`, 4 KiB per fault).
            let pf_seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
            let pf_data = std::env::temp_dir().join(format!(
                "oa_perf_pf_{}_{}.data",
                std::process::id(),
                pf_seq
            ));
            let pf_event = if used_user_only {
                "page-faults:u"
            } else {
                "page-faults"
            };
            let pf_rec = Command::new("perf")
                .args([
                    "record",
                    "-q",
                    "-e",
                    pf_event,
                    "-c",
                    "16",
                    "-o",
                    &pf_data.to_string_lossy(),
                    "--",
                    "sh",
                    "-c",
                    cmd,
                ])
                .current_dir(cwd)
                .output();
            if matches!(pf_rec, Ok(ref r) if r.status.success()) {
                let pf_path = pf_data.to_string_lossy().to_string();
                let pf_variants: [&[&str]; 2] = [
                    &[
                        "report",
                        "--stdio",
                        "--no-children",
                        "-n",
                        "--show-total-period",
                        "--percent-limit",
                        "0.5",
                        "-s",
                        "dso,symbol,srcline",
                        "--full-source-path",
                        "-t",
                        "\t",
                        "-i",
                        &pf_path,
                    ],
                    &[
                        "report",
                        "--stdio",
                        "--no-children",
                        "-n",
                        "--show-total-period",
                        "--percent-limit",
                        "0.5",
                        "-s",
                        "dso,symbol,srcline",
                        "-t",
                        "\t",
                        "-i",
                        &pf_path,
                    ],
                ];
                for args in pf_variants {
                    if let Ok(rep) = Command::new("perf").args(args).current_dir(cwd).output() {
                        if rep.status.success() {
                            let rep_txt = String::from_utf8_lossy(&rep.stdout);
                            let (tot_kb, sites) = parse_perf_page_faults(&rep_txt, cwd, top_k);
                            if !sites.is_empty() {
                                peak_alloc_kb = tot_kb;
                                alloc_sites = sites;
                                break;
                            }
                        }
                    }
                }
            }
            let _ = fs::remove_file(&pf_data);
        } else if saw_paranoid {
            notes.push(
                "Linux perf counters restricted by kernel.perf_event_paranoid; run 'sudo sysctl kernel.perf_event_paranoid=-1' to enable hardware IPC/cache profiling."
                    .to_string(),
            );
        }
    }

    if command_exists("pahole") {
        if let Some(elf_bin) = detect_local_elf_binary(cmd, cwd) {
            if let Ok(out) = Command::new("pahole")
                .args(["-P", &elf_bin.to_string_lossy()])
                .current_dir(cwd)
                .output()
            {
                if out.status.success() {
                    let txt = String::from_utf8_lossy(&out.stdout);
                    struct_padding = parse_pahole_packable(&txt, 8);
                    if !struct_padding.is_empty() {
                        notes.push(format!(
                            "pahole found {} packable DWARF struct(s) with >= 8 bytes of field padding.",
                            struct_padding.len()
                        ));
                    }
                }
            }
        }
    }

    let (bottleneck_class, diagnosis) =
        classify_native_profile(&base, counters.as_ref(), &hotspots);

    Ok(ProfileReport {
        profiler,
        wall_ms: base.wall_ms,
        user_ms: base.user_ms,
        sys_ms: base.sys_ms,
        peak_rss_kb: base.peak_rss_kb,
        peak_alloc_kb,
        bottleneck_class,
        diagnosis,
        counters,
        hotspots,
        alloc_sites,
        struct_padding,
        notes,
    })
}

fn classify_native_profile(
    outcome: &crate::runner::RunOutcome,
    counters: Option<&HardwareCounters>,
    hotspots: &[Hotspot],
) -> (String, String) {
    if let Some(c) = counters {
        if let Some(bm) = c.branch_miss_pct {
            if bm >= 5.0 {
                return (
                    "BRANCH_MISPREDICT_BOUND".to_string(),
                    format!(
                        "High branch miss rate ({bm:.2}%); consider branchless logic, lookup tables, or sorting inputs."
                    ),
                );
            }
        }
        if let (Some(ipc), Some(cm)) = (c.ipc, c.cache_miss_pct) {
            if ipc < 1.0 && cm >= 15.0 {
                return (
                    "MEMORY_CACHE_BOUND".to_string(),
                    format!(
                        "Low IPC ({ipc:.2}) with high cache miss rate ({cm:.1}%); focus on contiguous memory layouts, struct packing, and cache locality."
                    ),
                );
            }
        }
        if let Some(ipc) = c.ipc {
            let top_hint = hotspots
                .first()
                .map(|h| format!("; top symbol {} ({:.1}%)", h.function, h.self_pct))
                .unwrap_or_default();
            if ipc >= 2.0 {
                return (
                    "COMPUTE_BOUND".to_string(),
                    format!(
                        "High IPC ({ipc:.2}) indicates compute-bound execution{top_hint}; look for algorithmic reduction, SIMD, or hoisting invariant work."
                    ),
                );
            }
            return (
                "CPU_MIXED".to_string(),
                format!("Measured IPC {ipc:.2}{top_hint}."),
            );
        }
    }

    if let (Some(u), Some(s)) = (outcome.user_ms, outcome.sys_ms) {
        let total = (u + s).max(1e-6);
        if s / total > 0.35 {
            return (
                "SYSCALL_IO_BOUND".to_string(),
                format!(
                    "Kernel/sys CPU time is {:.1}% of CPU time ({s:.1} ms sys vs {u:.1} ms user); batch syscalls, buffer I/O, or reduce filesystem stats.",
                    (s / total) * 100.0
                ),
            );
        }
        if u + s < outcome.wall_ms * 0.5 && outcome.wall_ms > 50.0 {
            return (
                "IO_OR_WAIT_BOUND".to_string(),
                format!(
                    "Active CPU ({:.1} ms) is below half of wall time ({:.1} ms); workload is waiting on I/O, locks, or subprocesses.",
                    u + s,
                    outcome.wall_ms
                ),
            );
        }
    }

    let rss_note = outcome
        .peak_rss_kb
        .map(|kb| format!(" (peak RSS {kb} KiB)"))
        .unwrap_or_default();
    (
        "CPU_GENERAL".to_string(),
        format!("Wall time {:.2} ms{rss_note}.", outcome.wall_ms),
    )
}

fn is_disallowed_node_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-e" | "--eval"
            | "-p"
            | "--print"
            | "-c"
            | "--check"
            | "-i"
            | "--interactive"
            | "-v"
            | "--version"
            | "-h"
            | "--help"
            | "--v8-options"
            | "--prof-process"
            | "--completion-bash"
    ) || flag.starts_with("--eval=")
        || flag.starts_with("--print=")
}

fn is_node_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-r" | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "--env-file"
            | "--env-file-if-exists"
            | "-C"
            | "--conditions"
            | "--input-type"
            | "--redirect-warnings"
            | "--title"
            | "--max-old-space-size"
            | "--max-semi-space-size"
            | "--v8-pool-size"
            | "--diagnostic-dir"
    )
}

fn is_node_standalone_flag(flag: &str) -> bool {
    (flag.starts_with("--") && flag.contains('='))
        || flag.starts_with("--experimental-")
        || flag.starts_with("--no-")
        || flag.starts_with("--trace-")
        || flag.starts_with("--allow-")
        || matches!(
            flag,
            "--expose-gc"
                | "--enable-source-maps"
                | "--preserve-symlinks"
                | "--preserve-symlinks-main"
                | "--zero-fill-buffers"
                | "--throw-deprecation"
                | "--pending-deprecation"
                | "--jitless"
                | "--frozen-intrinsics"
                | "--use-openssl-ca"
                | "--use-bundled-ca"
                | "--harmony"
                | "--test"
        )
}

fn detect_node_invocation(cmd: &str) -> Option<(String, Vec<String>)> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || contains_unquoted_shell_operator(trimmed) {
        return None;
    }
    let tokens = split_shell_words(trimmed)?;
    if tokens.len() < 2 {
        return None;
    }
    let bin = Path::new(&tokens[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(bin.as_str(), "node" | "node.exe") {
        return None;
    }
    let mut idx = 1usize;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if is_disallowed_node_flag(tok) {
            return None;
        }
        if tok == "--" {
            idx += 1;
            break;
        }
        if is_node_value_flag(tok) {
            if idx + 1 >= tokens.len() {
                return None;
            }
            idx += 2;
            continue;
        }
        if is_node_standalone_flag(tok) {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return None;
        }
        break;
    }
    if idx >= tokens.len() {
        return None;
    }
    Some((tokens[0].clone(), tokens[1..].to_vec()))
}

#[derive(Deserialize)]
struct V8CallFrame {
    #[serde(rename = "functionName", default)]
    function_name: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "lineNumber", default)]
    line_number: i64,
}

#[derive(Deserialize)]
struct V8Node {
    id: u64,
    #[serde(rename = "callFrame")]
    call_frame: V8CallFrame,
    #[serde(default)]
    children: Vec<u64>,
}

#[derive(Deserialize)]
struct V8CpuProfile {
    #[serde(default)]
    nodes: Vec<V8Node>,
    #[serde(default)]
    samples: Vec<u64>,
    #[serde(rename = "timeDeltas", default)]
    time_deltas: Vec<i64>,
}

/// Parses a V8 `.cpuprofile` JSON payload (produced by `node --cpu-prof`) into a `ProfileReport`.
pub fn parse_v8_cpuprofile(
    raw_json: &str,
    wall_ms: f64,
    cwd: &Path,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let parsed: V8CpuProfile = serde_json::from_str(raw_json)
        .map_err(|e| format!("failed to parse V8 cpuprofile JSON: {e}"))?;

    let mut self_us_by_id: HashMap<u64, f64> = HashMap::with_capacity(parsed.nodes.len());
    for (idx, &sample_id) in parsed.samples.iter().enumerate() {
        let dt = parsed.time_deltas.get(idx).copied().unwrap_or(0).max(0) as f64;
        *self_us_by_id.entry(sample_id).or_insert(0.0) += dt;
    }

    let mut parent_of: HashMap<u64, u64> = HashMap::with_capacity(parsed.nodes.len());
    for n in &parsed.nodes {
        for &child in &n.children {
            parent_of.insert(child, n.id);
        }
    }

    let mut cum_us_by_id: HashMap<u64, f64> = HashMap::with_capacity(parsed.nodes.len());
    for (&nid, &self_us) in &self_us_by_id {
        let mut cur = Some(nid);
        let mut depth = 0usize;
        while let Some(id) = cur {
            *cum_us_by_id.entry(id).or_insert(0.0) += self_us;
            cur = parent_of.get(&id).copied();
            depth += 1;
            if depth > 256 {
                break;
            }
        }
    }

    let total_us: f64 = self_us_by_id.values().sum::<f64>().max(1.0);
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut url_cache: HashMap<&str, (String, bool)> = HashMap::new();

    let mut agg: BTreeMap<(String, String, usize, bool), (f64, f64)> = BTreeMap::new();
    for n in &parsed.nodes {
        let func_str = if n.call_frame.function_name.is_empty() {
            "(anonymous)"
        } else {
            n.call_frame.function_name.as_str()
        };
        if matches!(func_str, "(root)" | "(idle)" | "(program)") {
            continue;
        }
        let self_us = self_us_by_id.get(&n.id).copied().unwrap_or(0.0);
        let cum_us = cum_us_by_id.get(&n.id).copied().unwrap_or(0.0);
        if self_us <= 0.0 && cum_us <= 0.0 {
            continue;
        }

        let clean_url = n
            .call_frame
            .url
            .strip_prefix("file://")
            .unwrap_or(&n.call_frame.url);
        let (display_file, in_project) = if !clean_url.is_empty() && !clean_url.starts_with("node:")
        {
            let cached = url_cache.entry(clean_url).or_insert_with(|| {
                let p = Path::new(clean_url);
                let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                if let Ok(rel) = canon.strip_prefix(&canon_cwd) {
                    (rel.to_string_lossy().to_string(), true)
                } else {
                    (clean_url.to_string(), false)
                }
            });
            (cached.0.clone(), cached.1)
        } else {
            (clean_url.to_string(), false)
        };
        let line = if n.call_frame.line_number >= 0 {
            (n.call_frame.line_number + 1) as usize
        } else {
            0
        };

        let entry = agg
            .entry((func_str.to_string(), display_file, line, in_project))
            .or_insert((0.0, 0.0));
        entry.0 += self_us;
        entry.1 = entry.1.max(cum_us);
    }

    let mut rows: Vec<(String, String, usize, bool, f64, f64)> = agg
        .into_iter()
        .map(|((f, file, line, in_proj), (s, c))| (f, file, line, in_proj, s, c))
        .collect();
    rows.sort_unstable_by(|a, b| b.4.total_cmp(&a.4).then_with(|| b.5.total_cmp(&a.5)));

    let mut hotspots = Vec::new();
    for (func, file, line, in_project, self_us, cum_us) in rows.into_iter().take(top_k) {
        let snippet = if in_project && hotspots.len() < 5 {
            read_source_snippet(cwd, &file, line, 5)
        } else {
            None
        };
        hotspots.push(Hotspot {
            function: func,
            file,
            line,
            self_ms: (self_us / 1000.0 * 1000.0).round() / 1000.0,
            cum_ms: (cum_us / 1000.0 * 1000.0).round() / 1000.0,
            self_pct: ((self_us / total_us) * 10000.0).round() / 100.0,
            cum_pct: ((cum_us / total_us) * 10000.0).round() / 100.0,
            calls: 0,
            in_project,
            snippet,
        });
    }

    let (bottleneck_class, diagnosis) = if let Some(top) = hotspots.first() {
        let lower = top.function.to_ascii_lowercase();
        if lower.contains("gc") || lower.contains("garbage") {
            (
                "GC_OR_ALLOC_BOUND".to_string(),
                format!(
                    "Top V8 hotspot {} ({:.1}% self) indicates GC/allocation pressure; reuse buffers and avoid temporary object churn.",
                    top.function, top.self_pct
                ),
            )
        } else if lower.contains("json") || lower.contains("stringify") || lower.contains("parse") {
            (
                "SERIALIZATION_BOUND".to_string(),
                format!(
                    "Top V8 hotspot {} at {}:{} ({:.1}% self) is serialization/parsing bound.",
                    top.function, top.file, top.line, top.self_pct
                ),
            )
        } else {
            (
                "CPU_ALGORITHMIC".to_string(),
                format!(
                    "Top V8 hotspot {} at {}:{} accounts for {:.1}% self / {:.1}% cumulative time.",
                    top.function, top.file, top.line, top.self_pct, top.cum_pct
                ),
            )
        }
    } else {
        (
            "UNKNOWN".to_string(),
            "No significant V8 CPU samples captured.".to_string(),
        )
    };

    Ok(ProfileReport {
        profiler: "node:v8-cpu-prof".to_string(),
        wall_ms,
        user_ms: None,
        sys_ms: None,
        peak_rss_kb: None,
        peak_alloc_kb: None,
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots,
        alloc_sites: Vec::new(),
        struct_padding: Vec::new(),
        notes: vec![
            "Sampling profile via node --cpu-prof; use oa_evaluate for unbiased interleaved A/B timings."
                .to_string(),
        ],
    })
}

#[derive(Deserialize)]
struct V8HeapNode {
    #[serde(default)]
    id: u64,
    #[serde(rename = "callFrame")]
    call_frame: V8CallFrame,
    #[serde(rename = "selfSize", default)]
    self_size: u64,
    #[serde(default)]
    children: Vec<V8HeapNode>,
}

#[derive(Deserialize)]
struct V8HeapSample {
    #[serde(default)]
    size: u64,
    #[serde(rename = "nodeId", default)]
    node_id: u64,
}

#[derive(Deserialize)]
struct V8HeapProfile {
    head: V8HeapNode,
    #[serde(default)]
    samples: Vec<V8HeapSample>,
}

/// Parses a V8 `.heapprofile` JSON payload (produced by `node --heap-prof`) into total sampled KiB and ranked `AllocSite`s.
pub fn parse_v8_heapprofile(
    raw_json: &str,
    cwd: &Path,
    top_k: usize,
) -> Result<(f64, Vec<AllocSite>), String> {
    let parsed: V8HeapProfile = serde_json::from_str(raw_json)
        .map_err(|e| format!("failed to parse V8 heapprofile JSON: {e}"))?;
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    let mut sample_counts: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for s in &parsed.samples {
        let e = sample_counts.entry(s.node_id).or_insert((0, 0));
        e.0 += s.size;
        e.1 += 1;
    }

    let mut agg: BTreeMap<(String, usize, String), (u64, u64)> = BTreeMap::new();
    let mut stack: Vec<&V8HeapNode> = vec![&parsed.head];
    let mut total_bytes: u64 = 0;

    while let Some(node) = stack.pop() {
        for child in &node.children {
            stack.push(child);
        }
        let func = if node.call_frame.function_name.is_empty() {
            "(anonymous)".to_string()
        } else {
            node.call_frame.function_name.clone()
        };
        if matches!(func.as_str(), "(root)" | "(idle)" | "(program)") {
            continue;
        }
        let (samp_bytes, samp_cnt) = sample_counts.get(&node.id).copied().unwrap_or((0, 0));
        let bytes = node.self_size.max(samp_bytes);
        if bytes == 0 {
            continue;
        }
        total_bytes = total_bytes.saturating_add(bytes);
        let clean_url = node
            .call_frame
            .url
            .strip_prefix("file://")
            .unwrap_or(&node.call_frame.url);
        let display_file = if !clean_url.is_empty() && !clean_url.starts_with("node:") {
            let p = Path::new(clean_url);
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            if let Ok(rel) = canon.strip_prefix(&canon_cwd) {
                rel.to_string_lossy().to_string()
            } else {
                clean_url.to_string()
            }
        } else {
            clean_url.to_string()
        };
        let line = if node.call_frame.line_number >= 0 {
            (node.call_frame.line_number + 1) as usize
        } else {
            0
        };
        let count = samp_cnt.max(1);
        let entry = agg.entry((display_file, line, func)).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(bytes);
        entry.1 = entry.1.saturating_add(count);
    }

    let mut rows: Vec<(String, usize, String, u64, u64)> = agg
        .into_iter()
        .map(|((file, line, func), (bytes, count))| (file, line, func, bytes, count))
        .collect();
    rows.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.4.cmp(&a.4)));

    let sites: Vec<AllocSite> = rows
        .into_iter()
        .take(top_k)
        .map(|(file, line, func, bytes, count)| AllocSite {
            file,
            line,
            size_kb: ((bytes as f64 / 1024.0) * 100.0).round() / 100.0,
            count,
            function: Some(func),
        })
        .collect();

    let total_kb = ((total_bytes as f64 / 1024.0) * 100.0).round() / 100.0;
    Ok((total_kb, sites))
}

fn profile_node(
    node_bin: &str,
    target_args: &[String],
    cwd: &Path,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_dir = std::env::temp_dir().join(format!("oa_nodeprof_{}_{}", std::process::id(), seq));
    fs::create_dir_all(&out_dir).map_err(|e| format!("failed to create node profile dir: {e}"))?;
    let prof_name = "profile.cpuprofile";
    let heap_name = "profile.heapprofile";
    let prof_path = out_dir.join(prof_name);
    let heap_path = out_dir.join(heap_name);

    let mut args = vec![
        "--cpu-prof".to_string(),
        format!("--cpu-prof-dir={}", out_dir.to_string_lossy()),
        format!("--cpu-prof-name={prof_name}"),
        "--heap-prof".to_string(),
        format!("--heap-prof-dir={}", out_dir.to_string_lossy()),
        format!("--heap-prof-name={heap_name}"),
        "--heap-prof-interval=65536".to_string(),
    ];
    args.extend(target_args.iter().cloned());

    let t0 = std::time::Instant::now();
    let output = Command::new(node_bin)
        .args(&args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("failed to run Node.js profiler: {e}"))?;
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if !output.status.success() {
        let _ = fs::remove_dir_all(&out_dir);
        return Err(format!(
            "Node.js profiler exited {}: {}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }

    let raw_json = fs::read_to_string(&prof_path)
        .map_err(|e| format!("failed to read V8 cpuprofile output: {e}"))?;
    let raw_heap = fs::read_to_string(&heap_path).ok();
    let _ = fs::remove_dir_all(&out_dir);

    let mut report = parse_v8_cpuprofile(&raw_json, wall_ms, cwd, top_k)?;
    if let Some(heap_json) = raw_heap {
        if let Ok((alloc_kb, sites)) = parse_v8_heapprofile(&heap_json, cwd, top_k) {
            if !sites.is_empty() {
                report.profiler = "node:v8-cpu+heap-prof".to_string();
                report.peak_alloc_kb = Some(alloc_kb);
                report.alloc_sites = sites;
            }
        }
    }
    Ok(report)
}

fn detect_go_test_invocation(cmd: &str) -> Option<(String, Vec<String>)> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || contains_unquoted_shell_operator(trimmed) {
        return None;
    }
    let tokens = split_shell_words(trimmed)?;
    if tokens.len() < 2 {
        return None;
    }
    let base = Path::new(&tokens[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if (base == "go" || base == "go.exe") && tokens[1] == "test" {
        return Some((tokens[0].clone(), tokens[2..].to_vec()));
    }
    None
}

fn parse_pprof_duration_ms(token: &str) -> Option<f64> {
    let t = token.trim();
    if let Some(v) = t.strip_suffix("ms") {
        return v.parse::<f64>().ok();
    }
    if let Some(v) = t.strip_suffix("us").or_else(|| t.strip_suffix("µs")) {
        return v.parse::<f64>().ok().map(|x| x / 1000.0);
    }
    if let Some(v) = t.strip_suffix("ns") {
        return v.parse::<f64>().ok().map(|x| x / 1_000_000.0);
    }
    if let Some(v) = t.strip_suffix('s') {
        return v.parse::<f64>().ok().map(|x| x * 1000.0);
    }
    if t == "0" {
        return Some(0.0);
    }
    None
}

/// Parses `go tool pprof -top` text output into a structured `ProfileReport`.
pub fn parse_go_pprof_top(
    raw_text: &str,
    wall_ms: f64,
    cwd: &Path,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let mut hotspots = Vec::new();
    let mut in_table = false;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("flat") && trimmed.contains("cum%") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let Some(self_ms) = parse_pprof_duration_ms(cols[0]) else {
            continue;
        };
        let Some(self_pct) = cols[1].trim_end_matches('%').parse::<f64>().ok() else {
            continue;
        };
        let Some(cum_ms) = parse_pprof_duration_ms(cols[3]) else {
            continue;
        };
        let Some(cum_pct) = cols[4].trim_end_matches('%').parse::<f64>().ok() else {
            continue;
        };
        let rest = cols[5..].join(" ");
        let (function, file, line_no) = if let Some((func_part, loc_part)) = rest.rsplit_once(' ') {
            if loc_part.contains(".go") {
                let (f, ln) = match loc_part.rsplit_once(':') {
                    Some((fp, l)) => (fp.to_string(), l.parse::<usize>().unwrap_or(0)),
                    None => (loc_part.to_string(), 0),
                };
                (func_part.to_string(), f, ln)
            } else {
                (rest, String::new(), 0)
            }
        } else {
            (rest, String::new(), 0)
        };

        let in_project = !function.starts_with("runtime.")
            && !function.starts_with("syscall.")
            && !function.starts_with("internal/");
        let snippet = if in_project && !file.is_empty() && hotspots.len() < 5 {
            read_source_snippet(cwd, &file, line_no, 5)
        } else {
            None
        };

        hotspots.push(Hotspot {
            function,
            file,
            line: line_no,
            self_ms: (self_ms * 1000.0).round() / 1000.0,
            cum_ms: (cum_ms * 1000.0).round() / 1000.0,
            self_pct: (self_pct * 100.0).round() / 100.0,
            cum_pct: (cum_pct * 100.0).round() / 100.0,
            calls: 0,
            in_project,
            snippet,
        });
        if hotspots.len() >= top_k {
            break;
        }
    }

    let (bottleneck_class, diagnosis) = if let Some(top) = hotspots.first() {
        let lower = top.function.to_ascii_lowercase();
        if lower.contains("mallocgc") || lower.contains("gcbg") || lower.contains("runtime.gc") {
            (
                "GC_OR_ALLOC_BOUND".to_string(),
                format!(
                    "Top Go pprof hotspot {} ({:.1}% flat) indicates heap/GC pressure; preallocate slices or reuse buffers with sync.Pool.",
                    top.function, top.self_pct
                ),
            )
        } else if lower.contains("lock") || lower.contains("futex") || lower.contains("semacquire")
        {
            (
                "LOCK_CONTENTION".to_string(),
                format!(
                    "Top Go pprof hotspot {} ({:.1}% flat) indicates mutex/synchronization contention.",
                    top.function, top.self_pct
                ),
            )
        } else {
            (
                "CPU_ALGORITHMIC".to_string(),
                format!(
                    "Top Go pprof hotspot {} accounts for {:.1}% flat / {:.1}% cumulative CPU.",
                    top.function, top.self_pct, top.cum_pct
                ),
            )
        }
    } else {
        (
            "UNKNOWN".to_string(),
            "No Go pprof samples captured (benchmark may be too short; increase iterations)."
                .to_string(),
        )
    };

    Ok(ProfileReport {
        profiler: "go:pprof".to_string(),
        wall_ms,
        user_ms: None,
        sys_ms: None,
        peak_rss_kb: None,
        peak_alloc_kb: None,
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots,
        alloc_sites: Vec::new(),
        struct_padding: Vec::new(),
        notes: vec![
            "Sampling profile via `go test -cpuprofile` + `go tool pprof -top`; use oa_evaluate for unbiased interleaved A/B timings."
                .to_string(),
        ],
    })
}

fn parse_pprof_size_kb(token: &str) -> Option<f64> {
    let t = token.trim();
    if let Some(v) = t.strip_suffix("GB") {
        return v.parse::<f64>().ok().map(|x| x * 1024.0 * 1024.0);
    }
    if let Some(v) = t.strip_suffix("MB") {
        return v.parse::<f64>().ok().map(|x| x * 1024.0);
    }
    if let Some(v) = t.strip_suffix("kB").or_else(|| t.strip_suffix("KB")) {
        return v.parse::<f64>().ok();
    }
    if let Some(v) = t.strip_suffix('B') {
        return v.parse::<f64>().ok().map(|x| x / 1024.0);
    }
    if t == "0" {
        return Some(0.0);
    }
    None
}

/// Parses `go tool pprof -top -alloc_space -unit=kB` output into total allocated KiB and ranked `AllocSite`s.
pub fn parse_go_pprof_mem_top(
    raw_text: &str,
    _cwd: &Path,
    top_k: usize,
) -> Result<(f64, Vec<AllocSite>), String> {
    let mut sites = Vec::new();
    let mut in_table = false;
    let mut total_kb = 0.0f64;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("flat") && trimmed.contains("cum%") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let Some(flat_kb) = parse_pprof_size_kb(cols[0]) else {
            continue;
        };
        if flat_kb <= 0.0 {
            continue;
        }
        total_kb += flat_kb;
        let rest = cols[5..].join(" ");
        let (function, file, line_no) = if let Some((func_part, loc_part)) = rest.rsplit_once(' ') {
            if loc_part.contains(".go") {
                let (f, ln) = match loc_part.rsplit_once(':') {
                    Some((fp, l)) => (fp.to_string(), l.parse::<usize>().unwrap_or(0)),
                    None => (loc_part.to_string(), 0),
                };
                (func_part.to_string(), f, ln)
            } else {
                (rest, String::new(), 0)
            }
        } else {
            (rest, String::new(), 0)
        };

        if sites.len() < top_k {
            sites.push(AllocSite {
                file: if file.is_empty() {
                    function.clone()
                } else {
                    file
                },
                line: line_no,
                size_kb: (flat_kb * 100.0).round() / 100.0,
                count: 0,
                function: Some(function),
            });
        }
    }

    Ok(((total_kb * 100.0).round() / 100.0, sites))
}

fn strip_go_flag(args: &[String], flag_name: &str) -> Vec<String> {
    let single = format!("-{flag_name}");
    let single_eq = format!("-{flag_name}=");
    let double = format!("--{flag_name}");
    let double_eq = format!("--{flag_name}=");
    let mut out = Vec::with_capacity(args.len());
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = &args[idx];
        if arg == "-args" {
            out.extend(args[idx..].iter().cloned());
            break;
        }
        if arg == &single || arg == &double {
            idx += 1;
            if idx < args.len() {
                idx += 1;
            }
            continue;
        }
        if arg.starts_with(&single_eq) || arg.starts_with(&double_eq) {
            idx += 1;
            continue;
        }
        out.push(arg.clone());
        idx += 1;
    }
    out
}

fn strip_go_cpuprofile_args(args: &[String]) -> Vec<String> {
    strip_go_flag(args, "cpuprofile")
}

fn profile_go(
    go_bin: &str,
    test_args: &[String],
    cwd: &Path,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
    let prof_path =
        std::env::temp_dir().join(format!("oa_goprof_{}_{}.prof", std::process::id(), seq));
    let mem_path =
        std::env::temp_dir().join(format!("oa_gomem_{}_{}.prof", std::process::id(), seq));

    let mut args = vec![
        "test".to_string(),
        format!("-cpuprofile={}", prof_path.to_string_lossy()),
        format!("-memprofile={}", mem_path.to_string_lossy()),
    ];
    let cleaned = strip_go_flag(&strip_go_cpuprofile_args(test_args), "memprofile");
    args.extend(cleaned);

    let t0 = std::time::Instant::now();
    let run_out = Command::new(go_bin)
        .args(&args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("failed to run Go profiler: {e}"))?;
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if !run_out.status.success() {
        let _ = fs::remove_file(&prof_path);
        let _ = fs::remove_file(&mem_path);
        return Err(format!(
            "go test -cpuprofile exited {}: {}",
            run_out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&run_out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }

    let top_out = Command::new(go_bin)
        .args([
            "tool",
            "pprof",
            "-top",
            "-unit=ms",
            "-nodecount=30",
            &prof_path.to_string_lossy(),
        ])
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("failed to invoke `go tool pprof`: {e}"))?;
    let _ = fs::remove_file(&prof_path);

    if !top_out.status.success() {
        let _ = fs::remove_file(&mem_path);
        return Err(format!(
            "go tool pprof failed: {}",
            String::from_utf8_lossy(&top_out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }

    let raw = String::from_utf8_lossy(&top_out.stdout);
    let mut report = parse_go_pprof_top(&raw, wall_ms, cwd, top_k)?;

    if mem_path.exists() {
        if let Ok(mem_out) = Command::new(go_bin)
            .args([
                "tool",
                "pprof",
                "-top",
                "-alloc_space",
                "-unit=kB",
                "-nodecount=25",
                &mem_path.to_string_lossy(),
            ])
            .current_dir(cwd)
            .output()
        {
            if mem_out.status.success() {
                let mem_raw = String::from_utf8_lossy(&mem_out.stdout);
                if let Ok((alloc_kb, sites)) = parse_go_pprof_mem_top(&mem_raw, cwd, top_k) {
                    if !sites.is_empty() {
                        report.profiler = "go:pprof+mem".to_string();
                        report.peak_alloc_kb = Some(alloc_kb);
                        report.alloc_sites = sites;
                    }
                }
            }
        }
        let _ = fs::remove_file(&mem_path);
    }

    Ok(report)
}

fn parse_macos_call_graph_frame(frame_str: &str) -> (String, String, bool) {
    let trimmed = frame_str.trim();
    if trimmed.starts_with("Thread_") {
        return (trimmed.to_string(), String::new(), true);
    }
    if let Some(idx) = trimmed.rfind("(in ") {
        let sym = trimmed[..idx].trim().to_string();
        let after = &trimmed[idx + 4..];
        let module = after
            .split_once(')')
            .map(|(m, _)| m.trim())
            .unwrap_or_else(|| after.trim())
            .to_string();
        return (sym, module, false);
    }
    let no_addr = trimmed.split(" [").next().unwrap_or(trimmed).trim();
    let no_offset = no_addr.split(" + ").next().unwrap_or(no_addr).trim();
    (no_offset.to_string(), String::new(), false)
}

fn parse_macos_call_graph(raw_text: &str) -> Vec<(String, String, u64)> {
    struct FrameNode {
        depth: usize,
        func: String,
        module: String,
        count: u64,
        children_count: u64,
        is_thread: bool,
    }

    fn flush_stack(stack: &mut Vec<FrameNode>, agg: &mut BTreeMap<(String, String), u64>) {
        while let Some(node) = stack.pop() {
            let self_samples = node.count.saturating_sub(node.children_count);
            if !node.is_thread && self_samples > 0 && !node.func.is_empty() {
                *agg.entry((node.func, node.module)).or_insert(0) += self_samples;
            }
        }
    }

    let mut agg: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut stack: Vec<FrameNode> = Vec::new();
    let mut in_call_graph = false;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if !in_call_graph {
            if trimmed.starts_with("Call graph:") {
                in_call_graph = true;
            }
            continue;
        }
        if trimmed.starts_with("Total number in stack")
            || trimmed.starts_with("Sort by top of stack")
            || trimmed.starts_with("Binary Images:")
            || trimmed.starts_with("Sample analysis of process")
        {
            break;
        }
        if trimmed.is_empty() {
            flush_stack(&mut stack, &mut agg);
            continue;
        }

        let prefix_bytes = line
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t' | b'+' | b'!' | b':' | b'|'))
            .count();
        let rest = &line[prefix_bytes..];
        let Some((count_str, frame_raw)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(count) = count_str.parse::<u64>() else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let (func, module, is_thread) = parse_macos_call_graph_frame(frame_raw);
        if func.is_empty() {
            continue;
        }

        while stack
            .last()
            .map(|top| top.depth >= prefix_bytes)
            .unwrap_or(false)
        {
            let node = stack.pop().unwrap();
            let self_samples = node.count.saturating_sub(node.children_count);
            if !node.is_thread && self_samples > 0 && !node.func.is_empty() {
                *agg.entry((node.func, node.module)).or_insert(0) += self_samples;
            }
        }
        if let Some(parent) = stack.last_mut() {
            parent.children_count = parent.children_count.saturating_add(count);
        }
        stack.push(FrameNode {
            depth: prefix_bytes,
            func,
            module,
            count,
            children_count: 0,
            is_thread,
        });
    }

    flush_stack(&mut stack, &mut agg);

    agg.into_iter()
        .map(|((func, module), samples)| (func, module, samples))
        .collect()
}

/// Parses macOS `/usr/bin/sample` output into a structured `ProfileReport`.
///
/// Supports the standard `Sort by top of stack, same collapsed (when >= 5):`
/// summary emitted by `sample` as well as direct `Call graph:` leaf lines.
pub fn parse_macos_sample(
    raw_text: &str,
    wall_ms: f64,
    top_k: usize,
) -> Result<ProfileReport, String> {
    let mut entries: Vec<(String, String, u64)> = Vec::new();
    let mut in_top_of_stack = false;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Sort by top of stack") {
            in_top_of_stack = true;
            continue;
        }
        if !in_top_of_stack {
            continue;
        }
        if trimmed.is_empty()
            || trimmed.starts_with("Binary Images:")
            || trimmed.starts_with("Total number in stack")
        {
            if !entries.is_empty() {
                break;
            }
            continue;
        }
        // Format: "symbol_name  (in binary_name)        142"
        if let Some((left, count_str)) = trimmed.rsplit_once(char::is_whitespace) {
            if let Ok(samples) = count_str.trim().parse::<u64>() {
                let left = left.trim();
                let (func, bin) = if let Some(idx) = left.rfind("(in ") {
                    let sym = left[..idx].trim().to_string();
                    let module = left[idx + 4..].trim_end_matches(')').trim().to_string();
                    (sym, module)
                } else {
                    (left.to_string(), String::new())
                };
                if !func.is_empty() && samples > 0 {
                    entries.push((func, bin, samples));
                }
            }
        }
    }

    if entries.is_empty() {
        entries = parse_macos_call_graph(raw_text);
    }

    let total_samples: u64 = entries.iter().map(|e| e.2).sum();
    entries.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });

    let mut hotspots = Vec::new();
    for (func, module, samples) in entries.into_iter().take(top_k) {
        let pct = if total_samples > 0 {
            (samples as f64 / total_samples as f64) * 100.0
        } else {
            0.0
        };
        let self_ms = wall_ms * (pct / 100.0);
        let in_project = !module.starts_with("libsystem")
            && !module.starts_with("dyld")
            && !module.starts_with("CoreFoundation");
        hotspots.push(Hotspot {
            function: func,
            file: module,
            line: 0,
            self_ms: (self_ms * 1000.0).round() / 1000.0,
            cum_ms: (self_ms * 1000.0).round() / 1000.0,
            self_pct: (pct * 100.0).round() / 100.0,
            cum_pct: (pct * 100.0).round() / 100.0,
            calls: samples,
            in_project,
            snippet: None,
        });
    }

    let (bottleneck_class, diagnosis) = if let Some(top) = hotspots.first() {
        let lower = top.function.to_ascii_lowercase();
        if lower.contains("malloc") || lower.contains("free") || lower.contains("realloc") {
            (
                "ALLOC_PRESSURE".to_string(),
                format!(
                    "Top macOS sample frame {} ({:.1}% samples) indicates allocator pressure.",
                    top.function, top.self_pct
                ),
            )
        } else if lower.contains("psynch") || lower.contains("ulock") || lower.contains("mutex") {
            (
                "LOCK_CONTENTION".to_string(),
                format!(
                    "Top macOS sample frame {} ({:.1}% samples) indicates lock/synchronization waiting.",
                    top.function, top.self_pct
                ),
            )
        } else {
            (
                "CPU_ALGORITHMIC".to_string(),
                format!(
                    "Top macOS sample frame {} in {} accounts for {:.1}% of stack samples.",
                    top.function, top.file, top.self_pct
                ),
            )
        }
    } else {
        (
            "UNKNOWN".to_string(),
            "No macOS sample frames captured (command may have finished before sampling attached)."
                .to_string(),
        )
    };

    Ok(ProfileReport {
        profiler: "macos:sample".to_string(),
        wall_ms,
        user_ms: None,
        sys_ms: None,
        peak_rss_kb: None,
        peak_alloc_kb: None,
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots,
        alloc_sites: Vec::new(),
        struct_padding: Vec::new(),
        notes: vec![
            "Sampling profile via macOS /usr/bin/sample (1 ms interval); use oa_evaluate for unbiased interleaved A/B timings."
                .to_string(),
        ],
    })
}

#[cfg(target_os = "macos")]
fn profile_macos_native(cmd: &str, cwd: &Path, top_k: usize) -> Result<ProfileReport, String> {
    let base = run_command(cmd, cwd, None, true)?;
    if !command_exists("sample") {
        let (bottleneck_class, diagnosis) = classify_native_profile(&base, None, &[]);
        return Ok(ProfileReport {
            profiler: "macos:rusage".to_string(),
            wall_ms: base.wall_ms,
            user_ms: base.user_ms,
            sys_ms: base.sys_ms,
            peak_rss_kb: base.peak_rss_kb,
            peak_alloc_kb: None,
            bottleneck_class,
            diagnosis,
            counters: None,
            hotspots: Vec::new(),
            alloc_sites: Vec::new(),
            struct_padding: Vec::new(),
            notes: vec![
                "macOS `sample` not found; install Xcode Command Line Tools for symbol hotspots."
                    .to_string(),
            ],
        });
    }

    let seq = PROF_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_path =
        std::env::temp_dir().join(format!("oa_sample_{}_{}.txt", std::process::id(), seq));

    let t0 = std::time::Instant::now();
    let mut child = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn target for macOS sample: {e}"))?;

    let pid_str = child.id().to_string();
    let sample_duration_s = ((base.wall_ms / 1000.0).ceil() as u64)
        .clamp(1, 15)
        .to_string();
    let _sample_status = Command::new("sample")
        .args([
            &pid_str,
            &sample_duration_s,
            "1",
            "-file",
            &out_path.to_string_lossy(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let _ = child.wait();
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let parsed = fs::read_to_string(&out_path)
        .ok()
        .and_then(|raw| parse_macos_sample(&raw, wall_ms, top_k).ok());
    let _ = fs::remove_file(&out_path);

    if let Some(mut rep) = parsed {
        if !rep.hotspots.is_empty() {
            rep.user_ms = base.user_ms;
            rep.sys_ms = base.sys_ms;
            rep.peak_rss_kb = base.peak_rss_kb;
            return Ok(rep);
        }
    }

    let (bottleneck_class, diagnosis) = classify_native_profile(&base, None, &[]);
    Ok(ProfileReport {
        profiler: "macos:rusage".to_string(),
        wall_ms: base.wall_ms,
        user_ms: base.user_ms,
        sys_ms: base.sys_ms,
        peak_rss_kb: base.peak_rss_kb,
        peak_alloc_kb: None,
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots: Vec::new(),
        alloc_sites: Vec::new(),
        struct_padding: Vec::new(),
        notes: vec![
            "Command finished too fast for /usr/bin/sample to attach; increase workload duration (>200ms) for symbol-level hotspots."
                .to_string(),
        ],
    })
}

/// Runs the best available profiler adapter for `cmd` inside `cwd`.
pub fn run_profile(
    cmd: &str,
    cwd: &Path,
    mode: &str,
    top_k: usize,
) -> Result<ProfileReport, String> {
    run_profile_with_options(cmd, cwd, mode, top_k, false)
}

fn append_heap_track_skipped_note(report: &mut ProfileReport, reason: &str) {
    let msg = format!("Note: --heap-track was not applied: {reason}.");
    if report.diagnosis.is_empty() {
        report.diagnosis = msg;
    } else {
        if !report.diagnosis.ends_with(['.', '!', '?']) {
            report.diagnosis.push('.');
        }
        report.diagnosis.push(' ');
        report.diagnosis.push_str(&msg);
    }
    report
        .notes
        .push(format!("--heap-track skipped: {reason}."));
}

/// Runs the best available profiler adapter for `cmd`, optionally enabling the native
/// `LD_PRELOAD` peak-live heap interposer (`heap_track = true` or `mode = "heaptrack"`).
pub fn run_profile_with_options(
    cmd: &str,
    cwd: &Path,
    mode: &str,
    top_k: usize,
    heap_track: bool,
) -> Result<ProfileReport, String> {
    let selected = mode.to_ascii_lowercase();
    if selected == "heaptrack" {
        let base = run_command(cmd, cwd, None, true)?;
        let ht = crate::heaptrack::run_native_heaptrack(cmd, cwd, top_k)?;
        let top_hint = ht
            .sites
            .first()
            .map(|s| {
                let fn_part = s
                    .function
                    .as_deref()
                    .map(|f| format!("{f} at "))
                    .unwrap_or_default();
                format!(
                    "Top peak-live heap site: {fn_part}{}:{} ({:.1} KiB, {} allocs).",
                    s.file, s.line, s.size_kb, s.count
                )
            })
            .unwrap_or_default();
        return Ok(ProfileReport {
            profiler: "linux:heaptrack".to_string(),
            wall_ms: base.wall_ms,
            user_ms: base.user_ms,
            sys_ms: base.sys_ms,
            peak_rss_kb: base.peak_rss_kb,
            peak_alloc_kb: Some(ht.peak_live_kb),
            bottleneck_class: if ht.peak_live_kb >= 16_384.0 || ht.total_alloc_kb >= 65_536.0 {
                "ALLOC_PRESSURE".to_string()
            } else {
                "CPU_GENERAL".to_string()
            },
            diagnosis: format!(
                "Native peak live heap {:.2} MiB ({:.2} MiB total churn across {} allocs). {top_hint}",
                ht.peak_live_kb / 1024.0,
                ht.total_alloc_kb / 1024.0,
                ht.total_alloc_count
            )
            .trim()
            .to_string(),
            counters: None,
            hotspots: Vec::new(),
            alloc_sites: ht.sites,
            struct_padding: Vec::new(),
            notes: vec![format!(
                "Native peak-heap tracker ({}): peak live {:.2} MiB, total churn {:.2} MiB across {} allocs, {:.1} KiB live at exit.",
                ht.exe,
                ht.peak_live_kb / 1024.0,
                ht.total_alloc_kb / 1024.0,
                ht.total_alloc_count,
                ht.leaked_live_kb
            )],
        });
    }

    if selected == "python" || (selected == "auto" && detect_python_invocation(cmd).is_some()) {
        if let Some((py_bin, target_args)) = detect_python_invocation(cmd) {
            let mut report = profile_python(&py_bin, &target_args, cwd, top_k)?;
            if heap_track {
                append_heap_track_skipped_note(
                    &mut report,
                    "native Linux LD_PRELOAD heap tracking does not run under Python profiling (tracemalloc is used instead)",
                );
            }
            return Ok(report);
        }
        if selected == "python" {
            return Err(
                "python profiler requires a direct 'python ...' or 'python3 ...' command"
                    .to_string(),
            );
        }
    }

    if selected == "node" || (selected == "auto" && detect_node_invocation(cmd).is_some()) {
        if let Some((node_bin, target_args)) = detect_node_invocation(cmd) {
            let mut report = profile_node(&node_bin, &target_args, cwd, top_k)?;
            if heap_track {
                append_heap_track_skipped_note(
                    &mut report,
                    "native Linux LD_PRELOAD heap tracking does not run under Node.js profiling (V8 --heap-prof is used instead)",
                );
            }
            return Ok(report);
        }
        if selected == "node" {
            return Err("node profiler requires a direct 'node <script> ...' command".to_string());
        }
    }

    if selected == "go"
        || selected == "pprof"
        || (selected == "auto" && detect_go_test_invocation(cmd).is_some())
    {
        if let Some((go_bin, test_args)) = detect_go_test_invocation(cmd) {
            let mut report = profile_go(&go_bin, &test_args, cwd, top_k)?;
            if heap_track {
                append_heap_track_skipped_note(
                    &mut report,
                    "native Linux LD_PRELOAD heap tracking does not run under Go profiling (pprof -memprofile is used instead)",
                );
            }
            return Ok(report);
        }
        if selected == "go" || selected == "pprof" {
            return Err("go profiler requires a direct 'go test ...' command".to_string());
        }
    }

    #[cfg(target_os = "linux")]
    {
        if selected == "auto" || selected == "perf" || selected == "native" {
            let mut report = profile_linux_native(cmd, cwd, top_k)?;
            if heap_track {
                match crate::heaptrack::run_native_heaptrack(cmd, cwd, top_k) {
                    Ok(ht) => {
                        report.profiler = format!("{}+heaptrack", report.profiler);
                        report.peak_alloc_kb = Some(ht.peak_live_kb);
                        if !ht.sites.is_empty() {
                            report.alloc_sites = ht.sites;
                        }
                        report.notes.push(format!(
                            "Native peak-heap tracker ({}): peak live {:.2} MiB, total churn {:.2} MiB across {} allocs, {:.1} KiB live at exit.",
                            ht.exe,
                            ht.peak_live_kb / 1024.0,
                            ht.total_alloc_kb / 1024.0,
                            ht.total_alloc_count,
                            ht.leaked_live_kb
                        ));
                        if (ht.peak_live_kb >= 32_768.0 || ht.total_alloc_kb >= 131_072.0)
                            && report.bottleneck_class == "CPU_GENERAL"
                        {
                            report.bottleneck_class = "ALLOC_PRESSURE".to_string();
                        }
                    }
                    Err(e) => {
                        append_heap_track_skipped_note(&mut report, &e);
                    }
                }
            }
            return Ok(report);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if selected == "auto" || selected == "sample" || selected == "native" {
            let mut report = profile_macos_native(cmd, cwd, top_k)?;
            if heap_track {
                append_heap_track_skipped_note(
                    &mut report,
                    "native LD_PRELOAD heap tracking is only supported on Linux",
                );
            }
            return Ok(report);
        }
    }

    let base = run_command(cmd, cwd, None, true)?;
    let (bottleneck_class, diagnosis) = classify_native_profile(&base, None, &[]);
    let mut report = ProfileReport {
        profiler: format!("{}:rusage", std::env::consts::OS),
        wall_ms: base.wall_ms,
        user_ms: base.user_ms,
        sys_ms: base.sys_ms,
        peak_rss_kb: base.peak_rss_kb,
        peak_alloc_kb: None,
        bottleneck_class,
        diagnosis,
        counters: None,
        hotspots: Vec::new(),
        alloc_sites: Vec::new(),
        struct_padding: Vec::new(),
        notes: Vec::new(),
    };
    if heap_track {
        let reason = if cfg!(target_os = "linux") {
            format!(
                "native LD_PRELOAD heap tracking is not available for profiler mode '{selected}'"
            )
        } else {
            format!(
                "native LD_PRELOAD heap tracking is only supported on Linux (current OS: {})",
                std::env::consts::OS
            )
        };
        append_heap_track_skipped_note(&mut report, &reason);
    }
    Ok(report)
}

/// Computes hotspot deltas between a prior profile and the current profile.
pub fn diff_profiles(before: &ProfileReport, after: &ProfileReport) -> ProfileDiff {
    let mut before_map: BTreeMap<(String, String), f64> = BTreeMap::new();
    for h in &before.hotspots {
        *before_map
            .entry((h.function.clone(), h.file.clone()))
            .or_insert(0.0) += h.self_ms;
    }

    let mut after_map: BTreeMap<(String, String), f64> = BTreeMap::new();
    for h in &after.hotspots {
        *after_map
            .entry((h.function.clone(), h.file.clone()))
            .or_insert(0.0) += h.self_ms;
    }

    let mut keys: Vec<(String, String)> =
        before_map.keys().chain(after_map.keys()).cloned().collect();
    keys.sort();
    keys.dedup();

    let mut changes: Vec<HotspotDelta> = keys
        .into_iter()
        .map(|(func, file)| {
            let b = before_map
                .get(&(func.clone(), file.clone()))
                .copied()
                .unwrap_or(0.0);
            let a = after_map
                .get(&(func.clone(), file.clone()))
                .copied()
                .unwrap_or(0.0);
            let delta_ms = a - b;
            let delta_pct = if b > 1e-6 {
                (delta_ms / b) * 100.0
            } else if a > 0.0 {
                100.0
            } else {
                0.0
            };
            HotspotDelta {
                function: func,
                file,
                before_self_ms: b,
                after_self_ms: a,
                delta_ms,
                delta_pct,
            }
        })
        .collect();

    changes.sort_by(|x, y| y.delta_ms.abs().total_cmp(&x.delta_ms.abs()));
    changes.truncate(12);

    let wall_delta_pct = if before.wall_ms > 1e-6 {
        ((after.wall_ms - before.wall_ms) / before.wall_ms) * 100.0
    } else {
        0.0
    };

    let new_top_hotspot = after.hotspots.first().map(|h| {
        format!(
            "{} ({}:{}, {:.1}% self)",
            h.function, h.file, h.line, h.self_pct
        )
    });

    ProfileDiff {
        before_wall_ms: before.wall_ms,
        after_wall_ms: after.wall_ms,
        wall_delta_pct,
        new_top_hotspot,
        changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_shell_words_handles_inline_python_with_semicolons_and_quotes() {
        let cmd = r#"python3 -c 'import sys; sys.path.insert(0, "src"); print(len([i*i for i in range(50)]))'"#;
        let words = split_shell_words(cmd).expect("valid shell words");
        assert_eq!(words.len(), 3);
        assert_eq!(words[0], "python3");
        assert_eq!(words[1], "-c");
        assert!(words[2].contains("sys.path.insert(0, \"src\")"));

        let detected = detect_python_invocation(cmd).expect("detected python -c");
        assert_eq!(detected.0, "python3");
        assert_eq!(detected.1[0], "-c");

        assert!(split_shell_words("python3 app.py | grep foo").is_none());
        assert!(split_shell_words("python3 app.py; echo hi").is_none());
    }

    #[test]
    fn split_shell_words_preserves_windows_backslash_paths_and_quotes() {
        // Unquoted Windows paths preserve every backslash separator.
        let win_unquoted = split_shell_words_for(
            r"python C:\Users\RUNNER~1\AppData\Local\Temp\oa_cli_e2e_1\bench_a.py --iters 10",
            true,
        )
        .expect("unquoted windows path");
        assert_eq!(
            win_unquoted,
            vec![
                "python",
                r"C:\Users\RUNNER~1\AppData\Local\Temp\oa_cli_e2e_1\bench_a.py",
                "--iters",
                "10",
            ]
        );

        // Quoted Windows paths with spaces and UNC paths preserve backslashes.
        let win_quoted = split_shell_words_for(
            r#"C:\Python311\python.exe "C:\Program Files\My App\bench.py" "\\server\share\data.bin""#,
            true,
        )
        .expect("quoted windows and UNC paths");
        assert_eq!(
            win_quoted,
            vec![
                r"C:\Python311\python.exe",
                r"C:\Program Files\My App\bench.py",
                r"\\server\share\data.bin",
            ]
        );

        // Trailing backslash before a space does not swallow the following argument.
        let win_trailing =
            split_shell_words_for(r"python C:\work\dir\ arg2", true).expect("trailing backslash");
        assert_eq!(win_trailing, vec!["python", r"C:\work\dir\", "arg2"]);

        // Win32 double-quote backslash escaping rules for shell operator detection.
        assert!(contains_unquoted_shell_operator_for(
            r#"node "a\\"|cat"#,
            true
        ));
        assert!(!contains_unquoted_shell_operator_for(
            r#"node "a\"|b.js""#,
            true
        ));
        assert!(!contains_unquoted_shell_operator_for(
            r"python C:\Users\RUNNER~1\AppData\Local\Temp\bench_a.py",
            true
        ));
        assert!(contains_unquoted_shell_operator_for(
            r"python C:\Users\RUNNER~1\bench_a.py | head",
            true
        ));

        // POSIX mode still supports backslash-escaped spaces outside quotes.
        let posix_escaped =
            split_shell_words_for(r"python3 my\ dir/bench.py", false).expect("posix escaped space");
        assert_eq!(posix_escaped, vec!["python3", "my dir/bench.py"]);
    }

    #[test]
    fn profile_command_routes_inline_python_to_cprofile() {
        let dir = std::env::temp_dir();
        let py = if cfg!(windows) { "python" } else { "python3" };
        let cmd =
            format!("{py} -c 'def work(): return sum(i*i for i in range(40000))\nprint(work())'");
        let rep = run_profile(&cmd, &dir, "auto", 6).expect("inline python profile");
        assert_eq!(rep.profiler, "python:cProfile+tracemalloc");
        assert!(rep
            .hotspots
            .iter()
            .any(|h| h.function == "work" || h.function == "<genexpr>"));
        assert!(!rep.diagnosis.contains("Some("));
    }

    #[test]
    fn contains_unquoted_shell_operator_respects_quotes_and_escapes() {
        assert!(!contains_unquoted_shell_operator(
            "go test -run 'TestA|TestB' ./..."
        ));
        assert!(!contains_unquoted_shell_operator(
            r#"node "my dir/a;b|c&&d.js" --flag=1"#
        ));
        assert!(!contains_unquoted_shell_operator(
            r#"node "a\"|b.js" --arg 'x>y<z'"#
        ));
        assert!(!contains_unquoted_shell_operator(
            r#"echo a\;b\|c\&d\>e\<f"#
        ));

        assert!(contains_unquoted_shell_operator("node bench.js | head"));
        assert!(contains_unquoted_shell_operator("node bench.js || true"));
        assert!(contains_unquoted_shell_operator("node bench.js && echo ok"));
        assert!(contains_unquoted_shell_operator("node bench.js; echo ok"));
        assert!(contains_unquoted_shell_operator("node bench.js > out.txt"));
        assert!(contains_unquoted_shell_operator("node bench.js < in.txt"));
        assert!(contains_unquoted_shell_operator(r#"node "a\\"|cat"#));
        assert!(contains_unquoted_shell_operator(r#"echo 'a\' | cat"#));
        assert!(contains_unquoted_shell_operator("node $(which bench.js)"));
        assert!(contains_unquoted_shell_operator("node `which bench.js`"));
    }

    #[test]
    fn detect_node_invocation_handles_quotes_flags_and_rejects_pipelines() {
        let (bin, args) =
            detect_node_invocation(r#"node "my dir/bench.js" --iters 50"#).expect("quoted path");
        assert_eq!(bin, "node");
        assert_eq!(args, vec!["my dir/bench.js", "--iters", "50"]);

        let (bin, args) = detect_node_invocation(
            r#""/opt/node 20/bin/node" --max-old-space-size=4096 --experimental-vm-modules --expose-gc -r dotenv/config "my dir/bench.js" --mode fast"#,
        )
        .expect("node with runtime flags");
        assert_eq!(bin, "/opt/node 20/bin/node");
        assert_eq!(
            args,
            vec![
                "--max-old-space-size=4096",
                "--experimental-vm-modules",
                "--expose-gc",
                "-r",
                "dotenv/config",
                "my dir/bench.js",
                "--mode",
                "fast",
            ]
        );

        let (bin, args) =
            detect_node_invocation(r#"node.exe --max-old-space-size=2048 -- "my dir/app.js""#)
                .expect("windows node.exe with -- separator");
        assert_eq!(bin, "node.exe");
        assert_eq!(
            args,
            vec!["--max-old-space-size=2048", "--", "my dir/app.js"]
        );

        assert!(detect_node_invocation("node -e 'console.log(1)'").is_none());
        assert!(detect_node_invocation("node --expose-gc -e 'console.log(1)'").is_none());
        assert!(detect_node_invocation("node --max-old-space-size=4096").is_none());
        assert!(detect_node_invocation("node -r dotenv/config").is_none());
        assert!(detect_node_invocation("node bench.js | head -n 5").is_none());
        assert!(detect_node_invocation("node bench.js && echo done").is_none());
        assert!(detect_node_invocation("node bench.js; echo done").is_none());
    }

    #[test]
    fn detect_go_test_invocation_handles_quoted_regex_and_rejects_pipelines() {
        let (bin, args) = detect_go_test_invocation("go test -run 'TestA|TestB' ./...")
            .expect("quoted go test regex");
        assert_eq!(bin, "go");
        assert_eq!(args, vec!["-run", "TestA|TestB", "./..."]);

        let (bin, args) = detect_go_test_invocation(
            r#""/opt/go 1.22/bin/go" test -bench "BenchmarkA|BenchmarkB" -cpuprofile cpu.out ./..."#,
        )
        .expect("quoted go bin and bench regex");
        assert_eq!(bin, "/opt/go 1.22/bin/go");
        assert_eq!(
            args,
            vec![
                "-bench",
                "BenchmarkA|BenchmarkB",
                "-cpuprofile",
                "cpu.out",
                "./...",
            ]
        );

        assert!(detect_go_test_invocation("go test ./... | tee out.log").is_none());
        assert!(detect_go_test_invocation("go test ./... && echo ok").is_none());
        assert!(detect_go_test_invocation("go test ./...; echo ok").is_none());
    }

    #[test]
    fn detect_local_elf_binary_handles_quoted_paths_with_spaces() {
        let tmp = std::env::temp_dir().join(format!(
            "oa_elf_detect_{}_{}",
            std::process::id(),
            PROF_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let build_dir = tmp.join("my build");
        fs::create_dir_all(&build_dir).expect("create temp dir");
        let elf_path = build_dir.join("app");
        fs::write(&elf_path, b"\x7fELF\x02\x01\x01\x00").expect("write mock elf");
        let script_path = build_dir.join("script.sh");
        fs::write(&script_path, b"#!/bin/sh\necho hi\n").expect("write non-elf");

        let expected = fs::canonicalize(&elf_path).expect("canonicalize elf");

        let found = detect_local_elf_binary(r#""./my build/app" --iters 10"#, &tmp)
            .expect("detect quoted relative elf");
        assert_eq!(
            fs::canonicalize(&found).expect("canonicalize found"),
            expected
        );

        let found_env = detect_local_elf_binary(r#"RUST_LOG=info "my build/app""#, &tmp)
            .expect("detect elf after env assignment");
        assert_eq!(
            fs::canonicalize(&found_env).expect("canonicalize found_env"),
            expected
        );

        assert!(detect_local_elf_binary(r#""my build/app" | cat"#, &tmp).is_none());
        assert!(detect_local_elf_binary(r#""my build/script.sh""#, &tmp).is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_perf_stat_csv_handles_standard_user_hybrid_and_unsupported() {
        let standard = "\
1000000,,cycles,5000000,100.00,,
2500000,,instructions,5000000,100.00,2.50,insn per cycle
200000,,branches,5000000,100.00,,
5000,,branch-misses,5000000,100.00,2.50,of all branches
100000,,cache-references,5000000,100.00,,
10000,,cache-misses,5000000,100.00,10.00,of all cache refs
";
        let c = parse_perf_stat_csv(standard).expect("parse standard perf stat");
        assert_eq!(c.cycles, Some(1_000_000));
        assert_eq!(c.instructions, Some(2_500_000));
        assert!((c.ipc.unwrap() - 2.5).abs() < 1e-6);
        assert!((c.branch_miss_pct.unwrap() - 2.5).abs() < 1e-6);
        assert!((c.cache_miss_pct.unwrap() - 10.0).abs() < 1e-6);

        let user_only = "\
400000,,cycles:u,1000000,100.00,,
800000,,instructions:u,1000000,100.00,,
";
        let cu = parse_perf_stat_csv(user_only).expect("parse :u perf stat");
        assert_eq!(cu.cycles, Some(400_000));
        assert_eq!(cu.instructions, Some(800_000));
        assert!((cu.ipc.unwrap() - 2.0).abs() < 1e-6);

        let hybrid = "\
1000000,,cpu_core/cycles:u/,,5000000,100.00,,
500000,,cpu_atom/cycles:u/,,5000000,100.00,,
2400000,,cpu_core/instructions/u,,5000000,100.00,,
600000,,cpu_atom/instructions/u,,5000000,100.00,,
<not counted>,,cpu_atom/branches:uh/,,0,100.00,,
100000,,cpu_core/branches:uh/,,5000000,100.00,,
4000,,cpu_core/branch-misses:u/,,5000000,100.00,,
<not supported>,,cpu_atom/branch-misses:u/,,0,100.00,,
50000,,cpu/cache-references:k/,,5000000,100.00,,
5000,,cpu_core/cache-misses/,,5000000,100.00,,
2500,,cpu_atom/cache-misses/,,5000000,100.00,,
";
        let ch = parse_perf_stat_csv(hybrid).expect("parse hybrid perf stat");
        assert_eq!(ch.cycles, Some(1_500_000));
        assert_eq!(ch.instructions, Some(3_000_000));
        assert!((ch.ipc.unwrap() - 2.0).abs() < 1e-6);
        assert_eq!(ch.branches, Some(100_000));
        assert_eq!(ch.branch_misses, Some(4_000));
        assert!((ch.branch_miss_pct.unwrap() - 4.0).abs() < 1e-6);
        assert_eq!(ch.cache_references, Some(50_000));
        assert_eq!(ch.cache_misses, Some(7_500));
        assert!((ch.cache_miss_pct.unwrap() - 15.0).abs() < 1e-6);

        let unsupported_only = "\
<not supported>,,cycles,0,100.00,,
<not counted>,,instructions,0,100.00,,
";
        assert!(parse_perf_stat_csv(unsupported_only).is_none());
    }

    #[test]
    fn strip_go_cpuprofile_args_strips_single_and_two_token_forms() {
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        assert_eq!(
            strip_go_cpuprofile_args(&to_vec(&["-cpuprofile=cpu.out", "-bench=.", "./..."])),
            to_vec(&["-bench=.", "./..."])
        );
        assert_eq!(
            strip_go_cpuprofile_args(&to_vec(&["-cpuprofile", "cpu.out", "-bench=.", "./..."])),
            to_vec(&["-bench=.", "./..."])
        );
        assert_eq!(
            strip_go_cpuprofile_args(&to_vec(&[
                "--cpuprofile=a.prof",
                "--cpuprofile",
                "b.prof",
                "-run",
                "TestA|TestB",
                "./..."
            ])),
            to_vec(&["-run", "TestA|TestB", "./..."])
        );
        assert_eq!(
            strip_go_cpuprofile_args(&to_vec(&["-bench=.", "-cpuprofile"])),
            to_vec(&["-bench=."])
        );
        assert_eq!(
            strip_go_cpuprofile_args(&to_vec(&["-v", "-args", "-cpuprofile", "keep.out"])),
            to_vec(&["-v", "-args", "-cpuprofile", "keep.out"])
        );
    }

    #[test]
    fn parse_macos_sample_handles_top_of_stack_and_call_graph_fallback() {
        let with_top = "\
Call graph:
    100 Thread_100: Main Thread
    + 100 start  (in dyld) + 2360  [0x1945060e0]
    +   100 hot_fn  (in app) + 12  [0x100401000]

Sort by top of stack, same collapsed (when >= 5):
        hot_fn  (in app)        80
        _platform_memmove  (in libsystem_platform.dylib)        20

Binary Images:
";
        let rep_top = parse_macos_sample(with_top, 100.0, 5).expect("parse top of stack");
        assert_eq!(rep_top.hotspots.len(), 2);
        assert_eq!(rep_top.hotspots[0].function, "hot_fn");
        assert_eq!(rep_top.hotspots[0].calls, 80);
        assert!((rep_top.hotspots[0].self_pct - 80.0).abs() < 0.01);

        // Sort by top of stack absent altogether: fall back to Call graph leaf & self samples.
        let call_graph_only = "\
Sampling process 4321 for 1 seconds with 1 millisecond of run time between samples
Call graph:
    42 Thread_81921   DispatchQueue_1: com.apple.main-thread  (serial)
    + 42 start  (in dyld) + 2360  [0x1945060e0]
    +   42 main  (in oa_bench) + 64  [0x100401200]
    +     30 hot_compute  (in oa_bench) + 128  [0x100401480]
    +     ! 18 inner_leaf  (in oa_bench) + 44  [0x100401600]
    +     ! 7 _platform_memmove  (in libsystem_platform.dylib) + 16  [0x1948c1010]
    +     12 parse_loop  (in oa_bench) + 88  [0x100401320]
    8 Thread_81922
      8 thread_start  (in libsystem_pthread.dylib) + 8  [0x19488a008]
        8 inner_leaf  (in oa_bench) + 52  [0x100401608]

Binary Images:
";
        let rep_cg = parse_macos_sample(call_graph_only, 200.0, 5).expect("parse call graph");
        assert_eq!(rep_cg.profiler, "macos:sample");
        assert_eq!(rep_cg.bottleneck_class, "CPU_ALGORITHMIC");
        assert_eq!(rep_cg.hotspots.len(), 4);
        assert_eq!(rep_cg.hotspots[0].function, "inner_leaf");
        assert_eq!(rep_cg.hotspots[0].file, "oa_bench");
        assert_eq!(rep_cg.hotspots[0].calls, 26);
        assert!((rep_cg.hotspots[0].self_pct - 52.0).abs() < 0.01);
        assert!(rep_cg.hotspots[0].in_project);

        assert_eq!(rep_cg.hotspots[1].function, "parse_loop");
        assert_eq!(rep_cg.hotspots[1].calls, 12);

        assert_eq!(rep_cg.hotspots[2].function, "_platform_memmove");
        assert_eq!(rep_cg.hotspots[2].calls, 7);
        assert!(!rep_cg.hotspots[2].in_project);

        assert_eq!(rep_cg.hotspots[3].function, "hot_compute");
        assert_eq!(rep_cg.hotspots[3].calls, 5);

        // Sort by top of stack present but empty (< 5 samples collapsed): still falls back.
        let empty_top_section = "\
Call graph:
    3 Thread_99: Main Thread
    + 3 start  (in dyld) + 10  [0x1]
    +   3 short_leaf  (in oa_bench) + 8  [0x2]

Total number in stack (recursive counted multiple, when >=5):

Sort by top of stack, same collapsed (when >= 5):

Binary Images:
";
        let rep_empty_top =
            parse_macos_sample(empty_top_section, 15.0, 5).expect("fallback on empty top section");
        assert_eq!(rep_empty_top.hotspots.len(), 1);
        assert_eq!(rep_empty_top.hotspots[0].function, "short_leaf");
        assert_eq!(rep_empty_top.hotspots[0].calls, 3);
        assert!((rep_empty_top.hotspots[0].self_pct - 100.0).abs() < 0.01);
    }

    #[test]
    fn python_harness_normcase_and_heap_track_diagnostic_note() {
        assert!(PYTHON_PROFILE_HARNESS.contains("os.path.normcase"));

        let dir = std::env::temp_dir();
        let py = if cfg!(windows) { "python" } else { "python3" };
        let cmd =
            format!("{py} -c 'def work(): return sum(i*i for i in range(10000))\nprint(work())'");
        let rep =
            run_profile_with_options(&cmd, &dir, "auto", 5, true).expect("python with heap_track");
        assert_eq!(rep.profiler, "python:cProfile+tracemalloc");
        assert!(
            rep.diagnosis.contains("--heap-track"),
            "expected --heap-track diagnostic note in diagnosis: {}",
            rep.diagnosis
        );
        assert!(rep.notes.iter().any(|n| n.contains("--heap-track")));
    }

    #[test]
    fn cached_perf_and_v8_parsers_aggregate_repeated_files_accurately() {
        let dir = std::env::temp_dir().join(format!(
            "oa-prof-cache-test-{}-{}",
            std::process::id(),
            PROF_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let src_dir = dir.join("src");
        fs::create_dir_all(&src_dir).expect("create temp src dir");
        let app_rs = src_dir.join("app.rs");
        fs::write(&app_rs, "fn a() {}\nfn b() {}\nfn c() {}\n").expect("write app.rs");
        let app_js = src_dir.join("app.js");
        fs::write(&app_js, "function hot() {}\nfunction caller() { hot(); }\n")
            .expect("write app.js");

        // 1. parse_perf_report_srcline with repeated absolute and relative paths + discriminator
        let app_rs_str = app_rs.to_string_lossy();
        let perf_raw = format!(
            "# header\n\
             45.00%\tapp\t[.] hot_a\t{app_rs_str}:1 (discriminator 2)\n\
             30.00%\tapp\t[.] hot_b\t{app_rs_str}:2\n\
             15.00%\tlibc.so.6\t[.] memcpy\t/nonexistent/memcpy.c:99\n"
        );
        let hotspots = parse_perf_report_srcline(&perf_raw, 100.0, &dir, 10);
        assert_eq!(hotspots.len(), 3);
        assert_eq!(hotspots[0].function, "hot_a");
        assert!(hotspots[0].in_project);
        assert_eq!(hotspots[0].line, 1);
        assert_eq!(hotspots[1].function, "hot_b");
        assert!(hotspots[1].in_project);
        assert_eq!(hotspots[1].line, 2);
        assert!(!hotspots[2].in_project);
        assert_eq!(hotspots[2].line, 99);

        // 2. parse_perf_page_faults aggregates duplicate (file, line, sym) rows & skips ld-linux
        let faults_raw = format!(
            "# Overhead\tSamples\tPeriod\tDSO\tSymbol\tSource\n\
             50.00%\t10\t100\tapp\t[.] alloc_buf\t{app_rs_str}:1\n\
             25.00%\t5\t50\tapp\t[.] alloc_buf\t{app_rs_str}:1\n\
             10.00%\t2\t20\tld-linux-x86-64.so.2\t[.] _dl_start\t-\n"
        );
        let (tot_kb, sites) = parse_perf_page_faults(&faults_raw, &dir, 5);
        assert_eq!(tot_kb, Some(600.0));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].count, 150);
        assert_eq!(sites[0].size_kb, 600.0);
        assert_eq!(sites[0].function.as_deref(), Some("alloc_buf"));

        // 3. parse_v8_cpuprofile caches repeated file:// URLs and computes self/cum times
        let app_js_url = format!("file://{}", app_js.to_string_lossy().replace('\\', "/"));
        let v8_json = serde_json::json!({
            "nodes": [
                { "id": 1, "callFrame": { "functionName": "(root)", "url": "", "lineNumber": -1 }, "children": [2, 4] },
                { "id": 2, "callFrame": { "functionName": "caller", "url": app_js_url, "lineNumber": 1 }, "children": [3] },
                { "id": 3, "callFrame": { "functionName": "hot", "url": app_js_url, "lineNumber": 0 }, "children": [] },
                { "id": 4, "callFrame": { "functionName": "(idle)", "url": "", "lineNumber": -1 }, "children": [] }
            ],
            "samples": [3, 3, 2, 4],
            "timeDeltas": [4000, 3000, 2000, 1000]
        })
        .to_string();
        let rep = parse_v8_cpuprofile(&v8_json, 10.0, &dir, 5).expect("parse v8");
        assert_eq!(rep.hotspots.len(), 2);
        assert_eq!(rep.hotspots[0].function, "hot");
        assert_eq!(rep.hotspots[0].self_ms, 7.0);
        assert_eq!(rep.hotspots[0].cum_ms, 7.0);
        assert_eq!(rep.hotspots[0].line, 1);
        assert_eq!(rep.hotspots[1].function, "caller");
        assert_eq!(rep.hotspots[1].self_ms, 2.0);
        assert_eq!(rep.hotspots[1].cum_ms, 9.0);
        assert_eq!(rep.hotspots[1].line, 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
