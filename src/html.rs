use std::collections::HashSet;
use std::fmt::Write as _;

use crate::bisect::{BisectOutcome, BisectResult};
use crate::guard::hash_prefix;
use crate::profile_diff::{HotspotStatus, ProfileDiffReport};
use crate::session::{
    build_session_svg_data, BaselineRecord, CompareMatrixResult, CompareResult, LedgerResponse,
    MetricTarget, SessionConfig,
};
use crate::stats::BenchVerdict;
use crate::suite::{SuiteBenchStatus, SuiteReport};
use crate::svg::{
    render_bisect_svg, render_compare_svg, render_heap_diff_svg, render_matrix_svg,
    render_profile_hotspot_diff_svg, render_session_svg, render_suite_svg,
    render_trend_sparkline_svg, SvgTheme,
};
use crate::trend::TrendReport;

fn write_escaped_html(out: &mut String, s: &str) {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        if last < i {
            out.push_str(&s[last..i]);
        }
        out.push_str(esc);
        last = i + 1;
    }
    if last < bytes.len() {
        out.push_str(&s[last..]);
    }
}

/// Strictly escapes HTML special characters (`&`, `<`, `>`, `"`, `'`) to prevent XSS.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_escaped_html(&mut out, s);
    out
}

fn sanitize_non_negative(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        0.0
    }
}

fn sanitize_ratio(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        1.0
    }
}

fn sanitize_signed(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn sanitize_prob(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn format_metric_value(val: f64, metric: MetricTarget) -> String {
    let v = sanitize_non_negative(val);
    match metric {
        MetricTarget::Wall | MetricTarget::Pareto => format!("{v:.2} ms"),
        MetricTarget::Rss => {
            if v >= 1024.0 {
                format!("{:.1} MiB", v / 1024.0)
            } else {
                format!("{v:.0} KiB")
            }
        }
    }
}

fn format_rss_kb(kb: u64) -> String {
    if kb >= 1024 {
        format!("{:.1} MiB ({kb} KiB)", kb as f64 / 1024.0)
    } else {
        format!("{kb} KiB")
    }
}

fn metric_label(metric: MetricTarget) -> &'static str {
    match metric {
        MetricTarget::Wall => "wall latency (ms)",
        MetricTarget::Rss => "peak RSS (KiB)",
        MetricTarget::Pareto => "pareto (wall + peak RSS)",
    }
}

fn verdict_badge_class(verdict: BenchVerdict) -> &'static str {
    match verdict {
        BenchVerdict::Faster => "badge-good",
        BenchVerdict::Slower => "badge-bad",
        BenchVerdict::Noise => "badge-neutral",
    }
}

fn ratio_tone_class(ratio: f64) -> &'static str {
    let r = sanitize_ratio(ratio);
    if r > 1.005 {
        "tone-good"
    } else if r < 0.995 {
        "tone-bad"
    } else {
        "tone-neutral"
    }
}

fn write_html_header(out: &mut String, title: &str, subtitle: &str, theme: SvgTheme) {
    let (
        theme_name,
        bg,
        surface,
        surface_alt,
        border,
        text,
        muted,
        good,
        good_bg,
        bad,
        bad_bg,
        warn,
        warn_bg,
        accent,
        accent_bg,
    ) = match theme {
        SvgTheme::Dark => (
            "dark",
            "#0d1117",
            "#161b22",
            "#1c2128",
            "#30363d",
            "#e6edf3",
            "#8b949e",
            "#3fb950",
            "rgba(63, 185, 80, 0.14)",
            "#f85149",
            "rgba(248, 81, 73, 0.14)",
            "#d29922",
            "rgba(210, 153, 34, 0.14)",
            "#58a6ff",
            "rgba(88, 166, 255, 0.14)",
        ),
        SvgTheme::Light => (
            "light",
            "#ffffff",
            "#f6f8fa",
            "#ffffff",
            "#d0d7de",
            "#1f2328",
            "#57606a",
            "#1a7f37",
            "rgba(26, 127, 55, 0.12)",
            "#cf222e",
            "rgba(207, 34, 46, 0.12)",
            "#9a6700",
            "rgba(154, 103, 0, 0.12)",
            "#0969da",
            "rgba(9, 105, 218, 0.12)",
        ),
    };

    let version = env!("CARGO_PKG_VERSION");

    let _ = write!(
        out,
        "<!DOCTYPE html>\n\
<html lang=\"en\" data-theme=\"{theme_name}\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
  <title>"
    );
    write_escaped_html(out, title);
    let _ = write!(
        out,
        "</title>\n\
  <style>\n\
    :root {{\n\
      --bg: {bg};\n\
      --surface: {surface};\n\
      --surface-alt: {surface_alt};\n\
      --border: {border};\n\
      --text: {text};\n\
      --muted: {muted};\n\
      --good: {good};\n\
      --good-bg: {good_bg};\n\
      --bad: {bad};\n\
      --bad-bg: {bad_bg};\n\
      --warn: {warn};\n\
      --warn-bg: {warn_bg};\n\
      --accent: {accent};\n\
      --accent-bg: {accent_bg};\n\
    }}\n\
    * {{ box-sizing: border-box; }}\n\
    body {{\n\
      margin: 0;\n\
      padding: 28px 20px 44px;\n\
      background: var(--bg);\n\
      color: var(--text);\n\
      font: 14px/1.55 -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif;\n\
    }}\n\
    .container {{ max-width: 1060px; margin: 0 auto; }}\n\
    .header {{\n\
      display: flex;\n\
      flex-wrap: wrap;\n\
      justify-content: space-between;\n\
      align-items: flex-start;\n\
      gap: 12px;\n\
      padding-bottom: 18px;\n\
      border-bottom: 1px solid var(--border);\n\
      margin-bottom: 22px;\n\
    }}\n\
    h1 {{ margin: 0 0 4px; font-size: 22px; line-height: 1.25; }}\n\
    h2 {{ margin: 26px 0 12px; font-size: 16px; line-height: 1.3; }}\n\
    .subtitle {{ margin: 0; color: var(--muted); font-size: 13px; }}\n\
    .version-pill {{\n\
      display: inline-block;\n\
      padding: 4px 10px;\n\
      border-radius: 999px;\n\
      border: 1px solid var(--border);\n\
      background: var(--surface);\n\
      color: var(--muted);\n\
      font: 600 12px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;\n\
    }}\n\
    .kpi-grid {{\n\
      display: grid;\n\
      grid-template-columns: repeat(auto-fit, minmax(215px, 1fr));\n\
      gap: 12px;\n\
      margin-bottom: 22px;\n\
    }}\n\
    .kpi-card {{\n\
      background: var(--surface);\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      padding: 14px 16px;\n\
    }}\n\
    .kpi-label {{\n\
      font-size: 11px;\n\
      text-transform: uppercase;\n\
      letter-spacing: 0.05em;\n\
      color: var(--muted);\n\
      margin-bottom: 6px;\n\
    }}\n\
    .kpi-value {{\n\
      font: 700 20px/1.2 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;\n\
      word-break: break-word;\n\
    }}\n\
    .kpi-sub {{ margin-top: 6px; font-size: 12px; color: var(--muted); }}\n\
    .tone-good {{ color: var(--good); }}\n\
    .tone-bad {{ color: var(--bad); }}\n\
    .tone-neutral {{ color: var(--text); }}\n\
    .tone-accent {{ color: var(--accent); }}\n\
    .chart-wrap {{\n\
      background: var(--surface);\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      padding: 14px;\n\
      margin-bottom: 22px;\n\
      overflow-x: auto;\n\
    }}\n\
    .chart-wrap svg {{ max-width: 100%; height: auto; display: block; margin: 0 auto; }}\n\
    .meta-panel {{\n\
      background: var(--surface);\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      padding: 14px 16px;\n\
      margin-bottom: 22px;\n\
    }}\n\
    .meta-grid {{\n\
      display: grid;\n\
      grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));\n\
      gap: 10px 18px;\n\
      margin: 0;\n\
    }}\n\
    .meta-item dt {{\n\
      font-size: 11px;\n\
      text-transform: uppercase;\n\
      letter-spacing: 0.04em;\n\
      color: var(--muted);\n\
      margin-bottom: 2px;\n\
    }}\n\
    .meta-item dd {{ margin: 0; word-break: break-word; }}\n\
    code, pre {{\n\
      font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;\n\
      font-size: 12.5px;\n\
    }}\n\
    code {{\n\
      background: var(--surface-alt);\n\
      border: 1px solid var(--border);\n\
      border-radius: 5px;\n\
      padding: 1px 5px;\n\
    }}\n\
    pre {{\n\
      background: var(--surface);\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      padding: 12px 14px;\n\
      overflow-x: auto;\n\
      margin: 0;\n\
    }}\n\
    .table-wrap {{\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      overflow-x: auto;\n\
      background: var(--surface);\n\
      margin-bottom: 20px;\n\
    }}\n\
    table {{\n\
      width: 100%;\n\
      border-collapse: collapse;\n\
      font-size: 13px;\n\
      font-variant-numeric: tabular-nums;\n\
    }}\n\
    th, td {{\n\
      padding: 9px 12px;\n\
      border-bottom: 1px solid var(--border);\n\
      text-align: left;\n\
      vertical-align: top;\n\
    }}\n\
    th {{\n\
      font-size: 11.5px;\n\
      text-transform: uppercase;\n\
      letter-spacing: 0.04em;\n\
      color: var(--muted);\n\
      background: var(--surface-alt);\n\
      white-space: nowrap;\n\
    }}\n\
    tr:last-child td {{ border-bottom: none; }}\n\
    .num {{ text-align: right; white-space: nowrap; font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }}\n\
    .badge {{\n\
      display: inline-block;\n\
      padding: 2px 8px;\n\
      border-radius: 999px;\n\
      font: 600 11.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;\n\
      white-space: nowrap;\n\
    }}\n\
    .badge-good {{ color: var(--good); background: var(--good-bg); }}\n\
    .badge-bad {{ color: var(--bad); background: var(--bad-bg); }}\n\
    .badge-warn {{ color: var(--warn); background: var(--warn-bg); }}\n\
    .badge-accent {{ color: var(--accent); background: var(--accent-bg); }}\n\
    .badge-neutral {{ color: var(--muted); background: var(--surface-alt); border: 1px solid var(--border); }}\n\
    .warnings {{\n\
      background: var(--warn-bg);\n\
      border: 1px solid var(--warn);\n\
      border-radius: 10px;\n\
      padding: 12px 16px;\n\
      margin-bottom: 20px;\n\
    }}\n\
    .warnings h2 {{ margin: 0 0 6px; font-size: 14px; color: var(--warn); }}\n\
    .warnings ul, .dead-ends ul {{ margin: 0; padding-left: 20px; }}\n\
    .dead-ends {{\n\
      background: var(--surface);\n\
      border: 1px solid var(--border);\n\
      border-radius: 10px;\n\
      padding: 12px 16px;\n\
      margin-bottom: 20px;\n\
    }}\n\
    .empty-note {{ color: var(--muted); padding: 14px 16px; margin: 0; }}\n\
    footer {{\n\
      margin-top: 28px;\n\
      padding-top: 14px;\n\
      border-top: 1px solid var(--border);\n\
      color: var(--muted);\n\
      font-size: 12px;\n\
      display: flex;\n\
      flex-wrap: wrap;\n\
      justify-content: space-between;\n\
      gap: 8px;\n\
    }}\n\
  </style>\n\
</head>\n\
<body>\n\
  <main class=\"container\">\n\
    <header class=\"header\">\n\
      <div>\n\
        <h1>"
    );
    write_escaped_html(out, title);
    out.push_str("</h1>\n<p class=\"subtitle\">");
    write_escaped_html(out, subtitle);
    let _ = write!(
        out,
        "</p>\n\
      </div>\n\
      <span class=\"version-pill\">oa v{version} | {theme_name}</span>\n\
    </header>\n"
    );
}

fn write_html_footer(out: &mut String) {
    out.push_str(
        "<footer>\n\
      <span>Generated by oa (self-contained offline HTML report)</span>\n\
      <span>Zero external dependencies | inline SVG + CSS</span>\n\
    </footer>\n\
  </main>\n\
</body>\n\
</html>\n",
    );
}

