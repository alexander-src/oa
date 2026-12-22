use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::git;
use crate::guard;
use crate::runner::{self, HostInfo};
use crate::session::{
    copy_extra_files, escape_csv_field, escape_md_table_cell, format_md_code_span, median_u64,
    resolve_root, snippet_output, validate_alpha, TempWorktreeGuard, COMPARE_WT_SEQ,
};
use crate::stats::{self, BenchVerdict, ComparisonStats};

/// Output format supported by `oa bisect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BisectFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Csv,
    Html,
}

impl BisectFormat {
    /// Parses a CLI or MCP `--format` string for `oa bisect`.
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "html" => Ok(Self::Html),
            other => Err(format!(
                "invalid --format '{other}' for bisect: expected text, json, md, markdown, csv, or html"
            )),
        }
    }
}

/// Classification of a single commit tested during statistical bisection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BisectOutcome {
    Good,
    Bad,
}

/// Parameters for statistical git regression bisection (`oa bisect`).
#[derive(Debug, Clone)]
pub struct BisectParams {
    pub path: Option<String>,
    pub good_ref: String,
    pub bad_ref: String,
    pub bench_cmd: String,
    pub build_cmd: Option<String>,
    pub prepare_cmd: Option<String>,
    pub cleanup_cmd: Option<String>,
    pub copy_files: Vec<String>,
    pub env_vars: Vec<(String, String)>,
    pub runs: usize,
    pub warmup: usize,
    pub threshold_pct: f64,
    pub alpha: f64,
    pub max_rss_regression_pct: Option<f64>,
    pub pin_core: Option<usize>,
    pub check_output: bool,
}

/// Record of one commit evaluated during `oa bisect`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectStep {
    pub step: usize,
    pub commit_index: usize,
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub outcome: BisectOutcome,
    pub reason: String,
    pub good_median_ms: f64,
    pub commit_median_ms: f64,
    pub wall_delta_pct: f64,
    pub paired_ratio_median: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub mann_whitney_p: f64,
    pub good_peak_rss_kb: Option<u64>,
    pub commit_peak_rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_delta_pct: Option<f64>,
    pub stdout_sha256: String,
    pub outputs_identical: bool,
}

/// Complete report returned by `oa bisect`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectResult {
    pub repo_root: String,
    pub host: HostInfo,
    pub good_ref: String,
    pub good_sha: String,
    pub bad_ref: String,
    pub bad_sha: String,
    pub bench_cmd: String,
    pub total_commits: usize,
    pub runs: usize,
    pub warmup: usize,
    pub threshold_pct: f64,
    pub alpha: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_regression_pct: Option<f64>,
    pub check_output: bool,
    pub good_stdout_sha256: String,
    pub regression_found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub culprit: Option<BisectStep>,
    pub steps: Vec<BisectStep>,
    pub summary: String,
}

/// Pure binary-search core over an ordered slice (`good..bad`, oldest-to-newest).
///
/// Evaluates the final commit (`items.len() - 1`) first so non-regressing ranges terminate
/// in 1 step. When the endpoint regresses, binary-searches `0..last` in `O(log N)` steps
/// without ever evaluating the same index twice, returning `(Some(first_bad_idx), records)`.
pub fn binary_search_first_bad<T, R, F>(
    items: &[T],
    mut eval: F,
) -> Result<(Option<usize>, Vec<R>), String>
where
    F: FnMut(usize, &T, usize) -> Result<(BisectOutcome, R), String>,
{
    if items.is_empty() {
        return Ok((None, Vec::new()));
    }
    let mut records = Vec::new();
    let last = items.len() - 1;
    let (last_outcome, last_rec) = eval(last, &items[last], 1)?;
    records.push(last_rec);
    if last_outcome == BisectOutcome::Good {
        return Ok((None, records));
    }

    let mut lo = 0usize;
    let mut hi = last;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let step_no = records.len() + 1;
        let (outcome, rec) = eval(mid, &items[mid], step_no)?;
        records.push(rec);
        match outcome {
            BisectOutcome::Bad => hi = mid,
            BisectOutcome::Good => lo = mid + 1,
        }
    }
    Ok((Some(lo), records))
}

