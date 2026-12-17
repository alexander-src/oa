use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::git;
use crate::guard::hash_prefix;
use crate::runner::{self, HostInfo};
use crate::session::{
    collect_noise_warnings, escape_csv_field, escape_md_table_cell, evaluate_joint_verdict,
    format_md_code_span, median_u64, validate_alpha, validate_min_speedup,
    validate_regression_guardrail, ComparePairSample, CompareResult, MetricTarget,
};
use crate::sha256::sha256_hex;
use crate::stats::{self, BenchVerdict, ComparisonStats, SampleSummary};

/// Current portable benchmark snapshot schema version.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Maximum raw sample count accepted from a snapshot file to prevent unbounded memory use.
const MAX_SNAPSHOT_SAMPLES: usize = 1_000_000;

/// Portable, versioned JSON snapshot of a benchmark's timing, memory, and output distribution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSnapshot {
    pub schema_version: u32,
    pub created_at: String,
    pub created_at_unix: u64,
    pub label: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    pub host: HostInfo,
    pub wall_ms: Vec<f64>,
    #[serde(default)]
    pub peak_rss_kib: Vec<u64>,
    pub wall_summary: SampleSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_summary: Option<SampleSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_median_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_warnings: Vec<String>,
}

/// Parameters for capturing a single-command benchmark snapshot (`oa compare --save-snapshot`).
#[derive(Debug, Clone)]
pub struct CaptureSnapshotParams {
    pub path: Option<String>,
    pub cmd: String,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
    pub label: Option<String>,
    pub env_vars: Vec<(String, String)>,
    pub pairs: usize,
    pub warmup: usize,
    pub pin_core: Option<usize>,
    pub require_rss: bool,
}

/// Parameters for comparing a candidate command against a saved baseline snapshot.
#[derive(Debug, Clone)]
pub struct CompareSnapshotParams {
    pub path: Option<String>,
    pub baseline_snapshot: String,
    pub cmd: String,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
    pub label: Option<String>,
    pub env_vars: Vec<(String, String)>,
    pub metric: MetricTarget,
    pub max_rss_regression: Option<f64>,
    pub max_wall_regression: Option<f64>,
    pub pairs: usize,
    pub warmup: usize,
    pub min_speedup: f64,
    pub alpha: f64,
    pub pin_core: Option<usize>,
    pub check_output: bool,
}

/// Output format for offline `oa snapshot-diff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotDiffFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Html,
    Junit,
    Sarif,
    Csv,
    Svg,
}

impl SnapshotDiffFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "html" => Ok(Self::Html),
            "junit" => Ok(Self::Junit),
            "sarif" => Ok(Self::Sarif),
            "csv" => Ok(Self::Csv),
            "svg" => Ok(Self::Svg),
            other => Err(format!(
                "invalid --format '{other}' for snapshot-diff: expected text, json, md, markdown, html, junit, sarif, csv, or svg"
            )),
        }
    }
}

/// Parameters for offline statistical comparison of two saved benchmark snapshots (`oa snapshot-diff`).
#[derive(Debug, Clone)]
pub struct SnapshotDiffParams {
    pub baseline_snapshot: String,
    pub candidate_snapshot: String,
    pub metric: MetricTarget,
    pub max_rss_regression: Option<f64>,
    pub max_wall_regression: Option<f64>,
    pub min_speedup: f64,
    pub alpha: f64,
    pub check_output: bool,
}

/// Output format for offline `oa snapshot-info`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotInfoFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Csv,
}

impl SnapshotInfoFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid --format '{other}' for snapshot-info: expected text, json, md, markdown, or csv"
            )),
        }
    }
}

/// Deterministic sort key for offline `oa snapshot-info --sort-by`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotInfoSort {
    #[default]
    None,
    Name,
    Median,
    Rss,
    Timestamp,
}

impl SnapshotInfoSort {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "cli" | "input" => Ok(Self::None),
            "name" | "label" => Ok(Self::Name),
            "median" | "wall" | "median_ms" => Ok(Self::Median),
            "rss" | "peak_rss" | "memory" => Ok(Self::Rss),
            "timestamp" | "time" | "date" => Ok(Self::Timestamp),
            other => Err(format!(
                "invalid --sort-by value '{other}': expected name, median, rss, timestamp, or none"
            )),
        }
    }
}

/// Summarized metadata and distribution statistics for a single saved benchmark snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfoEntry {
    pub source_path: String,
    pub schema_version: u32,
    pub label: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    pub created_at: String,
    pub created_at_unix: u64,
    pub host_os: String,
    pub host_arch: String,
    pub cpu_model: String,
    pub logical_cpus: usize,
    pub host_summary: String,
    pub runs: usize,
    pub sample_count: usize,
    pub min_ms: f64,
    pub median_ms: f64,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub mad_ms: f64,
    pub iqr_ms: f64,
    pub cv_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_kib: Option<u64>,
    pub peak_rss_sample_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_warnings: Vec<String>,
}

/// Offline inspection report across 1 or more saved benchmark snapshots (`oa snapshot-info`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfoReport {
    pub schema_version: u32,
    #[serde(default)]
    pub sort_by: SnapshotInfoSort,
    pub snapshot_count: usize,
    pub snapshots: Vec<SnapshotInfoEntry>,
}

/// Ordering policy for `oa trend` snapshots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrendSort {
    #[default]
    Time,
    Name,
    None,
}

impl TrendSort {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "time" | "timestamp" | "date" => Ok(Self::Time),
            "name" | "label" => Ok(Self::Name),
            "none" | "cli" | "input" => Ok(Self::None),
            other => Err(format!(
                "invalid --sort value '{other}': expected time, name, or none"
            )),
        }
    }
}

/// Output format for `oa trend`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrendFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Csv,
    Html,
    Sarif,
    Junit,
}

impl TrendFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "html" => Ok(Self::Html),
            "sarif" => Ok(Self::Sarif),
            "junit" => Ok(Self::Junit),
            other => Err(format!(
                "invalid --format '{other}' for trend: expected text, json, md, markdown, csv, html, sarif, or junit"
            )),
        }
    }
}

/// Parameters controlling longitudinal `oa trend` analysis.
#[derive(Debug, Clone)]
pub struct TrendParams {
    pub inputs: Vec<String>,
    pub sort: TrendSort,
    pub metric: MetricTarget,
    pub threshold_pct: f64,
    pub alpha: f64,
}

impl Default for TrendParams {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            sort: TrendSort::Time,
            metric: MetricTarget::Wall,
            threshold_pct: 5.0,
            alpha: 0.05,
        }
    }
}

/// A single evaluated point in a longitudinal benchmark trend series.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendPoint {
    pub index: usize,
    pub source_path: String,
    pub label: String,
    pub created_at: String,
    pub created_at_unix: u64,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    pub host_summary: String,
    pub sample_count: usize,
    pub wall_median_ms: f64,
    pub wall_p95_ms: f64,
    pub wall_iqr_ms: f64,
    pub wall_delta_vs_base_pct: f64,
    pub wall_delta_vs_prev_pct: f64,
    pub speedup_vs_base: f64,
    pub speedup_vs_prev: f64,
    pub ci95_low_vs_base: f64,
    pub ci95_high_vs_base: f64,
    pub p_vs_base: f64,
    pub verdict_vs_base: BenchVerdict,
    pub ci95_low_vs_prev: f64,
    pub ci95_high_vs_prev: f64,
    pub p_vs_prev: f64,
    pub verdict_vs_prev: BenchVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_median_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_delta_vs_base_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_delta_vs_prev_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_matches_baseline: Option<bool>,
    pub regressed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regression_reasons: Vec<String>,
}

/// Complete longitudinal trend analysis report across 2+ benchmark snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendReport {
    pub schema_version: u32,
    pub sort: TrendSort,
    pub metric: MetricTarget,
    pub threshold_pct: f64,
    pub alpha: f64,
    pub snapshot_count: usize,
    pub baseline_label: String,
    pub latest_label: String,
    pub latest_vs_baseline_wall_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_vs_baseline_rss_pct: Option<f64>,
    pub regression_count: usize,
    pub regressed: bool,
    pub points: Vec<TrendPoint>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Converts Unix epoch seconds to an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_unix_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn host_summary_str(host: &HostInfo) -> String {
    format!(
        "{} {} ({}, {} CPUs)",
        host.os, host.arch, host.cpu_model, host.logical_cpus
    )
}

fn summary_is_finite(s: &SampleSummary) -> bool {
    s.min_ms.is_finite()
        && s.median_ms.is_finite()
        && s.mean_ms.is_finite()
        && s.p95_ms.is_finite()
        && s.max_ms.is_finite()
        && s.mad_ms.is_finite()
        && s.iqr_ms.is_finite()
        && s.cv_pct.is_finite()
}

impl BenchmarkSnapshot {
    /// Builds a validated `BenchmarkSnapshot` from raw wall-time and optional RSS samples.
    pub fn from_samples(
        label: String,
        command: String,
        git_sha: Option<String>,
        host: HostInfo,
        wall_ms: Vec<f64>,
        peak_rss_kib: Vec<u64>,
        stdout_sha256: Option<String>,
    ) -> Result<Self, String> {
        if wall_ms.is_empty() {
            return Err("cannot create benchmark snapshot with empty wall_ms samples".to_string());
        }
        if wall_ms.len() > MAX_SNAPSHOT_SAMPLES {
            return Err(format!(
                "snapshot wall_ms sample count ({}) exceeds limit ({MAX_SNAPSHOT_SAMPLES})",
                wall_ms.len()
            ));
        }
        if wall_ms.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err(
                "snapshot wall_ms samples must all be finite non-negative numbers".to_string(),
            );
        }
        let created_at_unix = now_unix_secs();
        let created_at = format_unix_iso8601(created_at_unix);
        let wall_summary = stats::summarize(&wall_ms);
        let peak_rss_median_kib = median_u64(&peak_rss_kib);
        let peak_rss_summary = if peak_rss_kib.is_empty() {
            None
        } else {
            let as_f64: Vec<f64> = peak_rss_kib.iter().map(|&v| v as f64).collect();
            Some(stats::summarize(&as_f64))
        };
        let clean_label = if label.trim().is_empty() {
            if !command.trim().is_empty() {
                command.clone()
            } else {
                "snapshot".to_string()
            }
        } else {
            label
        };
        let clean_sha = stdout_sha256.filter(|s| !s.trim().is_empty());
        let env_warnings = crate::env_audit::collect_env_audit().warnings;

        Ok(Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            created_at,
            created_at_unix,
            label: clean_label,
            command,
            git_sha: git_sha.filter(|s| !s.trim().is_empty()),
            host,
            wall_ms,
            peak_rss_kib,
            wall_summary,
            peak_rss_summary,
            peak_rss_median_kib,
            stdout_sha256: clean_sha,
            env_warnings,
        })
    }
}