fn write_warnings_section(out: &mut String, warnings: &[String]) {
    if warnings.is_empty() {
        return;
    }
    out.push_str("    <section class=\"warnings\">\n      <h2>Warnings</h2>\n      <ul>\n");
    for w in warnings {
        out.push_str("        <li>");
        write_escaped_html(out, w);
        out.push_str("</li>\n");
    }
    out.push_str("      </ul>\n    </section>\n");
}

/// Renders a self-contained dark or light HTML report for an active `oa` optimization session.
pub fn render_session_html(
    repo_name: &str,
    config: &SessionConfig,
    baseline: &BaselineRecord,
    ledger: &LedgerResponse,
    locked_files: usize,
    theme: SvgTheme,
) -> String {
    let svg_data = build_session_svg_data(repo_name, config, baseline, ledger, locked_files);
    let chart_svg = render_session_svg(&svg_data, theme);

    let gain = sanitize_ratio(ledger.cumulative_speedup);
    let gain_tone = ratio_tone_class(gain);
    let base_ms = sanitize_non_negative(ledger.baseline_median_ms);
    let best_ms = sanitize_non_negative(ledger.best_median_ms);
    let wall_ratio = if best_ms > 1e-9 {
        sanitize_ratio(base_ms / best_ms)
    } else {
        1.0
    };

    let (rss_kpi_val, rss_kpi_sub, rss_kpi_tone) =
        match (baseline.peak_rss_kb, config.best_peak_rss_kb) {
            (Some(b), Some(best)) if b > 0 => {
                let delta = sanitize_signed(((best as f64 - b as f64) / b as f64) * 100.0);
                let tone = if best < b {
                    "tone-good"
                } else if best > b {
                    "tone-bad"
                } else {
                    "tone-neutral"
                };
                (
                    format!("{delta:+.1}%"),
                    format!("{} -> {}", format_rss_kb(b), format_rss_kb(best)),
                    tone,
                )
            }
            (Some(b), _) => (
                format_rss_kb(b),
                "baseline peak RSS".to_string(),
                "tone-neutral",
            ),
            _ => (
                "n/a".to_string(),
                "peak RSS not recorded".to_string(),
                "tone-neutral",
            ),
        };

    let sha_prefix = hash_prefix(&baseline.output_snapshot.stdout_sha256, 16);
    let base_sha = hash_prefix(&ledger.baseline_commit, 10);
    let best_sha = hash_prefix(&ledger.best_commit, 10);

    let est_cap =
        14_336 + chart_svg.len() + ledger.entries.len() * 340 + ledger.dead_ends.len() * 96;
    let mut out = String::with_capacity(est_cap);
    write_html_header(
        &mut out,
        &format!("oa Optimization Report: {repo_name}"),
        &format!(
            "Equivalence-gated optimization ledger ({} metric, baseline {} -> best {})",
            metric_label(config.metric),
            base_sha,
            best_sha
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Cumulative Gain</div>\n\
         <div class=\"kpi-value {gain_tone}\">{gain:.2}x</div>\n\
         <div class=\"kpi-sub\">Metric: "
    );
    write_escaped_html(&mut out, metric_label(config.metric));
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Median Wall Time</div>\n\
         <div class=\"kpi-value\">{best_ms:.2} ms</div>\n\
         <div class=\"kpi-sub\">Baseline {base_ms:.2} ms ({wall_ratio:.2}x)</div>\n\
         </div>\n"
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Peak RSS</div>\n\
         <div class=\"kpi-value {rss_kpi_tone}\">"
    );
    write_escaped_html(&mut out, &rss_kpi_val);
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &rss_kpi_sub);
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Experiments &amp; Locks</div>\n\
         <div class=\"kpi-value\">{} kept / {} rev</div>\n\
         <div class=\"kpi-sub\">{} Cheat Guard locked file(s)</div>\n\
         </div>\n",
        ledger.kept_count, ledger.reverted_count, locked_files
    );
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"chart-wrap\">\n");
    out.push_str(&chart_svg);
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    out.push_str("        <div class=\"meta-item\"><dt>Repository</dt><dd><code>");
    write_escaped_html(&mut out, repo_name);
    out.push_str("</code></dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Host</dt><dd><code>");
    write_escaped_html(&mut out, &config.host.os);
    out.push(' ');
    write_escaped_html(&mut out, &config.host.arch);
    out.push_str("</code> (");
    write_escaped_html(&mut out, &config.host.cpu_model);
    let _ = writeln!(out, ", {} CPUs)</dd></div>", config.host.logical_cpus);
    out.push_str("        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>");
    write_escaped_html(&mut out, &config.bench_cmd);
    out.push_str("</code></dd></div>\n");
    if let Some(ref tc) = config.test_cmd {
        out.push_str("        <div class=\"meta-item\"><dt>Test Command</dt><dd><code>");
        write_escaped_html(&mut out, tc);
        out.push_str("</code></dd></div>\n");
    }
    if let Some(ref bc) = config.build_cmd {
        out.push_str("        <div class=\"meta-item\"><dt>Build Command</dt><dd><code>");
        write_escaped_html(&mut out, bc);
        out.push_str("</code></dd></div>\n");
    }
    out.push_str("        <div class=\"meta-item\"><dt>Commits</dt><dd><code>");
    write_escaped_html(&mut out, base_sha);
    out.push_str("</code> -&gt; <code>");
    write_escaped_html(&mut out, best_sha);
    out.push_str("</code></dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Equivalence SHA-256</dt><dd><code>");
    write_escaped_html(&mut out, sha_prefix);
    let _ = writeln!(
        out,
        "</code> (exit {})</dd></div>",
        baseline.output_snapshot.exit_code
    );
    out.push_str("      </dl>\n    </section>\n");

    out.push_str("    <h2>Experiment Ledger</h2>\n    <div class=\"table-wrap\">\n");
    if ledger.entries.is_empty() {
        out.push_str("      <p class=\"empty-note\">No experiments recorded yet.</p>\n");
    } else {
        let (gain_col, med_col) = match config.metric {
            MetricTarget::Wall | MetricTarget::Pareto => ("vs Prev", "Median (ms)"),
            MetricTarget::Rss => ("Reduction", "Median (KiB)"),
        };
        let _ = write!(
            out,
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">#</th>\n\
             <th>Status</th>\n\
             <th>Hypothesis</th>\n\
             <th>Files</th>\n\
             <th class=\"num\">{gain_col}</th>\n\
             <th class=\"num\">vs Base</th>\n\
             <th>95% CI</th>\n\
             <th class=\"num\">p-value</th>\n\
             <th class=\"num\">{med_col}</th>\n\
             <th class=\"num\">Peak RSS</th>\n\
             </tr>\n        </thead>\n        <tbody>\n"
        );
        let pareto_set: HashSet<u32> = ledger.pareto_frontier_ids.iter().copied().collect();
        for e in &ledger.entries {
            let status_class = if e.action == "KEPT" {
                "badge-good"
            } else {
                "badge-neutral"
            };
            let _ = write!(
                out,
                "          <tr>\n<td class=\"num\">{}</td>\n<td><span class=\"badge {status_class}\">",
                e.id
            );
            write_escaped_html(&mut out, &e.action);
            out.push_str("</span>");
            if pareto_set.contains(&e.id) {
                out.push_str(" <span class=\"badge badge-accent\">Pareto</span>");
            }
            out.push_str("</td>\n<td>");
            write_escaped_html(&mut out, &e.hypothesis);
            out.push_str("</td>\n<td><code>");
            if e.changed_files.is_empty() {
                out.push('-');
            } else {
                for (i, f) in e.changed_files.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_escaped_html(&mut out, f);
                }
            }
            out.push_str("</code></td>\n<td class=\"num\">");
            match e.speedup_vs_prev {
                Some(v) => {
                    let _ = write!(out, "{:.2}x", sanitize_ratio(v));
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n<td class=\"num\">");
            match e.speedup_vs_baseline {
                Some(v) => {
                    let _ = write!(out, "{:.2}x", sanitize_ratio(v));
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n<td class=\"num\">");
            match (e.ci95_low, e.ci95_high) {
                (Some(lo), Some(hi)) => {
                    let _ = write!(
                        out,
                        "[{:.2}x, {:.2}x]",
                        sanitize_non_negative(lo),
                        sanitize_non_negative(hi)
                    );
                }
                _ => out.push('-'),
            }
            out.push_str("</td>\n<td class=\"num\">");
            match e.mann_whitney_p {
                Some(v) => {
                    let _ = write!(out, "{:.4}", sanitize_prob(v));
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n<td class=\"num\">");
            match e.candidate_median_ms {
                Some(v) => {
                    let _ = write!(out, "{:.2}", sanitize_non_negative(v));
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n<td class=\"num\">");
            match e.candidate_peak_rss_kb {
                Some(kb) => {
                    let _ = write!(out, "{kb} KiB");
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n</tr>\n");
        }
        out.push_str("        </tbody>\n      </table>\n");
    }
    out.push_str("    </div>\n");

    if !ledger.dead_ends.is_empty() {
        out.push_str(
            "    <h2>Dead Ends Ruled Out</h2>\n    <section class=\"dead-ends\">\n      <ul>\n",
        );
        for d in &ledger.dead_ends {
            out.push_str("        <li>");
            write_escaped_html(&mut out, d);
            out.push_str("</li>\n");
        }
        out.push_str("      </ul>\n    </section>\n");
    }

    out.push_str("    <h2>Reproduce</h2>\n    <pre><code>oa verify\noa evaluate --against baseline</code></pre>\n");
    write_html_footer(&mut out);
    out
}

/// Renders a self-contained dark or light HTML report for a 2-way `oa compare` run.
pub fn render_compare_html(res: &CompareResult, theme: SvgTheme) -> String {
    let chart_svg = render_compare_svg(res, theme);
    let unit = res.metric.unit();
    let ratio = sanitize_ratio(res.stats.paired_ratio_median);
    let ci_lo = sanitize_non_negative(res.stats.ci95_low);
    let ci_hi = sanitize_non_negative(res.stats.ci95_high);
    let p_val = sanitize_prob(res.stats.mann_whitney_p);
    let base_med = sanitize_non_negative(res.stats.baseline.median_ms);
    let cand_med = sanitize_non_negative(res.stats.candidate.median_ms);
    let base_mean = sanitize_non_negative(res.stats.baseline.mean_ms);
    let cand_mean = sanitize_non_negative(res.stats.candidate.mean_ms);
    let base_min = sanitize_non_negative(res.stats.baseline.min_ms);
    let cand_min = sanitize_non_negative(res.stats.candidate.min_ms);
    let base_p95 = sanitize_non_negative(res.stats.baseline.p95_ms);
    let cand_p95 = sanitize_non_negative(res.stats.candidate.p95_ms);
    let base_max = sanitize_non_negative(res.stats.baseline.max_ms);
    let cand_max = sanitize_non_negative(res.stats.candidate.max_ms);
    let base_mad = sanitize_non_negative(res.stats.baseline.mad_ms);
    let cand_mad = sanitize_non_negative(res.stats.candidate.mad_ms);
    let base_iqr = sanitize_non_negative(res.stats.baseline.iqr_ms);
    let cand_iqr = sanitize_non_negative(res.stats.candidate.iqr_ms);
    let base_cv = sanitize_non_negative(res.stats.baseline.cv_pct);
    let cand_cv = sanitize_non_negative(res.stats.candidate.cv_pct);

    let verdict_class = verdict_badge_class(res.verdict);
    let gain_tone = match res.verdict {
        BenchVerdict::Faster => "tone-good",
        BenchVerdict::Slower => "tone-bad",
        BenchVerdict::Noise => ratio_tone_class(ratio),
    };

    let (rss_kpi_val, rss_kpi_sub, rss_kpi_tone) = match (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        (Some(a), Some(b)) if a > 0 => {
            let pct = sanitize_signed(((b as f64 - a as f64) / a as f64) * 100.0);
            let tone = if b < a {
                "tone-good"
            } else if b > a {
                "tone-bad"
            } else {
                "tone-neutral"
            };
            (
                format!("{pct:+.1}%"),
                format!("{} -> {}", format_rss_kb(a), format_rss_kb(b)),
                tone,
            )
        }
        _ => (
            "n/a".to_string(),
            "peak RSS unavailable".to_string(),
            "tone-neutral",
        ),
    };

    let eq_tone = if res.outputs_identical {
        "tone-good"
    } else {
        "tone-bad"
    };
    let eq_val = if res.outputs_identical {
        "Identical"
    } else {
        "Differs"
    };
    let sha_a_short = hash_prefix(&res.stdout_sha256_a, 16);
    let sha_b_short = hash_prefix(&res.stdout_sha256_b, 16);

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare: {b}"))
        .unwrap_or_else(|| "oa compare report".to_string());
    let mut out = String::with_capacity(14_336 + chart_svg.len() + res.pair_samples.len() * 140);
    write_html_header(
        &mut out,
        &title,
        &format!(
            "Balanced interleaved A/B benchmark ({} metric, Mann-Whitney U + 95% bootstrap CI)",
            metric_label(res.metric)
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Paired Ratio</div>\n\
         <div class=\"kpi-value {gain_tone}\">{ratio:.2}x</div>\n\
         <div class=\"kpi-sub\">95% CI [{ci_lo:.2}x, {ci_hi:.2}x] | p={p_val:.4}</div>\n\
         </div>\n"
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Verdict</div>\n\
         <div class=\"kpi-value\"><span class=\"badge {verdict_class}\">{:?}</span></div>\n\
         <div class=\"kpi-sub\">n={} balanced interleaved pairs</div>\n\
         </div>\n",
        res.verdict, res.stats.baseline.count
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Median ({unit})</div>\n\
         <div class=\"kpi-value\">{} -&gt; {}</div>\n\
         <div class=\"kpi-sub\">Metric: {}</div>\n\
         </div>\n",
        escape_html(&format_metric_value(base_med, res.metric)),
        escape_html(&format_metric_value(cand_med, res.metric)),
        escape_html(metric_label(res.metric))
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Peak RSS / Output</div>\n\
         <div class=\"kpi-value {rss_kpi_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">{} | <span class=\"{eq_tone}\">{eq_val}</span></div>\n\
         </div>\n",
        escape_html(&rss_kpi_val),
        escape_html(&rss_kpi_sub)
    );
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"chart-wrap\">\n");
    out.push_str(&chart_svg);
    out.push_str("    </section>\n");

    if let Some(ref hd) = res.heap_diff {
        let heap_svg = render_heap_diff_svg(res, hd, theme);
        out.push_str("    <h2>Peak-Live Heap Diff</h2>\n    <section class=\"chart-wrap\">\n");
        out.push_str(&heap_svg);
        out.push_str("    </section>\n");
        if !hd.sites.is_empty() {
            out.push_str(
                "    <div class=\"table-wrap\">\n      <table>\n        <thead>\n          <tr>\n\
                 <th>Allocation Site</th>\n\
                 <th class=\"num\">Before (KiB)</th>\n\
                 <th class=\"num\">After (KiB)</th>\n\
                 <th class=\"num\">Delta (KiB)</th>\n\
                 <th class=\"num\">Delta %</th>\n\
                 </tr>\n        </thead>\n        <tbody>\n",
            );
            for s in hd.sites.iter().take(12) {
                out.push_str("          <tr>\n<td><code>");
                write_escaped_html(&mut out, &s.site);
                let _ = write!(
                    out,
                    "</code></td>\n<td class=\"num\">{:.1}</td>\n<td class=\"num\">{:.1}</td>\n<td class=\"num\">{:+.1}</td>\n<td class=\"num\">{:+.1}%</td>\n</tr>\n",
                    sanitize_non_negative(s.before_kb),
                    sanitize_non_negative(s.after_kb),
                    sanitize_signed(s.delta_kb),
                    sanitize_signed(s.delta_pct)
                );
            }
            out.push_str("        </tbody>\n      </table>\n    </div>\n");
        }
    }

    write_warnings_section(&mut out, &res.warnings);

    out.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    if let Some(ref bcmd) = res.bench_cmd {
        out.push_str("        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>");
        write_escaped_html(&mut out, bcmd);
        out.push_str("</code></dd></div>\n");
    }
    out.push_str("        <div class=\"meta-item\"><dt>Baseline (A)</dt><dd><code>");
    write_escaped_html(&mut out, &res.cmd_a);
    out.push_str("</code></dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Candidate (B)</dt><dd><code>");
    write_escaped_html(&mut out, &res.cmd_b);
    out.push_str("</code></dd></div>\n");
    let _ = write!(
        out,
        "        <div class=\"meta-item\"><dt>Output Equivalence</dt><dd><span class=\"{eq_tone}\">{eq_val}</span> (A <code>"
    );
    write_escaped_html(&mut out, sha_a_short);
    out.push_str("</code>, B <code>");
    write_escaped_html(&mut out, sha_b_short);
    out.push_str("</code>)</dd></div>\n");
    if let Some(ref reason) = res.reason {
        out.push_str("        <div class=\"meta-item\"><dt>Statistical Summary</dt><dd>");
        write_escaped_html(&mut out, reason);
        out.push_str("</dd></div>\n");
    }
    out.push_str("      </dl>\n    </section>\n");

    out.push_str("    <h2>Distribution Summary</h2>\n    <div class=\"table-wrap\">\n");
    let _ = write!(
        out,
        "      <table>\n        <thead>\n          <tr>\n\
         <th>Statistic</th>\n\
         <th class=\"num\">Baseline (A)</th>\n\
         <th class=\"num\">Candidate (B)</th>\n\
         </tr>\n        </thead>\n        <tbody>\n\
         <tr><td>Median ({unit})</td><td class=\"num\">{base_med:.2}</td><td class=\"num\">{cand_med:.2}</td></tr>\n\
         <tr><td>Mean ({unit})</td><td class=\"num\">{base_mean:.2}</td><td class=\"num\">{cand_mean:.2}</td></tr>\n\
         <tr><td>Min / p95 / Max ({unit})</td><td class=\"num\">{base_min:.2} / {base_p95:.2} / {base_max:.2}</td><td class=\"num\">{cand_min:.2} / {cand_p95:.2} / {cand_max:.2}</td></tr>\n\
         <tr><td>MAD / IQR ({unit})</td><td class=\"num\">{base_mad:.2} / {base_iqr:.2}</td><td class=\"num\">{cand_mad:.2} / {cand_iqr:.2}</td></tr>\n\
         <tr><td>CV (%)</td><td class=\"num\">{base_cv:.1}%</td><td class=\"num\">{cand_cv:.1}%</td></tr>\n"
    );
    if let (Some(a), Some(b)) = (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        let _ = writeln!(
            out,
            "          <tr><td>Peak RSS</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            escape_html(&format_rss_kb(a)),
            escape_html(&format_rss_kb(b))
        );
    }
    out.push_str("        </tbody>\n      </table>\n    </div>\n");

    out.push_str("    <h2>Interleaved Pair Samples</h2>\n    <div class=\"table-wrap\">\n");
    if res.pair_samples.is_empty() {
        out.push_str("      <p class=\"empty-note\">No per-pair sample breakdown recorded.</p>\n");
    } else {
        let _ = write!(
            out,
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">Pair</th>\n\
             <th>Order</th>\n\
             <th class=\"num\">Baseline ({unit})</th>\n\
             <th class=\"num\">Candidate ({unit})</th>\n\
             <th class=\"num\">Ratio (A/B)</th>\n\
             </tr>\n        </thead>\n        <tbody>\n"
        );
        for s in &res.pair_samples {
            let _ = write!(
                out,
                "          <tr>\n<td class=\"num\">{}</td>\n<td><code>",
                s.pair
            );
            write_escaped_html(&mut out, &s.order);
            let _ = write!(
                out,
                "</code></td>\n<td class=\"num\">{:.3}</td>\n<td class=\"num\">{:.3}</td>\n<td class=\"num\">{:.3}x</td>\n</tr>\n",
                sanitize_non_negative(s.value_a),
                sanitize_non_negative(s.value_b),
                sanitize_ratio(s.ratio)
            );
        }
        out.push_str("        </tbody>\n      </table>\n");
    }
    out.push_str("    </div>\n");
    write_html_footer(&mut out);
    out
}

/// Renders a self-contained dark or light HTML report for a multi-candidate `oa compare` matrix.
pub fn render_matrix_html(res: &CompareMatrixResult, theme: SvgTheme) -> String {
    let chart_svg = render_matrix_svg(res, theme);
    let unit = res.metric.unit();
    let has_rss = res.candidates.iter().any(|c| c.peak_rss_kb.is_some());

    let top = res.candidates.first();
    let top_gain = top
        .map(|c| sanitize_ratio(c.speedup_vs_baseline))
        .unwrap_or(1.0);
    let top_ci_lo = top
        .map(|c| sanitize_non_negative(c.ci95_low))
        .unwrap_or(1.0);
    let top_ci_hi = top
        .map(|c| sanitize_non_negative(c.ci95_high))
        .unwrap_or(1.0);
    let top_p = top.map(|c| sanitize_prob(c.mann_whitney_p)).unwrap_or(1.0);
    let top_med = top
        .map(|c| sanitize_non_negative(c.summary.median_ms))
        .unwrap_or(0.0);
    let top_tone = top
        .map(|c| {
            if c.is_baseline {
                "tone-neutral"
            } else if c.verdict == BenchVerdict::Slower {
                "tone-bad"
            } else {
                ratio_tone_class(c.speedup_vs_baseline)
            }
        })
        .unwrap_or("tone-neutral");

    let eq_tone = if res.all_outputs_identical {
        "tone-good"
    } else {
        "tone-bad"
    };
    let eq_label = if res.all_outputs_identical {
        "All Identical"
    } else {
        "Output Differs"
    };
    let base_sha = hash_prefix(&res.baseline_stdout_sha256, 16);

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare matrix: {b}"))
        .unwrap_or_else(|| "oa compare matrix report".to_string());
    let mut out = String::with_capacity(
        16_384
            + chart_svg.len()
            + res.candidates.len() * 320
            + res.round_samples.len() * (80 + res.candidates.len() * 40),
    );
    write_html_header(
        &mut out,
        &title,
        &format!(
            "Balanced round-robin comparison across {} candidates ({} metric)",
            res.candidates.len(),
            metric_label(res.metric)
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    out.push_str(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Rank #1 (Fastest)</div>\n\
         <div class=\"kpi-value\">",
    );
    write_escaped_html(&mut out, &res.fastest_label);
    out.push_str("</div>\n<div class=\"kpi-sub\">Median ");
    write_escaped_html(&mut out, &format_metric_value(top_med, res.metric));
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Best vs Baseline</div>\n\
         <div class=\"kpi-value {top_tone}\">{top_gain:.2}x</div>\n\
         <div class=\"kpi-sub\">95% CI [{top_ci_lo:.2}x, {top_ci_hi:.2}x] | p={top_p:.4}</div>\n\
         </div>\n"
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Matrix Schedule</div>\n\
         <div class=\"kpi-value\">{} x {}</div>\n\
         <div class=\"kpi-sub\">{} candidates, {} round-robin rounds (warmup {})</div>\n\
         </div>\n",
        res.candidates.len(),
        res.rounds,
        res.candidates.len(),
        res.rounds,
        res.warmup
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Equivalence Gate</div>\n\
         <div class=\"kpi-value {eq_tone}\">{eq_label}</div>\n\
         <div class=\"kpi-sub\">Baseline SHA-256 <code>"
    );
    write_escaped_html(&mut out, base_sha);
    out.push_str("</code></div>\n</div>\n");
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"chart-wrap\">\n");
    out.push_str(&chart_svg);
    out.push_str("    </section>\n");

    write_warnings_section(&mut out, &res.warnings);

    out.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    out.push_str("        <div class=\"meta-item\"><dt>Host</dt><dd><code>");
    write_escaped_html(&mut out, &res.host.os);
    out.push(' ');
    write_escaped_html(&mut out, &res.host.arch);
    out.push_str("</code> (");
    write_escaped_html(&mut out, &res.host.cpu_model);
    let _ = writeln!(out, ", {} CPUs)</dd></div>", res.host.logical_cpus);
    out.push_str("        <div class=\"meta-item\"><dt>Metric</dt><dd>");
    write_escaped_html(&mut out, metric_label(res.metric));
    out.push_str("</dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Reference Baseline</dt><dd><code>");
    write_escaped_html(&mut out, &res.baseline_label);
    out.push_str("</code></dd></div>\n");
    if let Some(ref bcmd) = res.bench_cmd {
        out.push_str("        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>");
        write_escaped_html(&mut out, bcmd);
        out.push_str("</code></dd></div>\n");
    }
    out.push_str("        <div class=\"meta-item\"><dt>Baseline SHA-256</dt><dd><code>");
    write_escaped_html(&mut out, base_sha);
    out.push_str("</code></dd></div>\n");
    out.push_str("      </dl>\n    </section>\n");

    out.push_str("    <h2>Ranked Candidates</h2>\n    <div class=\"table-wrap\">\n");
    let _ = write!(
        out,
        "      <table>\n        <thead>\n          <tr>\n\
         <th class=\"num\">Rank</th>\n\
         <th>Candidate</th>\n\
         <th class=\"num\">Median ({unit})</th>\n\
         <th class=\"num\">p95 / MAD ({unit})</th>\n\
         <th class=\"num\">vs Baseline</th>\n\
         <th class=\"num\">95% CI</th>\n\
         <th class=\"num\">p-value</th>\n"
    );
    if has_rss {
        out.push_str("            <th class=\"num\">Peak RSS</th>\n");
    }
    out.push_str(
        "            <th>Output</th>\n\
         <th>Verdict</th>\n\
         </tr>\n        </thead>\n        <tbody>\n",
    );

    for c in &res.candidates {
        let med = sanitize_non_negative(c.summary.median_ms);
        let p95 = sanitize_non_negative(c.summary.p95_ms);
        let mad = sanitize_non_negative(c.summary.mad_ms);
        let ratio = sanitize_ratio(c.speedup_vs_baseline);
        let ci_lo = sanitize_non_negative(c.ci95_low);
        let ci_hi = sanitize_non_negative(c.ci95_high);
        let pval = sanitize_prob(c.mann_whitney_p);

        let ratio_class = if c.is_baseline {
            "tone-neutral"
        } else if c.verdict == BenchVerdict::Slower {
            "tone-bad"
        } else {
            ratio_tone_class(ratio)
        };

        let _ = write!(
            out,
            "          <tr>\n<td class=\"num\">#{}</td>\n<td><code>",
            c.rank
        );
        write_escaped_html(&mut out, &c.label);
        let _ = write!(
            out,
            "</code></td>\n<td class=\"num\">{med:.2}</td>\n<td class=\"num\">{p95:.2} / {mad:.2}</td>\n<td class=\"num {ratio_class}\">"
        );
        if c.is_baseline {
            out.push_str("1.00x (base)");
        } else {
            let _ = write!(out, "{ratio:.2}x");
        }
        out.push_str("</td>\n<td class=\"num\">");
        if c.is_baseline {
            out.push('-');
        } else {
            let _ = write!(out, "[{ci_lo:.2}x, {ci_hi:.2}x]");
        }
        out.push_str("</td>\n<td class=\"num\">");
        if c.is_baseline {
            out.push('-');
        } else {
            let _ = write!(out, "{pval:.4}");
        }
        out.push_str("</td>\n");
        if has_rss {
            out.push_str("            <td class=\"num\">");
            match (c.peak_rss_kb, c.rss_delta_pct, c.is_baseline) {
                (Some(kb), _, true) => {
                    let _ = write!(out, "{kb} KiB");
                }
                (Some(kb), Some(pct), false) => {
                    let _ = write!(out, "{kb} KiB ({:+.1}%)", sanitize_signed(pct));
                }
                (Some(kb), None, false) => {
                    let _ = write!(out, "{kb} KiB");
                }
                _ => out.push('-'),
            }
            out.push_str("</td>\n");
        }
        out.push_str("            <td>");
        if c.is_baseline {
            out.push_str("<code>");
            write_escaped_html(&mut out, hash_prefix(&c.stdout_sha256, 12));
            out.push_str("</code>");
        } else if c.matches_baseline_output {
            out.push_str("<span class=\"badge badge-good\">identical</span>");
        } else {
            out.push_str("<span class=\"badge badge-bad\">differs</span> <code>");
            write_escaped_html(&mut out, hash_prefix(&c.stdout_sha256, 12));
            out.push_str("</code>");
        }
        out.push_str("</td>\n<td>");
        if c.is_baseline {
            out.push_str("<span class=\"badge badge-accent\">Baseline</span>");
        } else {
            let _ = write!(
                out,
                "<span class=\"badge {}\">{:?}</span>",
                verdict_badge_class(c.verdict),
                c.verdict
            );
        }
        out.push_str("</td>\n</tr>\n");
    }
    out.push_str("        </tbody>\n      </table>\n    </div>\n");

    out.push_str("    <h2>Interleaved Round Samples</h2>\n    <div class=\"table-wrap\">\n");
    if res.round_samples.is_empty() {
        out.push_str("      <p class=\"empty-note\">No per-round sample breakdown recorded.</p>\n");
    } else {
        // Order column headers by original candidate index (0..N) to align with `round.values[idx]`.
        let mut by_index: Vec<_> = res.candidates.iter().collect();
        by_index.sort_by_key(|c| c.index);

        out.push_str(
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">Round</th>\n\
             <th>Execution Order</th>\n",
        );
        for c in &by_index {
            let tag = if c.is_baseline { " [base]" } else { "" };
            let _ = write!(out, "            <th class=\"num\">[{}] ", c.index);
            write_escaped_html(&mut out, &c.label);
            let _ = writeln!(out, "{tag} ({unit})</th>");
        }
        out.push_str("          </tr>\n        </thead>\n        <tbody>\n");
        for r in &res.round_samples {
            let _ = write!(
                out,
                "          <tr>\n<td class=\"num\">{}</td>\n<td><code>[",
                r.round
            );
            for (i, ord) in r.order.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{ord}");
            }
            out.push_str("]</code></td>\n");
            for c in &by_index {
                out.push_str("            <td class=\"num\">");
                match r.values.get(c.index) {
                    Some(&v) => {
                        let _ = write!(out, "{:.3}", sanitize_non_negative(v));
                    }
                    None => out.push('-'),
                }
                out.push_str("</td>\n");
            }
            out.push_str("          </tr>\n");
        }
        out.push_str("        </tbody>\n      </table>\n");
    }
    out.push_str("    </div>\n");
    write_html_footer(&mut out);
    out
}

/// Renders a self-contained dark or light HTML report for an `oa bisect` regression bisection.
pub fn render_bisect_html(res: &BisectResult, theme: SvgTheme) -> String {
    let chart_svg = render_bisect_svg(res, theme);
    let threshold = sanitize_non_negative(res.threshold_pct);
    let alpha = sanitize_prob(res.alpha);
    let good_sha_short = hash_prefix(&res.good_sha, 10);
    let bad_sha_short = hash_prefix(&res.bad_sha, 10);
    let good_out_short = hash_prefix(&res.good_stdout_sha256, 16);

    let (culprit_val, culprit_sub, culprit_tone) = match &res.culprit {
        Some(c) => (c.short_sha.clone(), c.subject.clone(), "tone-bad"),
        None => (
            "None".to_string(),
            "No regression reproduced at --bad".to_string(),
            "tone-good",
        ),
    };
    let (impact_val, impact_sub, impact_tone) = match &res.culprit {
        Some(c) => (
            format!("{:+.1}%", sanitize_signed(c.wall_delta_pct)),
            format!(
                "{:.2} -> {:.2} ms (p={:.4})",
                sanitize_non_negative(c.good_median_ms),
                sanitize_non_negative(c.commit_median_ms),
                sanitize_prob(c.mann_whitney_p)
            ),
            "tone-bad",
        ),
        None => (
            "0.0%".to_string(),
            format!("Threshold >+{threshold:.1}% at alpha={alpha:.3}"),
            "tone-neutral",
        ),
    };

    let mut out = String::with_capacity(14_336 + chart_svg.len() + res.steps.len() * 300);
    write_html_header(
        &mut out,
        &format!("oa bisect: {}..{}", res.good_ref, res.bad_ref),
        &format!(
            "Statistical git regression bisection ({} commits, {} tested)",
            res.total_commits,
            res.steps.len()
        ),
        theme,
    );
    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">First Regressing Commit</div>\n\
         <div class=\"kpi-value {culprit_tone}\">"
    );
    write_escaped_html(&mut out, &culprit_val);
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &culprit_sub);
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Wall Impact</div>\n\
         <div class=\"kpi-value {impact_tone}\">"
    );
    write_escaped_html(&mut out, &impact_val);
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &impact_sub);
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Binary Search Efficiency</div>\n\
         <div class=\"kpi-value\">{} / {}</div>\n\
         <div class=\"kpi-sub\">step(s) evaluated across {} commit(s)</div>\n\
         </div>\n",
        res.steps.len(),
        res.total_commits,
        res.total_commits
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Statistical Gate</div>\n\
         <div class=\"kpi-value\">&gt;+{threshold:.1}%</div>\n\
         <div class=\"kpi-sub\">n={} interleaved runs | alpha={alpha:.3}</div>\n\
         </div>\n",
        res.runs
    );
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"chart-wrap\">\n");
    out.push_str(&chart_svg);
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    out.push_str("        <div class=\"meta-item\"><dt>Range</dt><dd><code>");
    write_escaped_html(&mut out, &res.good_ref);
    out.push_str("</code> (<code>");
    write_escaped_html(&mut out, good_sha_short);
    out.push_str("</code>) .. <code>");
    write_escaped_html(&mut out, &res.bad_ref);
    out.push_str("</code> (<code>");
    write_escaped_html(&mut out, bad_sha_short);
    out.push_str("</code>)</dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>");
    write_escaped_html(&mut out, &res.bench_cmd);
    out.push_str("</code></dd></div>\n");
    out.push_str("        <div class=\"meta-item\"><dt>Host</dt><dd><code>");
    write_escaped_html(&mut out, &res.host.os);
    out.push(' ');
    write_escaped_html(&mut out, &res.host.arch);
    out.push_str("</code> (");
    write_escaped_html(&mut out, &res.host.cpu_model);
    let _ = writeln!(out, ", {} CPUs)</dd></div>", res.host.logical_cpus);
    out.push_str("        <div class=\"meta-item\"><dt>Good Output SHA-256</dt><dd><code>");
    write_escaped_html(&mut out, good_out_short);
    out.push_str("</code></dd></div>\n");
    if let Some(ref c) = res.culprit {
        out.push_str("        <div class=\"meta-item\"><dt>Culprit Author</dt><dd>");
        write_escaped_html(&mut out, &c.author);
        out.push_str(" (");
        write_escaped_html(&mut out, &c.date);
        out.push_str(")</dd></div>\n");
        out.push_str("        <div class=\"meta-item\"><dt>Culprit Reason</dt><dd>");
        write_escaped_html(&mut out, &c.reason);
        out.push_str("</dd></div>\n");
    }
    out.push_str("      </dl>\n    </section>\n");

    out.push_str("    <h2>Bisection Step History</h2>\n    <div class=\"table-wrap\">\n");
    if res.steps.is_empty() {
        out.push_str("      <p class=\"empty-note\">No commits evaluated.</p>\n");
    } else {
        out.push_str(
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">Step</th>\n\
             <th>Commit</th>\n\
             <th>Subject</th>\n\
             <th>Outcome</th>\n\
             <th class=\"num\">Good (ms)</th>\n\
             <th class=\"num\">Commit (ms)</th>\n\
             <th class=\"num\">Wall Delta</th>\n\
             <th class=\"num\">95% CI</th>\n\
             <th class=\"num\">p-value</th>\n\
             <th class=\"num\">RSS Delta</th>\n\
             <th>Output</th>\n\
             </tr>\n        </thead>\n        <tbody>\n",
        );
        let culprit_sha = res.culprit.as_ref().map(|c| c.sha.as_str());
        for s in &res.steps {
            let is_culprit = culprit_sha == Some(s.sha.as_str());
            let (badge_class, outcome_text) = match s.outcome {
                BisectOutcome::Good => ("badge-good", "GOOD"),
                BisectOutcome::Bad => ("badge-bad", "BAD"),
            };
            let culprit_badge = if is_culprit {
                " <span class=\"badge badge-warn\">CULPRIT</span>"
            } else {
                ""
            };
            let good_ms = sanitize_non_negative(s.good_median_ms);
            let comm_ms = sanitize_non_negative(s.commit_median_ms);
            let wall_delta = sanitize_signed(s.wall_delta_pct);
            let ci_lo = sanitize_non_negative(s.ci95_low);
            let ci_hi = sanitize_non_negative(s.ci95_high);
            let p_val = sanitize_prob(s.mann_whitney_p);

            let _ = write!(
                out,
                "          <tr>\n<td class=\"num\">{}</td>\n<td><code>",
                s.step
            );
            write_escaped_html(&mut out, &s.short_sha);
            out.push_str("</code></td>\n<td>");
            write_escaped_html(&mut out, &s.subject);
            let _ = write!(
                out,
                "</td>\n<td><span class=\"badge {badge_class}\">{outcome_text}</span>{culprit_badge}</td>\n\
                 <td class=\"num\">{good_ms:.2}</td>\n\
                 <td class=\"num\">{comm_ms:.2}</td>\n\
                 <td class=\"num\">{wall_delta:+.1}%</td>\n\
                 <td class=\"num\">[{ci_lo:.2}x, {ci_hi:.2}x]</td>\n\
                 <td class=\"num\">{p_val:.4}</td>\n\
                 <td class=\"num\">"
            );
            match s.rss_delta_pct {
                Some(p) => {
                    let _ = write!(out, "{:+.1}%", sanitize_signed(p));
                }
                None => out.push('-'),
            }
            out.push_str("</td>\n<td>");
            if s.outputs_identical {
                out.push_str("<span class=\"badge badge-good\">identical</span>");
            } else {
                out.push_str("<span class=\"badge badge-bad\">differs</span> <code>");
                write_escaped_html(&mut out, hash_prefix(&s.stdout_sha256, 10));
                out.push_str("</code>");
            }
            out.push_str("</td>\n</tr>\n");
        }
        out.push_str("        </tbody>\n      </table>\n");
    }
    out.push_str("    </div>\n");
    write_html_footer(&mut out);
    out
}