/// Classifies a single interleaved `good` vs `commit` comparison as `Good` or `Bad`.
pub fn classify_bisect_sample(
    wall_cmp: &ComparisonStats,
    threshold_pct: f64,
    max_rss_regression_pct: Option<f64>,
    rss_delta_pct: Option<f64>,
    check_output: bool,
    outputs_identical: bool,
) -> (BisectOutcome, String) {
    let wall_delta_pct = if wall_cmp.baseline.median_ms > 1e-9 {
        ((wall_cmp.candidate.median_ms - wall_cmp.baseline.median_ms) / wall_cmp.baseline.median_ms)
            * 100.0
    } else {
        0.0
    };

    if check_output && !outputs_identical {
        return (
            BisectOutcome::Bad,
            "equivalence mismatch: stdout SHA-256 differs from good reference".to_string(),
        );
    }

    if wall_cmp.verdict == BenchVerdict::Slower {
        return (
            BisectOutcome::Bad,
            format!(
                "wall regression {:+.1}% ({:.2}x, 95% CI [{:.2}x, {:.2}x], p={:.4}, threshold >+{threshold_pct:.1}%)",
                wall_delta_pct,
                wall_cmp.paired_ratio_median,
                wall_cmp.ci95_low,
                wall_cmp.ci95_high,
                wall_cmp.mann_whitney_p
            ),
        );
    }

    if let (Some(max_rss), Some(rss_delta)) = (max_rss_regression_pct, rss_delta_pct) {
        if rss_delta.is_finite() && rss_delta > max_rss {
            return (
                BisectOutcome::Bad,
                format!(
                    "peak RSS regression {:+.1}% exceeded +{max_rss:.1}% limit",
                    rss_delta
                ),
            );
        }
    }

    (
        BisectOutcome::Good,
        format!(
            "within threshold (wall {:+.1}%, {:.2}x, p={:.4})",
            wall_delta_pct, wall_cmp.paired_ratio_median, wall_cmp.mann_whitney_p
        ),
    )
}

fn validate_pct(name: &str, v: f64) -> Result<f64, String> {
    if !v.is_finite() || v <= 0.0 {
        return Err(format!(
            "invalid {name} '{v}': must be a finite percentage > 0"
        ));
    }
    Ok(v)
}

