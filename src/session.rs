use std::fmt::Write as FmtWrite;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) static COMPARE_WT_SEQ: AtomicU64 = AtomicU64::new(0);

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

pub(crate) fn resolve_root(path: Option<&str>) -> Result<PathBuf, String> {
    let target = path
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    git::repo_root(&target)
}

fn short_sha(sha: &str) -> &str {
    guard::hash_prefix(sha, 10)
}

pub(crate) fn snippet_output(bytes: &[u8], max_chars: usize) -> String {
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
    #[serde(default)]
    pub prepare_cmd: Option<String>,
    #[serde(default)]
    pub cleanup_cmd: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_cmd: Option<String>,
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

pub(crate) fn validate_min_speedup(v: f64) -> Result<f64, String> {
    if !v.is_finite() || v <= 0.0 {
        return Err(format!(
            "invalid min_speedup '{v}': must be a finite number > 0"
        ));
    }
    Ok(v.max(1.001))
}

pub(crate) fn validate_alpha(v: f64) -> Result<f64, String> {
    if !v.is_finite() || v <= 0.0 || v >= 1.0 {
        return Err(format!(
            "invalid alpha '{v}': must be a finite number in (0, 1)"
        ));
    }
    Ok(v.clamp(0.0001, 0.2))
}

pub(crate) fn validate_regression_guardrail(
    name: &str,
    v: Option<f64>,
) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(x) if !x.is_finite() || x <= 0.0 => {
            Err(format!("invalid {name} '{x}': must be a finite ratio > 0"))
        }
        Some(x) => Ok(Some(x)),
    }
}

/// Evaluates primary and paired secondary (wall + RSS) stats and applies regression guardrails.
pub(crate) fn evaluate_joint_verdict(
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
    let prepare_cmd = match params.prepare_cmd {
        Some(ref raw) => Some(runner::normalize_prepare_cmd(raw)?),
        None => None,
    };
    let cleanup_cmd = match params.cleanup_cmd {
        Some(ref raw) => Some(runner::normalize_cleanup_cmd(raw)?),
        None => None,
    };

    // Warmups + baseline output snapshot + baseline timing distribution.
    for i in 0..params.warmup {
        let out = runner::run_command_with_hooks(
            &params.bench_cmd,
            &root,
            params.pin_core,
            false,
            &[],
            prepare_cmd.as_deref(),
            cleanup_cmd.as_deref(),
        )?;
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
    runner::run_prepare_cmd(prepare_cmd.as_deref(), &root, &[])?;
    let snap_outcome = match runner::run_command(&params.bench_cmd, &root, params.pin_core, true) {
        Ok(out) => out,
        Err(e) => {
            let _ = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
            return Err(e);
        }
    };
    if snap_outcome.exit_code != 0 {
        let _ = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
        return Err(format!(
            "baseline bench_cmd failed (exit {}): {}",
            snap_outcome.exit_code,
            snippet_output(&snap_outcome.stderr, 300)
        ));
    }
    let output_snapshot =
        match guard::capture_snapshot(&snap_outcome, &root, &output_files, &params.equivalence) {
            Ok(s) => s,
            Err(e) => {
                let _ = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
                return Err(e);
            }
        };

    if let EquivalencePolicy::Oracle { ref command } = params.equivalence {
        let oracle_out = match runner::run_command(command, &root, None, false) {
            Ok(o) => o,
            Err(e) => {
                let _ = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
                return Err(e);
            }
        };
        if oracle_out.exit_code != 0 {
            let _ = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
            return Err(format!(
                "baseline oracle command failed (exit {}): {}",
                oracle_out.exit_code,
                snippet_output(&oracle_out.stderr, 300)
            ));
        }
    }
    runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[])?;

    let sample_count = params.pairs.clamp(3, 10);
    let mut times = Vec::with_capacity(sample_count);
    for i in 0..sample_count {
        let out = runner::run_command_with_hooks(
            &params.bench_cmd,
            &root,
            params.pin_core,
            false,
            &[],
            prepare_cmd.as_deref(),
            cleanup_cmd.as_deref(),
        )?;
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
    runner::run_prepare_cmd(prepare_cmd.as_deref(), &root, &[])?;
    let profile_res = profiler::run_profile(&profile_cmd, &root, "auto", 10);
    let profile_cleanup = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), &root, &[]);
    let profile = profile_res?;
    profile_cleanup?;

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
        prepare_cmd,
        cleanup_cmd,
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

    runner::run_prepare_cmd(config.prepare_cmd.as_deref(), &root, &[])?;
    let report_res = profiler::run_profile_with_options(
        &config.profile_cmd,
        &root,
        mode,
        top_k,
        params.heap_track,
    );
    let report_cleanup = runner::run_cleanup_cmd(config.cleanup_cmd.as_deref(), &root, &[]);
    let report = report_res?;
    report_cleanup?;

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
    runner::run_prepare_cmd(config.prepare_cmd.as_deref(), &root, &[])?;
    let cand_check = match runner::run_command(&config.bench_cmd, &root, config.pin_core, true) {
        Ok(out) => out,
        Err(e) => {
            let _ = runner::run_cleanup_cmd(config.cleanup_cmd.as_deref(), &root, &[]);
            return Err(e);
        }
    };
    let mut candidate_peak_rss_kb = cand_check.peak_rss_kb;
    let eq = match guard::verify_equivalence(
        &baseline.output_snapshot,
        &cand_check,
        &root,
        &config.output_files,
        &config.equivalence,
    ) {
        Ok(eq) => eq,
        Err(e) => {
            let _ = runner::run_cleanup_cmd(config.cleanup_cmd.as_deref(), &root, &[]);
            return Err(e);
        }
    };
    if !eq.passed {
        let _ = runner::run_cleanup_cmd(config.cleanup_cmd.as_deref(), &root, &[]);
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
    runner::run_cleanup_cmd(config.cleanup_cmd.as_deref(), &root, &[])?;

    // 5. Reference rusage capture + balanced interleaved warmups & measured A/B pairs.
    let ref_check = runner::run_command_with_hooks(
        &config.bench_cmd,
        &ref_wt,
        config.pin_core,
        true,
        &[],
        config.prepare_cmd.as_deref(),
        config.cleanup_cmd.as_deref(),
    )?;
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
            let r = runner::run_command_with_hooks(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                false,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            let c = runner::run_command_with_hooks(
                &config.bench_cmd,
                &root,
                config.pin_core,
                false,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            (r, c)
        } else {
            let c = runner::run_command_with_hooks(
                &config.bench_cmd,
                &root,
                config.pin_core,
                false,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            let r = runner::run_command_with_hooks(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                false,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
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
            let r = runner::run_command_with_hooks(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                measure_pair_rss,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            let c = runner::run_command_with_hooks(
                &config.bench_cmd,
                &root,
                config.pin_core,
                measure_pair_rss,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            (r, c)
        } else {
            let c = runner::run_command_with_hooks(
                &config.bench_cmd,
                &root,
                config.pin_core,
                measure_pair_rss,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
            )?;
            let r = runner::run_command_with_hooks(
                &config.bench_cmd,
                &ref_wt,
                config.pin_core,
                measure_pair_rss,
                &[],
                config.prepare_cmd.as_deref(),
                config.cleanup_cmd.as_deref(),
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
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("failed to read ledger.jsonl: {e}")),
    };
    let est_cap = file
        .metadata()
        .map(|m| (m.len() / 512).min(1_048_576) as usize)
        .unwrap_or(0);
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut entries = Vec::with_capacity(est_cap);
    let mut line = String::with_capacity(512);
    let mut idx = 0usize;
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("failed to read ledger.jsonl: {e}"))?;
        if n == 0 {
            break;
        }
        let t = line.trim();
        if !t.is_empty() {
            let item: LedgerEntry = serde_json::from_str(t)
                .map_err(|e| format!("failed to parse ledger.jsonl line {}: {e}", idx + 1))?;
            entries.push(item);
        }
        idx += 1;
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

#[derive(Clone, Copy, Default)]
struct MinTwoRss {
    best: Option<(u64, u32)>,
    second: Option<(u64, u32)>,
}

impl MinTwoRss {
    #[inline]
    fn insert(&mut self, rss: u64, id: u32) {
        match self.best {
            None => self.best = Some((rss, id)),
            Some((b_rss, b_id)) => {
                if b_id == id {
                    if rss < b_rss {
                        self.best = Some((rss, id));
                    }
                } else if rss < b_rss {
                    self.second = self.best;
                    self.best = Some((rss, id));
                } else if self.second.map_or(true, |(s_rss, _)| rss < s_rss) {
                    self.second = Some((rss, id));
                }
            }
        }
    }

    #[inline]
    fn min_excluding(&self, excluded_id: u32) -> Option<u64> {
        match self.best {
            Some((b_rss, b_id)) if b_id != excluded_id => Some(b_rss),
            _ => self.second.map(|(s_rss, _)| s_rss),
        }
    }
}

fn compute_pareto_frontier(entries: &[LedgerEntry]) -> Vec<u32> {
    // O(K log K) 2D Skyline sweep producing identical IDs in original ledger order.
    let mut points: Vec<(f64, u64, u32, usize)> = Vec::new();
    let mut kept_frontier: Vec<(usize, u32)> = Vec::new();

    for (orig_pos, e) in entries.iter().enumerate() {
        if e.action != "KEPT" {
            continue;
        }
        let Some(raw_ms) = e.candidate_median_ms else {
            continue;
        };
        if raw_ms.is_nan() {
            // NaN is never dominated under IEEE-754 ordering and dominates nothing.
            kept_frontier.push((orig_pos, e.id));
            continue;
        }
        // Canonicalize -0.0 to +0.0 so total_cmp agrees with IEEE-754 `==` and `<`.
        let ms = if raw_ms == 0.0 { 0.0 } else { raw_ms };
        let rss = e.candidate_peak_rss_kb.unwrap_or(u64::MAX);
        points.push((ms, rss, e.id, orig_pos));
    }

    points.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut prev_min = MinTwoRss::default();
    let mut i = 0usize;
    while i < points.len() {
        let group_ms = points[i].0;
        let mut j = i + 1;
        while j < points.len() && points[j].0 == group_ms {
            j += 1;
        }

        let mut group_min = MinTwoRss::default();
        for &(_, rss, id, _) in &points[i..j] {
            group_min.insert(rss, id);
        }

        for &(_, rss, id, orig_pos) in &points[i..j] {
            let dominated_by_prev = prev_min
                .min_excluding(id)
                .is_some_and(|min_rss| min_rss <= rss);
            let dominated_in_group = group_min
                .min_excluding(id)
                .is_some_and(|min_rss| min_rss < rss);
            if !dominated_by_prev && !dominated_in_group {
                kept_frontier.push((orig_pos, id));
            }
        }

        if let Some((rss, id)) = group_min.best {
            prev_min.insert(rss, id);
        }
        if let Some((rss, id)) = group_min.second {
            prev_min.insert(rss, id);
        }
        i = j;
    }

    kept_frontier.sort_unstable_by_key(|&(orig_pos, _)| orig_pos);
    kept_frontier.into_iter().map(|(_, id)| id).collect()
}

fn build_ledger_from_parts(
    root: &Path,
    config: &SessionConfig,
    baseline: &BaselineRecord,
    compute_pareto: bool,
    include_dead_ends: bool,
) -> Result<LedgerResponse, String> {
    let entries = read_ledger_entries(root)?;
    let mut kept_count = 0usize;
    let mut reverted_count = 0usize;
    let mut dead_ends = Vec::new();
    for e in &entries {
        if e.action == "KEPT" {
            kept_count += 1;
        } else if e.action == "REVERTED" {
            reverted_count += 1;
            if include_dead_ends {
                let why = e.dead_end.as_deref().unwrap_or("reverted");
                dead_ends.push(format!("#{} ({}): {}", e.id, e.hypothesis, why));
            }
        }
    }
    let pareto_frontier_ids = if compute_pareto {
        compute_pareto_frontier(&entries)
    } else {
        Vec::new()
    };
    let cumulative_speedup = cumulative_gain(config, baseline);

    Ok(LedgerResponse {
        repo_root: root.to_string_lossy().to_string(),
        baseline_commit: config.baseline_commit.clone(),
        best_commit: config.best_commit.clone(),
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

pub fn get_ledger(path: Option<&str>) -> Result<LedgerResponse, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    build_ledger_from_parts(&root, &config, &baseline, true, true)
}

/// Output format supported by `oa ledger` and `oa_ledger`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LedgerFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Csv,
}

impl LedgerFormat {
    /// Parses a CLI or MCP `--format` string for `oa ledger`.
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid --format '{other}' for ledger: expected text, json, md, markdown, or csv"
            )),
        }
    }
}

/// Decision filter for `oa ledger` and `oa_ledger`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LedgerDecision {
    #[default]
    All,
    Kept,
    Reverted,
}

impl LedgerDecision {
    /// Parses a CLI or MCP `--decision` string for `oa ledger`.
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "keep" | "kept" => Ok(Self::Kept),
            "revert" | "reverted" => Ok(Self::Reverted),
            other => Err(format!(
                "invalid --decision '{other}' for ledger: expected all, keep, or revert"
            )),
        }
    }
}

/// Query filters applied to an optimization experiment ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerQuery {
    pub decision: LedgerDecision,
    pub pareto_only: bool,
    pub limit: Option<usize>,
}

/// Filters `LedgerResponse` entries by decision, Pareto membership, and row cap while preserving
/// session-level baseline, best, and aggregate counts.
pub fn filter_ledger_response(res: &LedgerResponse, query: &LedgerQuery) -> LedgerResponse {
    if query.decision == LedgerDecision::All && !query.pareto_only && query.limit.is_none() {
        return res.clone();
    }
    let pareto_ids: std::collections::HashSet<u32> =
        res.pareto_frontier_ids.iter().copied().collect();
    let mut entries: Vec<LedgerEntry> = res
        .entries
        .iter()
        .filter(|e| match query.decision {
            LedgerDecision::All => true,
            LedgerDecision::Kept => e.action == "KEPT",
            LedgerDecision::Reverted => e.action == "REVERTED",
        })
        .filter(|e| !query.pareto_only || pareto_ids.contains(&e.id))
        .cloned()
        .collect();
    if let Some(lim) = query.limit {
        entries.truncate(lim);
    }
    let dead_ends = entries
        .iter()
        .filter(|e| e.action == "REVERTED")
        .map(|e| {
            let why = e.dead_end.as_deref().unwrap_or("reverted");
            format!("#{} ({}): {}", e.id, e.hypothesis, why)
        })
        .collect();
    LedgerResponse {
        repo_root: res.repo_root.clone(),
        baseline_commit: res.baseline_commit.clone(),
        best_commit: res.best_commit.clone(),
        baseline_median_ms: res.baseline_median_ms,
        best_median_ms: res.best_median_ms,
        cumulative_speedup: res.cumulative_speedup,
        total_experiments: res.total_experiments,
        kept_count: res.kept_count,
        reverted_count: res.reverted_count,
        entries,
        pareto_frontier_ids: res.pareto_frontier_ids.clone(),
        dead_ends,
    }
}

