use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env_audit::collect_env_audit;
use crate::guard::hash_prefix;
use crate::runner::{
    collect_host_info, normalize_cleanup_cmd, normalize_prepare_cmd, validate_timeout_secs,
    HostInfo, ScopedCommandTimeout,
};
use crate::session::{
    compare_commands_with_candidate_snapshot, escape_csv_field, escape_md_table_cell,
    format_md_code_span, CompareParams, CompareResult, MetricTarget,
};
use crate::stats::BenchVerdict;
use crate::trend::{compare_against_snapshot, save_snapshot, CompareSnapshotParams};

/// Maximum lines accepted in an `oa.toml` file to bound parsing on adversarial inputs.
const MAX_TOML_LINES: usize = 100_000;

/// Maximum `[[bench]]` entries accepted in a single `oa.toml` file.
const MAX_SUITE_BENCHES: usize = 2_000;

/// Output format for `oa suite`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SuiteFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Html,
    Sarif,
    Junit,
    Csv,
}

impl SuiteFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "html" => Ok(Self::Html),
            "sarif" => Ok(Self::Sarif),
            "junit" => Ok(Self::Junit),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid --format '{other}' for suite: expected text, json, md, markdown, html, sarif, junit, or csv"
            )),
        }
    }
}

/// Top-level `[defaults]` table in `oa.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteDefaults {
    pub runs: usize,
    pub warmup: usize,
    pub metric: MetricTarget,
    pub threshold: f64,
    pub alpha: f64,
    pub check_output: bool,
    pub fail_on_regression: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_core: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl Default for SuiteDefaults {
    fn default() -> Self {
        Self {
            runs: 10,
            warmup: 2,
            metric: MetricTarget::Wall,
            threshold: 5.0,
            alpha: 0.01,
            check_output: true,
            fail_on_regression: true,
            pin_core: None,
            timeout_secs: None,
            prepare: None,
            cleanup: None,
            env: BTreeMap::new(),
        }
    }
}

/// Raw `[[bench]]` entry parsed from `oa.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteBenchConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_snapshot: Option<String>,
    pub candidate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<MetricTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_output: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_on_regression: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_core: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Validated `oa.toml` suite configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteConfig {
    pub defaults: SuiteDefaults,
    pub benches: Vec<SuiteBenchConfig>,
}

/// Gate outcome for one benchmark in an `oa suite` run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuiteBenchStatus {
    Improved,
    Passed,
    Regressed,
    BudgetExceeded,
    OutputMismatch,
    Error,
    Skipped,
}

impl SuiteBenchStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Improved => "IMPROVED",
            Self::Passed => "PASSED",
            Self::Regressed => "REGRESSED",
            Self::BudgetExceeded => "BUDGET",
            Self::OutputMismatch => "MISMATCH",
            Self::Error => "ERROR",
            Self::Skipped => "SKIPPED",
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Regressed | Self::BudgetExceeded | Self::OutputMismatch | Self::Error
        )
    }
}

/// Detailed execution result for a single `[[bench]]` entry in `oa suite`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteBenchResult {
    pub name: String,
    pub status: SuiteBenchStatus,
    pub passed: bool,
    pub metric: MetricTarget,
    pub runs: usize,
    pub warmup: usize,
    pub threshold: f64,
    pub alpha: f64,
    pub check_output: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_snapshot: Option<String>,
    pub candidate: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<BenchVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_median_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_median_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_delta_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speedup_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci95_low: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci95_high: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mann_whitney_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_peak_rss_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_peak_rss_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_delta_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs_identical: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256_a: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256_b: Option<String>,
    pub wall_regressed: bool,
    pub rss_regressed: bool,
    pub wall_budget_exceeded: bool,
    pub rss_budget_exceeded: bool,
    pub output_mismatch: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_path: Option<String>,
}

/// Complete aggregated report produced by `oa suite`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteReport {
    pub config_path: String,
    pub host: HostInfo,
    pub dry_run: bool,
    pub passed: bool,
    pub total_benches: usize,
    pub selected_benches: usize,
    pub executed_benches: usize,
    pub improved_count: usize,
    pub passed_count: usize,
    pub regressed_count: usize,
    pub budget_exceeded_count: usize,
    pub output_mismatch_count: usize,
    pub error_count: usize,
    pub skipped_count: usize,
    pub results: Vec<SuiteBenchResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filtered_out_benches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_warnings: Vec<String>,
}

/// Compact aggregated summary for `oa suite --summary`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteSummary {
    pub config_path: String,
    pub dry_run: bool,
    pub passed: bool,
    pub total_benches: usize,
    pub selected_benches: usize,
    pub executed_benches: usize,
    pub passed_total: usize,
    pub failed_total: usize,
    pub improved_count: usize,
    pub passed_count: usize,
    pub regressed_count: usize,
    pub budget_exceeded_count: usize,
    pub output_mismatch_count: usize,
    pub error_count: usize,
    pub skipped_count: usize,
    pub geomean_passing_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geomean_speedup_passing: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_regression_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_regression_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_regression_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_delta_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_delta_pct: Option<f64>,
}

/// Resolved benchmark inventory entry returned by `oa suite --list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteListEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_snapshot: Option<String>,
    pub candidate: String,
    pub metric: MetricTarget,
    pub runs: usize,
    pub warmup: usize,
    pub threshold: f64,
    pub min_speedup: f64,
    pub alpha: f64,
    pub check_output: bool,
    pub verify_equivalence: bool,
    pub fail_on_regression: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_core: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Validated manifest inventory produced by `oa suite --list` without running any commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteListReport {
    pub config_path: String,
    pub valid: bool,
    pub total_benches: usize,
    pub selected_benches: usize,
    pub benches: Vec<SuiteListEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filtered_out_benches: Vec<String>,
}

/// Validates an `oa.toml` manifest and returns the resolved benchmark inventory without executing commands.
pub fn list_suite(
    config_path: &str,
    filters: &[String],
    tags: &[String],
) -> Result<SuiteListReport, String> {
    let cfg_path_str = if config_path.trim().is_empty() {
        "oa.toml".to_string()
    } else {
        config_path.to_string()
    };
    let config = load_suite_config(Path::new(&cfg_path_str))?;
    let total_benches = config.benches.len();
    let defaults = &config.defaults;

    let mut benches = Vec::with_capacity(total_benches);
    let mut filtered_out_benches = Vec::new();
    for b in &config.benches {
        if !bench_matches_filters(b, filters, tags) {
            filtered_out_benches.push(b.name.clone());
            continue;
        }
        let threshold = b.threshold.unwrap_or(defaults.threshold);
        let check_output = b.check_output.unwrap_or(defaults.check_output);
        let mut env = defaults.env.clone();
        for (k, v) in &b.env {
            env.insert(k.clone(), v.clone());
        }
        benches.push(SuiteListEntry {
            name: b.name.clone(),
            baseline: b.baseline.clone(),
            baseline_snapshot: b.baseline_snapshot.clone(),
            candidate: b.candidate.clone(),
            metric: b.metric.unwrap_or(defaults.metric),
            runs: b.runs.unwrap_or(defaults.runs),
            warmup: b.warmup.unwrap_or(defaults.warmup),
            threshold,
            min_speedup: 1.0 + (threshold.max(0.0) / 100.0),
            alpha: b.alpha.unwrap_or(defaults.alpha),
            check_output,
            verify_equivalence: check_output,
            fail_on_regression: b.fail_on_regression.unwrap_or(defaults.fail_on_regression),
            max_wall_ms: b.max_wall_ms,
            max_rss_kib: b.max_rss_kib,
            pin_core: b.pin_core.or(defaults.pin_core),
            timeout_secs: b.timeout_secs.or(defaults.timeout_secs),
            prepare: b.prepare.clone().or_else(|| defaults.prepare.clone()),
            cleanup: b.cleanup.clone().or_else(|| defaults.cleanup.clone()),
            cwd: b.cwd.clone(),
            tags: b.tags.clone(),
            env,
        });
    }

    if benches.is_empty() {
        return Err(format!(
            "no benchmarks matched filters={filters:?} tags={tags:?} in '{cfg_path_str}'"
        ));
    }

    Ok(SuiteListReport {
        config_path: cfg_path_str,
        valid: true,
        total_benches,
        selected_benches: benches.len(),
        benches,
        filtered_out_benches,
    })
}

/// Computes compact suite metrics (pass/fail/error/budget counts, geometric mean speedup
/// across passing benchmarks, worst regression, and max RSS delta) from a `SuiteReport`.
pub fn summarize_suite(rep: &SuiteReport) -> SuiteSummary {
    let passed_total = rep.improved_count + rep.passed_count;
    let failed_total = rep.regressed_count
        + rep.budget_exceeded_count
        + rep.output_mismatch_count
        + rep.error_count;

    let mut ln_sum = 0.0f64;
    let mut gm_count = 0usize;
    let mut worst_reg: Option<(&str, f64, Option<f64>)> = None;
    let mut max_rss: Option<(&str, f64)> = None;

    for r in &rep.results {
        if r.status == SuiteBenchStatus::Skipped {
            continue;
        }
        if r.passed {
            if let Some(ratio) = r.speedup_ratio {
                if ratio.is_finite() && ratio > 0.0 {
                    ln_sum += ratio.ln();
                    gm_count += 1;
                }
            }
        }
        if let Some(delta_pct) = r.wall_delta_pct {
            if delta_pct.is_finite() && delta_pct > 0.0 {
                let ratio_opt = r.speedup_ratio.filter(|v| v.is_finite() && *v > 0.0);
                let replace = match worst_reg {
                    None => true,
                    Some((prev_name, prev_pct, _)) => {
                        delta_pct > prev_pct
                            || ((delta_pct - prev_pct).abs() <= f64::EPSILON
                                && r.name.as_str() < prev_name)
                    }
                };
                if replace {
                    worst_reg = Some((r.name.as_str(), delta_pct, ratio_opt));
                }
            }
        }
        if let Some(rss_pct) = r.rss_delta_pct {
            if rss_pct.is_finite() {
                let replace = match max_rss {
                    None => true,
                    Some((prev_name, prev_pct)) => {
                        rss_pct > prev_pct
                            || ((rss_pct - prev_pct).abs() <= f64::EPSILON
                                && r.name.as_str() < prev_name)
                    }
                };
                if replace {
                    max_rss = Some((r.name.as_str(), rss_pct));
                }
            }
        }
    }

    let geomean_speedup_passing = if gm_count > 0 {
        let gm = (ln_sum / (gm_count as f64)).exp();
        gm.is_finite().then_some(gm)
    } else {
        None
    };

    SuiteSummary {
        config_path: rep.config_path.clone(),
        dry_run: rep.dry_run,
        passed: rep.passed,
        total_benches: rep.total_benches,
        selected_benches: rep.selected_benches,
        executed_benches: rep.executed_benches,
        passed_total,
        failed_total,
        improved_count: rep.improved_count,
        passed_count: rep.passed_count,
        regressed_count: rep.regressed_count,
        budget_exceeded_count: rep.budget_exceeded_count,
        output_mismatch_count: rep.output_mismatch_count,
        error_count: rep.error_count,
        skipped_count: rep.skipped_count,
        geomean_passing_count: gm_count,
        geomean_speedup_passing,
        worst_regression_name: worst_reg.map(|(n, _, _)| n.to_string()),
        worst_regression_pct: worst_reg.map(|(_, p, _)| p),
        worst_regression_ratio: worst_reg.and_then(|(_, _, r)| r),
        max_rss_delta_name: max_rss.map(|(n, _)| n.to_string()),
        max_rss_delta_pct: max_rss.map(|(_, p)| p),
    }
}

/// Parameters controlling an `oa suite` execution.
#[derive(Debug, Clone, Default)]
pub struct SuiteRunParams {
    pub config_path: String,
    pub filters: Vec<String>,
    pub tags: Vec<String>,
    pub dry_run: bool,
    pub fail_fast: bool,
    pub save_snapshots_dir: Option<String>,
    pub timeout_secs: Option<f64>,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
}

// ---------------------------------------------------------------------------
// Zero-dependency strict TOML subset parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum TomlValue {
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    Array(Vec<TomlValue>),
    InlineTable(BTreeMap<String, TomlValue>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Defaults,
    DefaultsEnv,
    Bench(usize),
    BenchEnv(usize),
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_basic = false;
    let mut in_literal = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_basic {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_basic = false;
            }
            i += 1;
            continue;
        }
        if in_literal {
            if b == b'\'' {
                in_literal = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_basic = true,
            b'\'' => in_literal = true,
            b'#' => return &line[..i],
            _ => {}
        }
        i += 1;
    }
    line
}