/// Parses and strictly validates a portable benchmark snapshot JSON payload.
pub fn parse_snapshot_str(
    raw: &str,
    fallback_label: Option<&str>,
) -> Result<BenchmarkSnapshot, String> {
    let mut snap: BenchmarkSnapshot =
        serde_json::from_str(raw).map_err(|e| format!("invalid benchmark snapshot JSON: {e}"))?;

    if snap.schema_version == 0 || snap.schema_version > SNAPSHOT_SCHEMA_VERSION {
        return Err(format!(
            "unsupported snapshot schema_version {} (supported: 1..={SNAPSHOT_SCHEMA_VERSION})",
            snap.schema_version
        ));
    }
    if snap.wall_ms.is_empty() {
        return Err("invalid benchmark snapshot: wall_ms sample array is empty".to_string());
    }
    if snap.wall_ms.len() > MAX_SNAPSHOT_SAMPLES {
        return Err(format!(
            "invalid benchmark snapshot: wall_ms has {} samples (limit {MAX_SNAPSHOT_SAMPLES})",
            snap.wall_ms.len()
        ));
    }
    if snap.peak_rss_kib.len() > MAX_SNAPSHOT_SAMPLES {
        return Err(format!(
            "invalid benchmark snapshot: peak_rss_kib has {} samples (limit {MAX_SNAPSHOT_SAMPLES})",
            snap.peak_rss_kib.len()
        ));
    }
    if snap.wall_ms.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err(
            "invalid benchmark snapshot: wall_ms contains non-finite or negative value".to_string(),
        );
    }

    // Recompute summary if count drifted or any field was non-finite.
    if snap.wall_summary.count != snap.wall_ms.len() || !summary_is_finite(&snap.wall_summary) {
        snap.wall_summary = stats::summarize(&snap.wall_ms);
    }

    if !snap.peak_rss_kib.is_empty() {
        let rss_f64: Vec<f64> = snap.peak_rss_kib.iter().map(|&v| v as f64).collect();
        if snap.peak_rss_median_kib.is_none() {
            snap.peak_rss_median_kib = median_u64(&snap.peak_rss_kib);
        }
        let needs_rss_summary = match &snap.peak_rss_summary {
            None => true,
            Some(s) => s.count != snap.peak_rss_kib.len() || !summary_is_finite(s),
        };
        if needs_rss_summary {
            snap.peak_rss_summary = Some(stats::summarize(&rss_f64));
        }
    }

    if snap.label.trim().is_empty() {
        snap.label = fallback_label
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .or_else(|| (!snap.command.trim().is_empty()).then(|| snap.command.clone()))
            .unwrap_or_else(|| "snapshot".to_string());
    }
    if snap.created_at.trim().is_empty() {
        snap.created_at = format_unix_iso8601(snap.created_at_unix);
    }
    snap.stdout_sha256 = snap.stdout_sha256.filter(|s| !s.trim().is_empty());
    snap.git_sha = snap.git_sha.filter(|s| !s.trim().is_empty());

    Ok(snap)
}

/// Loads and validates a benchmark snapshot JSON file from disk.
pub fn load_snapshot(path: &Path) -> Result<BenchmarkSnapshot, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read snapshot '{}': {e}", path.display()))?;
    let fallback = path.file_stem().and_then(|s| s.to_str());
    parse_snapshot_str(&raw, fallback)
        .map_err(|e| format!("failed to load snapshot '{}': {e}", path.display()))
}

/// Serializes and saves a `BenchmarkSnapshot` to disk (creating parent directories if needed).
pub fn save_snapshot(path: &Path, snapshot: &BenchmarkSnapshot) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create directory '{}' for snapshot: {e}",
                    parent.display()
                )
            })?;
        }
    }
    let json = serde_json::to_string_pretty(snapshot)
        .map_err(|e| format!("failed to serialize benchmark snapshot: {e}"))?;
    fs::write(path, format!("{json}\n"))
        .map_err(|e| format!("failed to write snapshot '{}': {e}", path.display()))
}

fn resolve_work_dir(path: Option<&str>) -> Result<PathBuf, String> {
    match path {
        Some(p) => Ok(PathBuf::from(p)),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}")),
    }
}