/// Renders an experiment ledger in concise human-readable text format.
pub fn render_ledger_text(res: &LedgerResponse) -> String {
    let mut out = String::with_capacity(256 + res.entries.len() * 80);
    let _ = writeln!(
        out,
        "oa ledger: {:.2} ms -> {:.2} ms ({:.2}x cumulative, {} kept / {} reverted)",
        res.baseline_median_ms,
        res.best_median_ms,
        res.cumulative_speedup,
        res.kept_count,
        res.reverted_count
    );
    for e in &res.entries {
        let _ = write!(out, "  #{:<2} {:<8} ", e.id, e.action);
        match e.speedup_vs_prev {
            Some(v) if v.is_finite() => {
                let _ = write!(out, "{v:>5.2}x");
            }
            _ => out.push_str("     -"),
        }
        let _ = writeln!(out, "  {}", e.hypothesis);
    }
    out
}

/// Renders an experiment ledger (including Pareto frontier markers and dead ends) as Markdown.
pub fn render_ledger_markdown(res: &LedgerResponse) -> String {
    let mut out = String::with_capacity(512 + res.entries.len() * 140);
    let pareto_ids: std::collections::HashSet<u32> =
        res.pareto_frontier_ids.iter().copied().collect();
    let _ = writeln!(out, "# oa Optimization Ledger\n");
    let _ = writeln!(
        out,
        "- Baseline -> Best: `{:.2} ms` -> `{:.2} ms` (`{:.2}x` cumulative)",
        res.baseline_median_ms, res.best_median_ms, res.cumulative_speedup
    );
    let _ = writeln!(
        out,
        "- Experiments: `{}` shown of `{}` total (`{}` kept, `{}` reverted)",
        res.entries.len(),
        res.total_experiments,
        res.kept_count,
        res.reverted_count
    );
    if res.pareto_frontier_ids.is_empty() {
        let _ = writeln!(out, "- Pareto frontier: none");
    } else {
        let ids: Vec<String> = res
            .pareto_frontier_ids
            .iter()
            .map(|id| format!("#{id}"))
            .collect();
        let _ = writeln!(out, "- Pareto frontier: `{}`", ids.join(", "));
    }
    let _ = writeln!(
        out,
        "\n| ID | Action | Verdict | Pareto | Speedup | Total Gain | Median (ms) | Peak RSS (KiB) | Files | Hypothesis |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | --- | ---: | ---: | ---: | ---: | --- | --- |"
    );
    for e in &res.entries {
        let pareto_mark = if pareto_ids.contains(&e.id) {
            "yes"
        } else {
            "-"
        };
        let step_gain = match e.speedup_vs_prev {
            Some(v) if v.is_finite() => format!("{v:.2}x"),
            _ => "-".to_string(),
        };
        let total_gain = match e.speedup_vs_baseline {
            Some(v) if v.is_finite() => format!("{v:.2}x"),
            _ => "-".to_string(),
        };
        let median = match e.candidate_median_ms {
            Some(v) if v.is_finite() => format!("{v:.2}"),
            _ => "-".to_string(),
        };
        let rss = e
            .candidate_peak_rss_kb
            .map(|kb| kb.to_string())
            .unwrap_or_else(|| "-".to_string());
        let _ = write!(
            out,
            "| #{} | {} | {} | {} | {} | {} | {} | {} | ",
            e.id,
            escape_md_table_cell(&e.action),
            escape_md_table_cell(&e.verdict),
            pareto_mark,
            step_gain,
            total_gain,
            median,
            rss,
        );
        write_md_files_code_span(&mut out, &e.changed_files);
        out.push_str(" | ");
        write_md_table_cell(&mut out, &e.hypothesis);
        out.push_str(" |\n");
    }
    if !res.dead_ends.is_empty() {
        let _ = writeln!(out, "\n## Ruled-Out Dead Ends\n");
        for d in &res.dead_ends {
            let _ = writeln!(out, "- {}", collapse_md_newlines(d));
        }
    }
    out
}

/// Renders an experiment ledger as strict RFC 4180 CSV with non-finite float guards.
pub fn render_ledger_csv(res: &LedgerResponse) -> String {
    let mut out = String::with_capacity(256 + res.entries.len() * 180);
    let pareto_ids: std::collections::HashSet<u32> =
        res.pareto_frontier_ids.iter().copied().collect();
    out.push_str(
        "id,timestamp_unix,action,verdict,pareto,speedup_vs_prev,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,candidate_median_ms,candidate_peak_rss_kb,commit,stdout_sha256,changed_files,hypothesis,dead_end\n",
    );
    for e in &res.entries {
        let _ = write!(out, "{},{},", e.id, e.timestamp_unix);
        write_csv_field(&mut out, &e.action);
        out.push(',');
        write_csv_field(&mut out, &e.verdict);
        let _ = write!(out, ",{},", pareto_ids.contains(&e.id));
        write_csv_opt_f64(&mut out, e.speedup_vs_prev, 4);
        out.push(',');
        write_csv_opt_f64(&mut out, e.speedup_vs_baseline, 4);
        out.push(',');
        write_csv_opt_f64(&mut out, e.ci95_low, 4);
        out.push(',');
        write_csv_opt_f64(&mut out, e.ci95_high, 4);
        out.push(',');
        write_csv_opt_f64(&mut out, e.mann_whitney_p, 6);
        out.push(',');
        write_csv_opt_f64(&mut out, e.candidate_median_ms, 4);
        out.push(',');
        if let Some(kb) = e.candidate_peak_rss_kb {
            let _ = write!(out, "{kb}");
        }
        out.push(',');
        if let Some(commit) = e.commit.as_deref() {
            write_csv_field(&mut out, commit);
        }
        out.push(',');
        if let Some(sha) = e.stdout_sha256.as_deref() {
            write_csv_field(&mut out, sha);
        }
        out.push(',');
        if !e.changed_files.is_empty() {
            write_csv_field(&mut out, &e.changed_files.join(";"));
        }
        out.push(',');
        write_csv_field(&mut out, &e.hypothesis);
        out.push(',');
        if let Some(dead) = e.dead_end.as_deref() {
            write_csv_field(&mut out, dead);
        }
        out.push('\n');
    }
    out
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

fn write_md_table_cell(out: &mut String, s: &str) {
    if !s.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'|' | b'`')) {
        out.push_str(s.trim_end());
        return;
    }
    let single_line = collapse_md_newlines(s);
    for ch in single_line.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '`' => out.push_str("\\`"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn escape_md_table_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_md_table_cell(&mut out, s);
    out
}

fn write_md_files_code_span(out: &mut String, files: &[String]) {
    if files.is_empty() {
        out.push_str("`-`");
        return;
    }
    let simple = files
        .iter()
        .all(|f| !f.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'|' | b'`')))
        && files
            .last()
            .is_some_and(|last| !last.is_empty() && !last.ends_with(char::is_whitespace));
    if simple {
        out.push('`');
        for (i, f) in files.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(f);
        }
        out.push('`');
    } else {
        out.push_str(&format_md_code_span(&files.join(", "), true));
    }
}

pub(crate) fn format_md_code_span(s: &str, in_table: bool) -> String {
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
    let est_cap = 1024 + ledger.entries.len() * 140 + ledger.dead_ends.len() * 80;
    let mut md = String::with_capacity(est_cap);
    md.push_str("# oa Optimization Report\n\n");
    let _ = writeln!(
        md,
        "- Repository: {}",
        format_md_code_span(repo_name, false)
    );
    let _ = writeln!(
        md,
        "- Host: {} ({}, {} CPUs)",
        format_md_code_span(&format!("{} {}", config.host.os, config.host.arch), false),
        collapse_md_newlines(&config.host.cpu_model),
        config.host.logical_cpus
    );
    let _ = writeln!(
        md,
        "- Benchmark command: {}",
        format_md_code_span(&config.bench_cmd, false)
    );
    if let Some(ref tc) = config.test_cmd {
        let _ = writeln!(md, "- Test command: {}", format_md_code_span(tc, false));
    }
    let _ = writeln!(
        md,
        "- Baseline commit: `{}` -> Best commit: `{}`",
        short_sha(&ledger.baseline_commit),
        short_sha(&ledger.best_commit)
    );
    let _ = writeln!(
        md,
        "- Output equivalence SHA-256: `{}` (exit {})\n",
        guard::hash_prefix(&baseline.output_snapshot.stdout_sha256, 16),
        baseline.output_snapshot.exit_code
    );

    md.push_str("## Summary\n\n");
    md.push_str("| Metric | Baseline | Best | Delta |\n");
    md.push_str("| --- | ---: | ---: | ---: |\n");
    if config.metric == MetricTarget::Wall {
        let _ = writeln!(
            md,
            "| Median wall time | {:.2} ms | {:.2} ms | **{:.2}x** |",
            ledger.baseline_median_ms, ledger.best_median_ms, ledger.cumulative_speedup
        );
    } else {
        let wall_ratio = if ledger.best_median_ms > 1e-9 {
            ledger.baseline_median_ms / ledger.best_median_ms
        } else {
            1.0
        };
        let _ = writeln!(
            md,
            "| Median wall time | {:.2} ms | {:.2} ms | {:.2}x |",
            ledger.baseline_median_ms, ledger.best_median_ms, wall_ratio
        );
    }
    if let (Some(b_rss), Some(best_rss)) = (baseline.peak_rss_kb, config.best_peak_rss_kb) {
        let delta_pct = if b_rss > 0 {
            ((best_rss as f64 - b_rss as f64) / b_rss as f64) * 100.0
        } else {
            0.0
        };
        if config.metric == MetricTarget::Rss && best_rss > 0 {
            let ratio = b_rss as f64 / best_rss as f64;
            let _ = writeln!(
                md,
                "| Peak RSS | {} KiB | {} KiB | **{:.2}x** ({:+.1}%) |",
                b_rss, best_rss, ratio, delta_pct
            );
        } else {
            let _ = writeln!(
                md,
                "| Peak RSS | {} KiB | {} KiB | {:+.1}% |",
                b_rss, best_rss, delta_pct
            );
        }
    }
    let _ = writeln!(
        md,
        "| Experiments | 0 | {} ({} kept, {} reverted) | Pareto IDs: {:?} |\n",
        ledger.total_experiments,
        ledger.kept_count,
        ledger.reverted_count,
        ledger.pareto_frontier_ids
    );

    md.push_str("## Experiment Ledger\n\n");
    if ledger.entries.is_empty() {
        md.push_str("No experiments recorded yet.\n\n");
    } else {
        let (gain_col, med_col) = match config.metric {
            MetricTarget::Wall | MetricTarget::Pareto => ("Speedup", "Median ms"),
            MetricTarget::Rss => ("Reduction", "Median KiB"),
        };
        let _ = writeln!(
            md,
            "| # | Status | Hypothesis | Files | {gain_col} | 95% CI | p-value | {med_col} |"
        );
        md.push_str("| ---: | --- | --- | --- | ---: | --- | ---: | ---: |\n");
        for e in &ledger.entries {
            let _ = write!(md, "| {} | ", e.id);
            write_md_table_cell(&mut md, &e.action);
            md.push_str(" | ");
            write_md_table_cell(&mut md, &e.hypothesis);
            md.push_str(" | ");
            write_md_files_code_span(&mut md, &e.changed_files);
            md.push_str(" | ");
            match e.speedup_vs_prev {
                Some(v) => {
                    let _ = write!(md, "{v:.2}x");
                }
                None => md.push('-'),
            }
            md.push_str(" | ");
            match (e.ci95_low, e.ci95_high) {
                (Some(lo), Some(hi)) => {
                    let _ = write!(md, "[{lo:.2}x, {hi:.2}x]");
                }
                _ => md.push('-'),
            }
            md.push_str(" | ");
            match e.mann_whitney_p {
                Some(v) => {
                    let _ = write!(md, "{v:.4}");
                }
                None => md.push('-'),
            }
            md.push_str(" | ");
            match e.candidate_median_ms {
                Some(v) => {
                    let _ = write!(md, "{v:.2}");
                }
                None => md.push('-'),
            }
            md.push_str(" |\n");
        }
        md.push('\n');
    }

    if !ledger.dead_ends.is_empty() {
        md.push_str("## Dead Ends Ruled Out\n\n");
        for d in &ledger.dead_ends {
            md.push_str("- ");
            write_md_table_cell(&mut md, d);
            md.push('\n');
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
    let ledger = build_ledger_from_parts(&root, &config, &baseline, true, true)?;
    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");
    Ok(render_markdown_report_from_parts(
        repo_name, &config, &baseline, &ledger,
    ))
}

pub(crate) fn build_session_svg_data(
    repo_name: &str,
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
    locked_files: usize,
) -> crate::svg::SvgChartData {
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

    // The SVG bar chart displays at most the last 6 kept steps; avoid cloning earlier entries.
    let mut last_kept: Vec<&LedgerEntry> = ledger
        .entries
        .iter()
        .rev()
        .filter(|e| e.action == "KEPT")
        .take(6)
        .collect();
    last_kept.reverse();

    let mut steps = Vec::with_capacity(last_kept.len());
    for e in last_kept {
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

    crate::svg::SvgChartData {
        repo_name: repo_name.to_string(),
        metric: config.metric,
        baseline_value,
        best_value,
        cumulative_gain: ledger.cumulative_speedup,
        rss_before_kb: baseline.peak_rss_kb,
        rss_after_kb: config.best_peak_rss_kb,
        sha256_prefix: guard::hash_prefix(&baseline.output_snapshot.stdout_sha256, 16).to_string(),
        locked_files,
        kept_count: ledger.kept_count,
        reverted_count: ledger.reverted_count,
        steps,
    }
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
    let ledger = build_ledger_from_parts(&root, &config, &baseline, false, false)?;

    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");

    let data = build_session_svg_data(repo_name, &config, &baseline, &ledger, locks.files.len());
    Ok(crate::svg::render_session_svg(&data, theme))
}

/// Renders a self-contained dark or light HTML report of the current optimization session.
pub fn render_html_report(
    path: Option<&str>,
    theme: crate::svg::SvgTheme,
) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let ledger = build_ledger_from_parts(&root, &config, &baseline, true, true)?;

    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");

    Ok(crate::html::render_session_html(
        repo_name,
        &config,
        &baseline,
        &ledger,
        locks.files.len(),
        theme,
    ))
}

fn write_csv_field(out: &mut String, s: &str) {
    if !s.bytes().any(|b| matches!(b, b',' | b'"' | b'\n' | b'\r')) {
        out.push_str(s);
        return;
    }
    out.push('"');
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            if last < i {
                out.push_str(&s[last..i]);
            }
            out.push_str("\"\"");
            last = i + 1;
        }
    }
    if last < bytes.len() {
        out.push_str(&s[last..]);
    }
    out.push('"');
}

/// Quotes a single field according to RFC 4180 CSV rules (escapes `"`, `,`, `\n`, `\r`).
pub fn escape_csv_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_csv_field(&mut out, s);
    out
}

fn write_csv_opt_f64(out: &mut String, val: Option<f64>, decimals: usize) {
    if let Some(v) = val {
        if v.is_finite() {
            let _ = write!(out, "{v:.decimals$}");
        }
    }
}

fn sanitize_sarif_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

