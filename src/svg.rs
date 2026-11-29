use crate::heaptrack::HeapDiff;
use crate::profiler::ProfileDiff;
use crate::session::{CompareResult, MetricTarget};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgTheme {
    Dark,
    Light,
}

impl SvgTheme {
    pub fn parse_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            other => Err(format!(
                "invalid SVG theme '{other}': expected 'dark' or 'light'"
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SvgStep {
    pub label: String,
    pub subtitle: String,
    pub value: f64,
    pub gain: f64,
    pub p_value: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct SvgChartData {
    pub repo_name: String,
    pub metric: MetricTarget,
    pub baseline_value: f64,
    pub best_value: f64,
    pub cumulative_gain: f64,
    pub rss_before_kb: Option<u64>,
    pub rss_after_kb: Option<u64>,
    pub sha256_prefix: String,
    pub locked_files: usize,
    pub kept_count: usize,
    pub reverted_count: usize,
    pub steps: Vec<SvgStep>,
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn format_metric_value(val: f64, metric: MetricTarget) -> String {
    match metric {
        MetricTarget::Wall | MetricTarget::Pareto => format!("{val:.2} ms"),
        MetricTarget::Rss => {
            if val >= 1024.0 {
                format!("{:.1} MiB", val / 1024.0)
            } else {
                format!("{val:.0} KiB")
            }
        }
    }
}

/// Renders a self-contained dark or light SVG chart of an `oa` optimization session.
pub fn render_session_svg(data: &SvgChartData, theme: SvgTheme) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        bar_base,
        bar_accent,
        pill_bg,
        pill_text,
    ) = match theme {
        SvgTheme::Dark => (
            "#0d1117",
            "#30363d",
            "#21262d",
            "#e6edf3",
            "#8b949e",
            "#6e7681",
            "#161b22",
            "#30363d",
            if data.metric == MetricTarget::Rss {
                "#58a6ff"
            } else {
                "#3fb950"
            },
            "#161b22",
            if data.metric == MetricTarget::Rss {
                "#58a6ff"
            } else {
                "#3fb950"
            },
        ),
        SvgTheme::Light => (
            "#ffffff",
            "#d0d7de",
            "#eaeef2",
            "#1f2328",
            "#57606a",
            "#6e7781",
            "#f6f8fa",
            "#d8dee4",
            if data.metric == MetricTarget::Rss {
                "#0969da"
            } else {
                "#1a7f37"
            },
            "#f6f8fa",
            if data.metric == MetricTarget::Rss {
                "#0969da"
            } else {
                "#1a7f37"
            },
        ),
    };

    let width = 820usize;
    let bar_x = 246usize;
    let bar_max_w = 340.0f64;
    let row_h = 46usize;

    // Build rows: always start with Baseline, then up to 6 kept steps (or Best if none).
    let mut rows: Vec<(String, String, f64, f64, bool, Option<f64>)> = Vec::new();
    rows.push((
        "Baseline".to_string(),
        "refs/oa/baseline".to_string(),
        data.baseline_value,
        1.0,
        true,
        None,
    ));

    if data.steps.is_empty() {
        rows.push((
            "Best".to_string(),
            "refs/oa/best".to_string(),
            data.best_value,
            data.cumulative_gain,
            false,
            None,
        ));
    } else {
        let start = data.steps.len().saturating_sub(6);
        for s in &data.steps[start..] {
            rows.push((
                truncate_chars(&s.label, 28),
                truncate_chars(&s.subtitle, 32),
                s.value,
                s.gain,
                false,
                s.p_value,
            ));
        }
    }

    let max_val = rows.iter().map(|r| r.2).fold(0.0f64, f64::max).max(1e-6);

    let header_h = 74usize;
    let footer_h = 50usize;
    let height = header_h + rows.len() * row_h + footer_h;

    let metric_label = match data.metric {
        MetricTarget::Wall => "wall latency",
        MetricTarget::Rss => "peak RSS",
        MetricTarget::Pareto => "pareto (wall + RSS)",
    };

    let headline = format!("{} ({metric_label})", truncate_chars(&data.repo_name, 36));
    let badge_text = format!(
        "{:.2}x {} | SHA-256 {}",
        data.cumulative_gain,
        if data.metric == MetricTarget::Rss {
            "less RAM"
        } else {
            "faster"
        },
        truncate_chars(&data.sha256_prefix, 12)
    );

    let rss_note = match (data.rss_before_kb, data.rss_after_kb) {
        (Some(b), Some(a)) if b > 0 => {
            let pct = ((a as f64 - b as f64) / b as f64) * 100.0;
            format!(
                " | Peak RSS {:.1} -> {:.1} MiB ({:+.1}%)",
                b as f64 / 1024.0,
                a as f64 / 1024.0,
                pct
            )
        }
        _ => String::new(),
    };

    let footer_left = format!(
        "{} locked files | {} kept, {} reverted{rss_note}",
        data.locked_files, data.kept_count, data.reverted_count
    );

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&format!("oa optimization report for {}", data.repo_name))
    ));
    svg.push_str("  <style>\n");
    svg.push_str(&format!(
        "    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .label {{ font: 600 12.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .meta {{ font: 400 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_muted}; }}\n"
    ));
    svg.push_str(&format!(
        "    .val {{ font: 600 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .gain {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_accent}; }}\n"
    ));
    svg.push_str(&format!(
        "    .pill {{ font: 600 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_text}; }}\n"
    ));
    svg.push_str("  </style>\n");