/// Runs statistical binary search across `good_ref..bad_ref` using detached RAII shadow worktrees.
pub fn bisect_regression(params: BisectParams) -> Result<BisectResult, String> {
    if params.bench_cmd.trim().is_empty() {
        return Err("bisect requires a non-empty --bench <CMD>".to_string());
    }
    let threshold_pct = validate_pct("--threshold", params.threshold_pct)?;
    let alpha = validate_alpha(params.alpha)?;
    let max_rss_regression_pct = match params.max_rss_regression_pct {
        Some(v) => Some(validate_pct("--max-rss-regression", v)?),
        None => None,
    };
    let runs = params.runs.max(4);
    let warmup = params.warmup;
    let threshold_ratio = 1.0 + (threshold_pct / 100.0);

    let root = resolve_root(params.path.as_deref())?;
    let good_sha = git::resolve_rev(&root, &params.good_ref)?;
    let bad_sha = git::resolve_rev(&root, &params.bad_ref)?;
    let commits = git::commit_range_first_parent(&root, &good_sha, &bad_sha)?;
    let total_commits = commits.len();

    let seq = COMPARE_WT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let wt_good = std::env::temp_dir().join(format!("oa-bisect-{pid}-{seq}-good"));
    let wt_cand = std::env::temp_dir().join(format!("oa-bisect-{pid}-{seq}-cand"));

    git::ensure_shadow_worktree(&root, &wt_good, &good_sha)?;
    let guard_good = TempWorktreeGuard {
        root: root.clone(),
        worktree: wt_good.clone(),
    };
    copy_extra_files(&root, &wt_good, &params.copy_files)?;

    if let Some(ref bcmd) = params.build_cmd {
        let out = runner::run_command_with_env(bcmd, &wt_good, None, false, &params.env_vars)?;
        if out.exit_code != 0 {
            return Err(format!(
                "build failed for --good {} (exit {}): {}",
                params.good_ref,
                out.exit_code,
                snippet_output(&out.stderr, 300)
            ));
        }
    }

    let prepare_cmd = match params.prepare_cmd {
        Some(ref raw) => Some(runner::normalize_prepare_cmd(raw)?),
        None => None,
    };
    let cleanup_cmd = match params.cleanup_cmd {
        Some(ref raw) => Some(runner::normalize_cleanup_cmd(raw)?),
        None => None,
    };

    let require_rss = max_rss_regression_pct.is_some();
    let measure_rss = require_rss
        || (cfg!(target_os = "linux") && runner::has_gnu_time())
        || (cfg!(target_os = "macos") && Path::new("/usr/bin/time").is_file());

    let good_probe = runner::run_command_with_hooks(
        &params.bench_cmd,
        &wt_good,
        params.pin_core,
        true,
        &params.env_vars,
        prepare_cmd.as_deref(),
        cleanup_cmd.as_deref(),
    )?;
    if good_probe.exit_code != 0 {
        return Err(format!(
            "benchmark failed on --good {} (exit {}): {}",
            params.good_ref,
            good_probe.exit_code,
            snippet_output(&good_probe.stderr, 300)
        ));
    }
    if require_rss && good_probe.peak_rss_kb.is_none() {
        return Err(
            "--max-rss-regression requires peak RSS measurement (/usr/bin/time or python3 on Linux/macOS; python Win32 K32GetProcessMemoryInfo on Windows)"
                .to_string(),
        );
    }
    let good_stdout_sha256 = crate::sha256::sha256_hex(&good_probe.stdout);

    // Allocate the reusable candidate shadow worktree once and guard it via RAII.
    git::ensure_shadow_worktree(&root, &wt_cand, &bad_sha)?;
    let guard_cand = TempWorktreeGuard {
        root: root.clone(),
        worktree: wt_cand.clone(),
    };

    let (culprit_idx, steps) =
        binary_search_first_bad(&commits, |commit_index, commit_sha, step_no| {
            git::ensure_shadow_worktree(&root, &wt_cand, commit_sha)?;
            copy_extra_files(&root, &wt_cand, &params.copy_files)?;
            if let Some(ref bcmd) = params.build_cmd {
                let out =
                    runner::run_command_with_env(bcmd, &wt_cand, None, false, &params.env_vars)?;
                if out.exit_code != 0 {
                    return Err(format!(
                        "build failed for commit {} (exit {}): {}",
                        guard::hash_prefix(commit_sha, 10),
                        out.exit_code,
                        snippet_output(&out.stderr, 300)
                    ));
                }
            }

            let cand_probe = runner::run_command_with_hooks(
                &params.bench_cmd,
                &wt_cand,
                params.pin_core,
                true,
                &params.env_vars,
                prepare_cmd.as_deref(),
                cleanup_cmd.as_deref(),
            )?;
            if cand_probe.exit_code != 0 {
                return Err(format!(
                    "benchmark failed for commit {} (exit {}): {}",
                    guard::hash_prefix(commit_sha, 10),
                    cand_probe.exit_code,
                    snippet_output(&cand_probe.stderr, 300)
                ));
            }
            let cand_stdout_sha256 = crate::sha256::sha256_hex(&cand_probe.stdout);
            let outputs_identical = cand_stdout_sha256 == good_stdout_sha256;

            // Interleaved warmups (good vs candidate) to balance cache/thermal state.
            for w in 0..warmup {
                let (g_out, c_out) = if w % 2 == 0 {
                    let g = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_good,
                        params.pin_core,
                        false,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    let c = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_cand,
                        params.pin_core,
                        false,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    (g, c)
                } else {
                    let c = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_cand,
                        params.pin_core,
                        false,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    let g = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_good,
                        params.pin_core,
                        false,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    (g, c)
                };
                if g_out.exit_code != 0 {
                    return Err(format!(
                        "good benchmark failed during warmup {} (exit {})",
                        w + 1,
                        g_out.exit_code
                    ));
                }
                if c_out.exit_code != 0 {
                    return Err(format!(
                        "commit {} benchmark failed during warmup {} (exit {})",
                        guard::hash_prefix(commit_sha, 10),
                        w + 1,
                        c_out.exit_code
                    ));
                }
            }

            let mut good_wall = Vec::with_capacity(runs);
            let mut cand_wall = Vec::with_capacity(runs);
            let mut good_rss = Vec::new();
            let mut cand_rss = Vec::new();
            if let Some(kb) = good_probe.peak_rss_kb {
                good_rss.push(kb);
            }
            if let Some(kb) = cand_probe.peak_rss_kb {
                cand_rss.push(kb);
            }

            for r in 0..runs {
                let (g_out, c_out) = if r % 2 == 0 {
                    let g = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_good,
                        params.pin_core,
                        measure_rss,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    let c = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_cand,
                        params.pin_core,
                        measure_rss,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    (g, c)
                } else {
                    let c = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_cand,
                        params.pin_core,
                        measure_rss,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    let g = runner::run_command_with_hooks(
                        &params.bench_cmd,
                        &wt_good,
                        params.pin_core,
                        measure_rss,
                        &params.env_vars,
                        prepare_cmd.as_deref(),
                        cleanup_cmd.as_deref(),
                    )?;
                    (g, c)
                };
                if g_out.exit_code != 0 {
                    return Err(format!(
                        "good benchmark failed on run {} (exit {})",
                        r + 1,
                        g_out.exit_code
                    ));
                }
                if c_out.exit_code != 0 {
                    return Err(format!(
                        "commit {} benchmark failed on run {} (exit {})",
                        guard::hash_prefix(commit_sha, 10),
                        r + 1,
                        c_out.exit_code
                    ));
                }
                good_wall.push(g_out.wall_ms);
                cand_wall.push(c_out.wall_ms);
                if let Some(kb) = g_out.peak_rss_kb {
                    good_rss.push(kb);
                }
                if let Some(kb) = c_out.peak_rss_kb {
                    cand_rss.push(kb);
                }
            }

            let wall_cmp = stats::compare_samples(&good_wall, &cand_wall, threshold_ratio, alpha);
            let good_peak_rss_kb = median_u64(&good_rss);
            let commit_peak_rss_kb = median_u64(&cand_rss);
            let rss_delta_pct = match (good_peak_rss_kb, commit_peak_rss_kb) {
                (Some(g), Some(c)) if g > 0 => Some(((c as f64 - g as f64) / g as f64) * 100.0),
                _ => None,
            };
            let wall_delta_pct = if wall_cmp.baseline.median_ms > 1e-9 {
                ((wall_cmp.candidate.median_ms - wall_cmp.baseline.median_ms)
                    / wall_cmp.baseline.median_ms)
                    * 100.0
            } else {
                0.0
            };

            let (outcome, reason) = classify_bisect_sample(
                &wall_cmp,
                threshold_pct,
                max_rss_regression_pct,
                rss_delta_pct,
                params.check_output,
                outputs_identical,
            );
            let meta = git::commit_metadata(&root, commit_sha)?;

            let step = BisectStep {
                step: step_no,
                commit_index,
                sha: meta.sha,
                short_sha: meta.short_sha,
                author: meta.author,
                date: meta.date,
                subject: meta.subject,
                outcome,
                reason,
                good_median_ms: wall_cmp.baseline.median_ms,
                commit_median_ms: wall_cmp.candidate.median_ms,
                wall_delta_pct,
                paired_ratio_median: wall_cmp.paired_ratio_median,
                ci95_low: wall_cmp.ci95_low,
                ci95_high: wall_cmp.ci95_high,
                mann_whitney_p: wall_cmp.mann_whitney_p,
                good_peak_rss_kb,
                commit_peak_rss_kb,
                rss_delta_pct,
                stdout_sha256: cand_stdout_sha256,
                outputs_identical,
            };
            Ok((outcome, step))
        })?;

    drop(guard_cand);
    drop(guard_good);

    let culprit = culprit_idx.and_then(|ci| steps.iter().find(|s| s.commit_index == ci).cloned());
    let regression_found = culprit.is_some();
    let summary = match &culprit {
        Some(c) => format!(
            "First regressing commit: {} \"{}\" by {} ({:+.1}% wall, {:.2}x, p={:.4}; {} step(s) across {} commit(s))",
            c.short_sha,
            c.subject,
            c.author,
            c.wall_delta_pct,
            c.paired_ratio_median,
            c.mann_whitney_p,
            steps.len(),
            total_commits
        ),
        None => format!(
            "No statistically significant regression reproduced at {} vs {} (threshold >+{threshold_pct:.1}%, alpha={alpha:.3})",
            params.bad_ref, params.good_ref
        ),
    };

    Ok(BisectResult {
        repo_root: root.to_string_lossy().to_string(),
        host: runner::collect_host_info(),
        good_ref: params.good_ref,
        good_sha,
        bad_ref: params.bad_ref,
        bad_sha,
        bench_cmd: params.bench_cmd,
        total_commits,
        runs,
        warmup,
        threshold_pct,
        alpha,
        max_rss_regression_pct,
        check_output: params.check_output,
        good_stdout_sha256,
        regression_found,
        culprit,
        steps,
        summary,
    })
}