fn delimiter_balance(s: &str) -> (isize, isize, bool) {
    let bytes = s.as_bytes();
    let mut in_basic = false;
    let mut in_literal = false;
    let mut brackets: isize = 0;
    let mut braces: isize = 0;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_basic {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_basic = false;
            }
            i += 1;
            continue;
        }
        if in_literal {
            if b == b'\'' {
                in_literal = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_basic = true,
            b'\'' => in_literal = true,
            b'[' => brackets += 1,
            b']' => brackets -= 1,
            b'{' => braces += 1,
            b'}' => braces -= 1,
            _ => {}
        }
        i += 1;
    }
    (brackets, braces, in_basic || in_literal)
}

fn parse_toml_key(input: &str, line_no: usize) -> Result<(String, &str), String> {
    let s = input.trim_start();
    if s.starts_with('"') {
        return parse_basic_string(s, line_no);
    }
    if s.starts_with('\'') {
        return parse_literal_string(s, line_no);
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(s.len());
    if end == 0 {
        return Err(format!("line {line_no}: expected key name"));
    }
    Ok((s[..end].to_string(), &s[end..]))
}

fn parse_basic_string(input: &str, line_no: usize) -> Result<(String, &str), String> {
    let rest = input
        .strip_prefix('"')
        .ok_or_else(|| format!("line {line_no}: expected '\"'"))?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &rest[idx + 1..])),
            '\\' => {
                let Some((_, esc)) = chars.next() else {
                    return Err(format!("line {line_no}: unterminated escape in string"));
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    other => {
                        return Err(format!(
                            "line {line_no}: unsupported escape sequence '\\{other}' in string"
                        ));
                    }
                }
            }
            '\n' | '\r' => {
                return Err(format!("line {line_no}: unescaped newline in basic string"));
            }
            _ => out.push(c),
        }
    }
    Err(format!("line {line_no}: unterminated double-quoted string"))
}

fn parse_literal_string(input: &str, line_no: usize) -> Result<(String, &str), String> {
    let rest = input
        .strip_prefix('\'')
        .ok_or_else(|| format!("line {line_no}: expected '\\''"))?;
    if let Some(end) = rest.find('\'') {
        let content = &rest[..end];
        if content.contains('\n') || content.contains('\r') {
            return Err(format!("line {line_no}: newline in literal string"));
        }
        return Ok((content.to_string(), &rest[end + 1..]));
    }
    Err(format!("line {line_no}: unterminated single-quoted string"))
}

fn parse_toml_value(
    input: &str,
    line_no: usize,
    depth: usize,
) -> Result<(TomlValue, &str), String> {
    if depth > 8 {
        return Err(format!("line {line_no}: nesting depth exceeded"));
    }
    let s = input.trim_start();
    if s.is_empty() {
        return Err(format!("line {line_no}: missing value"));
    }
    if s.starts_with('"') {
        let (v, rest) = parse_basic_string(s, line_no)?;
        return Ok((TomlValue::Str(v), rest));
    }
    if s.starts_with('\'') {
        let (v, rest) = parse_literal_string(s, line_no)?;
        return Ok((TomlValue::Str(v), rest));
    }
    if let Some(mut rest) = s.strip_prefix('[') {
        let mut items = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                return Ok((TomlValue::Array(items), after));
            }
            let (item, after) = parse_toml_value(rest, line_no, depth + 1)?;
            items.push(item);
            rest = after.trim_start();
            if let Some(after_comma) = rest.strip_prefix(',') {
                rest = after_comma;
            } else if let Some(after_end) = rest.strip_prefix(']') {
                return Ok((TomlValue::Array(items), after_end));
            } else {
                return Err(format!(
                    "line {line_no}: expected ',' or ']' in array literal"
                ));
            }
        }
    }
    if let Some(mut rest) = s.strip_prefix('{') {
        let mut map = BTreeMap::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix('}') {
                return Ok((TomlValue::InlineTable(map), after));
            }
            let (k, after_key) = parse_toml_key(rest, line_no)?;
            let after_eq = after_key.trim_start().strip_prefix('=').ok_or_else(|| {
                format!("line {line_no}: expected '=' after key '{k}' in inline table")
            })?;
            let (v, after_val) = parse_toml_value(after_eq, line_no, depth + 1)?;
            if map.insert(k.clone(), v).is_some() {
                return Err(format!(
                    "line {line_no}: duplicate key '{k}' in inline table"
                ));
            }
            rest = after_val.trim_start();
            if let Some(after_comma) = rest.strip_prefix(',') {
                rest = after_comma;
            } else if let Some(after_end) = rest.strip_prefix('}') {
                return Ok((TomlValue::InlineTable(map), after_end));
            } else {
                return Err(format!(
                    "line {line_no}: expected ',' or '}}' in inline table"
                ));
            }
        }
    }

    // Bare scalar: bool, integer, or float
    let end = s
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}'))
        .unwrap_or(s.len());
    let token = &s[..end];
    let rest = &s[end..];
    if token == "true" {
        return Ok((TomlValue::Bool(true), rest));
    }
    if token == "false" {
        return Ok((TomlValue::Bool(false), rest));
    }

    let cleaned = token.replace('_', "");
    let lower = cleaned.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "nan" | "+nan" | "-nan" | "inf" | "+inf" | "-inf"
    ) {
        return Err(format!(
            "line {line_no}: non-finite float '{token}' is not allowed"
        ));
    }

    if !cleaned.contains('.') && !cleaned.contains('e') && !cleaned.contains('E') {
        if let Ok(iv) = cleaned.parse::<i64>() {
            return Ok((TomlValue::Int(iv), rest));
        }
    }
    if let Ok(fv) = cleaned.parse::<f64>() {
        if !fv.is_finite() {
            return Err(format!(
                "line {line_no}: non-finite float '{token}' is not allowed"
            ));
        }
        return Ok((TomlValue::Float(fv), rest));
    }

    Err(format!("line {line_no}: invalid value '{token}'"))
}

fn expect_str(val: TomlValue, key: &str, line_no: usize) -> Result<String, String> {
    match val {
        TomlValue::Str(s) => Ok(s),
        _ => Err(format!("line {line_no}: '{key}' must be a string")),
    }
}

fn expect_non_empty_str(val: TomlValue, key: &str, line_no: usize) -> Result<String, String> {
    let s = expect_str(val, key, line_no)?;
    if s.trim().is_empty() {
        return Err(format!("line {line_no}: '{key}' must not be empty"));
    }
    Ok(s)
}

fn expect_bool(val: TomlValue, key: &str, line_no: usize) -> Result<bool, String> {
    match val {
        TomlValue::Bool(b) => Ok(b),
        _ => Err(format!("line {line_no}: '{key}' must be a boolean")),
    }
}

fn expect_usize(val: TomlValue, key: &str, line_no: usize) -> Result<usize, String> {
    match val {
        TomlValue::Int(i) if i >= 0 => {
            usize::try_from(i).map_err(|_| format!("line {line_no}: '{key}' integer out of range"))
        }
        _ => Err(format!(
            "line {line_no}: '{key}' must be a non-negative integer"
        )),
    }
}

fn expect_u64_positive(val: TomlValue, key: &str, line_no: usize) -> Result<u64, String> {
    match val {
        TomlValue::Int(i) if i > 0 => Ok(i as u64),
        _ => Err(format!(
            "line {line_no}: '{key}' must be a positive integer"
        )),
    }
}

fn expect_f64(val: TomlValue, key: &str, line_no: usize) -> Result<f64, String> {
    let f = match val {
        TomlValue::Float(f) => f,
        TomlValue::Int(i) => i as f64,
        _ => return Err(format!("line {line_no}: '{key}' must be a number")),
    };
    if !f.is_finite() {
        return Err(format!("line {line_no}: '{key}' must be a finite number"));
    }
    Ok(f)
}