    // Outer card
    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>\n",
        width - 2,
        height - 2
    ));

    // Header
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"32\" class=\"title\">{}</text>\n",
        xml_escape(&headline)
    ));
    svg.push_str(
        "  <text x=\"24\" y=\"50\" class=\"sub\">Balanced interleaved A/B pairs | shorter bar is better</text>\n",
    );

    // Verified pill on top right
    let pill_w = (badge_text.chars().count() * 7 + 22).clamp(180, 310);
    let pill_x = width - 24 - pill_w;
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{border}\" stroke-width=\"1\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">{}</text>\n",
        pill_x + pill_w / 2,
        xml_escape(&badge_text)
    ));

    // Header divider
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        header_h - 8,
        width - 24,
        header_h - 8
    ));

    // Rows
    for (idx, (label, subtitle, val, gain, is_baseline, p_val)) in rows.iter().enumerate() {
        let y = header_h + idx * row_h;
        let frac = (val / max_val).clamp(0.03, 1.0);
        let fill_w = (bar_max_w * frac).round().max(8.0) as usize;
        let fill_color = if *is_baseline { bar_base } else { bar_accent };

        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"label\">{}</text>\n",
            y + 18,
            xml_escape(label)
        ));
        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"meta\">{}</text>\n",
            y + 33,
            xml_escape(subtitle)
        ));

        // Bar track + bar fill
        svg.push_str(&format!(
            "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
            y + 13,
            bar_max_w as usize
        ));
        svg.push_str(&format!(
            "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{fill_w}\" height=\"14\" rx=\"4\" fill=\"{fill_color}\"/>\n",
            y + 13
        ));

        // Value + gain on right
        let val_str = format_metric_value(*val, data.metric);
        let gain_str = if *is_baseline {
            "1.00x".to_string()
        } else {
            format!("{gain:.2}x")
        };
        let p_str = match p_val {
            Some(p) => format!("p={p:.4}"),
            None if *is_baseline => "baseline".to_string(),
            None => "verified".to_string(),
        };

        svg.push_str(&format!(
            "  <text x=\"656\" y=\"{}\" text-anchor=\"end\" class=\"{}\">{}</text>\n",
            y + 24,
            if *is_baseline { "meta" } else { "gain" },
            xml_escape(&gain_str)
        ));
        svg.push_str(&format!(
            "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"val\">{}</text>\n",
            width - 24,
            y + 18,
            xml_escape(&val_str)
        ));
        svg.push_str(&format!(
            "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">{}</text>\n",
            width - 24,
            y + 33,
            xml_escape(&p_str)
        ));
    }

    // Footer divider & text
    let footer_y = header_h + rows.len() * row_h + 6;
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"{footer_y}\" x2=\"{}\" y2=\"{footer_y}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        width - 24
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"{}\" class=\"meta\">{}</text>\n",
        footer_y + 24,
        xml_escape(&footer_left)
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">generated by oa report --format svg</text>\n",
        width - 24,
        footer_y + 24
    ));

    svg.push_str("</svg>\n");
    svg
}

