use std::fmt::Write as _;

use crate::guard::{hash_prefix, TamperViolation};
use crate::session::{
    BaselineRecord, CompareMatrixResult, CompareResult, EvalRecord, EvalVerdict, LedgerResponse,
    MetricTarget, SessionConfig, VerifyReport,
};
use crate::stats::BenchVerdict;
use crate::suite::{SuiteBenchStatus, SuiteReport};
use crate::trend::TrendReport;

/// Returns `true` if `c` is a legal XML 1.0 (Fifth Edition, section 2.2) character.
#[inline]
fn is_valid_xml_1_0_char(c: char) -> bool {
    matches!(
        c as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Escapes arbitrary text for safe inclusion inside XML 1.0 character data,
/// stripping characters illegal in XML 1.0 (such as NUL, BEL `\x07`, VT, FF, and other C0 controls).
pub fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if !is_valid_xml_1_0_char(c) {
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escapes arbitrary text for safe inclusion inside double-quoted XML 1.0 attribute values,
/// stripping illegal XML 1.0 control characters and encoding tabs/newlines as character references.
pub fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if !is_valid_xml_1_0_char(c) {
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out
}

#[inline]
fn sanitize_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

#[inline]
fn ms_to_secs(ms: f64) -> f64 {
    if ms.is_finite() && ms > 0.0 {
        ms / 1000.0
    } else {
        0.0
    }
}

fn metric_str(m: MetricTarget) -> &'static str {
    match m {
        MetricTarget::Wall => "wall",
        MetricTarget::Rss => "rss",
        MetricTarget::Pareto => "pareto",
    }
}

fn bench_verdict_str(v: BenchVerdict) -> &'static str {
    match v {
        BenchVerdict::Faster => "FASTER",
        BenchVerdict::Noise => "NOISE",
        BenchVerdict::Slower => "SLOWER",
    }
}

fn eval_verdict_str(v: EvalVerdict) -> &'static str {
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

enum JunitOutcome {
    Passed,
    Skipped {
        message: String,
    },
    Failed {
        rule_type: String,
        message: String,
        details: String,
    },
}

struct JunitTestCase {
    classname: String,
    name: String,
    time_secs: f64,
    properties: Vec<(String, String)>,
    outcome: JunitOutcome,
}

struct JunitSuite {
    name: String,
    properties: Vec<(String, String)>,
    cases: Vec<JunitTestCase>,
}

fn push_prop(props: &mut Vec<(String, String)>, name: &str, value: impl Into<String>) {
    props.push((name.to_string(), value.into()));
}

fn render_junit_document(root_name: &str, suites: &[JunitSuite]) -> String {
    let mut total_tests = 0usize;
    let mut total_failures = 0usize;
    let mut total_skipped = 0usize;
    let mut total_time = 0.0f64;

    let mut suite_stats = Vec::with_capacity(suites.len());
    for suite in suites {
        let tests = suite.cases.len();
        let mut failures = 0usize;
        let mut skipped = 0usize;
        let mut time = 0.0f64;
        for tc in &suite.cases {
            let t = if tc.time_secs.is_finite() && tc.time_secs >= 0.0 {
                tc.time_secs
            } else {
                0.0
            };
            time += t;
            match tc.outcome {
                JunitOutcome::Failed { .. } => failures += 1,
                JunitOutcome::Skipped { .. } => skipped += 1,
                JunitOutcome::Passed => {}
            }
        }
        total_tests += tests;
        total_failures += failures;
        total_skipped += skipped;
        total_time += time;
        suite_stats.push((tests, failures, skipped, time));
    }

    let mut out = String::with_capacity(1024);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<testsuites name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"0\" skipped=\"{}\" time=\"{:.6}\">",
        escape_xml_attr(root_name),
        total_tests,
        total_failures,
        total_skipped,
        sanitize_f64(total_time, 0.0)
    );

    for (suite, &(tests, failures, skipped, time)) in suites.iter().zip(suite_stats.iter()) {
        let _ = writeln!(
            out,
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"0\" skipped=\"{}\" time=\"{:.6}\">",
            escape_xml_attr(&suite.name),
            tests,
            failures,
            skipped,
            sanitize_f64(time, 0.0)
        );
        if !suite.properties.is_empty() {
            out.push_str("    <properties>\n");
            for (k, v) in &suite.properties {
                let _ = writeln!(
                    out,
                    "      <property name=\"{}\" value=\"{}\"/>",
                    escape_xml_attr(k),
                    escape_xml_attr(v)
                );
            }
            out.push_str("    </properties>\n");
        }
        for tc in &suite.cases {
            let tc_time = if tc.time_secs.is_finite() && tc.time_secs >= 0.0 {
                tc.time_secs
            } else {
                0.0
            };
            let has_children =
                !tc.properties.is_empty() || !matches!(tc.outcome, JunitOutcome::Passed);
            if !has_children {
                let _ = writeln!(
                    out,
                    "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.6}\"/>",
                    escape_xml_attr(&tc.classname),
                    escape_xml_attr(&tc.name),
                    tc_time
                );
                continue;
            }
            let _ = writeln!(
                out,
                "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.6}\">",
                escape_xml_attr(&tc.classname),
                escape_xml_attr(&tc.name),
                tc_time
            );
            if !tc.properties.is_empty() {
                out.push_str("      <properties>\n");
                for (k, v) in &tc.properties {
                    let _ = writeln!(
                        out,
                        "        <property name=\"{}\" value=\"{}\"/>",
                        escape_xml_attr(k),
                        escape_xml_attr(v)
                    );
                }
                out.push_str("      </properties>\n");
            }
            match &tc.outcome {
                JunitOutcome::Passed => {}
                JunitOutcome::Skipped { message } => {
                    let _ = writeln!(
                        out,
                        "      <skipped message=\"{}\"/>",
                        escape_xml_attr(message)
                    );
                }
                JunitOutcome::Failed {
                    rule_type,
                    message,
                    details,
                } => {
                    if details.is_empty() {
                        let _ = writeln!(
                            out,
                            "      <failure type=\"{}\" message=\"{}\"/>",
                            escape_xml_attr(rule_type),
                            escape_xml_attr(message)
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "      <failure type=\"{}\" message=\"{}\">{}</failure>",
                            escape_xml_attr(rule_type),
                            escape_xml_attr(message),
                            escape_xml_text(details)
                        );
                    }
                }
            }
            out.push_str("    </testcase>\n");
        }
        out.push_str("  </testsuite>\n");
    }

    out.push_str("</testsuites>\n");
    out
}

fn classify_compare_regression_rules(
    metric: MetricTarget,
    reason_text: &str,
    primary_slower: bool,
    secondary_slower: bool,
) -> (bool, bool) {
    let reason_lower = reason_text.to_ascii_lowercase();
    let is_rss = metric == MetricTarget::Rss || reason_lower.contains("rss") || secondary_slower;
    let is_wall = (metric == MetricTarget::Wall
        && !reason_lower.starts_with("rss guardrail rejected"))
        || (metric == MetricTarget::Rss && reason_lower.contains("wall guardrail"))
        || (metric == MetricTarget::Pareto && (reason_lower.contains("wall") || primary_slower));
    (is_wall || !is_rss, is_rss)
}