fn expect_string_array(val: TomlValue, key: &str, line_no: usize) -> Result<Vec<String>, String> {
    let TomlValue::Array(items) = val else {
        return Err(format!(
            "line {line_no}: '{key}' must be an array of strings"
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = expect_non_empty_str(item, key, line_no)?;
        out.push(s);
    }
    Ok(out)
}

fn expect_env_table(
    val: TomlValue,
    key: &str,
    line_no: usize,
) -> Result<BTreeMap<String, String>, String> {
    let TomlValue::InlineTable(tbl) = val else {
        return Err(format!(
            "line {line_no}: '{key}' must be an inline table of KEY = \"VALUE\" strings"
        ));
    };
    let mut out = BTreeMap::new();
    for (k, v) in tbl {
        let sv = expect_str(v, &format!("{key}.{k}"), line_no)?;
        out.insert(k, sv);
    }
    Ok(out)
}

fn validate_runs(runs: usize, line_no: usize) -> Result<usize, String> {
    if runs < 3 {
        return Err(format!(
            "line {line_no}: 'runs' must be at least 3 (got {runs})"
        ));
    }
    Ok(runs)
}

fn validate_threshold(threshold: f64, line_no: usize) -> Result<f64, String> {
    if !threshold.is_finite() || threshold < 0.0 {
        return Err(format!(
            "line {line_no}: 'threshold' must be a finite number >= 0 (got {threshold})"
        ));
    }
    Ok(threshold)
}

fn validate_suite_alpha(alpha: f64, line_no: usize) -> Result<f64, String> {
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return Err(format!(
            "line {line_no}: 'alpha' must be a finite number in (0, 1) (got {alpha})"
        ));
    }
    Ok(alpha)
}

struct PendingBench {
    header_line: usize,
    name: Option<String>,
    baseline: Option<String>,
    baseline_snapshot: Option<String>,
    candidate: Option<String>,
    prepare: Option<String>,
    cleanup: Option<String>,
    runs: Option<usize>,
    warmup: Option<usize>,
    metric: Option<MetricTarget>,
    threshold: Option<f64>,
    alpha: Option<f64>,
    check_output: Option<bool>,
    fail_on_regression: Option<bool>,
    pin_core: Option<usize>,
    timeout_secs: Option<f64>,
    max_wall_ms: Option<f64>,
    max_rss_kib: Option<u64>,
    cwd: Option<String>,
    tags: Vec<String>,
    env: BTreeMap<String, String>,
    seen_keys: BTreeSet<String>,
}

impl PendingBench {
    fn new(header_line: usize) -> Self {
        Self {
            header_line,
            name: None,
            baseline: None,
            baseline_snapshot: None,
            candidate: None,
            prepare: None,
            cleanup: None,
            runs: None,
            warmup: None,
            metric: None,
            threshold: None,
            alpha: None,
            check_output: None,
            fail_on_regression: None,
            pin_core: None,
            timeout_secs: None,
            max_wall_ms: None,
            max_rss_kib: None,
            cwd: None,
            tags: Vec::new(),
            env: BTreeMap::new(),
            seen_keys: BTreeSet::new(),
        }
    }
}

/// Parses and strictly validates an `oa.toml` benchmark suite configuration string.
pub fn parse_suite_toml(raw: &str) -> Result<SuiteConfig, String> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let raw_lines: Vec<&str> = text.lines().collect();
    if raw_lines.len() > MAX_TOML_LINES {
        return Err(format!(
            "oa.toml exceeds maximum line limit ({MAX_TOML_LINES})"
        ));
    }

    let mut defaults = SuiteDefaults::default();
    let mut saw_defaults = false;
    let mut defaults_keys: BTreeSet<String> = BTreeSet::new();
    let mut pending_benches: Vec<PendingBench> = Vec::new();
    let mut section = Section::None;

    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let start_line = idx + 1;
        let stripped = strip_toml_comment(raw_lines[idx]).trim();
        if stripped.is_empty() {
            idx += 1;
            continue;
        }

        // Section headers
        if stripped.starts_with('[') {
            if stripped.starts_with("[[") {
                let Some(inner) = stripped
                    .strip_prefix("[[")
                    .and_then(|s| s.strip_suffix("]]"))
                else {
                    return Err(format!(
                        "line {start_line}: malformed array-of-tables header '{stripped}'"
                    ));
                };
                match inner.trim() {
                    "bench" => {
                        if pending_benches.len() >= MAX_SUITE_BENCHES {
                            return Err(format!(
                                "line {start_line}: too many [[bench]] entries (limit {MAX_SUITE_BENCHES})"
                            ));
                        }
                        let bench_idx = pending_benches.len();
                        pending_benches.push(PendingBench::new(start_line));
                        section = Section::Bench(bench_idx);
                    }
                    other => {
                        return Err(format!(
                            "line {start_line}: unknown table array '[[{other}]]' (expected [[bench]])"
                        ));
                    }
                }
            } else {
                let Some(inner) = stripped.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                else {
                    return Err(format!(
                        "line {start_line}: malformed section header '{stripped}'"
                    ));
                };
                match inner.trim() {
                    "defaults" => {
                        if saw_defaults {
                            return Err(format!("line {start_line}: duplicate [defaults] section"));
                        }
                        saw_defaults = true;
                        section = Section::Defaults;
                    }
                    "defaults.env" => {
                        section = Section::DefaultsEnv;
                    }
                    "bench.env" => {
                        let Some(last) = pending_benches.len().checked_sub(1) else {
                            return Err(format!(
                                "line {start_line}: [bench.env] must follow a [[bench]] section"
                            ));
                        };
                        section = Section::BenchEnv(last);
                    }
                    other => {
                        return Err(format!(
                            "line {start_line}: unknown section '[{other}]' (supported: [defaults], [defaults.env], [[bench]], [bench.env])"
                        ));
                    }
                }
            }
            idx += 1;
            continue;
        }

        // Key = Value statement (join continuation lines for multi-line arrays / inline tables)
        let mut combined = stripped.to_string();
        let (mut brackets, mut braces, mut unclosed_quote) = delimiter_balance(&combined);
        while (brackets > 0 || braces > 0) && !unclosed_quote {
            idx += 1;
            if idx >= raw_lines.len() {
                return Err(format!(
                    "line {start_line}: unterminated multi-line array or inline table"
                ));
            }
            let next_part = strip_toml_comment(raw_lines[idx]).trim();
            if !next_part.is_empty() {
                combined.push(' ');
                combined.push_str(next_part);
                let (b, br, q) = delimiter_balance(&combined);
                brackets = b;
                braces = br;
                unclosed_quote = q;
            }
        }
        if brackets < 0 || braces < 0 {
            return Err(format!("line {start_line}: unmatched closing ']' or '}}'"));
        }

        let (key, after_key) = parse_toml_key(&combined, start_line)?;
        let after_eq = after_key
            .trim_start()
            .strip_prefix('=')
            .ok_or_else(|| format!("line {start_line}: expected '=' after key '{key}'"))?;
        let (val, trailing) = parse_toml_value(after_eq, start_line, 0)?;
        if !trailing.trim().is_empty() {
            return Err(format!(
                "line {start_line}: unexpected trailing tokens '{}'",
                trailing.trim()
            ));
        }

        match section {
            Section::None => {
                return Err(format!(
                    "line {start_line}: key '{key}' must appear inside [defaults] or [[bench]]"
                ));
            }
            Section::Defaults => {
                if !defaults_keys.insert(key.clone()) {
                    return Err(format!(
                        "line {start_line}: duplicate key '{key}' in [defaults]"
                    ));
                }
                match key.as_str() {
                    "runs" => {
                        defaults.runs =
                            validate_runs(expect_usize(val, "runs", start_line)?, start_line)?
                    }
                    "warmup" => defaults.warmup = expect_usize(val, "warmup", start_line)?,
                    "metric" => {
                        let m = expect_non_empty_str(val, "metric", start_line)?;
                        defaults.metric = MetricTarget::parse_str(&m)
                            .map_err(|e| format!("line {start_line}: {e}"))?;
                    }
                    "threshold" => {
                        defaults.threshold = validate_threshold(
                            expect_f64(val, "threshold", start_line)?,
                            start_line,
                        )?;
                    }
                    "alpha" => {
                        defaults.alpha = validate_suite_alpha(
                            expect_f64(val, "alpha", start_line)?,
                            start_line,
                        )?;
                    }
                    "check_output" => {
                        defaults.check_output = expect_bool(val, "check_output", start_line)?;
                    }
                    "fail_on_regression" => {
                        defaults.fail_on_regression =
                            expect_bool(val, "fail_on_regression", start_line)?;
                    }
                    "pin_core" => {
                        defaults.pin_core = Some(expect_usize(val, "pin_core", start_line)?);
                    }
                    "timeout_secs" => {
                        let v = expect_f64(val, "timeout_secs", start_line)?;
                        validate_timeout_secs(v).map_err(|e| format!("line {start_line}: {e}"))?;
                        defaults.timeout_secs = Some(v);
                    }
                    "prepare" => {
                        defaults.prepare = Some(expect_non_empty_str(val, "prepare", start_line)?);
                    }
                    "cleanup" => {
                        defaults.cleanup = Some(expect_non_empty_str(val, "cleanup", start_line)?);
                    }
                    "env" => {
                        let tbl = expect_env_table(val, "env", start_line)?;
                        for (ek, ev) in tbl {
                            defaults.env.insert(ek, ev);
                        }
                    }
                    other => {
                        return Err(format!(
                            "line {start_line}: unknown key '{other}' in [defaults]"
                        ));
                    }
                }
            }
            Section::DefaultsEnv => {
                let sv = expect_str(val, &key, start_line)?;
                defaults.env.insert(key, sv);
            }
            Section::Bench(bidx) => {
                let bench = &mut pending_benches[bidx];
                if !bench.seen_keys.insert(key.clone()) {
                    return Err(format!(
                        "line {start_line}: duplicate key '{key}' in [[bench]]"
                    ));
                }
                match key.as_str() {
                    "name" => bench.name = Some(expect_non_empty_str(val, "name", start_line)?),
                    "baseline" => {
                        bench.baseline = Some(expect_non_empty_str(val, "baseline", start_line)?);
                    }
                    "baseline_snapshot" => {
                        bench.baseline_snapshot =
                            Some(expect_non_empty_str(val, "baseline_snapshot", start_line)?);
                    }
                    "candidate" => {
                        bench.candidate = Some(expect_non_empty_str(val, "candidate", start_line)?);
                    }
                    "prepare" => {
                        bench.prepare = Some(expect_non_empty_str(val, "prepare", start_line)?);
                    }
                    "cleanup" => {
                        bench.cleanup = Some(expect_non_empty_str(val, "cleanup", start_line)?);
                    }
                    "runs" => {
                        bench.runs = Some(validate_runs(
                            expect_usize(val, "runs", start_line)?,
                            start_line,
                        )?);
                    }
                    "warmup" => bench.warmup = Some(expect_usize(val, "warmup", start_line)?),
                    "metric" => {
                        let m = expect_non_empty_str(val, "metric", start_line)?;
                        bench.metric = Some(
                            MetricTarget::parse_str(&m)
                                .map_err(|e| format!("line {start_line}: {e}"))?,
                        );
                    }
                    "threshold" => {
                        bench.threshold = Some(validate_threshold(
                            expect_f64(val, "threshold", start_line)?,
                            start_line,
                        )?);
                    }
                    "alpha" => {
                        bench.alpha = Some(validate_suite_alpha(
                            expect_f64(val, "alpha", start_line)?,
                            start_line,
                        )?);
                    }
                    "check_output" => {
                        bench.check_output = Some(expect_bool(val, "check_output", start_line)?);
                    }
                    "fail_on_regression" => {
                        bench.fail_on_regression =
                            Some(expect_bool(val, "fail_on_regression", start_line)?);
                    }
                    "pin_core" => {
                        bench.pin_core = Some(expect_usize(val, "pin_core", start_line)?);
                    }
                    "timeout_secs" => {
                        let v = expect_f64(val, "timeout_secs", start_line)?;
                        validate_timeout_secs(v).map_err(|e| format!("line {start_line}: {e}"))?;
                        bench.timeout_secs = Some(v);
                    }
                    "max_wall_ms" => {
                        let v = expect_f64(val, "max_wall_ms", start_line)?;
                        if v <= 0.0 {
                            return Err(format!(
                                "line {start_line}: 'max_wall_ms' must be > 0 (got {v})"
                            ));
                        }
                        bench.max_wall_ms = Some(v);
                    }
                    "max_rss_kib" => {
                        bench.max_rss_kib =
                            Some(expect_u64_positive(val, "max_rss_kib", start_line)?);
                    }
                    "cwd" => bench.cwd = Some(expect_non_empty_str(val, "cwd", start_line)?),
                    "tags" => bench.tags = expect_string_array(val, "tags", start_line)?,
                    "env" => {
                        let tbl = expect_env_table(val, "env", start_line)?;
                        for (ek, ev) in tbl {
                            bench.env.insert(ek, ev);
                        }
                    }
                    other => {
                        return Err(format!(
                            "line {start_line}: unknown key '{other}' in [[bench]]"
                        ));
                    }
                }
            }
            Section::BenchEnv(bidx) => {
                let sv = expect_str(val, &key, start_line)?;
                pending_benches[bidx].env.insert(key, sv);
            }
        }

        idx += 1;
    }

    if pending_benches.is_empty() {
        return Err("oa.toml must define at least one [[bench]] entry".to_string());
    }

    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut benches = Vec::with_capacity(pending_benches.len());
    for pb in pending_benches {
        let line = pb.header_line;
        let name = pb
            .name
            .ok_or_else(|| format!("line {line}: [[bench]] missing required field 'name'"))?;
        if !seen_names.insert(name.clone()) {
            return Err(format!("line {line}: duplicate benchmark name '{name}'"));
        }
        let candidate = pb.candidate.ok_or_else(|| {
            format!("line {line}: [[bench]] '{name}' missing required field 'candidate'")
        })?;
        match (&pb.baseline, &pb.baseline_snapshot) {
            (None, None) => {
                return Err(format!(
                    "line {line}: [[bench]] '{name}' requires either 'baseline' or 'baseline_snapshot'"
                ));
            }
            (Some(_), Some(_)) => {
                return Err(format!(
                    "line {line}: [[bench]] '{name}' cannot specify both 'baseline' and 'baseline_snapshot'"
                ));
            }
            _ => {}
        }
        benches.push(SuiteBenchConfig {
            name,
            baseline: pb.baseline,
            baseline_snapshot: pb.baseline_snapshot,
            candidate,
            prepare: pb.prepare,
            cleanup: pb.cleanup,
            runs: pb.runs,
            warmup: pb.warmup,
            metric: pb.metric,
            threshold: pb.threshold,
            alpha: pb.alpha,
            check_output: pb.check_output,
            fail_on_regression: pb.fail_on_regression,
            pin_core: pb.pin_core,
            timeout_secs: pb.timeout_secs,
            max_wall_ms: pb.max_wall_ms,
            max_rss_kib: pb.max_rss_kib,
            cwd: pb.cwd,
            tags: pb.tags,
            env: pb.env,
        });
    }

    Ok(SuiteConfig { defaults, benches })
}

/// Loads and validates an `oa.toml` configuration file from disk.
pub fn load_suite_config(path: &Path) -> Result<SuiteConfig, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read suite config '{}': {e}", path.display()))?;
    parse_suite_toml(&raw).map_err(|e| format!("{}:{e}", path.display()))
}

const STARTER_SUITE_TOML: &str = r#"# oa benchmark suite configuration
# Validate: oa suite --dry-run
# Run gate: oa suite --format html --out suite.html

[defaults]
runs = 10
warmup = 2
metric = "wall"         # "wall" | "rss" | "pareto"
threshold = 5.0         # Allowed slowdown percent before flagging regression
alpha = 0.01            # Mann-Whitney U two-sided significance threshold
check_output = true     # Require identical stdout SHA-256 between baseline and candidate
fail_on_regression = true
# Optional per-run prepare command executed before each warmup and timed sample:
# prepare = "rm -rf .cache"

[defaults.env]
# Pin thread pools or deterministic seeds across benchmark runs:
# RAYON_NUM_THREADS = "1"
# PYTHONHASHSEED = "0"

[[bench]]
name = "core_workload"
baseline = "python3 -c \"print(sum(i * i for i in range(200000)))\""
candidate = "python3 -c \"print(sum(i * i for i in range(200000)))\""
# Optional absolute performance budgets:
# max_wall_ms = 250.0
# max_rss_kib = 65536
tags = ["core", "cpu"]

[[bench]]
name = "memory_workload"
baseline = "python3 -c \"print(len([i for i in range(50000)]))\""
candidate = "python3 -c \"print(len([i for i in range(50000)]))\""
metric = "pareto"
threshold = 5.0
# Or compare against a saved snapshot captured on main:
# baseline_snapshot = "snapshots/memory_workload.json"
tags = ["memory"]
"#;

/// Returns a clean, documented starter `oa.toml` template that passes `oa suite --dry-run`.
pub fn render_starter_suite_toml() -> &'static str {
    STARTER_SUITE_TOML
}

