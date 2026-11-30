use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COMPARE_WT_SEQ: AtomicU64 = AtomicU64::new(0);

use serde::{Deserialize, Serialize};

use crate::git;
use crate::guard::{
    self, EquivalencePolicy, EquivalenceResult, FileLocks, OutputSnapshot, TamperViolation,
};
use crate::heaptrack::{self, HeapDiff};
use crate::profiler::{self, ProfileDiff, ProfileReport};
use crate::runner::{self, HostInfo};
use crate::stats::{self, BenchVerdict, ComparisonStats, SampleSummary};

pub const OA_DIR: &str = ".oa";
pub const REF_PRE_SESSION: &str = "refs/oa/pre-session";
pub const REF_BASELINE: &str = "refs/oa/baseline";
pub const REF_BEST: &str = "refs/oa/best";

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn oa_path(root: &Path, name: &str) -> PathBuf {
    root.join(OA_DIR).join(name)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }
    let data = serde_json::to_string_pretty(value)
        .map_err(|e| format!("failed to serialize '{}': {e}", path.display()))?;
    fs::write(path, data).map_err(|e| format!("failed to write '{}': {e}", path.display()))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("failed to parse '{}': {e}", path.display()))
}

fn resolve_root(path: Option<&str>) -> Result<PathBuf, String> {
    let target = path
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    git::repo_root(&target)
}

fn short_sha(sha: &str) -> &str {
    guard::hash_prefix(sha, 10)
}

fn snippet_output(bytes: &[u8], max_chars: usize) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

/// Optimization objective compared in interleaved A/B evaluation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricTarget {
    #[default]
    Wall,
    Rss,
    Pareto,
}

impl MetricTarget {
    pub fn parse_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "wall" | "time" | "latency" => Ok(Self::Wall),
            "rss" | "ram" | "memory" | "mem" => Ok(Self::Rss),
            "pareto" | "both" | "joint" | "wall+rss" => Ok(Self::Pareto),
            other => Err(format!(
                "invalid metric '{other}': expected 'wall', 'rss', or 'pareto'"
            )),
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Self::Wall | Self::Pareto => "ms",
            Self::Rss => "KiB",
        }
    }
}

/// Parameters for initializing an optimization session (`oa init` / `oa_init`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitParams {
    pub path: Option<String>,
    pub bench_cmd: String,
    pub test_cmd: Option<String>,
    pub build_cmd: Option<String>,
    pub profile_cmd: Option<String>,
    #[serde(default)]
    pub metric: MetricTarget,
    #[serde(default)]
    pub max_rss_regression: Option<f64>,
    #[serde(default)]
    pub max_wall_regression: Option<f64>,
    #[serde(default)]
    pub output_files: Vec<String>,
    #[serde(default)]
    pub lock_files: Vec<String>,
    #[serde(default = "default_true")]
    pub auto_lock_tests: bool,
    #[serde(default)]
    pub equivalence: EquivalencePolicy,
    #[serde(default = "default_min_speedup")]
    pub min_speedup: f64,
    #[serde(default = "default_alpha")]
    pub alpha: f64,
    #[serde(default = "default_warmup")]
    pub warmup: usize,
    #[serde(default = "default_pairs")]
    pub pairs: usize,
    pub pin_core: Option<usize>,
    #[serde(default)]
    pub allow_dirty: bool,
}