/// Renders a dual-axis Wall Time + Peak RSS SVG card when both metrics are available.
fn render_pareto_compare_svg(
    res: &CompareResult,
    rss_a_kb: u64,
    rss_b_kb: u64,
    theme: SvgTheme,
) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        bar_base,
        wall_good,
        rss_good,
        bad_color,
        pill_bg,
    ) = match theme {
        SvgTheme::Dark => (
            "#0d1117", "#30363d", "#21262d", "#e6edf3", "#8b949e", "#6e7681", "#161b22", "#30363d",
            "#3fb950", "#58a6ff", "#f85149", "#161b22",
        ),
        SvgTheme::Light => (
            "#ffffff", "#d0d7de", "#eaeef2", "#1f2328", "#57606a", "#6e7781", "#f6f8fa", "#d8dee4",
            "#1a7f37", "#0969da", "#cf222e", "#f6f8fa",
        ),
    };

    let width = 820usize;
    let height = 318usize;
    let bar_x = 228usize;
    let bar_max_w = 356.0f64;

    let wall_a = res.stats.baseline.median_ms.max(1e-6);
    let wall_b = res.stats.candidate.median_ms.max(1e-6);
    let wall_max = wall_a.max(wall_b);
    let wall_ratio = res.stats.paired_ratio_median;
    let wall_fill = if wall_b <= wall_a {
        wall_good
    } else {
        bad_color
    };

    let rss_a_mib = (rss_a_kb as f64) / 1024.0;
    let rss_b_mib = (rss_b_kb as f64) / 1024.0;
    let rss_max = rss_a_mib.max(rss_b_mib).max(1e-6);
    let rss_pct = ((rss_b_kb as f64 - rss_a_kb as f64) / rss_a_kb.max(1) as f64) * 100.0;
    let rss_fill = if rss_b_kb <= rss_a_kb {
        rss_good
    } else if (rss_b_kb as f64) > (rss_a_kb as f64) * 1.05 {
        bad_color
    } else {
        bar_base
    };

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare: {}", truncate_chars(b, 40)))
        .unwrap_or_else(|| "oa compare (wall + Peak RSS)".to_string());

    let pill_text = format!("{wall_ratio:.2}x wall | {rss_pct:+.1}% RSS");
    let pill_color = if wall_b <= wall_a && rss_b_kb <= rss_a_kb {
        wall_good
    } else if wall_b > wall_a || (rss_b_kb as f64) > (rss_a_kb as f64) * 1.05 {
        bad_color
    } else {
        rss_good
    };

    let sha_label = if res.outputs_identical {
        format!(
            "SHA-256 {}",
            res.stdout_sha256_a.chars().take(12).collect::<String>()
        )
    } else {
        "stdout differs".to_string()
    };

    let label_a = truncate_chars(&res.cmd_a, 24);
    let label_b = truncate_chars(&res.cmd_b, 24);

    let wall_a_w = (bar_max_w * (wall_a / wall_max)).round().max(8.0) as usize;
    let wall_b_w = (bar_max_w * (wall_b / wall_max)).round().max(8.0) as usize;
    let rss_a_w = (bar_max_w * (rss_a_mib / rss_max)).round().max(8.0) as usize;
    let rss_b_w = (bar_max_w * (rss_b_mib / rss_max)).round().max(8.0) as usize;

    let pill_w = (pill_text.chars().count() * 7 + 26).clamp(180, 320);
    let pill_x = width - 24 - pill_w;

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&title)
    ));
    svg.push_str("  <style>\n");
    svg.push_str(&format!(
        "    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .sec {{ font: 700 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; letter-spacing: 0.6px; fill: {text_secondary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .label {{ font: 600 12px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .meta {{ font: 400 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_muted}; }}\n"
    ));
    svg.push_str(&format!(
        "    .val {{ font: 600 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .pill {{ font: 700 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_color}; }}\n"
    ));
    svg.push_str("  </style>\n");

    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>\n",
        width - 2,
        height - 2
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"32\" class=\"title\">{}</text>\n",
        xml_escape(&title)
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"50\" class=\"sub\">Balanced interleaved A/B (n={}, 95% CI [{:.2}x, {:.2}x], Mann-Whitney p={:.4})</text>\n",
        res.stats.baseline.count, res.stats.ci95_low, res.stats.ci95_high, res.stats.mann_whitney_p
    ));
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{border}\" stroke-width=\"1\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">{}</text>\n",
        pill_x + pill_w / 2,
        xml_escape(&pill_text)
    ));
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"66\" x2=\"{}\" y2=\"66\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        width - 24
    ));

    // Section 1: Wall Time
    svg.push_str(
        "  <text x=\"24\" y=\"88\" class=\"sec\">WALL TIME (MEDIAN MS, LOWER IS BETTER)</text>\n",
    );
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"114\" class=\"label\">Baseline ({})</text>\n",
        xml_escape(&label_a)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"102\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
        bar_max_w as usize
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"102\" width=\"{wall_a_w}\" height=\"14\" rx=\"4\" fill=\"{bar_base}\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"114\" text-anchor=\"end\" class=\"val\">{wall_a:.2} ms</text>\n",
        width - 24
    ));

    svg.push_str(&format!(
        "  <text x=\"24\" y=\"146\" class=\"label\">Candidate ({})</text>\n",
        xml_escape(&label_b)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"134\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
        bar_max_w as usize
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"134\" width=\"{wall_b_w}\" height=\"14\" rx=\"4\" fill=\"{wall_fill}\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"668\" y=\"146\" text-anchor=\"end\" style=\"font: 700 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {wall_fill};\">{wall_ratio:.2}x</text>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"146\" text-anchor=\"end\" class=\"val\">{wall_b:.2} ms</text>\n",
        width - 24
    ));

    // Section 2: Peak RSS
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"168\" x2=\"{}\" y2=\"168\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        width - 24
    ));
    svg.push_str(
        "  <text x=\"24\" y=\"190\" class=\"sec\">PEAK RSS (MIB, LOWER IS BETTER)</text>\n",
    );
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"216\" class=\"label\">Baseline ({})</text>\n",
        xml_escape(&label_a)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"204\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
        bar_max_w as usize
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"204\" width=\"{rss_a_w}\" height=\"14\" rx=\"4\" fill=\"{bar_base}\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"216\" text-anchor=\"end\" class=\"val\">{rss_a_mib:.1} MiB</text>\n",
        width - 24
    ));

    svg.push_str(&format!(
        "  <text x=\"24\" y=\"248\" class=\"label\">Candidate ({})</text>\n",
        xml_escape(&label_b)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"236\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
        bar_max_w as usize
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"236\" width=\"{rss_b_w}\" height=\"14\" rx=\"4\" fill=\"{rss_fill}\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"668\" y=\"248\" text-anchor=\"end\" style=\"font: 700 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {rss_fill};\">{rss_pct:+.1}%</text>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"248\" text-anchor=\"end\" class=\"val\">{rss_b_mib:.1} MiB</text>\n",
        width - 24
    ));

    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"274\" x2=\"{}\" y2=\"274\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        width - 24
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"296\" class=\"meta\">Verdict: {:?} | {}</text>\n",
        res.verdict,
        xml_escape(&sha_label)
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"296\" text-anchor=\"end\" class=\"meta\">generated by oa compare --svg</text>\n",
        width - 24
    ));
    svg.push_str("</svg>\n");
    svg
}