/// Renders a 2-way `oa compare` result as standards-compliant JUnit XML (`oa compare --format junit` / `--junit <FILE>`).
pub fn render_compare_junit(res: &CompareResult) -> String {
    let wall_stats = if res.metric == MetricTarget::Rss {
        res.secondary_stats.as_ref()
    } else {
        Some(&res.stats)
    };
    let (base_wall_ms, cand_wall_ms, wall_speedup, wall_delta_pct) = match wall_stats {
        Some(ws) => {
            let b = sanitize_f64(ws.baseline.median_ms, 0.0);
            let c = sanitize_f64(ws.candidate.median_ms, 0.0);
            let delta = if b > 1e-12 {
                ((c - b) / b) * 100.0
            } else {
                0.0
            };
            (b, c, sanitize_f64(ws.paired_ratio_median, 1.0), delta)
        }
        None => (0.0, 0.0, 1.0, 0.0),
    };
    let rss_delta_pct = match (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        (Some(a), Some(b)) if a > 0 => Some(((b as f64 - a as f64) / a as f64) * 100.0),
        _ => None,
    };

    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "metric", metric_str(res.metric));
    push_prop(&mut suite_props, "cmd_a", &res.cmd_a);
    push_prop(&mut suite_props, "cmd_b", &res.cmd_b);
    if let Some(ref bcmd) = res.bench_cmd {
        push_prop(&mut suite_props, "bench_cmd", bcmd);
    }
    push_prop(&mut suite_props, "verdict", bench_verdict_str(res.verdict));
    push_prop(
        &mut suite_props,
        "outputs_identical",
        res.outputs_identical.to_string(),
    );

    let mut props = Vec::new();
    push_prop(&mut props, "metric", metric_str(res.metric));
    push_prop(&mut props, "verdict", bench_verdict_str(res.verdict));
    push_prop(&mut props, "wall_speedup", format!("{wall_speedup:.4}"));
    push_prop(
        &mut props,
        "speedup_ratio",
        format!("{:.4}", sanitize_f64(res.stats.paired_ratio_median, 1.0)),
    );
    push_prop(
        &mut props,
        "baseline_median_ms",
        format!("{base_wall_ms:.4}"),
    );
    push_prop(
        &mut props,
        "candidate_median_ms",
        format!("{cand_wall_ms:.4}"),
    );
    push_prop(&mut props, "wall_delta_pct", format!("{wall_delta_pct:.2}"));
    push_prop(
        &mut props,
        "ci95_low",
        format!("{:.4}", sanitize_f64(res.stats.ci95_low, 1.0)),
    );
    push_prop(
        &mut props,
        "ci95_high",
        format!("{:.4}", sanitize_f64(res.stats.ci95_high, 1.0)),
    );
    push_prop(
        &mut props,
        "mann_whitney_p",
        format!("{:.6}", sanitize_f64(res.stats.mann_whitney_p, 1.0)),
    );
    push_prop(
        &mut props,
        "outputs_identical",
        res.outputs_identical.to_string(),
    );
    push_prop(&mut props, "stdout_sha256_a", &res.stdout_sha256_a);
    push_prop(&mut props, "stdout_sha256_b", &res.stdout_sha256_b);
    if let Some(ra) = res.peak_rss_a_kb {
        push_prop(&mut props, "peak_rss_a_kb", ra.to_string());
    }
    if let Some(rb) = res.peak_rss_b_kb {
        push_prop(&mut props, "peak_rss_b_kb", rb.to_string());
    }
    if let Some(delta) = rss_delta_pct {
        push_prop(
            &mut props,
            "rss_delta_pct",
            format!("{:.2}", sanitize_f64(delta, 0.0)),
        );
    }

    let mut failure_lines = Vec::new();
    let mut primary_rule: Option<&'static str> = None;

    if !res.outputs_identical {
        primary_rule = Some("OA003");
        failure_lines.push(format!(
            "OA003: Output SHA-256 mismatch between '{}' ({}) and '{}' ({})",
            res.cmd_a,
            hash_prefix(&res.stdout_sha256_a, 16),
            res.cmd_b,
            hash_prefix(&res.stdout_sha256_b, 16)
        ));
    }

    if res.verdict == BenchVerdict::Slower {
        let reason_text = res.reason.as_deref().unwrap_or(&res.stats.reason);
        let sec_slower = res
            .secondary_stats
            .as_ref()
            .map(|s| s.verdict == BenchVerdict::Slower)
            .unwrap_or(false);
        let (is_wall, is_rss) = classify_compare_regression_rules(
            res.metric,
            reason_text,
            res.stats.verdict == BenchVerdict::Slower,
            sec_slower,
        );
        if is_wall {
            if primary_rule.is_none() {
                primary_rule = Some("OA001");
            }
            failure_lines.push(format!(
                "OA001: Wall-time regression for '{}' vs '{}': {}",
                res.cmd_b, res.cmd_a, reason_text
            ));
        }
        if is_rss {
            if primary_rule.is_none() {
                primary_rule = Some("OA002");
            }
            failure_lines.push(format!(
                "OA002: Peak RSS regression for '{}' vs '{}': {}",
                res.cmd_b, res.cmd_a, reason_text
            ));
        }
    }

    if res.stats.baseline.count == 0 || res.stats.candidate.count == 0 {
        if primary_rule.is_none() {
            primary_rule = Some("OA004");
        }
        failure_lines.push(format!(
            "OA004: Missing timing samples (baseline n={}, candidate n={})",
            res.stats.baseline.count, res.stats.candidate.count
        ));
    }

    let outcome = if let Some(rule) = primary_rule {
        let message = failure_lines.first().cloned().unwrap_or_default();
        let details = failure_lines.join("\n");
        JunitOutcome::Failed {
            rule_type: rule.to_string(),
            message,
            details,
        }
    } else {
        JunitOutcome::Passed
    };

    let suite = JunitSuite {
        name: "oa.compare".to_string(),
        properties: suite_props,
        cases: vec![JunitTestCase {
            classname: "oa.compare".to_string(),
            name: format!("{} vs {}", res.cmd_b, res.cmd_a),
            time_secs: ms_to_secs(cand_wall_ms),
            properties: props,
            outcome,
        }],
    };
    render_junit_document("oa compare", &[suite])
}

/// Renders a multi-candidate `oa compare` matrix result as standards-compliant JUnit XML
/// (`oa compare --matrix ... --format junit` / `--junit <FILE>`).
pub fn render_matrix_junit(res: &CompareMatrixResult) -> String {
    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "metric", metric_str(res.metric));
    push_prop(&mut suite_props, "baseline", &res.baseline_label);
    push_prop(&mut suite_props, "fastest", &res.fastest_label);
    push_prop(&mut suite_props, "rounds", res.rounds.to_string());
    push_prop(
        &mut suite_props,
        "all_outputs_identical",
        res.all_outputs_identical.to_string(),
    );
    if let Some(ref bcmd) = res.bench_cmd {
        push_prop(&mut suite_props, "bench_cmd", bcmd);
    }

    let mut cases = Vec::with_capacity(res.candidates.len());
    for c in &res.candidates {
        let mut props = Vec::new();
        push_prop(&mut props, "rank", c.rank.to_string());
        push_prop(&mut props, "is_baseline", c.is_baseline.to_string());
        push_prop(&mut props, "metric", metric_str(res.metric));
        push_prop(&mut props, "verdict", bench_verdict_str(c.verdict));
        push_prop(
            &mut props,
            "speedup_vs_baseline",
            format!("{:.4}", sanitize_f64(c.speedup_vs_baseline, 1.0)),
        );
        push_prop(
            &mut props,
            "ci95_low",
            format!("{:.4}", sanitize_f64(c.ci95_low, 1.0)),
        );
        push_prop(
            &mut props,
            "ci95_high",
            format!("{:.4}", sanitize_f64(c.ci95_high, 1.0)),
        );
        push_prop(
            &mut props,
            "mann_whitney_p",
            format!("{:.6}", sanitize_f64(c.mann_whitney_p, 1.0)),
        );
        push_prop(
            &mut props,
            "median_wall_ms",
            format!("{:.4}", sanitize_f64(c.median_wall_ms, 0.0)),
        );
        push_prop(
            &mut props,
            "matches_baseline_output",
            c.matches_baseline_output.to_string(),
        );
        push_prop(&mut props, "stdout_sha256", &c.stdout_sha256);
        if let Some(kb) = c.peak_rss_kb {
            push_prop(&mut props, "peak_rss_kb", kb.to_string());
        }
        if let Some(delta) = c.rss_delta_pct {
            push_prop(
                &mut props,
                "rss_delta_pct",
                format!("{:.2}", sanitize_f64(delta, 0.0)),
            );
        }

        let mut failure_lines = Vec::new();
        let mut primary_rule: Option<&'static str> = None;

        if !c.is_baseline {
            if !c.matches_baseline_output {
                primary_rule = Some("OA003");
                failure_lines.push(format!(
                    "OA003: Output SHA-256 mismatch for candidate '{}' ({}) vs baseline '{}' ({})",
                    c.label,
                    hash_prefix(&c.stdout_sha256, 16),
                    res.baseline_label,
                    hash_prefix(&res.baseline_stdout_sha256, 16)
                ));
            }
            if c.verdict == BenchVerdict::Slower {
                let reason_text = c.reason.as_deref().unwrap_or("regression detected");
                let primary_slower = c
                    .vs_baseline
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
                let sec_slower = c
                    .secondary_vs_baseline
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
                let (is_wall, is_rss) = classify_compare_regression_rules(
                    res.metric,
                    reason_text,
                    primary_slower,
                    sec_slower,
                );
                if is_wall {
                    if primary_rule.is_none() {
                        primary_rule = Some("OA001");
                    }
                    failure_lines.push(format!(
                        "OA001: Wall-time regression for '{}' vs '{}': {}",
                        c.label, res.baseline_label, reason_text
                    ));
                }
                if is_rss {
                    if primary_rule.is_none() {
                        primary_rule = Some("OA002");
                    }
                    failure_lines.push(format!(
                        "OA002: Peak RSS regression for '{}' vs '{}': {}",
                        c.label, res.baseline_label, reason_text
                    ));
                }
            }
        }
        if c.summary.count == 0 {
            if primary_rule.is_none() {
                primary_rule = Some("OA004");
            }
            failure_lines.push(format!(
                "OA004: Candidate '{}' recorded zero valid timing samples",
                c.label
            ));
        }

        let outcome = if let Some(rule) = primary_rule {
            let message = failure_lines.first().cloned().unwrap_or_default();
            JunitOutcome::Failed {
                rule_type: rule.to_string(),
                message,
                details: failure_lines.join("\n"),
            }
        } else {
            JunitOutcome::Passed
        };

        cases.push(JunitTestCase {
            classname: "oa.compare.matrix".to_string(),
            name: c.label.clone(),
            time_secs: ms_to_secs(c.median_wall_ms),
            properties: props,
            outcome,
        });
    }

    let suite = JunitSuite {
        name: "oa.compare.matrix".to_string(),
        properties: suite_props,
        cases,
    };
    render_junit_document("oa compare matrix", &[suite])
}