/// Writes a starter `oa.toml` file to `path`, refusing to overwrite existing files unless `force` is true.
pub fn init_suite_config(path: &Path, force: bool) -> Result<bool, String> {
    let existed = path.exists();
    if existed && !force {
        return Err(format!(
            "refusing to overwrite existing '{}' (pass --force to overwrite)",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create directory '{}' for suite config: {e}",
                    parent.display()
                )
            })?;
        }
    }
    fs::write(path, render_starter_suite_toml()).map_err(|e| {
        format!(
            "failed to write starter suite config '{}': {e}",
            path.display()
        )
    })?;
    Ok(existed)
}

// ---------------------------------------------------------------------------
// Glob matching & selection helpers
// ---------------------------------------------------------------------------

/// Iterative wildcard matcher supporting `*` (0+ chars) and `?` (single char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn bench_matches_filters(bench: &SuiteBenchConfig, filters: &[String], tags: &[String]) -> bool {
    if !filters.is_empty() {
        let matched = filters.iter().any(|f| {
            if f.contains('*') || f.contains('?') {
                glob_match(f, &bench.name)
            } else {
                bench.name == *f || bench.name.contains(f.as_str())
            }
        });
        if !matched {
            return false;
        }
    }
    if !tags.is_empty() {
        let matched = tags.iter().any(|t| bench.tags.iter().any(|bt| bt == t));
        if !matched {
            return false;
        }
    }
    true
}

/// Converts a benchmark name into a cross-platform Windows/Unix-safe snapshot filename stem.
pub fn safe_snapshot_stem(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "bench".to_string()
    } else {
        trimmed.to_string()
    }
}