/// Renders an `oa bisect` result as GitHub-flavored Markdown.
pub fn render_bisect_markdown(res: &BisectResult) -> String {
    let mut md = String::new();
    md.push_str("## oa bisect Regression Report\n\n");
    md.push_str(&format!(
        "- Range: `{}` (`{}`) .. `{}` (`{}`) ({} commit(s))\n",
        escape_md_table_cell(&res.good_ref),
        guard::hash_prefix(&res.good_sha, 10),
        escape_md_table_cell(&res.bad_ref),
        guard::hash_prefix(&res.bad_sha, 10),
        res.total_commits
    ));
    md.push_str(&format!(
        "- Benchmark: {}\n",
        format_md_code_span(&res.bench_cmd, false)
    ));
    md.push_str(&format!(
        "- Criteria: wall > +{:.1}% (alpha={:.3}, n={} interleaved runs, warmup {}){}\n",
        res.threshold_pct,
        res.alpha,
        res.runs,
        res.warmup,
        res.max_rss_regression_pct
            .map(|r| format!(", peak RSS > +{r:.1}%"))
            .unwrap_or_default()
    ));
    md.push_str(&format!(
        "- Host: `{}` {} ({}, {} CPUs)\n\n",
        res.host.os,
        res.host.arch,
        escape_md_table_cell(&res.host.cpu_model),
        res.host.logical_cpus
    ));

    if let Some(ref c) = res.culprit {
        md.push_str("### Culprit Commit\n\n");
        md.push_str(&format!(
            "- Commit: `{}` ({})\n",
            escape_md_table_cell(&c.short_sha),
            escape_md_table_cell(&c.sha)
        ));
        md.push_str(&format!(
            "- Subject: {}\n",
            escape_md_table_cell(&c.subject)
        ));
        md.push_str(&format!(
            "- Author: {} ({})\n",
            escape_md_table_cell(&c.author),
            escape_md_table_cell(&c.date)
        ));
        md.push_str(&format!(
            "- Impact: **{:.2} ms -> {:.2} ms ({:+.1}%)**, ratio {:.2}x (95% CI [{:.2}x, {:.2}x], Mann-Whitney U `p = {:.4}`)\n",
            c.good_median_ms,
            c.commit_median_ms,
            c.wall_delta_pct,
            c.paired_ratio_median,
            c.ci95_low,
            c.ci95_high,
            c.mann_whitney_p
        ));
        if let (Some(g_rss), Some(c_rss), Some(pct)) =
            (c.good_peak_rss_kb, c.commit_peak_rss_kb, c.rss_delta_pct)
        {
            md.push_str(&format!(
                "- Peak RSS: {g_rss} KiB -> {c_rss} KiB ({pct:+.1}%)\n"
            ));
        }
        md.push('\n');
    } else {
        md.push_str(&format!(
            "### Result\n\n{}\n\n",
            escape_md_table_cell(&res.summary)
        ));
    }

    md.push_str("### Bisection Step History\n\n");
    md.push_str(
        "| Step | Commit | Subject | Outcome | Good (ms) | Commit (ms) | Wall Delta | p-value | RSS Delta | Output |\n\
         | ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |\n",
    );
    for s in &res.steps {
        let outcome = match s.outcome {
            BisectOutcome::Good => "GOOD",
            BisectOutcome::Bad => "BAD",
        };
        let rss_str = s
            .rss_delta_pct
            .map(|p| format!("{p:+.1}%"))
            .unwrap_or_else(|| "-".to_string());
        let eq_str = if s.outputs_identical {
            "identical".to_string()
        } else {
            format!("differs (`{}`)", guard::hash_prefix(&s.stdout_sha256, 10))
        };
        md.push_str(&format!(
            "| {} | `{}` | {} | **{}** | {:.2} | {:.2} | {:+.1}% | {:.4} | {} | {} |\n",
            s.step,
            escape_md_table_cell(&s.short_sha),
            escape_md_table_cell(&s.subject),
            outcome,
            s.good_median_ms,
            s.commit_median_ms,
            s.wall_delta_pct,
            s.mann_whitney_p,
            rss_str,
            eq_str
        ));
    }
    md
}