/// Renders a self-contained dark or light HTML report for a longitudinal `oa trend` analysis.
pub fn render_trend_html(rep: &TrendReport, theme: SvgTheme) -> String {
    let chart_svg = render_trend_sparkline_svg(rep, theme);
    let wall_delta = sanitize_signed(rep.latest_vs_baseline_wall_pct);
    let wall_tone = if rep.regressed {
        "tone-bad"
    } else if wall_delta < -0.5 {
        "tone-good"
    } else if wall_delta > 0.5 {
        "tone-bad"
    } else {
        "tone-neutral"
    };
    let reg_tone = if rep.regressed {
        "tone-bad"
    } else {
        "tone-good"
    };
    let (rss_val, rss_sub, rss_tone) = match rep.latest_vs_baseline_rss_pct {
        Some(pct) => {
            let p = sanitize_signed(pct);
            let tone = if p < -0.5 {
                "tone-good"
            } else if p > 0.5 {
                "tone-bad"
            } else {
                "tone-neutral"
            };
            (
                format!("{p:+.1}%"),
                "latest vs baseline peak RSS".to_string(),
                tone,
            )
        }
        None => (
            "n/a".to_string(),
            "peak RSS not recorded in snapshots".to_string(),
            "tone-neutral",
        ),
    };

    let mut out = String::with_capacity(14_336 + chart_svg.len() + rep.points.len() * 340);
    write_html_header(
        &mut out,
        &format!("oa Performance Trend: {} -> {}", rep.baseline_label, rep.latest_label),
        &format!(
            "Longitudinal benchmark trend across {} snapshots ({} metric, threshold >+{:.1}%, alpha={:.3})",
            rep.snapshot_count,
            metric_label(rep.metric),
            sanitize_non_negative(rep.threshold_pct),
            sanitize_prob(rep.alpha)
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Latest vs Baseline</div>\n\
         <div class=\"kpi-value {wall_tone}\">{wall_delta:+.1}%</div>\n\
         <div class=\"kpi-sub\">"
    );
    write_escaped_html(&mut out, &rep.baseline_label);
    out.push_str(" -&gt; ");
    write_escaped_html(&mut out, &rep.latest_label);
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Regressions</div>\n\
         <div class=\"kpi-value {reg_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">Gate &gt;+{:.1}% at alpha={:.3}</div>\n\
         </div>\n",
        rep.regression_count,
        sanitize_non_negative(rep.threshold_pct),
        sanitize_prob(rep.alpha)
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Peak RSS Delta</div>\n\
         <div class=\"kpi-value {rss_tone}\">"
    );
    write_escaped_html(&mut out, &rss_val);
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &rss_sub);
    out.push_str("</div>\n</div>\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Snapshots Analyzed</div>\n\
         <div class=\"kpi-value\">{}</div>\n\
         <div class=\"kpi-sub\">Sort: {:?} | Metric: {:?}</div>\n\
         </div>\n",
        rep.snapshot_count, rep.sort, rep.metric
    );
    out.push_str("    </section>\n");

    out.push_str("    <section class=\"chart-wrap\">\n");
    out.push_str(&chart_svg);
    out.push_str("    </section>\n");

    write_warnings_section(&mut out, &rep.warnings);

    out.push_str("    <h2>Snapshot Series</h2>\n    <div class=\"table-wrap\">\n");
    out.push_str(
        "      <table>\n        <thead>\n          <tr>\n\
         <th class=\"num\">#</th>\n\
         <th>Label</th>\n\
         <th>Created (UTC)</th>\n\
         <th class=\"num\">Median (ms)</th>\n\
         <th class=\"num\">IQR (ms)</th>\n\
         <th class=\"num\">vs Base</th>\n\
         <th class=\"num\">vs Prev</th>\n\
         <th class=\"num\">p (prev)</th>\n\
         <th class=\"num\">Peak RSS</th>\n\
         <th>Status</th>\n\
         </tr>\n        </thead>\n        <tbody>\n",
    );
    for p in &rep.points {
        let med = sanitize_non_negative(p.wall_median_ms);
        let iqr = sanitize_non_negative(p.wall_iqr_ms);
        let d_base = sanitize_signed(p.wall_delta_vs_base_pct);
        let d_prev = sanitize_signed(p.wall_delta_vs_prev_pct);
        let p_prev = sanitize_prob(p.p_vs_prev);
        let (badge_class, status_text) = if p.index == 1 {
            ("badge-accent", "BASELINE")
        } else if p.regressed {
            ("badge-bad", "REGRESSION")
        } else if p.verdict_vs_base == BenchVerdict::Faster
            || p.verdict_vs_prev == BenchVerdict::Faster
        {
            ("badge-good", "FASTER")
        } else {
            ("badge-neutral", "STABLE")
        };

        let _ = write!(
            out,
            "          <tr>\n<td class=\"num\">{}</td>\n<td><code>",
            p.index
        );
        write_escaped_html(&mut out, &p.label);
        out.push_str("</code></td>\n<td>");
        write_escaped_html(&mut out, &p.created_at);
        let _ = write!(
            out,
            "</td>\n<td class=\"num\">{med:.2}</td>\n<td class=\"num\">{iqr:.2}</td>\n<td class=\"num\">"
        );
        if p.index == 1 {
            out.push_str("baseline");
        } else {
            let _ = write!(out, "{d_base:+.1}%");
        }
        out.push_str("</td>\n<td class=\"num\">");
        if p.index == 1 {
            out.push('-');
        } else {
            let _ = write!(out, "{d_prev:+.1}%");
        }
        out.push_str("</td>\n<td class=\"num\">");
        if p.index == 1 {
            out.push('-');
        } else {
            let _ = write!(out, "{p_prev:.4}");
        }
        out.push_str("</td>\n<td class=\"num\">");
        match (p.peak_rss_median_kib, p.rss_delta_vs_base_pct) {
            (Some(kb), Some(d)) if p.index > 1 => {
                let _ = write!(out, "{kb} KiB ({:+.1}%)", sanitize_signed(d));
            }
            (Some(kb), _) => {
                let _ = write!(out, "{kb} KiB");
            }
            _ => out.push('-'),
        }
        let _ = write!(
            out,
            "</td>\n<td><span class=\"badge {badge_class}\">{status_text}</span>"
        );
        if !p.regression_reasons.is_empty() {
            out.push_str("<div class=\"kpi-sub\">");
            write_escaped_html(&mut out, &p.regression_reasons.join("; "));
            out.push_str("</div>");
        }
        out.push_str("</td>\n</tr>\n");
    }
    out.push_str("        </tbody>\n      </table>\n    </div>\n");
    write_html_footer(&mut out);
    out
}