fn resolve_relative_path(base_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

fn wall_stats_from_compare(res: &CompareResult) -> (f64, f64, f64) {
    let wall_st = if res.metric == MetricTarget::Rss {
        res.secondary_stats.as_ref().unwrap_or(&res.stats)
    } else {
        &res.stats
    };
    let base_ms = wall_st.baseline.median_ms;
    let cand_ms = wall_st.candidate.median_ms;
    let delta_pct = if base_ms.is_finite() && cand_ms.is_finite() && base_ms > 0.0 {
        ((cand_ms - base_ms) / base_ms) * 100.0
    } else {
        0.0
    };
    (base_ms, cand_ms, delta_pct)
}

fn rss_delta_from_compare(res: &CompareResult) -> Option<f64> {
    match (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        (Some(a), Some(b)) if a > 0 => Some(((b as f64 - a as f64) / a as f64) * 100.0),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Suite runner
// ---------------------------------------------------------------------------

/// Loads `oa.toml`, applies filters/tags, runs interleaved comparisons and budgets, and returns a `SuiteReport`.
pub fn run_suite(params: SuiteRunParams) -> Result<SuiteReport, String> {
    let cfg_path_str = if params.config_path.trim().is_empty() {
        "oa.toml".to_string()
    } else {
        params.config_path.clone()
    };
    let cfg_path = Path::new(&cfg_path_str);
    let config = load_suite_config(cfg_path)?;
    let cfg_dir = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let total_benches = config.benches.len();
    let mut selected: Vec<&SuiteBenchConfig> = Vec::with_capacity(total_benches);
    let mut filtered_out_benches: Vec<String> = Vec::new();
    for b in &config.benches {
        if bench_matches_filters(b, &params.filters, &params.tags) {
            selected.push(b);
        } else {
            filtered_out_benches.push(b.name.clone());
        }
    }
    if selected.is_empty() {
        return Err(format!(
            "no benchmarks matched filters={:?} tags={:?} in '{}'",
            params.filters, params.tags, cfg_path_str
        ));
    }

    let host = collect_host_info();
    let env_warnings = collect_env_audit().warnings;
    let defaults = &config.defaults;

    let mut results = Vec::with_capacity(selected.len());
    let mut stop_remaining = false;

    let mut improved_count = 0usize;
    let mut passed_count = 0usize;
    let mut regressed_count = 0usize;
    let mut budget_exceeded_count = 0usize;
    let mut output_mismatch_count = 0usize;
    let mut error_count = 0usize;
    let mut skipped_count = 0usize;
    let mut executed_benches = 0usize;

    for bench in &selected {
        let runs = bench.runs.unwrap_or(defaults.runs);
        let warmup = bench.warmup.unwrap_or(defaults.warmup);
        let metric = bench.metric.unwrap_or(defaults.metric);
        let threshold = bench.threshold.unwrap_or(defaults.threshold);
        let alpha = bench.alpha.unwrap_or(defaults.alpha);
        let check_output = bench.check_output.unwrap_or(defaults.check_output);
        let fail_on_regression = bench
            .fail_on_regression
            .unwrap_or(defaults.fail_on_regression);
        let pin_core = bench.pin_core.or(defaults.pin_core);
        let timeout_secs = bench
            .timeout_secs
            .or(defaults.timeout_secs)
            .or(params.timeout_secs);
        let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
        let prepare_cmd = match bench
            .prepare
            .as_deref()
            .or(defaults.prepare.as_deref())
            .or(params.prepare_cmd.as_deref())
        {
            Some(raw) => Some(normalize_prepare_cmd(raw)?),
            None => None,
        };
        let cleanup_cmd = match bench
            .cleanup
            .as_deref()
            .or(defaults.cleanup.as_deref())
            .or(params.cleanup_cmd.as_deref())
        {
            Some(raw) => Some(normalize_cleanup_cmd(raw)?),
            None => None,
        };

        if params.dry_run || stop_remaining {
            skipped_count += 1;
            results.push(SuiteBenchResult {
                name: bench.name.clone(),
                status: SuiteBenchStatus::Skipped,
                passed: true,
                metric,
                runs,
                warmup,
                threshold,
                alpha,
                check_output,
                baseline: bench.baseline.clone(),
                baseline_snapshot: bench.baseline_snapshot.clone(),
                candidate: bench.candidate.clone(),
                tags: bench.tags.clone(),
                max_wall_ms: bench.max_wall_ms,
                max_rss_kib: bench.max_rss_kib,
                verdict: None,
                baseline_median_ms: None,
                candidate_median_ms: None,
                wall_delta_pct: None,
                speedup_ratio: None,
                ci95_low: None,
                ci95_high: None,
                mann_whitney_p: None,
                baseline_peak_rss_kib: None,
                candidate_peak_rss_kib: None,
                rss_delta_pct: None,
                outputs_identical: None,
                stdout_sha256_a: None,
                stdout_sha256_b: None,
                wall_regressed: false,
                rss_regressed: false,
                wall_budget_exceeded: false,
                rss_budget_exceeded: false,
                output_mismatch: false,
                failure_reasons: Vec::new(),
                warnings: Vec::new(),
                snapshot_path: None,
            });
            continue;
        }

        let work_dir = match bench.cwd {
            Some(ref rel) => resolve_relative_path(&cfg_dir, rel),
            None => cfg_dir.clone(),
        };
        let work_dir_str = work_dir.to_string_lossy().into_owned();

        let mut merged_env = defaults.env.clone();
        for (k, v) in &bench.env {
            merged_env.insert(k.clone(), v.clone());
        }
        let env_vars: Vec<(String, String)> = merged_env.into_iter().collect();

        let min_speedup = (1.0 + threshold / 100.0).max(1.001);
        let guardrail = (metric == MetricTarget::Pareto).then_some(1.0 + threshold / 100.0);

        let cmp_outcome = if let Some(ref snap_rel) = bench.baseline_snapshot {
            let snap_path = resolve_relative_path(&cfg_dir, snap_rel);
            compare_against_snapshot(CompareSnapshotParams {
                path: Some(work_dir_str),
                baseline_snapshot: snap_path.to_string_lossy().into_owned(),
                cmd: bench.candidate.clone(),
                prepare_cmd,
                cleanup_cmd,
                label: Some(bench.name.clone()),
                env_vars,
                metric,
                max_rss_regression: guardrail,
                max_wall_regression: guardrail,
                pairs: runs,
                warmup,
                min_speedup,
                alpha,
                pin_core,
                check_output: false,
            })
        } else {
            let base_cmd = bench.baseline.clone().unwrap_or_default();
            compare_commands_with_candidate_snapshot(
                CompareParams {
                    path: Some(work_dir_str),
                    cmd_a: base_cmd,
                    cmd_b: bench.candidate.clone(),
                    prepare_cmd,
                    cleanup_cmd,
                    env_vars,
                    metric,
                    max_rss_regression: guardrail,
                    max_wall_regression: guardrail,
                    pairs: runs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output: false,
                    heap_track: false,
                },
                bench.name.clone(),
            )
        };

        executed_benches += 1;

        match cmp_outcome {
            Err(err) => {
                error_count += 1;
                results.push(SuiteBenchResult {
                    name: bench.name.clone(),
                    status: SuiteBenchStatus::Error,
                    passed: false,
                    metric,
                    runs,
                    warmup,
                    threshold,
                    alpha,
                    check_output,
                    baseline: bench.baseline.clone(),
                    baseline_snapshot: bench.baseline_snapshot.clone(),
                    candidate: bench.candidate.clone(),
                    tags: bench.tags.clone(),
                    max_wall_ms: bench.max_wall_ms,
                    max_rss_kib: bench.max_rss_kib,
                    verdict: None,
                    baseline_median_ms: None,
                    candidate_median_ms: None,
                    wall_delta_pct: None,
                    speedup_ratio: None,
                    ci95_low: None,
                    ci95_high: None,
                    mann_whitney_p: None,
                    baseline_peak_rss_kib: None,
                    candidate_peak_rss_kib: None,
                    rss_delta_pct: None,
                    outputs_identical: None,
                    stdout_sha256_a: None,
                    stdout_sha256_b: None,
                    wall_regressed: false,
                    rss_regressed: false,
                    wall_budget_exceeded: false,
                    rss_budget_exceeded: false,
                    output_mismatch: false,
                    failure_reasons: vec![err],
                    warnings: Vec::new(),
                    snapshot_path: None,
                });
                if params.fail_fast {
                    stop_remaining = true;
                }
            }
            Ok((res, cand_snap)) => {
                let mut saved_path: Option<String> = None;
                let mut warnings = res.warnings.clone();
                if let Some(ref snap_dir) = params.save_snapshots_dir {
                    let target = Path::new(snap_dir)
                        .join(format!("{}.json", safe_snapshot_stem(&bench.name)));
                    save_snapshot(&target, &cand_snap)?;
                    saved_path = Some(target.to_string_lossy().into_owned());
                }

                let (base_ms, cand_ms, wall_delta_pct) = wall_stats_from_compare(&res);
                let rss_delta_pct = rss_delta_from_compare(&res);

                let output_mismatch = check_output && !res.outputs_identical;
                let wall_budget_exceeded = bench
                    .max_wall_ms
                    .map(|limit| cand_ms.is_finite() && cand_ms > limit)
                    .unwrap_or(false);
                let rss_budget_exceeded = match (bench.max_rss_kib, res.peak_rss_b_kb) {
                    (Some(limit), Some(actual)) => actual > limit,
                    (Some(_), None) => {
                        warnings.push(
                            "max_rss_kib budget configured but Peak RSS was unavailable on this host"
                                .to_string(),
                        );
                        false
                    }
                    _ => false,
                };

                let mut wall_regressed = false;
                let mut rss_regressed = false;
                if fail_on_regression && res.verdict == BenchVerdict::Slower {
                    match metric {
                        MetricTarget::Wall => wall_regressed = true,
                        MetricTarget::Rss => rss_regressed = true,
                        MetricTarget::Pareto => {
                            if res.stats.verdict == BenchVerdict::Slower
                                || wall_delta_pct > threshold
                            {
                                wall_regressed = true;
                            }
                            if res
                                .secondary_stats
                                .as_ref()
                                .map(|s| s.verdict == BenchVerdict::Slower)
                                .unwrap_or(false)
                                || rss_delta_pct.map(|d| d > threshold).unwrap_or(false)
                            {
                                rss_regressed = true;
                            }
                            if !wall_regressed && !rss_regressed {
                                wall_regressed = true;
                            }
                        }
                    }
                }

                let mut failure_reasons = Vec::new();
                if output_mismatch {
                    failure_reasons.push(format!(
                        "stdout SHA-256 mismatch (baseline {}.. vs candidate {}..)",
                        hash_prefix(&res.stdout_sha256_a, 16),
                        hash_prefix(&res.stdout_sha256_b, 16)
                    ));
                }
                if wall_budget_exceeded {
                    if let Some(limit) = bench.max_wall_ms {
                        failure_reasons.push(format!(
                            "candidate median wall time {cand_ms:.2} ms exceeds max_wall_ms budget {limit:.2} ms"
                        ));
                    }
                }
                if rss_budget_exceeded {
                    if let (Some(limit), Some(actual)) = (bench.max_rss_kib, res.peak_rss_b_kb) {
                        failure_reasons.push(format!(
                            "candidate peak RSS {actual} KiB exceeds max_rss_kib budget {limit} KiB"
                        ));
                    }
                }
                if wall_regressed || rss_regressed {
                    failure_reasons.push(res.reason.clone().unwrap_or_else(|| {
                        format!(
                            "statistically significant regression ({:.2}x, p={:.4})",
                            res.stats.paired_ratio_median, res.stats.mann_whitney_p
                        )
                    }));
                }

                let status = if output_mismatch {
                    output_mismatch_count += 1;
                    SuiteBenchStatus::OutputMismatch
                } else if wall_budget_exceeded || rss_budget_exceeded {
                    budget_exceeded_count += 1;
                    SuiteBenchStatus::BudgetExceeded
                } else if wall_regressed || rss_regressed {
                    regressed_count += 1;
                    SuiteBenchStatus::Regressed
                } else if res.verdict == BenchVerdict::Faster {
                    improved_count += 1;
                    SuiteBenchStatus::Improved
                } else {
                    passed_count += 1;
                    SuiteBenchStatus::Passed
                };
                let passed = !status.is_failure();

                results.push(SuiteBenchResult {
                    name: bench.name.clone(),
                    status,
                    passed,
                    metric,
                    runs,
                    warmup,
                    threshold,
                    alpha,
                    check_output,
                    baseline: bench.baseline.clone(),
                    baseline_snapshot: bench.baseline_snapshot.clone(),
                    candidate: bench.candidate.clone(),
                    tags: bench.tags.clone(),
                    max_wall_ms: bench.max_wall_ms,
                    max_rss_kib: bench.max_rss_kib,
                    verdict: Some(res.verdict),
                    baseline_median_ms: Some(base_ms),
                    candidate_median_ms: Some(cand_ms),
                    wall_delta_pct: Some(wall_delta_pct),
                    speedup_ratio: Some(res.stats.paired_ratio_median),
                    ci95_low: Some(res.stats.ci95_low),
                    ci95_high: Some(res.stats.ci95_high),
                    mann_whitney_p: Some(res.stats.mann_whitney_p),
                    baseline_peak_rss_kib: res.peak_rss_a_kb,
                    candidate_peak_rss_kib: res.peak_rss_b_kb,
                    rss_delta_pct,
                    outputs_identical: Some(res.outputs_identical),
                    stdout_sha256_a: Some(res.stdout_sha256_a),
                    stdout_sha256_b: Some(res.stdout_sha256_b),
                    wall_regressed,
                    rss_regressed,
                    wall_budget_exceeded,
                    rss_budget_exceeded,
                    output_mismatch,
                    failure_reasons,
                    warnings,
                    snapshot_path: saved_path,
                });

                if !passed && params.fail_fast {
                    stop_remaining = true;
                }
            }
        }
    }

    let overall_passed = regressed_count == 0
        && budget_exceeded_count == 0
        && output_mismatch_count == 0
        && error_count == 0;

    Ok(SuiteReport {
        config_path: cfg_path_str,
        host,
        dry_run: params.dry_run,
        passed: overall_passed,
        total_benches,
        selected_benches: selected.len(),
        executed_benches,
        improved_count,
        passed_count,
        regressed_count,
        budget_exceeded_count,
        output_mismatch_count,
        error_count,
        skipped_count,
        results,
        filtered_out_benches,
        env_warnings,
    })
}

// ---------------------------------------------------------------------------
// Text, Markdown, and SARIF 2.1.0 renderers
// ---------------------------------------------------------------------------

/// Renders a human-readable terminal table for `oa suite`.
pub fn render_suite_text(rep: &SuiteReport) -> String {
    let mut out = String::with_capacity(768 + rep.results.len() * 140);
    let mode_tag = if rep.dry_run {
        "DRY RUN"
    } else if rep.passed {
        "PASS"
    } else {
        "FAIL"
    };
    let _ = writeln!(
        out,
        "oa suite [{mode_tag}] {} ({}/{} benchmarks selected)",
        rep.config_path, rep.selected_benches, rep.total_benches
    );
    let _ = writeln!(
        out,
        "Host   : {} {} | {}, {} CPUs",
        rep.host.os, rep.host.arch, rep.host.cpu_model, rep.host.logical_cpus
    );
    let _ = writeln!(
        out,
        "Summary: {} improved | {} passed | {} regressed | {} budget | {} mismatch | {} error | {} skipped",
        rep.improved_count,
        rep.passed_count,
        rep.regressed_count,
        rep.budget_exceeded_count,
        rep.output_mismatch_count,
        rep.error_count,
        rep.skipped_count
    );

    if rep.dry_run {
        let _ = writeln!(out, "\nExecution plan ({} benchmarks):", rep.results.len());
        for (i, r) in rep.results.iter().enumerate() {
            let src = r
                .baseline_snapshot
                .as_ref()
                .map(|s| format!("snapshot:{s}"))
                .or_else(|| r.baseline.clone())
                .unwrap_or_default();
            let mut budgets = Vec::new();
            if let Some(w) = r.max_wall_ms {
                budgets.push(format!("max_wall<={w:.1}ms"));
            }
            if let Some(m) = r.max_rss_kib {
                budgets.push(format!("max_rss<={m}KiB"));
            }
            let budget_str = if budgets.is_empty() {
                String::new()
            } else {
                format!(" | budgets: {}", budgets.join(", "))
            };
            let _ = writeln!(
                out,
                "  {}. {} [metric={:?}, runs={}, warmup={}, threshold={:.1}%, check_output={}]{}",
                i + 1,
                r.name,
                r.metric,
                r.runs,
                r.warmup,
                r.threshold,
                r.check_output,
                budget_str
            );
            let _ = writeln!(out, "     base: {src}");
            let _ = writeln!(out, "     cand: {}", r.candidate);
        }
        return out;
    }

    let _ = writeln!(
        out,
        "\n{:<10} {:<24} {:>10} {:>10} {:>8} {:>8} {:>10}  Output",
        "Status", "Benchmark", "Base ms", "Cand ms", "Ratio", "p-val", "Peak RSS"
    );
    let _ = writeln!(out, "{}", "-".repeat(94));
    for r in &rep.results {
        let base_s = r
            .baseline_median_ms
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let cand_s = r
            .candidate_median_ms
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let ratio_s = r
            .speedup_ratio
            .map(|v| format!("{v:.2}x"))
            .unwrap_or_else(|| "-".to_string());
        let p_s = r
            .mann_whitney_p
            .map(|v| format!("{v:.4}"))
            .unwrap_or_else(|| "-".to_string());
        let rss_s = r
            .candidate_peak_rss_kib
            .map(|kb| format!("{kb} KiB"))
            .unwrap_or_else(|| "-".to_string());
        let eq_s = match r.outputs_identical {
            Some(true) => "match",
            Some(false) => "DIFFERS",
            None => "-",
        };
        let _ = writeln!(
            out,
            "{:<10} {:<24} {:>10} {:>10} {:>8} {:>8} {:>10}  {}",
            r.status.label(),
            r.name,
            base_s,
            cand_s,
            ratio_s,
            p_s,
            rss_s,
            eq_s
        );
        for reason in &r.failure_reasons {
            let _ = writeln!(out, "  -> {reason}");
        }
        if let Some(ref snap) = r.snapshot_path {
            let _ = writeln!(out, "  snapshot: {snap}");
        }
    }
    for w in &rep.env_warnings {
        let _ = writeln!(out, "EnvWarn: {w}");
    }
    out
}

/// Renders a GitHub-flavored Markdown dashboard table for `oa suite --format md`.
pub fn render_suite_markdown(rep: &SuiteReport) -> String {
    let mut out = String::with_capacity(768 + rep.results.len() * 140);
    let badge = if rep.dry_run {
        "DRY RUN"
    } else if rep.passed {
        "PASS"
    } else {
        "FAIL"
    };
    let _ = writeln!(out, "# oa Suite Report (`{badge}`)\n");
    let _ = writeln!(
        out,
        "- Config: {} ({}/{} benchmarks selected)",
        format_md_code_span(&rep.config_path, false),
        rep.selected_benches,
        rep.total_benches
    );
    let _ = writeln!(
        out,
        "- Host: {} {} ({}, {} CPUs)",
        rep.host.os, rep.host.arch, rep.host.cpu_model, rep.host.logical_cpus
    );
    let _ = writeln!(
        out,
        "- Summary: **{} improved**, **{} passed**, **{} regressed**, **{} budget exceeded**, **{} output mismatch**, {} error, {} skipped\n",
        rep.improved_count,
        rep.passed_count,
        rep.regressed_count,
        rep.budget_exceeded_count,
        rep.output_mismatch_count,
        rep.error_count,
        rep.skipped_count
    );

    let _ = writeln!(
        out,
        "| Status | Benchmark | Metric | Base (ms) | Cand (ms) | Ratio | p-value | Peak RSS | Output |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |"
    );
    for r in &rep.results {
        let base_s = r
            .baseline_median_ms
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let cand_s = r
            .candidate_median_ms
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let ratio_s = r
            .speedup_ratio
            .map(|v| format!("**{v:.2}x**"))
            .unwrap_or_else(|| "-".to_string());
        let p_s = r
            .mann_whitney_p
            .map(|v| format!("{v:.4}"))
            .unwrap_or_else(|| "-".to_string());
        let rss_s = r
            .candidate_peak_rss_kib
            .map(|kb| format!("{kb} KiB"))
            .unwrap_or_else(|| "-".to_string());
        let eq_s = match r.outputs_identical {
            Some(true) => "identical",
            Some(false) => "differs",
            None => "-",
        };
        let _ = writeln!(
            out,
            "| {} | {} | {:?} | {} | {} | {} | {} | {} | {} |",
            r.status.label(),
            format_md_code_span(&r.name, true),
            r.metric,
            base_s,
            cand_s,
            ratio_s,
            p_s,
            rss_s,
            eq_s
        );
    }

    let failures: Vec<&SuiteBenchResult> = rep
        .results
        .iter()
        .filter(|r| !r.failure_reasons.is_empty())
        .collect();
    if !failures.is_empty() {
        let _ = writeln!(out, "\n### Gate Failures\n");
        for f in failures {
            for reason in &f.failure_reasons {
                let _ = writeln!(
                    out,
                    "- **{}** ({}): {}",
                    escape_md_table_cell(&f.name),
                    f.status.label(),
                    escape_md_table_cell(reason)
                );
            }
        }
    }
    out
}

fn suite_sarif_rules_json() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "OA001",
            "name": "WallTimeRegression",
            "shortDescription": {
                "text": "Statistically significant wall-time performance regression"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "regression"] }
        },
        {
            "id": "OA002",
            "name": "PeakRssRegression",
            "shortDescription": {
                "text": "Peak RSS memory regression exceeded threshold"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "memory", "regression"] }
        },
        {
            "id": "OA003",
            "name": "EquivalenceMismatch",
            "shortDescription": {
                "text": "Behavioral equivalence check failed (stdout SHA-256 mismatch)"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["correctness", "equivalence"] }
        },
        {
            "id": "OA004",
            "name": "CheatGuardViolation",
            "shortDescription": {
                "text": "Cheat Guard or benchmark execution integrity failure"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["integrity", "cheat-guard"] }
        },
        {
            "id": "OA005",
            "name": "BudgetExceeded",
            "shortDescription": {
                "text": "Absolute wall-time or peak RSS performance budget exceeded"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "budget"] }
        }
    ])
}