fn sanitize_bisect_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

/// Renders an `oa bisect` result as a plain-text terminal summary.
pub fn render_bisect_text(res: &BisectResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "oa bisect: {} ({}) .. {} ({}) [{} commit(s), {} step(s)]",
        res.good_ref,
        guard::hash_prefix(&res.good_sha, 10),
        res.bad_ref,
        guard::hash_prefix(&res.bad_sha, 10),
        res.total_commits,
        res.steps.len()
    );
    if let Some(ref c) = res.culprit {
        let _ = writeln!(out, "Culprit : {}  {}", c.short_sha, c.subject);
        let _ = writeln!(out, "Author  : {}  ({})", c.author, c.date);
        let _ = writeln!(
            out,
            "Impact  : {:.2} ms -> {:.2} ms ({:+.1}%, {:.2}x, 95% CI [{:.2}x, {:.2}x], p={:.4})",
            c.good_median_ms,
            c.commit_median_ms,
            c.wall_delta_pct,
            c.paired_ratio_median,
            c.ci95_low,
            c.ci95_high,
            c.mann_whitney_p
        );
        if let (Some(g_rss), Some(c_rss), Some(pct)) =
            (c.good_peak_rss_kb, c.commit_peak_rss_kb, c.rss_delta_pct)
        {
            let _ = writeln!(out, "PeakRSS : {g_rss} KiB -> {c_rss} KiB ({pct:+.1}%)");
        }
    } else {
        let _ = writeln!(out, "Result  : {}", res.summary);
    }
    let _ = writeln!(out, "Steps:");
    for s in &res.steps {
        let tag = match s.outcome {
            BisectOutcome::Good => "GOOD",
            BisectOutcome::Bad => "BAD ",
        };
        let _ = writeln!(
            out,
            "  #{} [{}] {} {:>+6.1}% ({:.2} -> {:.2} ms, p={:.4})  {}",
            s.step,
            tag,
            s.short_sha,
            s.wall_delta_pct,
            s.good_median_ms,
            s.commit_median_ms,
            s.mann_whitney_p,
            s.subject
        );
    }
    out
}