fn format_profile_sample_html(val: f64, unit: &str) -> String {
    let v = sanitize_non_negative(val);
    if unit == "ms" {
        format!("{v:.2} ms")
    } else if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.2}")
    }
}

fn write_inline_delta_bar_svg(out: &mut String, delta_pp: f64, max_abs_pp: f64, theme: SvgTheme) {
    let d = sanitize_signed(delta_pp);
    let max_abs = if max_abs_pp.is_finite() && max_abs_pp > 1e-6 {
        max_abs_pp
    } else {
        1.0
    };
    let (track, axis, good, bad, neutral) = match theme {
        SvgTheme::Dark => ("#161b22", "#30363d", "#3fb950", "#f85149", "#8b949e"),
        SvgTheme::Light => ("#f6f8fa", "#d0d7de", "#1a7f37", "#cf222e", "#6e7781"),
    };
    let w = 120.0_f64;
    let mid = w / 2.0;
    let half = 56.0_f64;
    let frac = (d.abs() / max_abs).clamp(0.0, 1.0);
    let bar_w = if frac > 0.0 {
        (frac * half).max(2.0)
    } else {
        0.0
    };
    let (bar_x, fill) = if d > 0.005 {
        (mid, bad)
    } else if d < -0.005 {
        (mid - bar_w, good)
    } else {
        (mid - 1.0, neutral)
    };
    let _ = write!(
        out,
        "<svg width=\"120\" height=\"14\" viewBox=\"0 0 120 14\" aria-hidden=\"true\" style=\"vertical-align:middle\">\
         <rect x=\"2\" y=\"2\" width=\"116\" height=\"10\" rx=\"3\" fill=\"{track}\"/>\
         <line x1=\"{mid:.1}\" y1=\"1\" x2=\"{mid:.1}\" y2=\"13\" stroke=\"{axis}\" stroke-width=\"1\"/>"
    );
    if bar_w > 0.0 {
        let _ = write!(
            out,
            "<rect x=\"{bar_x:.1}\" y=\"3\" width=\"{bar_w:.1}\" height=\"8\" rx=\"2\" fill=\"{fill}\"/>"
        );
    }
    out.push_str("</svg>");
}