/// Renders a self-contained dark or light SVG chart for a standalone `oa compare` run.
pub fn render_compare_svg(res: &CompareResult, theme: SvgTheme) -> String {
    if res.metric != MetricTarget::Rss {
        if let (Some(ra), Some(rb)) = (res.peak_rss_a_kb, res.peak_rss_b_kb) {
            if ra > 0 && rb > 0 {
                return render_pareto_compare_svg(res, ra, rb, theme);
            }
        }
    }
    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare: {}", truncate_chars(b, 44)))
        .unwrap_or_else(|| "oa compare".to_string());
    let sha_prefix = res.stdout_sha256_a.chars().take(12).collect::<String>();
    let data = SvgChartData {
        repo_name: title,
        metric: res.metric,
        baseline_value: res.stats.baseline.median_ms,
        best_value: res.stats.candidate.median_ms,
        cumulative_gain: res.stats.paired_ratio_median,
        rss_before_kb: res.peak_rss_a_kb,
        rss_after_kb: res.peak_rss_b_kb,
        sha256_prefix: if res.outputs_identical {
            sha_prefix
        } else {
            "differs".to_string()
        },
        locked_files: 0,
        kept_count: res.stats.baseline.count,
        reverted_count: 0,
        steps: vec![SvgStep {
            label: truncate_chars(&res.cmd_b, 28),
            subtitle: format!(
                "95% CI [{:.2}x, {:.2}x] | n={}",
                res.stats.ci95_low, res.stats.ci95_high, res.stats.baseline.count
            ),
            value: res.stats.candidate.median_ms,
            gain: res.stats.paired_ratio_median,
            p_value: Some(res.stats.mann_whitney_p),
        }],
    };
    let rendered = render_session_svg(&data, theme);
    rendered
        .replace(
            "refs/oa/baseline",
            &xml_escape(&truncate_chars(&res.cmd_a, 32)),
        )
        .replace(
            "generated by oa report --format svg",
            "generated by oa compare --svg",
        )
}