/// Renders an optimization session ledger (baseline + all recorded runs) as RFC 4180 CSV.
pub fn render_session_csv(
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
) -> String {
    let mut out = String::with_capacity(256 + ledger.entries.len() * 140);
    out.push_str(
        "id,label,commit,wall_median_ms,wall_iqr_ms,peak_rss_kb,wall_speedup,rss_delta_pct,p_value,verdict,equivalent,stdout_sha256\n",
    );

    out.push_str("0,baseline,");
    write_csv_field(&mut out, &ledger.baseline_commit);
    out.push(',');
    write_csv_opt_f64(&mut out, Some(ledger.baseline_median_ms), 4);
    out.push(',');
    write_csv_opt_f64(&mut out, Some(baseline.timing.iqr_ms), 4);
    out.push(',');
    if let Some(kb) = baseline.peak_rss_kb {
        let _ = write!(out, "{kb}");
    }
    out.push_str(",1.0000,");
    if baseline.peak_rss_kb.is_some() {
        out.push_str("0.00");
    }
    out.push_str(",1.000000,BASELINE,true,");
    write_csv_field(&mut out, &baseline.output_snapshot.stdout_sha256);
    out.push('\n');

    let is_rss_metric = config.metric == MetricTarget::Rss;
    for e in &ledger.entries {
        let _ = write!(out, "{},", e.id);
        write_csv_field(&mut out, &e.hypothesis);
        out.push(',');
        if let Some(commit) = e.commit.as_deref() {
            write_csv_field(&mut out, commit);
        }
        out.push(',');
        if !is_rss_metric {
            write_csv_opt_f64(&mut out, e.candidate_median_ms, 4);
        }
        out.push_str(",,");
        if let Some(kb) = e.candidate_peak_rss_kb {
            let _ = write!(out, "{kb}");
        }
        out.push(',');
        write_csv_opt_f64(&mut out, e.speedup_vs_baseline.or(e.speedup_vs_prev), 4);
        out.push(',');
        if let (Some(b), Some(c)) = (baseline.peak_rss_kb, e.candidate_peak_rss_kb) {
            if b > 0 {
                let pct = ((c as f64 - b as f64) / b as f64) * 100.0;
                write_csv_opt_f64(&mut out, Some(pct), 2);
            }
        }
        out.push(',');
        write_csv_opt_f64(&mut out, e.mann_whitney_p, 6);
        out.push(',');
        write_csv_field(&mut out, &e.verdict);
        out.push(',');
        let equiv = if e.verdict.eq_ignore_ascii_case("equivalencefail")
            || e.verdict.eq_ignore_ascii_case("equivalence_fail")
        {
            "false"
        } else if e.stdout_sha256.is_some() || e.action == "KEPT" {
            "true"
        } else {
            ""
        };
        out.push_str(equiv);
        out.push(',');
        if let Some(sha) = e.stdout_sha256.as_deref() {
            write_csv_field(&mut out, sha);
        }
        out.push('\n');
    }

    out
}

/// Renders the active optimization session ledger as RFC 4180 CSV (`oa report --format csv`).
pub fn render_csv_report(path: Option<&str>) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let ledger = build_ledger_from_parts(&root, &config, &baseline, false, false)?;
    Ok(render_session_csv(&config, &baseline, &ledger))
}

fn sarif_rules_json() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "OA001",
            "name": "WallTimeRegression",
            "shortDescription": {
                "text": "Statistically significant wall-time performance regression"
            },
            "fullDescription": {
                "text": "Interleaved A/B benchmarking detected a statistically significant wall-time regression exceeding configured thresholds."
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
            "fullDescription": {
                "text": "Candidate peak resident set size (RSS) regressed beyond the configured memory threshold or guardrail."
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["performance", "memory", "regression"] }
        },
        {
            "id": "OA003",
            "name": "EquivalenceMismatch",
            "shortDescription": {
                "text": "Behavioral equivalence check failed (stdout or output file SHA-256 mismatch)"
            },
            "fullDescription": {
                "text": "Candidate output diverged from the verified reference baseline under SHA-256 or oracle equivalence checking."
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["correctness", "equivalence"] }
        },
        {
            "id": "OA004",
            "name": "CheatGuardViolation",
            "shortDescription": {
                "text": "Cheat Guard detected modification or deletion of a locked test or benchmark file"
            },
            "fullDescription": {
                "text": "One or more protected test, benchmark, or oracle files locked by Cheat Guard were modified or deleted."
            },
            "defaultConfiguration": { "level": "error" },
            "properties": { "tags": ["integrity", "cheat-guard"] }
        }
    ])
}

fn sarif_result_entry(
    rule_id: &str,
    level: &str,
    message: &str,
    artifact_uri: &str,
    properties: serde_json::Value,
) -> serde_json::Value {
    let uri = if artifact_uri.trim().is_empty() {
        "."
    } else {
        artifact_uri
    };
    serde_json::json!({
        "ruleId": rule_id,
        "level": level,
        "message": { "text": message },
        "locations": [
            {
                "physicalLocation": {
                    "artifactLocation": { "uri": uri }
                }
            }
        ],
        "properties": properties
    })
}

fn build_sarif_envelope(results: Vec<serde_json::Value>) -> String {
    let doc = serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [
            {
                "tool": {
                    "driver": {
                        "name": "oa",
                        "informationUri": "https://github.com/alexander-src/oa",
                        "version": env!("CARGO_PKG_VERSION"),
                        "rules": sarif_rules_json()
                    }
                },
                "results": results
            }
        ]
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

fn append_eval_sarif_results(
    results: &mut Vec<serde_json::Value>,
    ev: &EvalRecord,
    baseline_sha256: Option<&str>,
    reported_tamper_paths: &mut std::collections::BTreeSet<String>,
    include_build_and_test_failures: bool,
) {
    let primary_uri = ev.changed_files.first().map(String::as_str).unwrap_or(".");
    match ev.verdict {
        EvalVerdict::CheatBlocked => {
            if ev.tamper_violations.is_empty() && reported_tamper_paths.is_empty() {
                results.push(sarif_result_entry(
                    "OA004",
                    "error",
                    &ev.reason,
                    primary_uri,
                    serde_json::json!({ "verdict": "CHEAT_BLOCKED" }),
                ));
            } else {
                for v in &ev.tamper_violations {
                    if reported_tamper_paths.insert(v.path.clone()) {
                        results.push(sarif_result_entry(
                            "OA004",
                            "error",
                            &format!("Cheat Guard violation on '{}': {}", v.path, v.reason),
                            &v.path,
                            serde_json::json!({
                                "path": v.path,
                                "reason": v.reason
                            }),
                        ));
                    }
                }
            }
        }
        EvalVerdict::BuildFail | EvalVerdict::TestsFail if include_build_and_test_failures => {
            let verdict_label = match ev.verdict {
                EvalVerdict::BuildFail => "BUILD_FAIL",
                EvalVerdict::TestsFail => "TESTS_FAIL",
                _ => "FAIL",
            };
            results.push(sarif_result_entry(
                "OA004",
                "error",
                &ev.reason,
                primary_uri,
                serde_json::json!({
                    "verdict": verdict_label,
                    "changed_files": ev.changed_files,
                }),
            ));
        }
        EvalVerdict::EquivalenceFail => {
            let details = ev
                .equivalence
                .as_ref()
                .map(|e| e.details.as_str())
                .unwrap_or(&ev.reason);
            let mut props = serde_json::json!({
                "verdict": "EQUIVALENCE_FAIL",
                "changed_files": ev.changed_files,
            });
            if let Some(sha) = baseline_sha256 {
                props["baseline_sha256"] =
                    serde_json::Value::String(guard::hash_prefix(sha, 16).to_string());
            }
            results.push(sarif_result_entry(
                "OA003",
                "error",
                &format!("Equivalence gate failed: {details}"),
                primary_uri,
                props,
            ));
        }
        EvalVerdict::RegressionReject => {
            let reason_lower = ev.reason.to_ascii_lowercase();
            let is_rss = ev.metric == MetricTarget::Rss
                || reason_lower.contains("rss")
                || ev
                    .secondary_stats
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
            let is_wall = (ev.metric == MetricTarget::Wall
                && !reason_lower.starts_with("rss guardrail rejected"))
                || (ev.metric == MetricTarget::Rss && reason_lower.contains("wall guardrail"))
                || (ev.metric == MetricTarget::Pareto
                    && (reason_lower.contains("wall")
                        || ev
                            .stats
                            .as_ref()
                            .map(|s| s.verdict == BenchVerdict::Slower)
                            .unwrap_or(false)));

            let stats_props = ev.stats.as_ref().map(|st| {
                serde_json::json!({
                    "paired_ratio_median": sanitize_sarif_f64(st.paired_ratio_median, 1.0),
                    "ci95_low": sanitize_sarif_f64(st.ci95_low, 1.0),
                    "ci95_high": sanitize_sarif_f64(st.ci95_high, 1.0),
                    "mann_whitney_p": sanitize_sarif_f64(st.mann_whitney_p, 1.0),
                    "baseline_median": sanitize_sarif_f64(st.baseline.median_ms, 0.0),
                    "candidate_median": sanitize_sarif_f64(st.candidate.median_ms, 0.0),
                    "changed_files": ev.changed_files,
                })
            });
            if is_wall || !is_rss {
                results.push(sarif_result_entry(
                    "OA001",
                    "error",
                    &ev.reason,
                    primary_uri,
                    stats_props.clone().unwrap_or_else(|| serde_json::json!({})),
                ));
            }
            if is_rss {
                results.push(sarif_result_entry(
                    "OA002",
                    "error",
                    &ev.reason,
                    primary_uri,
                    serde_json::json!({
                        "reference_peak_rss_kb": ev.reference_peak_rss_kb,
                        "candidate_peak_rss_kb": ev.candidate_peak_rss_kb,
                        "changed_files": ev.changed_files,
                    }),
                ));
            }
        }
        _ => {}
    }
}

/// Renders active session findings (Cheat Guard locks, equivalence failures, wall/RSS regressions) as SARIF 2.1.0 JSON.
pub fn render_session_sarif(
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
    violations: &[TamperViolation],
    last_eval: Option<&EvalRecord>,
) -> String {
    let mut results = Vec::new();
    let mut reported_tamper_paths = std::collections::BTreeSet::new();

    for v in violations {
        reported_tamper_paths.insert(v.path.clone());
        results.push(sarif_result_entry(
            "OA004",
            "error",
            &format!("Cheat Guard violation on '{}': {}", v.path, v.reason),
            &v.path,
            serde_json::json!({
                "path": v.path,
                "reason": v.reason
            }),
        ));
    }

    if let Some(ev) = last_eval {
        append_eval_sarif_results(
            &mut results,
            ev,
            Some(&baseline.output_snapshot.stdout_sha256),
            &mut reported_tamper_paths,
            false,
        );
    } else if config.metric == MetricTarget::Wall
        && ledger.baseline_median_ms > 1e-9
        && ledger.best_median_ms > ledger.baseline_median_ms * 1.05
    {
        let ratio = sanitize_sarif_f64(ledger.baseline_median_ms / ledger.best_median_ms, 1.0);
        results.push(sarif_result_entry(
            "OA001",
            "warning",
            &format!(
                "Best session median ({:.2} ms) is slower than baseline ({:.2} ms, {:.2}x)",
                ledger.best_median_ms, ledger.baseline_median_ms, ratio
            ),
            ".",
            serde_json::json!({
                "baseline_median_ms": sanitize_sarif_f64(ledger.baseline_median_ms, 0.0),
                "best_median_ms": sanitize_sarif_f64(ledger.best_median_ms, 0.0),
                "ratio": ratio,
            }),
        ));
    }

    build_sarif_envelope(results)
}

/// Renders active session findings as SARIF 2.1.0 JSON (`oa report --format sarif`).
pub fn render_sarif_report(path: Option<&str>) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let ledger = build_ledger_from_parts(&root, &config, &baseline, false, false)?;
    let violations = guard::check_locks(&root, &locks);
    let last_eval: Option<EvalRecord> = read_json(&oa_path(&root, "last_eval.json")).ok();
    Ok(render_session_sarif(
        &config,
        &baseline,
        &ledger,
        &violations,
        last_eval.as_ref(),
    ))
}

/// Renders active session findings and ledger experiments as JUnit XML (`oa report --format junit`).
pub fn render_junit_report(path: Option<&str>) -> Result<String, String> {
    let root = resolve_root(path)?;
    let config: SessionConfig = read_json(&oa_path(&root, "config.json"))?;
    let baseline: BaselineRecord = read_json(&oa_path(&root, "baseline.json"))?;
    let locks: FileLocks = read_json(&oa_path(&root, "locks.json"))?;
    let ledger = build_ledger_from_parts(&root, &config, &baseline, false, false)?;
    let violations = guard::check_locks(&root, &locks);
    let last_eval: Option<EvalRecord> = read_json(&oa_path(&root, "last_eval.json")).ok();
    Ok(crate::junit::render_session_junit(
        &config,
        &baseline,
        &ledger,
        &violations,
        last_eval.as_ref(),
    ))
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

/// Output format for `oa verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyFormat {
    Text,
    Json,
    Markdown,
    Csv,
    Sarif,
    Junit,
}

impl VerifyFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "sarif" => Ok(Self::Sarif),
            "junit" => Ok(Self::Junit),
            other => Err(format!(
                "invalid --format '{other}' for verify: expected text, json, md, markdown, csv, sarif, or junit"
            )),
        }
    }
}

fn verify_verdict_label(v: EvalVerdict) -> &'static str {
    match v {
        EvalVerdict::KeepRecommended => "KEEP_RECOMMENDED",
        EvalVerdict::NoiseReject => "NOISE_REJECT",
        EvalVerdict::RegressionReject => "REGRESSION_REJECT",
        EvalVerdict::EquivalenceFail => "EQUIVALENCE_FAIL",
        EvalVerdict::TestsFail => "TESTS_FAIL",
        EvalVerdict::BuildFail => "BUILD_FAIL",
        EvalVerdict::CheatBlocked => "CHEAT_BLOCKED",
    }
}

fn verify_metric_label(m: MetricTarget) -> &'static str {
    match m {
        MetricTarget::Wall => "wall",
        MetricTarget::Rss => "rss",
        MetricTarget::Pareto => "pareto",
    }
}

/// Renders an `oa verify` report in compact human-readable text.
pub fn render_verify_text(rep: &VerifyReport) -> String {
    let mut out = String::with_capacity(rep.badge.len() + 128);
    let _ = writeln!(out, "{}", rep.badge);
    for w in &rep.evaluation.warnings {
        let _ = writeln!(out, "Warning: {w}");
    }
    out
}

/// Renders an `oa verify` report as paste-ready GitHub Markdown with attribution footer.
pub fn render_verify_markdown(rep: &VerifyReport) -> String {
    render_verify_markdown_with_footer(rep, true)
}