/// Runs a single command and captures its full wall-time, Peak RSS, and stdout SHA-256 snapshot.
pub fn capture_snapshot(params: CaptureSnapshotParams) -> Result<BenchmarkSnapshot, String> {
    let cwd = resolve_work_dir(params.path.as_deref())?;
    let prepare_cmd = match params.prepare_cmd {
        Some(ref raw) => Some(runner::normalize_prepare_cmd(raw)?),
        None => None,
    };
    let cleanup_cmd = match params.cleanup_cmd {
        Some(ref raw) => Some(runner::normalize_cleanup_cmd(raw)?),
        None => None,
    };
    let runs = params.pairs.max(3);
    let measure_rss = params.require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    let probe = runner::run_command_with_hooks(
        &params.cmd,
        &cwd,
        params.pin_core,
        true,
        &params.env_vars,
        prepare_cmd.as_deref(),
        cleanup_cmd.as_deref(),
    )?;
    if probe.exit_code != 0 {
        return Err(format!(
            "command '{}' exited {}: {}",
            params.cmd,
            probe.exit_code,
            String::from_utf8_lossy(&probe.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    let stdout_sha = sha256_hex(&probe.stdout);

    for i in 0..params.warmup {
        let out = runner::run_command_with_hooks(
            &params.cmd,
            &cwd,
            params.pin_core,
            false,
            &params.env_vars,
            prepare_cmd.as_deref(),
            cleanup_cmd.as_deref(),
        )?;
        if out.exit_code != 0 {
            return Err(format!(
                "command '{}' failed during warmup {} (exit {})",
                params.cmd,
                i + 1,
                out.exit_code
            ));
        }
    }

    let mut wall_ms = Vec::with_capacity(runs);
    let mut peak_rss_kib = Vec::with_capacity(runs);
    for i in 0..runs {
        let out = runner::run_command_with_hooks(
            &params.cmd,
            &cwd,
            params.pin_core,
            measure_rss,
            &params.env_vars,
            prepare_cmd.as_deref(),
            cleanup_cmd.as_deref(),
        )?;
        if out.exit_code != 0 {
            return Err(format!(
                "command '{}' failed on run {} (exit {})",
                params.cmd,
                i + 1,
                out.exit_code
            ));
        }
        wall_ms.push(out.wall_ms);
        if let Some(kb) = out.peak_rss_kb {
            peak_rss_kib.push(kb);
        } else if params.require_rss {
            return Err("peak RSS measurement unavailable on this platform".to_string());
        }
    }
    if peak_rss_kib.is_empty() {
        if let Some(kb) = probe.peak_rss_kb {
            peak_rss_kib.push(kb);
        }
    }

    let git_sha = git::head_sha(&cwd).ok();
    let host = runner::collect_host_info();
    let label = params.label.unwrap_or_else(|| {
        if let Some(ref sha) = git_sha {
            format!("{}@{}", params.cmd, hash_prefix(sha, 8))
        } else {
            params.cmd.clone()
        }
    });

    BenchmarkSnapshot::from_samples(
        label,
        params.cmd,
        git_sha,
        host,
        wall_ms,
        peak_rss_kib,
        Some(stdout_sha),
    )
}

/// Runs a candidate command and compares it statistically against a saved baseline snapshot.
///
/// Returns both the standard `CompareResult` (compatible with all `oa compare` renderers)
/// and the freshly captured candidate `BenchmarkSnapshot` (so callers can optionally save it).
pub fn compare_against_snapshot(
    params: CompareSnapshotParams,
) -> Result<(CompareResult, BenchmarkSnapshot), String> {
    let min_speedup = validate_min_speedup(params.min_speedup)?;
    let alpha = validate_alpha(params.alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", params.max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", params.max_wall_regression)?;

    let baseline = load_snapshot(Path::new(&params.baseline_snapshot))?;
    let require_rss = params.metric == MetricTarget::Rss
        || params.metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    if require_rss && baseline.peak_rss_kib.is_empty() {
        return Err(format!(
            "baseline snapshot '{}' has no peak_rss_kib samples; cannot evaluate {:?} or --max-rss-regression",
            params.baseline_snapshot, params.metric
        ));
    }

    let cand_snap = capture_snapshot(CaptureSnapshotParams {
        path: params.path,
        cmd: params.cmd.clone(),
        prepare_cmd: params.prepare_cmd,
        cleanup_cmd: params.cleanup_cmd,
        label: params.label,
        env_vars: params.env_vars,
        pairs: params.pairs,
        warmup: params.warmup,
        pin_core: params.pin_core,
        require_rss,
    })?;

    let sha_a = baseline.stdout_sha256.clone().unwrap_or_default();
    let sha_b = cand_snap.stdout_sha256.clone().unwrap_or_default();
    let mut warnings = Vec::new();

    let outputs_identical = if let Some(ref base_sha) = baseline.stdout_sha256 {
        let same = base_sha == &sha_b;
        if params.check_output && !same {
            return Err(format!(
                "stdout SHA-256 mismatch vs snapshot '{}': snapshot={}.. vs candidate={}..",
                baseline.label,
                hash_prefix(base_sha, 16),
                hash_prefix(&sha_b, 16)
            ));
        }
        same
    } else {
        if params.check_output {
            warnings.push(
                "baseline snapshot does not contain stdout_sha256; output equivalence could not be verified"
                    .to_string(),
            );
        }
        true
    };

    if baseline.host.os != cand_snap.host.os
        || baseline.host.arch != cand_snap.host.arch
        || baseline.host.cpu_model != cand_snap.host.cpu_model
    {
        warnings.push(format!(
            "cross-host comparison: snapshot host '{}' differs from current host '{}'",
            host_summary_str(&baseline.host),
            host_summary_str(&cand_snap.host)
        ));
    }

    let wall_cmp =
        stats::compare_samples(&baseline.wall_ms, &cand_snap.wall_ms, min_speedup, alpha);
    let rss_cmp = if !baseline.peak_rss_kib.is_empty() && !cand_snap.peak_rss_kib.is_empty() {
        let base_rss_f64: Vec<f64> = baseline.peak_rss_kib.iter().map(|&v| v as f64).collect();
        let cand_rss_f64: Vec<f64> = cand_snap.peak_rss_kib.iter().map(|&v| v as f64).collect();
        Some(stats::compare_samples(
            &base_rss_f64,
            &cand_rss_f64,
            min_speedup,
            alpha,
        ))
    } else {
        None
    };

    let (cmp, secondary_stats, verdict, reason) = evaluate_joint_verdict(
        params.metric,
        wall_cmp,
        rss_cmp,
        max_rss_regression,
        max_wall_regression,
    )?;
    warnings.extend(collect_noise_warnings(&cmp, params.metric));

    let pair_len = match params.metric {
        MetricTarget::Wall | MetricTarget::Pareto => {
            baseline.wall_ms.len().min(cand_snap.wall_ms.len())
        }
        MetricTarget::Rss => baseline
            .peak_rss_kib
            .len()
            .min(cand_snap.peak_rss_kib.len()),
    };
    let mut pair_samples = Vec::with_capacity(pair_len);
    for idx in 0..pair_len {
        let (va, vb) = match params.metric {
            MetricTarget::Wall | MetricTarget::Pareto => {
                (baseline.wall_ms[idx], cand_snap.wall_ms[idx])
            }
            MetricTarget::Rss => (
                baseline.peak_rss_kib[idx] as f64,
                cand_snap.peak_rss_kib[idx] as f64,
            ),
        };
        pair_samples.push(ComparePairSample {
            pair: idx + 1,
            order: "SNAP".to_string(),
            value_a: va,
            value_b: vb,
            ratio: if vb > 0.0 { va / vb } else { 0.0 },
        });
    }

    let result = CompareResult {
        cmd_a: format!("snapshot:{}", baseline.label),
        cmd_b: cand_snap.label.clone(),
        bench_cmd: Some(params.cmd),
        metric: params.metric,
        verdict,
        reason: Some(reason),
        stats: cmp,
        secondary_stats,
        peak_rss_a_kb: baseline.peak_rss_median_kib,
        peak_rss_b_kb: cand_snap.peak_rss_median_kib,
        heap_diff: None,
        stdout_sha256_a: sha_a,
        stdout_sha256_b: sha_b,
        outputs_identical,
        pair_samples,
        warnings,
        env_warnings: cand_snap.env_warnings.clone(),
    };

    Ok((result, cand_snap))
}

/// Compares two loaded `BenchmarkSnapshot` distributions offline without executing any commands.
#[allow(clippy::too_many_arguments)]
pub fn compare_snapshots(
    baseline: &BenchmarkSnapshot,
    candidate: &BenchmarkSnapshot,
    metric: MetricTarget,
    max_rss_regression: Option<f64>,
    max_wall_regression: Option<f64>,
    min_speedup: f64,
    alpha: f64,
    check_output: bool,
) -> Result<CompareResult, String> {
    let min_speedup = validate_min_speedup(min_speedup)?;
    let alpha = validate_alpha(alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", max_wall_regression)?;

    if baseline.wall_ms.is_empty() {
        return Err("baseline snapshot has no wall_ms samples".to_string());
    }
    if candidate.wall_ms.is_empty() {
        return Err("candidate snapshot has no wall_ms samples".to_string());
    }

    let require_rss = metric == MetricTarget::Rss
        || metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    if require_rss && baseline.peak_rss_kib.is_empty() {
        return Err(format!(
            "baseline snapshot '{}' has no peak_rss_kib samples; cannot evaluate {:?} or RSS regression guardrail",
            baseline.label, metric
        ));
    }
    if require_rss && candidate.peak_rss_kib.is_empty() {
        return Err(format!(
            "candidate snapshot '{}' has no peak_rss_kib samples; cannot evaluate {:?} or RSS regression guardrail",
            candidate.label, metric
        ));
    }

    let sha_a = baseline.stdout_sha256.clone().unwrap_or_default();
    let sha_b = candidate.stdout_sha256.clone().unwrap_or_default();
    let mut warnings = Vec::new();

    let outputs_identical = match (&baseline.stdout_sha256, &candidate.stdout_sha256) {
        (Some(base_sha), Some(cand_sha)) => {
            let same = base_sha == cand_sha;
            if check_output && !same {
                return Err(format!(
                    "stdout SHA-256 mismatch between '{}' ({}..) and '{}' ({}..)",
                    baseline.label,
                    hash_prefix(base_sha, 16),
                    candidate.label,
                    hash_prefix(cand_sha, 16)
                ));
            }
            same
        }
        _ => {
            if check_output {
                warnings.push(
                    "one or both snapshots do not contain stdout_sha256; output equivalence could not be verified"
                        .to_string(),
                );
            }
            true
        }
    };

    if baseline.host.os != candidate.host.os
        || baseline.host.arch != candidate.host.arch
        || baseline.host.cpu_model != candidate.host.cpu_model
    {
        warnings.push(format!(
            "cross-host comparison: baseline host '{}' differs from candidate host '{}'",
            host_summary_str(&baseline.host),
            host_summary_str(&candidate.host)
        ));
    }
    if !baseline.command.is_empty()
        && !candidate.command.is_empty()
        && baseline.command != candidate.command
    {
        warnings.push(format!(
            "snapshot commands differ: baseline '{}' vs candidate '{}'",
            baseline.command, candidate.command
        ));
    }

    let wall_cmp =
        stats::compare_samples(&baseline.wall_ms, &candidate.wall_ms, min_speedup, alpha);
    let rss_cmp = if !baseline.peak_rss_kib.is_empty() && !candidate.peak_rss_kib.is_empty() {
        let base_rss_f64: Vec<f64> = baseline.peak_rss_kib.iter().map(|&v| v as f64).collect();
        let cand_rss_f64: Vec<f64> = candidate.peak_rss_kib.iter().map(|&v| v as f64).collect();
        Some(stats::compare_samples(
            &base_rss_f64,
            &cand_rss_f64,
            min_speedup,
            alpha,
        ))
    } else {
        None
    };

    let (cmp, secondary_stats, mut verdict, mut reason) = evaluate_joint_verdict(
        metric,
        wall_cmp,
        rss_cmp,
        max_rss_regression,
        max_wall_regression,
    )?;

    // Under MetricTarget::Wall / Rss, also enforce an explicit primary-metric guardrail when
    // provided (e.g. via `--max-regression-pct`, `--max-wall-regression`, `--max-rss-pct`, or
    // `--max-rss-regression`).
    if metric == MetricTarget::Wall && verdict != BenchVerdict::Slower {
        if let Some(limit) = max_wall_regression {
            let limit = limit.max(1.0);
            if cmp.baseline.median_ms > 1e-9 {
                let wall_slowdown = cmp.candidate.median_ms / cmp.baseline.median_ms;
                if wall_slowdown > limit {
                    let reg_pct = (wall_slowdown - 1.0) * 100.0;
                    let lim_pct = (limit - 1.0) * 100.0;
                    verdict = BenchVerdict::Slower;
                    reason = format!(
                        "Wall guardrail rejected: wall time regressed by +{reg_pct:.1}% ({:.2} -> {:.2} ms, limit +{lim_pct:.1}%)",
                        cmp.baseline.median_ms, cmp.candidate.median_ms
                    );
                }
            }
        }
    } else if metric == MetricTarget::Rss && verdict != BenchVerdict::Slower {
        if let Some(limit) = max_rss_regression {
            let limit = limit.max(1.0);
            if cmp.baseline.median_ms > 1e-9 {
                let rss_inflation = cmp.candidate.median_ms / cmp.baseline.median_ms;
                if rss_inflation > limit {
                    let reg_pct = (rss_inflation - 1.0) * 100.0;
                    let lim_pct = (limit - 1.0) * 100.0;
                    verdict = BenchVerdict::Slower;
                    reason = format!(
                        "RSS guardrail rejected: peak RSS regressed by +{reg_pct:.1}% ({:.0} -> {:.0} KiB, limit +{lim_pct:.1}%)",
                        cmp.baseline.median_ms, cmp.candidate.median_ms
                    );
                }
            }
        }
    }

    warnings.extend(collect_noise_warnings(&cmp, metric));

    let pair_samples: Vec<ComparePairSample> = match metric {
        MetricTarget::Wall | MetricTarget::Pareto => baseline
            .wall_ms
            .iter()
            .zip(candidate.wall_ms.iter())
            .enumerate()
            .map(|(idx, (&va, &vb))| ComparePairSample {
                pair: idx + 1,
                order: "SNAP".to_string(),
                value_a: va,
                value_b: vb,
                ratio: if vb > 0.0 { va / vb } else { 0.0 },
            })
            .collect(),
        MetricTarget::Rss => baseline
            .peak_rss_kib
            .iter()
            .zip(candidate.peak_rss_kib.iter())
            .enumerate()
            .map(|(idx, (&ra, &rb))| {
                let va = ra as f64;
                let vb = rb as f64;
                ComparePairSample {
                    pair: idx + 1,
                    order: "SNAP".to_string(),
                    value_a: va,
                    value_b: vb,
                    ratio: if vb > 0.0 { va / vb } else { 0.0 },
                }
            })
            .collect(),
    };

    let mut env_warnings = Vec::new();
    for w in &baseline.env_warnings {
        env_warnings.push(format!("baseline: {w}"));
    }
    for w in &candidate.env_warnings {
        env_warnings.push(format!("candidate: {w}"));
    }

    let bench_cmd = if !baseline.command.is_empty() && baseline.command == candidate.command {
        Some(baseline.command.clone())
    } else {
        None
    };

    Ok(CompareResult {
        cmd_a: format!("snapshot:{}", baseline.label),
        cmd_b: format!("snapshot:{}", candidate.label),
        bench_cmd,
        metric,
        verdict,
        reason: Some(reason),
        stats: cmp,
        secondary_stats,
        peak_rss_a_kb: baseline.peak_rss_median_kib,
        peak_rss_b_kb: candidate.peak_rss_median_kib,
        heap_diff: None,
        stdout_sha256_a: sha_a,
        stdout_sha256_b: sha_b,
        outputs_identical,
        pair_samples,
        warnings,
        env_warnings,
    })
}

/// Loads two saved benchmark snapshot JSON files and compares them offline (`oa snapshot-diff`).
pub fn diff_snapshots(params: SnapshotDiffParams) -> Result<CompareResult, String> {
    if params.baseline_snapshot.trim().is_empty() {
        return Err("missing baseline snapshot path".to_string());
    }
    if params.candidate_snapshot.trim().is_empty() {
        return Err("missing candidate snapshot path".to_string());
    }
    let baseline = load_snapshot(Path::new(&params.baseline_snapshot))?;
    let candidate = load_snapshot(Path::new(&params.candidate_snapshot))?;
    compare_snapshots(
        &baseline,
        &candidate,
        params.metric,
        params.max_rss_regression,
        params.max_wall_regression,
        params.min_speedup,
        params.alpha,
        params.check_output,
    )
}

/// Renders a human-readable text summary for an offline `oa snapshot-diff` result.
pub fn render_snapshot_diff_text(res: &CompareResult) -> String {
    use std::fmt::Write as _;

    let unit = match res.metric {
        MetricTarget::Wall | MetricTarget::Pareto => "ms",
        MetricTarget::Rss => "KiB",
    };
    let mut out = String::new();
    let _ = writeln!(out, "Verdict : {:?} (metric {:?})", res.verdict, res.metric);
    if let Some(ref reason) = res.reason {
        let _ = writeln!(out, "Reason  : {reason}");
    }
    if let Some(ref bcmd) = res.bench_cmd {
        let _ = writeln!(out, "Bench   : {bcmd}");
    }
    let _ = writeln!(
        out,
        "Base    : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})  [{}]",
        res.stats.baseline.median_ms,
        res.stats.baseline.p95_ms,
        res.stats.baseline.mad_ms,
        res.stats.baseline.count,
        res.cmd_a
    );
    let _ = writeln!(
        out,
        "Cand    : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})  [{}]",
        res.stats.candidate.median_ms,
        res.stats.candidate.p95_ms,
        res.stats.candidate.mad_ms,
        res.stats.candidate.count,
        res.cmd_b
    );
    let _ = writeln!(
        out,
        "Gain    : {:.2}x (95% CI [{:.2}x, {:.2}x], Mann-Whitney p={:.4})",
        res.stats.paired_ratio_median,
        res.stats.ci95_low,
        res.stats.ci95_high,
        res.stats.mann_whitney_p
    );
    if let (Some(ra), Some(rb)) = (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        let pct = if ra > 0 {
            ((rb as f64 - ra as f64) / ra as f64) * 100.0
        } else {
            0.0
        };
        let _ = writeln!(out, "PeakRSS : {ra} KiB -> {rb} KiB ({pct:+.1}%)");
    }
    if !res.stdout_sha256_a.is_empty() || !res.stdout_sha256_b.is_empty() {
        let _ = writeln!(
            out,
            "Output  : {} (A={}.. B={}..)",
            if res.outputs_identical {
                "identical SHA-256"
            } else {
                "differs"
            },
            hash_prefix(&res.stdout_sha256_a, 16),
            hash_prefix(&res.stdout_sha256_b, 16)
        );
    }
    for w in &res.warnings {
        let _ = writeln!(out, "Warning : {w}");
    }
    for w in &res.env_warnings {
        let _ = writeln!(out, "EnvWarn : {w}");
    }
    out
}

fn load_snapshots_from_inputs_min(
    inputs: &[String],
    min_count: usize,
    cmd_label: &str,
) -> Result<Vec<(String, BenchmarkSnapshot)>, String> {
    if inputs.is_empty() {
        return Err(format!(
            "{cmd_label} requires at least {min_count} snapshot JSON file(s) (or a directory of .json snapshots)"
        ));
    }
    let mut resolved_files: Vec<PathBuf> = Vec::new();
    for raw in inputs {
        let p = PathBuf::from(raw);
        let meta = fs::metadata(&p)
            .map_err(|e| format!("failed to access snapshot path '{}': {e}", p.display()))?;
        if meta.is_dir() {
            let mut dir_files: Vec<PathBuf> = Vec::new();
            let rd = fs::read_dir(&p)
                .map_err(|e| format!("failed to read snapshot directory '{}': {e}", p.display()))?;
            for entry in rd {
                let entry = entry.map_err(|e| {
                    format!("failed to read entry in directory '{}': {e}", p.display())
                })?;
                let path = entry.path();
                let is_json = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
                if is_json && path.is_file() {
                    dir_files.push(path);
                }
            }
            dir_files.sort();
            resolved_files.extend(dir_files);
        } else if meta.is_file() {
            resolved_files.push(p);
        } else {
            return Err(format!(
                "snapshot path '{}' is neither a regular file nor a directory",
                p.display()
            ));
        }
    }

    if resolved_files.len() < min_count {
        return Err(format!(
            "{cmd_label} requires at least {min_count} snapshot file(s) (found {})",
            resolved_files.len()
        ));
    }

    let mut loaded = Vec::with_capacity(resolved_files.len());
    for file in resolved_files {
        let snap = load_snapshot(&file)?;
        loaded.push((file.to_string_lossy().to_string(), snap));
    }
    Ok(loaded)
}

/// Loads snapshot files from a list of file and/or directory paths (requiring at least 2 for `oa trend`).
pub fn load_snapshots_from_inputs(
    inputs: &[String],
) -> Result<Vec<(String, BenchmarkSnapshot)>, String> {
    load_snapshots_from_inputs_min(inputs, 2, "oa trend")
}

/// Loads 1 or more saved snapshot files (or directories of `.json` snapshots) for `oa snapshot-info`.
pub fn load_snapshots_for_info(
    inputs: &[String],
) -> Result<Vec<(String, BenchmarkSnapshot)>, String> {
    load_snapshots_from_inputs_min(inputs, 1, "oa snapshot-info")
}

fn clean_info_f64(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn clean_sort_f64(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        f64::INFINITY
    }
}

/// Builds a `SnapshotInfoReport` from already-loaded `(source_path, BenchmarkSnapshot)` entries.
pub fn build_snapshot_info_report(
    mut loaded: Vec<(String, BenchmarkSnapshot)>,
    sort: SnapshotInfoSort,
) -> Result<SnapshotInfoReport, String> {
    if loaded.is_empty() {
        return Err("oa snapshot-info requires at least 1 snapshot".to_string());
    }
    match sort {
        SnapshotInfoSort::Timestamp => {
            loaded.sort_by(|(pa, a), (pb, b)| {
                a.created_at_unix
                    .cmp(&b.created_at_unix)
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| pa.cmp(pb))
            });
        }
        SnapshotInfoSort::Name => {
            loaded.sort_by(|(pa, a), (pb, b)| {
                a.label
                    .cmp(&b.label)
                    .then_with(|| a.created_at_unix.cmp(&b.created_at_unix))
                    .then_with(|| pa.cmp(pb))
            });
        }
        SnapshotInfoSort::Median => {
            loaded.sort_by(|(pa, a), (pb, b)| {
                clean_sort_f64(a.wall_summary.median_ms)
                    .total_cmp(&clean_sort_f64(b.wall_summary.median_ms))
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| pa.cmp(pb))
            });
        }
        SnapshotInfoSort::Rss => {
            loaded.sort_by(|(pa, a), (pb, b)| {
                a.peak_rss_median_kib
                    .is_none()
                    .cmp(&b.peak_rss_median_kib.is_none())
                    .then_with(|| a.peak_rss_median_kib.cmp(&b.peak_rss_median_kib))
                    .then_with(|| {
                        clean_sort_f64(a.wall_summary.median_ms)
                            .total_cmp(&clean_sort_f64(b.wall_summary.median_ms))
                    })
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| pa.cmp(pb))
            });
        }
        SnapshotInfoSort::None => {}
    }

    let mut snapshots = Vec::with_capacity(loaded.len());
    for (source_path, snap) in loaded {
        let s = &snap.wall_summary;
        let sample_count = snap.wall_ms.len();
        snapshots.push(SnapshotInfoEntry {
            source_path,
            schema_version: snap.schema_version,
            label: snap.label,
            command: snap.command,
            git_sha: snap.git_sha,
            created_at: snap.created_at,
            created_at_unix: snap.created_at_unix,
            host_summary: host_summary_str(&snap.host),
            host_os: snap.host.os,
            host_arch: snap.host.arch,
            cpu_model: snap.host.cpu_model,
            logical_cpus: snap.host.logical_cpus,
            runs: sample_count,
            sample_count,
            min_ms: clean_info_f64(s.min_ms),
            median_ms: clean_info_f64(s.median_ms),
            mean_ms: clean_info_f64(s.mean_ms),
            p95_ms: clean_info_f64(s.p95_ms),
            max_ms: clean_info_f64(s.max_ms),
            mad_ms: clean_info_f64(s.mad_ms),
            iqr_ms: clean_info_f64(s.iqr_ms),
            cv_pct: clean_info_f64(s.cv_pct),
            peak_rss_kib: snap.peak_rss_median_kib,
            peak_rss_sample_count: snap.peak_rss_kib.len(),
            stdout_sha256: snap.stdout_sha256,
            env_warnings: snap.env_warnings,
        });
    }

    Ok(SnapshotInfoReport {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        sort_by: sort,
        snapshot_count: snapshots.len(),
        snapshots,
    })
}

/// Loads and inspects 1 or more saved benchmark snapshot JSON files or directories offline (`oa snapshot-info`).
pub fn inspect_snapshots(
    inputs: &[String],
    sort: SnapshotInfoSort,
) -> Result<SnapshotInfoReport, String> {
    let loaded = load_snapshots_for_info(inputs)?;
    build_snapshot_info_report(loaded, sort)
}

/// Renders a human-readable text report for `oa snapshot-info`.
pub fn render_snapshot_info_text(rep: &SnapshotInfoReport) -> String {
    let mut out = String::with_capacity(256 + rep.snapshots.len() * 240);
    let plural = if rep.snapshot_count == 1 {
        "snapshot"
    } else {
        "snapshots"
    };
    let _ = writeln!(out, "oa snapshot-info ({} {plural})", rep.snapshot_count);
    for (idx, s) in rep.snapshots.iter().enumerate() {
        if rep.snapshot_count > 1 {
            let _ = writeln!(out, "\n[{}] {}", idx + 1, s.label);
        }
        let _ = writeln!(out, "Label   : {}", s.label);
        let _ = writeln!(out, "Path    : {}", s.source_path);
        let _ = writeln!(out, "Command : {}", s.command);
        let _ = writeln!(
            out,
            "Wall    : {:.2} ms median (p95 {:.2} ms, IQR {:.2} ms, CV {:.2}%, n={})",
            clean_info_f64(s.median_ms),
            clean_info_f64(s.p95_ms),
            clean_info_f64(s.iqr_ms),
            clean_info_f64(s.cv_pct),
            s.sample_count
        );
        if let Some(kb) = s.peak_rss_kib {
            let _ = writeln!(
                out,
                "PeakRSS : {kb} KiB median (n={})",
                s.peak_rss_sample_count
            );
        } else {
            let _ = writeln!(out, "PeakRSS : n/a");
        }
        if let Some(ref sha) = s.stdout_sha256 {
            let _ = writeln!(out, "SHA-256 : {}..", hash_prefix(sha, 16));
        } else {
            let _ = writeln!(out, "SHA-256 : n/a");
        }
        if let Some(ref git_sha) = s.git_sha {
            let _ = writeln!(out, "GitSHA  : {git_sha}");
        }
        let _ = writeln!(out, "Host    : {}", s.host_summary);
        let _ = writeln!(out, "Created : {}", s.created_at);
        for w in &s.env_warnings {
            let _ = writeln!(out, "EnvWarn : {w}");
        }
    }
    out
}

/// Renders a GitHub-flavored Markdown summary table for `oa snapshot-info --format md`.
pub fn render_snapshot_info_markdown(rep: &SnapshotInfoReport) -> String {
    let mut out = String::with_capacity(256 + rep.snapshots.len() * 180);
    let _ = writeln!(
        out,
        "### oa Snapshot Info ({} snapshot{})\n",
        rep.snapshot_count,
        if rep.snapshot_count == 1 { "" } else { "s" }
    );
    let _ = writeln!(
        out,
        "| Label | Path | Command | Runs | Median (ms) | p95 (ms) | IQR (ms) | CV % | Peak RSS | SHA-256 | Host | Created |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |"
    );
    for s in &rep.snapshots {
        let rss = s
            .peak_rss_kib
            .map(|kb| format!("{kb} KiB"))
            .unwrap_or_else(|| "n/a".to_string());
        let sha = s
            .stdout_sha256
            .as_deref()
            .map(|h| format_md_code_span(&format!("{}..", hash_prefix(h, 12)), false))
            .unwrap_or_else(|| "n/a".to_string());
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2}% | {} | {} | {} | {} |",
            format_md_code_span(&s.label, true),
            format_md_code_span(&s.source_path, true),
            format_md_code_span(&s.command, true),
            s.sample_count,
            clean_info_f64(s.median_ms),
            clean_info_f64(s.p95_ms),
            clean_info_f64(s.iqr_ms),
            clean_info_f64(s.cv_pct),
            rss,
            sha,
            escape_md_table_cell(&s.host_summary),
            escape_md_table_cell(&s.created_at),
        );
    }
    out
}