#[derive(Debug, Clone)]
struct DivergingRow {
    label: String,
    before: f64,
    after: f64,
    delta: f64,
}

#[allow(clippy::too_many_arguments)]
fn render_diverging_diff_svg(
    title: &str,
    subtitle: &str,
    pill_text: &str,
    pill_good: bool,
    unit: &str,
    rows: &[DivergingRow],
    footer_left: &str,
    footer_right: &str,
    theme: SvgTheme,
) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        good_color,
        bad_color,
        pill_bg,
    ) = match theme {
        SvgTheme::Dark => (
            "#0d1117", "#30363d", "#21262d", "#e6edf3", "#8b949e", "#6e7681", "#161b22", "#3fb950",
            "#f85149", "#161b22",
        ),
        SvgTheme::Light => (
            "#ffffff", "#d0d7de", "#eaeef2", "#1f2328", "#57606a", "#6e7781", "#f6f8fa", "#1a7f37",
            "#cf222e", "#f6f8fa",
        ),
    };

    let width = 860usize;
    let shown: Vec<&DivergingRow> = rows.iter().take(10).collect();
    let row_h = 38usize;
    let header_h = 84usize;
    let footer_h = 46usize;
    let height = header_h + shown.len().max(1) * row_h + footer_h;

    let track_x = 340usize;
    let track_w = 340usize;
    let zero_x = track_x + track_w / 2;
    let half_w = (track_w / 2) as f64 - 4.0;
    let max_abs = shown
        .iter()
        .map(|r| r.delta.abs())
        .fold(0.0f64, f64::max)
        .max(0.01);

    let pill_color = if pill_good { good_color } else { bad_color };
    let pill_w = (pill_text.chars().count() * 7 + 26).clamp(160, 320);
    let pill_x = width - 24 - pill_w;

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(title)
    ));
    svg.push_str("  <style>\n");
    svg.push_str(&format!(
        "    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .label {{ font: 500 11.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .meta {{ font: 400 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_muted}; }}\n"
    ));
    svg.push_str(&format!(
        "    .pill {{ font: 700 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_color}; }}\n"
    ));
    svg.push_str("  </style>\n");

    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>\n",
        width - 2,
        height - 2
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"30\" class=\"title\">{}</text>\n",
        xml_escape(&truncate_chars(title, 54))
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"48\" class=\"sub\">{}</text>\n",
        xml_escape(&truncate_chars(subtitle, 74))
    ));
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"16\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{border}\" stroke-width=\"1\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"33\" text-anchor=\"middle\" class=\"pill\">{}</text>\n",
        pill_x + pill_w / 2,
        xml_escape(pill_text)
    ));
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"62\" x2=\"{}\" y2=\"62\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        width - 24
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"76\" text-anchor=\"end\" class=\"meta\">saved (-{unit})</text>\n",
        zero_x - 8
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"76\" class=\"meta\">added (+{unit})</text>\n",
        zero_x + 8
    ));

    let body_top = header_h;
    if shown.is_empty() {
        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"sub\">No measurable per-site deltas.</text>\n",
            body_top + 22
        ));
    } else {
        svg.push_str(&format!(
            "  <line x1=\"{zero_x}\" y1=\"{}\" x2=\"{zero_x}\" y2=\"{}\" stroke=\"{border}\" stroke-width=\"1\"/>\n",
            body_top,
            body_top + shown.len() * row_h - 4
        ));
        for (idx, r) in shown.iter().enumerate() {
            let y = body_top + idx * row_h;
            let bar_y = y + 9;
            let text_y = y + 20;
            let w = ((r.delta.abs() / max_abs) * half_w).round().max(4.0) as usize;
            let (bx, fill) = if r.delta <= 0.0 {
                (zero_x.saturating_sub(w), good_color)
            } else {
                (zero_x, bad_color)
            };
            svg.push_str(&format!(
                "  <text x=\"24\" y=\"{text_y}\" class=\"label\">{}</text>\n",
                xml_escape(&truncate_chars(&r.label, 42))
            ));
            svg.push_str(&format!(
                "  <rect x=\"{track_x}\" y=\"{bar_y}\" width=\"{track_w}\" height=\"14\" rx=\"3\" fill=\"{track_bg}\"/>\n"
            ));
            svg.push_str(&format!(
                "  <rect x=\"{bx}\" y=\"{bar_y}\" width=\"{w}\" height=\"14\" rx=\"3\" fill=\"{fill}\"/>\n"
            ));
            svg.push_str(&format!(
                "  <text x=\"{}\" y=\"{text_y}\" text-anchor=\"end\" style=\"font: 700 11.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {fill};\">{:+.1} {unit}</text>\n",
                width - 24,
                r.delta
            ));
            svg.push_str(&format!(
                "  <text x=\"24\" y=\"{}\" class=\"meta\">{:.1} -> {:.1} {unit}</text>\n",
                y + 33,
                r.before,
                r.after
            ));
        }
    }

    let footer_y = height - 16;
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        height - footer_h + 6,
        width - 24,
        height - footer_h + 6
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"{footer_y}\" class=\"meta\">{}</text>\n",
        xml_escape(footer_left)
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"{footer_y}\" text-anchor=\"end\" class=\"meta\">{}</text>\n",
        width - 24,
        xml_escape(footer_right)
    ));
    svg.push_str("</svg>\n");
    svg
}

