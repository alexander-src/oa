use crate::bisect::{BisectOutcome, BisectResult};
use crate::guard::hash_prefix;
use crate::session::{
    build_session_svg_data, BaselineRecord, CompareMatrixResult, CompareResult, LedgerResponse,
    MetricTarget, SessionConfig,
};
use crate::stats::BenchVerdict;
use crate::svg::{
    render_bisect_svg, render_compare_svg, render_heap_diff_svg, render_matrix_svg,
    render_session_svg, SvgTheme,
};

/// Strictly escapes HTML special characters (`&`, `<`, `>`, `"`, `'`) to prevent XSS.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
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

fn render_html_shell(title: &str, subtitle: &str, theme: SvgTheme, body: &str) -> String {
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
    let escaped_title = escape_html(title);
    let escaped_subtitle = escape_html(subtitle);

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\" data-theme=\"{theme_name}\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
  <title>{escaped_title}</title>\n\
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
        <h1>{escaped_title}</h1>\n\
        <p class=\"subtitle\">{escaped_subtitle}</p>\n\
      </div>\n\
      <span class=\"version-pill\">oa v{version} | {theme_name}</span>\n\
    </header>\n\
{body}\
    <footer>\n\
      <span>Generated by oa (self-contained offline HTML report)</span>\n\
      <span>Zero external dependencies | inline SVG + CSS</span>\n\
    </footer>\n\
  </main>\n\
</body>\n\
</html>\n"
    )
}