/// Renders a strict RFC 4180 CSV report for `oa snapshot-info --format csv` and `--csv <FILE>`.
pub fn render_snapshot_info_csv(rep: &SnapshotInfoReport) -> String {
    let mut out = String::with_capacity(256 + rep.snapshots.len() * 200);
    out.push_str(
        "label,path,command,runs,sample_count,min_ms,median_ms,mean_ms,p95_ms,max_ms,mad_ms,iqr_ms,cv_pct,peak_rss_kib,stdout_sha256,git_sha,host,cpu_model,logical_cpus,created_at\n",
    );
    for s in &rep.snapshots {
        let rss = s.peak_rss_kib.map(|kb| kb.to_string()).unwrap_or_default();
        let sha = s.stdout_sha256.as_deref().unwrap_or("");
        let git_sha = s.git_sha.as_deref().unwrap_or("");
        let _ = writeln!(
            out,
            "{},{},{},{},{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.2},{},{},{},{},{},{},{}",
            escape_csv_field(&s.label),
            escape_csv_field(&s.source_path),
            escape_csv_field(&s.command),
            s.runs,
            s.sample_count,
            clean_info_f64(s.min_ms),
            clean_info_f64(s.median_ms),
            clean_info_f64(s.mean_ms),
            clean_info_f64(s.p95_ms),
            clean_info_f64(s.max_ms),
            clean_info_f64(s.mad_ms),
            clean_info_f64(s.iqr_ms),
            clean_info_f64(s.cv_pct),
            rss,
            escape_csv_field(sha),
            escape_csv_field(git_sha),
            escape_csv_field(&s.host_summary),
            escape_csv_field(&s.cpu_model),
            s.logical_cpus,
            escape_csv_field(&s.created_at),
        );
    }
    out
}