/// Renders a SARIF 2.1.0 JSON report for `oa suite --format sarif` using rules `OA001..OA005`.
pub fn render_suite_sarif(rep: &SuiteReport) -> String {
    let uri = if rep.config_path.trim().is_empty() {
        "oa.toml"
    } else {
        rep.config_path.as_str()
    };

    let mut sarif_results = Vec::new();
    let push_entry =
        |out: &mut Vec<serde_json::Value>, rule_id: &str, bench: &SuiteBenchResult, msg: String| {
            out.push(serde_json::json!({
                "ruleId": rule_id,
                "level": "error",
                "message": { "text": msg },
                "locations": [
                    {
                        "physicalLocation": {
                            "artifactLocation": { "uri": uri }
                        }
                    }
                ],
                "properties": {
                    "benchmark": bench.name,
                    "status": bench.status,
                    "metric": bench.metric,
                    "baseline_median_ms": bench.baseline_median_ms,
                    "candidate_median_ms": bench.candidate_median_ms,
                    "speedup_ratio": bench.speedup_ratio,
                    "mann_whitney_p": bench.mann_whitney_p,
                    "candidate_peak_rss_kib": bench.candidate_peak_rss_kib,
                    "max_wall_ms": bench.max_wall_ms,
                    "max_rss_kib": bench.max_rss_kib
                }
            }));
        };

    for r in &rep.results {
        if r.output_mismatch {
            push_entry(
                &mut sarif_results,
                "OA003",
                r,
                format!(
                    "Benchmark '{}' failed stdout SHA-256 equivalence check (A={}.. vs B={}..).",
                    r.name,
                    hash_prefix(r.stdout_sha256_a.as_deref().unwrap_or(""), 16),
                    hash_prefix(r.stdout_sha256_b.as_deref().unwrap_or(""), 16)
                ),
            );
        }
        if r.wall_budget_exceeded {
            push_entry(
                &mut sarif_results,
                "OA005",
                r,
                format!(
                    "Benchmark '{}' exceeded max_wall_ms budget: candidate {:.2} ms > {:.2} ms.",
                    r.name,
                    r.candidate_median_ms.unwrap_or(0.0),
                    r.max_wall_ms.unwrap_or(0.0)
                ),
            );
        }
        if r.rss_budget_exceeded {
            push_entry(
                &mut sarif_results,
                "OA005",
                r,
                format!(
                    "Benchmark '{}' exceeded max_rss_kib budget: candidate {} KiB > {} KiB.",
                    r.name,
                    r.candidate_peak_rss_kib.unwrap_or(0),
                    r.max_rss_kib.unwrap_or(0)
                ),
            );
        }
        if r.wall_regressed {
            push_entry(
                &mut sarif_results,
                "OA001",
                r,
                format!(
                    "Benchmark '{}' regressed in wall time ({:.2} ms -> {:.2} ms, {:.2}x, p={:.4}).",
                    r.name,
                    r.baseline_median_ms.unwrap_or(0.0),
                    r.candidate_median_ms.unwrap_or(0.0),
                    r.speedup_ratio.unwrap_or(1.0),
                    r.mann_whitney_p.unwrap_or(1.0)
                ),
            );
        }
        if r.rss_regressed {
            push_entry(
                &mut sarif_results,
                "OA002",
                r,
                format!(
                    "Benchmark '{}' regressed in peak RSS ({:?} KiB -> {:?} KiB).",
                    r.name, r.baseline_peak_rss_kib, r.candidate_peak_rss_kib
                ),
            );
        }
        if r.status == SuiteBenchStatus::Error {
            let detail = r
                .failure_reasons
                .first()
                .cloned()
                .unwrap_or_else(|| "execution error".to_string());
            push_entry(
                &mut sarif_results,
                "OA004",
                r,
                format!("Benchmark '{}' failed to execute: {detail}", r.name),
            );
        }
    }

    let doc = serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [
            {
                "tool": {
                    "driver": {
                        "name": "oa",
                        "version": env!("CARGO_PKG_VERSION"),
                        "informationUri": "https://github.com/alexander-src/oa",
                        "rules": suite_sarif_rules_json()
                    }
                },
                "results": sarif_results
            }
        ]
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string()) + "\n"
}

fn fmt_opt_f64(val: Option<f64>, decimals: usize) -> String {
    match val {
        Some(v) if v.is_finite() => format!("{v:.decimals$}"),
        _ => String::new(),
    }
}

fn fmt_opt_u64(val: Option<u64>) -> String {
    val.map(|v| v.to_string()).unwrap_or_default()
}

fn fmt_opt_bool(val: Option<bool>) -> &'static str {
    match val {
        Some(true) => "true",
        Some(false) => "false",
        None => "",
    }
}

/// Renders an `oa suite` report as RFC 4180 CSV (`oa suite --format csv` / `--csv <FILE>`).
pub fn render_suite_csv(rep: &SuiteReport) -> String {
    let mut out = String::with_capacity(256 + rep.results.len() * 200);
    out.push_str(
        "name,status,passed,metric,runs,warmup,threshold_pct,alpha,baseline_median_ms,candidate_median_ms,wall_delta_pct,speedup_ratio,ci95_low,ci95_high,mann_whitney_p,baseline_peak_rss_kib,candidate_peak_rss_kib,rss_delta_pct,max_wall_ms,max_rss_kib,outputs_identical,tags,failure_reasons\n",
    );
    for r in &rep.results {
        let metric = match r.metric {
            MetricTarget::Wall => "wall",
            MetricTarget::Rss => "rss",
            MetricTarget::Pareto => "pareto",
        };
        let threshold = if r.threshold.is_finite() {
            format!("{:.2}", r.threshold)
        } else {
            "0.00".to_string()
        };
        let alpha = if r.alpha.is_finite() {
            format!("{:.4}", r.alpha)
        } else {
            "0.0100".to_string()
        };
        let tags = r.tags.join(";");
        let reasons = r.failure_reasons.join("; ");
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            escape_csv_field(&r.name),
            r.status.label(),
            r.passed,
            metric,
            r.runs,
            r.warmup,
            threshold,
            alpha,
            fmt_opt_f64(r.baseline_median_ms, 4),
            fmt_opt_f64(r.candidate_median_ms, 4),
            fmt_opt_f64(r.wall_delta_pct, 2),
            fmt_opt_f64(r.speedup_ratio, 4),
            fmt_opt_f64(r.ci95_low, 4),
            fmt_opt_f64(r.ci95_high, 4),
            fmt_opt_f64(r.mann_whitney_p, 6),
            fmt_opt_u64(r.baseline_peak_rss_kib),
            fmt_opt_u64(r.candidate_peak_rss_kib),
            fmt_opt_f64(r.rss_delta_pct, 2),
            fmt_opt_f64(r.max_wall_ms, 2),
            fmt_opt_u64(r.max_rss_kib),
            fmt_opt_bool(r.outputs_identical),
            escape_csv_field(&tags),
            escape_csv_field(&reasons),
        );
    }
    out
}

/// Renders a concise terminal summary for `oa suite --summary`.
pub fn render_suite_summary_text(rep: &SuiteReport) -> String {
    let s = summarize_suite(rep);
    let badge = if s.dry_run {
        "DRY RUN"
    } else if s.passed {
        "PASS"
    } else {
        "FAIL"
    };
    let mut out = String::with_capacity(384);
    let _ = writeln!(
        out,
        "oa suite summary [{badge}] {} ({}/{} executed, {} total)",
        s.config_path, s.executed_benches, s.selected_benches, s.total_benches
    );
    let _ = writeln!(
        out,
        "Counts   : {} pass ({} improved, {} ok) | {} fail ({} regressed, {} budget, {} mismatch, {} error) | {} skipped",
        s.passed_total,
        s.improved_count,
        s.passed_count,
        s.failed_total,
        s.regressed_count,
        s.budget_exceeded_count,
        s.output_mismatch_count,
        s.error_count,
        s.skipped_count
    );
    if let Some(gm) = s.geomean_speedup_passing {
        let _ = writeln!(
            out,
            "Geomean  : {:.2}x speedup across {} passing benchmark(s)",
            gm, s.geomean_passing_count
        );
    } else {
        let _ = writeln!(out, "Geomean  : n/a");
    }
    if let (Some(ref name), Some(pct)) = (&s.worst_regression_name, s.worst_regression_pct) {
        if let Some(ratio) = s.worst_regression_ratio {
            let _ = writeln!(out, "WorstReg : +{pct:.1}% ({ratio:.2}x) [{name}]");
        } else {
            let _ = writeln!(out, "WorstReg : +{pct:.1}% [{name}]");
        }
    } else {
        let _ = writeln!(out, "WorstReg : none");
    }
    if let (Some(ref name), Some(pct)) = (&s.max_rss_delta_name, s.max_rss_delta_pct) {
        let _ = writeln!(out, "MaxRSS   : {pct:+.1}% [{name}]");
    } else {
        let _ = writeln!(out, "MaxRSS   : n/a");
    }
    out
}

/// Renders a compact GitHub-flavored Markdown summary for `oa suite --summary --format md`.
pub fn render_suite_summary_markdown(rep: &SuiteReport) -> String {
    let s = summarize_suite(rep);
    let badge = if s.dry_run {
        "DRY RUN"
    } else if s.passed {
        "PASS"
    } else {
        "FAIL"
    };
    let geomean_str = s
        .geomean_speedup_passing
        .map(|gm| format!("`{gm:.2}x` (n={})", s.geomean_passing_count))
        .unwrap_or_else(|| "n/a".to_string());
    let worst_reg_str = match (&s.worst_regression_name, s.worst_regression_pct) {
        (Some(name), Some(pct)) => format!("`+{pct:.1}%` ({})", format_md_code_span(name, true)),
        _ => "none".to_string(),
    };
    let max_rss_str = match (&s.max_rss_delta_name, s.max_rss_delta_pct) {
        (Some(name), Some(pct)) => format!("`{pct:+.1}%` ({})", format_md_code_span(name, true)),
        _ => "n/a".to_string(),
    };

    let mut out = String::with_capacity(448);
    let _ = writeln!(out, "### oa Suite Summary (`{badge}`)\n");
    let _ = writeln!(
        out,
        "| Config | Executed | Pass | Fail | Regressed | Budget | Mismatch | Error | Skipped | Geomean Speedup | Worst Regression | Max RSS Delta |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |"
    );
    let _ = writeln!(
        out,
        "| {} | {}/{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
        format_md_code_span(&s.config_path, true),
        s.executed_benches,
        s.selected_benches,
        s.passed_total,
        s.failed_total,
        s.regressed_count,
        s.budget_exceeded_count,
        s.output_mismatch_count,
        s.error_count,
        s.skipped_count,
        geomean_str,
        worst_reg_str,
        max_rss_str,
    );
    out
}

/// Renders a strict RFC 4180 single-row CSV summary for `oa suite --summary --format csv`.
pub fn render_suite_summary_csv(rep: &SuiteReport) -> String {
    let s = summarize_suite(rep);
    let mut out = String::with_capacity(320);
    out.push_str(
        "config_path,passed,dry_run,total_benches,selected_benches,executed_benches,passed_total,failed_total,improved_count,passed_count,regressed_count,budget_exceeded_count,output_mismatch_count,error_count,skipped_count,geomean_speedup_passing,worst_regression_name,worst_regression_pct,max_rss_delta_name,max_rss_delta_pct\n",
    );
    let _ = writeln!(
        out,
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        escape_csv_field(&s.config_path),
        s.passed,
        s.dry_run,
        s.total_benches,
        s.selected_benches,
        s.executed_benches,
        s.passed_total,
        s.failed_total,
        s.improved_count,
        s.passed_count,
        s.regressed_count,
        s.budget_exceeded_count,
        s.output_mismatch_count,
        s.error_count,
        s.skipped_count,
        fmt_opt_f64(s.geomean_speedup_passing, 4),
        escape_csv_field(s.worst_regression_name.as_deref().unwrap_or("")),
        fmt_opt_f64(s.worst_regression_pct, 2),
        escape_csv_field(s.max_rss_delta_name.as_deref().unwrap_or("")),
        fmt_opt_f64(s.max_rss_delta_pct, 2),
    );
    out
}

/// Renders a human-readable inventory listing for `oa suite --list`.
pub fn render_suite_list_text(rep: &SuiteListReport) -> String {
    let mut out = String::with_capacity(256 + rep.benches.len() * 140);
    let _ = writeln!(
        out,
        "oa suite list [VALID] {} ({}/{} benchmarks selected)",
        rep.config_path, rep.selected_benches, rep.total_benches
    );
    for (idx, b) in rep.benches.iter().enumerate() {
        let base_src = b
            .baseline_snapshot
            .as_ref()
            .map(|s| format!("snapshot:{s}"))
            .or_else(|| b.baseline.clone())
            .unwrap_or_default();
        let mut budgets = Vec::new();
        if let Some(w) = b.max_wall_ms {
            if w.is_finite() {
                budgets.push(format!("max_wall<={w:.1}ms"));
            }
        }
        if let Some(m) = b.max_rss_kib {
            budgets.push(format!("max_rss<={m}KiB"));
        }
        let budget_str = if budgets.is_empty() {
            String::new()
        } else {
            format!(" | budgets: {}", budgets.join(", "))
        };
        let tags_str = if b.tags.is_empty() {
            String::new()
        } else {
            format!(" | tags: {}", b.tags.join(","))
        };
        let _ = writeln!(
            out,
            "  {}. {} [metric={:?}, runs={}, warmup={}, threshold={:.1}%, min_speedup={:.2}x, equiv={}]{budget_str}{tags_str}",
            idx + 1,
            b.name,
            b.metric,
            b.runs,
            b.warmup,
            if b.threshold.is_finite() { b.threshold } else { 0.0 },
            if b.min_speedup.is_finite() { b.min_speedup } else { 1.0 },
            b.verify_equivalence
        );
        if let Some(ref prep) = b.prepare {
            let _ = writeln!(out, "     prepare  : {prep}");
        }
        if let Some(ref clean) = b.cleanup {
            let _ = writeln!(out, "     cleanup  : {clean}");
        }
        let _ = writeln!(out, "     baseline : {base_src}");
        let _ = writeln!(out, "     candidate: {}", b.candidate);
    }
    out
}