fn render_warnings_section(warnings: &[String]) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let mut out =
        String::from("    <section class=\"warnings\">\n      <h2>Warnings</h2>\n      <ul>\n");
    for w in warnings {
        out.push_str(&format!("        <li>{}</li>\n", escape_html(w)));
    }
    out.push_str("      </ul>\n    </section>\n");
    out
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

    let mut body = String::with_capacity(8192);
    body.push_str("    <section class=\"kpi-grid\">\n");
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Cumulative Gain</div>\n\
         <div class=\"kpi-value {gain_tone}\">{gain:.2}x</div>\n\
         <div class=\"kpi-sub\">Metric: {}</div>\n\
         </div>\n",
        escape_html(metric_label(config.metric))
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Median Wall Time</div>\n\
         <div class=\"kpi-value\">{best_ms:.2} ms</div>\n\
         <div class=\"kpi-sub\">Baseline {base_ms:.2} ms ({wall_ratio:.2}x)</div>\n\
         </div>\n"
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Peak RSS</div>\n\
         <div class=\"kpi-value {rss_kpi_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">{}</div>\n\
         </div>\n",
        escape_html(&rss_kpi_val),
        escape_html(&rss_kpi_sub)
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Experiments &amp; Locks</div>\n\
         <div class=\"kpi-value\">{} kept / {} rev</div>\n\
         <div class=\"kpi-sub\">{} Cheat Guard locked file(s)</div>\n\
         </div>\n",
        ledger.kept_count, ledger.reverted_count, locked_files
    ));
    body.push_str("    </section>\n");

    body.push_str("    <section class=\"chart-wrap\">\n");
    body.push_str(&chart_svg);
    body.push_str("    </section>\n");

    let sha_prefix = hash_prefix(&baseline.output_snapshot.stdout_sha256, 16);
    let base_sha = hash_prefix(&ledger.baseline_commit, 10);
    let best_sha = hash_prefix(&ledger.best_commit, 10);

    body.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Repository</dt><dd><code>{}</code></dd></div>\n",
        escape_html(repo_name)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Host</dt><dd><code>{} {}</code> ({}, {} CPUs)</dd></div>\n",
        escape_html(&config.host.os),
        escape_html(&config.host.arch),
        escape_html(&config.host.cpu_model),
        config.host.logical_cpus
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>{}</code></dd></div>\n",
        escape_html(&config.bench_cmd)
    ));
    if let Some(ref tc) = config.test_cmd {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Test Command</dt><dd><code>{}</code></dd></div>\n",
            escape_html(tc)
        ));
    }
    if let Some(ref bc) = config.build_cmd {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Build Command</dt><dd><code>{}</code></dd></div>\n",
            escape_html(bc)
        ));
    }
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Commits</dt><dd><code>{}</code> -&gt; <code>{}</code></dd></div>\n",
        escape_html(base_sha),
        escape_html(best_sha)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Equivalence SHA-256</dt><dd><code>{}</code> (exit {})</dd></div>\n",
        escape_html(sha_prefix),
        baseline.output_snapshot.exit_code
    ));
    body.push_str("      </dl>\n    </section>\n");

    body.push_str("    <h2>Experiment Ledger</h2>\n    <div class=\"table-wrap\">\n");
    if ledger.entries.is_empty() {
        body.push_str("      <p class=\"empty-note\">No experiments recorded yet.</p>\n");
    } else {
        let (gain_col, med_col) = match config.metric {
            MetricTarget::Wall | MetricTarget::Pareto => ("vs Prev", "Median (ms)"),
            MetricTarget::Rss => ("Reduction", "Median (KiB)"),
        };
        body.push_str(&format!(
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
        ));
        for e in &ledger.entries {
            let status_class = if e.action == "KEPT" {
                "badge-good"
            } else {
                "badge-neutral"
            };
            let pareto_tag = if ledger.pareto_frontier_ids.contains(&e.id) {
                " <span class=\"badge badge-accent\">Pareto</span>"
            } else {
                ""
            };
            let files_cell = if e.changed_files.is_empty() {
                "<code>-</code>".to_string()
            } else {
                format!("<code>{}</code>", escape_html(&e.changed_files.join(", ")))
            };
            let sp_prev = e
                .speedup_vs_prev
                .map(|v| format!("{:.2}x", sanitize_ratio(v)))
                .unwrap_or_else(|| "-".to_string());
            let sp_base = e
                .speedup_vs_baseline
                .map(|v| format!("{:.2}x", sanitize_ratio(v)))
                .unwrap_or_else(|| "-".to_string());
            let ci = match (e.ci95_low, e.ci95_high) {
                (Some(lo), Some(hi)) => format!(
                    "[{:.2}x, {:.2}x]",
                    sanitize_non_negative(lo),
                    sanitize_non_negative(hi)
                ),
                _ => "-".to_string(),
            };
            let pval = e
                .mann_whitney_p
                .map(|v| format!("{:.4}", sanitize_prob(v)))
                .unwrap_or_else(|| "-".to_string());
            let med = e
                .candidate_median_ms
                .map(|v| format!("{:.2}", sanitize_non_negative(v)))
                .unwrap_or_else(|| "-".to_string());
            let rss = e
                .candidate_peak_rss_kb
                .map(|kb| format!("{kb} KiB"))
                .unwrap_or_else(|| "-".to_string());

            body.push_str(&format!(
                "          <tr>\n\
                 <td class=\"num\">{}</td>\n\
                 <td><span class=\"badge {status_class}\">{}</span>{pareto_tag}</td>\n\
                 <td>{}</td>\n\
                 <td>{files_cell}</td>\n\
                 <td class=\"num\">{sp_prev}</td>\n\
                 <td class=\"num\">{sp_base}</td>\n\
                 <td class=\"num\">{ci}</td>\n\
                 <td class=\"num\">{pval}</td>\n\
                 <td class=\"num\">{med}</td>\n\
                 <td class=\"num\">{rss}</td>\n\
                 </tr>\n",
                e.id,
                escape_html(&e.action),
                escape_html(&e.hypothesis)
            ));
        }
        body.push_str("        </tbody>\n      </table>\n");
    }
    body.push_str("    </div>\n");

    if !ledger.dead_ends.is_empty() {
        body.push_str(
            "    <h2>Dead Ends Ruled Out</h2>\n    <section class=\"dead-ends\">\n      <ul>\n",
        );
        for d in &ledger.dead_ends {
            body.push_str(&format!("        <li>{}</li>\n", escape_html(d)));
        }
        body.push_str("      </ul>\n    </section>\n");
    }

    body.push_str("    <h2>Reproduce</h2>\n    <pre><code>oa verify\noa evaluate --against baseline</code></pre>\n");

    render_html_shell(
        &format!("oa Optimization Report: {repo_name}"),
        &format!(
            "Equivalence-gated optimization ledger ({} metric, baseline {} -> best {})",
            metric_label(config.metric),
            base_sha,
            best_sha
        ),
        theme,
        &body,
    )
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

    let mut body = String::with_capacity(8192);
    body.push_str("    <section class=\"kpi-grid\">\n");
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Paired Ratio</div>\n\
         <div class=\"kpi-value {gain_tone}\">{ratio:.2}x</div>\n\
         <div class=\"kpi-sub\">95% CI [{ci_lo:.2}x, {ci_hi:.2}x] | p={p_val:.4}</div>\n\
         </div>\n"
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Verdict</div>\n\
         <div class=\"kpi-value\"><span class=\"badge {verdict_class}\">{:?}</span></div>\n\
         <div class=\"kpi-sub\">n={} balanced interleaved pairs</div>\n\
         </div>\n",
        res.verdict, res.stats.baseline.count
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Median ({unit})</div>\n\
         <div class=\"kpi-value\">{} -&gt; {}</div>\n\
         <div class=\"kpi-sub\">Metric: {}</div>\n\
         </div>\n",
        escape_html(&format_metric_value(base_med, res.metric)),
        escape_html(&format_metric_value(cand_med, res.metric)),
        escape_html(metric_label(res.metric))
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Peak RSS / Output</div>\n\
         <div class=\"kpi-value {rss_kpi_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">{} | <span class=\"{eq_tone}\">{eq_val}</span></div>\n\
         </div>\n",
        escape_html(&rss_kpi_val),
        escape_html(&rss_kpi_sub)
    ));
    body.push_str("    </section>\n");

    body.push_str("    <section class=\"chart-wrap\">\n");
    body.push_str(&chart_svg);
    body.push_str("    </section>\n");

    if let Some(ref hd) = res.heap_diff {
        let heap_svg = render_heap_diff_svg(res, hd, theme);
        body.push_str("    <h2>Peak-Live Heap Diff</h2>\n    <section class=\"chart-wrap\">\n");
        body.push_str(&heap_svg);
        body.push_str("    </section>\n");
        if !hd.sites.is_empty() {
            body.push_str(
                "    <div class=\"table-wrap\">\n      <table>\n        <thead>\n          <tr>\n\
                 <th>Allocation Site</th>\n\
                 <th class=\"num\">Before (KiB)</th>\n\
                 <th class=\"num\">After (KiB)</th>\n\
                 <th class=\"num\">Delta (KiB)</th>\n\
                 <th class=\"num\">Delta %</th>\n\
                 </tr>\n        </thead>\n        <tbody>\n",
            );
            for s in hd.sites.iter().take(12) {
                body.push_str(&format!(
                    "          <tr>\n\
                     <td><code>{}</code></td>\n\
                     <td class=\"num\">{:.1}</td>\n\
                     <td class=\"num\">{:.1}</td>\n\
                     <td class=\"num\">{:+.1}</td>\n\
                     <td class=\"num\">{:+.1}%</td>\n\
                     </tr>\n",
                    escape_html(&s.site),
                    sanitize_non_negative(s.before_kb),
                    sanitize_non_negative(s.after_kb),
                    sanitize_signed(s.delta_kb),
                    sanitize_signed(s.delta_pct)
                ));
            }
            body.push_str("        </tbody>\n      </table>\n    </div>\n");
        }
    }

    body.push_str(&render_warnings_section(&res.warnings));

    body.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    if let Some(ref bcmd) = res.bench_cmd {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>{}</code></dd></div>\n",
            escape_html(bcmd)
        ));
    }
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Baseline (A)</dt><dd><code>{}</code></dd></div>\n",
        escape_html(&res.cmd_a)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Candidate (B)</dt><dd><code>{}</code></dd></div>\n",
        escape_html(&res.cmd_b)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Output Equivalence</dt><dd><span class=\"{eq_tone}\">{eq_val}</span> (A <code>{}</code>, B <code>{}</code>)</dd></div>\n",
        escape_html(sha_a_short),
        escape_html(sha_b_short)
    ));
    if let Some(ref reason) = res.reason {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Statistical Summary</dt><dd>{}</dd></div>\n",
            escape_html(reason)
        ));
    }
    body.push_str("      </dl>\n    </section>\n");

    body.push_str("    <h2>Distribution Summary</h2>\n    <div class=\"table-wrap\">\n");
    body.push_str(&format!(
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
    ));
    if let (Some(a), Some(b)) = (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        body.push_str(&format!(
            "          <tr><td>Peak RSS</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>\n",
            escape_html(&format_rss_kb(a)),
            escape_html(&format_rss_kb(b))
        ));
    }
    body.push_str("        </tbody>\n      </table>\n    </div>\n");

    body.push_str("    <h2>Interleaved Pair Samples</h2>\n    <div class=\"table-wrap\">\n");
    if res.pair_samples.is_empty() {
        body.push_str("      <p class=\"empty-note\">No per-pair sample breakdown recorded.</p>\n");
    } else {
        body.push_str(&format!(
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">Pair</th>\n\
             <th>Order</th>\n\
             <th class=\"num\">Baseline ({unit})</th>\n\
             <th class=\"num\">Candidate ({unit})</th>\n\
             <th class=\"num\">Ratio (A/B)</th>\n\
             </tr>\n        </thead>\n        <tbody>\n"
        ));
        for s in &res.pair_samples {
            body.push_str(&format!(
                "          <tr>\n\
                 <td class=\"num\">{}</td>\n\
                 <td><code>{}</code></td>\n\
                 <td class=\"num\">{:.3}</td>\n\
                 <td class=\"num\">{:.3}</td>\n\
                 <td class=\"num\">{:.3}x</td>\n\
                 </tr>\n",
                s.pair,
                escape_html(&s.order),
                sanitize_non_negative(s.value_a),
                sanitize_non_negative(s.value_b),
                sanitize_ratio(s.ratio)
            ));
        }
        body.push_str("        </tbody>\n      </table>\n");
    }
    body.push_str("    </div>\n");

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare: {b}"))
        .unwrap_or_else(|| "oa compare report".to_string());
    render_html_shell(
        &title,
        &format!(
            "Balanced interleaved A/B benchmark ({} metric, Mann-Whitney U + 95% bootstrap CI)",
            metric_label(res.metric)
        ),
        theme,
        &body,
    )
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

    let mut body = String::with_capacity(10240);
    body.push_str("    <section class=\"kpi-grid\">\n");
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Rank #1 (Fastest)</div>\n\
         <div class=\"kpi-value\">{}</div>\n\
         <div class=\"kpi-sub\">Median {}</div>\n\
         </div>\n",
        escape_html(&res.fastest_label),
        escape_html(&format_metric_value(top_med, res.metric))
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Best vs Baseline</div>\n\
         <div class=\"kpi-value {top_tone}\">{top_gain:.2}x</div>\n\
         <div class=\"kpi-sub\">95% CI [{top_ci_lo:.2}x, {top_ci_hi:.2}x] | p={top_p:.4}</div>\n\
         </div>\n"
    ));
    body.push_str(&format!(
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
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Equivalence Gate</div>\n\
         <div class=\"kpi-value {eq_tone}\">{eq_label}</div>\n\
         <div class=\"kpi-sub\">Baseline SHA-256 <code>{}</code></div>\n\
         </div>\n",
        escape_html(base_sha)
    ));
    body.push_str("    </section>\n");

    body.push_str("    <section class=\"chart-wrap\">\n");
    body.push_str(&chart_svg);
    body.push_str("    </section>\n");

    body.push_str(&render_warnings_section(&res.warnings));

    body.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Host</dt><dd><code>{} {}</code> ({}, {} CPUs)</dd></div>\n",
        escape_html(&res.host.os),
        escape_html(&res.host.arch),
        escape_html(&res.host.cpu_model),
        res.host.logical_cpus
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Metric</dt><dd>{}</dd></div>\n",
        escape_html(metric_label(res.metric))
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Reference Baseline</dt><dd><code>{}</code></dd></div>\n",
        escape_html(&res.baseline_label)
    ));
    if let Some(ref bcmd) = res.bench_cmd {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>{}</code></dd></div>\n",
            escape_html(bcmd)
        ));
    }
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Baseline SHA-256</dt><dd><code>{}</code></dd></div>\n",
        escape_html(base_sha)
    ));
    body.push_str("      </dl>\n    </section>\n");

    body.push_str("    <h2>Ranked Candidates</h2>\n    <div class=\"table-wrap\">\n");
    body.push_str(&format!(
        "      <table>\n        <thead>\n          <tr>\n\
         <th class=\"num\">Rank</th>\n\
         <th>Candidate</th>\n\
         <th class=\"num\">Median ({unit})</th>\n\
         <th class=\"num\">p95 / MAD ({unit})</th>\n\
         <th class=\"num\">vs Baseline</th>\n\
         <th class=\"num\">95% CI</th>\n\
         <th class=\"num\">p-value</th>\n"
    ));
    if has_rss {
        body.push_str("            <th class=\"num\">Peak RSS</th>\n");
    }
    body.push_str(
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

        let ratio_cell = if c.is_baseline {
            "1.00x (base)".to_string()
        } else {
            format!("{ratio:.2}x")
        };
        let ratio_class = if c.is_baseline {
            "tone-neutral"
        } else if c.verdict == BenchVerdict::Slower {
            "tone-bad"
        } else {
            ratio_tone_class(ratio)
        };
        let ci_cell = if c.is_baseline {
            "-".to_string()
        } else {
            format!("[{ci_lo:.2}x, {ci_hi:.2}x]")
        };
        let p_cell = if c.is_baseline {
            "-".to_string()
        } else {
            format!("{pval:.4}")
        };
        let output_cell = if c.is_baseline {
            format!(
                "<code>{}</code>",
                escape_html(hash_prefix(&c.stdout_sha256, 12))
            )
        } else if c.matches_baseline_output {
            "<span class=\"badge badge-good\">identical</span>".to_string()
        } else {
            format!(
                "<span class=\"badge badge-bad\">differs</span> <code>{}</code>",
                escape_html(hash_prefix(&c.stdout_sha256, 12))
            )
        };
        let verdict_cell = if c.is_baseline {
            "<span class=\"badge badge-accent\">Baseline</span>".to_string()
        } else {
            format!(
                "<span class=\"badge {}\">{:?}</span>",
                verdict_badge_class(c.verdict),
                c.verdict
            )
        };

        body.push_str(&format!(
            "          <tr>\n\
             <td class=\"num\">#{}</td>\n\
             <td><code>{}</code></td>\n\
             <td class=\"num\">{med:.2}</td>\n\
             <td class=\"num\">{p95:.2} / {mad:.2}</td>\n\
             <td class=\"num {ratio_class}\">{ratio_cell}</td>\n\
             <td class=\"num\">{ci_cell}</td>\n\
             <td class=\"num\">{p_cell}</td>\n",
            c.rank,
            escape_html(&c.label)
        ));
        if has_rss {
            let rss_cell = match (c.peak_rss_kb, c.rss_delta_pct, c.is_baseline) {
                (Some(kb), _, true) => format!("{kb} KiB"),
                (Some(kb), Some(pct), false) => format!("{kb} KiB ({:+.1}%)", sanitize_signed(pct)),
                (Some(kb), None, false) => format!("{kb} KiB"),
                _ => "-".to_string(),
            };
            body.push_str(&format!("            <td class=\"num\">{rss_cell}</td>\n"));
        }
        body.push_str(&format!(
            "            <td>{output_cell}</td>\n\
             <td>{verdict_cell}</td>\n\
             </tr>\n"
        ));
    }
    body.push_str("        </tbody>\n      </table>\n    </div>\n");

    body.push_str("    <h2>Interleaved Round Samples</h2>\n    <div class=\"table-wrap\">\n");
    if res.round_samples.is_empty() {
        body.push_str(
            "      <p class=\"empty-note\">No per-round sample breakdown recorded.</p>\n",
        );
    } else {
        // Order column headers by original candidate index (0..N) to align with `round.values[idx]`.
        let mut by_index: Vec<_> = res.candidates.iter().collect();
        by_index.sort_by_key(|c| c.index);

        body.push_str(
            "      <table>\n        <thead>\n          <tr>\n\
             <th class=\"num\">Round</th>\n\
             <th>Execution Order</th>\n",
        );
        for c in &by_index {
            let tag = if c.is_baseline { " [base]" } else { "" };
            body.push_str(&format!(
                "            <th class=\"num\">[{}] {}{} ({unit})</th>\n",
                c.index,
                escape_html(&c.label),
                tag
            ));
        }
        body.push_str("          </tr>\n        </thead>\n        <tbody>\n");
        for r in &res.round_samples {
            let order_str: Vec<String> = r.order.iter().map(|i| i.to_string()).collect();
            body.push_str(&format!(
                "          <tr>\n\
                 <td class=\"num\">{}</td>\n\
                 <td><code>[{}]</code></td>\n",
                r.round,
                order_str.join(", ")
            ));
            for c in &by_index {
                let cell = r
                    .values
                    .get(c.index)
                    .map(|&v| format!("{:.3}", sanitize_non_negative(v)))
                    .unwrap_or_else(|| "-".to_string());
                body.push_str(&format!("            <td class=\"num\">{cell}</td>\n"));
            }
            body.push_str("          </tr>\n");
        }
        body.push_str("        </tbody>\n      </table>\n");
    }
    body.push_str("    </div>\n");

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare matrix: {b}"))
        .unwrap_or_else(|| "oa compare matrix report".to_string());
    render_html_shell(
        &title,
        &format!(
            "Balanced round-robin comparison across {} candidates ({} metric)",
            res.candidates.len(),
            metric_label(res.metric)
        ),
        theme,
        &body,
    )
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

    let mut body = String::with_capacity(8192);
    body.push_str("    <section class=\"kpi-grid\">\n");
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">First Regressing Commit</div>\n\
         <div class=\"kpi-value {culprit_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">{}</div>\n\
         </div>\n",
        escape_html(&culprit_val),
        escape_html(&culprit_sub)
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Wall Impact</div>\n\
         <div class=\"kpi-value {impact_tone}\">{}</div>\n\
         <div class=\"kpi-sub\">{}</div>\n\
         </div>\n",
        escape_html(&impact_val),
        escape_html(&impact_sub)
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Binary Search Efficiency</div>\n\
         <div class=\"kpi-value\">{} / {}</div>\n\
         <div class=\"kpi-sub\">step(s) evaluated across {} commit(s)</div>\n\
         </div>\n",
        res.steps.len(),
        res.total_commits,
        res.total_commits
    ));
    body.push_str(&format!(
        "      <div class=\"kpi-card\">\n\
         <div class=\"kpi-label\">Statistical Gate</div>\n\
         <div class=\"kpi-value\">&gt;+{threshold:.1}%</div>\n\
         <div class=\"kpi-sub\">n={} interleaved runs | alpha={alpha:.3}</div>\n\
         </div>\n",
        res.runs
    ));
    body.push_str("    </section>\n");

    body.push_str("    <section class=\"chart-wrap\">\n");
    body.push_str(&chart_svg);
    body.push_str("    </section>\n");

    body.push_str("    <section class=\"meta-panel\">\n      <dl class=\"meta-grid\">\n");
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Range</dt><dd><code>{}</code> (<code>{}</code>) .. <code>{}</code> (<code>{}</code>)</dd></div>\n",
        escape_html(&res.good_ref),
        escape_html(good_sha_short),
        escape_html(&res.bad_ref),
        escape_html(bad_sha_short)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Benchmark Command</dt><dd><code>{}</code></dd></div>\n",
        escape_html(&res.bench_cmd)
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Host</dt><dd><code>{} {}</code> ({}, {} CPUs)</dd></div>\n",
        escape_html(&res.host.os),
        escape_html(&res.host.arch),
        escape_html(&res.host.cpu_model),
        res.host.logical_cpus
    ));
    body.push_str(&format!(
        "        <div class=\"meta-item\"><dt>Good Output SHA-256</dt><dd><code>{}</code></dd></div>\n",
        escape_html(good_out_short)
    ));
    if let Some(ref c) = res.culprit {
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Culprit Author</dt><dd>{} ({})</dd></div>\n",
            escape_html(&c.author),
            escape_html(&c.date)
        ));
        body.push_str(&format!(
            "        <div class=\"meta-item\"><dt>Culprit Reason</dt><dd>{}</dd></div>\n",
            escape_html(&c.reason)
        ));
    }
    body.push_str("      </dl>\n    </section>\n");

    body.push_str("    <h2>Bisection Step History</h2>\n    <div class=\"table-wrap\">\n");
    if res.steps.is_empty() {
        body.push_str("      <p class=\"empty-note\">No commits evaluated.</p>\n");
    } else {
        body.push_str(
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
            let rss_cell = s
                .rss_delta_pct
                .map(|p| format!("{:+.1}%", sanitize_signed(p)))
                .unwrap_or_else(|| "-".to_string());
            let out_cell = if s.outputs_identical {
                "<span class=\"badge badge-good\">identical</span>".to_string()
            } else {
                format!(
                    "<span class=\"badge badge-bad\">differs</span> <code>{}</code>",
                    escape_html(hash_prefix(&s.stdout_sha256, 10))
                )
            };

            body.push_str(&format!(
                "          <tr>\n\
                 <td class=\"num\">{}</td>\n\
                 <td><code>{}</code></td>\n\
                 <td>{}</td>\n\
                 <td><span class=\"badge {badge_class}\">{outcome_text}</span>{culprit_badge}</td>\n\
                 <td class=\"num\">{good_ms:.2}</td>\n\
                 <td class=\"num\">{comm_ms:.2}</td>\n\
                 <td class=\"num\">{wall_delta:+.1}%</td>\n\
                 <td class=\"num\">[{ci_lo:.2}x, {ci_hi:.2}x]</td>\n\
                 <td class=\"num\">{p_val:.4}</td>\n\
                 <td class=\"num\">{rss_cell}</td>\n\
                 <td>{out_cell}</td>\n\
                 </tr>\n",
                s.step,
                escape_html(&s.short_sha),
                escape_html(&s.subject),
            ));
        }
        body.push_str("        </tbody>\n      </table>\n");
    }
    body.push_str("    </div>\n");

    render_html_shell(
        &format!("oa bisect: {}..{}", res.good_ref, res.bad_ref),
        &format!(
            "Statistical git regression bisection ({} commits, {} tested)",
            res.total_commits,
            res.steps.len()
        ),
        theme,
        &body,
    )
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
}