/// Renders an `oa verify` report as GitHub Markdown with an optional one-line attribution footer.
pub fn render_verify_markdown_with_footer(rep: &VerifyReport, include_footer: bool) -> String {
    let ev = &rep.evaluation;
    let status = if rep.passed { "VERIFIED" } else { "FAILED" };
    let unit = ev.metric.unit();
    let mut out = String::with_capacity(768);
    let _ = writeln!(out, "### oa verify (`{status}`)\n");
    let _ = writeln!(out, "Badge: {}\n", format_md_code_span(&rep.badge, false));
    let _ = writeln!(
        out,
        "- Verdict: `{}` (metric `{}` vs `{}` `{}`)",
        verify_verdict_label(ev.verdict),
        verify_metric_label(ev.metric),
        ev.compare_against,
        guard::hash_prefix(&ev.reference_commit, 10)
    );
    let guard_state = if rep.cheat_guard_ok {
        "OK"
    } else {
        "VIOLATION"
    };
    let _ = writeln!(
        out,
        "- Cheat Guard: `{guard_state}` ({} locked file(s))",
        rep.locked_files_count
    );
    let _ = write!(out, "- Changed files: ");
    write_md_files_code_span(&mut out, &ev.changed_files);
    out.push('\n');

    let _ = writeln!(
        out,
        "\n| Metric | Baseline | HEAD | Result |\n| --- | ---: | ---: | ---: |"
    );
    if let Some(ref st) = ev.stats {
        let _ = writeln!(
            out,
            "| Median ({unit}) | {:.2} | {:.2} | **{:.2}x** |",
            st.baseline.median_ms, st.candidate.median_ms, st.paired_ratio_median
        );
        let _ = writeln!(
            out,
            "| p95 / MAD ({unit}) | {:.2} / {:.2} | {:.2} / {:.2} | 95% CI [{:.2}x, {:.2}x], p = {:.4} |",
            st.baseline.p95_ms,
            st.baseline.mad_ms,
            st.candidate.p95_ms,
            st.candidate.mad_ms,
            st.ci95_low,
            st.ci95_high,
            st.mann_whitney_p
        );
    }
    if let Some(ref sec) = ev.secondary_stats {
        let sec_unit = if ev.metric == MetricTarget::Rss {
            "ms"
        } else {
            "KiB"
        };
        let _ = writeln!(
            out,
            "| Secondary median ({sec_unit}) | {:.2} | {:.2} | {:.2}x (p = {:.4}) |",
            sec.baseline.median_ms,
            sec.candidate.median_ms,
            sec.paired_ratio_median,
            sec.mann_whitney_p
        );
    }
    if let (Some(r), Some(c)) = (ev.reference_peak_rss_kb, ev.candidate_peak_rss_kb) {
        let pct_str = if r > 0 {
            let pct = ((c as f64 - r as f64) / r as f64) * 100.0;
            format!("{pct:+.1}%")
        } else {
            "n/a".to_string()
        };
        let _ = writeln!(out, "| Peak RSS | {r} KiB | {c} KiB | {pct_str} |");
    }
    let eq_cell = match ev.equivalence {
        Some(ref eq) => {
            let state = if eq.passed { "identical" } else { "mismatch" };
            format!(
                "{state} ({})",
                format_md_code_span(&collapse_md_newlines(&eq.details), true)
            )
        }
        None => "not run".to_string(),
    };
    let _ = writeln!(out, "| Equivalence | - | - | {eq_cell} |");

    if !rep.passed {
        let _ = writeln!(out, "\nReason: {}", collapse_md_newlines(&ev.reason));
    }
    if !ev.tamper_violations.is_empty() {
        let _ = writeln!(out, "\n#### Cheat Guard Violations\n");
        for v in &ev.tamper_violations {
            let _ = writeln!(
                out,
                "- {}: {}",
                format_md_code_span(&v.path, false),
                collapse_md_newlines(&v.reason)
            );
        }
    }
    if !ev.warnings.is_empty() {
        let _ = writeln!(out, "\n#### Warnings\n");
        for w in &ev.warnings {
            let _ = writeln!(out, "- {}", collapse_md_newlines(w));
        }
    }
    if include_footer {
        out.push_str(
            "\n<sub>Verified with <a href=\"https://github.com/alexander-src/oa\">oa</a> \
             (Cheat Guard, interleaved A/B, Mann-Whitney U, SHA-256 output check).</sub>\n",
        );
    }
    out
}

/// Renders an `oa verify` report as strict RFC 4180 CSV.
pub fn render_verify_csv(rep: &VerifyReport) -> String {
    let ev = &rep.evaluation;
    let wall_stats = if ev.metric == MetricTarget::Rss {
        ev.secondary_stats.as_ref()
    } else {
        ev.stats.as_ref()
    };
    let rss_delta_pct = match (ev.reference_peak_rss_kb, ev.candidate_peak_rss_kb) {
        (Some(r), Some(c)) if r > 0 => Some(((c as f64 - r as f64) / r as f64) * 100.0),
        _ => None,
    };
    let mut out = String::with_capacity(384);
    out.push_str(
        "passed,verdict,metric,reference_commit,speedup_vs_baseline,baseline_median_ms,candidate_median_ms,ci95_low,ci95_high,mann_whitney_p,reference_peak_rss_kb,candidate_peak_rss_kb,rss_delta_pct,equivalence_passed,locked_files_count,cheat_guard_ok,tamper_violations,changed_files,reason\n",
    );
    let _ = write!(out, "{},", rep.passed);
    out.push_str(verify_verdict_label(ev.verdict));
    out.push(',');
    out.push_str(verify_metric_label(ev.metric));
    out.push(',');
    write_csv_field(&mut out, &ev.reference_commit);
    out.push(',');
    write_csv_opt_f64(
        &mut out,
        ev.speedup_vs_baseline
            .or_else(|| ev.stats.as_ref().map(|s| s.paired_ratio_median)),
        4,
    );
    out.push(',');
    write_csv_opt_f64(&mut out, wall_stats.map(|s| s.baseline.median_ms), 4);
    out.push(',');
    write_csv_opt_f64(&mut out, wall_stats.map(|s| s.candidate.median_ms), 4);
    out.push(',');
    write_csv_opt_f64(&mut out, ev.stats.as_ref().map(|s| s.ci95_low), 4);
    out.push(',');
    write_csv_opt_f64(&mut out, ev.stats.as_ref().map(|s| s.ci95_high), 4);
    out.push(',');
    write_csv_opt_f64(&mut out, ev.stats.as_ref().map(|s| s.mann_whitney_p), 6);
    out.push(',');
    if let Some(kb) = ev.reference_peak_rss_kb {
        let _ = write!(out, "{kb}");
    }
    out.push(',');
    if let Some(kb) = ev.candidate_peak_rss_kb {
        let _ = write!(out, "{kb}");
    }
    out.push(',');
    write_csv_opt_f64(&mut out, rss_delta_pct, 2);
    out.push(',');
    if let Some(ref eq) = ev.equivalence {
        let _ = write!(out, "{}", eq.passed);
    }
    out.push(',');
    let _ = write!(
        out,
        "{},{},{},",
        rep.locked_files_count,
        rep.cheat_guard_ok,
        ev.tamper_violations.len()
    );
    write_csv_field(&mut out, &ev.changed_files.join(";"));
    out.push(',');
    write_csv_field(&mut out, &ev.reason);
    out.push('\n');
    out
}

/// Renders an `oa verify` report as SARIF 2.1.0 JSON.
pub fn render_verify_sarif(rep: &VerifyReport) -> String {
    let mut results = Vec::new();
    let mut reported_tamper_paths = std::collections::BTreeSet::new();
    let ev = &rep.evaluation;
    append_eval_sarif_results(&mut results, ev, None, &mut reported_tamper_paths, true);
    if !rep.passed && results.is_empty() {
        let primary_uri = ev.changed_files.first().map(String::as_str).unwrap_or(".");
        results.push(sarif_result_entry(
            "OA001",
            "error",
            &ev.reason,
            primary_uri,
            serde_json::json!({
                "verdict": verify_verdict_label(ev.verdict),
                "changed_files": ev.changed_files,
            }),
        ));
    }
    build_sarif_envelope(results)
}

pub(crate) fn collect_noise_warnings(cmp: &ComparisonStats, metric: MetricTarget) -> Vec<String> {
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
    let ledger = build_ledger_from_parts(&root, &config, &baseline, true, false)?;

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
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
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
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_warnings: Vec<String>,
}

pub(crate) struct TempWorktreeGuard {
    pub(crate) root: PathBuf,
    pub(crate) worktree: PathBuf,
}

impl Drop for TempWorktreeGuard {
    fn drop(&mut self) {
        let _ = git::remove_shadow_worktree(&self.root, &self.worktree);
    }
}

pub(crate) fn copy_extra_files(
    root: &Path,
    dst_dir: &Path,
    rel_paths: &[String],
) -> Result<(), String> {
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
    git_sha_a: Option<String>,
    dir_b: &Path,
    exec_b: &str,
    label_b: String,
    bench_cmd: Option<String>,
    prepare_cmd: Option<&str>,
    cleanup_cmd: Option<&str>,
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
) -> Result<
    (
        CompareResult,
        crate::trend::BenchmarkSnapshot,
        crate::trend::BenchmarkSnapshot,
    ),
    String,