/// Renders a GitHub-flavored Markdown inventory table for `oa suite --list --format md`.
pub fn render_suite_list_markdown(rep: &SuiteListReport) -> String {
    let mut out = String::with_capacity(320 + rep.benches.len() * 160);
    let _ = writeln!(
        out,
        "### oa Suite Manifest ({}/{})\n",
        rep.selected_benches, rep.total_benches
    );
    let _ = writeln!(
        out,
        "| Name | Metric | Runs | Warmup | Threshold | Min Speedup | Equivalence | Max Wall (ms) | Max RSS (KiB) | Tags | Baseline | Candidate |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | ---: | ---: | ---: | :---: | ---: | ---: | --- | --- | --- |"
    );
    for b in &rep.benches {
        let metric = match b.metric {
            MetricTarget::Wall => "wall",
            MetricTarget::Rss => "rss",
            MetricTarget::Pareto => "pareto",
        };
        let base_src = b
            .baseline_snapshot
            .as_ref()
            .map(|s| format!("snapshot:{s}"))
            .or_else(|| b.baseline.clone())
            .unwrap_or_default();
        let wall_b = b
            .max_wall_ms
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let rss_b = b
            .max_rss_kib
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let tags = if b.tags.is_empty() {
            "-".to_string()
        } else {
            escape_md_table_cell(&b.tags.join(", "))
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {:.1}% | {:.2}x | {} | {} | {} | {} | {} | {} |",
            format_md_code_span(&b.name, true),
            metric,
            b.runs,
            b.warmup,
            if b.threshold.is_finite() {
                b.threshold
            } else {
                0.0
            },
            if b.min_speedup.is_finite() {
                b.min_speedup
            } else {
                1.0
            },
            b.verify_equivalence,
            wall_b,
            rss_b,
            tags,
            format_md_code_span(&base_src, true),
            format_md_code_span(&b.candidate, true),
        );
    }
    out
}