/// Renders a self-contained offline dark or light HTML report for `oa profile-diff`.
pub fn render_profile_diff_html(rep: &ProfileDiffReport, theme: SvgTheme) -> String {
    let mode = if rep.inclusive { "inclusive" } else { "self" };
    let chart_svg = render_profile_hotspot_diff_svg(rep, theme);
    let reg_total = rep.regressed_count + rep.added_count;
    let imp_total = rep.improved_count + rep.removed_count;
    let reg_tone = if reg_total > 0 {
        "tone-bad"
    } else {
        "tone-good"
    };
    let imp_tone = if imp_total > 0 {
        "tone-good"
    } else {
        "tone-neutral"
    };

    let mut out = String::with_capacity(14_336 + chart_svg.len() + rep.entries.len() * 480);
    write_html_header(
        &mut out,
        &format!("oa profile-diff ({mode} share)"),
        &format!(
            "Side-by-side profile hotspot comparison ({} -> {}, threshold {:.2}pp, top {})",
            rep.base_label,
            rep.cand_label,
            sanitize_non_negative(rep.min_delta_pp),
            rep.top
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Regressed / Added</div>\n\
         <div class=\"kpi-value {reg_tone}\">{} / {}</div>\n\
         <div class=\"kpi-sub\">Share increase &gt;= {:.2}pp or new</div>\n\
         </div>\n",
        rep.regressed_count,
        rep.added_count,
        sanitize_non_negative(rep.min_delta_pp)
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Improved / Removed</div>\n\
         <div class=\"kpi-value {imp_tone}\">{} / {}</div>\n\
         <div class=\"kpi-sub\">Share reduction &gt;= {:.2}pp or gone</div>\n\
         </div>\n",
        rep.improved_count,
        rep.removed_count,
        sanitize_non_negative(rep.min_delta_pp)
    );
    out.push_str(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Base Total</div>\n\
         <div class=\"kpi-value\">",
    );
    write_escaped_html(
        &mut out,
        &format_profile_sample_html(rep.base_total_samples, &rep.unit),
    );
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &rep.base_label);
    out.push_str(" (");
    write_escaped_html(&mut out, rep.base_format.as_str());
    out.push_str(")</div>\n</div>\n");

    out.push_str(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Candidate Total</div>\n\
         <div class=\"kpi-value\">",
    );
    write_escaped_html(
        &mut out,
        &format_profile_sample_html(rep.cand_total_samples, &rep.unit),
    );
    out.push_str("</div>\n<div class=\"kpi-sub\">");
    write_escaped_html(&mut out, &rep.cand_label);
    out.push_str(" (");
    write_escaped_html(&mut out, rep.cand_format.as_str());
    out.push_str(")</div>\n</div>\n");
    out.push_str("    </section>\n");

    if !rep.entries.is_empty() {
        out.push_str("    <section class=\"chart-wrap\">\n");
        out.push_str(&chart_svg);
        out.push_str("    </section>\n");
    }

    let _ = write!(
        out,
        "    <h2>Hotspot Diff Table ({mode} share, {} of {} functions)</h2>\n    <div class=\"table-wrap\">\n",
        rep.displayed_functions, rep.total_functions
    );

    if rep.entries.is_empty() {
        let _ = write!(
            out,
            "      <p class=\"kpi-sub\" style=\"padding:16px\">No hotspot shifts &gt;= {:.2}pp detected.</p>\n    </div>\n",
            sanitize_non_negative(rep.min_delta_pp)
        );
        write_html_footer(&mut out);
        return out;
    }

    let max_abs_pp = rep
        .entries
        .iter()
        .map(|e| sanitize_signed(e.delta_pp).abs())
        .fold(0.0_f64, f64::max)
        .max(1.0);

    out.push_str(
        "      <table>\n        <thead>\n          <tr>\n\
         <th>Status</th>\n\
         <th>Function</th>\n\
         <th class=\"num\">Base %</th>\n\
         <th class=\"num\">Cand %</th>\n\
         <th class=\"num\">Delta</th>\n\
         <th>Shift</th>\n\
         <th class=\"num\">Base (",
    );
    write_escaped_html(&mut out, &rep.unit);
    out.push_str(")</th>\n<th class=\"num\">Cand (");
    write_escaped_html(&mut out, &rep.unit);
    out.push_str(")</th>\n</tr>\n        </thead>\n        <tbody>\n");

    for e in &rep.entries {
        let (badge_class, delta_tone) = match e.status {
            HotspotStatus::Regressed | HotspotStatus::Added => ("badge-bad", "tone-bad"),
            HotspotStatus::Improved | HotspotStatus::Removed => ("badge-good", "tone-good"),
            HotspotStatus::Unchanged => ("badge-neutral", "tone-neutral"),
        };
        let base_pct = sanitize_non_negative(e.base_pct).min(100.0);
        let cand_pct = sanitize_non_negative(e.cand_pct).min(100.0);
        let delta_pp = sanitize_signed(e.delta_pp);

        let _ = write!(
            out,
            "          <tr>\n<td><span class=\"badge {badge_class}\">{}</span></td>\n<td><code>",
            e.status.label()
        );
        write_escaped_html(&mut out, &e.function);
        out.push_str("</code>");
        if let Some(ref file) = e.file {
            if !file.is_empty() {
                out.push_str("<div class=\"kpi-sub\">");
                write_escaped_html(&mut out, file);
                out.push_str("</div>");
            }
        }
        let _ = write!(
            out,
            "</td>\n<td class=\"num\">{base_pct:.2}%</td>\n<td class=\"num\">{cand_pct:.2}%</td>\n\
             <td class=\"num {delta_tone}\"><strong>{delta_pp:+.2}pp</strong></td>\n<td>"
        );
        write_inline_delta_bar_svg(&mut out, delta_pp, max_abs_pp, theme);
        out.push_str("</td>\n<td class=\"num\">");
        write_escaped_html(
            &mut out,
            &format_profile_sample_html(e.base_samples, &rep.unit),
        );
        out.push_str("</td>\n<td class=\"num\">");
        write_escaped_html(
            &mut out,
            &format_profile_sample_html(e.cand_samples, &rep.unit),
        );
        out.push_str("</td>\n</tr>\n");
    }

    out.push_str("        </tbody>\n      </table>\n    </div>\n");
    write_html_footer(&mut out);
    out
}