/// Renders an `oa suite` report as standards-compliant JUnit XML (`oa suite --format junit` / `--junit <FILE>`).
pub fn render_suite_junit(rep: &SuiteReport) -> String {
    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "config_path", &rep.config_path);
    push_prop(&mut suite_props, "dry_run", rep.dry_run.to_string());
    push_prop(&mut suite_props, "passed", rep.passed.to_string());
    push_prop(
        &mut suite_props,
        "total_benches",
        rep.total_benches.to_string(),
    );
    push_prop(
        &mut suite_props,
        "selected_benches",
        rep.selected_benches.to_string(),
    );
    push_prop(
        &mut suite_props,
        "executed_benches",
        rep.executed_benches.to_string(),
    );
    push_prop(&mut suite_props, "host_os", &rep.host.os);
    push_prop(&mut suite_props, "host_arch", &rep.host.arch);

    let mut cases = Vec::with_capacity(rep.results.len() + rep.filtered_out_benches.len());
    for r in &rep.results {
        let mut props = Vec::new();
        push_prop(&mut props, "status", r.status.label());
        push_prop(&mut props, "metric", metric_str(r.metric));
        push_prop(&mut props, "runs", r.runs.to_string());
        push_prop(&mut props, "warmup", r.warmup.to_string());
        push_prop(
            &mut props,
            "threshold",
            format!("{:.2}", sanitize_f64(r.threshold, 0.0)),
        );
        push_prop(
            &mut props,
            "alpha",
            format!("{:.4}", sanitize_f64(r.alpha, 0.01)),
        );
        push_prop(&mut props, "check_output", r.check_output.to_string());
        if !r.tags.is_empty() {
            push_prop(&mut props, "tags", r.tags.join(","));
        }
        if let Some(ref b) = r.baseline {
            push_prop(&mut props, "baseline", b);
        }
        if let Some(ref snap) = r.baseline_snapshot {
            push_prop(&mut props, "baseline_snapshot", snap);
        }
        push_prop(&mut props, "candidate", &r.candidate);
        if let Some(v) = r.verdict {
            push_prop(&mut props, "verdict", bench_verdict_str(v));
        }
        if let Some(b_ms) = r.baseline_median_ms {
            push_prop(
                &mut props,
                "baseline_median_ms",
                format!("{:.4}", sanitize_f64(b_ms, 0.0)),
            );
        }
        if let Some(c_ms) = r.candidate_median_ms {
            push_prop(
                &mut props,
                "candidate_median_ms",
                format!("{:.4}", sanitize_f64(c_ms, 0.0)),
            );
        }
        if let Some(delta) = r.wall_delta_pct {
            push_prop(
                &mut props,
                "wall_delta_pct",
                format!("{:.2}", sanitize_f64(delta, 0.0)),
            );
        }
        if let Some(sp) = r.speedup_ratio {
            push_prop(
                &mut props,
                "speedup_ratio",
                format!("{:.4}", sanitize_f64(sp, 1.0)),
            );
        }
        if let Some(lo) = r.ci95_low {
            push_prop(
                &mut props,
                "ci95_low",
                format!("{:.4}", sanitize_f64(lo, 1.0)),
            );
        }
        if let Some(hi) = r.ci95_high {
            push_prop(
                &mut props,
                "ci95_high",
                format!("{:.4}", sanitize_f64(hi, 1.0)),
            );
        }
        if let Some(p) = r.mann_whitney_p {
            push_prop(
                &mut props,
                "mann_whitney_p",
                format!("{:.6}", sanitize_f64(p, 1.0)),
            );
        }
        if let Some(ra) = r.baseline_peak_rss_kib {
            push_prop(&mut props, "baseline_peak_rss_kib", ra.to_string());
        }
        if let Some(rb) = r.candidate_peak_rss_kib {
            push_prop(&mut props, "candidate_peak_rss_kib", rb.to_string());
        }
        if let Some(rd) = r.rss_delta_pct {
            push_prop(
                &mut props,
                "rss_delta_pct",
                format!("{:.2}", sanitize_f64(rd, 0.0)),
            );
        }
        if let Some(mw) = r.max_wall_ms {
            push_prop(
                &mut props,
                "max_wall_ms",
                format!("{:.2}", sanitize_f64(mw, 0.0)),
            );
        }
        if let Some(mr) = r.max_rss_kib {
            push_prop(&mut props, "max_rss_kib", mr.to_string());
        }
        if let Some(eq) = r.outputs_identical {
            push_prop(&mut props, "outputs_identical", eq.to_string());
        }

        let outcome = match r.status {
            SuiteBenchStatus::Passed | SuiteBenchStatus::Improved => JunitOutcome::Passed,
            SuiteBenchStatus::Skipped => JunitOutcome::Skipped {
                message: if rep.dry_run {
                    "skipped (dry-run)".to_string()
                } else {
                    "skipped (fail-fast)".to_string()
                },
            },
            SuiteBenchStatus::OutputMismatch
            | SuiteBenchStatus::BudgetExceeded
            | SuiteBenchStatus::Regressed
            | SuiteBenchStatus::Error => {
                let rule_type = match r.status {
                    SuiteBenchStatus::OutputMismatch => "OA003",
                    SuiteBenchStatus::BudgetExceeded => "OA005",
                    SuiteBenchStatus::Regressed => {
                        if r.rss_regressed && !r.wall_regressed {
                            "OA002"
                        } else {
                            "OA001"
                        }
                    }
                    SuiteBenchStatus::Error => "OA004",
                    _ => "OA004",
                };
                let message = r.failure_reasons.first().cloned().unwrap_or_else(|| {
                    format!("benchmark '{}' failed ({})", r.name, r.status.label())
                });
                let details = if r.failure_reasons.is_empty() {
                    message.clone()
                } else {
                    r.failure_reasons.join("\n")
                };
                JunitOutcome::Failed {
                    rule_type: rule_type.to_string(),
                    message,
                    details,
                }
            }
        };

        cases.push(JunitTestCase {
            classname: "oa.suite".to_string(),
            name: r.name.clone(),
            time_secs: ms_to_secs(r.candidate_median_ms.unwrap_or(0.0)),
            properties: props,
            outcome,
        });
    }

    for skipped_name in &rep.filtered_out_benches {
        let mut props = Vec::new();
        push_prop(&mut props, "status", "SKIPPED");
        cases.push(JunitTestCase {
            classname: "oa.suite".to_string(),
            name: skipped_name.clone(),
            time_secs: 0.0,
            properties: props,
            outcome: JunitOutcome::Skipped {
                message: "filtered out by --filter/--tag".to_string(),
            },
        });
    }

    let suite = JunitSuite {
        name: "oa.suite".to_string(),
        properties: suite_props,
        cases,
    };
    render_junit_document("oa suite", &[suite])
}