/// Renders a dark or light diverging horizontal bar chart of peak-live heap deltas (`oa compare --heap-track --diff-svg`).
pub fn render_heap_diff_svg(res: &CompareResult, hd: &HeapDiff, theme: SvgTheme) -> String {
    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("Heap diff: {}", truncate_chars(b, 42)))
        .unwrap_or_else(|| "Peak-Live Heap Diff (--heap-track)".to_string());
    let subtitle = format!(
        "Peak live: {:.1} -> {:.1} KiB ({:+.1}%) | Total churn: {:.1} -> {:.1} KiB ({:+.1}%)",
        hd.before_peak_live_kb,
        hd.after_peak_live_kb,
        hd.peak_live_delta_pct,
        hd.before_total_alloc_kb,
        hd.after_total_alloc_kb,
        hd.total_alloc_delta_pct,
    );
    let pill = format!(
        "{:+.1}% peak live | {:+.1}% churn",
        hd.peak_live_delta_pct, hd.total_alloc_delta_pct
    );
    let rows: Vec<DivergingRow> = hd
        .sites
        .iter()
        .map(|s| DivergingRow {
            label: s.site.clone(),
            before: s.before_kb,
            after: s.after_kb,
            delta: s.delta_kb,
        })
        .collect();
    let footer_left = format!(
        "Wall {:.2}x | SHA-256 {}",
        res.stats.paired_ratio_median,
        res.stdout_sha256_a.chars().take(12).collect::<String>()
    );
    render_diverging_diff_svg(
        &title,
        &subtitle,
        &pill,
        hd.peak_live_delta_pct <= 0.0,
        "KiB",
        &rows,
        &footer_left,
        "generated by oa compare --heap-track --diff-svg",
        theme,
    )
}