/// Renders `oa bisect` step history as strict RFC 4180 CSV.
pub fn render_bisect_csv(res: &BisectResult) -> String {
    let mut out = String::with_capacity(256 + res.steps.len() * 192);
    out.push_str(
        "step,commit_index,short_sha,sha,author,date,subject,outcome,good_median_ms,commit_median_ms,wall_delta_pct,paired_ratio_median,ci95_low,ci95_high,mann_whitney_p,good_peak_rss_kb,commit_peak_rss_kb,rss_delta_pct,outputs_identical,reason\n",
    );
    for s in &res.steps {
        let outcome = match s.outcome {
            BisectOutcome::Good => "good",
            BisectOutcome::Bad => "bad",
        };
        let g_rss = s
            .good_peak_rss_kb
            .map(|v| v.to_string())
            .unwrap_or_default();
        let c_rss = s
            .commit_peak_rss_kb
            .map(|v| v.to_string())
            .unwrap_or_default();
        let rss_delta = s
            .rss_delta_pct
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{:.4},{:.4},{:.2},{:.4},{:.4},{:.4},{:.6},{},{},{},{},{}",
            s.step,
            s.commit_index,
            escape_csv_field(&s.short_sha),
            escape_csv_field(&s.sha),
            escape_csv_field(&s.author),
            escape_csv_field(&s.date),
            escape_csv_field(&s.subject),
            outcome,
            sanitize_bisect_f64(s.good_median_ms, 0.0),
            sanitize_bisect_f64(s.commit_median_ms, 0.0),
            sanitize_bisect_f64(s.wall_delta_pct, 0.0),
            sanitize_bisect_f64(s.paired_ratio_median, 1.0),
            sanitize_bisect_f64(s.ci95_low, 1.0),
            sanitize_bisect_f64(s.ci95_high, 1.0),
            sanitize_bisect_f64(s.mann_whitney_p, 1.0),
            g_rss,
            c_rss,
            rss_delta,
            s.outputs_identical,
            escape_csv_field(&s.reason),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_search_first_bad_covers_all_range_shapes_and_edge_cases() {
        // Empty range -> None, 0 evals.
        let (culprit, evals) = binary_search_first_bad::<usize, usize, _>(&[], |idx, _, _| {
            Ok((BisectOutcome::Bad, idx))
        })
        .unwrap();
        assert_eq!(culprit, None);
        assert!(evals.is_empty());

        // 1-commit range: Bad -> culprit 0 (1 eval); Good -> None (1 eval).
        let (c1, e1) =
            binary_search_first_bad(&[10], |idx, _, _| Ok((BisectOutcome::Bad, idx))).unwrap();
        assert_eq!(c1, Some(0));
        assert_eq!(e1, vec![0]);

        let (c1g, e1g) =
            binary_search_first_bad(&[10], |idx, _, _| Ok((BisectOutcome::Good, idx))).unwrap();
        assert_eq!(c1g, None);
        assert_eq!(e1g, vec![0]);

        // 2-commit range: first bad = 0, first bad = 1, none bad.
        for first_bad in [Some(0usize), Some(1), None] {
            let (found, visited) = binary_search_first_bad(&[0, 1], |idx, _, _| {
                let out = match first_bad {
                    Some(fb) if idx >= fb => BisectOutcome::Bad,
                    _ => BisectOutcome::Good,
                };
                Ok((out, idx))
            })
            .unwrap();
            assert_eq!(found, first_bad, "2-commit case {first_bad:?}");
            let unique: std::collections::BTreeSet<usize> = visited.iter().copied().collect();
            assert_eq!(
                unique.len(),
                visited.len(),
                "no duplicate commit evaluations"
            );
        }

        // Odd (5, 7, 15) and even (4, 6, 8, 16) lengths, testing EVERY possible culprit index
        // (including immediate-first index 0 and last index n-1) plus non-regressing None!
        for len in [4usize, 5, 6, 7, 8, 15, 16] {
            let commits: Vec<usize> = (0..len).collect();
            let max_steps = 1 + (len as f64).log2().ceil() as usize;

            for first_bad in (0..len).map(Some).chain(std::iter::once(None)) {
                let (found, visited) = binary_search_first_bad(&commits, |idx, &val, step_no| {
                    assert_eq!(idx, val);
                    assert!(step_no >= 1);
                    let out = match first_bad {
                        Some(fb) if idx >= fb => BisectOutcome::Bad,
                        _ => BisectOutcome::Good,
                    };
                    Ok((out, idx))
                })
                .unwrap();

                assert_eq!(found, first_bad, "len={len}, first_bad={first_bad:?}");
                if first_bad.is_none() {
                    assert_eq!(
                        visited,
                        vec![len - 1],
                        "non-regressing range should stop after endpoint check"
                    );
                } else {
                    assert!(
                        visited.len() <= max_steps,
                        "len={len}, first_bad={first_bad:?}: took {} steps > max {max_steps}",
                        visited.len()
                    );
                    let unique: std::collections::BTreeSet<usize> =
                        visited.iter().copied().collect();
                    assert_eq!(
                        unique.len(),
                        visited.len(),
                        "len={len}, first_bad={first_bad:?}: duplicate evaluations in {visited:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn classify_bisect_sample_handles_wall_rss_equivalence_and_noise() {
        let slow = stats::compare_samples(
            &[10.0, 10.1, 10.2, 10.0, 10.1, 10.2],
            &[20.0, 20.1, 20.2, 20.0, 20.1, 20.2],
            1.05,
            0.05,
        );
        let (out_wall, reason_wall) = classify_bisect_sample(&slow, 5.0, None, None, false, true);
        assert_eq!(out_wall, BisectOutcome::Bad);
        assert!(reason_wall.contains("wall regression"));

        let same = stats::compare_samples(
            &[10.0, 10.1, 10.2, 10.0, 10.1, 10.2],
            &[10.0, 10.1, 10.2, 10.0, 10.1, 10.2],
            1.05,
            0.05,
        );
        let (out_good, _) = classify_bisect_sample(&same, 5.0, Some(10.0), Some(3.0), true, true);
        assert_eq!(out_good, BisectOutcome::Good);

        let (out_rss, reason_rss) =
            classify_bisect_sample(&same, 5.0, Some(10.0), Some(25.0), true, true);
        assert_eq!(out_rss, BisectOutcome::Bad);
        assert!(reason_rss.contains("peak RSS regression"));

        let (out_eq, reason_eq) = classify_bisect_sample(&same, 5.0, None, None, true, false);
        assert_eq!(out_eq, BisectOutcome::Bad);
        assert!(reason_eq.contains("equivalence mismatch"));
    }

    #[test]
    fn render_bisect_markdown_escapes_special_chars_and_shows_culprit() {
        let step = BisectStep {
            step: 1,
            commit_index: 2,
            sha: "1234567890abcdef".to_string(),
            short_sha: "12345678".to_string(),
            author: "Dev | `A` <dev@example.com>".to_string(),
            date: "2026-11-30T00:00:00Z".to_string(),
            subject: "refactor `hot` | slow\n# heading".to_string(),
            outcome: BisectOutcome::Bad,
            reason: "wall regression +120.0%".to_string(),
            good_median_ms: 10.0,
            commit_median_ms: 22.0,
            wall_delta_pct: 120.0,
            paired_ratio_median: 0.45,
            ci95_low: 0.43,
            ci95_high: 0.48,
            mann_whitney_p: 0.002,
            good_peak_rss_kb: Some(4096),
            commit_peak_rss_kb: Some(5120),
            rss_delta_pct: Some(25.0),
            stdout_sha256: "abcdef0123456789".to_string(),
            outputs_identical: true,
        };
        let res = BisectResult {
            repo_root: "/tmp/repo".to_string(),
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU".to_string(),
                logical_cpus: 4,
            },
            good_ref: "v1".to_string(),
            good_sha: "000011112222".to_string(),
            bad_ref: "HEAD".to_string(),
            bad_sha: "999988887777".to_string(),
            bench_cmd: "python3 `bench.py` | cat".to_string(),
            total_commits: 5,
            runs: 7,
            warmup: 1,
            threshold_pct: 5.0,
            alpha: 0.05,
            max_rss_regression_pct: Some(15.0),
            check_output: true,
            good_stdout_sha256: "abcdef0123456789".to_string(),
            regression_found: true,
            culprit: Some(step.clone()),
            steps: vec![step],
            summary: "First regressing commit: 12345678".to_string(),
        };

        let md = render_bisect_markdown(&res);
        assert!(md.contains("## oa bisect Regression Report"));
        assert!(md.contains("### Culprit Commit"));
        assert!(md.contains("refactor \\`hot\\` \\| slow # heading"));
        assert!(!md.contains("\n# heading"));
        assert!(md.contains("+120.0%"));
        assert!(md.contains("+25.0%"));

        assert_eq!(BisectFormat::parse_str("text").unwrap(), BisectFormat::Text);
        assert_eq!(
            BisectFormat::parse_str("MD").unwrap(),
            BisectFormat::Markdown
        );
        assert_eq!(BisectFormat::parse_str("csv").unwrap(), BisectFormat::Csv);
        assert_eq!(BisectFormat::parse_str("html").unwrap(), BisectFormat::Html);
        assert!(BisectFormat::parse_str("xml").is_err());

        let text = render_bisect_text(&res);
        assert!(text.contains("Culprit : 12345678"));
        assert!(text.contains("PeakRSS : 4096 KiB -> 5120 KiB (+25.0%)"));

        let csv = render_bisect_csv(&res);
        assert!(csv.starts_with("step,commit_index,short_sha,sha,"));
        assert!(csv.contains(",Dev | `A` <dev@example.com>,"));
        assert!(csv.contains("\"refactor `hot` | slow\n# heading\""));
        assert!(csv.contains(",bad,10.0000,22.0000,120.00,0.4500,"));
        assert!(!csv.contains("NaN"));
    }
}