/// Renders a longitudinal `oa trend` report as standards-compliant JUnit XML
/// (`oa trend --format junit` / `--junit <FILE>`).
pub fn render_trend_junit(rep: &TrendReport) -> String {
    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "metric", metric_str(rep.metric));
    push_prop(
        &mut suite_props,
        "threshold_pct",
        format!("{:.2}", sanitize_f64(rep.threshold_pct, 0.0)),
    );
    push_prop(
        &mut suite_props,
        "alpha",
        format!("{:.4}", sanitize_f64(rep.alpha, 0.05)),
    );
    push_prop(
        &mut suite_props,
        "snapshot_count",
        rep.snapshot_count.to_string(),
    );
    push_prop(&mut suite_props, "baseline_label", &rep.baseline_label);
    push_prop(&mut suite_props, "latest_label", &rep.latest_label);
    push_prop(
        &mut suite_props,
        "latest_vs_baseline_wall_pct",
        format!("{:.2}", sanitize_f64(rep.latest_vs_baseline_wall_pct, 0.0)),
    );
    if let Some(rss_pct) = rep.latest_vs_baseline_rss_pct {
        push_prop(
            &mut suite_props,
            "latest_vs_baseline_rss_pct",
            format!("{:.2}", sanitize_f64(rss_pct, 0.0)),
        );
    }
    push_prop(
        &mut suite_props,
        "regression_count",
        rep.regression_count.to_string(),
    );
    push_prop(&mut suite_props, "regressed", rep.regressed.to_string());

    let mut cases = Vec::new();
    if rep.points.len() >= 2 {
        for idx in 1..rep.points.len() {
            let prev = &rep.points[idx - 1];
            let pt = &rep.points[idx];
            let mut props = Vec::new();
            push_prop(&mut props, "index", pt.index.to_string());
            push_prop(&mut props, "label", &pt.label);
            push_prop(&mut props, "prev_label", &prev.label);
            push_prop(&mut props, "baseline_label", &rep.baseline_label);
            push_prop(&mut props, "created_at", &pt.created_at);
            if let Some(ref sha) = pt.git_sha {
                push_prop(&mut props, "git_sha", sha);
            }
            push_prop(
                &mut props,
                "wall_median_ms",
                format!("{:.4}", sanitize_f64(pt.wall_median_ms, 0.0)),
            );
            push_prop(
                &mut props,
                "wall_delta_vs_prev_pct",
                format!("{:.2}", sanitize_f64(pt.wall_delta_vs_prev_pct, 0.0)),
            );
            push_prop(
                &mut props,
                "wall_delta_vs_base_pct",
                format!("{:.2}", sanitize_f64(pt.wall_delta_vs_base_pct, 0.0)),
            );
            push_prop(
                &mut props,
                "speedup_vs_prev",
                format!("{:.4}", sanitize_f64(pt.speedup_vs_prev, 1.0)),
            );
            push_prop(
                &mut props,
                "speedup_vs_base",
                format!("{:.4}", sanitize_f64(pt.speedup_vs_base, 1.0)),
            );
            push_prop(
                &mut props,
                "ci95_low_vs_prev",
                format!("{:.4}", sanitize_f64(pt.ci95_low_vs_prev, 1.0)),
            );
            push_prop(
                &mut props,
                "ci95_high_vs_prev",
                format!("{:.4}", sanitize_f64(pt.ci95_high_vs_prev, 1.0)),
            );
            push_prop(
                &mut props,
                "p_vs_prev",
                format!("{:.6}", sanitize_f64(pt.p_vs_prev, 1.0)),
            );
            push_prop(
                &mut props,
                "ci95_low_vs_base",
                format!("{:.4}", sanitize_f64(pt.ci95_low_vs_base, 1.0)),
            );
            push_prop(
                &mut props,
                "ci95_high_vs_base",
                format!("{:.4}", sanitize_f64(pt.ci95_high_vs_base, 1.0)),
            );
            push_prop(
                &mut props,
                "p_vs_base",
                format!("{:.6}", sanitize_f64(pt.p_vs_base, 1.0)),
            );
            push_prop(
                &mut props,
                "verdict_vs_prev",
                bench_verdict_str(pt.verdict_vs_prev),
            );
            push_prop(
                &mut props,
                "verdict_vs_base",
                bench_verdict_str(pt.verdict_vs_base),
            );
            if let Some(rss) = pt.peak_rss_median_kib {
                push_prop(&mut props, "peak_rss_median_kib", rss.to_string());
            }
            if let Some(rdp) = pt.rss_delta_vs_prev_pct {
                push_prop(
                    &mut props,
                    "rss_delta_vs_prev_pct",
                    format!("{:.2}", sanitize_f64(rdp, 0.0)),
                );
            }
            if let Some(rdb) = pt.rss_delta_vs_base_pct {
                push_prop(
                    &mut props,
                    "rss_delta_vs_base_pct",
                    format!("{:.2}", sanitize_f64(rdb, 0.0)),
                );
            }
            if let Some(eq) = pt.output_matches_baseline {
                push_prop(&mut props, "output_matches_baseline", eq.to_string());
            }

            let outcome = if pt.regressed {
                let has_wall = pt
                    .regression_reasons
                    .iter()
                    .any(|r| r.to_ascii_lowercase().starts_with("wall"));
                let has_rss = pt
                    .regression_reasons
                    .iter()
                    .any(|r| r.to_ascii_lowercase().contains("rss"));
                let rule_type = if has_wall {
                    "OA001"
                } else if has_rss || rep.metric == MetricTarget::Rss {
                    "OA002"
                } else {
                    "OA001"
                };
                let message = if pt.regression_reasons.is_empty() {
                    format!(
                        "Regression detected at '{}' ({:+.1}% vs '{}', {:+.1}% vs baseline '{}')",
                        pt.label,
                        sanitize_f64(pt.wall_delta_vs_prev_pct, 0.0),
                        prev.label,
                        sanitize_f64(pt.wall_delta_vs_base_pct, 0.0),
                        rep.baseline_label
                    )
                } else {
                    pt.regression_reasons.join("; ")
                };
                let details = format!(
                    "Snapshot '{}' (#{})\n  vs previous '{}': wall {:+.1}% ({:.2}x, p={:.4})\n  vs baseline '{}': wall {:+.1}% ({:.2}x, p={:.4})\nReasons:\n  {}",
                    pt.label,
                    pt.index,
                    prev.label,
                    sanitize_f64(pt.wall_delta_vs_prev_pct, 0.0),
                    sanitize_f64(pt.speedup_vs_prev, 1.0),
                    sanitize_f64(pt.p_vs_prev, 1.0),
                    rep.baseline_label,
                    sanitize_f64(pt.wall_delta_vs_base_pct, 0.0),
                    sanitize_f64(pt.speedup_vs_base, 1.0),
                    sanitize_f64(pt.p_vs_base, 1.0),
                    if pt.regression_reasons.is_empty() {
                        message.clone()
                    } else {
                        pt.regression_reasons.join("\n  ")
                    }
                );
                JunitOutcome::Failed {
                    rule_type: rule_type.to_string(),
                    message,
                    details,
                }
            } else {
                JunitOutcome::Passed
            };

            cases.push(JunitTestCase {
                classname: "oa.trend".to_string(),
                name: format!("{} -> {}", prev.label, pt.label),
                time_secs: ms_to_secs(pt.wall_median_ms),
                properties: props,
                outcome,
            });
        }
    } else if let Some(pt) = rep.points.first() {
        let mut props = Vec::new();
        push_prop(&mut props, "index", pt.index.to_string());
        push_prop(&mut props, "label", &pt.label);
        push_prop(
            &mut props,
            "wall_median_ms",
            format!("{:.4}", sanitize_f64(pt.wall_median_ms, 0.0)),
        );
        cases.push(JunitTestCase {
            classname: "oa.trend".to_string(),
            name: pt.label.clone(),
            time_secs: ms_to_secs(pt.wall_median_ms),
            properties: props,
            outcome: JunitOutcome::Passed,
        });
    }

    let suite = JunitSuite {
        name: "oa.trend".to_string(),
        properties: suite_props,
        cases,
    };
    render_junit_document("oa trend", &[suite])
}