> {
    let min_speedup = validate_min_speedup(min_speedup)?;
    let alpha = validate_alpha(alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", max_wall_regression)?;
    let prepare_cmd = match prepare_cmd {
        Some(raw) => Some(runner::normalize_prepare_cmd(raw)?),
        None => None,
    };
    let cleanup_cmd = match cleanup_cmd {
        Some(raw) => Some(runner::normalize_cleanup_cmd(raw)?),
        None => None,
    };
    let pairs = pairs.max(3);
    let require_rss = metric == MetricTarget::Rss
        || metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    let measure_pair_rss = require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    // Initial check + SHA-256 + Peak RSS measurement for both commands.
    let probe_a = runner::run_command_with_hooks(
        exec_a,
        dir_a,
        pin_core,
        true,
        env_vars,
        prepare_cmd.as_deref(),
        cleanup_cmd.as_deref(),
    )?;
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
    let probe_b = runner::run_command_with_hooks(
        exec_b,
        dir_b,
        pin_core,
        true,
        env_vars,
        prepare_cmd.as_deref(),
        cleanup_cmd.as_deref(),
    )?;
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
            let a = runner::run_command_with_hooks(
                exec_a,
                dir_a,
                pin_core,
                false,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            let b = runner::run_command_with_hooks(
                exec_b,
                dir_b,
                pin_core,
                false,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            (a, b)
        } else {
            let b = runner::run_command_with_hooks(
                exec_b,
                dir_b,
                pin_core,
                false,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            let a = runner::run_command_with_hooks(
                exec_a,
                dir_a,
                pin_core,
                false,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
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
            let a = runner::run_command_with_hooks(
                exec_a,
                dir_a,
                pin_core,
                measure_pair_rss,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            let b = runner::run_command_with_hooks(
                exec_b,
                dir_b,
                pin_core,
                measure_pair_rss,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            (a, b)
        } else {
            let b = runner::run_command_with_hooks(
                exec_b,
                dir_b,
                pin_core,
                measure_pair_rss,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            let a = runner::run_command_with_hooks(
                exec_a,
                dir_a,
                pin_core,
                measure_pair_rss,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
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
        let ht_a =
            runner::run_prepare_cmd(prepare_cmd.as_deref(), dir_a, env_vars).and_then(|()| {
                let res = heaptrack::run_native_heaptrack_with_env(exec_a, dir_a, 24, env_vars);
                let clean = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), dir_a, env_vars);
                let val = res?;
                clean?;
                Ok(val)
            });
        let ht_b =
            runner::run_prepare_cmd(prepare_cmd.as_deref(), dir_b, env_vars).and_then(|()| {
                let res = heaptrack::run_native_heaptrack_with_env(exec_b, dir_b, 24, env_vars);
                let clean = runner::run_cleanup_cmd(cleanup_cmd.as_deref(), dir_b, env_vars);
                let val = res?;
                clean?;
                Ok(val)
            });
        match (ht_a, ht_b) {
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

    let snap_rss: Vec<u64> = if !pair_rss_a.is_empty() {
        pair_rss_a.iter().map(|&v| v.round() as u64).collect()
    } else {
        rss_a_samples.clone()
    };
    let snap_rss_b: Vec<u64> = if !pair_rss_b.is_empty() {
        pair_rss_b.iter().map(|&v| v.round() as u64).collect()
    } else {
        rss_b_samples.clone()
    };
    let host_info = runner::collect_host_info();
    let baseline_snapshot = crate::trend::BenchmarkSnapshot::from_samples(
        label_a.clone(),
        exec_a.to_string(),
        git_sha_a.or_else(|| git::head_sha(dir_a).ok()),
        host_info.clone(),
        wall_a,
        snap_rss,
        Some(sha_a.clone()),
    )?;
    let candidate_snapshot = crate::trend::BenchmarkSnapshot::from_samples(
        label_b.clone(),
        exec_b.to_string(),
        git::head_sha(dir_b).ok(),
        host_info,
        wall_b,
        snap_rss_b,
        Some(sha_b.clone()),
    )?;

    Ok((
        CompareResult {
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
            env_warnings: baseline_snapshot.env_warnings.clone(),
        },
        baseline_snapshot,
        candidate_snapshot,
    ))
}

/// Standalone interleaved A/B comparison of any two shell commands (no `oa init` needed).
pub fn compare_commands(params: CompareParams) -> Result<CompareResult, String> {
    compare_commands_with_snapshot(params).map(|(res, _)| res)
}

/// Runs `compare_commands` and also returns a portable `BenchmarkSnapshot` of baseline command A.
pub fn compare_commands_with_snapshot(
    params: CompareParams,
) -> Result<(CompareResult, crate::trend::BenchmarkSnapshot), String> {
    let cwd = match params.path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
    };
    let (res, base_snap, _cand_snap) = run_interleaved_compare(
        &cwd,
        &params.cmd_a,
        params.cmd_a.clone(),
        None,
        &cwd,
        &params.cmd_b,
        params.cmd_b.clone(),
        None,
        params.prepare_cmd.as_deref(),
        params.cleanup_cmd.as_deref(),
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
    )?;
    Ok((res, base_snap))
}

/// Runs `compare_commands` and returns the portable `BenchmarkSnapshot` of candidate command B.
pub(crate) fn compare_commands_with_candidate_snapshot(
    params: CompareParams,
    candidate_label: String,
) -> Result<(CompareResult, crate::trend::BenchmarkSnapshot), String> {
    let cwd = match params.path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
    };
    let (res, _base_snap, mut cand_snap) = run_interleaved_compare(
        &cwd,
        &params.cmd_a,
        params.cmd_a.clone(),
        None,
        &cwd,
        &params.cmd_b,
        params.cmd_b.clone(),
        None,
        params.prepare_cmd.as_deref(),
        params.cleanup_cmd.as_deref(),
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
    )?;
    if !candidate_label.trim().is_empty() {
        cand_snap.label = candidate_label;
    }
    Ok((res, cand_snap))
}

/// Zero-setup interleaved A/B comparison between two git revisions (or a git revision vs working tree).
pub fn compare_git_revs(params: CompareGitParams) -> Result<CompareResult, String> {
    compare_git_revs_with_snapshot(params).map(|(res, _)| res)
}

/// Runs `compare_git_revs` and also returns a portable `BenchmarkSnapshot` of baseline revision A.
pub fn compare_git_revs_with_snapshot(
    params: CompareGitParams,
) -> Result<(CompareResult, crate::trend::BenchmarkSnapshot), String> {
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

    let (res, base_snap, _cand_snap) = run_interleaved_compare(
        &wt_a,
        &params.bench_cmd,
        label_a,
        Some(sha_a),
        &dir_b,
        &params.bench_cmd,
        label_b,
        Some(params.bench_cmd.clone()),
        params.prepare_cmd.as_deref(),
        params.cleanup_cmd.as_deref(),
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
    )?;
    Ok((res, base_snap))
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
    let mut out = String::with_capacity(64 + res.pair_samples.len() * 48);
    let _ = writeln!(out, "pair,order,a_{unit},b_{unit},ratio");
    for s in &res.pair_samples {
        let _ = write!(out, "{},", s.pair);
        write_csv_field(&mut out, &s.order);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(s.value_a), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(s.value_b), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(s.ratio), 6);
        out.push('\n');
    }
    out
}

/// Parameters for a standalone multi-candidate interleaved matrix comparison.
#[derive(Debug, Clone)]
pub struct CompareMatrixParams {
    pub path: Option<String>,
    pub commands: Vec<String>,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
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

/// Parameters for comparing multiple git revisions in a balanced round-robin matrix.
#[derive(Debug, Clone)]
pub struct CompareGitMatrixParams {
    pub path: Option<String>,
    pub git_refs: Vec<String>,
    pub bench_cmd: String,
    pub build_cmd: Option<String>,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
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
}

/// Per-candidate result in a multi-candidate matrix comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixCandidateResult {
    pub index: usize,
    pub rank: usize,
    pub label: String,
    pub is_baseline: bool,
    pub verdict: stats::BenchVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub summary: SampleSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vs_baseline: Option<ComparisonStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_vs_baseline: Option<ComparisonStats>,
    pub speedup_vs_baseline: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub mann_whitney_p: f64,
    pub median_wall_ms: f64,
    pub peak_rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_delta_pct: Option<f64>,
    pub stdout_sha256: String,
    pub matches_baseline_output: bool,
}

/// One balanced round-robin round in a multi-candidate matrix run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixRoundSample {
    pub round: usize,
    pub order: Vec<usize>,
    pub values: Vec<f64>,
}

/// Result of a multi-candidate interleaved matrix comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareMatrixResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_cmd: Option<String>,
    pub metric: MetricTarget,
    pub host: HostInfo,
    pub baseline_label: String,
    pub baseline_stdout_sha256: String,
    pub rounds: usize,
    pub warmup: usize,
    pub all_outputs_identical: bool,
    pub fastest_label: String,
    pub candidates: Vec<MatrixCandidateResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub round_samples: Vec<MatrixRoundSample>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_warnings: Vec<String>,
}

/// Returns the cyclic round-robin execution order for `round` across `count` candidates.
///
/// Rotating `[0, 1, 2]`, `[1, 2, 0]`, `[2, 0, 1]`, ... places every candidate equally
/// in each position across a full cycle to cancel linear host drift.
pub fn matrix_round_order(count: usize, round: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let offset = round % count;
    (0..count).map(|i| (offset + i) % count).collect()
}

fn finite_sort_key(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        f64::INFINITY
    }
}

fn finite_ratio_desc_key(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

/// Sorts matrix candidates fastest-to-slowest according to `metric` and assigns 1-based ranks.
pub fn rank_matrix_candidates(candidates: &mut [MatrixCandidateResult], metric: MetricTarget) {
    candidates.sort_by(|a, b| match metric {
        MetricTarget::Wall | MetricTarget::Rss => finite_sort_key(a.summary.median_ms)
            .total_cmp(&finite_sort_key(b.summary.median_ms))
            .then_with(|| {
                finite_ratio_desc_key(b.speedup_vs_baseline)
                    .total_cmp(&finite_ratio_desc_key(a.speedup_vs_baseline))
            })
            .then_with(|| {
                a.peak_rss_kb
                    .unwrap_or(u64::MAX)
                    .cmp(&b.peak_rss_kb.unwrap_or(u64::MAX))
            })
            .then_with(|| a.index.cmp(&b.index)),
        MetricTarget::Pareto => {
            let a_slower = !a.is_baseline && a.verdict == BenchVerdict::Slower;
            let b_slower = !b.is_baseline && b.verdict == BenchVerdict::Slower;
            a_slower
                .cmp(&b_slower)
                .then_with(|| {
                    finite_sort_key(a.median_wall_ms).total_cmp(&finite_sort_key(b.median_wall_ms))
                })
                .then_with(|| {
                    a.peak_rss_kb
                        .unwrap_or(u64::MAX)
                        .cmp(&b.peak_rss_kb.unwrap_or(u64::MAX))
                })
                .then_with(|| a.index.cmp(&b.index))
        }
    });
    for (pos, cand) in candidates.iter_mut().enumerate() {
        cand.rank = pos + 1;
    }
}

struct MatrixExecEntry {
    dir: PathBuf,
    exec: String,
    label: String,
}

#[allow(clippy::too_many_arguments)]
fn run_interleaved_matrix(
    entries: &[MatrixExecEntry],
    bench_cmd: Option<String>,
    prepare_cmd: Option<&str>,
    cleanup_cmd: Option<&str>,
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
) -> Result<CompareMatrixResult, String> {
    if entries.len() < 2 {
        return Err("matrix comparison requires at least 2 candidates".to_string());
    }
    let min_speedup = validate_min_speedup(min_speedup)?;
    let alpha = validate_alpha(alpha)?;
    let max_rss_regression =
        validate_regression_guardrail("max_rss_regression", max_rss_regression)?;
    let max_wall_regression =
        validate_regression_guardrail("max_wall_regression", max_wall_regression)?;
    let prepare_cmd = match prepare_cmd {
        Some(raw) => Some(runner::normalize_prepare_cmd(raw)?),
        None => None,
    };
    let cleanup_cmd = match cleanup_cmd {
        Some(raw) => Some(runner::normalize_cleanup_cmd(raw)?),
        None => None,
    };
    let rounds = pairs.max(3);
    let count = entries.len();
    let require_rss = metric == MetricTarget::Rss
        || metric == MetricTarget::Pareto
        || max_rss_regression.is_some();
    let measure_round_rss = require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    let mut shas = Vec::with_capacity(count);
    let mut rss_all_samples: Vec<Vec<u64>> = vec![Vec::new(); count];

    // Initial probe for exit status, stdout SHA-256, and peak RSS capability.
    for (idx, entry) in entries.iter().enumerate() {
        let probe = runner::run_command_with_hooks(
            &entry.exec,
            &entry.dir,
            pin_core,
            true,
            env_vars,
            prepare_cmd.as_deref(),
            cleanup_cmd.as_deref(),
        )?;
        if probe.exit_code != 0 {
            return Err(format!(
                "candidate {} ({}) exited {}: {}",
                idx + 1,
                entry.label,
                probe.exit_code,
                snippet_output(&probe.stderr, 300)
            ));
        }
        if require_rss && probe.peak_rss_kb.is_none() {
            return Err(
                "metric 'rss'/'pareto' or --max-rss-regression requires peak RSS measurement (/usr/bin/time or python3 on Linux/macOS; python Win32 K32GetProcessMemoryInfo on Windows)"
                    .to_string(),
            );
        }
        if let Some(kb) = probe.peak_rss_kb {
            rss_all_samples[idx].push(kb);
        }
        shas.push(crate::sha256::sha256_hex(&probe.stdout));
    }

    let baseline_sha = shas[0].clone();
    let matches_baseline: Vec<bool> = shas.iter().map(|s| s == &baseline_sha).collect();
    let all_outputs_identical = matches_baseline.iter().all(|&m| m);
    if check_output && !all_outputs_identical {
        if let Some((idx, sha)) = shas
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, s)| *s != &baseline_sha)
        {
            return Err(format!(
                "stdout SHA-256 mismatch: baseline ({})={}.. vs candidate {} ({})={}..",
                entries[0].label,
                guard::hash_prefix(&baseline_sha, 16),
                idx + 1,
                entries[idx].label,
                guard::hash_prefix(sha, 16)
            ));
        }
    }

    // Balanced round-robin warmups.
    for w in 0..warmup {
        for idx in matrix_round_order(count, w) {
            let entry = &entries[idx];
            let out = runner::run_command_with_hooks(
                &entry.exec,
                &entry.dir,
                pin_core,
                false,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            if out.exit_code != 0 {
                return Err(format!(
                    "candidate {} ({}) failed during warmup {} (exit {})",
                    idx + 1,
                    entry.label,
                    w + 1,
                    out.exit_code
                ));
            }
        }
    }

    let mut wall_samples: Vec<Vec<f64>> = vec![Vec::with_capacity(rounds); count];
    let mut round_rss_samples: Vec<Vec<f64>> = vec![Vec::with_capacity(rounds); count];
    let mut round_samples = Vec::with_capacity(rounds);

    // Balanced cyclic round-robin timed rounds.
    for r in 0..rounds {
        let order = matrix_round_order(count, r);
        let mut round_values = vec![0.0; count];
        for &idx in &order {
            let entry = &entries[idx];
            let out = runner::run_command_with_hooks(
                &entry.exec,
                &entry.dir,
                pin_core,
                measure_round_rss,
                env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            if out.exit_code != 0 {
                return Err(format!(
                    "candidate {} ({}) failed on round {} (exit {})",
                    idx + 1,
                    entry.label,
                    r + 1,
                    out.exit_code
                ));
            }
            wall_samples[idx].push(out.wall_ms);
            if let Some(kb) = out.peak_rss_kb {
                rss_all_samples[idx].push(kb);
            }
            if measure_round_rss {
                if let Some(kb) = out.peak_rss_kb {
                    round_rss_samples[idx].push(kb as f64);
                } else if require_rss {
                    return Err("peak RSS measurement unavailable on this platform".to_string());
                }
            }
            let primary_val = match metric {
                MetricTarget::Wall | MetricTarget::Pareto => out.wall_ms,
                MetricTarget::Rss => out.peak_rss_kb.ok_or_else(|| {
                    "peak RSS measurement unavailable on this platform".to_string()
                })? as f64,
            };
            round_values[idx] = primary_val;
        }
        round_samples.push(MatrixRoundSample {
            round: r + 1,
            order,
            values: round_values,
        });
    }

    let base_wall_summary = stats::summarize(&wall_samples[0]);
    let base_rss_summary =
        (round_rss_samples[0].len() == rounds).then(|| stats::summarize(&round_rss_samples[0]));
    let base_primary_summary = if metric == MetricTarget::Rss {
        base_rss_summary
            .clone()
            .unwrap_or_else(|| base_wall_summary.clone())
    } else {
        base_wall_summary.clone()
    };
    let baseline_peak_rss_kb = median_u64(&rss_all_samples[0]);

    let mut warnings = Vec::new();
    if metric == MetricTarget::Wall && base_wall_summary.median_ms < 15.0 {
        warnings.push(format!(
            "baseline median is {:.2} ms (<15 ms); process spawn overhead may dilute ratios (increase inner workload iterations for cleaner signal)",
            base_wall_summary.median_ms
        ));
    }
    if base_primary_summary.cv_pct > 8.0 {
        warnings.push(format!(
            "elevated run-to-run variance on baseline '{}' (CV {:.1}%); consider --pin-core or more --pairs",
            entries[0].label, base_primary_summary.cv_pct
        ));
    }

    let mut candidates = Vec::with_capacity(count);
    candidates.push(MatrixCandidateResult {
        index: 0,
        rank: 1,
        label: entries[0].label.clone(),
        is_baseline: true,
        verdict: BenchVerdict::Noise,
        reason: Some("reference baseline".to_string()),
        summary: base_primary_summary,
        vs_baseline: None,
        secondary_vs_baseline: None,
        speedup_vs_baseline: 1.0,
        ci95_low: 1.0,
        ci95_high: 1.0,
        mann_whitney_p: 1.0,
        median_wall_ms: base_wall_summary.median_ms,
        peak_rss_kb: baseline_peak_rss_kb,
        rss_delta_pct: baseline_peak_rss_kb.map(|_| 0.0),
        stdout_sha256: baseline_sha.clone(),
        matches_baseline_output: true,
    });

    for idx in 1..count {
        let wall_cmp =
            stats::compare_samples(&wall_samples[0], &wall_samples[idx], min_speedup, alpha);
        let rss_cmp =
            if round_rss_samples[0].len() == rounds && round_rss_samples[idx].len() == rounds {
                Some(stats::compare_samples(
                    &round_rss_samples[0],
                    &round_rss_samples[idx],
                    min_speedup,
                    alpha,
                ))
            } else {
                None
            };
        let (primary_cmp, secondary_cmp, verdict, reason) = evaluate_joint_verdict(
            metric,
            wall_cmp,
            rss_cmp,
            max_rss_regression,
            max_wall_regression,
        )?;
        let median_wall_ms = if metric == MetricTarget::Rss {
            secondary_cmp
                .as_ref()
                .map(|s| s.candidate.median_ms)
                .unwrap_or_else(|| stats::summarize(&wall_samples[idx]).median_ms)
        } else {
            primary_cmp.candidate.median_ms
        };
        let peak_rss_kb = median_u64(&rss_all_samples[idx]);
        let rss_delta_pct = match (baseline_peak_rss_kb, peak_rss_kb) {
            (Some(b), Some(c)) if b > 0 => Some(((c as f64 - b as f64) / b as f64) * 100.0),
            _ => None,
        };
        if primary_cmp.candidate.cv_pct > 8.0 {
            warnings.push(format!(
                "elevated run-to-run variance on '{}' (CV {:.1}%); consider --pin-core or more --pairs",
                entries[idx].label, primary_cmp.candidate.cv_pct
            ));
        }

        let summary = primary_cmp.candidate.clone();
        let speedup_vs_baseline = primary_cmp.paired_ratio_median;
        let ci95_low = primary_cmp.ci95_low;
        let ci95_high = primary_cmp.ci95_high;
        let mann_whitney_p = primary_cmp.mann_whitney_p;

        candidates.push(MatrixCandidateResult {
            index: idx,
            rank: idx + 1,
            label: entries[idx].label.clone(),
            is_baseline: false,
            verdict,
            reason: Some(reason),
            summary,
            vs_baseline: Some(primary_cmp),
            secondary_vs_baseline: secondary_cmp,
            speedup_vs_baseline,
            ci95_low,
            ci95_high,
            mann_whitney_p,
            median_wall_ms,
            peak_rss_kb,
            rss_delta_pct,
            stdout_sha256: shas[idx].clone(),
            matches_baseline_output: matches_baseline[idx],
        });
    }

    rank_matrix_candidates(&mut candidates, metric);
    let fastest_label = candidates
        .first()
        .map(|c| c.label.clone())
        .unwrap_or_default();

    Ok(CompareMatrixResult {
        bench_cmd,
        metric,
        host: runner::collect_host_info(),
        baseline_label: entries[0].label.clone(),
        baseline_stdout_sha256: baseline_sha,
        rounds,
        warmup,
        all_outputs_identical,
        fastest_label,
        candidates,
        round_samples,
        warnings,
        env_warnings: crate::env_audit::collect_env_audit().warnings,
    })
}

/// Standalone balanced round-robin matrix comparison across 2+ shell commands (candidate 0 is baseline).
pub fn compare_matrix(params: CompareMatrixParams) -> Result<CompareMatrixResult, String> {
    if params.commands.len() < 2 {
        return Err("compare matrix requires at least 2 commands".to_string());
    }
    let cwd = match params.path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
    };
    let entries: Vec<MatrixExecEntry> = params
        .commands
        .into_iter()
        .map(|cmd| MatrixExecEntry {
            dir: cwd.clone(),
            label: cmd.clone(),
            exec: cmd,
        })
        .collect();
    run_interleaved_matrix(
        &entries,
        None,
        params.prepare_cmd.as_deref(),
        params.cleanup_cmd.as_deref(),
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
    )
}

/// Zero-setup balanced round-robin matrix comparison across 2+ git revisions (all shadow worktrees cleaned via RAII).
pub fn compare_git_matrix(params: CompareGitMatrixParams) -> Result<CompareMatrixResult, String> {
    if params.git_refs.len() < 2 {
        return Err("compare --git-refs requires at least 2 git revisions".to_string());
    }
    if params.bench_cmd.trim().is_empty() {
        return Err("compare --git-refs requires a non-empty --bench <CMD>".to_string());
    }
    let _ = validate_min_speedup(params.min_speedup)?;
    let _ = validate_alpha(params.alpha)?;
    let _ = validate_regression_guardrail("max_rss_regression", params.max_rss_regression)?;
    let _ = validate_regression_guardrail("max_wall_regression", params.max_wall_regression)?;

    let root = resolve_root(params.path.as_deref())?;
    let seq = COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let mut guards: Vec<TempWorktreeGuard> = Vec::with_capacity(params.git_refs.len());
    let mut entries: Vec<MatrixExecEntry> = Vec::with_capacity(params.git_refs.len());

    for (idx, rev) in params.git_refs.iter().enumerate() {
        let sha = git::resolve_rev(&root, rev)?;
        let wt = std::env::temp_dir().join(format!("oa-cmp-mat-{pid}-{seq}-{idx}"));
        git::ensure_shadow_worktree(&root, &wt, &sha)?;
        guards.push(TempWorktreeGuard {
            root: root.clone(),
            worktree: wt.clone(),
        });
        copy_extra_files(&root, &wt, &params.copy_files)?;
        let label = format!("{rev} ({})", guard::hash_prefix(&sha, 8));
        if let Some(ref build_cmd) = params.build_cmd {
            let out = runner::run_command_with_env(build_cmd, &wt, None, false, &params.env_vars)?;
            if out.exit_code != 0 {
                return Err(format!(
                    "build failed for {label} (exit {}): {}",
                    out.exit_code,
                    snippet_output(&out.stderr, 300)
                ));
            }
        }
        entries.push(MatrixExecEntry {
            dir: wt,
            exec: params.bench_cmd.clone(),
            label,
        });
    }

    let result = run_interleaved_matrix(
        &entries,
        Some(params.bench_cmd),
        params.prepare_cmd.as_deref(),
        params.cleanup_cmd.as_deref(),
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
    );
    drop(guards);
    result
}

/// Formats a multi-candidate `oa compare` matrix result as GitHub-flavored Markdown.
pub fn render_matrix_markdown(res: &CompareMatrixResult) -> String {
    render_matrix_markdown_with_footer(res, true)
}

/// Formats a multi-candidate `oa compare` matrix result as Markdown with an optional attribution footer.
pub fn render_matrix_markdown_with_footer(
    res: &CompareMatrixResult,
    include_footer: bool,
) -> String {
    let unit = res.metric.unit();
    let has_rss = res.candidates.iter().any(|c| c.peak_rss_kb.is_some());
    let mut out = String::new();
    out.push_str(&format!(
        "### oa compare matrix (`{:?}`, {} candidates)\n\n",
        res.metric,
        res.candidates.len()
    ));
    if let Some(ref bcmd) = res.bench_cmd {
        out.push_str(&format!(
            "Command: {}\n\n",
            format_md_code_span(bcmd, false)
        ));
    }
    if has_rss {
        out.push_str(&format!(
            "| Rank | Candidate | Median ({unit}) | p95 / MAD ({unit}) | vs Baseline | 95% CI | p-value | Peak RSS | Output | Verdict |\n\
             | ---: | --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |\n"
        ));
    } else {
        out.push_str(&format!(
            "| Rank | Candidate | Median ({unit}) | p95 / MAD ({unit}) | vs Baseline | 95% CI | p-value | Output | Verdict |\n\
             | ---: | --- | ---: | ---: | ---: | --- | ---: | --- | --- |\n"
        ));
    }

    for c in &res.candidates {
        let label = escape_md_table_cell(&c.label);
        let ratio_cell = if c.is_baseline {
            "baseline (1.00x)".to_string()
        } else {
            format!("**{:.2}x**", c.speedup_vs_baseline)
        };
        let ci_cell = if c.is_baseline {
            "-".to_string()
        } else {
            format!("[{:.2}x, {:.2}x]", c.ci95_low, c.ci95_high)
        };
        let p_cell = if c.is_baseline {
            "-".to_string()
        } else {
            format!("{:.4}", c.mann_whitney_p)
        };
        let output_cell = if c.is_baseline {
            format!("`{}`", guard::hash_prefix(&c.stdout_sha256, 12))
        } else if c.matches_baseline_output {
            "identical".to_string()
        } else {
            format!("differs (`{}`)", guard::hash_prefix(&c.stdout_sha256, 12))
        };
        let verdict_cell = if c.is_baseline {
            "Baseline".to_string()
        } else {
            format!("{:?}", c.verdict)
        };
        if has_rss {
            let rss_cell = match (c.peak_rss_kb, c.rss_delta_pct, c.is_baseline) {
                (Some(kb), _, true) => format!("{kb} KiB"),
                (Some(kb), Some(pct), false) => format!("{kb} KiB ({pct:+.1}%)"),
                (Some(kb), None, false) => format!("{kb} KiB"),
                _ => "-".to_string(),
            };
            out.push_str(&format!(
                "| #{} | {} | {:.2} | {:.2} / {:.2} | {} | {} | {} | {} | {} | {} |\n",
                c.rank,
                label,
                c.summary.median_ms,
                c.summary.p95_ms,
                c.summary.mad_ms,
                ratio_cell,
                ci_cell,
                p_cell,
                rss_cell,
                output_cell,
                verdict_cell
            ));
        } else {
            out.push_str(&format!(
                "| #{} | {} | {:.2} | {:.2} / {:.2} | {} | {} | {} | {} | {} |\n",
                c.rank,
                label,
                c.summary.median_ms,
                c.summary.p95_ms,
                c.summary.mad_ms,
                ratio_cell,
                ci_cell,
                p_cell,
                output_cell,
                verdict_cell
            ));
        }
    }

    out.push_str(&format!(
        "\nFastest: {} | n={} balanced round-robin rounds | Baseline SHA-256: `{}`\n",
        format_md_code_span(&res.fastest_label, false),
        res.rounds,
        guard::hash_prefix(&res.baseline_stdout_sha256, 16)
    ));
    if include_footer {
        out.push_str(
            "\n<sub>Measured with <a href=\"https://github.com/alexander-src/oa\">oa</a> \
             (round-robin interleaved matrix, Mann-Whitney U, SHA-256 output check).</sub>\n",
        );
    }
    out
}

/// Formats raw round-robin samples from a multi-candidate matrix comparison as RFC 4180 CSV.
pub fn render_matrix_csv(res: &CompareMatrixResult) -> String {
    let unit = res.metric.unit();
    let count = res.candidates.len();
    let mut out = String::with_capacity(64 + res.round_samples.len() * (24 + count * 12));
    out.push_str("round,order");
    for idx in 0..count {
        let _ = write!(out, ",cand_{idx}_{unit}");
    }
    out.push('\n');
    for s in &res.round_samples {
        let _ = write!(out, "{},", s.round);
        for (i, ord) in s.order.iter().enumerate() {
            if i > 0 {
                out.push('-');
            }
            let _ = write!(out, "{ord}");
        }
        for &v in &s.values {
            out.push(',');
            write_csv_opt_f64(&mut out, Some(v), 4);
        }
        out.push('\n');
    }
    out
}

/// Formats ranked per-candidate matrix statistics as strict RFC 4180 CSV (`oa compare --matrix --format csv`).
pub fn render_matrix_summary_csv(res: &CompareMatrixResult) -> String {
    let mut ordered: Vec<&MatrixCandidateResult> = res.candidates.iter().collect();
    ordered.sort_by_key(|c| (c.rank, c.index));

    let mut out = String::with_capacity(256 + ordered.len() * 180);
    out.push_str(
        "rank,label,command,median_ms,p95_ms,iqr_ms,cv_pct,peak_rss_kib,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,verdict,rss_delta_pct,outputs_identical\n",
    );
    for c in ordered {
        let cmd = res.bench_cmd.as_deref().unwrap_or(&c.label);
        let median_ms = if res.metric == MetricTarget::Rss {
            c.median_wall_ms
        } else {
            c.summary.median_ms
        };
        let verdict = if c.is_baseline {
            "BASELINE"
        } else {
            match c.verdict {
                stats::BenchVerdict::Faster => "FASTER",
                stats::BenchVerdict::Slower => "SLOWER",
                stats::BenchVerdict::Noise => "NOISE",
            }
        };
        let _ = write!(out, "{},", c.rank);
        write_csv_field(&mut out, &c.label);
        out.push(',');
        write_csv_field(&mut out, cmd);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(median_ms), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.summary.p95_ms), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.summary.iqr_ms), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.summary.cv_pct), 2);
        out.push(',');
        if let Some(kb) = c.peak_rss_kb {
            let _ = write!(out, "{kb}");
        }
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.speedup_vs_baseline), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.ci95_low), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.ci95_high), 4);
        out.push(',');
        write_csv_opt_f64(&mut out, Some(c.mann_whitney_p), 6);
        out.push(',');
        write_csv_field(&mut out, verdict);
        out.push(',');
        write_csv_opt_f64(&mut out, c.rss_delta_pct, 2);
        let _ = writeln!(out, ",{}", c.matches_baseline_output);
    }
    out
}