fn safe_delta_pct(reference: f64, candidate: f64) -> f64 {
    if reference.is_finite() && candidate.is_finite() && reference > 1e-12 {
        ((candidate - reference) / reference) * 100.0
    } else {
        0.0
    }
}

fn safe_speedup(reference: f64, candidate: f64) -> f64 {
    if reference.is_finite() && candidate.is_finite() && candidate > 1e-12 {
        reference / candidate
    } else {
        1.0
    }
}

fn is_regression(
    delta_pct: f64,
    threshold_pct: f64,
    cmp: &ComparisonStats,
    n_ref: usize,
    n_cand: usize,
) -> bool {
    if !delta_pct.is_finite() || delta_pct <= threshold_pct {
        return false;
    }
    if n_ref < 4 || n_cand < 4 {
        true
    } else {
        cmp.verdict == BenchVerdict::Slower
    }
}

/// Runs longitudinal trend analysis over loaded `(source_path, BenchmarkSnapshot)` entries.
pub fn analyze_trend_snapshots(
    mut loaded: Vec<(String, BenchmarkSnapshot)>,
    sort: TrendSort,
    metric: MetricTarget,
    threshold_pct: f64,
    alpha: f64,
) -> Result<TrendReport, String> {
    if !threshold_pct.is_finite() || threshold_pct < 0.0 {
        return Err(format!(
            "invalid --threshold '{threshold_pct}': must be a finite number >= 0"
        ));
    }
    let alpha = validate_alpha(alpha)?;
    if loaded.len() < 2 {
        return Err(format!(
            "oa trend requires at least 2 snapshots (found {})",
            loaded.len()
        ));
    }

    match sort {
        TrendSort::Time => {
            loaded.sort_by(|a, b| {
                a.1.created_at_unix
                    .cmp(&b.1.created_at_unix)
                    .then_with(|| a.1.created_at.cmp(&b.1.created_at))
                    .then_with(|| a.0.cmp(&b.0))
            });
        }
        TrendSort::Name => {
            loaded.sort_by(|a, b| a.1.label.cmp(&b.1.label).then_with(|| a.0.cmp(&b.0)));
        }
        TrendSort::None => {}
    }

    let min_ratio = (1.0 + threshold_pct / 100.0).max(1.001);
    let first = &loaded[0].1;
    let first_host = host_summary_str(&first.host);
    let mut warnings = Vec::new();
    let mut warned_host = false;
    let mut warned_small_n = false;

    let mut points = Vec::with_capacity(loaded.len());
    let mut regression_count = 0usize;

    for (idx, (src, snap)) in loaded.iter().enumerate() {
        let host_str = host_summary_str(&snap.host);
        if !warned_host && host_str != first_host {
            warnings.push(format!(
                "mixed hosts across snapshots (baseline '{}' vs '{}'); cross-host timings may vary",
                first_host, host_str
            ));
            warned_host = true;
        }
        if !warned_small_n && snap.wall_ms.len() < 4 {
            warnings.push(
                "one or more snapshots have <4 samples; regression detection falls back to threshold-only comparison for small samples"
                    .to_string(),
            );
            warned_small_n = true;
        }

        let output_matches_baseline = match (&first.stdout_sha256, &snap.stdout_sha256) {
            (Some(a), Some(b)) => Some(a == b),
            _ => None,
        };
        if idx > 0 && output_matches_baseline == Some(false) {
            warnings.push(format!(
                "snapshot #{} ('{}') stdout SHA-256 differs from baseline '{}'",
                idx + 1,
                snap.label,
                first.label
            ));
        }

        if idx == 0 {
            points.push(TrendPoint {
                index: 1,
                source_path: src.clone(),
                label: snap.label.clone(),
                created_at: snap.created_at.clone(),
                created_at_unix: snap.created_at_unix,
                command: snap.command.clone(),
                git_sha: snap.git_sha.clone(),
                host_summary: host_str,
                sample_count: snap.wall_ms.len(),
                wall_median_ms: snap.wall_summary.median_ms,
                wall_p95_ms: snap.wall_summary.p95_ms,
                wall_iqr_ms: snap.wall_summary.iqr_ms,
                wall_delta_vs_base_pct: 0.0,
                wall_delta_vs_prev_pct: 0.0,
                speedup_vs_base: 1.0,
                speedup_vs_prev: 1.0,
                ci95_low_vs_base: 1.0,
                ci95_high_vs_base: 1.0,
                p_vs_base: 1.0,
                verdict_vs_base: BenchVerdict::Noise,
                ci95_low_vs_prev: 1.0,
                ci95_high_vs_prev: 1.0,
                p_vs_prev: 1.0,
                verdict_vs_prev: BenchVerdict::Noise,
                peak_rss_median_kib: snap.peak_rss_median_kib,
                rss_delta_vs_base_pct: snap.peak_rss_median_kib.map(|_| 0.0),
                rss_delta_vs_prev_pct: snap.peak_rss_median_kib.map(|_| 0.0),
                output_matches_baseline,
                regressed: false,
                regression_reasons: Vec::new(),
            });
            continue;
        }

        let prev = &loaded[idx - 1].1;
        let cmp_base = stats::compare_samples(&first.wall_ms, &snap.wall_ms, min_ratio, alpha);
        let cmp_prev = stats::compare_samples(&prev.wall_ms, &snap.wall_ms, min_ratio, alpha);

        let wall_delta_base =
            safe_delta_pct(first.wall_summary.median_ms, snap.wall_summary.median_ms);
        let wall_delta_prev =
            safe_delta_pct(prev.wall_summary.median_ms, snap.wall_summary.median_ms);
        let sp_base = safe_speedup(first.wall_summary.median_ms, snap.wall_summary.median_ms);
        let sp_prev = safe_speedup(prev.wall_summary.median_ms, snap.wall_summary.median_ms);

        let rss_delta_base = match (first.peak_rss_median_kib, snap.peak_rss_median_kib) {
            (Some(b), Some(c)) if b > 0 => Some(safe_delta_pct(b as f64, c as f64)),
            _ => None,
        };
        let rss_delta_prev = match (prev.peak_rss_median_kib, snap.peak_rss_median_kib) {
            (Some(p), Some(c)) if p > 0 => Some(safe_delta_pct(p as f64, c as f64)),
            _ => None,
        };

        let mut reasons = Vec::new();
        if matches!(metric, MetricTarget::Wall | MetricTarget::Pareto) {
            if is_regression(
                wall_delta_prev,
                threshold_pct,
                &cmp_prev,
                prev.wall_ms.len(),
                snap.wall_ms.len(),
            ) {
                reasons.push(format!(
                    "wall {:+.1}% vs previous '{}' (p={:.4})",
                    wall_delta_prev, prev.label, cmp_prev.mann_whitney_p
                ));
            }
            if idx > 1
                && is_regression(
                    wall_delta_base,
                    threshold_pct,
                    &cmp_base,
                    first.wall_ms.len(),
                    snap.wall_ms.len(),
                )
            {
                reasons.push(format!(
                    "wall {:+.1}% vs baseline '{}' (p={:.4})",
                    wall_delta_base, first.label, cmp_base.mann_whitney_p
                ));
            }
        }

        if matches!(metric, MetricTarget::Rss | MetricTarget::Pareto) {
            if let Some(d_prev) = rss_delta_prev {
                if d_prev > threshold_pct {
                    let rss_reg = if !prev.peak_rss_kib.is_empty() && !snap.peak_rss_kib.is_empty()
                    {
                        let p_f: Vec<f64> = prev.peak_rss_kib.iter().map(|&v| v as f64).collect();
                        let c_f: Vec<f64> = snap.peak_rss_kib.iter().map(|&v| v as f64).collect();
                        let rc = stats::compare_samples(&p_f, &c_f, min_ratio, alpha);
                        is_regression(d_prev, threshold_pct, &rc, p_f.len(), c_f.len())
                    } else {
                        true
                    };
                    if rss_reg {
                        reasons.push(format!(
                            "peak RSS {:+.1}% vs previous '{}'",
                            d_prev, prev.label
                        ));
                    }
                }
            }
            if idx > 1 {
                if let Some(d_base) = rss_delta_base {
                    if d_base > threshold_pct {
                        let rss_reg =
                            if !first.peak_rss_kib.is_empty() && !snap.peak_rss_kib.is_empty() {
                                let b_f: Vec<f64> =
                                    first.peak_rss_kib.iter().map(|&v| v as f64).collect();
                                let c_f: Vec<f64> =
                                    snap.peak_rss_kib.iter().map(|&v| v as f64).collect();
                                let rc = stats::compare_samples(&b_f, &c_f, min_ratio, alpha);
                                is_regression(d_base, threshold_pct, &rc, b_f.len(), c_f.len())
                            } else {
                                true
                            };
                        if rss_reg {
                            reasons.push(format!(
                                "peak RSS {:+.1}% vs baseline '{}'",
                                d_base, first.label
                            ));
                        }
                    }
                }
            }
        }

        let regressed = !reasons.is_empty();
        if regressed {
            regression_count += 1;
        }

        points.push(TrendPoint {
            index: idx + 1,
            source_path: src.clone(),
            label: snap.label.clone(),
            created_at: snap.created_at.clone(),
            created_at_unix: snap.created_at_unix,
            command: snap.command.clone(),
            git_sha: snap.git_sha.clone(),
            host_summary: host_str,
            sample_count: snap.wall_ms.len(),
            wall_median_ms: snap.wall_summary.median_ms,
            wall_p95_ms: snap.wall_summary.p95_ms,
            wall_iqr_ms: snap.wall_summary.iqr_ms,
            wall_delta_vs_base_pct: wall_delta_base,
            wall_delta_vs_prev_pct: wall_delta_prev,
            speedup_vs_base: sp_base,
            speedup_vs_prev: sp_prev,
            ci95_low_vs_base: cmp_base.ci95_low,
            ci95_high_vs_base: cmp_base.ci95_high,
            p_vs_base: cmp_base.mann_whitney_p,
            verdict_vs_base: cmp_base.verdict,
            ci95_low_vs_prev: cmp_prev.ci95_low,
            ci95_high_vs_prev: cmp_prev.ci95_high,
            p_vs_prev: cmp_prev.mann_whitney_p,
            verdict_vs_prev: cmp_prev.verdict,
            peak_rss_median_kib: snap.peak_rss_median_kib,
            rss_delta_vs_base_pct: rss_delta_base,
            rss_delta_vs_prev_pct: rss_delta_prev,
            output_matches_baseline,
            regressed,
            regression_reasons: reasons,
        });
    }

    let last = &points[points.len() - 1];
    Ok(TrendReport {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        sort,
        metric,
        threshold_pct,
        alpha,
        snapshot_count: points.len(),
        baseline_label: points[0].label.clone(),
        latest_label: last.label.clone(),
        latest_vs_baseline_wall_pct: last.wall_delta_vs_base_pct,
        latest_vs_baseline_rss_pct: last.rss_delta_vs_base_pct,
        regression_count,
        regressed: regression_count > 0,
        points,
        warnings,
    })
}