/// Renders active session integrity, latest evaluation, and ledger experiments as JUnit XML
/// (`oa report --format junit` / `--junit <FILE>`).
pub fn render_session_junit(
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
    violations: &[TamperViolation],
    last_eval: Option<&EvalRecord>,
) -> String {
    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "metric", metric_str(config.metric));
    push_prop(&mut suite_props, "baseline_commit", &ledger.baseline_commit);
    push_prop(&mut suite_props, "best_commit", &ledger.best_commit);
    push_prop(
        &mut suite_props,
        "baseline_median_ms",
        format!("{:.4}", sanitize_f64(ledger.baseline_median_ms, 0.0)),
    );
    push_prop(
        &mut suite_props,
        "best_median_ms",
        format!("{:.4}", sanitize_f64(ledger.best_median_ms, 0.0)),
    );
    push_prop(
        &mut suite_props,
        "cumulative_speedup",
        format!("{:.4}", sanitize_f64(ledger.cumulative_speedup, 1.0)),
    );
    push_prop(
        &mut suite_props,
        "total_experiments",
        ledger.total_experiments.to_string(),
    );
    push_prop(
        &mut suite_props,
        "kept_count",
        ledger.kept_count.to_string(),
    );
    push_prop(
        &mut suite_props,
        "reverted_count",
        ledger.reverted_count.to_string(),
    );

    let mut cases = Vec::with_capacity(2 + ledger.entries.len());

    // 1. Cheat Guard integrity check.
    let mut guard_lines: Vec<String> = violations
        .iter()
        .map(|v| format!("OA004: Cheat Guard violation on '{}': {}", v.path, v.reason))
        .collect();
    if let Some(ev) = last_eval {
        if ev.verdict == EvalVerdict::CheatBlocked {
            if ev.tamper_violations.is_empty() && guard_lines.is_empty() {
                guard_lines.push(format!("OA004: {}", ev.reason));
            } else {
                for v in &ev.tamper_violations {
                    let line =
                        format!("OA004: Cheat Guard violation on '{}': {}", v.path, v.reason);
                    if !guard_lines.contains(&line) {
                        guard_lines.push(line);
                    }
                }
            }
        }
    }
    let mut guard_props = Vec::new();
    push_prop(
        &mut guard_props,
        "violation_count",
        guard_lines.len().to_string(),
    );
    let guard_outcome = if guard_lines.is_empty() {
        JunitOutcome::Passed
    } else {
        JunitOutcome::Failed {
            rule_type: "OA004".to_string(),
            message: guard_lines[0].clone(),
            details: guard_lines.join("\n"),
        }
    };
    cases.push(JunitTestCase {
        classname: "oa.session".to_string(),
        name: "cheat-guard".to_string(),
        time_secs: 0.0,
        properties: guard_props,
        outcome: guard_outcome,
    });

    // 2. Session summary / latest evaluation gate.
    let mut summary_props = Vec::new();
    push_prop(&mut summary_props, "metric", metric_str(config.metric));
    push_prop(
        &mut summary_props,
        "baseline_median_ms",
        format!("{:.4}", sanitize_f64(ledger.baseline_median_ms, 0.0)),
    );
    push_prop(
        &mut summary_props,
        "best_median_ms",
        format!("{:.4}", sanitize_f64(ledger.best_median_ms, 0.0)),
    );
    push_prop(
        &mut summary_props,
        "cumulative_speedup",
        format!("{:.4}", sanitize_f64(ledger.cumulative_speedup, 1.0)),
    );
    push_prop(
        &mut summary_props,
        "baseline_stdout_sha256",
        &baseline.output_snapshot.stdout_sha256,
    );

    let mut summary_time_ms = ledger.best_median_ms;
    let summary_outcome = if let Some(ev) = last_eval {
        push_prop(
            &mut summary_props,
            "last_eval_verdict",
            eval_verdict_str(ev.verdict),
        );
        if let Some(ref st) = ev.stats {
            summary_time_ms = st.candidate.median_ms;
            push_prop(
                &mut summary_props,
                "paired_ratio_median",
                format!("{:.4}", sanitize_f64(st.paired_ratio_median, 1.0)),
            );
            push_prop(
                &mut summary_props,
                "ci95_low",
                format!("{:.4}", sanitize_f64(st.ci95_low, 1.0)),
            );
            push_prop(
                &mut summary_props,
                "ci95_high",
                format!("{:.4}", sanitize_f64(st.ci95_high, 1.0)),
            );
            push_prop(
                &mut summary_props,
                "mann_whitney_p",
                format!("{:.6}", sanitize_f64(st.mann_whitney_p, 1.0)),
            );
        }
        if let Some(ra) = ev.reference_peak_rss_kb {
            push_prop(&mut summary_props, "reference_peak_rss_kb", ra.to_string());
        }
        if let Some(rb) = ev.candidate_peak_rss_kb {
            push_prop(&mut summary_props, "candidate_peak_rss_kb", rb.to_string());
        }
        match ev.verdict {
            EvalVerdict::KeepRecommended | EvalVerdict::NoiseReject => JunitOutcome::Passed,
            EvalVerdict::CheatBlocked => JunitOutcome::Failed {
                rule_type: "OA004".to_string(),
                message: ev.reason.clone(),
                details: ev.reason.clone(),
            },
            EvalVerdict::EquivalenceFail => {
                let details = ev
                    .equivalence
                    .as_ref()
                    .map(|e| e.details.as_str())
                    .unwrap_or(&ev.reason);
                let msg = format!("Equivalence gate failed: {details}");
                JunitOutcome::Failed {
                    rule_type: "OA003".to_string(),
                    message: msg.clone(),
                    details: msg,
                }
            }
            EvalVerdict::TestsFail | EvalVerdict::BuildFail => JunitOutcome::Failed {
                rule_type: "OA004".to_string(),
                message: ev.reason.clone(),
                details: ev.reason.clone(),
            },
            EvalVerdict::RegressionReject => {
                let primary_slower = ev
                    .stats
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
                let sec_slower = ev
                    .secondary_stats
                    .as_ref()
                    .map(|s| s.verdict == BenchVerdict::Slower)
                    .unwrap_or(false);
                let (is_wall, is_rss) = classify_compare_regression_rules(
                    ev.metric,
                    &ev.reason,
                    primary_slower,
                    sec_slower,
                );
                let rule_type = if is_wall {
                    "OA001"
                } else if is_rss {
                    "OA002"
                } else {
                    "OA001"
                };
                JunitOutcome::Failed {
                    rule_type: rule_type.to_string(),
                    message: ev.reason.clone(),
                    details: ev.reason.clone(),
                }
            }
        }
    } else if config.metric == MetricTarget::Wall
        && ledger.baseline_median_ms > 1e-9
        && ledger.best_median_ms > ledger.baseline_median_ms * 1.05
    {
        let ratio = sanitize_f64(ledger.baseline_median_ms / ledger.best_median_ms, 1.0);
        let msg = format!(
            "Best session median ({:.2} ms) is slower than baseline ({:.2} ms, {:.2}x)",
            sanitize_f64(ledger.best_median_ms, 0.0),
            sanitize_f64(ledger.baseline_median_ms, 0.0),
            ratio
        );
        JunitOutcome::Failed {
            rule_type: "OA001".to_string(),
            message: msg.clone(),
            details: msg,
        }
    } else {
        JunitOutcome::Passed
    };

    cases.push(JunitTestCase {
        classname: "oa.session".to_string(),
        name: "session-summary".to_string(),
        time_secs: ms_to_secs(summary_time_ms),
        properties: summary_props,
        outcome: summary_outcome,
    });

    // 3. Recorded experiment ledger entries.
    for entry in &ledger.entries {
        let mut props = Vec::new();
        push_prop(&mut props, "experiment_id", entry.id.to_string());
        push_prop(&mut props, "action", &entry.action);
        push_prop(&mut props, "verdict", &entry.verdict);
        if let Some(ref commit) = entry.commit {
            push_prop(&mut props, "commit", commit);
        }
        if let Some(sp) = entry.speedup_vs_prev {
            push_prop(
                &mut props,
                "speedup_vs_prev",
                format!("{:.4}", sanitize_f64(sp, 1.0)),
            );
        }
        if let Some(sb) = entry.speedup_vs_baseline {
            push_prop(
                &mut props,
                "speedup_vs_baseline",
                format!("{:.4}", sanitize_f64(sb, 1.0)),
            );
        }
        if let Some(lo) = entry.ci95_low {
            push_prop(
                &mut props,
                "ci95_low",
                format!("{:.4}", sanitize_f64(lo, 1.0)),
            );
        }
        if let Some(hi) = entry.ci95_high {
            push_prop(
                &mut props,
                "ci95_high",
                format!("{:.4}", sanitize_f64(hi, 1.0)),
            );
        }
        if let Some(p) = entry.mann_whitney_p {
            push_prop(
                &mut props,
                "mann_whitney_p",
                format!("{:.6}", sanitize_f64(p, 1.0)),
            );
        }
        if let Some(ms) = entry.candidate_median_ms {
            push_prop(
                &mut props,
                "candidate_median_ms",
                format!("{:.4}", sanitize_f64(ms, 0.0)),
            );
        }
        if let Some(rss) = entry.candidate_peak_rss_kb {
            push_prop(&mut props, "candidate_peak_rss_kb", rss.to_string());
        }
        if let Some(ref sha) = entry.stdout_sha256 {
            push_prop(&mut props, "stdout_sha256", sha);
        }

        let outcome = if entry.action.eq_ignore_ascii_case("revert") {
            JunitOutcome::Skipped {
                message: format!("reverted ({})", entry.verdict),
            }
        } else {
            JunitOutcome::Passed
        };

        cases.push(JunitTestCase {
            classname: "oa.session.experiment".to_string(),
            name: format!("exp-{}: {}", entry.id, entry.hypothesis),
            time_secs: ms_to_secs(entry.candidate_median_ms.unwrap_or(0.0)),
            properties: props,
            outcome,
        });
    }

    let suite = JunitSuite {
        name: "oa.session".to_string(),
        properties: suite_props,
        cases,
    };
    render_junit_document("oa session", &[suite])
}