/// Renders a 2-way `oa compare` result as SARIF 2.1.0 JSON (`oa compare --sarif <FILE>`).
pub fn render_compare_sarif(res: &CompareResult) -> String {
    let mut results = Vec::new();
    let uri = res.bench_cmd.as_deref().unwrap_or(".");

    if !res.outputs_identical {
        results.push(sarif_result_entry(
            "OA003",
            "error",
            &format!(
                "Output SHA-256 mismatch between '{}' ({}) and '{}' ({})",
                res.cmd_a,
                guard::hash_prefix(&res.stdout_sha256_a, 16),
                res.cmd_b,
                guard::hash_prefix(&res.stdout_sha256_b, 16)
            ),
            uri,
            serde_json::json!({
                "cmd_a": res.cmd_a,
                "cmd_b": res.cmd_b,
                "stdout_sha256_a": res.stdout_sha256_a,
                "stdout_sha256_b": res.stdout_sha256_b,
            }),
        ));
    }

    if res.verdict == BenchVerdict::Slower {
        let reason_text = res
            .reason
            .as_deref()
            .unwrap_or(&res.stats.reason)
            .to_string();
        let reason_lower = reason_text.to_ascii_lowercase();
        let is_rss = res.metric == MetricTarget::Rss
            || reason_lower.contains("rss")
            || res
                .secondary_stats
                .as_ref()
                .map(|s| s.verdict == BenchVerdict::Slower)
                .unwrap_or(false);
        let is_wall = (res.metric == MetricTarget::Wall
            && !reason_lower.starts_with("rss guardrail rejected"))
            || (res.metric == MetricTarget::Rss && reason_lower.contains("wall guardrail"))
            || (res.metric == MetricTarget::Pareto
                && (reason_lower.contains("wall") || res.stats.verdict == BenchVerdict::Slower));

        let wall_props = serde_json::json!({
            "cmd_a": res.cmd_a,
            "cmd_b": res.cmd_b,
            "paired_ratio_median": sanitize_sarif_f64(res.stats.paired_ratio_median, 1.0),
            "ci95_low": sanitize_sarif_f64(res.stats.ci95_low, 1.0),
            "ci95_high": sanitize_sarif_f64(res.stats.ci95_high, 1.0),
            "mann_whitney_p": sanitize_sarif_f64(res.stats.mann_whitney_p, 1.0),
            "baseline_median": sanitize_sarif_f64(res.stats.baseline.median_ms, 0.0),
            "candidate_median": sanitize_sarif_f64(res.stats.candidate.median_ms, 0.0),
        });

        if is_wall || !is_rss {
            results.push(sarif_result_entry(
                "OA001",
                "error",
                &format!(
                    "Wall-time regression for '{}' vs '{}': {}",
                    res.cmd_b, res.cmd_a, reason_text
                ),
                uri,
                wall_props,
            ));
        }
        if is_rss {
            results.push(sarif_result_entry(
                "OA002",
                "error",
                &format!(
                    "Peak RSS regression for '{}' vs '{}': {}",
                    res.cmd_b, res.cmd_a, reason_text
                ),
                uri,
                serde_json::json!({
                    "cmd_a": res.cmd_a,
                    "cmd_b": res.cmd_b,
                    "peak_rss_a_kb": res.peak_rss_a_kb,
                    "peak_rss_b_kb": res.peak_rss_b_kb,
                }),
            ));
        }
    }

    build_sarif_envelope(results)
}