/// Renders a strict RFC 4180 CSV inventory for `oa suite --list --format csv`.
pub fn render_suite_list_csv(rep: &SuiteListReport) -> String {
    let mut out = String::with_capacity(256 + rep.benches.len() * 180);
    out.push_str(
        "name,baseline,baseline_snapshot,candidate,metric,runs,warmup,threshold_pct,min_speedup,alpha,max_wall_ms,max_rss_kib,verify_equivalence,fail_on_regression,tags\n",
    );
    for b in &rep.benches {
        let metric = match b.metric {
            MetricTarget::Wall => "wall",
            MetricTarget::Rss => "rss",
            MetricTarget::Pareto => "pareto",
        };
        let tags = b.tags.join(";");
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            escape_csv_field(&b.name),
            escape_csv_field(b.baseline.as_deref().unwrap_or("")),
            escape_csv_field(b.baseline_snapshot.as_deref().unwrap_or("")),
            escape_csv_field(&b.candidate),
            metric,
            b.runs,
            b.warmup,
            fmt_opt_f64(Some(b.threshold), 2),
            fmt_opt_f64(Some(b.min_speedup), 4),
            fmt_opt_f64(Some(b.alpha), 4),
            fmt_opt_f64(b.max_wall_ms, 2),
            fmt_opt_u64(b.max_rss_kib),
            b.verify_equivalence,
            b.fail_on_regression,
            escape_csv_field(&tags),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_oa_toml_with_defaults_env_multiline_tags_and_overrides() {
        let raw = r#"
# Suite config for CI gating
[defaults]
runs = 8
warmup = 1
metric = "pareto"
threshold = 4.5
alpha = 0.05
check_output = true
fail_on_regression = true
env = { RAYON_NUM_THREADS = "1", MODE = 'strict' }

[defaults.env]
EXTRA_FLAG = "enabled"

[[bench]]
name = "parser_fast"
baseline = "python3 -c \"print(1)\""
candidate = 'python3 -c "print(1)"'
max_wall_ms = 250.5
max_rss_kib = 65_536
tags = [
    "parser", # inline comment inside multiline array
    "critical",
]

[bench.env]
BENCH_ITEM = "parser"

[[bench]]
name = "snapshot_gate"
baseline_snapshot = "snapshots/main.json"
candidate = "python3 bench.py"
metric = "wall"
runs = 5
threshold = 0.0
check_output = false
cwd = "sub/dir"
"#;

        let cfg = parse_suite_toml(raw).expect("valid oa.toml");
        assert_eq!(cfg.defaults.runs, 8);
        assert_eq!(cfg.defaults.warmup, 1);
        assert_eq!(cfg.defaults.metric, MetricTarget::Pareto);
        assert!((cfg.defaults.threshold - 4.5).abs() < 1e-9);
        assert!((cfg.defaults.alpha - 0.05).abs() < 1e-9);
        assert_eq!(
            cfg.defaults
                .env
                .get("RAYON_NUM_THREADS")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            cfg.defaults.env.get("EXTRA_FLAG").map(String::as_str),
            Some("enabled")
        );
        assert_eq!(cfg.benches.len(), 2);

        let b0 = &cfg.benches[0];
        assert_eq!(b0.name, "parser_fast");
        assert_eq!(b0.max_wall_ms, Some(250.5));
        assert_eq!(b0.max_rss_kib, Some(65536));
        assert_eq!(b0.tags, vec!["parser", "critical"]);
        assert_eq!(b0.env.get("BENCH_ITEM").map(String::as_str), Some("parser"));

        let b1 = &cfg.benches[1];
        assert_eq!(b1.name, "snapshot_gate");
        assert_eq!(b1.baseline_snapshot.as_deref(), Some("snapshots/main.json"));
        assert_eq!(b1.metric, Some(MetricTarget::Wall));
        assert_eq!(b1.runs, Some(5));
        assert_eq!(b1.check_output, Some(false));
        assert_eq!(b1.cwd.as_deref(), Some("sub/dir"));
    }

    #[test]
    fn rejects_invalid_oa_toml_with_1_based_line_numbers() {
        let cases = [
            ("", "at least one [[bench]]"),
            ("foo = 1\n", "line 1:"),
            ("[unknown]\nfoo = 1\n", "line 1:"),
            ("[defaults]\nbogus = 1\n", "line 2:"),
            ("[defaults]\nruns = 2\n", "line 2:"),
            ("[defaults]\nalpha = 1.5\n", "line 2:"),
            ("[defaults]\nthreshold = -1.0\n", "line 2:"),
            ("[defaults]\nthreshold = NaN\n", "line 2:"),
            (
                "[[bench]]\nname = \"a\"\nbaseline = \"echo 1\"\ncandidate = \"echo 1\"\n[[bench]]\nname = \"a\"\nbaseline = \"echo 1\"\ncandidate = \"echo 1\"\n",
                "line 5:",
            ),
            (
                "[[bench]]\nname = \"both\"\nbaseline = \"a\"\nbaseline_snapshot = \"b.json\"\ncandidate = \"c\"\n",
                "line 1:",
            ),
            (
                "[[bench]]\nname = \"missing_cand\"\nbaseline = \"a\"\n",
                "line 1:",
            ),
            (
                "[[bench]]\nname = \"bad_budget\"\nbaseline = \"a\"\ncandidate = \"b\"\nmax_wall_ms = 0\n",
                "line 5:",
            ),
            (
                "[[bench]]\nname = \"bad_rss\"\nbaseline = \"a\"\ncandidate = \"b\"\nmax_rss_kib = 0\n",
                "line 5:",
            ),
            (
                "[[bench]]\nname = \"unclosed\nbaseline = \"a\"\n",
                "line 2:",
            ),
            (
                "[[bench]]\nname = \"dup\"\nname = \"dup2\"\n",
                "line 3:",
            ),
        ];

        for (raw, expected) in cases {
            let err = parse_suite_toml(raw).expect_err(&format!("must reject: {raw:?}"));
            assert!(
                err.contains(expected),
                "expected '{expected}' in error for {raw:?}, got: {err}"
            );
        }
    }

    #[test]
    fn glob_match_handles_wildcards_and_pathological_stars() {
        assert!(glob_match("parse*", "parser_fast"));
        assert!(glob_match("*_fast", "parser_fast"));
        assert!(glob_match("p?rser_*", "parser_fast"));
        assert!(!glob_match("p?rser_*", "prser_fast"));
        assert!(glob_match("****a****b****", "xxa123byy"));
        assert!(!glob_match("****a****c", "aaaaaaaaaaaaaaaaaaaaaaaaaab"));
    }

    #[test]
    fn safe_snapshot_stem_sanitizes_windows_unsafe_chars() {
        assert_eq!(safe_snapshot_stem("parser/fast:v1*"), "parser_fast_v1");
        assert_eq!(safe_snapshot_stem(".."), "bench");
        assert_eq!(safe_snapshot_stem("json_decode-2"), "json_decode-2");
    }

    #[test]
    fn starter_suite_toml_parses_cleanly_and_init_respects_force() {
        let cfg = parse_suite_toml(render_starter_suite_toml())
            .expect("starter oa.toml must parse cleanly");
        assert_eq!(cfg.benches.len(), 2);
        assert_eq!(cfg.benches[0].name, "core_workload");
        assert_eq!(cfg.benches[1].name, "memory_workload");

        let dir = std::env::temp_dir().join(format!("oa_suite_init_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("nested").join("oa.toml");

        let overwritten = init_suite_config(&target, false).expect("fresh init");
        assert!(!overwritten);
        assert!(target.is_file());

        let err =
            init_suite_config(&target, false).expect_err("second init without --force must fail");
        assert!(err.contains("refusing to overwrite") && err.contains("--force"));

        let overwritten2 = init_suite_config(&target, true).expect("force overwrite");
        assert!(overwritten2);

        let dry = run_suite(SuiteRunParams {
            config_path: target.to_string_lossy().into_owned(),
            dry_run: true,
            ..Default::default()
        })
        .expect("starter oa.toml must pass dry-run");
        assert!(dry.dry_run && dry.passed);
        assert_eq!(dry.selected_benches, 2);

        let csv = render_suite_csv(&dry);
        assert!(csv.starts_with("name,status,passed,metric,"));
        assert_eq!(csv.lines().count(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suite_csv_escapes_rfc4180_commas_quotes_and_newlines() {
        let rep = SuiteReport {
            config_path: "oa.toml".to_string(),
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CI".to_string(),
                logical_cpus: 4,
            },
            dry_run: false,
            passed: false,
            total_benches: 1,
            selected_benches: 1,
            executed_benches: 1,
            improved_count: 0,
            passed_count: 0,
            regressed_count: 1,
            budget_exceeded_count: 0,
            output_mismatch_count: 0,
            error_count: 0,
            skipped_count: 0,
            results: vec![SuiteBenchResult {
                name: "bench, \"quoted\"\nline2".to_string(),
                status: SuiteBenchStatus::Regressed,
                passed: false,
                metric: MetricTarget::Pareto,
                runs: 8,
                warmup: 1,
                threshold: 5.0,
                alpha: 0.01,
                check_output: true,
                baseline: Some("a".to_string()),
                baseline_snapshot: None,
                candidate: "b".to_string(),
                tags: vec!["tag,1".to_string(), "\"hot\"".to_string()],
                max_wall_ms: Some(f64::NAN),
                max_rss_kib: Some(65536),
                verdict: Some(BenchVerdict::Slower),
                baseline_median_ms: Some(10.0),
                candidate_median_ms: Some(15.0),
                wall_delta_pct: Some(50.0),
                speedup_ratio: Some(0.6667),
                ci95_low: Some(0.6),
                ci95_high: Some(0.7),
                mann_whitney_p: Some(0.001),
                baseline_peak_rss_kib: Some(4096),
                candidate_peak_rss_kib: Some(5120),
                rss_delta_pct: Some(25.0),
                outputs_identical: Some(true),
                stdout_sha256_a: None,
                stdout_sha256_b: None,
                wall_regressed: true,
                rss_regressed: false,
                wall_budget_exceeded: false,
                rss_budget_exceeded: false,
                output_mismatch: false,
                failure_reasons: vec!["wall +50%, \"slower\"".to_string()],
                warnings: Vec::new(),
                snapshot_path: None,
            }],
            filtered_out_benches: Vec::new(),
            env_warnings: Vec::new(),
        };
        let csv = render_suite_csv(&rep);
        assert!(csv.contains("\"bench, \"\"quoted\"\"\nline2\""));
        assert!(csv.contains("\"tag,1;\"\"hot\"\"\""));
        assert!(csv.contains("\"wall +50%, \"\"slower\"\"\""));
        assert!(!csv.contains("NaN"));
    }

    #[test]
    fn suite_summary_computes_geomean_worst_regression_and_max_rss_across_formats() {
        let make_row = |name: &str,
                        status: SuiteBenchStatus,
                        passed: bool,
                        wall_delta_pct: Option<f64>,
                        speedup_ratio: Option<f64>,
                        rss_delta_pct: Option<f64>| SuiteBenchResult {
            name: name.to_string(),
            status,
            passed,
            metric: MetricTarget::Pareto,
            runs: 5,
            warmup: 1,
            threshold: 5.0,
            alpha: 0.01,
            check_output: true,
            baseline: Some("a".to_string()),
            baseline_snapshot: None,
            candidate: "b".to_string(),
            tags: Vec::new(),
            max_wall_ms: None,
            max_rss_kib: None,
            verdict: None,
            baseline_median_ms: Some(10.0),
            candidate_median_ms: Some(10.0),
            wall_delta_pct,
            speedup_ratio,
            ci95_low: None,
            ci95_high: None,
            mann_whitney_p: None,
            baseline_peak_rss_kib: Some(1000),
            candidate_peak_rss_kib: Some(1100),
            rss_delta_pct,
            outputs_identical: Some(true),
            stdout_sha256_a: None,
            stdout_sha256_b: None,
            wall_regressed: status == SuiteBenchStatus::Regressed,
            rss_regressed: false,
            wall_budget_exceeded: status == SuiteBenchStatus::BudgetExceeded,
            rss_budget_exceeded: false,
            output_mismatch: false,
            failure_reasons: Vec::new(),
            warnings: Vec::new(),
            snapshot_path: None,
        };
        let rep = SuiteReport {
            config_path: "oa, \"suite\".toml".to_string(),
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CI".to_string(),
                logical_cpus: 4,
            },
            dry_run: false,
            passed: false,
            total_benches: 4,
            selected_benches: 4,
            executed_benches: 3,
            improved_count: 1,
            passed_count: 1,
            regressed_count: 1,
            budget_exceeded_count: 0,
            output_mismatch_count: 0,
            error_count: 0,
            skipped_count: 1,
            results: vec![
                make_row(
                    "fast_a",
                    SuiteBenchStatus::Improved,
                    true,
                    Some(-50.0),
                    Some(2.0),
                    Some(-5.0),
                ),
                make_row(
                    "ok_b",
                    SuiteBenchStatus::Passed,
                    true,
                    Some(-11.1),
                    Some(1.125),
                    Some(3.5),
                ),
                make_row(
                    "reg, \"c\"",
                    SuiteBenchStatus::Regressed,
                    false,
                    Some(40.0),
                    Some(0.7143),
                    Some(18.2),
                ),
                make_row(
                    "skip_d",
                    SuiteBenchStatus::Skipped,
                    true,
                    Some(999.0),
                    Some(9.0),
                    Some(999.0),
                ),
            ],
            filtered_out_benches: Vec::new(),
            env_warnings: Vec::new(),
        };

        let s = summarize_suite(&rep);
        assert_eq!(s.passed_total, 2);
        assert_eq!(s.failed_total, 1);
        assert_eq!(s.geomean_passing_count, 2);
        // sqrt(2.0 * 1.125) = sqrt(2.25) = 1.5
        assert!((s.geomean_speedup_passing.unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(s.worst_regression_name.as_deref(), Some("reg, \"c\""));
        assert!((s.worst_regression_pct.unwrap() - 40.0).abs() < 1e-9);
        assert_eq!(s.max_rss_delta_name.as_deref(), Some("reg, \"c\""));
        assert!((s.max_rss_delta_pct.unwrap() - 18.2).abs() < 1e-9);

        let txt = render_suite_summary_text(&rep);
        assert!(txt.contains("oa suite summary [FAIL]"));
        assert!(txt.contains("Geomean  : 1.50x speedup across 2 passing benchmark(s)"));
        assert!(txt.contains("WorstReg : +40.0% (0.71x) [reg, \"c\"]"));
        assert!(txt.contains("MaxRSS   : +18.2% [reg, \"c\"]"));

        let md = render_suite_summary_markdown(&rep);
        assert!(md.starts_with("### oa Suite Summary (`FAIL`)"));
        assert!(md.contains("`1.50x` (n=2)"));

        let csv = render_suite_summary_csv(&rep);
        assert!(csv.starts_with("config_path,passed,dry_run,total_benches,"));
        assert!(csv.contains("\"oa, \"\"suite\"\".toml\",false,false,4,4,3,2,1,1,1,1,0,0,0,1,1.5000,\"reg, \"\"c\"\"\",40.00,\"reg, \"\"c\"\"\",18.20"));
    }

    #[test]
    fn suite_list_validates_manifest_and_renders_text_md_and_csv() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SUITE_LIST_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SUITE_LIST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("oa_suite_list_{}_{}", std::process::id(), seq));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cfg_path = dir.join("oa.toml");
        fs::write(
            &cfg_path,
            "[defaults]\nruns = 6\nwarmup = 1\nthreshold = 10.0\n\n\
             [[bench]]\nname = 'parse, \"v1\"'\nbaseline = \"echo a\"\ncandidate = \"echo b\"\nmax_wall_ms = 250.5\nmax_rss_kib = 32768\ntags = [\"core\", \"fast\"]\n\n\
             [[bench]]\nname = \"snap_gate\"\nbaseline_snapshot = \"base.json\"\ncandidate = \"echo c\"\ncheck_output = false\ntags = [\"nightly\"]\n",
        )
        .unwrap();

        let rep = list_suite(&cfg_path.to_string_lossy(), &[], &[]).expect("valid manifest");
        assert!(rep.valid);
        assert_eq!(rep.total_benches, 2);
        assert_eq!(rep.selected_benches, 2);
        assert_eq!(rep.benches[0].runs, 6);
        assert!((rep.benches[0].min_speedup - 1.10).abs() < 1e-9);
        assert!(rep.benches[0].verify_equivalence);
        assert!(!rep.benches[1].verify_equivalence);

        let txt = render_suite_list_text(&rep);
        assert!(txt.contains("oa suite list [VALID]"));
        assert!(txt.contains("min_speedup=1.10x"));
        let md = render_suite_list_markdown(&rep);
        assert!(md.starts_with("### oa Suite Manifest (2/2)"));
        let csv = render_suite_list_csv(&rep);
        assert!(csv.starts_with("name,baseline,baseline_snapshot,candidate,metric,runs,warmup,threshold_pct,min_speedup,alpha,max_wall_ms,max_rss_kib,verify_equivalence,fail_on_regression,tags\n"));
        assert!(csv.contains("\"parse, \"\"v1\"\"\",echo a,,echo b,wall,6,1,10.00,1.1000,0.0100,250.50,32768,true,true,core;fast\n"));

        // Invalid manifest (duplicate bench name) must fail cleanly.
        let bad_path = dir.join("bad.toml");
        fs::write(
            &bad_path,
            "[[bench]]\nname = \"dup\"\nbaseline = \"echo a\"\ncandidate = \"echo b\"\n\
             [[bench]]\nname = \"dup\"\nbaseline = \"echo a\"\ncandidate = \"echo b\"\n",
        )
        .unwrap();
        assert!(list_suite(&bad_path.to_string_lossy(), &[], &[]).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suite_timeout_secs_parses_validates_and_aborts_hung_benchmark() {
        let dir = std::env::temp_dir().join(format!("oa_suite_timeout_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let bad_toml = "[defaults]\ntimeout_secs = 0.0\n[[bench]]\nname = \"a\"\nbaseline = \"echo a\"\ncandidate = \"echo a\"\n";
        assert!(parse_suite_toml(bad_toml).is_err());

        let slow_cmd = if cfg!(windows) {
            "ping -n 6 127.0.0.1 >nul"
        } else {
            "sleep 5"
        };
        let fast_cmd = if cfg!(windows) {
            "echo ok"
        } else {
            "printf ok"
        };
        let cfg_path = dir.join("oa.toml");
        fs::write(
            &cfg_path,
            format!(
                "[defaults]\nruns = 3\nwarmup = 0\ntimeout_secs = 0.3\n\
                 [[bench]]\nname = \"hung\"\nbaseline = \"{fast_cmd}\"\ncandidate = \"{slow_cmd}\"\n\
                 [[bench]]\nname = \"fast\"\nbaseline = \"{fast_cmd}\"\ncandidate = \"{fast_cmd}\"\ntimeout_secs = 5.0\n"
            ),
        )
        .unwrap();

        let listed = list_suite(&cfg_path.to_string_lossy(), &[], &[]).expect("list suite");
        assert_eq!(listed.benches[0].timeout_secs, Some(0.3));
        assert_eq!(listed.benches[1].timeout_secs, Some(5.0));

        let rep = run_suite(SuiteRunParams {
            config_path: cfg_path.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .expect("suite returns report on per-bench timeout");
        assert!(!rep.passed);
        assert_eq!(rep.error_count, 1);
        assert_eq!(rep.results[0].status, SuiteBenchStatus::Error);
        assert!(
            rep.results[0]
                .failure_reasons
                .iter()
                .any(|r| r.contains("timed out")),
            "reasons: {:?}",
            rep.results[0].failure_reasons
        );
        assert!(rep.results[1].passed);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suite_prepare_parses_inherits_overrides_and_runs_before_each_sample() {
        let dir = std::env::temp_dir().join(format!("oa_suite_prepare_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let bad_toml = "[defaults]\nprepare = \"   \"\n[[bench]]\nname = \"a\"\nbaseline = \"echo a\"\ncandidate = \"echo a\"\n";
        assert!(parse_suite_toml(bad_toml).is_err());

        let py = if crate::runner::command_exists("python3") {
            "python3"
        } else {
            "python"
        };
        let prep_script = dir.join("prep.py");
        let work_script = dir.join("work.py");
        fs::write(
            &prep_script,
            "import pathlib, sys\npathlib.Path(sys.argv[1]).write_text('ready', encoding='utf-8')\n",
        )
        .unwrap();
        // Consumes the prepared state file on every run; fails if prepare did not reset it.
        fs::write(
            &work_script,
            "import pathlib, sys\np = pathlib.Path(sys.argv[1])\nif not p.exists():\n    sys.stderr.write('missing state\\n')\n    sys.exit(4)\np.unlink()\nprint('ok')\n",
        )
        .unwrap();

        let cfg_path = dir.join("oa.toml");
        let prep_a = format!("{py} prep.py state_a.txt");
        let prep_b = format!("{py} prep.py state_b.txt");
        let work_a = format!("{py} work.py state_a.txt");
        let work_b = format!("{py} work.py state_b.txt");
        fs::write(
            &cfg_path,
            format!(
                "[defaults]\nruns = 3\nwarmup = 1\nprepare = \"{prep_a}\"\n\n\
                 [[bench]]\nname = \"inherits_default\"\nbaseline = \"{work_a}\"\ncandidate = \"{work_a}\"\n\n\
                 [[bench]]\nname = \"overrides_prepare\"\nbaseline = \"{work_b}\"\ncandidate = \"{work_b}\"\nprepare = \"{prep_b}\"\n"
            ),
        )
        .unwrap();

        let listed = list_suite(&cfg_path.to_string_lossy(), &[], &[]).expect("list suite");
        assert_eq!(listed.benches[0].prepare.as_deref(), Some(prep_a.as_str()));
        assert_eq!(listed.benches[1].prepare.as_deref(), Some(prep_b.as_str()));
        let listed_txt = render_suite_list_text(&listed);
        assert!(listed_txt.contains("prepare  :"));

        let rep = run_suite(SuiteRunParams {
            config_path: cfg_path.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .expect("suite with per-run prepare succeeds");
        assert!(rep.passed, "suite failed: {rep:?}");
        assert_eq!(rep.error_count, 0);
        assert_eq!(rep.executed_benches, 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