/// Renders an `oa verify` gate report as JUnit XML (`oa verify --format junit` / `--junit <FILE>`).
pub fn render_verify_junit(rep: &VerifyReport) -> String {
    let ev = &rep.evaluation;
    let wall_stats = if ev.metric == MetricTarget::Rss {
        ev.secondary_stats.as_ref()
    } else {
        ev.stats.as_ref()
    };

    let mut suite_props = Vec::new();
    push_prop(&mut suite_props, "passed", rep.passed.to_string());
    push_prop(&mut suite_props, "verdict", eval_verdict_str(ev.verdict));
    push_prop(&mut suite_props, "metric", metric_str(ev.metric));
    push_prop(&mut suite_props, "reference_commit", &ev.reference_commit);
    push_prop(
        &mut suite_props,
        "locked_files_count",
        rep.locked_files_count.to_string(),
    );
    push_prop(
        &mut suite_props,
        "cheat_guard_ok",
        rep.cheat_guard_ok.to_string(),
    );
    if let Some(ref st) = ev.stats {
        push_prop(
            &mut suite_props,
            "paired_ratio_median",
            format!("{:.4}", sanitize_f64(st.paired_ratio_median, 1.0)),
        );
        push_prop(
            &mut suite_props,
            "ci95_low",
            format!("{:.4}", sanitize_f64(st.ci95_low, 1.0)),
        );
        push_prop(
            &mut suite_props,
            "ci95_high",
            format!("{:.4}", sanitize_f64(st.ci95_high, 1.0)),
        );
        push_prop(
            &mut suite_props,
            "mann_whitney_p",
            format!("{:.6}", sanitize_f64(st.mann_whitney_p, 1.0)),
        );
    }
    if let Some(ra) = ev.reference_peak_rss_kb {
        push_prop(&mut suite_props, "reference_peak_rss_kb", ra.to_string());
    }
    if let Some(rb) = ev.candidate_peak_rss_kb {
        push_prop(&mut suite_props, "candidate_peak_rss_kb", rb.to_string());
    }

    let mut cases = Vec::with_capacity(4);

    // 1. Cheat Guard integrity check.
    let guard_failed = !rep.cheat_guard_ok
        || !ev.tamper_violations.is_empty()
        || ev.verdict == EvalVerdict::CheatBlocked;
    let guard_outcome = if guard_failed {
        let details = if ev.tamper_violations.is_empty() {
            ev.reason.clone()
        } else {
            ev.tamper_violations
                .iter()
                .map(|v| format!("OA004: Cheat Guard violation on '{}': {}", v.path, v.reason))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let message = details.lines().next().unwrap_or(&ev.reason).to_string();
        JunitOutcome::Failed {
            rule_type: "OA004".to_string(),
            message,
            details,
        }
    } else {
        JunitOutcome::Passed
    };
    cases.push(JunitTestCase {
        classname: "oa.verify".to_string(),
        name: "cheat-guard".to_string(),
        time_secs: 0.0,
        properties: vec![(
            "locked_files_count".to_string(),
            rep.locked_files_count.to_string(),
        )],
        outcome: guard_outcome,
    });

    // 2. Build and test suite gate.
    let build_or_test_failed =
        matches!(ev.verdict, EvalVerdict::BuildFail | EvalVerdict::TestsFail)
            || ev.build_passed == Some(false)
            || ev.tests_passed == Some(false);
    let build_outcome = if build_or_test_failed {
        JunitOutcome::Failed {
            rule_type: "OA004".to_string(),
            message: ev.reason.clone(),
            details: ev.reason.clone(),
        }
    } else if ev.build_passed.is_none() && ev.tests_passed.is_none() {
        JunitOutcome::Skipped {
            message: "no build or test command configured".to_string(),
        }
    } else {
        JunitOutcome::Passed
    };
    cases.push(JunitTestCase {
        classname: "oa.verify".to_string(),
        name: "build-and-tests".to_string(),
        time_secs: 0.0,
        properties: Vec::new(),
        outcome: build_outcome,
    });

    // 3. Behavioral equivalence gate.
    let eq_outcome = if let Some(ref eq) = ev.equivalence {
        if eq.passed && ev.verdict != EvalVerdict::EquivalenceFail {
            JunitOutcome::Passed
        } else {
            let msg = format!("Equivalence gate failed: {}", eq.details);
            JunitOutcome::Failed {
                rule_type: "OA003".to_string(),
                message: msg.clone(),
                details: msg,
            }
        }
    } else if ev.verdict == EvalVerdict::EquivalenceFail {
        JunitOutcome::Failed {
            rule_type: "OA003".to_string(),
            message: ev.reason.clone(),
            details: ev.reason.clone(),
        }
    } else {
        JunitOutcome::Skipped {
            message: "equivalence check not executed before earlier gate failure".to_string(),
        }
    };
    let mut eq_props = Vec::new();
    if let Some(ref eq) = ev.equivalence {
        push_prop(&mut eq_props, "stdout_sha256", &eq.candidate_stdout_sha256);
    }
    cases.push(JunitTestCase {
        classname: "oa.verify".to_string(),
        name: "equivalence".to_string(),
        time_secs: 0.0,
        properties: eq_props,
        outcome: eq_outcome,
    });

    // 4. Statistical performance / regression gate.
    let perf_time_secs = wall_stats
        .map(|s| sanitize_f64(s.candidate.median_ms, 0.0) / 1000.0)
        .unwrap_or(0.0);
    let mut perf_props = Vec::new();
    if let Some(w) = wall_stats {
        push_prop(
            &mut perf_props,
            "baseline_median_ms",
            format!("{:.4}", sanitize_f64(w.baseline.median_ms, 0.0)),
        );
        push_prop(
            &mut perf_props,
            "candidate_median_ms",
            format!("{:.4}", sanitize_f64(w.candidate.median_ms, 0.0)),
        );
    }
    let perf_outcome = if rep.passed {
        JunitOutcome::Passed
    } else if ev.verdict == EvalVerdict::RegressionReject {
        let primary_slower = ev
            .stats
            .as_ref()
            .map(|s| s.verdict == BenchVerdict::Slower)
            .unwrap_or(false);
        let sec_slower = ev
            .secondary_stats
            .as_ref()
            .map(|s| s.verdict == BenchVerdict::Slower)
            .unwrap_or(false);
        let (is_wall, is_rss) =
            classify_compare_regression_rules(ev.metric, &ev.reason, primary_slower, sec_slower);
        let rule_type = if is_wall {
            "OA001"
        } else if is_rss {
            "OA002"
        } else {
            "OA001"
        };
        JunitOutcome::Failed {
            rule_type: rule_type.to_string(),
            message: ev.reason.clone(),
            details: ev.reason.clone(),
        }
    } else if ev.verdict == EvalVerdict::NoiseReject {
        JunitOutcome::Failed {
            rule_type: "OA001".to_string(),
            message: ev.reason.clone(),
            details: ev.reason.clone(),
        }
    } else {
        JunitOutcome::Skipped {
            message: format!("skipped after {}", eval_verdict_str(ev.verdict)),
        }
    };
    cases.push(JunitTestCase {
        classname: "oa.verify".to_string(),
        name: "performance-gate".to_string(),
        time_secs: perf_time_secs,
        properties: perf_props,
        outcome: perf_outcome,
    });

    let suite = JunitSuite {
        name: "oa.verify".to_string(),
        properties: suite_props,
        cases,
    };
    render_junit_document("oa verify", &[suite])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{EquivalencePolicy, OutputSnapshot};
    use crate::runner::HostInfo;
    use crate::session::{LedgerEntry, MatrixCandidateResult};
    use crate::stats::{ComparisonStats, SampleSummary};
    use crate::suite::SuiteBenchResult;
    use crate::trend::{TrendPoint, TrendSort};

    fn sample_summary(median_ms: f64, count: usize) -> SampleSummary {
        SampleSummary {
            count,
            min_ms: median_ms * 0.95,
            median_ms,
            mean_ms: median_ms,
            p95_ms: median_ms * 1.05,
            max_ms: median_ms * 1.1,
            mad_ms: 0.2,
            iqr_ms: 0.4,
            cv_pct: 1.0,
        }
    }

    fn sample_stats(base_ms: f64, cand_ms: f64, verdict: BenchVerdict) -> ComparisonStats {
        let ratio = if cand_ms > 0.0 {
            base_ms / cand_ms
        } else {
            1.0
        };
        ComparisonStats {
            baseline: sample_summary(base_ms, 8),
            candidate: sample_summary(cand_ms, 8),
            speedup_median: ratio,
            paired_ratio_median: ratio,
            ci95_low: ratio * 0.95,
            ci95_high: ratio * 1.05,
            mann_whitney_p: if verdict == BenchVerdict::Noise {
                0.5
            } else {
                0.001
            },
            verdict,
            reason: format!("ratio {ratio:.2}x"),
        }
    }

    #[test]
    fn xml_escaping_strips_illegal_control_chars_and_escapes_entities() {
        let hostile = "a&b <tag> \"q\" 's'\x00\x07\x08\x0b\x0c\x1f\u{fffe}\u{ffff}\t\n\r ok";
        let text = escape_xml_text(hostile);
        assert_eq!(
            text,
            "a&amp;b &lt;tag&gt; &quot;q&quot; &apos;s&apos;\t\n\r ok"
        );
        assert!(!text.contains('\x00'));
        assert!(!text.contains('\x07'));
        assert!(!text.contains('\u{fffe}'));

        let attr = escape_xml_attr(hostile);
        assert_eq!(
            attr,
            "a&amp;b &lt;tag&gt; &quot;q&quot; &apos;s&apos;&#9;&#10;&#13; ok"
        );
    }

    #[test]
    fn compare_junit_covers_pass_regression_equivalence_and_hostile_names() {
        let pass = CompareResult {
            cmd_a: "base <a&1>".to_string(),
            cmd_b: "cand \"b'2\"\x07".to_string(),
            bench_cmd: None,
            metric: MetricTarget::Wall,
            verdict: BenchVerdict::Faster,
            reason: Some("1.50x faster".to_string()),
            stats: sample_stats(30.0, 20.0, BenchVerdict::Faster),
            secondary_stats: None,
            peak_rss_a_kb: Some(10000),
            peak_rss_b_kb: Some(9000),
            heap_diff: None,
            stdout_sha256_a: "a".repeat(64),
            stdout_sha256_b: "a".repeat(64),
            outputs_identical: true,
            pair_samples: Vec::new(),
            warnings: Vec::new(),
            env_warnings: Vec::new(),
        };
        let xml_pass = render_compare_junit(&pass);
        assert!(xml_pass.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(xml_pass.contains("tests=\"1\" failures=\"0\" errors=\"0\" skipped=\"0\""));
        assert!(xml_pass.contains("name=\"wall_speedup\" value=\"1.5000\""));
        assert!(xml_pass.contains("name=\"rss_delta_pct\" value=\"-10.00\""));
        assert!(xml_pass.contains("name=\"mann_whitney_p\" value=\"0.001000\""));
        assert!(!xml_pass.contains('\x07'));
        assert!(!xml_pass.contains("<failure "));

        let reg = CompareResult {
            verdict: BenchVerdict::Slower,
            stats: sample_stats(20.0, 40.0, BenchVerdict::Slower),
            reason: Some("wall regression 0.50x".to_string()),
            ..pass.clone()
        };
        let xml_reg = render_compare_junit(&reg);
        assert!(xml_reg.contains("failures=\"1\""));
        assert!(xml_reg.contains("<failure type=\"OA001\""));

        let mismatch = CompareResult {
            outputs_identical: false,
            stdout_sha256_b: "b".repeat(64),
            ..pass
        };
        let xml_mm = render_compare_junit(&mismatch);
        assert!(xml_mm.contains("failures=\"1\""));
        assert!(xml_mm.contains("<failure type=\"OA003\""));
    }

    #[test]
    fn matrix_junit_emits_one_testcase_per_candidate_and_flags_slower() {
        let res = CompareMatrixResult {
            bench_cmd: Some("bench".to_string()),
            metric: MetricTarget::Wall,
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "test".to_string(),
                logical_cpus: 4,
            },
            baseline_label: "v1".to_string(),
            baseline_stdout_sha256: "a".repeat(64),
            rounds: 5,
            warmup: 1,
            all_outputs_identical: true,
            fastest_label: "v2".to_string(),
            candidates: vec![
                MatrixCandidateResult {
                    index: 1,
                    rank: 1,
                    label: "v2".to_string(),
                    is_baseline: false,
                    verdict: BenchVerdict::Faster,
                    reason: None,
                    summary: sample_summary(10.0, 5),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 2.0,
                    ci95_low: 1.9,
                    ci95_high: 2.1,
                    mann_whitney_p: 0.002,
                    median_wall_ms: 10.0,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(0.0),
                    stdout_sha256: "a".repeat(64),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 0,
                    rank: 2,
                    label: "v1".to_string(),
                    is_baseline: true,
                    verdict: BenchVerdict::Noise,
                    reason: None,
                    summary: sample_summary(20.0, 5),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 1.0,
                    ci95_low: 1.0,
                    ci95_high: 1.0,
                    mann_whitney_p: 1.0,
                    median_wall_ms: 20.0,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(0.0),
                    stdout_sha256: "a".repeat(64),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 2,
                    rank: 3,
                    label: "v3_slow".to_string(),
                    is_baseline: false,
                    verdict: BenchVerdict::Slower,
                    reason: Some("wall regression".to_string()),
                    summary: sample_summary(50.0, 5),
                    vs_baseline: Some(sample_stats(20.0, 50.0, BenchVerdict::Slower)),
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 0.4,
                    ci95_low: 0.35,
                    ci95_high: 0.45,
                    mann_whitney_p: 0.001,
                    median_wall_ms: 50.0,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(0.0),
                    stdout_sha256: "a".repeat(64),
                    matches_baseline_output: true,
                },
            ],
            round_samples: Vec::new(),
            warnings: Vec::new(),
            env_warnings: Vec::new(),
        };
        let xml = render_matrix_junit(&res);
        assert!(xml.contains("tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"0\""));
        assert!(xml.contains("<failure type=\"OA001\""));
    }

    #[test]
    fn suite_junit_covers_passed_budget_skipped_and_filtered_out() {
        let rep = SuiteReport {
            config_path: "oa.toml".to_string(),
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "test".to_string(),
                logical_cpus: 4,
            },
            dry_run: false,
            passed: false,
            total_benches: 3,
            selected_benches: 2,
            executed_benches: 2,
            improved_count: 0,
            passed_count: 1,
            regressed_count: 0,
            budget_exceeded_count: 1,
            output_mismatch_count: 0,
            error_count: 0,
            skipped_count: 0,
            results: vec![
                SuiteBenchResult {
                    name: "ok_bench".to_string(),
                    status: SuiteBenchStatus::Passed,
                    passed: true,
                    metric: MetricTarget::Wall,
                    runs: 5,
                    warmup: 1,
                    threshold: 5.0,
                    alpha: 0.01,
                    check_output: true,
                    baseline: Some("a".to_string()),
                    baseline_snapshot: None,
                    candidate: "b".to_string(),
                    tags: vec!["fast".to_string()],
                    max_wall_ms: Some(100.0),
                    max_rss_kib: None,
                    verdict: Some(BenchVerdict::Noise),
                    baseline_median_ms: Some(10.0),
                    candidate_median_ms: Some(10.1),
                    wall_delta_pct: Some(1.0),
                    speedup_ratio: Some(0.99),
                    ci95_low: Some(0.95),
                    ci95_high: Some(1.03),
                    mann_whitney_p: Some(0.5),
                    baseline_peak_rss_kib: Some(2048),
                    candidate_peak_rss_kib: Some(2048),
                    rss_delta_pct: Some(0.0),
                    outputs_identical: Some(true),
                    stdout_sha256_a: Some("a".repeat(64)),
                    stdout_sha256_b: Some("a".repeat(64)),
                    wall_regressed: false,
                    rss_regressed: false,
                    wall_budget_exceeded: false,
                    rss_budget_exceeded: false,
                    output_mismatch: false,
                    failure_reasons: Vec::new(),
                    warnings: Vec::new(),
                    snapshot_path: None,
                },
                SuiteBenchResult {
                    name: "over_budget".to_string(),
                    status: SuiteBenchStatus::BudgetExceeded,
                    passed: false,
                    metric: MetricTarget::Wall,
                    runs: 5,
                    warmup: 1,
                    threshold: 5.0,
                    alpha: 0.01,
                    check_output: true,
                    baseline: Some("a".to_string()),
                    baseline_snapshot: None,
                    candidate: "b".to_string(),
                    tags: Vec::new(),
                    max_wall_ms: Some(5.0),
                    max_rss_kib: None,
                    verdict: Some(BenchVerdict::Noise),
                    baseline_median_ms: Some(10.0),
                    candidate_median_ms: Some(12.0),
                    wall_delta_pct: Some(20.0),
                    speedup_ratio: Some(0.83),
                    ci95_low: Some(0.8),
                    ci95_high: Some(0.9),
                    mann_whitney_p: Some(0.02),
                    baseline_peak_rss_kib: None,
                    candidate_peak_rss_kib: None,
                    rss_delta_pct: None,
                    outputs_identical: Some(true),
                    stdout_sha256_a: None,
                    stdout_sha256_b: None,
                    wall_regressed: false,
                    rss_regressed: false,
                    wall_budget_exceeded: true,
                    rss_budget_exceeded: false,
                    output_mismatch: false,
                    failure_reasons: vec![
                        "candidate median wall time 12.00 ms exceeds max_wall_ms budget 5.00 ms"
                            .to_string(),
                    ],
                    warnings: Vec::new(),
                    snapshot_path: None,
                },
            ],
            filtered_out_benches: vec!["excluded_bench".to_string()],
            env_warnings: Vec::new(),
        };
        let xml = render_suite_junit(&rep);
        assert!(xml.contains("tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\""));
        assert!(xml.contains("<failure type=\"OA005\""));
        assert!(xml.contains("<skipped message=\"filtered out by --filter/--tag\"/>"));
    }

    #[test]
    fn trend_and_session_junit_handle_regressions_and_clean_states() {
        let mk_pt =
            |idx: usize, label: &str, ms: f64, reg: bool, reasons: Vec<String>| TrendPoint {
                index: idx,
                source_path: format!("{label}.json"),
                label: label.to_string(),
                created_at: "2026-11-30T00:00:00Z".to_string(),
                created_at_unix: 1_700_000_000 + idx as u64,
                command: "bench".to_string(),
                git_sha: Some("deadbeef".to_string()),
                host_summary: "linux x86_64".to_string(),
                sample_count: 8,
                wall_median_ms: ms,
                wall_p95_ms: ms * 1.05,
                wall_iqr_ms: 0.5,
                wall_delta_vs_base_pct: ((ms - 10.0) / 10.0) * 100.0,
                wall_delta_vs_prev_pct: if idx == 1 { 0.0 } else { 50.0 },
                speedup_vs_base: 10.0 / ms,
                speedup_vs_prev: if idx == 1 { 1.0 } else { 0.67 },
                ci95_low_vs_base: 0.6,
                ci95_high_vs_base: 0.7,
                p_vs_base: 0.001,
                verdict_vs_base: if reg {
                    BenchVerdict::Slower
                } else {
                    BenchVerdict::Noise
                },
                ci95_low_vs_prev: 0.6,
                ci95_high_vs_prev: 0.7,
                p_vs_prev: 0.001,
                verdict_vs_prev: if reg {
                    BenchVerdict::Slower
                } else {
                    BenchVerdict::Noise
                },
                peak_rss_median_kib: Some(4096),
                rss_delta_vs_base_pct: Some(0.0),
                rss_delta_vs_prev_pct: Some(0.0),
                output_matches_baseline: Some(true),
                regressed: reg,
                regression_reasons: reasons,
            };
        let trep = TrendReport {
            schema_version: 1,
            sort: TrendSort::Time,
            metric: MetricTarget::Wall,
            threshold_pct: 5.0,
            alpha: 0.05,
            snapshot_count: 3,
            baseline_label: "v1".to_string(),
            latest_label: "v3".to_string(),
            latest_vs_baseline_wall_pct: 50.0,
            latest_vs_baseline_rss_pct: Some(0.0),
            regression_count: 1,
            regressed: true,
            points: vec![
                mk_pt(1, "v1", 10.0, false, Vec::new()),
                mk_pt(2, "v2", 10.2, false, Vec::new()),
                mk_pt(
                    3,
                    "v3",
                    15.0,
                    true,
                    vec!["wall +47.1% vs previous 'v2' (p=0.0010)".to_string()],
                ),
            ],
            warnings: Vec::new(),
        };
        let txml = render_trend_junit(&trep);
        assert!(txml.contains("tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"0\""));
        assert!(txml.contains("name=\"v2 -&gt; v3\""));
        assert!(txml.contains("<failure type=\"OA001\""));

        let cfg = SessionConfig {
            version: "0.14.0".to_string(),
            created_at_unix: 1_700_000_000,
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "test".to_string(),
                logical_cpus: 4,
            },
            bench_cmd: "bench".to_string(),
            test_cmd: None,
            build_cmd: None,
            prepare_cmd: None,
            cleanup_cmd: None,
            profile_cmd: "bench".to_string(),
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            equivalence: EquivalencePolicy::default(),
            min_speedup: 1.03,
            alpha: 0.01,
            pairs: 10,
            warmup: 2,
            pin_core: None,
            initial_head: "aaa".to_string(),
            baseline_commit: "aaa".to_string(),
            best_commit: "bbb".to_string(),
            best_median_ms: 10.0,
            best_peak_rss_kb: Some(4096),
            best_cumulative_gain: Some(2.0),
            pre_session_ref: None,
        };
        let base = BaselineRecord {
            commit: "aaa".to_string(),
            timing: sample_summary(20.0, 10),
            peak_rss_kb: Some(4096),
            test_passed: Some(true),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "a".repeat(64),
                stdout_bytes: 10,
                stdout_preview: "ok".to_string(),
                output_file_hashes: std::collections::BTreeMap::new(),
            },
        };
        let ledger = LedgerResponse {
            repo_root: ".".to_string(),
            baseline_commit: "aaa".to_string(),
            best_commit: "bbb".to_string(),
            baseline_median_ms: 20.0,
            best_median_ms: 10.0,
            cumulative_speedup: 2.0,
            total_experiments: 2,
            kept_count: 1,
            reverted_count: 1,
            entries: vec![
                LedgerEntry {
                    id: 1,
                    timestamp_unix: 1_700_000_010,
                    action: "revert".to_string(),
                    verdict: "NOISE_REJECT".to_string(),
                    hypothesis: "noisy tweak".to_string(),
                    dead_end: Some("no gain".to_string()),
                    commit: None,
                    changed_files: vec!["src/a.rs".to_string()],
                    speedup_vs_prev: Some(1.01),
                    speedup_vs_baseline: Some(1.01),
                    ci95_low: Some(0.98),
                    ci95_high: Some(1.04),
                    mann_whitney_p: Some(0.4),
                    candidate_median_ms: Some(19.8),
                    candidate_peak_rss_kb: Some(4096),
                    stdout_sha256: Some("a".repeat(64)),
                },
                LedgerEntry {
                    id: 2,
                    timestamp_unix: 1_700_000_020,
                    action: "keep".to_string(),
                    verdict: "KEEP_RECOMMENDED".to_string(),
                    hypothesis: "zero-copy parse".to_string(),
                    dead_end: None,
                    commit: Some("bbb".to_string()),
                    changed_files: vec!["src/a.rs".to_string()],
                    speedup_vs_prev: Some(2.0),
                    speedup_vs_baseline: Some(2.0),
                    ci95_low: Some(1.9),
                    ci95_high: Some(2.1),
                    mann_whitney_p: Some(0.001),
                    candidate_median_ms: Some(10.0),
                    candidate_peak_rss_kb: Some(4096),
                    stdout_sha256: Some("a".repeat(64)),
                },
            ],
            pareto_frontier_ids: vec![2],
            dead_ends: vec!["no gain".to_string()],
        };
        let clean_xml = render_session_junit(&cfg, &base, &ledger, &[], None);
        assert!(clean_xml.contains("tests=\"4\" failures=\"0\" errors=\"0\" skipped=\"1\""));

        let tamper_xml = render_session_junit(
            &cfg,
            &base,
            &ledger,
            &[TamperViolation {
                path: "tests/locked.rs".to_string(),
                reason: "modified".to_string(),
            }],
            None,
        );
        assert!(tamper_xml.contains("tests=\"4\" failures=\"1\" errors=\"0\" skipped=\"1\""));
        assert!(tamper_xml.contains("<failure type=\"OA004\""));
    }

    #[test]
    fn render_verify_junit_covers_pass_and_regression_failure() {
        let mut rep = crate::session::VerifyReport {
            passed: true,
            badge: "VERIFIED: 2.00x wall".to_string(),
            locked_files_count: 1,
            cheat_guard_ok: true,
            evaluation: crate::session::EvalRecord {
                evaluated_at_unix: 1_700_000_200,
                tree_fingerprint: "deadbeef".to_string(),
                compare_against: "baseline".to_string(),
                metric: MetricTarget::Wall,
                reference_commit: "aaa".to_string(),
                verdict: EvalVerdict::KeepRecommended,
                reason: "verified".to_string(),
                tamper_violations: Vec::new(),
                build_passed: Some(true),
                tests_passed: Some(true),
                equivalence: Some(crate::guard::EquivalenceResult {
                    passed: true,
                    exit_code_match: true,
                    stdout_match: true,
                    files_match: true,
                    oracle_passed: None,
                    candidate_stdout_sha256: "a".repeat(64),
                    details: "exact".to_string(),
                }),
                stats: Some(ComparisonStats {
                    baseline: sample_summary(20.0, 15),
                    candidate: sample_summary(10.0, 15),
                    speedup_median: 2.0,
                    paired_ratio_median: 2.0,
                    ci95_low: 1.85,
                    ci95_high: 2.15,
                    mann_whitney_p: 0.0001,
                    verdict: BenchVerdict::Faster,
                    reason: "faster".to_string(),
                }),
                secondary_stats: None,
                speedup_vs_baseline: Some(2.0),
                candidate_peak_rss_kb: Some(4096),
                reference_peak_rss_kb: Some(4096),
                changed_files: vec!["src/lib.rs".to_string()],
                warnings: Vec::new(),
            },
        };
        let ok_xml = render_verify_junit(&rep);
        assert!(ok_xml.contains("name=\"oa.verify\""));
        assert!(ok_xml.contains("tests=\"4\" failures=\"0\" errors=\"0\" skipped=\"0\""));

        rep.passed = false;
        rep.evaluation.verdict = EvalVerdict::RegressionReject;
        rep.evaluation.reason = "RSS guardrail rejected candidate".to_string();
        let fail_xml = render_verify_junit(&rep);
        assert!(fail_xml.contains("tests=\"4\" failures=\"1\" errors=\"0\" skipped=\"0\""));
        assert!(fail_xml.contains("<failure type=\"OA002\""));
    }
}