/// Renders a self-contained offline dark or light HTML dashboard for `oa suite --format html`.
pub fn render_suite_html(rep: &SuiteReport, theme: SvgTheme) -> String {
    let chart_svg = render_suite_svg(rep, theme);
    let has_chart_rows = rep.results.iter().any(|r| r.wall_delta_pct.is_some());
    let status_label = if rep.dry_run {
        "DRY RUN"
    } else if rep.passed {
        "PASS"
    } else {
        "FAIL"
    };
    let status_tone = if rep.dry_run {
        "tone-neutral"
    } else if rep.passed {
        "tone-good"
    } else {
        "tone-bad"
    };
    let fail_total = rep.regressed_count
        + rep.budget_exceeded_count
        + rep.output_mismatch_count
        + rep.error_count;
    let fail_tone = if fail_total > 0 {
        "tone-bad"
    } else {
        "tone-good"
    };

    let mut out = String::with_capacity(14_336 + chart_svg.len() + rep.results.len() * 480);
    write_html_header(
        &mut out,
        &format!("oa Suite Report ({status_label}): {}", rep.config_path),
        &format!(
            "{}/{} benchmarks selected | Host: {} {} ({}, {} CPUs)",
            rep.selected_benches,
            rep.total_benches,
            rep.host.os,
            rep.host.arch,
            rep.host.cpu_model,
            rep.host.logical_cpus
        ),
        theme,
    );

    out.push_str("    <section class=\"kpi-grid\">\n");
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Suite Gate</div>\n\
         <div class=\"kpi-value {status_tone}\">{status_label}</div>\n\
         <div class=\"kpi-sub\">{} executed of {} selected</div>\n\
         </div>\n",
        rep.executed_benches, rep.selected_benches
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Improved / Passed</div>\n\
         <div class=\"kpi-value tone-good\">{} / {}</div>\n\
         <div class=\"kpi-sub\">Verified speedup / within noise</div>\n\
         </div>\n",
        rep.improved_count, rep.passed_count
    );
    let _ = write!(
        out,
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Gate Failures</div>\n\
         <div class=\"kpi-value {fail_tone}\">{fail_total}</div>\n\
         <div class=\"kpi-sub\">{} regressed | {} budget | {} mismatch | {} error</div>\n\
         </div>\n",
        rep.regressed_count, rep.budget_exceeded_count, rep.output_mismatch_count, rep.error_count
    );
    out.push_str("    </section>\n");

    if has_chart_rows {
        out.push_str("    <section class=\"chart-wrap\">\n");
        out.push_str(&chart_svg);
        out.push_str("    </section>\n");
    }

    write_warnings_section(&mut out, &rep.env_warnings);

    out.push_str("    <h2>Benchmark Suite Results</h2>\n    <div class=\"table-wrap\">\n");
    out.push_str(
        "      <table>\n        <thead>\n          <tr>\n\
         <th>Status</th>\n\
         <th>Benchmark</th>\n\
         <th>Metric</th>\n\
         <th class=\"num\">Base (ms)</th>\n\
         <th class=\"num\">Cand (ms)</th>\n\
         <th class=\"num\">Ratio</th>\n\
         <th class=\"num\">p-value</th>\n\
         <th class=\"num\">Peak RSS</th>\n\
         <th>Budgets &amp; Output</th>\n\
         </tr>\n        </thead>\n        <tbody>\n",
    );

    for r in &rep.results {
        let badge_class = match r.status {
            SuiteBenchStatus::Improved => "badge-good",
            SuiteBenchStatus::Passed => "badge-accent",
            SuiteBenchStatus::Skipped => "badge-neutral",
            SuiteBenchStatus::Regressed
            | SuiteBenchStatus::BudgetExceeded
            | SuiteBenchStatus::OutputMismatch
            | SuiteBenchStatus::Error => "badge-bad",
        };
        let _ = write!(
            out,
            "          <tr>\n<td><span class=\"badge {badge_class}\">{}</span></td>\n<td><code>",
            r.status.label()
        );
        write_escaped_html(&mut out, &r.name);
        out.push_str("</code>");
        if !r.tags.is_empty() {
            out.push_str("<div class=\"kpi-sub\">tags: ");
            write_escaped_html(&mut out, &r.tags.join(", "));
            out.push_str("</div>");
        }
        let _ = write!(out, "</td>\n<td>{:?}</td>\n<td class=\"num\">", r.metric);
        match r.baseline_median_ms {
            Some(v) => {
                let _ = write!(out, "{:.2}", sanitize_non_negative(v));
            }
            None => out.push('-'),
        }
        out.push_str("</td>\n<td class=\"num\">");
        match r.candidate_median_ms {
            Some(v) => {
                let _ = write!(out, "{:.2}", sanitize_non_negative(v));
            }
            None => out.push('-'),
        }
        out.push_str("</td>\n<td class=\"num\">");
        match r.speedup_ratio {
            Some(v) => {
                let ratio = sanitize_ratio(v);
                let tone = ratio_tone_class(ratio);
                let _ = write!(
                    out,
                    "<span class=\"{tone}\"><strong>{ratio:.2}x</strong></span>"
                );
            }
            None => out.push('-'),
        }
        out.push_str("</td>\n<td class=\"num\">");
        match r.mann_whitney_p {
            Some(p) => {
                let _ = write!(out, "{:.4}", sanitize_prob(p));
            }
            None => out.push('-'),
        }
        out.push_str("</td>\n<td class=\"num\">");
        match r.candidate_peak_rss_kib {
            Some(kb) => {
                let _ = write!(out, "{kb} KiB");
                if let Some(d) = r.rss_delta_pct {
                    let _ = write!(out, " ({:+.1}%)", sanitize_signed(d));
                }
            }
            None => out.push('-'),
        }
        out.push_str("</td>\n<td>");
        let mut notes: Vec<String> = Vec::new();
        if let Some(eq) = r.outputs_identical {
            notes.push(if eq {
                "output: identical".to_string()
            } else {
                "output: DIFFERS".to_string()
            });
        }
        if let Some(w) = r.max_wall_ms {
            notes.push(format!("wall<={:.1}ms", sanitize_non_negative(w)));
        }
        if let Some(m) = r.max_rss_kib {
            notes.push(format!("rss<={m}KiB"));
        }
        if notes.is_empty() {
            out.push('-');
        } else {
            write_escaped_html(&mut out, &notes.join(" | "));
        }
        if !r.failure_reasons.is_empty() {
            out.push_str("<div class=\"kpi-sub tone-bad\">");
            write_escaped_html(&mut out, &r.failure_reasons.join("; "));
            out.push_str("</div>");
        }
        out.push_str("</td>\n</tr>\n");
    }

    out.push_str("        </tbody>\n      </table>\n    </div>\n");
    write_html_footer(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::guard::{EquivalencePolicy, OutputSnapshot};
    use crate::heaptrack::{HeapDiff, HeapSiteDelta};
    use crate::runner::HostInfo;
    use crate::session::{
        ComparePairSample, LedgerEntry, MatrixCandidateResult, MatrixRoundSample,
    };
    use crate::stats::{ComparisonStats, SampleSummary};

    fn sample_summary(median: f64) -> SampleSummary {
        SampleSummary {
            count: 6,
            min_ms: median * 0.95,
            median_ms: median,
            mean_ms: median,
            p95_ms: median * 1.05,
            max_ms: median * 1.08,
            mad_ms: median * 0.02,
            iqr_ms: median * 0.03,
            cv_pct: 1.5,
        }
    }

    fn sample_host(cpu: &str) -> HostInfo {
        HostInfo {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu_model: cpu.to_string(),
            logical_cpus: 8,
        }
    }

    fn sample_session_parts(
        repo: &str,
        hyp: &str,
        base_ms: f64,
        best_ms: f64,
        gain: f64,
    ) -> (SessionConfig, BaselineRecord, LedgerResponse) {
        let config = SessionConfig {
            version: "0.11.0".to_string(),
            created_at_unix: 1_700_000_000,
            host: sample_host("CPU <script>&\"'"),
            bench_cmd: format!("run {repo}"),
            test_cmd: Some(format!("test {hyp}")),
            build_cmd: Some("cargo build --release".to_string()),
            prepare_cmd: None,
            cleanup_cmd: None,
            profile_cmd: "run".to_string(),
            metric: MetricTarget::Wall,
            max_rss_regression: None,
            max_wall_regression: None,
            output_files: Vec::new(),
            equivalence: EquivalencePolicy::Exact,
            min_speedup: 1.03,
            alpha: 0.01,
            warmup: 1,
            pairs: 6,
            pin_core: None,
            initial_head: "1111111111111111".to_string(),
            baseline_commit: "1111111111111111".to_string(),
            best_commit: "2222222222222222".to_string(),
            best_median_ms: best_ms,
            best_peak_rss_kb: Some(4096),
            best_cumulative_gain: Some(gain),
            pre_session_ref: None,
        };
        let baseline = BaselineRecord {
            commit: "1111111111111111".to_string(),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "abcdef0123456789abcdef0123456789".to_string(),
                stdout_bytes: 128,
                stdout_preview: "ok".to_string(),
                output_file_hashes: BTreeMap::new(),
            },
            timing: sample_summary(base_ms),
            peak_rss_kb: Some(8192),
            test_passed: Some(true),
        };
        let ledger = LedgerResponse {
            repo_root: "/tmp/repo".to_string(),
            baseline_commit: "1111111111111111".to_string(),
            best_commit: "2222222222222222".to_string(),
            baseline_median_ms: base_ms,
            best_median_ms: best_ms,
            cumulative_speedup: gain,
            total_experiments: 2,
            kept_count: 1,
            reverted_count: 1,
            pareto_frontier_ids: vec![1],
            dead_ends: vec![format!("dead end {hyp}")],
            entries: vec![
                LedgerEntry {
                    id: 1,
                    timestamp_unix: 1_700_000_010,
                    action: "KEPT".to_string(),
                    verdict: "KEEP_RECOMMENDED".to_string(),
                    hypothesis: hyp.to_string(),
                    dead_end: None,
                    commit: Some("2222222222222222".to_string()),
                    changed_files: vec![format!("src/{repo}.rs")],
                    speedup_vs_prev: Some(gain),
                    speedup_vs_baseline: Some(gain),
                    ci95_low: Some(gain * 0.95),
                    ci95_high: Some(gain * 1.05),
                    mann_whitney_p: Some(0.002),
                    candidate_median_ms: Some(best_ms),
                    candidate_peak_rss_kb: Some(4096),
                    stdout_sha256: Some("abcdef0123456789".to_string()),
                },
                LedgerEntry {
                    id: 2,
                    timestamp_unix: 1_700_000_020,
                    action: "REVERTED".to_string(),
                    verdict: "NOISE_REJECT".to_string(),
                    hypothesis: "no-op".to_string(),
                    dead_end: Some("noise".to_string()),
                    commit: None,
                    changed_files: Vec::new(),
                    speedup_vs_prev: Some(1.0),
                    speedup_vs_baseline: None,
                    ci95_low: Some(0.98),
                    ci95_high: Some(1.02),
                    mann_whitney_p: Some(0.5),
                    candidate_median_ms: Some(best_ms),
                    candidate_peak_rss_kb: None,
                    stdout_sha256: None,
                },
            ],
        };
        (config, baseline, ledger)
    }

    fn sample_compare(
        cmd_a: &str,
        cmd_b: &str,
        base_ms: f64,
        cand_ms: f64,
        ratio: f64,
    ) -> CompareResult {
        CompareResult {
            cmd_a: cmd_a.to_string(),
            cmd_b: cmd_b.to_string(),
            bench_cmd: Some(format!("bench {cmd_a}")),
            metric: MetricTarget::Wall,
            verdict: BenchVerdict::Faster,
            reason: Some(format!("verified {cmd_b}")),
            stats: ComparisonStats {
                baseline: sample_summary(base_ms),
                candidate: sample_summary(cand_ms),
                speedup_median: ratio,
                paired_ratio_median: ratio,
                ci95_low: ratio * 0.95,
                ci95_high: ratio * 1.05,
                mann_whitney_p: 0.001,
                verdict: BenchVerdict::Faster,
                reason: "ok".to_string(),
            },
            secondary_stats: None,
            peak_rss_a_kb: Some(8192),
            peak_rss_b_kb: Some(6144),
            heap_diff: Some(HeapDiff {
                before_peak_live_kb: 400.0,
                after_peak_live_kb: 200.0,
                peak_live_delta_pct: -50.0,
                before_total_alloc_kb: 1000.0,
                after_total_alloc_kb: 500.0,
                total_alloc_delta_pct: -50.0,
                sites: vec![HeapSiteDelta {
                    site: format!("alloc {cmd_b}"),
                    before_kb: 400.0,
                    after_kb: 200.0,
                    delta_kb: -200.0,
                    delta_pct: -50.0,
                }],
            }),
            stdout_sha256_a: "0123456789abcdef0123456789abcdef".to_string(),
            stdout_sha256_b: "0123456789abcdef0123456789abcdef".to_string(),
            outputs_identical: true,
            pair_samples: vec![
                ComparePairSample {
                    pair: 1,
                    order: "AB".to_string(),
                    value_a: base_ms,
                    value_b: cand_ms,
                    ratio,
                },
                ComparePairSample {
                    pair: 2,
                    order: "BA".to_string(),
                    value_a: base_ms,
                    value_b: cand_ms,
                    ratio,
                },
            ],
            warnings: vec![format!("warn {cmd_a}")],
            env_warnings: Vec::new(),
        }
    }

    fn sample_matrix(
        label_prefix: &str,
        base_ms: f64,
        fast_ms: f64,
        slow_ms: f64,
    ) -> CompareMatrixResult {
        CompareMatrixResult {
            bench_cmd: Some(format!("bench {label_prefix}")),
            metric: MetricTarget::Wall,
            host: sample_host(&format!("Host {label_prefix}")),
            baseline_label: format!("{label_prefix}_base"),
            baseline_stdout_sha256: "fedcba9876543210fedcba9876543210".to_string(),
            rounds: 3,
            warmup: 1,
            all_outputs_identical: true,
            fastest_label: format!("{label_prefix}_fast"),
            candidates: vec![
                MatrixCandidateResult {
                    index: 1,
                    rank: 1,
                    label: format!("{label_prefix}_fast"),
                    is_baseline: false,
                    verdict: BenchVerdict::Faster,
                    reason: Some("faster".to_string()),
                    summary: sample_summary(fast_ms),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: base_ms / fast_ms,
                    ci95_low: (base_ms / fast_ms) * 0.95,
                    ci95_high: (base_ms / fast_ms) * 1.05,
                    mann_whitney_p: 0.002,
                    median_wall_ms: fast_ms,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(-20.0),
                    stdout_sha256: "fedcba9876543210fedcba9876543210".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 0,
                    rank: 2,
                    label: format!("{label_prefix}_base"),
                    is_baseline: true,
                    verdict: BenchVerdict::Noise,
                    reason: Some("reference baseline".to_string()),
                    summary: sample_summary(base_ms),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 1.0,
                    ci95_low: 1.0,
                    ci95_high: 1.0,
                    mann_whitney_p: 1.0,
                    median_wall_ms: base_ms,
                    peak_rss_kb: Some(5120),
                    rss_delta_pct: Some(0.0),
                    stdout_sha256: "fedcba9876543210fedcba9876543210".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 2,
                    rank: 3,
                    label: format!("{label_prefix}_slow"),
                    is_baseline: false,
                    verdict: BenchVerdict::Slower,
                    reason: Some("slower".to_string()),
                    summary: sample_summary(slow_ms),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: base_ms / slow_ms,
                    ci95_low: (base_ms / slow_ms) * 0.95,
                    ci95_high: (base_ms / slow_ms) * 1.05,
                    mann_whitney_p: 0.003,
                    median_wall_ms: slow_ms,
                    peak_rss_kb: Some(6144),
                    rss_delta_pct: Some(20.0),
                    stdout_sha256: "fedcba9876543210fedcba9876543210".to_string(),
                    matches_baseline_output: true,
                },
            ],
            round_samples: vec![
                MatrixRoundSample {
                    round: 1,
                    order: vec![0, 1, 2],
                    values: vec![base_ms, fast_ms, slow_ms],
                },
                MatrixRoundSample {
                    round: 2,
                    order: vec![1, 2, 0],
                    values: vec![base_ms, fast_ms, slow_ms],
                },
                MatrixRoundSample {
                    round: 3,
                    order: vec![2, 0, 1],
                    values: vec![base_ms, fast_ms, slow_ms],
                },
            ],
            warnings: vec![format!("note {label_prefix}")],
            env_warnings: Vec::new(),
        }
    }

    #[test]
    fn escape_html_escapes_all_special_characters() {
        assert_eq!(
            escape_html("<script>alert('x') & \"y\"</script>"),
            "&lt;script&gt;alert(&#39;x&#39;) &amp; &quot;y&quot;&lt;/script&gt;"
        );
    }

    #[test]
    fn all_html_renderers_escape_xss_and_stay_self_contained() {
        let xss = "<script>alert('x')&\"y\"</script>";
        let (cfg, base, ledger) = sample_session_parts(xss, xss, 100.0, 50.0, 2.0);
        let sess_html = render_session_html(xss, &cfg, &base, &ledger, 3, SvgTheme::Dark);

        let cmp = sample_compare(xss, &format!("opt {xss}"), 100.0, 50.0, 2.0);
        let cmp_html = render_compare_html(&cmp, SvgTheme::Light);

        let mat = sample_matrix(xss, 100.0, 40.0, 150.0);
        let mat_html = render_matrix_html(&mat, SvgTheme::Dark);

        for (name, html) in [
            ("session", &sess_html),
            ("compare", &cmp_html),
            ("matrix", &mat_html),
        ] {
            assert!(
                html.starts_with("<!DOCTYPE html>"),
                "{name}: missing doctype"
            );
            assert!(
                html.contains("<svg ") && html.contains("</svg>"),
                "{name}: missing embedded inline SVG"
            );
            assert!(
                !html.contains("<script>"),
                "{name}: unescaped <script> tag leaked into HTML"
            );
            assert!(
                html.contains("&lt;script&gt;alert(&#39;x&#39;)&amp;&quot;y&quot;&lt;/script&gt;"),
                "{name}: expected strictly escaped XSS payload"
            );
            let without_svg_ns = html.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
            assert!(
                !without_svg_ns.contains("http://") && !without_svg_ns.contains("https://"),
                "{name}: HTML report must not reference external URLs or CDNs"
            );
            assert!(
                !html.contains("<link ")
                    && !html.contains("<script ")
                    && !html.contains("src=")
                    && !html.contains("href="),
                "{name}: HTML report must have no external stylesheet, script, or link tags"
            );
        }
    }

    #[test]
    fn all_html_renderers_guard_against_nan_and_infinity() {
        let assert_no_nonfinite = |name: &str, html: &str| {
            assert!(
                !html.contains("NaN") && !html.contains("nan"),
                "{name}: found NaN in HTML"
            );
            assert!(
                !html.contains("Infinity")
                    && !html.contains("inf ms")
                    && !html.contains("infx")
                    && !html.contains("inf%")
                    && !html.contains(">inf<")
                    && !html.contains("-inf"),
                "{name}: found non-finite inf value in HTML"
            );
        };

        let (mut cfg, mut base, mut ledger) =
            sample_session_parts("demo", "opt", f64::NAN, f64::INFINITY, f64::NEG_INFINITY);
        cfg.best_median_ms = f64::NAN;
        base.timing.median_ms = f64::INFINITY;
        ledger.entries[0].speedup_vs_prev = Some(f64::NAN);
        ledger.entries[0].speedup_vs_baseline = Some(f64::INFINITY);
        ledger.entries[0].ci95_low = Some(f64::NEG_INFINITY);
        ledger.entries[0].ci95_high = Some(f64::NAN);
        ledger.entries[0].mann_whitney_p = Some(f64::INFINITY);
        ledger.entries[0].candidate_median_ms = Some(-5.0);
        assert_no_nonfinite(
            "session",
            &render_session_html("demo", &cfg, &base, &ledger, 1, SvgTheme::Dark),
        );

        let mut cmp = sample_compare("a", "b", f64::NAN, -10.0, f64::INFINITY);
        cmp.stats.ci95_low = f64::NEG_INFINITY;
        cmp.stats.ci95_high = f64::NAN;
        cmp.stats.mann_whitney_p = f64::NAN;
        cmp.pair_samples[0].value_a = f64::INFINITY;
        cmp.pair_samples[0].value_b = f64::NAN;
        cmp.pair_samples[0].ratio = f64::NEG_INFINITY;
        if let Some(ref mut hd) = cmp.heap_diff {
            hd.before_peak_live_kb = f64::NAN;
            hd.after_peak_live_kb = f64::INFINITY;
            hd.peak_live_delta_pct = f64::NEG_INFINITY;
            hd.sites[0].delta_kb = f64::INFINITY;
            hd.sites[0].delta_pct = f64::NAN;
        }
        assert_no_nonfinite("compare", &render_compare_html(&cmp, SvgTheme::Light));

        let mut mat = sample_matrix("cand", 100.0, 50.0, 150.0);
        mat.candidates[0].summary.median_ms = f64::NAN;
        mat.candidates[0].summary.p95_ms = f64::INFINITY;
        mat.candidates[0].summary.mad_ms = f64::NEG_INFINITY;
        mat.candidates[0].speedup_vs_baseline = f64::INFINITY;
        mat.candidates[0].ci95_low = f64::NEG_INFINITY;
        mat.candidates[0].ci95_high = f64::NAN;
        mat.candidates[0].mann_whitney_p = f64::NAN;
        mat.candidates[0].rss_delta_pct = Some(f64::INFINITY);
        mat.round_samples[0].values = vec![f64::NAN, f64::INFINITY, -3.0];
        assert_no_nonfinite("matrix", &render_matrix_html(&mat, SvgTheme::Dark));
    }

    #[test]
    fn all_html_renderers_support_dark_and_light_themes() {
        let (cfg, base, ledger) = sample_session_parts("repo", "opt", 100.0, 50.0, 2.0);
        let cmp = sample_compare("a", "b", 100.0, 50.0, 2.0);
        let mat = sample_matrix("algo", 100.0, 45.0, 130.0);

        for (theme, expected_attr, expected_bg) in [
            (SvgTheme::Dark, "data-theme=\"dark\"", "#0d1117"),
            (SvgTheme::Light, "data-theme=\"light\"", "#ffffff"),
        ] {
            let s = render_session_html("repo", &cfg, &base, &ledger, 2, theme);
            let c = render_compare_html(&cmp, theme);
            let m = render_matrix_html(&mat, theme);

            for (name, html) in [("session", s), ("compare", c), ("matrix", m)] {
                assert!(
                    html.contains(expected_attr),
                    "{name}: missing {expected_attr}"
                );
                assert!(
                    html.contains(expected_bg),
                    "{name}: missing theme bg {expected_bg}"
                );
            }
        }
    }

    #[test]
    fn bisect_html_escapes_xss_guards_nonfinite_and_supports_themes() {
        use crate::bisect::{BisectOutcome, BisectResult, BisectStep};

        let xss = "<script>alert('b')&\"q\"</script>";
        let step = BisectStep {
            step: 1,
            commit_index: 2,
            sha: "abcdef1234567890".to_string(),
            short_sha: "abcdef12".to_string(),
            author: format!("Author {xss}"),
            date: "2026-11-30T00:00:00Z".to_string(),
            subject: format!("commit {xss}"),
            outcome: BisectOutcome::Bad,
            reason: format!("slow {xss}"),
            good_median_ms: f64::NAN,
            commit_median_ms: f64::INFINITY,
            wall_delta_pct: f64::NEG_INFINITY,
            paired_ratio_median: f64::NAN,
            ci95_low: f64::NEG_INFINITY,
            ci95_high: f64::INFINITY,
            mann_whitney_p: f64::NAN,
            good_peak_rss_kb: Some(4096),
            commit_peak_rss_kb: Some(8192),
            rss_delta_pct: Some(f64::INFINITY),
            stdout_sha256: "0123456789abcdef".to_string(),
            outputs_identical: true,
        };
        let res = BisectResult {
            repo_root: "/tmp/r".to_string(),
            host: sample_host(xss),
            good_ref: format!("good-{xss}"),
            good_sha: "000011112222".to_string(),
            bad_ref: "HEAD".to_string(),
            bad_sha: "abcdef1234567890".to_string(),
            bench_cmd: format!("bench {xss}"),
            total_commits: 5,
            runs: 7,
            warmup: 1,
            threshold_pct: f64::NAN,
            alpha: f64::INFINITY,
            max_rss_regression_pct: None,
            check_output: false,
            good_stdout_sha256: "0123456789abcdef".to_string(),
            regression_found: true,
            culprit: Some(step.clone()),
            steps: vec![step],
            summary: format!("summary {xss}"),
        };

        for (theme, expected_attr, expected_bg) in [
            (SvgTheme::Dark, "data-theme=\"dark\"", "#0d1117"),
            (SvgTheme::Light, "data-theme=\"light\"", "#ffffff"),
        ] {
            let html = render_bisect_html(&res, theme);
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.contains(expected_attr));
            assert!(html.contains(expected_bg));
            assert!(html.contains("<svg ") && html.contains("</svg>"));
            assert!(!html.contains("<script>"));
            assert!(
                html.contains("&lt;script&gt;alert(&#39;b&#39;)&amp;&quot;q&quot;&lt;/script&gt;")
            );
            assert!(!html.contains("NaN") && !html.contains("Infinity") && !html.contains("inf%"));
            let without_ns = html.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
            assert!(!without_ns.contains("http://") && !without_ns.contains("https://"));
        }
    }

    #[test]
    fn profile_diff_html_escapes_xss_guards_nonfinite_and_supports_themes() {
        use crate::profile_diff::{ProfileDiffEntry, ProfileSourceFormat};

        let xss = "<script>alert('p')&\"q\"</script>";
        let rep = ProfileDiffReport {
            base_label: format!("base-{xss}"),
            cand_label: format!("cand-{xss}"),
            base_format: ProfileSourceFormat::FoldedStacks,
            cand_format: ProfileSourceFormat::FoldedStacks,
            unit: "samples".to_string(),
            inclusive: false,
            top: 20,
            min_delta_pp: f64::NAN,
            base_total_samples: f64::INFINITY,
            cand_total_samples: 100.0,
            total_functions: 2,
            displayed_functions: 2,
            regressed_count: 1,
            improved_count: 1,
            added_count: 0,
            removed_count: 0,
            unchanged_count: 0,
            entries: vec![
                ProfileDiffEntry {
                    function: format!("hot_{xss}"),
                    file: Some(format!("src/{xss}.rs")),
                    status: HotspotStatus::Regressed,
                    base_samples: 20.0,
                    cand_samples: 50.0,
                    delta_samples: 30.0,
                    base_pct: 20.0,
                    cand_pct: 50.0,
                    delta_pp: 30.0,
                    base_self_samples: 20.0,
                    cand_self_samples: 50.0,
                    base_self_pct: 20.0,
                    cand_self_pct: 50.0,
                    self_delta_pp: 30.0,
                    base_inclusive_samples: 20.0,
                    cand_inclusive_samples: 50.0,
                    base_inclusive_pct: 20.0,
                    cand_inclusive_pct: 50.0,
                    inclusive_delta_pp: 30.0,
                },
                ProfileDiffEntry {
                    function: "cool_fn".to_string(),
                    file: None,
                    status: HotspotStatus::Improved,
                    base_samples: f64::NAN,
                    cand_samples: f64::NEG_INFINITY,
                    delta_samples: f64::NAN,
                    base_pct: f64::INFINITY,
                    cand_pct: 10.0,
                    delta_pp: f64::NAN,
                    base_self_samples: 40.0,
                    cand_self_samples: 10.0,
                    base_self_pct: 40.0,
                    cand_self_pct: 10.0,
                    self_delta_pp: -30.0,
                    base_inclusive_samples: 40.0,
                    cand_inclusive_samples: 10.0,
                    base_inclusive_pct: 40.0,
                    cand_inclusive_pct: 10.0,
                    inclusive_delta_pp: -30.0,
                },
            ],
        };

        for (theme, expected_attr, expected_bg) in [
            (SvgTheme::Dark, "data-theme=\"dark\"", "#0d1117"),
            (SvgTheme::Light, "data-theme=\"light\"", "#ffffff"),
        ] {
            let html = render_profile_diff_html(&rep, theme);
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.contains(expected_attr));
            assert!(html.contains(expected_bg));
            assert!(html.contains("<svg ") && html.contains("</svg>"));
            assert!(html.contains("viewBox=\"0 0 120 14\""));
            assert!(!html.contains("<script>"));
            assert!(
                html.contains("&lt;script&gt;alert(&#39;p&#39;)&amp;&quot;q&quot;&lt;/script&gt;")
            );
            assert!(!html.contains("NaN") && !html.contains("Infinity") && !html.contains("infpp"));
            let without_ns = html.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
            assert!(!without_ns.contains("http://") && !without_ns.contains("https://"));
        }
    }

    #[test]
    fn suite_html_escapes_xss_guards_nonfinite_and_supports_themes() {
        use crate::suite::SuiteBenchResult;

        let xss = "<script>alert('s')&\"q\"</script>";
        let rep = SuiteReport {
            config_path: format!("oa-{xss}.toml"),
            host: sample_host(xss),
            dry_run: false,
            passed: false,
            total_benches: 1,
            selected_benches: 1,
            executed_benches: 1,
            improved_count: 0,
            passed_count: 0,
            regressed_count: 0,
            budget_exceeded_count: 1,
            output_mismatch_count: 0,
            error_count: 0,
            skipped_count: 0,
            results: vec![SuiteBenchResult {
                name: format!("bench_{xss}"),
                status: SuiteBenchStatus::BudgetExceeded,
                passed: false,
                metric: MetricTarget::Wall,
                runs: 5,
                warmup: 1,
                threshold: 5.0,
                alpha: 0.05,
                check_output: true,
                baseline: Some("echo a".into()),
                baseline_snapshot: None,
                candidate: "echo b".into(),
                tags: vec![format!("tag_{xss}")],
                max_wall_ms: Some(f64::NAN),
                max_rss_kib: Some(1024),
                verdict: Some(BenchVerdict::Slower),
                baseline_median_ms: Some(f64::INFINITY),
                candidate_median_ms: Some(f64::NAN),
                wall_delta_pct: Some(f64::INFINITY),
                speedup_ratio: Some(f64::NAN),
                ci95_low: Some(f64::NAN),
                ci95_high: Some(f64::INFINITY),
                mann_whitney_p: Some(f64::NAN),
                baseline_peak_rss_kib: Some(1024),
                candidate_peak_rss_kib: Some(2048),
                rss_delta_pct: Some(f64::INFINITY),
                outputs_identical: Some(true),
                stdout_sha256_a: Some("abcd".into()),
                stdout_sha256_b: Some("abcd".into()),
                wall_regressed: false,
                rss_regressed: false,
                wall_budget_exceeded: true,
                rss_budget_exceeded: true,
                output_mismatch: false,
                failure_reasons: vec![format!("budget {xss}")],
                warnings: Vec::new(),
                snapshot_path: None,
            }],
            filtered_out_benches: Vec::new(),
            env_warnings: vec![format!("env {xss}")],
        };

        for (theme, expected_attr, expected_bg) in [
            (SvgTheme::Dark, "data-theme=\"dark\"", "#0d1117"),
            (SvgTheme::Light, "data-theme=\"light\"", "#ffffff"),
        ] {
            let html = render_suite_html(&rep, theme);
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.contains(expected_attr));
            assert!(html.contains(expected_bg));
            assert!(html.contains("<svg ") && html.contains("</svg>"));
            assert!(!html.contains("<script>"));
            assert!(
                html.contains("&lt;script&gt;alert(&#39;s&#39;)&amp;&quot;q&quot;&lt;/script&gt;")
            );
            assert!(!html.contains("NaN") && !html.contains("Infinity") && !html.contains("inf%"));
            let without_ns = html.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
            assert!(!without_ns.contains("http://") && !without_ns.contains("https://"));
        }
    }
}