/// Renders a dark or light diverging horizontal bar chart of CPU hotspot self-time deltas (`oa profile --diff-from ... --svg`).
pub fn render_profile_diff_svg(diff: &ProfileDiff, title: &str, theme: SvgTheme) -> String {
    let subtitle = format!(
        "Wall: {:.2} ms -> {:.2} ms ({:+.1}%){}",
        diff.before_wall_ms,
        diff.after_wall_ms,
        diff.wall_delta_pct,
        diff.new_top_hotspot
            .as_deref()
            .map(|h| format!(" | Top now: {h}"))
            .unwrap_or_default()
    );
    let pill = format!("{:+.1}% wall time", diff.wall_delta_pct);
    let rows: Vec<DivergingRow> = diff
        .changes
        .iter()
        .map(|c| DivergingRow {
            label: if c.file.is_empty() {
                c.function.clone()
            } else {
                format!("{} ({})", c.function, c.file)
            },
            before: c.before_self_ms,
            after: c.after_self_ms,
            delta: c.delta_ms,
        })
        .collect();
    render_diverging_diff_svg(
        title,
        &subtitle,
        &pill,
        diff.wall_delta_pct <= 0.0,
        "ms",
        &rows,
        "Green = CPU self-time removed | Red = CPU self-time added",
        "generated by oa profile --diff-from --svg",
        theme,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heaptrack::HeapSiteDelta;
    use crate::profiler::HotspotDelta;
    use crate::stats::{BenchVerdict, ComparisonStats, SampleSummary};

    #[test]
    fn renders_profile_diff_svg_with_escaped_labels() {
        let diff = ProfileDiff {
            before_wall_ms: 100.0,
            after_wall_ms: 42.5,
            wall_delta_pct: -57.5,
            new_top_hotspot: Some("parse_json".to_string()),
            changes: vec![
                HotspotDelta {
                    function: "Vec<Node>::push".to_string(),
                    file: "src/walk.rs".to_string(),
                    before_self_ms: 60.0,
                    after_self_ms: 10.0,
                    delta_ms: -50.0,
                    delta_pct: -83.3,
                },
                HotspotDelta {
                    function: "top_k_heap".to_string(),
                    file: "src/walk.rs".to_string(),
                    before_self_ms: 0.0,
                    after_self_ms: 4.5,
                    delta_ms: 4.5,
                    delta_pct: 100.0,
                },
            ],
        };
        let svg = render_profile_diff_svg(&diff, "Hotspot diff", SvgTheme::Dark);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("Vec&lt;Node&gt;::push"));
        assert!(svg.contains("-50.0 ms"));
        assert!(svg.contains("+4.5 ms"));
        assert!(svg.contains("#3fb950"));
        assert!(svg.contains("#f85149"));
    }

    #[test]
    fn renders_heap_diff_svg_light_theme() {
        let summary = SampleSummary {
            count: 10,
            median_ms: 50.0,
            mean_ms: 50.0,
            min_ms: 48.0,
            max_ms: 52.0,
            p95_ms: 51.5,
            iqr_ms: 1.0,
            mad_ms: 0.5,
            cv_pct: 1.0,
        };
        let hd = HeapDiff {
            before_peak_live_kb: 42000.0,
            after_peak_live_kb: 18000.0,
            peak_live_delta_pct: -57.1,
            before_total_alloc_kb: 320000.0,
            after_total_alloc_kb: 95000.0,
            total_alloc_delta_pct: -70.3,
            sites: vec![HeapSiteDelta {
                site: "walk_dir (src/dir_walker.rs:486)".to_string(),
                before_kb: 18091.3,
                after_kb: 3200.0,
                delta_kb: -14891.3,
                delta_pct: -82.3,
            }],
        };
        let res = CompareResult {
            cmd_a: "base".to_string(),
            cmd_b: "opt".to_string(),
            bench_cmd: Some("dust /usr/share".to_string()),
            metric: MetricTarget::Wall,
            verdict: BenchVerdict::Faster,
            reason: None,
            stats: ComparisonStats {
                baseline: summary.clone(),
                candidate: summary,
                speedup_median: 1.6,
                paired_ratio_median: 1.6,
                ci95_low: 1.5,
                ci95_high: 1.7,
                mann_whitney_p: 0.0,
                verdict: BenchVerdict::Faster,
                reason: "verified".to_string(),
            },
            secondary_stats: None,
            peak_rss_a_kb: Some(67204),
            peak_rss_b_kb: Some(29144),
            heap_diff: Some(hd.clone()),
            stdout_sha256_a: "abcdef0123456789abcdef0123456789".to_string(),
            stdout_sha256_b: "abcdef0123456789abcdef0123456789".to_string(),
            outputs_identical: true,
            pair_samples: vec![],
            warnings: vec![],
        };
        let svg = render_heap_diff_svg(&res, &hd, SvgTheme::Light);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("-14891.3 KiB"));
        assert!(svg.contains("#1a7f37"));
    }
}