/// Renders a multi-candidate `oa compare` matrix result as SARIF 2.1.0 JSON (`oa compare --sarif <FILE>`).
pub fn render_matrix_sarif(res: &CompareMatrixResult) -> String {
    let mut results = Vec::new();
    let uri = res.bench_cmd.as_deref().unwrap_or(".");

    for c in &res.candidates {
        if c.is_baseline {
            continue;
        }
        if !c.matches_baseline_output {
            results.push(sarif_result_entry(
                "OA003",
                "error",
                &format!(
                    "Output SHA-256 mismatch for candidate '{}' ({}) vs baseline '{}' ({})",
                    c.label,
                    guard::hash_prefix(&c.stdout_sha256, 16),
                    res.baseline_label,
                    guard::hash_prefix(&res.baseline_stdout_sha256, 16)
                ),
                uri,
                serde_json::json!({
                    "candidate": c.label,
                    "baseline": res.baseline_label,
                    "stdout_sha256": c.stdout_sha256,
                    "baseline_stdout_sha256": res.baseline_stdout_sha256,
                }),
            ));
        }
        if c.verdict == BenchVerdict::Slower {
            let reason_text = c
                .reason
                .as_deref()
                .unwrap_or("regression detected")
                .to_string();
            let reason_lower = reason_text.to_ascii_lowercase();
            let is_rss = res.metric == MetricTarget::Rss
                || reason_lower.contains("rss")
                || c.secondary_vs_baseline
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
            let is_wall = (res.metric == MetricTarget::Wall
                && !reason_lower.starts_with("rss guardrail rejected"))
                || (res.metric == MetricTarget::Rss && reason_lower.contains("wall guardrail"))
                || (res.metric == MetricTarget::Pareto
                    && (reason_lower.contains("wall")
                        || c.vs_baseline
                            .as_ref()
                            .map(|s| s.verdict == BenchVerdict::Slower)
                            .unwrap_or(false)));

            if is_wall || !is_rss {
                results.push(sarif_result_entry(
                    "OA001",
                    "error",
                    &format!(
                        "Wall-time regression for '{}' vs '{}': {}",
                        c.label, res.baseline_label, reason_text
                    ),
                    uri,
                    serde_json::json!({
                        "candidate": c.label,
                        "baseline": res.baseline_label,
                        "rank": c.rank,
                        "speedup_vs_baseline": sanitize_sarif_f64(c.speedup_vs_baseline, 1.0),
                        "ci95_low": sanitize_sarif_f64(c.ci95_low, 1.0),
                        "ci95_high": sanitize_sarif_f64(c.ci95_high, 1.0),
                        "mann_whitney_p": sanitize_sarif_f64(c.mann_whitney_p, 1.0),
                    }),
                ));
            }
            if is_rss {
                results.push(sarif_result_entry(
                    "OA002",
                    "error",
                    &format!(
                        "Peak RSS regression for '{}' vs '{}': {}",
                        c.label, res.baseline_label, reason_text
                    ),
                    uri,
                    serde_json::json!({
                        "candidate": c.label,
                        "baseline": res.baseline_label,
                        "peak_rss_kb": c.peak_rss_kb,
                        "rss_delta_pct": c.rss_delta_pct.map(|v| sanitize_sarif_f64(v, 0.0)),
                    }),
                ));
            }
        }
    }

    build_sarif_envelope(results)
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

pub(crate) fn median_u64(vals: &[u64]) -> Option<u64> {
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
            env_warnings: Vec::new(),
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
            env_warnings: Vec::new(),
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
            prepare_cmd: None,
            cleanup_cmd: None,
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
            prepare_cmd: None,
            cleanup_cmd: None,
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
            prepare_cmd: None,
            cleanup_cmd: None,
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
            prepare_cmd: None,
            cleanup_cmd: None,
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

    #[test]
    fn matrix_round_order_rotates_evenly_across_positions() {
        assert!(matrix_round_order(0, 0).is_empty());
        assert_eq!(matrix_round_order(1, 5), vec![0]);

        assert_eq!(matrix_round_order(3, 0), vec![0, 1, 2]);
        assert_eq!(matrix_round_order(3, 1), vec![1, 2, 0]);
        assert_eq!(matrix_round_order(3, 2), vec![2, 0, 1]);
        assert_eq!(matrix_round_order(3, 3), vec![0, 1, 2]);

        // Across a full cycle of k rounds, every candidate appears in every slot exactly once.
        let k = 4;
        let mut counts = vec![vec![0usize; k]; k];
        for r in 0..k {
            let ord = matrix_round_order(k, r);
            assert_eq!(ord.len(), k);
            for (slot, &cand) in ord.iter().enumerate() {
                counts[cand][slot] += 1;
            }
        }
        for row in counts {
            assert_eq!(row, vec![1, 1, 1, 1]);
        }
    }

    #[test]
    fn rank_matrix_candidates_orders_wall_rss_and_pareto_deterministically() {
        let mk = |index: usize,
                  label: &str,
                  is_baseline: bool,
                  verdict: BenchVerdict,
                  median: f64,
                  speedup: f64,
                  wall: f64,
                  rss: Option<u64>| MatrixCandidateResult {
            index,
            rank: 0,
            label: label.to_string(),
            is_baseline,
            verdict,
            reason: None,
            summary: stats::summarize(&[median, median, median]),
            vs_baseline: None,
            secondary_vs_baseline: None,
            speedup_vs_baseline: speedup,
            ci95_low: speedup,
            ci95_high: speedup,
            mann_whitney_p: 0.01,
            median_wall_ms: wall,
            peak_rss_kb: rss,
            rss_delta_pct: None,
            stdout_sha256: "aaaa".to_string(),
            matches_baseline_output: true,
        };

        // Wall ranking: lowest median first; NaN goes last.
        let mut wall_cands = vec![
            mk(
                0,
                "base",
                true,
                BenchVerdict::Noise,
                100.0,
                1.0,
                100.0,
                None,
            ),
            mk(
                1,
                "slow",
                false,
                BenchVerdict::Slower,
                160.0,
                0.625,
                160.0,
                None,
            ),
            mk(
                2,
                "fast",
                false,
                BenchVerdict::Faster,
                35.0,
                2.86,
                35.0,
                None,
            ),
            mk(
                3,
                "nan_cand",
                false,
                BenchVerdict::Noise,
                f64::NAN,
                1.0,
                f64::NAN,
                None,
            ),
        ];
        wall_cands[3].summary.median_ms = f64::NAN;
        rank_matrix_candidates(&mut wall_cands, MetricTarget::Wall);
        let labels: Vec<&str> = wall_cands.iter().map(|c| c.label.as_str()).collect();
        let ranks: Vec<usize> = wall_cands.iter().map(|c| c.rank).collect();
        assert_eq!(labels, vec!["fast", "base", "slow", "nan_cand"]);
        assert_eq!(ranks, vec![1, 2, 3, 4]);

        // RSS ranking: lowest KiB median first.
        let mut rss_cands = vec![
            mk(
                0,
                "base",
                true,
                BenchVerdict::Noise,
                8192.0,
                1.0,
                50.0,
                Some(8192),
            ),
            mk(
                1,
                "bloated",
                false,
                BenchVerdict::Slower,
                12288.0,
                0.67,
                40.0,
                Some(12288),
            ),
            mk(
                2,
                "lean",
                false,
                BenchVerdict::Faster,
                4096.0,
                2.0,
                52.0,
                Some(4096),
            ),
        ];
        rank_matrix_candidates(&mut rss_cands, MetricTarget::Rss);
        let rss_labels: Vec<&str> = rss_cands.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(rss_labels, vec!["lean", "base", "bloated"]);

        // Pareto ranking: guardrail-violating (Slower) candidate is demoted behind valid candidates.
        let mut pareto_cands = vec![
            mk(
                0,
                "base",
                true,
                BenchVerdict::Noise,
                100.0,
                1.0,
                100.0,
                Some(8192),
            ),
            mk(
                1,
                "fast_but_rss_violation",
                false,
                BenchVerdict::Slower,
                30.0,
                3.33,
                30.0,
                Some(32768),
            ),
            mk(
                2,
                "pareto_win",
                false,
                BenchVerdict::Faster,
                60.0,
                1.67,
                60.0,
                Some(6144),
            ),
        ];
        rank_matrix_candidates(&mut pareto_cands, MetricTarget::Pareto);
        let pareto_labels: Vec<&str> = pareto_cands.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            pareto_labels,
            vec!["pareto_win", "base", "fast_but_rss_violation"]
        );
    }

    #[test]
    fn render_matrix_markdown_and_csv_escape_and_format_cleanly() {
        let res = CompareMatrixResult {
            bench_cmd: Some("run `bench` | pipe\n# injected".to_string()),
            metric: MetricTarget::Wall,
            host: runner::HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU".to_string(),
                logical_cpus: 4,
            },
            baseline_label: "v1 | `base`".to_string(),
            baseline_stdout_sha256: "abcdef0123456789abcdef0123456789".to_string(),
            rounds: 3,
            warmup: 1,
            all_outputs_identical: false,
            fastest_label: "v2 | `fast`".to_string(),
            candidates: vec![
                MatrixCandidateResult {
                    index: 1,
                    rank: 1,
                    label: "v2 | `fast`".to_string(),
                    is_baseline: false,
                    verdict: BenchVerdict::Faster,
                    reason: None,
                    summary: stats::summarize(&[40.0, 41.0, 39.0]),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 2.5,
                    ci95_low: 2.4,
                    ci95_high: 2.6,
                    mann_whitney_p: 0.002,
                    median_wall_ms: 40.0,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(-20.0),
                    stdout_sha256: "abcdef0123456789abcdef0123456789".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 0,
                    rank: 2,
                    label: "v1 | `base`".to_string(),
                    is_baseline: true,
                    verdict: BenchVerdict::Noise,
                    reason: None,
                    summary: stats::summarize(&[100.0, 101.0, 99.0]),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 1.0,
                    ci95_low: 1.0,
                    ci95_high: 1.0,
                    mann_whitney_p: 1.0,
                    median_wall_ms: 100.0,
                    peak_rss_kb: Some(5120),
                    rss_delta_pct: Some(0.0),
                    stdout_sha256: "abcdef0123456789abcdef0123456789".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 2,
                    rank: 3,
                    label: "v3_bad_out".to_string(),
                    is_baseline: false,
                    verdict: BenchVerdict::Slower,
                    reason: None,
                    summary: stats::summarize(&[120.0, 121.0, 119.0]),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 0.83,
                    ci95_low: 0.80,
                    ci95_high: 0.86,
                    mann_whitney_p: 0.004,
                    median_wall_ms: 120.0,
                    peak_rss_kb: None,
                    rss_delta_pct: None,
                    stdout_sha256: "9999".to_string(),
                    matches_baseline_output: false,
                },
            ],
            round_samples: vec![
                MatrixRoundSample {
                    round: 1,
                    order: vec![0, 1, 2],
                    values: vec![100.0, 40.0, 120.0],
                },
                MatrixRoundSample {
                    round: 2,
                    order: vec![1, 2, 0],
                    values: vec![101.0, 41.0, 121.0],
                },
                MatrixRoundSample {
                    round: 3,
                    order: vec![2, 0, 1],
                    values: vec![99.0, 39.0, 119.0],
                },
            ],
            warnings: Vec::new(),
            env_warnings: Vec::new(),
        };

        let md = render_matrix_markdown(&res);
        assert!(md.contains("oa compare matrix"));
        assert!(md.contains("v2 \\| \\`fast\\`"));
        assert!(md.contains("differs (`9999`)"));
        assert!(!md.contains("\n# injected"));
        assert!(md.contains("Measured with"));

        let md_no_footer = render_matrix_markdown_with_footer(&res, false);
        assert!(!md_no_footer.contains("Measured with"));

        let csv = render_matrix_csv(&res);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "round,order,cand_0_ms,cand_1_ms,cand_2_ms");
        assert!(lines[1].starts_with("1,0-1-2,"));
        assert!(lines[2].starts_with("2,1-2-0,"));
        assert!(lines[3].starts_with("3,2-0-1,"));

        let summary_csv = render_matrix_summary_csv(&res);
        assert!(summary_csv.starts_with(
            "rank,label,command,median_ms,p95_ms,iqr_ms,cv_pct,peak_rss_kib,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,verdict,rss_delta_pct,outputs_identical\n"
        ));
        assert!(summary_csv.contains("FASTER"));
        assert!(summary_csv.contains("BASELINE"));
        assert!(summary_csv.contains("SLOWER"));
        assert!(!summary_csv.contains(",NaN,") && !summary_csv.contains(",inf,"));
    }

    #[test]
    fn escape_csv_field_and_session_csv_follow_rfc4180() {
        assert_eq!(escape_csv_field("plain"), "plain");
        assert_eq!(escape_csv_field("a,b"), "\"a,b\"");
        assert_eq!(escape_csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(escape_csv_field("line1\nline2"), "\"line1\nline2\"");
        assert_eq!(escape_csv_field("win\r\nend"), "\"win\r\nend\"");

        let config = SessionConfig {
            version: "0.11.0".to_string(),
            created_at_unix: 0,
            host: runner::HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU".to_string(),
                logical_cpus: 4,
            },
            bench_cmd: "echo ok".to_string(),
            test_cmd: None,
            build_cmd: None,
            prepare_cmd: None,
            cleanup_cmd: None,
            profile_cmd: "echo ok".to_string(),
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.01,
            warmup: 1,
            pairs: 5,
            pin_core: None,
            initial_head: "111111111111".to_string(),
            baseline_commit: "111111111111".to_string(),
            best_commit: "222222222222".to_string(),
            best_median_ms: 50.0,
            best_peak_rss_kb: Some(4096),
            best_cumulative_gain: Some(2.0),
            pre_session_ref: None,
        };
        let baseline = BaselineRecord {
            commit: "111111111111".to_string(),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "abcdef0123456789".to_string(),
                stdout_bytes: 3,
                stdout_preview: "ok".to_string(),
                output_file_hashes: std::collections::BTreeMap::new(),
            },
            timing: stats::summarize(&[98.0, 100.0, 102.0]),
            peak_rss_kb: Some(8192),
            test_passed: Some(true),
        };
        let ledger = LedgerResponse {
            repo_root: "/tmp/r".to_string(),
            baseline_commit: "111111111111".to_string(),
            best_commit: "222222222222".to_string(),
            baseline_median_ms: 100.0,
            best_median_ms: 50.0,
            cumulative_speedup: 2.0,
            total_experiments: 1,
            kept_count: 1,
            reverted_count: 0,
            pareto_frontier_ids: vec![1],
            dead_ends: Vec::new(),
            entries: vec![LedgerEntry {
                id: 1,
                timestamp_unix: 0,
                action: "KEPT".to_string(),
                verdict: "KeepRecommended".to_string(),
                hypothesis: "use \"arena\", skip alloc\nmultiline".to_string(),
                dead_end: None,
                commit: Some("222222222222".to_string()),
                changed_files: vec!["src/lib.rs".to_string()],
                speedup_vs_prev: Some(2.0),
                speedup_vs_baseline: Some(2.0),
                ci95_low: Some(1.9),
                ci95_high: Some(2.1),
                mann_whitney_p: Some(0.002),
                candidate_median_ms: Some(50.0),
                candidate_peak_rss_kb: Some(4096),
                stdout_sha256: Some("abcdef0123456789".to_string()),
            }],
        };

        let csv = render_session_csv(&config, &baseline, &ledger);
        assert!(csv.starts_with(
            "id,label,commit,wall_median_ms,wall_iqr_ms,peak_rss_kb,wall_speedup,rss_delta_pct,p_value,verdict,equivalent,stdout_sha256\n"
        ));
        assert!(csv.contains("0,baseline,111111111111,100.0000,2.0000,8192,1.0000,0.00,1.000000,BASELINE,true,abcdef0123456789\n"));
        assert!(csv.contains(
            "1,\"use \"\"arena\"\", skip alloc\nmultiline\",222222222222,50.0000,,4096,2.0000,-50.00,0.002000,KeepRecommended,true,abcdef0123456789\n"
        ));
    }

    #[test]
    fn sarif_exports_emit_valid_2_1_0_schema_and_rules_oa001_to_oa004() {
        let slow_stats = stats::compare_samples(
            &[10.0, 10.1, 10.2, 10.0, 10.1, 10.2],
            &[25.0, 25.1, 25.2, 25.0, 25.1, 25.2],
            1.05,
            0.05,
        );
        let cmp = CompareResult {
            cmd_a: "base".to_string(),
            cmd_b: "regressed".to_string(),
            bench_cmd: Some("bench.py".to_string()),
            metric: MetricTarget::Pareto,
            verdict: BenchVerdict::Slower,
            reason: Some("Pareto regression: wall 0.40x, peak RSS 0.50x".to_string()),
            stats: slow_stats.clone(),
            secondary_stats: Some(slow_stats),
            peak_rss_a_kb: Some(4096),
            peak_rss_b_kb: Some(8192),
            heap_diff: None,
            stdout_sha256_a: "aaaa1111aaaa1111".to_string(),
            stdout_sha256_b: "bbbb2222bbbb2222".to_string(),
            outputs_identical: false,
            pair_samples: Vec::new(),
            warnings: Vec::new(),
            env_warnings: Vec::new(),
        };

        let cmp_sarif: serde_json::Value =
            serde_json::from_str(&render_compare_sarif(&cmp)).expect("valid compare SARIF");
        assert_eq!(cmp_sarif["version"], "2.1.0");
        assert!(cmp_sarif["$schema"]
            .as_str()
            .unwrap()
            .contains("sarif-2.1.0"));
        assert_eq!(cmp_sarif["runs"][0]["tool"]["driver"]["name"], "oa");
        let rules = cmp_sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 4);
        let cmp_rule_ids: Vec<&str> = cmp_sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ruleId"].as_str())
            .collect();
        assert!(cmp_rule_ids.contains(&"OA001"));
        assert!(cmp_rule_ids.contains(&"OA002"));
        assert!(cmp_rule_ids.contains(&"OA003"));

        // Clean faster compare emits 0 SARIF results.
        let fast_stats = stats::compare_samples(
            &[25.0, 25.1, 25.2, 25.0, 25.1, 25.2],
            &[10.0, 10.1, 10.2, 10.0, 10.1, 10.2],
            1.05,
            0.05,
        );
        let mut clean_cmp = cmp.clone();
        clean_cmp.verdict = BenchVerdict::Faster;
        clean_cmp.stats = fast_stats;
        clean_cmp.outputs_identical = true;
        let clean_sarif: serde_json::Value =
            serde_json::from_str(&render_compare_sarif(&clean_cmp)).expect("valid clean SARIF");
        assert_eq!(
            clean_sarif["runs"][0]["results"].as_array().unwrap().len(),
            0
        );

        // Session SARIF emits OA004 for Cheat Guard tamper violation + OA003 for equivalence fail.
        let config = SessionConfig {
            version: "0.11.0".to_string(),
            created_at_unix: 0,
            host: runner::HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU".to_string(),
                logical_cpus: 4,
            },
            bench_cmd: "echo ok".to_string(),
            test_cmd: None,
            build_cmd: None,
            prepare_cmd: None,
            cleanup_cmd: None,
            profile_cmd: "echo ok".to_string(),
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.01,
            warmup: 1,
            pairs: 5,
            pin_core: None,
            initial_head: "1111".to_string(),
            baseline_commit: "1111".to_string(),
            best_commit: "1111".to_string(),
            best_median_ms: 10.0,
            best_peak_rss_kb: None,
            best_cumulative_gain: Some(1.0),
            pre_session_ref: None,
        };
        let baseline = BaselineRecord {
            commit: "1111".to_string(),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "abcdef0123456789".to_string(),
                stdout_bytes: 3,
                stdout_preview: "ok".to_string(),
                output_file_hashes: std::collections::BTreeMap::new(),
            },
            timing: stats::summarize(&[10.0, 10.0, 10.0]),
            peak_rss_kb: None,
            test_passed: Some(true),
        };
        let ledger = LedgerResponse {
            repo_root: "/tmp/r".to_string(),
            baseline_commit: "1111".to_string(),
            best_commit: "1111".to_string(),
            baseline_median_ms: 10.0,
            best_median_ms: 10.0,
            cumulative_speedup: 1.0,
            total_experiments: 0,
            kept_count: 0,
            reverted_count: 0,
            entries: Vec::new(),
            pareto_frontier_ids: Vec::new(),
            dead_ends: Vec::new(),
        };
        let violations = vec![TamperViolation {
            path: "tests/test_core.py".to_string(),
            reason: "modified locked file".to_string(),
        }];
        let eval_eq = EvalRecord {
            evaluated_at_unix: 0,
            tree_fingerprint: "fp".to_string(),
            compare_against: "best".to_string(),
            metric: MetricTarget::Wall,
            reference_commit: "1111".to_string(),
            verdict: EvalVerdict::EquivalenceFail,
            reason: "stdout mismatch".to_string(),
            tamper_violations: Vec::new(),
            build_passed: None,
            tests_passed: Some(true),
            equivalence: None,
            stats: None,
            secondary_stats: None,
            speedup_vs_baseline: None,
            candidate_peak_rss_kb: None,
            reference_peak_rss_kb: None,
            changed_files: vec!["src/fast.py".to_string()],
            warnings: Vec::new(),
        };
        let sess_sarif: serde_json::Value = serde_json::from_str(&render_session_sarif(
            &config,
            &baseline,
            &ledger,
            &violations,
            Some(&eval_eq),
        ))
        .expect("valid session SARIF");
        let sess_ids: Vec<&str> = sess_sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ruleId"].as_str())
            .collect();
        assert_eq!(sess_ids, vec!["OA004", "OA003"]);
        assert_eq!(
            sess_sarif["runs"][0]["results"][0]["locations"][0]["physicalLocation"]
                ["artifactLocation"]["uri"],
            "tests/test_core.py"
        );
    }

    #[test]
    fn pareto_skyline_matches_quadratic_reference_on_random_and_edge_cases() {
        let reference_pareto = |entries: &[LedgerEntry]| -> Vec<u32> {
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
        };

        let make_entry = |id: u32, action: &str, ms: Option<f64>, rss: Option<u64>| LedgerEntry {
            id,
            timestamp_unix: 0,
            action: action.to_string(),
            verdict: "KeepRecommended".to_string(),
            hypothesis: format!("exp {id}"),
            dead_end: None,
            commit: Some(format!("{id:08x}")),
            changed_files: Vec::new(),
            speedup_vs_prev: None,
            speedup_vs_baseline: None,
            ci95_low: None,
            ci95_high: None,
            mann_whitney_p: None,
            candidate_median_ms: ms,
            candidate_peak_rss_kb: rss,
            stdout_sha256: None,
        };

        // Edge cases: empty, NaN, -0.0/+0.0, +inf, None RSS, ties, duplicate IDs, REVERTED mixed.
        let edge_entries = vec![
            make_entry(1, "KEPT", Some(f64::NAN), Some(100)),
            make_entry(2, "KEPT", Some(-0.0), Some(200)),
            make_entry(3, "KEPT", Some(0.0), Some(200)),
            make_entry(4, "KEPT", Some(0.0), Some(300)),
            make_entry(5, "KEPT", Some(f64::INFINITY), None),
            make_entry(6, "REVERTED", Some(0.0), Some(1)),
            make_entry(7, "KEPT", None, Some(1)),
            make_entry(8, "KEPT", Some(10.0), Some(500)),
            make_entry(8, "KEPT", Some(20.0), Some(600)), // duplicate ID
            make_entry(9, "KEPT", Some(10.0), None),
        ];
        assert_eq!(
            compute_pareto_frontier(&edge_entries),
            reference_pareto(&edge_entries)
        );
        assert_eq!(compute_pareto_frontier(&[]), Vec::<u32>::new());

        // 250 deterministic random ledgers covering ties, missing RSS, NaNs, and duplicate IDs.
        let mut seed = 0x5eed_cafe_1234_9876u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for trial in 0..250 {
            let count = (next_u64() % 45) as usize;
            let mut entries = Vec::with_capacity(count);
            for i in 0..count {
                let id = if trial % 10 == 0 && i > 0 && (next_u64() % 5 == 0) {
                    (next_u64() % (i as u64 + 1)) as u32 + 1
                } else {
                    (i + 1) as u32
                };
                let action = if next_u64() % 4 == 0 {
                    "REVERTED"
                } else {
                    "KEPT"
                };
                let ms = match next_u64() % 12 {
                    0 => None,
                    1 => Some(f64::NAN),
                    2 => Some(-0.0),
                    3 => Some(0.0),
                    _ => Some((next_u64() % 8) as f64 * 1.5),
                };
                let rss = match next_u64() % 8 {
                    0 => None,
                    _ => Some((next_u64() % 6) * 100),
                };
                entries.push(make_entry(id, action, ms, rss));
            }
            let fast = compute_pareto_frontier(&entries);
            let expected = reference_pareto(&entries);
            assert_eq!(
                fast, expected,
                "pareto skyline mismatch on random trial {trial}"
            );
        }
    }

    #[test]
    fn ledger_filtering_and_markdown_csv_rendering_handle_special_chars() {
        assert_eq!(LedgerFormat::parse_str("md"), Ok(LedgerFormat::Markdown));
        assert_eq!(LedgerFormat::parse_str("CSV"), Ok(LedgerFormat::Csv));
        assert!(LedgerFormat::parse_str("xml").is_err());
        assert_eq!(LedgerDecision::parse_str("kept"), Ok(LedgerDecision::Kept));
        assert_eq!(
            LedgerDecision::parse_str("revert"),
            Ok(LedgerDecision::Reverted)
        );
        assert!(LedgerDecision::parse_str("other").is_err());

        let ledger = LedgerResponse {
            repo_root: "/tmp/repo".into(),
            baseline_commit: "aaa".into(),
            best_commit: "bbb".into(),
            baseline_median_ms: 100.0,
            best_median_ms: 50.0,
            cumulative_speedup: 2.0,
            total_experiments: 2,
            kept_count: 1,
            reverted_count: 1,
            entries: vec![
                LedgerEntry {
                    id: 1,
                    timestamp_unix: 10,
                    action: "KEPT".into(),
                    verdict: "KeepRecommended".into(),
                    hypothesis: "fast|path, \"v1\"".into(),
                    dead_end: None,
                    commit: Some("bbb".into()),
                    changed_files: vec!["src/lib.rs".into()],
                    speedup_vs_prev: Some(2.0),
                    speedup_vs_baseline: Some(2.0),
                    ci95_low: Some(1.8),
                    ci95_high: Some(2.2),
                    mann_whitney_p: Some(0.0001),
                    candidate_median_ms: Some(50.0),
                    candidate_peak_rss_kb: Some(4096),
                    stdout_sha256: Some("abc".into()),
                },
                LedgerEntry {
                    id: 2,
                    timestamp_unix: 20,
                    action: "REVERTED".into(),
                    verdict: "Noise".into(),
                    hypothesis: "bad idea".into(),
                    dead_end: Some("0.98x\nnoise".into()),
                    commit: None,
                    changed_files: vec![],
                    speedup_vs_prev: Some(f64::NAN),
                    speedup_vs_baseline: Some(0.98),
                    ci95_low: None,
                    ci95_high: None,
                    mann_whitney_p: None,
                    candidate_median_ms: Some(102.0),
                    candidate_peak_rss_kb: Some(5000),
                    stdout_sha256: None,
                },
            ],
            pareto_frontier_ids: vec![1],
            dead_ends: vec!["#2 (bad idea): 0.98x\nnoise".into()],
        };

        let only_kept = filter_ledger_response(
            &ledger,
            &LedgerQuery {
                decision: LedgerDecision::Kept,
                pareto_only: true,
                limit: Some(1),
            },
        );
        assert_eq!(only_kept.entries.len(), 1);
        assert_eq!(only_kept.entries[0].id, 1);
        assert!(only_kept.dead_ends.is_empty());

        let md = render_ledger_markdown(&ledger);
        assert!(md.contains("fast\\|path, \"v1\""));
        assert!(md.contains("## Ruled-Out Dead Ends"));
        assert!(md.contains("- #2 (bad idea): 0.98x noise"));

        let csv = render_ledger_csv(&ledger);
        assert!(csv.contains("\"fast|path, \"\"v1\"\"\""));
        assert!(!csv.contains(",NaN,"));
        assert!(csv.contains("\"0.98x\nnoise\""));

        let text = render_ledger_text(&ledger);
        assert!(text
            .contains("oa ledger: 100.00 ms -> 50.00 ms (2.00x cumulative, 1 kept / 1 reverted)"));
    }

    #[test]
    fn verify_format_and_renderers_cover_pass_fail_and_escaping() {
        assert_eq!(VerifyFormat::parse_str("text").unwrap(), VerifyFormat::Text);
        assert_eq!(
            VerifyFormat::parse_str("markdown").unwrap(),
            VerifyFormat::Markdown
        );
        assert_eq!(VerifyFormat::parse_str("csv").unwrap(), VerifyFormat::Csv);
        assert_eq!(
            VerifyFormat::parse_str("sarif").unwrap(),
            VerifyFormat::Sarif
        );
        assert_eq!(
            VerifyFormat::parse_str("junit").unwrap(),
            VerifyFormat::Junit
        );
        assert!(VerifyFormat::parse_str("xml").is_err());

        let rep = VerifyReport {
            passed: false,
            badge: "FAILED (EquivalenceFail): stdout mismatch".to_string(),
            locked_files_count: 2,
            cheat_guard_ok: true,
            evaluation: EvalRecord {
                evaluated_at_unix: 1_700_000_100,
                tree_fingerprint: "deadbeef".to_string(),
                compare_against: "baseline".to_string(),
                metric: MetricTarget::Wall,
                reference_commit: "1234567890abcdef".to_string(),
                verdict: EvalVerdict::EquivalenceFail,
                reason: "stdout, \"sha\" mismatch\nline2".to_string(),
                tamper_violations: Vec::new(),
                build_passed: Some(true),
                tests_passed: Some(true),
                equivalence: Some(EquivalenceResult {
                    passed: false,
                    exit_code_match: true,
                    stdout_match: false,
                    files_match: true,
                    oracle_passed: None,
                    candidate_stdout_sha256: "b".repeat(64),
                    details: "sha256 | mismatch".to_string(),
                }),
                stats: Some(ComparisonStats {
                    baseline: SampleSummary {
                        count: 15,
                        mean_ms: 100.0,
                        median_ms: 100.0,
                        mad_ms: 1.5,
                        iqr_ms: 3.0,
                        min_ms: 96.0,
                        max_ms: 105.0,
                        p95_ms: 104.0,
                        cv_pct: 2.0,
                    },
                    candidate: SampleSummary {
                        count: 15,
                        mean_ms: 50.0,
                        median_ms: 50.0,
                        mad_ms: 0.7,
                        iqr_ms: 1.5,
                        min_ms: 48.0,
                        max_ms: 52.0,
                        p95_ms: 51.5,
                        cv_pct: 2.0,
                    },
                    speedup_median: 2.0,
                    paired_ratio_median: f64::NAN,
                    ci95_low: 1.9,
                    ci95_high: 2.1,
                    mann_whitney_p: 0.0001,
                    verdict: BenchVerdict::Faster,
                    reason: "faster".to_string(),
                }),
                secondary_stats: None,
                speedup_vs_baseline: Some(2.0),
                candidate_peak_rss_kb: Some(4096),
                reference_peak_rss_kb: Some(4096),
                changed_files: vec!["src/lib.rs".to_string()],
                warnings: vec!["high variance".to_string()],
            },
        };

        let txt = render_verify_text(&rep);
        assert!(txt.contains("FAILED (EquivalenceFail)"));
        assert!(txt.contains("Warning: high variance"));

        let md = render_verify_markdown_with_footer(&rep, false);
        assert!(md.contains("### oa verify (`FAILED`)"));
        assert!(md.contains("`EQUIVALENCE_FAIL`"));
        assert!(md.contains("sha256 \\| mismatch"));
        assert!(!md.contains("Verified with"));

        let md_foot = render_verify_markdown(&rep);
        assert!(md_foot
            .contains("Verified with <a href=\"https://github.com/alexander-src/oa\">oa</a>"));

        let csv = render_verify_csv(&rep);
        assert!(csv.starts_with("passed,verdict,metric,reference_commit,"));
        assert!(
            csv.contains("false,EQUIVALENCE_FAIL,wall,1234567890abcdef,2.0000,100.0000,50.0000,")
        );
        assert!(csv.contains("\"stdout, \"\"sha\"\" mismatch\nline2\""));
        assert!(!csv.contains("NaN"));

        let sarif: serde_json::Value = serde_json::from_str(&render_verify_sarif(&rep)).unwrap();
        assert_eq!(sarif["version"], "2.1.0");
        assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "OA003");
        assert_eq!(
            sarif["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]
                ["uri"],
            "src/lib.rs"
        );
    }
}