/// Entrypoint for `oa trend`: loads snapshots from paths/directories and runs trend analysis.
pub fn run_trend(params: TrendParams) -> Result<TrendReport, String> {
    let loaded = load_snapshots_from_inputs(&params.inputs)?;
    analyze_trend_snapshots(
        loaded,
        params.sort,
        params.metric,
        params.threshold_pct,
        params.alpha,
    )
}

fn point_status_tag(p: &TrendPoint) -> &'static str {
    if p.index == 1 {
        "BASELINE"
    } else if p.regressed {
        "REGRESSION"
    } else if p.verdict_vs_base == BenchVerdict::Faster || p.verdict_vs_prev == BenchVerdict::Faster
    {
        "FASTER"
    } else {
        "STABLE"
    }
}

/// Renders a longitudinal trend report as human-readable terminal text.
pub fn render_trend_text(rep: &TrendReport) -> String {
    let mut out = String::with_capacity(512 + rep.points.len() * 120);
    let _ = writeln!(
        out,
        "oa trend: {} snapshots (metric {:?}, threshold >+{:.1}%, alpha={:.3}, sort {:?})",
        rep.snapshot_count, rep.metric, rep.threshold_pct, rep.alpha, rep.sort
    );
    let rss_summary = rep
        .latest_vs_baseline_rss_pct
        .map(|d| format!(" | Peak RSS {:+.1}%", d))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "Span    : {} -> {} (wall {:+.1}% vs baseline{rss_summary})",
        rep.baseline_label, rep.latest_label, rep.latest_vs_baseline_wall_pct
    );
    let _ = writeln!(
        out,
        "Status  : {}",
        if rep.regressed {
            format!("{} regression(s) detected", rep.regression_count)
        } else {
            "no regressions detected".to_string()
        }
    );
    out.push('\n');
    let _ = writeln!(
        out,
        "  {:>2}  {:<22}  {:>10}  {:>9}  {:>9}  {:>8}  {:>11}  Status",
        "#", "Label", "Median ms", "vs Base", "vs Prev", "p(prev)", "Peak RSS"
    );
    for p in &rep.points {
        let label_short: String = if p.label.chars().count() > 22 {
            let mut s: String = p.label.chars().take(19).collect();
            s.push_str("...");
            s
        } else {
            p.label.clone()
        };
        let vs_base = if p.index == 1 {
            "baseline".to_string()
        } else {
            format!("{:+.1}%", p.wall_delta_vs_base_pct)
        };
        let vs_prev = if p.index == 1 {
            "-".to_string()
        } else {
            format!("{:+.1}%", p.wall_delta_vs_prev_pct)
        };
        let p_prev = if p.index == 1 {
            "-".to_string()
        } else {
            format!("{:.4}", p.p_vs_prev)
        };
        let rss = p
            .peak_rss_median_kib
            .map(|kb| format!("{kb} KiB"))
            .unwrap_or_else(|| "-".to_string());
        let status = point_status_tag(p);
        let _ = writeln!(
            out,
            "  {:>2}  {:<22}  {:>10.2}  {:>9}  {:>9}  {:>8}  {:>11}  {}",
            p.index, label_short, p.wall_median_ms, vs_base, vs_prev, p_prev, rss, status
        );
        for reason in &p.regression_reasons {
            let _ = writeln!(out, "      ! {reason}");
        }
    }
    for w in &rep.warnings {
        let _ = writeln!(out, "\nWarning : {w}");
    }
    out
}

/// Renders a longitudinal trend report as GitHub-flavored Markdown.
pub fn render_trend_markdown(rep: &TrendReport) -> String {
    let mut md = String::with_capacity(1024 + rep.points.len() * 160);
    md.push_str("# oa Performance Trend Report\n\n");
    let _ = writeln!(
        md,
        "- Snapshots: {} (`{}` -> `{}`)",
        rep.snapshot_count,
        escape_md_table_cell(&rep.baseline_label),
        escape_md_table_cell(&rep.latest_label)
    );
    let _ = writeln!(
        md,
        "- Gate: metric `{:?}`, threshold `>+{:.1}%`, alpha `{:.3}`, sort `{:?}`",
        rep.metric, rep.threshold_pct, rep.alpha, rep.sort
    );
    let _ = writeln!(
        md,
        "- Latest vs baseline: wall `{:+.1}%`{}",
        rep.latest_vs_baseline_wall_pct,
        rep.latest_vs_baseline_rss_pct
            .map(|d| format!(", peak RSS `{d:+.1}%`"))
            .unwrap_or_default()
    );
    let _ = writeln!(
        md,
        "- Regressions: **{}**\n",
        if rep.regressed {
            format!("{} detected", rep.regression_count)
        } else {
            "0 detected".to_string()
        }
    );

    md.push_str("| # | Label | Created (UTC) | Median (ms) | vs Base | vs Prev | p (base) | p (prev) | Peak RSS | Status |\n");
    md.push_str("| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for p in &rep.points {
        let vs_base = if p.index == 1 {
            "baseline".to_string()
        } else {
            format!(
                "{:+.1}% ({:.2}x)",
                p.wall_delta_vs_base_pct, p.speedup_vs_base
            )
        };
        let vs_prev = if p.index == 1 {
            "-".to_string()
        } else {
            format!(
                "{:+.1}% ({:.2}x)",
                p.wall_delta_vs_prev_pct, p.speedup_vs_prev
            )
        };
        let p_base = if p.index == 1 {
            "-".to_string()
        } else {
            format!("{:.4}", p.p_vs_base)
        };
        let p_prev = if p.index == 1 {
            "-".to_string()
        } else {
            format!("{:.4}", p.p_vs_prev)
        };
        let rss = match (p.peak_rss_median_kib, p.rss_delta_vs_base_pct) {
            (Some(kb), Some(d)) if p.index > 1 => format!("{kb} KiB ({d:+.1}%)"),
            (Some(kb), _) => format!("{kb} KiB"),
            _ => "-".to_string(),
        };
        let status = point_status_tag(p);
        let _ = writeln!(
            md,
            "| {} | {} | {} | {:.2} | {} | {} | {} | {} | {} | {} |",
            p.index,
            format_md_code_span(&p.label, true),
            escape_md_table_cell(&p.created_at),
            p.wall_median_ms,
            vs_base,
            vs_prev,
            p_base,
            p_prev,
            rss,
            status
        );
    }

    if rep.regressed {
        md.push_str("\n## Regressions\n\n");
        for p in rep.points.iter().filter(|p| p.regressed) {
            let _ = writeln!(
                md,
                "- #{} {}: {}",
                p.index,
                format_md_code_span(&p.label, false),
                escape_md_table_cell(&p.regression_reasons.join("; "))
            );
        }
    }

    if !rep.warnings.is_empty() {
        md.push_str("\n## Warnings\n\n");
        for w in &rep.warnings {
            let _ = writeln!(md, "- {}", escape_md_table_cell(w));
        }
    }

    md
}

#[inline]
fn sanitize_trend_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

/// Renders a longitudinal trend report as RFC 4180 CSV.
pub fn render_trend_csv(rep: &TrendReport) -> String {
    let mut out = String::with_capacity(256 + rep.points.len() * 180);
    out.push_str(
        "index,label,created_at,git_sha,wall_median_ms,wall_iqr_ms,wall_delta_vs_base_pct,wall_delta_vs_prev_pct,speedup_vs_base,speedup_vs_prev,p_vs_base,p_vs_prev,verdict_vs_base,verdict_vs_prev,peak_rss_kib,rss_delta_vs_base_pct,rss_delta_vs_prev_pct,regressed,source_path\n",
    );
    for p in &rep.points {
        let sha = p.git_sha.as_deref().unwrap_or("");
        let rss_kb = p
            .peak_rss_median_kib
            .map(|v| v.to_string())
            .unwrap_or_default();
        let rss_base = p
            .rss_delta_vs_base_pct
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default();
        let rss_prev = p
            .rss_delta_vs_prev_pct
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{},{},{},{},{:.4},{:.4},{:.2},{:.2},{:.4},{:.4},{:.6},{:.6},{:?},{:?},{},{},{},{},{}",
            p.index,
            escape_csv_field(&p.label),
            escape_csv_field(&p.created_at),
            escape_csv_field(sha),
            sanitize_trend_f64(p.wall_median_ms, 0.0),
            sanitize_trend_f64(p.wall_iqr_ms, 0.0),
            sanitize_trend_f64(p.wall_delta_vs_base_pct, 0.0),
            sanitize_trend_f64(p.wall_delta_vs_prev_pct, 0.0),
            sanitize_trend_f64(p.speedup_vs_base, 1.0),
            sanitize_trend_f64(p.speedup_vs_prev, 1.0),
            sanitize_trend_f64(p.p_vs_base, 1.0),
            sanitize_trend_f64(p.p_vs_prev, 1.0),
            p.verdict_vs_base,
            p.verdict_vs_prev,
            rss_kb,
            rss_base,
            rss_prev,
            p.regressed,
            escape_csv_field(&p.source_path),
        );
    }
    out
}

fn trend_sarif_rules_json() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "OA001",
            "name": "WallTimeRegression",
            "shortDescription": {
                "text": "Statistically significant wall-time performance regression"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "regression", "trend"] }
        },
        {
            "id": "OA002",
            "name": "PeakRssRegression",
            "shortDescription": {
                "text": "Peak RSS memory regression exceeded threshold"
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "memory", "regression", "trend"] }
        },
        {
            "id": "OA003",
            "name": "EquivalenceMismatch",
            "shortDescription": {
                "text": "Snapshot stdout SHA-256 diverged from baseline snapshot"
            },
            "defaultConfiguration": { "level": "warning" },
            "properties": { "tags": ["correctness", "equivalence", "trend"] }
        }
    ])
}