fn default_true() -> bool {
    true
}
fn default_min_speedup() -> f64 {
    1.03
}
fn default_alpha() -> f64 {
    0.01
}
fn default_warmup() -> usize {
    2
}
fn default_pairs() -> usize {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub version: String,
    pub created_at_unix: u64,
    pub host: HostInfo,
    pub bench_cmd: String,
    pub test_cmd: Option<String>,
    pub build_cmd: Option<String>,
    pub profile_cmd: String,
    #[serde(default)]
    pub metric: MetricTarget,
    #[serde(default)]
    pub max_rss_regression: Option<f64>,
    #[serde(default)]
    pub max_wall_regression: Option<f64>,
    pub output_files: Vec<String>,
    pub equivalence: EquivalencePolicy,
    pub min_speedup: f64,
    pub alpha: f64,
    pub warmup: usize,
    pub pairs: usize,
    pub pin_core: Option<usize>,
    pub initial_head: String,
    pub baseline_commit: String,
    pub best_commit: String,
    pub best_median_ms: f64,
    pub best_peak_rss_kb: Option<u64>,
    #[serde(default)]
    pub best_cumulative_gain: Option<f64>,
    pub pre_session_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineRecord {
    pub commit: String,
    pub output_snapshot: OutputSnapshot,
    pub timing: SampleSummary,
    pub peak_rss_kb: Option<u64>,
    pub test_passed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitReport {
    pub repo_root: String,
    pub baseline_commit: String,
    pub locked_files: Vec<String>,
    pub baseline: BaselineRecord,
    pub profile: ProfileReport,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileParams {
    pub path: Option<String>,
    pub cmd: Option<String>,
    pub mode: Option<String>,
    pub top_k: Option<usize>,
    pub diff_from: Option<String>,
    #[serde(default)]
    pub skip_build: bool,
    #[serde(default)]
    pub heap_track: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProfile {
    fingerprint: String,
    report: ProfileReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileResponse {
    pub report: ProfileReport,
    pub diff: Option<ProfileDiff>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvalVerdict {
    KeepRecommended,
    NoiseReject,
    RegressionReject,
    EquivalenceFail,
    TestsFail,
    BuildFail,
    CheatBlocked,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvaluateParams {
    pub path: Option<String>,
    pub compare_against: Option<String>,
    pub metric: Option<MetricTarget>,
    pub max_rss_regression: Option<f64>,
    pub max_wall_regression: Option<f64>,
    pub pairs: Option<usize>,
    pub warmup: Option<usize>,
    pub min_speedup: Option<f64>,
    pub alpha: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalRecord {
    pub evaluated_at_unix: u64,
    pub tree_fingerprint: String,
    pub compare_against: String,
    #[serde(default)]
    pub metric: MetricTarget,
    pub reference_commit: String,
    pub verdict: EvalVerdict,
    pub reason: String,
    pub tamper_violations: Vec<TamperViolation>,
    pub build_passed: Option<bool>,
    pub tests_passed: Option<bool>,
    pub equivalence: Option<EquivalenceResult>,
    pub stats: Option<ComparisonStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_stats: Option<ComparisonStats>,
    pub speedup_vs_baseline: Option<f64>,
    pub candidate_peak_rss_kb: Option<u64>,
    pub reference_peak_rss_kb: Option<u64>,
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointAction {
    Keep,
    Revert,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointParams {
    pub path: Option<String>,
    pub action: CheckpointAction,
    pub hypothesis: String,
    pub dead_end: Option<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub id: u32,
    pub timestamp_unix: u64,
    pub action: String,
    pub verdict: String,
    pub hypothesis: String,
    pub dead_end: Option<String>,
    pub commit: Option<String>,
    pub changed_files: Vec<String>,
    pub speedup_vs_prev: Option<f64>,
    pub speedup_vs_baseline: Option<f64>,
    pub ci95_low: Option<f64>,
    pub ci95_high: Option<f64>,
    pub mann_whitney_p: Option<f64>,
    pub candidate_median_ms: Option<f64>,
    pub candidate_peak_rss_kb: Option<u64>,
    pub stdout_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointResponse {
    pub entry: LedgerEntry,
    pub best_commit: String,
    pub cumulative_speedup_vs_baseline: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerResponse {
    pub repo_root: String,
    pub baseline_commit: String,
    pub best_commit: String,
    pub baseline_median_ms: f64,
    pub best_median_ms: f64,
    pub cumulative_speedup: f64,
    pub total_experiments: usize,
    pub kept_count: usize,
    pub reverted_count: usize,
    pub entries: Vec<LedgerEntry>,
    pub pareto_frontier_ids: Vec<u32>,
    pub dead_ends: Vec<String>,
}

fn cumulative_gain(config: &SessionConfig, baseline: &BaselineRecord) -> f64 {
    if let Some(paired) = config.best_cumulative_gain {
        if paired.is_finite() && paired > 0.0 {
            return paired;
        }
    }
    match config.metric {
        MetricTarget::Wall => {
            if config.best_median_ms > 1e-9 {
                baseline.timing.median_ms / config.best_median_ms
            } else {
                1.0
            }
        }
        MetricTarget::Rss => match (baseline.peak_rss_kb, config.best_peak_rss_kb) {
            (Some(b), Some(best)) if best > 0 => b as f64 / best as f64,
            _ => 1.0,
        },
        MetricTarget::Pareto => {
            let wall_r = if config.best_median_ms > 1e-9 {
                baseline.timing.median_ms / config.best_median_ms
            } else {
                1.0
            };
            let rss_r = match (baseline.peak_rss_kb, config.best_peak_rss_kb) {
                (Some(b), Some(best)) if best > 0 => b as f64 / best as f64,
                _ => 1.0,
            };
            wall_r.max(rss_r)
        }
    }
}

fn validate_min_speedup(v: f64) -> Result<f64, String> {
    if !v.is_finite() || v <= 0.0 {
        return Err(format!(
            "invalid min_speedup '{v}': must be a finite number > 0"
        ));
    }
    Ok(v.max(1.001))
}

fn validate_alpha(v: f64) -> Result<f64, String> {
    if !v.is_finite() || v <= 0.0 || v >= 1.0 {
        return Err(format!(
            "invalid alpha '{v}': must be a finite number in (0, 1)"
        ));
    }
    Ok(v.clamp(0.0001, 0.2))
}

fn validate_regression_guardrail(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(x) if !x.is_finite() || x <= 0.0 => {
            Err(format!("invalid {name} '{x}': must be a finite ratio > 0"))
        }
        Some(x) => Ok(Some(x)),
    }
}

/// Evaluates primary and paired secondary (wall + RSS) stats and applies regression guardrails.
fn evaluate_joint_verdict(
    metric: MetricTarget,
    wall_cmp: ComparisonStats,
    rss_cmp: Option<ComparisonStats>,
    max_rss_regression: Option<f64>,
    max_wall_regression: Option<f64>,
) -> Result<
    (
        ComparisonStats,
        Option<ComparisonStats>,
        BenchVerdict,
        String,
    ),
    String,
> {
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", max_wall_regression)?;
    let wall_slowdown = if wall_cmp.baseline.median_ms > 1e-9 {
        wall_cmp.candidate.median_ms / wall_cmp.baseline.median_ms
    } else {
        1.0
    };
    let rss_inflation = rss_cmp.as_ref().map(|r| {
        if r.baseline.median_ms > 1e-9 {
            r.candidate.median_ms / r.baseline.median_ms
        } else {
            1.0
        }
    });

    match metric {
        MetricTarget::Wall => {
            if let Some(limit) = max_rss_regression {
                let limit = limit.max(1.0);
                if let (Some(infl), Some(ref r)) = (rss_inflation, &rss_cmp) {
                    if infl > limit {
                        let reg_pct = (infl - 1.0) * 100.0;
                        let lim_pct = (limit - 1.0) * 100.0;
                        let reason = format!(
                            "RSS guardrail rejected: peak RSS regressed by +{reg_pct:.1}% ({:.0} -> {:.0} KiB, limit +{lim_pct:.1}%) despite wall ratio {:.2}x",
                            r.baseline.median_ms,
                            r.candidate.median_ms,
                            wall_cmp.paired_ratio_median
                        );
                        return Ok((wall_cmp, rss_cmp, BenchVerdict::Slower, reason));
                    }
                }
            }
            let verdict = wall_cmp.verdict;
            let reason = wall_cmp.reason.clone();
            Ok((wall_cmp, rss_cmp, verdict, reason))
        }
        MetricTarget::Rss => {
            let r = rss_cmp
                .ok_or_else(|| "metric 'rss' requires paired peak RSS measurements".to_string())?;
            if let Some(limit) = max_wall_regression {
                let limit = limit.max(1.0);
                if wall_slowdown > limit {
                    let reg_pct = (wall_slowdown - 1.0) * 100.0;
                    let lim_pct = (limit - 1.0) * 100.0;
                    let reason = format!(
                        "Wall guardrail rejected: wall time regressed by +{reg_pct:.1}% ({:.2} -> {:.2} ms, limit +{lim_pct:.1}%) despite peak RSS ratio {:.2}x",
                        wall_cmp.baseline.median_ms,
                        wall_cmp.candidate.median_ms,
                        r.paired_ratio_median
                    );
                    return Ok((r, Some(wall_cmp), BenchVerdict::Slower, reason));
                }
            }
            let verdict = r.verdict;
            let reason = r.reason.clone();
            Ok((r, Some(wall_cmp), verdict, reason))
        }
        MetricTarget::Pareto => {
            let r = rss_cmp.ok_or_else(|| {
                "metric 'pareto' requires paired peak RSS measurements alongside wall time"
                    .to_string()
            })?;
            let rss_limit = max_rss_regression.unwrap_or(1.05).max(1.0);
            let wall_limit = max_wall_regression.unwrap_or(1.05).max(1.0);
            let infl = rss_inflation.unwrap_or(1.0);

            if infl > rss_limit {
                let reg_pct = (infl - 1.0) * 100.0;
                let lim_pct = (rss_limit - 1.0) * 100.0;
                let reason = format!(
                    "Pareto guardrail rejected: peak RSS regressed by +{reg_pct:.1}% ({:.0} -> {:.0} KiB, limit +{lim_pct:.1}%) despite wall ratio {:.2}x",
                    r.baseline.median_ms,
                    r.candidate.median_ms,
                    wall_cmp.paired_ratio_median
                );
                return Ok((wall_cmp, Some(r), BenchVerdict::Slower, reason));
            }
            if wall_slowdown > wall_limit {
                let reg_pct = (wall_slowdown - 1.0) * 100.0;
                let lim_pct = (wall_limit - 1.0) * 100.0;
                let reason = format!(
                    "Pareto guardrail rejected: wall time regressed by +{reg_pct:.1}% ({:.2} -> {:.2} ms, limit +{lim_pct:.1}%) despite peak RSS ratio {:.2}x",
                    wall_cmp.baseline.median_ms,
                    wall_cmp.candidate.median_ms,
                    r.paired_ratio_median
                );
                return Ok((wall_cmp, Some(r), BenchVerdict::Slower, reason));
            }

            let rss_delta_pct = (infl - 1.0) * 100.0;
            let wall_delta_pct = (wall_slowdown - 1.0) * 100.0;
            let (verdict, reason) = match (wall_cmp.verdict, r.verdict) {
                (BenchVerdict::Faster, BenchVerdict::Faster) => (
                    BenchVerdict::Faster,
                    format!(
                        "Pareto win: wall {:.2}x (p={:.4}) AND peak RSS {:.2}x ({rss_delta_pct:+.1}%, p={:.4})",
                        wall_cmp.paired_ratio_median,
                        wall_cmp.mann_whitney_p,
                        r.paired_ratio_median,
                        r.mann_whitney_p
                    ),
                ),
                (BenchVerdict::Faster, _) => (
                    BenchVerdict::Faster,
                    format!(
                        "Pareto win: wall {:.2}x (p={:.4}) with peak RSS within guardrail ({rss_delta_pct:+.1}%)",
                        wall_cmp.paired_ratio_median, wall_cmp.mann_whitney_p
                    ),
                ),
                (_, BenchVerdict::Faster) => (
                    BenchVerdict::Faster,
                    format!(
                        "Pareto win: peak RSS {:.2}x ({rss_delta_pct:+.1}%, p={:.4}) with wall time within guardrail ({wall_delta_pct:+.1}%)",
                        r.paired_ratio_median, r.mann_whitney_p
                    ),
                ),
                (BenchVerdict::Slower, _) | (_, BenchVerdict::Slower) => (
                    BenchVerdict::Slower,
                    format!(
                        "Pareto regression: wall {:.2}x (p={:.4}), peak RSS {:.2}x (p={:.4})",
                        wall_cmp.paired_ratio_median,
                        wall_cmp.mann_whitney_p,
                        r.paired_ratio_median,
                        r.mann_whitney_p
                    ),
                ),
                _ => (
                    BenchVerdict::Noise,
                    format!(
                        "Neither wall time ({:.2}x, p={:.4}) nor peak RSS ({:.2}x, p={:.4}) cleared significance threshold",
                        wall_cmp.paired_ratio_median,
                        wall_cmp.mann_whitney_p,
                        r.paired_ratio_median,
                        r.mann_whitney_p
                    ),
                ),
            };
            Ok((wall_cmp, Some(r), verdict, reason))
        }
    }
}

fn ensure_worktree_ready(
    root: &Path,
    name: &str,
    commit_sha: &str,
    build_cmd: Option<&str>,
) -> Result<PathBuf, String> {
    let wt_path = oa_path(root, &format!("worktrees/{name}"));
    let stamp_path = oa_path(root, &format!("worktree_stamp_{name}"));

    let already_synced = wt_path.exists()
        && fs::read_to_string(&stamp_path)
            .map(|s| s.trim() == commit_sha)
            .unwrap_or(false);

    if !already_synced {
        git::ensure_shadow_worktree(root, &wt_path, commit_sha)?;
        if let Some(cmd) = build_cmd {
            let out = runner::run_command(cmd, &wt_path, None, false)?;
            if out.exit_code != 0 {
                return Err(format!(
                    "build_cmd failed in reference worktree '{name}' (exit {}): {}",
                    out.exit_code,
                    snippet_output(&out.stderr, 300)
                ));
            }
        }
        fs::write(&stamp_path, commit_sha)
            .map_err(|e| format!("failed to write worktree stamp: {e}"))?;
    }
    Ok(wt_path)
}

pub fn init_session(params: InitParams) -> Result<InitReport, String> {
    if params.bench_cmd.trim().is_empty() {
        return Err("bench_cmd must not be empty".to_string());
    }
    let min_speedup = validate_min_speedup(params.min_speedup)?;
    let alpha = validate_alpha(params.alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", params.max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", params.max_wall_regression)?;
    let root = resolve_root(params.path.as_deref())?;
    let initial_head = git::head_sha(&root)?;
    let dirty = git::has_uncommitted_tracked_changes(&root)?;
    if dirty && !params.allow_dirty {
        return Err(
            "repository has uncommitted tracked changes; commit/stash them or pass allow_dirty=true (--allow-dirty)"
                .to_string(),
        );
    }

    fs::create_dir_all(root.join(OA_DIR))
        .map_err(|e| format!("failed to create .oa directory: {e}"))?;
    git::ensure_oa_git_excluded(&root)?;

    let mut warnings = Vec::new();
    let (baseline_commit, pre_session_ref) = if dirty {
        let snap =
            git::snapshot_working_tree(&root, "HEAD", REF_PRE_SESSION, "oa pre-session snapshot")?;
        git::update_ref(&root, REF_BASELINE, &snap)?;
        git::update_ref(&root, REF_BEST, &snap)?;
        warnings.push(format!(
            "working tree was dirty; saved snapshot at {} ({})",
            REF_PRE_SESSION,
            short_sha(&snap)
        ));
        (snap, Some(REF_PRE_SESSION.to_string()))
    } else {
        git::update_ref(&root, REF_BASELINE, &initial_head)?;
        git::update_ref(&root, REF_BEST, &initial_head)?;
        (initial_head.clone(), None)
    };

    let locks = guard::build_locks(&root, &params.lock_files, params.auto_lock_tests)?;

    if let Some(ref bcmd) = params.build_cmd {
        let out = runner::run_command(bcmd, &root, None, false)?;
        if out.exit_code != 0 {
            return Err(format!(
                "baseline build_cmd failed (exit {}): {}",
                out.exit_code,
                snippet_output(&out.stderr, 300)
            ));
        }
    }

    // Prepare detached baseline and best shadow worktrees.
    let _ = fs::remove_file(oa_path(&root, "worktree_stamp_baseline"));
    let _ = fs::remove_file(oa_path(&root, "worktree_stamp_best"));
    ensure_worktree_ready(
        &root,
        "baseline",
        &baseline_commit,
        params.build_cmd.as_deref(),
    )?;
    ensure_worktree_ready(&root, "best", &baseline_commit, params.build_cmd.as_deref())?;

    let test_passed = if let Some(ref tcmd) = params.test_cmd {
        let out = runner::run_command(tcmd, &root, None, false)?;
        if out.exit_code != 0 {
            return Err(format!(
                "baseline test_cmd failed (exit {}): {}{}",
                out.exit_code,
                snippet_output(&out.stdout, 200),
                snippet_output(&out.stderr, 200)
            ));
        }
        Some(true)
    } else {
        None
    };

    let output_files: Vec<String> = params
        .output_files
        .iter()
        .map(|p| guard::normalize_rel_path(p))
        .collect();

    // Warmups + baseline output snapshot + baseline timing distribution.
    for i in 0..params.warmup {
        let out = runner::run_command(&params.bench_cmd, &root, params.pin_core, false)?;
        if out.exit_code != 0 {
            return Err(format!(
                "baseline bench_cmd failed during warmup {} (exit {}): {}",
                i + 1,
                out.exit_code,
                snippet_output(&out.stderr, 300)
            ));
        }
    }

    guard::clear_output_files(&root, &output_files)?;
    let snap_outcome = runner::run_command(&params.bench_cmd, &root, params.pin_core, true)?;
    if snap_outcome.exit_code != 0 {
        return Err(format!(
            "baseline bench_cmd failed (exit {}): {}",
            snap_outcome.exit_code,
            snippet_output(&snap_outcome.stderr, 300)
        ));
    }
    let output_snapshot =
        guard::capture_snapshot(&snap_outcome, &root, &output_files, &params.equivalence)?;

    if let EquivalencePolicy::Oracle { ref command } = params.equivalence {
        let oracle_out = runner::run_command(command, &root, None, false)?;
        if oracle_out.exit_code != 0 {
            return Err(format!(
                "baseline oracle command failed (exit {}): {}",
                oracle_out.exit_code,
                snippet_output(&oracle_out.stderr, 300)
            ));
        }
    }

    let sample_count = params.pairs.clamp(3, 10);
    let mut times = Vec::with_capacity(sample_count);
    for i in 0..sample_count {
        let out = runner::run_command(&params.bench_cmd, &root, params.pin_core, false)?;
        if out.exit_code != 0 {
            return Err(format!(
                "baseline bench_cmd failed during timing sample {} (exit {}): {}",
                i + 1,
                out.exit_code,
                snippet_output(&out.stderr, 300)
            ));
        }
        times.push(out.wall_ms);
    }
    let timing = stats::summarize(&times);
    if timing.cv_pct > 15.0 {
        warnings.push(format!(
            "baseline timing variance is high (CV {:.1}%); consider increasing workload size or pinning a CPU core with pin_core",
            timing.cv_pct
        ));
    }

    let profile_cmd = params
        .profile_cmd
        .clone()
        .unwrap_or_else(|| params.bench_cmd.clone());
    let profile = profiler::run_profile(&profile_cmd, &root, "auto", 10)?;

    let baseline = BaselineRecord {
        commit: baseline_commit.clone(),
        output_snapshot,
        timing: timing.clone(),
        peak_rss_kb: snap_outcome.peak_rss_kb,
        test_passed,
    };

    let config = SessionConfig {
        version: env!("CARGO_PKG_VERSION").to_string(),
        created_at_unix: now_unix(),
        host: runner::collect_host_info(),
        bench_cmd: params.bench_cmd,
        test_cmd: params.test_cmd,
        build_cmd: params.build_cmd,
        profile_cmd,
        metric: params.metric,
        max_rss_regression,
        max_wall_regression,
        output_files,
        equivalence: params.equivalence,
        min_speedup,
        alpha,
        warmup: params.warmup,
        pairs: params.pairs.max(3),
        pin_core: params.pin_core,
        initial_head,
        baseline_commit: baseline_commit.clone(),
        best_commit: baseline_commit.clone(),
        best_median_ms: timing.median_ms,
        best_peak_rss_kb: snap_outcome.peak_rss_kb,
        best_cumulative_gain: Some(1.0),
        pre_session_ref,
    };

    write_json(&oa_path(&root, "config.json"), &config)?;
    write_json(&oa_path(&root, "locks.json"), &locks)?;
    write_json(&oa_path(&root, "baseline.json"), &baseline)?;
    write_json(&oa_path(&root, "baseline_profile.json"), &profile)?;
    write_json(&oa_path(&root, "best_profile.json"), &profile)?;
    let _ = fs::remove_file(oa_path(&root, "last_eval.json"));
    let _ = fs::remove_file(oa_path(&root, "last_profile.json"));
    fs::write(oa_path(&root, "ledger.jsonl"), "")
        .map_err(|e| format!("failed to initialize ledger.jsonl: {e}"))?;

    let locked_files: Vec<String> = locks.files.keys().cloned().collect();

    Ok(InitReport {
        repo_root: root.to_string_lossy().to_string(),
        baseline_commit,
        locked_files,
        baseline,
        profile,
        warnings,
    })
}

pub fn profile_session(params: ProfileParams) -> Result<ProfileResponse, String> {
    let mode = params.mode.as_deref().unwrap_or("auto");
    let top_k = params.top_k.unwrap_or(10).clamp(1, 30);

    if let Some(ref cmd) = params.cmd {
        if params.diff_from.is_some() {
            return Err(
                "cannot combine --cmd with --diff-from (hotspot diffing requires an active oa session)"
                    .to_string(),
            );
        }
        let cwd = match params.path {
            Some(ref p) => PathBuf::from(p),
            None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
        };
        let report = profiler::run_profile_with_options(cmd, &cwd, mode, top_k, params.heap_track)?;
        return Ok(ProfileResponse { report, diff: None });
    }

    let root = resolve_root(params.path.as_deref())?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;

    if !params.skip_build {
        if let Some(ref bcmd) = config.build_cmd {
            let out = runner::run_command(bcmd, &root, None, false)?;
            if out.exit_code != 0 {
                return Err(format!(
                    "build_cmd failed before profiling (exit {}): {}",
                    out.exit_code,
                    snippet_output(&out.stderr, 300)
                ));
            }
        }
    }

    let report = profiler::run_profile_with_options(
        &config.profile_cmd,
        &root,
        mode,
        top_k,
        params.heap_track,
    )?;

    let fingerprint = git::working_tree_fingerprint(&root)?;
    let _ = write_json(
        &oa_path(&root, "last_profile.json"),
        &CachedProfile {
            fingerprint,
            report: report.clone(),
        },
    );

    let diff = match params.diff_from.as_deref() {
        Some("baseline") => {
            let prev: ProfileReport = read_json(&oa_path(&root, "baseline_profile.json"))?;
            Some(profiler::diff_profiles(&prev, &report))
        }
        Some("best") => {
            let prev: ProfileReport = read_json(&oa_path(&root, "best_profile.json"))?;
            Some(profiler::diff_profiles(&prev, &report))
        }
        Some(other) => {
            return Err(format!(
                "invalid diff_from '{other}': expected 'baseline' or 'best'"
            ));
        }
        None => None,
    };

    Ok(ProfileResponse { report, diff })
}

pub fn evaluate_session(params: EvaluateParams) -> Result<EvalRecord, String> {
    let root = resolve_root(params.path.as_deref())?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let max_rss_regression = validate_regression_guardrail(
        "max_rss_regression",
        params.max_rss_regression.or(config.max_rss_regression),
    )?;
    let max_wall_regression = validate_regression_guardrail(
        "max_wall_regression",
        params.max_wall_regression.or(config.max_wall_regression),
    )?;
    let min_speedup = validate_min_speedup(params.min_speedup.unwrap_or(config.min_speedup))?;
    let alpha = validate_alpha(params.alpha.unwrap_or(config.alpha))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;

    let compare_against = params
        .compare_against
        .as_deref()
        .unwrap_or("best")
        .to_ascii_lowercase();
    let (target_name, target_ref, reference_commit) = match compare_against.as_str() {
        "best" => ("best", REF_BEST, config.best_commit.clone()),
        "baseline" => ("baseline", REF_BASELINE, config.baseline_commit.clone()),
        other => {
            return Err(format!(
                "invalid compare_against '{other}': expected 'best' or 'baseline'"
            ));
        }
    };

    let metric = params.metric.unwrap_or(config.metric);
    let changed_files = git::changed_files_vs_ref(&root, target_ref)?;
    let tree_fingerprint = git::working_tree_fingerprint(&root)?;

    // 1. Cheat Guard check on locked test/bench/oracle files.
    let tamper_violations = guard::check_locks(&root, &locks);
    if !tamper_violations.is_empty() {
        let paths: Vec<&str> = tamper_violations.iter().map(|v| v.path.as_str()).collect();
        let rec = EvalRecord {
            evaluated_at_unix: now_unix(),
            tree_fingerprint,
            compare_against,
            metric,
            reference_commit,
            verdict: EvalVerdict::CheatBlocked,
            reason: format!(
                "Cheat Guard blocked evaluation: protected file(s) modified or deleted ({})",
                paths.join(", ")
            ),
            tamper_violations,
            build_passed: None,
            tests_passed: None,
            equivalence: None,
            stats: None,
            secondary_stats: None,
            speedup_vs_baseline: None,
            candidate_peak_rss_kb: None,
            reference_peak_rss_kb: None,
            changed_files,
            warnings: Vec::new(),
        };
        write_json(&oa_path(&root, "last_eval.json"), &rec)?;
        return Ok(rec);
    }

    // 2. Build candidate and verify reference worktree is built.
    let build_passed = if let Some(ref bcmd) = config.build_cmd {
        let out = runner::run_command(bcmd, &root, None, false)?;
        if out.exit_code != 0 {
            let rec = EvalRecord {
                evaluated_at_unix: now_unix(),
                tree_fingerprint,
                compare_against,
                metric,
                reference_commit,
                verdict: EvalVerdict::BuildFail,
                reason: format!(
                    "candidate build_cmd failed (exit {}): {}",
                    out.exit_code,
                    snippet_output(&out.stderr, 300)
                ),
                tamper_violations: Vec::new(),
                build_passed: Some(false),
                tests_passed: None,
                equivalence: None,
                stats: None,
                secondary_stats: None,
                speedup_vs_baseline: None,
                candidate_peak_rss_kb: None,
                reference_peak_rss_kb: None,
                changed_files,
                warnings: Vec::new(),
            };
            write_json(&oa_path(&root, "last_eval.json"), &rec)?;
            return Ok(rec);
        }
        Some(true)
    } else {
        None
    };

    let ref_wt = ensure_worktree_ready(
        &root,
        target_name,
        &reference_commit,
        config.build_cmd.as_deref(),
    )?;

    // 3. Test suite gate.
    let tests_passed = if let Some(ref tcmd) = config.test_cmd {
        let out = runner::run_command(tcmd, &root, None, false)?;
        if out.exit_code != 0 {
            let rec = EvalRecord {
                evaluated_at_unix: now_unix(),
                tree_fingerprint,
                compare_against,
                metric,
                reference_commit,
                verdict: EvalVerdict::TestsFail,
                reason: format!(
                    "test_cmd failed (exit {}): {}{}",
                    out.exit_code,
                    snippet_output(&out.stdout, 200),
                    snippet_output(&out.stderr, 200)
                ),
                tamper_violations: Vec::new(),
                build_passed,
                tests_passed: Some(false),
                equivalence: None,
                stats: None,
                secondary_stats: None,
                speedup_vs_baseline: None,
                candidate_peak_rss_kb: None,
                reference_peak_rss_kb: None,
                changed_files,
                warnings: Vec::new(),
            };
            write_json(&oa_path(&root, "last_eval.json"), &rec)?;
            return Ok(rec);
        }
        Some(true)
    } else {
        None
    };

    // 4. Behavioral equivalence gate + candidate peak RSS measurement.
    guard::clear_output_files(&root, &config.output_files)?;
    let cand_check = runner::run_command(&config.bench_cmd, &root, config.pin_core, true)?;
    let mut candidate_peak_rss_kb = cand_check.peak_rss_kb;
    let eq = guard::verify_equivalence(
        &baseline.output_snapshot,
        &cand_check,
        &root,
        &config.output_files,
        &config.equivalence,
    )?;
    if !eq.passed {
        let rec = EvalRecord {
            evaluated_at_unix: now_unix(),
            tree_fingerprint,
            compare_against,
            metric,
            reference_commit,
            verdict: EvalVerdict::EquivalenceFail,
            reason: format!("equivalence check failed: {}", eq.details),
            tamper_violations: Vec::new(),
            build_passed,
            tests_passed,
            equivalence: Some(eq),
            stats: None,
            secondary_stats: None,
            speedup_vs_baseline: None,
            candidate_peak_rss_kb,
            reference_peak_rss_kb: None,
            changed_files,
            warnings: Vec::new(),
        };
        write_json(&oa_path(&root, "last_eval.json"), &rec)?;
        return Ok(rec);
    }

    // 5. Reference rusage capture + balanced interleaved warmups & measured A/B pairs.
    let ref_check = runner::run_command(&config.bench_cmd, &ref_wt, config.pin_core, true)?;
    if ref_check.exit_code != 0 {
        return Err(format!(
            "reference bench_cmd failed during rusage capture (exit {}): {}",
            ref_check.exit_code,
            snippet_output(&ref_check.stderr, 300)
        ));
    }
    let mut reference_peak_rss_kb = ref_check.peak_rss_kb;

    let require_rss = metric == MetricTarget::Rss
        || metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    if require_rss && (candidate_peak_rss_kb.is_none() || reference_peak_rss_kb.is_none()) {
        return Err(
            "metric 'rss'/'pareto' or --max-rss-regression requires peak RSS measurement (/usr/bin/time or python3 on Linux/macOS; python Win32 K32GetProcessMemoryInfo on Windows)"
                .to_string(),
        );
    }
    let measure_pair_rss = require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    let warmup = params.warmup.unwrap_or(config.warmup);
    let pairs = params.pairs.unwrap_or(config.pairs).max(3);

    for i in 0..warmup {
        let (r, c) = if i % 2 == 0 {
            let r = runner::run_command(&config.bench_cmd, &ref_wt, config.pin_core, false)?;
            let c = runner::run_command(&config.bench_cmd, &root, config.pin_core, false)?;
            (r, c)
        } else {
            let c = runner::run_command(&config.bench_cmd, &root, config.pin_core, false)?;
            let r = runner::run_command(&config.bench_cmd, &ref_wt, config.pin_core, false)?;
            (r, c)
        };
        if r.exit_code != 0 {
            return Err(format!(
                "reference bench_cmd failed during warmup {} (exit {}): {}",
                i + 1,
                r.exit_code,
                snippet_output(&r.stderr, 300)
            ));
        }
        if c.exit_code != 0 {
            return Err(format!(
                "candidate bench_cmd failed during warmup {} (exit {}): {}",
                i + 1,
                c.exit_code,
                snippet_output(&c.stderr, 300)
            ));
        }
    }

    let mut ref_wall_samples = Vec::with_capacity(pairs);
    let mut cand_wall_samples = Vec::with_capacity(pairs);
    let mut ref_rss_samples = Vec::with_capacity(pairs);
    let mut cand_rss_samples = Vec::with_capacity(pairs);

    for i in 0..pairs {
        let (r, c) = if i % 2 == 0 {
            let r = runner::run_command(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                measure_pair_rss,
            )?;
            let c =
                runner::run_command(&config.bench_cmd, &root, config.pin_core, measure_pair_rss)?;
            (r, c)
        } else {
            let c =
                runner::run_command(&config.bench_cmd, &root, config.pin_core, measure_pair_rss)?;
            let r = runner::run_command(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                measure_pair_rss,
            )?;
            (r, c)
        };
        if r.exit_code != 0 {
            return Err(format!(
                "reference bench_cmd failed on pair {} (exit {}): {}",
                i + 1,
                r.exit_code,
                snippet_output(&r.stderr, 300)
            ));
        }
        if c.exit_code != 0 {
            return Err(format!(
                "candidate bench_cmd failed on pair {} (exit {}): {}",
                i + 1,
                c.exit_code,
                snippet_output(&c.stderr, 300)
            ));
        }
        ref_wall_samples.push(r.wall_ms);
        cand_wall_samples.push(c.wall_ms);
        if measure_pair_rss {
            if let (Some(r_kb), Some(c_kb)) = (r.peak_rss_kb, c.peak_rss_kb) {
                ref_rss_samples.push(r_kb as f64);
                cand_rss_samples.push(c_kb as f64);
            } else if require_rss {
                return Err(
                    "missing peak_rss_kb during rss/pareto/guardrail evaluation".to_string()
                );
            }
        }
    }

    let wall_cmp =
        stats::compare_samples(&ref_wall_samples, &cand_wall_samples, min_speedup, alpha);
    let rss_cmp = if ref_rss_samples.len() == pairs && cand_rss_samples.len() == pairs {
        let r_cmp = stats::compare_samples(&ref_rss_samples, &cand_rss_samples, min_speedup, alpha);
        reference_peak_rss_kb = Some(r_cmp.baseline.median_ms.round() as u64);
        candidate_peak_rss_kb = Some(r_cmp.candidate.median_ms.round() as u64);
        Some(r_cmp)
    } else {
        None
    };

    let (cmp, secondary_stats, bench_verdict, reason) = evaluate_joint_verdict(
        metric,
        wall_cmp,
        rss_cmp,
        max_rss_regression,
        max_wall_regression,
    )?;
    let verdict = match bench_verdict {
        BenchVerdict::Faster => EvalVerdict::KeepRecommended,
        BenchVerdict::Noise => EvalVerdict::NoiseReject,
        BenchVerdict::Slower => EvalVerdict::RegressionReject,
    };

    let speedup_vs_baseline = if compare_against == "baseline" {
        if metric == MetricTarget::Pareto {
            let rss_r = secondary_stats
                .as_ref()
                .map(|r| r.paired_ratio_median)
                .unwrap_or(1.0);
            cmp.paired_ratio_median.max(rss_r)
        } else {
            cmp.paired_ratio_median
        }
    } else if metric == MetricTarget::Rss {
        match (baseline.peak_rss_kb, candidate_peak_rss_kb) {
            (Some(b), Some(c)) if c > 0 => b as f64 / c as f64,
            _ => cmp.paired_ratio_median,
        }
    } else if metric == MetricTarget::Pareto {
        let wall_vs_base = if cmp.candidate.median_ms > 1e-9 {
            baseline.timing.median_ms / cmp.candidate.median_ms
        } else {
            cmp.paired_ratio_median
        };
        let rss_vs_base = match (baseline.peak_rss_kb, candidate_peak_rss_kb) {
            (Some(b), Some(c)) if c > 0 => b as f64 / c as f64,
            _ => 1.0,
        };
        wall_vs_base.max(rss_vs_base)
    } else {
        cumulative_gain(&config, &baseline) * cmp.paired_ratio_median
    };

    let warnings = collect_noise_warnings(&cmp, metric);
    let rec = EvalRecord {
        evaluated_at_unix: now_unix(),
        tree_fingerprint,
        compare_against,
        metric,
        reference_commit,
        verdict,
        reason,
        tamper_violations: Vec::new(),
        build_passed,
        tests_passed,
        equivalence: Some(eq),
        stats: Some(cmp),
        secondary_stats,
        speedup_vs_baseline: Some(speedup_vs_baseline),
        candidate_peak_rss_kb,
        reference_peak_rss_kb,
        changed_files,
        warnings,
    };

    write_json(&oa_path(&root, "last_eval.json"), &rec)?;
    Ok(rec)
}

fn read_ledger_entries(root: &Path) -> Result<Vec<LedgerEntry>, String> {
    let path = oa_path(root, "ledger.jsonl");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("failed to read ledger.jsonl: {e}"))?;
    let mut entries = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let item: LedgerEntry = serde_json::from_str(t)
            .map_err(|e| format!("failed to parse ledger.jsonl line {}: {e}", idx + 1))?;
        entries.push(item);
    }
    Ok(entries)
}

fn append_ledger_entry(root: &Path, entry: &LedgerEntry) -> Result<(), String> {
    let path = oa_path(root, "ledger.jsonl");
    let line = serde_json::to_string(entry)
        .map_err(|e| format!("failed to serialize ledger entry: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("failed to open ledger.jsonl: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("failed to append ledger.jsonl: {e}"))
}

pub fn checkpoint_session(params: CheckpointParams) -> Result<CheckpointResponse, String> {
    let root = resolve_root(params.path.as_deref())?;
    let mut config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let entries = read_ledger_entries(&root)?;
    let next_id = entries.len() as u32 + 1;

    let last_eval: Option<EvalRecord> = read_json(&oa_path(&root, "last_eval.json")).ok();

    match params.action {
        CheckpointAction::Keep => {
            let violations = guard::check_locks(&root, &locks);
            if !violations.is_empty() {
                let paths: Vec<&str> = violations.iter().map(|v| v.path.as_str()).collect();
                return Err(format!(
                    "Cheat Guard refused keep: protected file(s) modified or deleted ({})",
                    paths.join(", ")
                ));
            }
            let eval = last_eval.ok_or_else(|| {
                "cannot keep without a completed evaluation; run oa_evaluate first".to_string()
            })?;
            let current_fp = git::working_tree_fingerprint(&root)?;
            if current_fp != eval.tree_fingerprint {
                return Err(
                    "Cheat Guard refused keep: working tree changed since last oa_evaluate; re-run oa_evaluate"
                        .to_string(),
                );
            }
            if eval.verdict != EvalVerdict::KeepRecommended && !params.force {
                return Err(format!(
                    "cannot keep: last evaluation verdict was {:?} ({}). Pass force=true only if intentionally overriding.",
                    eval.verdict, eval.reason
                ));
            }

            let commit_msg = format!("oa exp #{next_id}: {}", params.hypothesis);
            let exp_ref = format!("refs/oa/exp/{next_id}");
            let new_sha = git::snapshot_working_tree(&root, REF_BEST, REF_BEST, &commit_msg)?;
            git::update_ref(&root, &exp_ref, &new_sha)?;

            let _ = fs::remove_file(oa_path(&root, "worktree_stamp_best"));
            ensure_worktree_ready(&root, "best", &new_sha, config.build_cmd.as_deref())?;

            config.best_commit = new_sha.clone();
            if matches!(eval.metric, MetricTarget::Wall | MetricTarget::Pareto) {
                if let Some(ref st) = eval.stats {
                    config.best_median_ms = st.candidate.median_ms;
                }
            } else if let Some(ref sec) = eval.secondary_stats {
                config.best_median_ms = sec.candidate.median_ms;
            }
            if eval.candidate_peak_rss_kb.is_some() {
                config.best_peak_rss_kb = eval.candidate_peak_rss_kb;
            }
            if let Some(vs_base) = eval.speedup_vs_baseline {
                config.best_cumulative_gain = Some(vs_base);
            }
            write_json(&oa_path(&root, "config.json"), &config)?;

            if let Ok(cached) = read_json::<CachedProfile>(&oa_path(&root, "last_profile.json")) {
                if cached.fingerprint == current_fp {
                    let _ = write_json(&oa_path(&root, "best_profile.json"), &cached.report);
                }
            }

            let entry = LedgerEntry {
                id: next_id,
                timestamp_unix: now_unix(),
                action: "KEPT".to_string(),
                verdict: format!("{:?}", eval.verdict),
                hypothesis: params.hypothesis,
                dead_end: None,
                commit: Some(new_sha.clone()),
                changed_files: eval.changed_files,
                speedup_vs_prev: eval.stats.as_ref().map(|s| s.paired_ratio_median),
                speedup_vs_baseline: eval.speedup_vs_baseline,
                ci95_low: eval.stats.as_ref().map(|s| s.ci95_low),
                ci95_high: eval.stats.as_ref().map(|s| s.ci95_high),
                mann_whitney_p: eval.stats.as_ref().map(|s| s.mann_whitney_p),
                candidate_median_ms: eval.stats.as_ref().map(|s| s.candidate.median_ms),
                candidate_peak_rss_kb: eval.candidate_peak_rss_kb,
                stdout_sha256: eval.equivalence.map(|e| e.candidate_stdout_sha256),
            };
            append_ledger_entry(&root, &entry)?;

            let cumulative = cumulative_gain(&config, &baseline);

            Ok(CheckpointResponse {
                entry,
                best_commit: new_sha.clone(),
                cumulative_speedup_vs_baseline: cumulative,
                message: format!(
                    "Kept experiment #{next_id} at {} (cumulative {:.2}x vs baseline).",
                    short_sha(&new_sha),
                    cumulative
                ),
            })
        }
        CheckpointAction::Revert => {
            let changed_files = git::changed_files_vs_ref(&root, REF_BEST)?;
            git::restore_working_tree_to_ref(&root, REF_BEST)?;
            let _ = fs::remove_file(oa_path(&root, "last_eval.json"));

            let (verdict_str, default_dead_end, stats_opt, cand_rss) = match last_eval {
                Some(ev) => (
                    format!("{:?}", ev.verdict),
                    Some(ev.reason),
                    ev.stats,
                    ev.candidate_peak_rss_kb,
                ),
                None => ("MANUAL_REVERT".to_string(), None, None, None),
            };

            let entry = LedgerEntry {
                id: next_id,
                timestamp_unix: now_unix(),
                action: "REVERTED".to_string(),
                verdict: verdict_str,
                hypothesis: params.hypothesis,
                dead_end: params.dead_end.or(default_dead_end),
                commit: None,
                changed_files,
                speedup_vs_prev: stats_opt.as_ref().map(|s| s.paired_ratio_median),
                speedup_vs_baseline: None,
                ci95_low: stats_opt.as_ref().map(|s| s.ci95_low),
                ci95_high: stats_opt.as_ref().map(|s| s.ci95_high),
                mann_whitney_p: stats_opt.as_ref().map(|s| s.mann_whitney_p),
                candidate_median_ms: stats_opt.as_ref().map(|s| s.candidate.median_ms),
                candidate_peak_rss_kb: cand_rss,
                stdout_sha256: None,
            };
            append_ledger_entry(&root, &entry)?;

            let cumulative = cumulative_gain(&config, &baseline);

            Ok(CheckpointResponse {
                entry,
                best_commit: config.best_commit.clone(),
                cumulative_speedup_vs_baseline: cumulative,
                message: format!(
                    "Reverted working tree to best commit {} and recorded dead end #{next_id}.",
                    short_sha(&config.best_commit)
                ),
            })
        }
    }
}

fn compute_pareto_frontier(entries: &[LedgerEntry]) -> Vec<u32> {
    let kept: Vec<&LedgerEntry> = entries
        .iter()
        .filter(|e| e.action == "KEPT" && e.candidate_median_ms.is_some())
        .collect();

    let mut frontier = Vec::new();
    for a in &kept {
        let a_ms = a.candidate_median_ms.unwrap_or(f64::INFINITY);
        let a_rss = a.candidate_peak_rss_kb.unwrap_or(u64::MAX);
        let dominated = kept.iter().any(|b| {
            if b.id == a.id {
                return false;
            }
            let b_ms = b.candidate_median_ms.unwrap_or(f64::INFINITY);
            let b_rss = b.candidate_peak_rss_kb.unwrap_or(u64::MAX);
            b_ms <= a_ms && b_rss <= a_rss && (b_ms < a_ms || b_rss < a_rss)
        });
        if !dominated {
            frontier.push(a.id);
        }
    }
    frontier
}

pub fn get_ledger(path: Option<&str>) -> Result<LedgerResponse, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let entries = read_ledger_entries(&root)?;

    let kept_count = entries.iter().filter(|e| e.action == "KEPT").count();
    let reverted_count = entries.iter().filter(|e| e.action == "REVERTED").count();
    let pareto_frontier_ids = compute_pareto_frontier(&entries);
    let dead_ends: Vec<String> = entries
        .iter()
        .filter(|e| e.action == "REVERTED")
        .map(|e| {
            let why = e.dead_end.as_deref().unwrap_or("reverted");
            format!("#{} ({}): {}", e.id, e.hypothesis, why)
        })
        .collect();

    let cumulative_speedup = cumulative_gain(&config, &baseline);

    Ok(LedgerResponse {
        repo_root: root.to_string_lossy().to_string(),
        baseline_commit: config.baseline_commit,
        best_commit: config.best_commit,
        baseline_median_ms: baseline.timing.median_ms,
        best_median_ms: config.best_median_ms,
        cumulative_speedup,
        total_experiments: entries.len(),
        kept_count,
        reverted_count,
        entries,
        pareto_frontier_ids,
        dead_ends,
    })
}

fn collapse_md_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if ch == '\n' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim_end().to_string()
}

fn escape_md_table_cell(s: &str) -> String {
    let single_line = collapse_md_newlines(s);
    let mut out = String::with_capacity(single_line.len());
    for ch in single_line.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '`' => out.push_str("\\`"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_md_code_span(s: &str, in_table: bool) -> String {
    let mut text = collapse_md_newlines(s);
    if in_table {
        text = text.replace('|', "\\|");
    }
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    let needs_pad = !text.is_empty()
        && (text.starts_with('`')
            || text.ends_with('`')
            || (max_run > 0 && (text.starts_with(' ') || text.ends_with(' '))));
    if needs_pad {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn render_markdown_report_from_parts(
    repo_name: &str,
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
) -> String {
    let mut md = String::new();
    md.push_str("# oa Optimization Report\n\n");
    md.push_str(&format!(
        "- Repository: {}\n",
        format_md_code_span(repo_name, false)
    ));
    md.push_str(&format!(
        "- Host: {} ({}, {} CPUs)\n",
        format_md_code_span(&format!("{} {}", config.host.os, config.host.arch), false),
        collapse_md_newlines(&config.host.cpu_model),
        config.host.logical_cpus
    ));
    md.push_str(&format!(
        "- Benchmark command: {}\n",
        format_md_code_span(&config.bench_cmd, false)
    ));
    if let Some(ref tc) = config.test_cmd {
        md.push_str(&format!(
            "- Test command: {}\n",
            format_md_code_span(tc, false)
        ));
    }
    md.push_str(&format!(
        "- Baseline commit: `{}` -> Best commit: `{}`\n",
        short_sha(&ledger.baseline_commit),
        short_sha(&ledger.best_commit)
    ));
    md.push_str(&format!(
        "- Output equivalence SHA-256: `{}` (exit {})\n\n",
        guard::hash_prefix(&baseline.output_snapshot.stdout_sha256, 16),
        baseline.output_snapshot.exit_code
    ));

    md.push_str("## Summary\n\n");
    md.push_str("| Metric | Baseline | Best | Delta |\n");
    md.push_str("| --- | ---: | ---: | ---: |\n");
    if config.metric == MetricTarget::Wall {
        md.push_str(&format!(
            "| Median wall time | {:.2} ms | {:.2} ms | **{:.2}x** |\n",
            ledger.baseline_median_ms, ledger.best_median_ms, ledger.cumulative_speedup
        ));
    } else {
        let wall_ratio = if ledger.best_median_ms > 1e-9 {
            ledger.baseline_median_ms / ledger.best_median_ms
        } else {
            1.0
        };
        md.push_str(&format!(
            "| Median wall time | {:.2} ms | {:.2} ms | {:.2}x |\n",
            ledger.baseline_median_ms, ledger.best_median_ms, wall_ratio
        ));
    }
    if let (Some(b_rss), Some(best_rss)) = (baseline.peak_rss_kb, config.best_peak_rss_kb) {
        let delta_pct = if b_rss > 0 {
            ((best_rss as f64 - b_rss as f64) / b_rss as f64) * 100.0
        } else {
            0.0
        };
        if config.metric == MetricTarget::Rss && best_rss > 0 {
            let ratio = b_rss as f64 / best_rss as f64;
            md.push_str(&format!(
                "| Peak RSS | {} KiB | {} KiB | **{:.2}x** ({:+.1}%) |\n",
                b_rss, best_rss, ratio, delta_pct
            ));
        } else {
            md.push_str(&format!(
                "| Peak RSS | {} KiB | {} KiB | {:+.1}% |\n",
                b_rss, best_rss, delta_pct
            ));
        }
    }
    md.push_str(&format!(
        "| Experiments | 0 | {} ({} kept, {} reverted) | Pareto IDs: {:?} |\n\n",
        ledger.total_experiments,
        ledger.kept_count,
        ledger.reverted_count,
        ledger.pareto_frontier_ids
    ));

    md.push_str("## Experiment Ledger\n\n");
    if ledger.entries.is_empty() {
        md.push_str("No experiments recorded yet.\n\n");
    } else {
        let (gain_col, med_col) = match config.metric {
            MetricTarget::Wall | MetricTarget::Pareto => ("Speedup", "Median ms"),
            MetricTarget::Rss => ("Reduction", "Median KiB"),
        };
        md.push_str(&format!(
            "| # | Status | Hypothesis | Files | {gain_col} | 95% CI | p-value | {med_col} |\n"
        ));
        md.push_str("| ---: | --- | --- | --- | ---: | --- | ---: | ---: |\n");
        for e in &ledger.entries {
            let files = if e.changed_files.is_empty() {
                "`-`".to_string()
            } else {
                format_md_code_span(&e.changed_files.join(", "), true)
            };
            let hyp = escape_md_table_cell(&e.hypothesis);
            let action = escape_md_table_cell(&e.action);
            let sp = e
                .speedup_vs_prev
                .map(|v| format!("{v:.2}x"))
                .unwrap_or_else(|| "-".to_string());
            let ci = match (e.ci95_low, e.ci95_high) {
                (Some(lo), Some(hi)) => format!("[{lo:.2}x, {hi:.2}x]"),
                _ => "-".to_string(),
            };
            let pval = e
                .mann_whitney_p
                .map(|v| format!("{v:.4}"))
                .unwrap_or_else(|| "-".to_string());
            let med = e
                .candidate_median_ms
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "-".to_string());
            md.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                e.id, action, hyp, files, sp, ci, pval, med
            ));
        }
        md.push('\n');
    }

    if !ledger.dead_ends.is_empty() {
        md.push_str("## Dead Ends Ruled Out\n\n");
        for d in &ledger.dead_ends {
            md.push_str(&format!("- {}\n", escape_md_table_cell(d)));
        }
        md.push('\n');
    }

    md.push_str("## Reproduce\n\n");
    md.push_str("```bash\noa verify\noa evaluate --against baseline\n```\n");
    md
}

/// Renders a PR-ready Markdown optimization report with host specs, equivalence hash, and ledger.
pub fn render_markdown_report(path: Option<&str>) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let ledger = get_ledger(path)?;
    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");
    Ok(render_markdown_report_from_parts(
        repo_name, &config, &baseline, &ledger,
    ))
}

/// Renders a dark or light SVG chart of the current optimization session.
pub fn render_svg_report(
    path: Option<&str>,
    theme: crate::svg::SvgTheme,
) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let ledger = get_ledger(path)?;

    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace")
        .to_string();

    let (baseline_value, best_value) = match config.metric {
        MetricTarget::Wall | MetricTarget::Pareto => {
            (ledger.baseline_median_ms, ledger.best_median_ms)
        }
        MetricTarget::Rss => (
            baseline.peak_rss_kb.unwrap_or(0) as f64,
            config
                .best_peak_rss_kb
                .or(baseline.peak_rss_kb)
                .unwrap_or(0) as f64,
        ),
    };

    let mut steps = Vec::new();
    for e in ledger.entries.iter().filter(|e| e.action == "KEPT") {
        let is_best = e.commit.as_deref() == Some(config.best_commit.as_str());
        let raw_val = match config.metric {
            MetricTarget::Wall | MetricTarget::Pareto => {
                e.candidate_median_ms.unwrap_or(ledger.best_median_ms)
            }
            MetricTarget::Rss => e
                .candidate_peak_rss_kb
                .map(|v| v as f64)
                .or(e.candidate_median_ms)
                .unwrap_or(best_value),
        };
        let gain = if is_best && ledger.cumulative_speedup > 0.0 {
            ledger.cumulative_speedup
        } else if let Some(g) = e.speedup_vs_baseline.filter(|g| g.is_finite() && *g > 0.0) {
            g
        } else if raw_val > 1e-9 && baseline_value > 1e-9 {
            baseline_value / raw_val
        } else {
            1.0
        };
        let val = if is_best && best_value > 1e-9 {
            best_value
        } else if config.metric == MetricTarget::Wall && baseline_value > 1e-9 && gain > 1e-9 {
            let expected = baseline_value / gain;
            if (raw_val - expected).abs() / expected > 0.15 {
                expected
            } else {
                raw_val
            }
        } else {
            raw_val
        };
        let subtitle = if e.changed_files.is_empty() {
            format!("#{} kept", e.id)
        } else {
            format!("#{} {}", e.id, e.changed_files.join(", "))
        };
        steps.push(crate::svg::SvgStep {
            label: e.hypothesis.clone(),
            subtitle,
            value: val,
            gain,
            p_value: e.mann_whitney_p,
        });
    }

    let data = crate::svg::SvgChartData {
        repo_name,
        metric: config.metric,
        baseline_value,
        best_value,
        cumulative_gain: ledger.cumulative_speedup,
        rss_before_kb: baseline.peak_rss_kb,
        rss_after_kb: config.best_peak_rss_kb,
        sha256_prefix: guard::hash_prefix(&baseline.output_snapshot.stdout_sha256, 16).to_string(),
        locked_files: locks.files.len(),
        kept_count: ledger.kept_count,
        reverted_count: ledger.reverted_count,
        steps,
    };

    Ok(crate::svg::render_session_svg(&data, theme))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerifyParams {
    pub path: Option<String>,
    pub metric: Option<MetricTarget>,
    pub max_rss_regression: Option<f64>,
    pub max_wall_regression: Option<f64>,
    pub pairs: Option<usize>,
    pub warmup: Option<usize>,
    pub min_speedup: Option<f64>,
    pub alpha: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub passed: bool,
    pub badge: String,
    pub locked_files_count: usize,
    pub cheat_guard_ok: bool,
    pub evaluation: EvalRecord,
}

/// Runs a fresh end-to-end verification of HEAD against `refs/oa/baseline` (CI / PR gate).
pub fn verify_session(params: VerifyParams) -> Result<VerifyReport, String> {
    let root = resolve_root(params.path.as_deref())?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let locked_files_count = locks.files.len();

    let eval = evaluate_session(EvaluateParams {
        path: params.path,
        compare_against: Some("baseline".to_string()),
        metric: params.metric,
        max_rss_regression: params.max_rss_regression,
        max_wall_regression: params.max_wall_regression,
        pairs: Some(params.pairs.unwrap_or(15)),
        warmup: params.warmup,
        min_speedup: params.min_speedup,
        alpha: params.alpha,
    })?;

    let cheat_guard_ok = eval.tamper_violations.is_empty();
    let passed = eval.verdict == EvalVerdict::KeepRecommended && cheat_guard_ok;
    if passed {
        if let Ok(mut cfg) = read_json::<SessionConfig>(&oa_path(&root, "config.json")) {
            if let Some(ref st) = eval.stats {
                let gain = if eval.metric == MetricTarget::Pareto {
                    let rss_r = eval
                        .secondary_stats
                        .as_ref()
                        .map(|r| r.paired_ratio_median)
                        .unwrap_or(1.0);
                    st.paired_ratio_median.max(rss_r)
                } else {
                    st.paired_ratio_median
                };
                cfg.best_cumulative_gain = Some(gain);
                if matches!(eval.metric, MetricTarget::Wall | MetricTarget::Pareto) {
                    cfg.best_median_ms = st.candidate.median_ms;
                } else if let Some(ref sec) = eval.secondary_stats {
                    cfg.best_median_ms = sec.candidate.median_ms;
                }
            }
            if eval.candidate_peak_rss_kb.is_some() {
                cfg.best_peak_rss_kb = eval.candidate_peak_rss_kb;
            }
            let _ = write_json(&oa_path(&root, "config.json"), &cfg);
        }
    }

    let badge = if passed {
        let st = eval.stats.as_ref();
        let metric_name = match eval.metric {
            MetricTarget::Wall => "wall",
            MetricTarget::Rss => "peak RSS",
            MetricTarget::Pareto => "pareto wall",
        };
        let gain_part = st
            .map(|s| {
                format!(
                    "{:.2}x {metric_name} (95% CI [{:.2}x, {:.2}x], p={:.4})",
                    s.paired_ratio_median, s.ci95_low, s.ci95_high, s.mann_whitney_p
                )
            })
            .unwrap_or_else(|| "verified".to_string());
        let rss_part = match (eval.reference_peak_rss_kb, eval.candidate_peak_rss_kb) {
            (Some(r), Some(c))
                if r > 0 && matches!(eval.metric, MetricTarget::Wall | MetricTarget::Pareto) =>
            {
                let pct = ((c as f64 - r as f64) / r as f64) * 100.0;
                format!(", {pct:+.1}% peak RSS")
            }
            _ => String::new(),
        };
        format!(
            "VERIFIED: {gain_part}{rss_part}, SHA-256 exact, {locked_files_count} locked file(s) intact"
        )
    } else {
        format!("FAILED ({:?}): {}", eval.verdict, eval.reason)
    };

    Ok(VerifyReport {
        passed,
        badge,
        locked_files_count,
        cheat_guard_ok,
        evaluation: eval,
    })
}

fn collect_noise_warnings(cmp: &ComparisonStats, metric: MetricTarget) -> Vec<String> {
    let mut warnings = Vec::new();
    if metric == MetricTarget::Wall && cmp.candidate.median_ms < 15.0 {
        warnings.push(format!(
            "candidate median is {:.2} ms (<15 ms); process spawn overhead may dilute ratios (increase inner workload iterations for cleaner signal)",
            cmp.candidate.median_ms
        ));
    }
    if cmp.baseline.cv_pct > 8.0 || cmp.candidate.cv_pct > 8.0 {
        warnings.push(format!(
            "elevated run-to-run variance detected (ref CV {:.1}%, cand CV {:.1}%); consider --pin-core or more --pairs",
            cmp.baseline.cv_pct, cmp.candidate.cv_pct
        ));
    }
    warnings
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub repo_root: String,
    pub metric: MetricTarget,
    pub bench_cmd: String,
    pub test_cmd: Option<String>,
    pub baseline_commit: String,
    pub best_commit: String,
    pub baseline_median_ms: f64,
    pub best_median_ms: f64,
    pub baseline_peak_rss_kb: Option<u64>,
    pub best_peak_rss_kb: Option<u64>,
    pub cumulative_gain: f64,
    pub locked_files_count: usize,
    pub cheat_guard_ok: bool,
    pub cheat_violations: Vec<String>,
    pub modified_vs_best: Vec<String>,
    pub kept_count: usize,
    pub reverted_count: usize,
    pub pareto_frontier_ids: Vec<u32>,
    pub diff_stat_vs_baseline: String,
}

/// Returns live health, Cheat Guard status, progress, and diff summary of an active session.
pub fn session_status(path: Option<&str>) -> Result<SessionStatus, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let ledger = get_ledger(path)?;

    let violations = guard::check_locks(&root, &locks);
    let cheat_violations: Vec<String> = violations
        .iter()
        .map(|v| format!("{}: {}", v.path, v.reason))
        .collect();
    let modified_vs_best = git::changed_files_vs_ref(&root, REF_BEST)?;
    let diff_stat_vs_baseline = git::diff_stat_refs(&root, REF_BASELINE, REF_BEST);

    Ok(SessionStatus {
        repo_root: root.to_string_lossy().to_string(),
        metric: config.metric,
        bench_cmd: config.bench_cmd.clone(),
        test_cmd: config.test_cmd.clone(),
        baseline_commit: config.baseline_commit.clone(),
        best_commit: config.best_commit.clone(),
        baseline_median_ms: baseline.timing.median_ms,
        best_median_ms: config.best_median_ms,
        baseline_peak_rss_kb: baseline.peak_rss_kb,
        best_peak_rss_kb: config.best_peak_rss_kb,
        cumulative_gain: cumulative_gain(&config, &baseline),
        locked_files_count: locks.files.len(),
        cheat_guard_ok: cheat_violations.is_empty(),
        cheat_violations,
        modified_vs_best,
        kept_count: ledger.kept_count,
        reverted_count: ledger.reverted_count,
        pareto_frontier_ids: ledger.pareto_frontier_ids,
        diff_stat_vs_baseline,
    })
}

#[derive(Debug, Clone)]
pub struct CompareParams {
    pub path: Option<String>,
    pub cmd_a: String,
    pub cmd_b: String,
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
    pub heap_track: bool,
}

#[derive(Debug, Clone)]
pub struct CompareGitParams {
    pub path: Option<String>,
    pub git_a: String,
    pub git_b: Option<String>,
    pub bench_cmd: String,
    pub build_cmd: Option<String>,
    pub copy_files: Vec<String>,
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
    pub heap_track: bool,
}

/// Parses a `KEY=VAL` environment variable specification.
pub fn parse_env_pair(raw: &str) -> Result<(String, String), String> {
    let (key, val) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --env '{raw}': expected KEY=VALUE"))?;
    if key.is_empty() {
        return Err(format!("invalid --env '{raw}': key cannot be empty"));
    }
    Ok((key.to_string(), val.to_string()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparePairSample {
    pub pair: usize,
    pub order: String,
    pub value_a: f64,
    pub value_b: f64,
    pub ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareResult {
    pub cmd_a: String,
    pub cmd_b: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_cmd: Option<String>,
    pub metric: MetricTarget,
    pub verdict: stats::BenchVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub stats: ComparisonStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_stats: Option<ComparisonStats>,
    pub peak_rss_a_kb: Option<u64>,
    pub peak_rss_b_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heap_diff: Option<HeapDiff>,
    pub stdout_sha256_a: String,
    pub stdout_sha256_b: String,
    pub outputs_identical: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pair_samples: Vec<ComparePairSample>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

struct TempWorktreeGuard {
    root: PathBuf,
    worktree: PathBuf,
}

impl Drop for TempWorktreeGuard {
    fn drop(&mut self) {
        let _ = git::remove_shadow_worktree(&self.root, &self.worktree);
    }
}

fn copy_extra_files(root: &Path, dst_dir: &Path, rel_paths: &[String]) -> Result<(), String> {
    for rel in rel_paths {
        let raw_path = Path::new(rel);
        let norm = guard::normalize_rel_path(rel);
        let has_unsafe_component = raw_path.is_absolute()
            || raw_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
            || norm.is_empty()
            || norm.starts_with('/')
            || norm.split('/').any(|part| part == "..");
        if has_unsafe_component {
            return Err(format!(
                "--copy path '{rel}' must be relative to repository root without '..'"
            ));
        }
        let src = guard::resolve_target_path(root, &norm);
        if !src.is_file() {
            return Err(format!(
                "--copy file '{}' not found in {}",
                rel,
                root.display()
            ));
        }
        let dst = guard::resolve_target_path(dst_dir, &norm);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
        }
        fs::copy(&src, &dst).map_err(|e| {
            format!(
                "failed to copy '{}' to '{}': {e}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_interleaved_compare(
    dir_a: &Path,
    exec_a: &str,
    label_a: String,
    dir_b: &Path,
    exec_b: &str,
    label_b: String,
    bench_cmd: Option<String>,
    env_vars: &[(String, String)],
    metric: MetricTarget,
    max_rss_regression: Option<f64>,
    max_wall_regression: Option<f64>,
    pairs: usize,
    warmup: usize,
    min_speedup: f64,
    alpha: f64,
    pin_core: Option<usize>,
    check_output: bool,
    heap_track: bool,
) -> Result<CompareResult, String> {
    let min_speedup = validate_min_speedup(min_speedup)?;
    let alpha = validate_alpha(alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", max_wall_regression)?;
    let pairs = pairs.max(3);
    let require_rss = metric == MetricTarget::Rss
        || metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    let measure_pair_rss = require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    // Initial check + SHA-256 + Peak RSS measurement for both commands.
    let probe_a = runner::run_command_with_env(exec_a, dir_a, pin_core, true, env_vars)?;
    if probe_a.exit_code != 0 {
        return Err(format!(
            "command A ({label_a}) exited {}: {}",
            probe_a.exit_code,
            String::from_utf8_lossy(&probe_a.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    let probe_b = runner::run_command_with_env(exec_b, dir_b, pin_core, true, env_vars)?;
    if probe_b.exit_code != 0 {
        return Err(format!(
            "command B ({label_b}) exited {}: {}",
            probe_b.exit_code,
            String::from_utf8_lossy(&probe_b.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }

    let sha_a = crate::sha256::sha256_hex(&probe_a.stdout);
    let sha_b = crate::sha256::sha256_hex(&probe_b.stdout);
    let outputs_identical = sha_a == sha_b;
    if check_output && !outputs_identical {
        return Err(format!(
            "stdout SHA-256 mismatch: A={}.. vs B={}..",
            guard::hash_prefix(&sha_a, 16),
            guard::hash_prefix(&sha_b, 16)
        ));
    }

    for i in 0..warmup {
        let (out_a, out_b) = if i % 2 == 0 {
            let a = runner::run_command_with_env(exec_a, dir_a, pin_core, false, env_vars)?;
            let b = runner::run_command_with_env(exec_b, dir_b, pin_core, false, env_vars)?;
            (a, b)
        } else {
            let b = runner::run_command_with_env(exec_b, dir_b, pin_core, false, env_vars)?;
            let a = runner::run_command_with_env(exec_a, dir_a, pin_core, false, env_vars)?;
            (a, b)
        };
        if out_a.exit_code != 0 {
            return Err(format!(
                "command A ({label_a}) failed during warmup {} (exit {})",
                i + 1,
                out_a.exit_code
            ));
        }
        if out_b.exit_code != 0 {
            return Err(format!(
                "command B ({label_b}) failed during warmup {} (exit {})",
                i + 1,
                out_b.exit_code
            ));
        }
    }

    let mut wall_a = Vec::with_capacity(pairs);
    let mut wall_b = Vec::with_capacity(pairs);
    let mut pair_rss_a = Vec::with_capacity(pairs);
    let mut pair_rss_b = Vec::with_capacity(pairs);
    let mut pair_samples = Vec::with_capacity(pairs);
    let mut rss_a_samples = Vec::new();
    let mut rss_b_samples = Vec::new();
    if let Some(r) = probe_a.peak_rss_kb {
        rss_a_samples.push(r);
    }
    if let Some(r) = probe_b.peak_rss_kb {
        rss_b_samples.push(r);
    }

    for i in 0..pairs {
        let ab_first = i % 2 == 0;
        let (out_a, out_b) = if ab_first {
            let a =
                runner::run_command_with_env(exec_a, dir_a, pin_core, measure_pair_rss, env_vars)?;
            let b =
                runner::run_command_with_env(exec_b, dir_b, pin_core, measure_pair_rss, env_vars)?;
            (a, b)
        } else {
            let b =
                runner::run_command_with_env(exec_b, dir_b, pin_core, measure_pair_rss, env_vars)?;
            let a =
                runner::run_command_with_env(exec_a, dir_a, pin_core, measure_pair_rss, env_vars)?;
            (a, b)
        };
        if out_a.exit_code != 0 {
            return Err(format!("command A ({label_a}) failed on pair {}", i + 1));
        }
        if out_b.exit_code != 0 {
            return Err(format!("command B ({label_b}) failed on pair {}", i + 1));
        }
        wall_a.push(out_a.wall_ms);
        wall_b.push(out_b.wall_ms);
        if let Some(r) = out_a.peak_rss_kb {
            rss_a_samples.push(r);
        }
        if let Some(r) = out_b.peak_rss_kb {
            rss_b_samples.push(r);
        }
        if measure_pair_rss {
            if let (Some(ra), Some(rb)) = (out_a.peak_rss_kb, out_b.peak_rss_kb) {
                pair_rss_a.push(ra as f64);
                pair_rss_b.push(rb as f64);
            } else if require_rss {
                return Err("peak RSS measurement unavailable on this platform".to_string());
            }
        }
        let (va, vb) = match metric {
            MetricTarget::Wall | MetricTarget::Pareto => (out_a.wall_ms, out_b.wall_ms),
            MetricTarget::Rss => {
                let ra = out_a.peak_rss_kb.ok_or_else(|| {
                    "peak RSS measurement unavailable on this platform".to_string()
                })?;
                let rb = out_b.peak_rss_kb.ok_or_else(|| {
                    "peak RSS measurement unavailable on this platform".to_string()
                })?;
                (ra as f64, rb as f64)
            }
        };
        pair_samples.push(ComparePairSample {
            pair: i + 1,
            order: if ab_first {
                "AB".to_string()
            } else {
                "BA".to_string()
            },
            value_a: va,
            value_b: vb,
            ratio: if vb > 0.0 { va / vb } else { 0.0 },
        });
    }

    let wall_cmp = stats::compare_samples(&wall_a, &wall_b, min_speedup, alpha);
    let rss_cmp = if pair_rss_a.len() == pairs && pair_rss_b.len() == pairs {
        Some(stats::compare_samples(
            &pair_rss_a,
            &pair_rss_b,
            min_speedup,
            alpha,
        ))
    } else {
        None
    };
    let (cmp, secondary_stats, verdict, reason) = evaluate_joint_verdict(
        metric,
        wall_cmp,
        rss_cmp,
        max_rss_regression,
        max_wall_regression,
    )?;
    let mut warnings = collect_noise_warnings(&cmp, metric);
    let peak_rss_a_kb = median_u64(&rss_a_samples);
    let peak_rss_b_kb = median_u64(&rss_b_samples);

    let heap_diff = if heap_track {
        match (
            heaptrack::run_native_heaptrack_with_env(exec_a, dir_a, 24, env_vars),
            heaptrack::run_native_heaptrack_with_env(exec_b, dir_b, 24, env_vars),
        ) {
            (Ok(ht_a), Ok(ht_b)) => Some(heaptrack::diff_heap_summaries(&ht_a, &ht_b, 10)),
            (Err(e), _) => {
                warnings.push(format!("--heap-track skipped for A: {e}"));
                None
            }
            (_, Err(e)) => {
                warnings.push(format!("--heap-track skipped for B: {e}"));
                None
            }
        }
    } else {
        None
    };

    Ok(CompareResult {
        cmd_a: label_a,
        cmd_b: label_b,
        bench_cmd,
        metric,
        verdict,
        reason: Some(reason),
        stats: cmp,
        secondary_stats,
        peak_rss_a_kb,
        peak_rss_b_kb,
        heap_diff,
        stdout_sha256_a: sha_a,
        stdout_sha256_b: sha_b,
        outputs_identical,
        pair_samples,
        warnings,
    })
}

/// Standalone interleaved A/B comparison of any two shell commands (no `oa init` needed).
pub fn compare_commands(params: CompareParams) -> Result<CompareResult, String> {
    let cwd = match params.path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
    };
    run_interleaved_compare(
        &cwd,
        &params.cmd_a,
        params.cmd_a.clone(),
        &cwd,
        &params.cmd_b,
        params.cmd_b.clone(),
        None,
        &params.env_vars,
        params.metric,
        params.max_rss_regression,
        params.max_wall_regression,
        params.pairs,
        params.warmup,
        params.min_speedup,
        params.alpha,
        params.pin_core,
        params.check_output,
        params.heap_track,
    )
}

/// Zero-setup interleaved A/B comparison between two git revisions (or a git revision vs working tree).
pub fn compare_git_revs(params: CompareGitParams) -> Result<CompareResult, String> {
    let _ = validate_min_speedup(params.min_speedup)?;
    let _ = validate_alpha(params.alpha)?;
    let _ = validate_regression_guardrail("max_rss_regression", params.max_rss_regression)?;
    let _ = validate_regression_guardrail("max_wall_regression", params.max_wall_regression)?;
    let root = resolve_root(params.path.as_deref())?;
    let sha_a = git::resolve_rev(&root, &params.git_a)?;
    let seq = COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let wt_a = std::env::temp_dir().join(format!("oa-cmp-{pid}-{seq}-a"));
    git::ensure_shadow_worktree(&root, &wt_a, &sha_a)?;
    let _guard_a = TempWorktreeGuard {
        root: root.clone(),
        worktree: wt_a.clone(),
    };
    copy_extra_files(&root, &wt_a, &params.copy_files)?;

    let mut _guard_b = None;
    let (dir_b, label_b) = if let Some(ref rev_b) = params.git_b {
        let sha_b = git::resolve_rev(&root, rev_b)?;
        let wt_b = std::env::temp_dir().join(format!("oa-cmp-{pid}-{seq}-b"));
        git::ensure_shadow_worktree(&root, &wt_b, &sha_b)?;
        copy_extra_files(&root, &wt_b, &params.copy_files)?;
        let label = format!("{rev_b} ({})", guard::hash_prefix(&sha_b, 8));
        _guard_b = Some(TempWorktreeGuard {
            root: root.clone(),
            worktree: wt_b.clone(),
        });
        (wt_b, label)
    } else {
        (root.clone(), "working tree".to_string())
    };

    let label_a = format!("{} ({})", params.git_a, guard::hash_prefix(&sha_a, 8));

    if let Some(ref build_cmd) = params.build_cmd {
        let out_a = runner::run_command_with_env(build_cmd, &wt_a, None, false, &params.env_vars)?;
        if out_a.exit_code != 0 {
            return Err(format!(
                "build failed for {label_a} (exit {}): {}",
                out_a.exit_code,
                snippet_output(&out_a.stderr, 300)
            ));
        }
        let out_b = runner::run_command_with_env(build_cmd, &dir_b, None, false, &params.env_vars)?;
        if out_b.exit_code != 0 {
            return Err(format!(
                "build failed for {label_b} (exit {}): {}",
                out_b.exit_code,
                snippet_output(&out_b.stderr, 300)
            ));
        }
    }

    run_interleaved_compare(
        &wt_a,
        &params.bench_cmd,
        label_a,
        &dir_b,
        &params.bench_cmd,
        label_b,
        Some(params.bench_cmd.clone()),
        &params.env_vars,
        params.metric,
        params.max_rss_regression,
        params.max_wall_regression,
        params.pairs,
        params.warmup,
        params.min_speedup,
        params.alpha,
        params.pin_core,
        params.check_output,
        params.heap_track,
    )
}

/// Formats a standalone `oa compare` result as a GitHub-flavored Markdown table.
pub fn render_compare_markdown(res: &CompareResult) -> String {
    render_compare_markdown_with_footer(res, true)
}

/// Formats a standalone `oa compare` result as Markdown with an optional one-line attribution footer.
pub fn render_compare_markdown_with_footer(res: &CompareResult, include_footer: bool) -> String {
    let unit = res.metric.unit();
    let rss_row = match (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        (Some(a), Some(b)) if a > 0 => {
            let pct = ((b as f64 - a as f64) / a as f64) * 100.0;
            format!("| Peak RSS | {a} KiB | {b} KiB | {pct:+.1}% |\n")
        }
        _ => String::new(),
    };
    let eq_status = if res.outputs_identical {
        format!(
            "identical (`{}`)",
            guard::hash_prefix(&res.stdout_sha256_a, 16)
        )
    } else {
        format!(
            "differs (`{}` vs `{}`)",
            guard::hash_prefix(&res.stdout_sha256_a, 16),
            guard::hash_prefix(&res.stdout_sha256_b, 16)
        )
    };
    let (col_a, col_b, context_line) = if let Some(ref bcmd) = res.bench_cmd {
        (
            escape_md_table_cell(&res.cmd_a),
            escape_md_table_cell(&res.cmd_b),
            format!("Command: {}\n\n", format_md_code_span(bcmd, false)),
        )
    } else {
        (
            "Cmd A".to_string(),
            "Cmd B".to_string(),
            format!(
                "Cmd A: {}\nCmd B: {}\n\n",
                format_md_code_span(&res.cmd_a, false),
                format_md_code_span(&res.cmd_b, false)
            ),
        )
    };
    let mut out = format!(
        "### oa compare (`{:?}`)\n\n\
         {context_line}\
         | Metric | {col_a} | {col_b} | Result |\n\
         | --- | ---: | ---: | ---: |\n\
         | Median ({unit}) | {:.2} | {:.2} | **{:.2}x** |\n\
         | p95 / MAD ({unit}) | {:.2} / {:.2} | {:.2} / {:.2} | 95% CI [{:.2}x, {:.2}x] |\n\
         {rss_row}\
         | Output SHA-256 | `{}` | {} | n={} pairs, Mann-Whitney U `p = {:.4}` |\n",
        res.verdict,
        res.stats.baseline.median_ms,
        res.stats.candidate.median_ms,
        res.stats.paired_ratio_median,
        res.stats.baseline.p95_ms,
        res.stats.baseline.mad_ms,
        res.stats.candidate.p95_ms,
        res.stats.candidate.mad_ms,
        res.stats.ci95_low,
        res.stats.ci95_high,
        guard::hash_prefix(&res.stdout_sha256_a, 16),
        eq_status,
        res.stats.baseline.count,
        res.stats.mann_whitney_p,
    );
    if let Some(ref hd) = res.heap_diff {
        out.push_str(&format!(
            "\n#### Peak-Live Heap Diff (`--heap-track`)\n\n\
             Peak live: {:.1} KiB -> {:.1} KiB ({:+.1}%) | Total churn: {:.1} KiB -> {:.1} KiB ({:+.1}%)\n",
            hd.before_peak_live_kb,
            hd.after_peak_live_kb,
            hd.peak_live_delta_pct,
            hd.before_total_alloc_kb,
            hd.after_total_alloc_kb,
            hd.total_alloc_delta_pct,
        ));
        if !hd.sites.is_empty() {
            out.push_str(
                "\n| Allocation Site | Before (KiB) | After (KiB) | Delta |\n\
                 | --- | ---: | ---: | ---: |\n",
            );
            for s in hd.sites.iter().take(8) {
                out.push_str(&format!(
                    "| {} | {:.1} | {:.1} | {:+.1} KiB ({:+.1}%) |\n",
                    format_md_code_span(&s.site, true),
                    s.before_kb,
                    s.after_kb,
                    s.delta_kb,
                    s.delta_pct
                ));
            }
        }
    }
    if include_footer {
        out.push_str(
            "\n<sub>Measured with <a href=\"https://github.com/alexander-src/oa\">oa</a> \
             (interleaved A/B, Mann-Whitney U, SHA-256 output check).</sub>\n",
        );
    }
    out
}

/// Formats raw interleaved pair samples from `oa compare` as RFC 4180 CSV.
pub fn render_compare_csv(res: &CompareResult) -> String {
    let unit = res.metric.unit();
    let mut out = format!("pair,order,a_{unit},b_{unit},ratio\n");
    for s in &res.pair_samples {
        out.push_str(&format!(
            "{},{},{:.4},{:.4},{:.6}\n",
            s.pair, s.order, s.value_a, s.value_b, s.ratio
        ));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffReport {
    pub repo_root: String,
    pub baseline_commit: String,
    pub best_commit: String,
    pub changed_files: Vec<String>,
    pub diff_stat: String,
    pub patch: String,
}

/// Exports the clean unified diff between `refs/oa/baseline` and `refs/oa/best`.
pub fn export_diff(path: Option<&str>) -> Result<DiffReport, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let changed_files = git::diff_name_only_refs(&root, REF_BASELINE, REF_BEST);
    let diff_stat = git::diff_stat_refs(&root, REF_BASELINE, REF_BEST);
    let patch = git::diff_refs(&root, REF_BASELINE, REF_BEST)?;

    Ok(DiffReport {
        repo_root: root.to_string_lossy().to_string(),
        baseline_commit: config.baseline_commit,
        best_commit: config.best_commit,
        changed_files,
        diff_stat,
        patch,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanReport {
    pub repo_root: String,
    pub removed_worktrees: Vec<String>,
    pub removed_oa_dir: bool,
    pub deleted_refs: Vec<String>,
}

/// Removes `.oa/` shadow worktrees and session state (and optionally `refs/oa/*`) without touching working tree edits.
pub fn clean_session(path: Option<&str>, delete_refs: bool) -> Result<CleanReport, String> {
    let root = resolve_root(path)?;
    let oa_dir = root.join(OA_DIR);
    let worktrees_dir = oa_dir.join("worktrees");
    let mut removed_worktrees = Vec::new();

    if worktrees_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&worktrees_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && git::remove_shadow_worktree(&root, &p) {
                    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                        removed_worktrees.push(name.to_string());
                    }
                }
            }
        }
    }
    for name in ["baseline", "best"] {
        let p = worktrees_dir.join(name);
        if p.exists()
            && git::remove_shadow_worktree(&root, &p)
            && !removed_worktrees.iter().any(|x| x == name)
        {
            removed_worktrees.push(name.to_string());
        }
    }
    removed_worktrees.sort();

    let removed_oa_dir = if oa_dir.exists() {
        fs::remove_dir_all(&oa_dir)
            .map_err(|e| format!("failed to remove '{}': {e}", oa_dir.display()))?;
        true
    } else {
        false
    };

    let deleted_refs = if delete_refs {
        git::delete_oa_refs(&root)?
    } else {
        Vec::new()
    };

    Ok(CleanReport {
        repo_root: root.to_string_lossy().to_string(),
        removed_worktrees,
        removed_oa_dir,
        deleted_refs,
    })
}

fn median_u64(vals: &[u64]) -> Option<u64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_unstable();
    Some(s[s.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_compare_markdown_handles_short_and_empty_hashes_without_panic() {
        let stats = stats::compare_samples(&[10.0, 10.5, 10.2], &[5.0, 5.1, 4.9], 1.03, 0.05);
        let res = CompareResult {
            cmd_a: "cmd_a".to_string(),
            cmd_b: "cmd_b".to_string(),
            bench_cmd: None,
            metric: MetricTarget::Wall,
            verdict: stats::BenchVerdict::Faster,
            reason: None,
            stats,
            secondary_stats: None,
            peak_rss_a_kb: None,
            peak_rss_b_kb: None,
            heap_diff: None,
            stdout_sha256_a: "abc".to_string(),
            stdout_sha256_b: String::new(),
            outputs_identical: false,
            pair_samples: Vec::new(),
            warnings: Vec::new(),
        };

        let md = render_compare_markdown_with_footer(&res, false);
        assert!(md.contains("differs (`abc` vs ``)"));
        assert!(md.contains("| Output SHA-256 | `abc` |"));
    }

    #[test]
    fn copy_extra_files_rejects_parent_traversal_and_handles_backslash_rel_paths() {
        let seq = COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "oa_session_copy_test_{}_{}",
            std::process::id(),
            seq
        ));
        let src_dir = base.join("src");
        let dst_dir = base.join("dst");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("nested").join("fixture.txt"), "payload").unwrap();

        let err = copy_extra_files(&src_dir, &dst_dir, &[r"..\secret.txt".to_string()])
            .expect_err("backslash parent traversal must fail");
        assert!(err.contains("must be relative"));

        copy_extra_files(&src_dir, &dst_dir, &[r".\nested\fixture.txt".to_string()])
            .expect("backslash relative path should copy cleanly");
        assert_eq!(
            fs::read_to_string(dst_dir.join("nested").join("fixture.txt")).unwrap(),
            "payload"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn markdown_reports_escape_pipes_newlines_and_backticks() {
        let stats = stats::compare_samples(&[20.0, 20.5, 19.5], &[10.0, 10.2, 9.8], 1.03, 0.05);
        let cmp = CompareResult {
            cmd_a: "cat a | grep `foo`\nnext".to_string(),
            cmd_b: "rg `foo` | wc -l".to_string(),
            bench_cmd: Some("echo `a` | tr a b\n# heading".to_string()),
            metric: MetricTarget::Wall,
            verdict: stats::BenchVerdict::Faster,
            reason: None,
            stats,
            secondary_stats: None,
            peak_rss_a_kb: None,
            peak_rss_b_kb: None,
            heap_diff: Some(heaptrack::HeapDiff {
                before_peak_live_kb: 100.0,
                after_peak_live_kb: 40.0,
                peak_live_delta_pct: -60.0,
                before_total_alloc_kb: 200.0,
                after_total_alloc_kb: 80.0,
                total_alloc_delta_pct: -60.0,
                sites: vec![heaptrack::HeapSiteDelta {
                    site: "fn_a | `inner`\nline2".to_string(),
                    before_kb: 100.0,
                    after_kb: 40.0,
                    delta_kb: -60.0,
                    delta_pct: -60.0,
                }],
            }),
            stdout_sha256_a: "0123456789abcdef0123456789abcdef".to_string(),
            stdout_sha256_b: "0123456789abcdef0123456789abcdef".to_string(),
            outputs_identical: true,
            pair_samples: Vec::new(),
            warnings: Vec::new(),
        };
        let cmp_md = render_compare_markdown_with_footer(&cmp, false);
        assert!(cmp_md.contains("Command: ``echo `a` | tr a b # heading``"));
        assert!(cmp_md.contains(
            "| Metric | cat a \\| grep \\`foo\\` next | rg \\`foo\\` \\| wc -l | Result |"
        ));
        assert!(cmp_md.contains("| ``fn_a \\| `inner` line2`` |"));
        assert!(!cmp_md.contains("\n# heading"));
        assert_eq!(format_md_code_span("`wrapped`", false), "`` `wrapped` ``");

        let config = SessionConfig {
            version: "0.11.0".to_string(),
            created_at_unix: 0,
            host: runner::HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU\nModel".to_string(),
                logical_cpus: 4,
            },
            bench_cmd: "echo `hi` | wc\n-c".to_string(),
            test_cmd: Some("pytest `args`".to_string()),
            build_cmd: None,
            profile_cmd: "echo hi".to_string(),
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.01,
            warmup: 1,
            pairs: 3,
            pin_core: None,
            initial_head: "111111111111".to_string(),
            baseline_commit: "111111111111".to_string(),
            best_commit: "222222222222".to_string(),
            best_median_ms: 10.0,
            best_peak_rss_kb: None,
            best_cumulative_gain: Some(2.0),
            pre_session_ref: None,
        };
        let baseline = BaselineRecord {
            commit: "111111111111".to_string(),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "0123456789abcdef0123456789abcdef".to_string(),
                stdout_bytes: 3,
                stdout_preview: "ok".to_string(),
                output_file_hashes: std::collections::BTreeMap::new(),
            },
            timing: stats::summarize(&[20.0, 20.0, 20.0]),
            peak_rss_kb: None,
            test_passed: Some(true),
        };
        let ledger = LedgerResponse {
            repo_root: "/tmp/repo".to_string(),
            baseline_commit: "111111111111".to_string(),
            best_commit: "222222222222".to_string(),
            baseline_median_ms: 20.0,
            best_median_ms: 10.0,
            cumulative_speedup: 2.0,
            total_experiments: 1,
            kept_count: 1,
            reverted_count: 0,
            pareto_frontier_ids: vec![1],
            dead_ends: vec!["tried `pool` | broke\n## Injected".to_string()],
            entries: vec![LedgerEntry {
                id: 1,
                timestamp_unix: 0,
                action: "KEPT".to_string(),
                hypothesis: "replace `Vec::clone` | avoid alloc\n# Injected Heading".to_string(),
                dead_end: None,
                commit: Some("222222222222".to_string()),
                changed_files: vec!["src/a|b`c.rs".to_string()],
                verdict: "KEEP_RECOMMENDED".to_string(),
                speedup_vs_prev: Some(2.0),
                speedup_vs_baseline: Some(2.0),
                ci95_low: Some(1.9),
                ci95_high: Some(2.1),
                mann_whitney_p: Some(0.001),
                candidate_median_ms: Some(10.0),
                candidate_peak_rss_kb: None,
                stdout_sha256: None,
            }],
        };

        let report = render_markdown_report_from_parts("my`repo", &config, &baseline, &ledger);
        assert!(report.contains("- Repository: ``my`repo``"));
        assert!(report.contains("- Benchmark command: ``echo `hi` | wc -c``"));
        assert!(report.contains(
            "| 1 | KEPT | replace \\`Vec::clone\\` \\| avoid alloc # Injected Heading | ``src/a\\|b`c.rs`` |"
        ));
        assert!(report.contains("- tried \\`pool\\` \\| broke ## Injected\n"));
        assert!(!report.contains("\n# Injected Heading"));
        assert!(!report.contains("\n## Injected"));
    }

    #[test]
    fn validates_thresholds_and_guardrails_against_nan_inf_and_non_positive() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert!(validate_min_speedup(bad).is_err(), "min_speedup {bad}");
            assert!(validate_alpha(bad).is_err(), "alpha {bad}");
            assert!(
                validate_regression_guardrail("max_rss_regression", Some(bad)).is_err(),
                "guardrail {bad}"
            );
        }
        assert!(validate_alpha(1.0).is_err());
        assert!(validate_alpha(1.5).is_err());

        assert!((validate_min_speedup(0.5).unwrap() - 1.001).abs() < 1e-9);
        assert!((validate_min_speedup(1.10).unwrap() - 1.10).abs() < 1e-9);
        assert!((validate_alpha(0.00001).unwrap() - 0.0001).abs() < 1e-9);
        assert!((validate_alpha(0.5).unwrap() - 0.2).abs() < 1e-9);
        assert!((validate_alpha(0.05).unwrap() - 0.05).abs() < 1e-9);
        assert_eq!(
            validate_regression_guardrail("max_wall_regression", None).unwrap(),
            None
        );
        assert_eq!(
            validate_regression_guardrail("max_wall_regression", Some(1.05)).unwrap(),
            Some(1.05)
        );
    }

    #[test]
    fn timed_loops_reject_intermittent_crash_in_init_and_evaluate() {
        let base = std::env::temp_dir().join(format!(
            "oa_session_crash_{}_{}",
            std::process::id(),
            COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("create temp repo");

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&base)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["config", "user.name", "OA Test"]);
        run_git(&["config", "user.email", "oa-test@example.com"]);

        let py = if cfg!(windows) { "python" } else { "python3" };
        // Counter file outside git repo so working tree stays clean.
        let counter_path = std::env::temp_dir().join(format!(
            "oa_flaky_cnt_{}_{}.txt",
            std::process::id(),
            COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_file(&counter_path);

        let bench_script = format!(
            concat!(
                "import pathlib, sys\n",
                "p = pathlib.Path(r'{}')\n",
                "n = int(p.read_text()) if p.exists() else 0\n",
                "n += 1\n",
                "p.write_text(str(n))\n",
                "if n == 2:\n",
                "    sys.stderr.write('intermittent crash\\n')\n",
                "    sys.exit(7)\n",
                "print('ok')\n",
            ),
            counter_path.display()
        );
        fs::write(base.join("bench.py"), &bench_script).expect("write bench.py");
        run_git(&["add", "bench.py"]);
        run_git(&["commit", "-m", "init"]);

        // Invalid NaN min_speedup fails immediately before running anything.
        let nan_err = init_session(InitParams {
            path: Some(base.to_string_lossy().to_string()),
            bench_cmd: format!("{py} bench.py"),
            test_cmd: None,
            build_cmd: None,
            profile_cmd: None,
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            lock_files: Vec::new(),
            auto_lock_tests: false,
            equivalence: EquivalencePolicy::Exact,
            min_speedup: f64::NAN,
            alpha: 0.05,
            warmup: 0,
            pairs: 3,
            pin_core: None,
            allow_dirty: false,
        })
        .expect_err("NaN min_speedup must be rejected");
        assert!(nan_err.contains("invalid min_speedup"));

        // Run #1 (snapshot) succeeds, Run #2 (first timed sample) crashes with exit 7 -> init_session must fail!
        let crash_err = init_session(InitParams {
            path: Some(base.to_string_lossy().to_string()),
            bench_cmd: format!("{py} bench.py"),
            test_cmd: None,
            build_cmd: None,
            profile_cmd: None,
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            lock_files: Vec::new(),
            auto_lock_tests: false,
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.05,
            warmup: 0,
            pairs: 3,
            pin_core: None,
            allow_dirty: false,
        })
        .expect_err("intermittent crash during init timing samples must fail");
        assert!(
            crash_err.contains("timing sample") && crash_err.contains("exit 7"),
            "unexpected error: {crash_err}"
        );

        // Now switch bench.py to always succeed for init, then crash during evaluate_session timed pair.
        let _ = fs::remove_file(&counter_path);
        fs::write(base.join("bench.py"), "print('ok')\n").expect("write stable bench");
        run_git(&["add", "bench.py"]);
        run_git(&["commit", "-m", "stable bench"]);

        init_session(InitParams {
            path: Some(base.to_string_lossy().to_string()),
            bench_cmd: format!("{py} bench.py"),
            test_cmd: None,
            build_cmd: None,
            profile_cmd: None,
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            lock_files: Vec::new(),
            auto_lock_tests: false,
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.05,
            warmup: 0,
            pairs: 3,
            pin_core: None,
            allow_dirty: false,
        })
        .expect("clean init_session");

        // Candidate succeeds on equivalence check (#1), then crashes on pair #1 (#2).
        fs::write(base.join("bench.py"), &bench_script).expect("write flaky candidate");
        let eval_err = evaluate_session(EvaluateParams {
            path: Some(base.to_string_lossy().to_string()),
            compare_against: Some("best".to_string()),
            metric: None,
            max_rss_regression: None,
            max_wall_regression: None,
            pairs: Some(3),
            warmup: Some(0),
            min_speedup: None,
            alpha: None,
        })
        .expect_err("intermittent crash during evaluate timed pair must fail");
        assert!(
            eval_err.contains("candidate bench_cmd failed on pair") && eval_err.contains("exit 7"),
            "unexpected evaluate error: {eval_err}"
        );

        let _ = fs::remove_file(&counter_path);
        let _ = fs::remove_dir_all(&base);
    }
}