/// Renders a longitudinal trend report as SARIF 2.1.0 JSON (`oa trend --format sarif` / `--sarif <FILE>`).
pub fn render_trend_sarif(rep: &TrendReport) -> String {
    let mut results = Vec::new();
    let threshold_pct = sanitize_trend_f64(rep.threshold_pct, 0.0);
    let alpha = sanitize_trend_f64(rep.alpha, 0.05);

    for p in &rep.points {
        if p.index <= 1 {
            continue;
        }
        let uri = if p.source_path.trim().is_empty() {
            "."
        } else {
            p.source_path.as_str()
        };

        if p.regressed {
            let wall_reasons: Vec<&str> = p
                .regression_reasons
                .iter()
                .map(String::as_str)
                .filter(|r| r.to_ascii_lowercase().starts_with("wall"))
                .collect();
            let rss_reasons: Vec<&str> = p
                .regression_reasons
                .iter()
                .map(String::as_str)
                .filter(|r| r.to_ascii_lowercase().contains("rss"))
                .collect();

            let emit_wall = !wall_reasons.is_empty()
                || (rss_reasons.is_empty() && rep.metric != MetricTarget::Rss);
            let emit_rss = !rss_reasons.is_empty()
                || (wall_reasons.is_empty() && rep.metric == MetricTarget::Rss);

            if emit_wall {
                let detail = if wall_reasons.is_empty() {
                    format!(
                        "wall {:+.1}% vs previous, {:+.1}% vs baseline '{}'",
                        sanitize_trend_f64(p.wall_delta_vs_prev_pct, 0.0),
                        sanitize_trend_f64(p.wall_delta_vs_base_pct, 0.0),
                        rep.baseline_label
                    )
                } else {
                    wall_reasons.join("; ")
                };
                results.push(serde_json::json!({
                    "ruleId": "OA001",
                    "level": "error",
                    "message": {
                        "text": format!(
                            "Trend snapshot #{} ('{}') wall-time regression: {}",
                            p.index, p.label, detail
                        )
                    },
                    "locations": [
                        {
                            "physicalLocation": {
                                "artifactLocation": { "uri": uri }
                            }
                        }
                    ],
                    "properties": {
                        "index": p.index,
                        "label": p.label,
                        "baseline_label": rep.baseline_label,
                        "git_sha": p.git_sha,
                        "wall_median_ms": sanitize_trend_f64(p.wall_median_ms, 0.0),
                        "wall_delta_vs_prev_pct": sanitize_trend_f64(p.wall_delta_vs_prev_pct, 0.0),
                        "wall_delta_vs_base_pct": sanitize_trend_f64(p.wall_delta_vs_base_pct, 0.0),
                        "speedup_vs_prev": sanitize_trend_f64(p.speedup_vs_prev, 1.0),
                        "speedup_vs_base": sanitize_trend_f64(p.speedup_vs_base, 1.0),
                        "p_vs_prev": sanitize_trend_f64(p.p_vs_prev, 1.0),
                        "p_vs_base": sanitize_trend_f64(p.p_vs_base, 1.0),
                        "threshold_pct": threshold_pct,
                        "alpha": alpha
                    }
                }));
            }

            if emit_rss {
                let detail = if rss_reasons.is_empty() {
                    format!(
                        "peak RSS {:+.1}% vs previous, {:+.1}% vs baseline '{}'",
                        sanitize_trend_f64(p.rss_delta_vs_prev_pct.unwrap_or(0.0), 0.0),
                        sanitize_trend_f64(p.rss_delta_vs_base_pct.unwrap_or(0.0), 0.0),
                        rep.baseline_label
                    )
                } else {
                    rss_reasons.join("; ")
                };
                results.push(serde_json::json!({
                    "ruleId": "OA002",
                    "level": "error",
                    "message": {
                        "text": format!(
                            "Trend snapshot #{} ('{}') peak RSS regression: {}",
                            p.index, p.label, detail
                        )
                    },
                    "locations": [
                        {
                            "physicalLocation": {
                                "artifactLocation": { "uri": uri }
                            }
                        }
                    ],
                    "properties": {
                        "index": p.index,
                        "label": p.label,
                        "baseline_label": rep.baseline_label,
                        "git_sha": p.git_sha,
                        "peak_rss_median_kib": p.peak_rss_median_kib,
                        "rss_delta_vs_prev_pct": p.rss_delta_vs_prev_pct.map(|v| sanitize_trend_f64(v, 0.0)),
                        "rss_delta_vs_base_pct": p.rss_delta_vs_base_pct.map(|v| sanitize_trend_f64(v, 0.0)),
                        "threshold_pct": threshold_pct,
                        "alpha": alpha
                    }
                }));
            }
        }

        if p.output_matches_baseline == Some(false) {
            results.push(serde_json::json!({
                "ruleId": "OA003",
                "level": "warning",
                "message": {
                    "text": format!(
                        "Trend snapshot #{} ('{}') stdout SHA-256 differs from baseline '{}'",
                        p.index, p.label, rep.baseline_label
                    )
                },
                "locations": [
                    {
                        "physicalLocation": {
                            "artifactLocation": { "uri": uri }
                        }
                    }
                ],
                "properties": {
                    "index": p.index,
                    "label": p.label,
                    "baseline_label": rep.baseline_label,
                    "git_sha": p.git_sha
                }
            }));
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
                        "rules": trend_sarif_rules_json()
                    }
                },
                "results": results
            }
        ]
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string()) + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_host() -> HostInfo {
        HostInfo {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu_model: "Test CPU".to_string(),
            logical_cpus: 8,
        }
    }

    fn make_snap(
        label: &str,
        created_at_unix: u64,
        wall_ms: Vec<f64>,
        rss: Vec<u64>,
        sha: Option<&str>,
    ) -> BenchmarkSnapshot {
        let mut s = BenchmarkSnapshot::from_samples(
            label.to_string(),
            "python3 bench.py".to_string(),
            Some(format!("deadbeef{created_at_unix:04x}")),
            test_host(),
            wall_ms,
            rss,
            sha.map(ToString::to_string),
        )
        .expect("valid snapshot");
        s.created_at_unix = created_at_unix;
        s.created_at = format_unix_iso8601(created_at_unix);
        s
    }

    #[test]
    fn format_unix_iso8601_matches_known_utc_dates() {
        assert_eq!(format_unix_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_iso8601(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(format_unix_iso8601(1_735_689_599), "2024-12-31T23:59:59Z");
    }

    #[test]
    fn snapshot_roundtrip_and_strict_validation() {
        let snap = make_snap(
            "v1.0",
            1_700_000_000,
            vec![100.0, 101.0, 99.0, 100.5, 99.5],
            vec![12_000, 12_010, 11_990, 12_000, 12_000],
            Some("abc123"),
        );
        let json = serde_json::to_string_pretty(&snap).expect("serialize");
        let parsed = parse_snapshot_str(&json, None).expect("parse roundtrip");
        assert_eq!(parsed.schema_version, SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(parsed.label, "v1.0");
        assert_eq!(parsed.wall_ms.len(), 5);
        assert_eq!(parsed.peak_rss_median_kib, Some(12_000));
        assert_eq!(parsed.stdout_sha256.as_deref(), Some("abc123"));

        // Backward compatibility: legacy v1 snapshot JSON without `env_warnings` deserializes cleanly.
        let mut legacy_val: serde_json::Value = serde_json::from_str(&json).expect("json value");
        legacy_val.as_object_mut().unwrap().remove("env_warnings");
        let legacy_parsed = parse_snapshot_str(&legacy_val.to_string(), None)
            .expect("legacy v1 snapshot without env_warnings must load");
        assert!(legacy_parsed.env_warnings.is_empty());

        // Reject unsupported schema versions, empty wall_ms, and negative values.
        let bad_ver = json.replace("\"schema_version\": 1", "\"schema_version\": 99");
        assert!(parse_snapshot_str(&bad_ver, None).is_err());

        let zero_ver = json.replace("\"schema_version\": 1", "\"schema_version\": 0");
        assert!(parse_snapshot_str(&zero_ver, None).is_err());

        let empty_wall = serde_json::json!({
            "schema_version": 1,
            "created_at": "2024-01-01T00:00:00Z",
            "created_at_unix": 1704067200,
            "label": "empty",
            "command": "echo hi",
            "host": test_host(),
            "wall_ms": [],
            "wall_summary": stats::summarize(&[])
        })
        .to_string();
        assert!(parse_snapshot_str(&empty_wall, None).is_err());

        let neg_wall = serde_json::json!({
            "schema_version": 1,
            "created_at": "2024-01-01T00:00:00Z",
            "created_at_unix": 1704067200,
            "label": "neg",
            "command": "echo hi",
            "host": test_host(),
            "wall_ms": [10.0, -1.0, 12.0],
            "wall_summary": stats::summarize(&[10.0, 12.0])
        })
        .to_string();
        assert!(parse_snapshot_str(&neg_wall, None).is_err());
    }

    #[test]
    fn trend_detects_step_and_cumulative_regressions_and_sorts_cleanly() {
        let s1 = make_snap(
            "v1-base",
            1000,
            vec![100.0, 100.2, 99.8, 100.1, 99.9, 100.0],
            vec![10_000; 6],
            Some("sha_ok"),
        );
        let s2 = make_snap(
            "v2-drift",
            2000,
            vec![104.0, 104.2, 103.8, 104.1, 103.9, 104.0],
            vec![10_100; 6],
            Some("sha_ok"),
        );
        let s3 = make_snap(
            "v3-cum-reg",
            3000,
            vec![108.5, 108.7, 108.3, 108.6, 108.4, 108.5],
            vec![12_500; 6],
            Some("sha_ok"),
        );

        // Pass out of chronological order; TrendSort::Time must reorder cleanly.
        let rep = analyze_trend_snapshots(
            vec![
                ("c.json".to_string(), s3.clone()),
                ("a.json".to_string(), s1.clone()),
                ("b.json".to_string(), s2.clone()),
            ],
            TrendSort::Time,
            MetricTarget::Wall,
            5.0,
            0.05,
        )
        .expect("trend analysis");

        assert_eq!(rep.snapshot_count, 3);
        assert_eq!(rep.points[0].label, "v1-base");
        assert_eq!(rep.points[1].label, "v2-drift");
        assert_eq!(rep.points[2].label, "v3-cum-reg");
        assert!(!rep.points[0].regressed);
        assert!(!rep.points[1].regressed, "+4% stays under 5% threshold");
        assert!(
            rep.points[2].regressed,
            "+8.5% cumulative drift vs baseline must trigger regression"
        );
        assert!(rep.regressed);
        assert_eq!(rep.regression_count, 1);

        // TrendSort::None preserves CLI order.
        let rep_none = analyze_trend_snapshots(
            vec![
                ("c.json".to_string(), s3),
                ("a.json".to_string(), s1),
                ("b.json".to_string(), s2),
            ],
            TrendSort::None,
            MetricTarget::Wall,
            5.0,
            0.05,
        )
        .expect("trend none sort");
        assert_eq!(rep_none.points[0].label, "v3-cum-reg");
        assert!(
            !rep_none.regressed,
            "monotonic speedup from 108.5 -> 100 -> 104 has no >5% regression vs 108.5"
        );

        let txt = render_trend_text(&rep);
        assert!(txt.contains("v3-cum-reg") && txt.contains("REGRESSION"));
        let md = render_trend_markdown(&rep);
        assert!(md.contains("# oa Performance Trend Report") && md.contains("## Regressions"));
        let csv = render_trend_csv(&rep);
        assert!(csv.starts_with("index,label,created_at,"));
        assert_eq!(csv.lines().count(), 4);
    }

    #[test]
    fn trend_detects_rss_regression_under_pareto_and_rejects_fewer_than_two_snapshots() {
        let s1 = make_snap(
            "r1",
            1000,
            vec![50.0, 50.1, 49.9, 50.2, 49.8, 50.0],
            vec![10_000, 10_010, 9_990, 10_005, 9_995, 10_000],
            Some("same_sha"),
        );
        let s2 = make_snap(
            "r2",
            2000,
            vec![49.0, 49.1, 48.9, 49.2, 48.8, 49.0],
            vec![13_000, 13_020, 12_980, 13_010, 12_990, 13_000],
            Some("diff_sha"),
        );

        let rep = analyze_trend_snapshots(
            vec![
                ("1.json".to_string(), s1.clone()),
                ("2.json".to_string(), s2),
            ],
            TrendSort::Time,
            MetricTarget::Pareto,
            5.0,
            0.05,
        )
        .expect("pareto trend");
        assert!(rep.regressed, "+30% peak RSS must fail under Pareto metric");
        assert_eq!(rep.points[1].output_matches_baseline, Some(false));
        assert!(rep.warnings.iter().any(|w| w.contains("SHA-256 differs")));

        assert!(analyze_trend_snapshots(
            vec![("only.json".to_string(), s1)],
            TrendSort::Time,
            MetricTarget::Wall,
            5.0,
            0.05,
        )
        .is_err());
    }

    #[test]
    fn trend_csv_escapes_rfc4180_and_sarif_emits_oa001_oa002_oa003() {
        let s1 = make_snap(
            "v1, \"base\"",
            1000,
            vec![50.0, 50.1, 49.9, 50.2, 49.8, 50.0],
            vec![10_000, 10_010, 9_990, 10_005, 9_995, 10_000],
            Some("sha_base"),
        );
        let s2 = make_snap(
            "v2, \"regressed\"",
            2000,
            vec![75.0, 75.2, 74.8, 75.1, 74.9, 75.0],
            vec![13_500, 13_520, 13_480, 13_510, 13_490, 13_500],
            Some("sha_diff"),
        );
        let rep = analyze_trend_snapshots(
            vec![
                ("snaps/a,1.json".to_string(), s1.clone()),
                ("snaps/b,\"2\".json".to_string(), s2),
            ],
            TrendSort::Time,
            MetricTarget::Pareto,
            5.0,
            0.05,
        )
        .expect("pareto regressed trend");

        let csv = render_trend_csv(&rep);
        assert!(csv.contains("\"v1, \"\"base\"\"\""));
        assert!(csv.contains("\"v2, \"\"regressed\"\"\""));
        assert!(csv.contains("\"snaps/a,1.json\""));
        assert!(csv.contains("\"snaps/b,\"\"2\"\".json\""));

        let sarif_raw = render_trend_sarif(&rep);
        let sarif: serde_json::Value = serde_json::from_str(&sarif_raw).expect("valid trend SARIF");
        assert_eq!(sarif["version"], "2.1.0");
        let rules: Vec<&str> = sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ruleId"].as_str())
            .collect();
        assert!(rules.contains(&"OA001"), "expected OA001 in {rules:?}");
        assert!(rules.contains(&"OA002"), "expected OA002 in {rules:?}");
        assert!(rules.contains(&"OA003"), "expected OA003 in {rules:?}");

        // Clean non-regressed series emits empty SARIF results array.
        let s_clean = make_snap(
            "v2-clean",
            2000,
            vec![49.8, 50.0, 50.1, 49.9, 50.0, 49.9],
            vec![10_000, 10_000, 10_005, 9_995, 10_000, 10_000],
            Some("sha_base"),
        );
        let clean_rep = analyze_trend_snapshots(
            vec![
                ("clean1.json".to_string(), s1),
                ("clean2.json".to_string(), s_clean),
            ],
            TrendSort::Time,
            MetricTarget::Pareto,
            5.0,
            0.05,
        )
        .expect("clean pareto trend");
        let clean_sarif: serde_json::Value =
            serde_json::from_str(&render_trend_sarif(&clean_rep)).expect("valid clean SARIF");
        assert_eq!(
            clean_sarif["runs"][0]["results"].as_array().unwrap().len(),
            0
        );
    }

    #[test]
    fn offline_snapshot_diff_detects_speedup_regression_guardrails_and_mismatch() {
        let base = make_snap(
            "main",
            1000,
            vec![100.0, 100.2, 99.8, 100.1, 99.9, 100.0, 100.3, 99.7],
            vec![10_000, 10_010, 9_990, 10_005, 9_995, 10_000, 10_000, 10_000],
            Some("sha_match"),
        );
        let faster = make_snap(
            "opt",
            2000,
            vec![50.0, 50.1, 49.9, 50.2, 49.8, 50.0, 50.1, 49.9],
            vec![9_500, 9_510, 9_490, 9_505, 9_495, 9_500, 9_500, 9_500],
            Some("sha_match"),
        );
        let slower = make_snap(
            "reg",
            3000,
            vec![125.0, 125.2, 124.8, 125.1, 124.9, 125.0, 125.3, 124.7],
            vec![
                12_500, 12_510, 12_490, 12_505, 12_495, 12_500, 12_500, 12_500,
            ],
            Some("sha_diff"),
        );

        let win = compare_snapshots(
            &base,
            &faster,
            MetricTarget::Pareto,
            Some(1.05),
            Some(1.05),
            1.03,
            0.01,
            true,
        )
        .expect("pareto win");
        assert_eq!(win.verdict, BenchVerdict::Faster);
        assert!(win.outputs_identical);
        assert!(win.stats.paired_ratio_median > 1.9);

        let reg = compare_snapshots(
            &base,
            &slower,
            MetricTarget::Wall,
            None,
            Some(1.05),
            1.03,
            0.01,
            false,
        )
        .expect("wall regression");
        assert_eq!(reg.verdict, BenchVerdict::Slower);
        assert!(!reg.outputs_identical);

        let err = compare_snapshots(
            &base,
            &slower,
            MetricTarget::Wall,
            None,
            None,
            1.03,
            0.01,
            true,
        )
        .expect_err("must reject sha mismatch under check_output");
        assert!(err.contains("SHA-256 mismatch"));

        let tiny_base = make_snap("tb", 1000, vec![100.0, 100.0, 100.0], vec![], None);
        let tiny_cand = make_snap("tc", 2000, vec![112.0, 112.0, 112.0], vec![], None);
        let guarded = compare_snapshots(
            &tiny_base,
            &tiny_cand,
            MetricTarget::Wall,
            None,
            Some(1.05),
            1.03,
            0.01,
            false,
        )
        .expect("guarded wall diff");
        assert_eq!(guarded.verdict, BenchVerdict::Slower);
        assert!(guarded
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("Wall guardrail rejected"));

        for ok_fmt in [
            "text", "json", "md", "markdown", "html", "junit", "sarif", "csv", "svg",
        ] {
            assert!(SnapshotDiffFormat::parse_str(ok_fmt).is_ok());
        }
        assert!(SnapshotDiffFormat::parse_str("pdf").is_err());
    }

    #[test]
    fn snapshot_info_renders_text_markdown_csv_and_sorts_cleanly() {
        let s1 = make_snap(
            "v1, \"alpha\"",
            2000,
            vec![20.0, 20.4, 19.6, 20.1, 19.9],
            vec![8192, 8200, 8184, 8192, 8192],
            Some(&"a".repeat(64)),
        );
        let s2 = make_snap(
            "v0-early",
            1000,
            vec![30.0, 30.2, 29.8, 30.1, 29.9],
            vec![],
            None,
        );
        let s3 = make_snap(
            "v2-lean",
            3000,
            vec![10.0, 10.2, 9.8, 10.1, 9.9],
            vec![4096, 4100, 4092, 4096, 4096],
            None,
        );
        let loaded = vec![
            ("b.json".to_string(), s1.clone()),
            ("a.json".to_string(), s2.clone()),
            ("c.json".to_string(), s3.clone()),
        ];

        let by_ts =
            build_snapshot_info_report(loaded.clone(), SnapshotInfoSort::Timestamp).unwrap();
        let ts_labels: Vec<&str> = by_ts.snapshots.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(ts_labels, vec!["v0-early", "v1, \"alpha\"", "v2-lean"]);
        assert_eq!(by_ts.snapshots[1].runs, 5);
        assert_eq!(by_ts.snapshots[1].peak_rss_kib, Some(8192));

        let by_median =
            build_snapshot_info_report(loaded.clone(), SnapshotInfoSort::Median).unwrap();
        let med_labels: Vec<&str> = by_median
            .snapshots
            .iter()
            .map(|s| s.label.as_str())
            .collect();
        assert_eq!(med_labels, vec!["v2-lean", "v1, \"alpha\"", "v0-early"]);

        let by_rss = build_snapshot_info_report(loaded.clone(), SnapshotInfoSort::Rss).unwrap();
        let rss_labels: Vec<&str> = by_rss.snapshots.iter().map(|s| s.label.as_str()).collect();
        // Smallest RSS first, missing RSS deterministically last.
        assert_eq!(rss_labels, vec!["v2-lean", "v1, \"alpha\"", "v0-early"]);

        let by_name = build_snapshot_info_report(loaded, SnapshotInfoSort::Name).unwrap();
        let name_labels: Vec<&str> = by_name.snapshots.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(name_labels, vec!["v0-early", "v1, \"alpha\"", "v2-lean"]);

        let txt = render_snapshot_info_text(&by_ts);
        assert!(txt.contains("oa snapshot-info (3 snapshots)"));
        assert!(txt.contains("PeakRSS : 8192 KiB median (n=5)"));
        assert!(txt.contains("SHA-256 : aaaaaaaaaaaaaaaa.."));

        let md = render_snapshot_info_markdown(&by_ts);
        assert!(md.starts_with("### oa Snapshot Info (3 snapshots)"));
        assert!(md.contains("| Label | Path | Command | Runs |"));

        let csv = render_snapshot_info_csv(&by_ts);
        assert!(csv.starts_with("label,path,command,runs,sample_count,min_ms,median_ms,"));
        assert!(csv.contains("\"v1, \"\"alpha\"\"\",b.json,"));
        assert!(csv.contains(&"a".repeat(64)));

        assert!(build_snapshot_info_report(Vec::new(), SnapshotInfoSort::None).is_err());
        for ok_fmt in ["text", "json", "md", "markdown", "csv"] {
            assert!(SnapshotInfoFormat::parse_str(ok_fmt).is_ok());
        }
        assert!(SnapshotInfoFormat::parse_str("xml").is_err());
        for ok_sort in ["none", "name", "median", "rss", "timestamp", "time"] {
            assert!(SnapshotInfoSort::parse_str(ok_sort).is_ok());
        }
        assert!(SnapshotInfoSort::parse_str("bogus").is_err());
    }
}
