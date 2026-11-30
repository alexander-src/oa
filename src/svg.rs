use std::fmt::Write as _;

use crate::bisect::{BisectOutcome, BisectResult};
use crate::heaptrack::HeapDiff;
use crate::profile_diff::ProfileDiffReport;
use crate::profiler::ProfileDiff;
use crate::session::{CompareMatrixResult, CompareResult, MetricTarget};
use crate::stats::BenchVerdict;
use crate::suite::SuiteReport;
use crate::trend::TrendReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgTheme {
    Dark,
    Light,
}

impl SvgTheme {
    pub fn parse_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            other => Err(format!(
                "invalid SVG theme '{other}': expected 'auto', 'dark', or 'light'"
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

fn write_xml_escaped(out: &mut String, s: &str) {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&apos;",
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

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_xml_escaped(&mut out, s);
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

fn bar_width(val: f64, max_val: f64, bar_max_w: f64, min_w: f64) -> usize {
    let v = sanitize_non_negative(val);
    let m = sanitize_non_negative(max_val);
    let frac = if m > 0.0 {
        (v / m).clamp(0.03, 1.0)
    } else {
        0.03
    };
    (bar_max_w * frac).round().clamp(min_w, bar_max_w) as usize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GainTrend {
    Improvement,
    Neutral,
    Regression,
}

fn classify_gain(gain: f64) -> GainTrend {
    let g = sanitize_ratio(gain);
    if g < 0.995 {
        GainTrend::Regression
    } else if g > 1.005 {
        GainTrend::Improvement
    } else {
        GainTrend::Neutral
    }
}

fn gain_badge_phrase(gain: f64, metric: MetricTarget) -> &'static str {
    match (classify_gain(gain), metric) {
        (GainTrend::Improvement, MetricTarget::Rss) => "less RAM",
        (GainTrend::Improvement, MetricTarget::Wall | MetricTarget::Pareto) => "faster",
        (GainTrend::Regression, MetricTarget::Rss) => "more RAM",
        (GainTrend::Regression, MetricTarget::Wall | MetricTarget::Pareto) => "slower",
        (GainTrend::Neutral, _) => "no change",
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

struct BarChartChrome {
    aria_label: String,
    baseline_subtitle: String,
    footer_left: String,
    footer_right: String,
}

fn render_bar_chart_svg(data: &SvgChartData, chrome: &BarChartChrome, theme: SvgTheme) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        bar_base,
        bar_good,
        bar_neutral,
        bar_regress,
        pill_bg,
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
            "#8b949e",
            "#f85149",
            "#161b22",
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
            "#57606a",
            "#cf222e",
            "#f6f8fa",
        ),
    };

    let cumulative_gain = sanitize_ratio(data.cumulative_gain);
    let overall_trend = classify_gain(cumulative_gain);
    let pill_text = match overall_trend {
        GainTrend::Improvement => bar_good,
        GainTrend::Neutral => bar_neutral,
        GainTrend::Regression => bar_regress,
    };

    let width = 820usize;
    let bar_x = 246usize;
    let bar_max_w = 340.0f64;
    let row_h = 46usize;

    // Build rows: always start with Baseline, then up to 6 kept steps (or Best if none).
    let mut rows: Vec<(String, String, f64, f64, bool, Option<f64>)> = Vec::new();
    rows.push((
        "Baseline".to_string(),
        truncate_chars(&chrome.baseline_subtitle, 32),
        sanitize_non_negative(data.baseline_value),
        1.0,
        true,
        None,
    ));

    if data.steps.is_empty() {
        rows.push((
            "Best".to_string(),
            "refs/oa/best".to_string(),
            sanitize_non_negative(data.best_value),
            cumulative_gain,
            false,
            None,
        ));
    } else {
        let start = data.steps.len().saturating_sub(6);
        for s in &data.steps[start..] {
            rows.push((
                truncate_chars(&s.label, 28),
                truncate_chars(&s.subtitle, 32),
                sanitize_non_negative(s.value),
                sanitize_ratio(s.gain),
                false,
                s.p_value.map(sanitize_prob),
            ));
        }
    }

    let max_val = rows.iter().map(|r| r.2).fold(0.0f64, f64::max);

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
        "{cumulative_gain:.2}x {} | SHA-256 {}",
        gain_badge_phrase(cumulative_gain, data.metric),
        truncate_chars(&data.sha256_prefix, 12)
    );

    let mut svg = String::with_capacity(4096);
    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\""
    );
    write_xml_escaped(&mut svg, &chrome.aria_label);
    let _ = write!(
        svg,
        "\">
  <style>
    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}
    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}
    .label {{ font: 600 12.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}
    .meta {{ font: 400 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_muted}; }}
    .val {{ font: 600 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_primary}; }}
    .gain {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_good}; }}
    .neutral {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_neutral}; }}
    .regress {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_regress}; }}
    .pill {{ font: 600 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_text}; }}
  </style>
  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>
  <text x=\"24\" y=\"32\" class=\"title\">",
        width - 2,
        height - 2
    );
    write_xml_escaped(&mut svg, &headline);
    svg.push_str(
        "</text>\n  <text x=\"24\" y=\"50\" class=\"sub\">Balanced interleaved A/B pairs | shorter bar is better</text>\n",
    );

    // Status pill on top right
    let pill_w = (badge_text.chars().count() * 7 + 22).clamp(180, 320);
    let pill_x = width - 24 - pill_w;
    let pill_stroke = if overall_trend == GainTrend::Regression {
        bar_regress
    } else {
        border
    };
    let _ = write!(
        svg,
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{pill_stroke}\" stroke-width=\"1\"/>\n  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">",
        pill_x + pill_w / 2
    );
    write_xml_escaped(&mut svg, &badge_text);
    let _ = writeln!(
        svg,
        "</text>\n  <line x1=\"24\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{divider}\" stroke-width=\"1\"/>",
        header_h - 8,
        width - 24,
        header_h - 8
    );

    // Rows
    for (idx, (label, subtitle, val, gain, is_baseline, p_val)) in rows.iter().enumerate() {
        let y = header_h + idx * row_h;
        let fill_w = bar_width(*val, max_val, bar_max_w, 8.0);
        let (fill_color, gain_class) = if *is_baseline {
            (bar_base, "meta")
        } else {
            match classify_gain(*gain) {
                GainTrend::Improvement => (bar_good, "gain"),
                GainTrend::Neutral => (bar_neutral, "neutral"),
                GainTrend::Regression => (bar_regress, "regress"),
            }
        };

        let _ = write!(svg, "  <text x=\"24\" y=\"{}\" class=\"label\">", y + 18);
        write_xml_escaped(&mut svg, label);
        let _ = write!(
            svg,
            "</text>\n  <text x=\"24\" y=\"{}\" class=\"meta\">",
            y + 33
        );
        write_xml_escaped(&mut svg, subtitle);
        let _ = write!(
            svg,
            "</text>
  <rect x=\"{bar_x}\" y=\"{}\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>
  <rect x=\"{bar_x}\" y=\"{}\" width=\"{fill_w}\" height=\"14\" rx=\"4\" fill=\"{fill_color}\"/>
  <text x=\"656\" y=\"{}\" text-anchor=\"end\" class=\"{gain_class}\">",
            y + 13,
            bar_max_w as usize,
            y + 13,
            y + 24
        );
        if *is_baseline {
            svg.push_str("1.00x");
        } else {
            let _ = write!(svg, "{gain:.2}x");
        }
        let _ = write!(
            svg,
            "</text>\n  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"val\">",
            width - 24,
            y + 18
        );
        write_xml_escaped(&mut svg, &format_metric_value(*val, data.metric));
        let _ = write!(
            svg,
            "</text>\n  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">",
            width - 24,
            y + 33
        );
        match p_val {
            Some(p) => {
                let _ = write!(svg, "p={p:.4}");
            }
            None if *is_baseline => svg.push_str("baseline"),
            None => svg.push_str("verified"),
        }
        svg.push_str("</text>\n");
    }

    // Footer divider & text
    let footer_y = header_h + rows.len() * row_h + 6;
    let _ = write!(
        svg,
        "  <line x1=\"24\" y1=\"{footer_y}\" x2=\"{}\" y2=\"{footer_y}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n  <text x=\"24\" y=\"{}\" class=\"meta\">",
        width - 24,
        footer_y + 24
    );
    write_xml_escaped(&mut svg, &chrome.footer_left);
    let _ = write!(
        svg,
        "</text>\n  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">",
        width - 24,
        footer_y + 24
    );
    write_xml_escaped(&mut svg, &chrome.footer_right);
    svg.push_str("</text>\n</svg>\n");
    svg
}

/// Renders a self-contained dark or light SVG chart of an `oa` optimization session.
pub fn render_session_svg(data: &SvgChartData, theme: SvgTheme) -> String {
    let rss_note = match (data.rss_before_kb, data.rss_after_kb) {
        (Some(b), Some(a)) if b > 0 => {
            let pct = sanitize_signed(((a as f64 - b as f64) / b as f64) * 100.0);
            format!(
                " | Peak RSS {:.1} -> {:.1} MiB ({:+.1}%)",
                b as f64 / 1024.0,
                a as f64 / 1024.0,
                pct
            )
        }
        _ => String::new(),
    };
    let chrome = BarChartChrome {
        aria_label: format!("oa optimization report for {}", data.repo_name),
        baseline_subtitle: "refs/oa/baseline".to_string(),
        footer_left: format!(
            "{} locked files | {} kept, {} reverted{rss_note}",
            data.locked_files, data.kept_count, data.reverted_count
        ),
        footer_right: "generated by oa report --format svg".to_string(),
    };
    render_bar_chart_svg(data, &chrome, theme)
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

    let wall_a = sanitize_non_negative(res.stats.baseline.median_ms);
    let wall_b = sanitize_non_negative(res.stats.candidate.median_ms);
    let wall_max = wall_a.max(wall_b);
    let wall_ratio = sanitize_ratio(res.stats.paired_ratio_median);
    let wall_trend = classify_gain(wall_ratio);
    let wall_regressed = wall_trend == GainTrend::Regression || wall_b > wall_a;
    let wall_fill = if wall_regressed {
        bad_color
    } else if wall_trend == GainTrend::Neutral && (wall_b - wall_a).abs() < 1e-9 {
        text_secondary
    } else {
        wall_good
    };

    let rss_a_mib = (rss_a_kb as f64) / 1024.0;
    let rss_b_mib = (rss_b_kb as f64) / 1024.0;
    let rss_max = rss_a_mib.max(rss_b_mib);
    let rss_pct = if rss_a_kb > 0 {
        sanitize_signed(((rss_b_kb as f64 - rss_a_kb as f64) / rss_a_kb as f64) * 100.0)
    } else {
        0.0
    };
    let rss_regressed = (rss_b_kb as f64) > (rss_a_kb as f64) * 1.05;
    let rss_fill = if rss_b_kb <= rss_a_kb {
        rss_good
    } else if rss_regressed {
        bad_color
    } else {
        bar_base
    };

    let ci_low = sanitize_non_negative(res.stats.ci95_low);
    let ci_high = sanitize_non_negative(res.stats.ci95_high);
    let p_val = sanitize_prob(res.stats.mann_whitney_p);

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare: {}", truncate_chars(b, 40)))
        .unwrap_or_else(|| "oa compare (wall + Peak RSS)".to_string());

    let wall_pill_word = match wall_trend {
        GainTrend::Regression => "slower",
        GainTrend::Improvement => "wall",
        GainTrend::Neutral => "wall",
    };
    let pill_text = format!("{wall_ratio:.2}x {wall_pill_word} | {rss_pct:+.1}% RSS");
    let any_regression = wall_regressed || rss_regressed;
    let pill_color = if any_regression {
        bad_color
    } else if wall_b <= wall_a && rss_b_kb <= rss_a_kb {
        wall_good
    } else {
        rss_good
    };
    let pill_stroke = if any_regression { bad_color } else { border };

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

    let wall_a_w = bar_width(wall_a, wall_max, bar_max_w, 8.0);
    let wall_b_w = bar_width(wall_b, wall_max, bar_max_w, 8.0);
    let rss_a_w = bar_width(rss_a_mib, rss_max, bar_max_w, 8.0);
    let rss_b_w = bar_width(rss_b_mib, rss_max, bar_max_w, 8.0);

    let pill_w = (pill_text.chars().count() * 7 + 26).clamp(180, 340);
    let pill_x = width - 24 - pill_w;

    let subtitle = format!(
        "Balanced interleaved A/B (n={}, 95% CI [{ci_low:.2}x, {ci_high:.2}x], Mann-Whitney p={p_val:.4})",
        res.stats.baseline.count
    );
    let footer_left = format!("Verdict: {:?} | {sha_label}", res.verdict);
    let footer_right = "generated by oa compare --svg";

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
        "  <text x=\"24\" y=\"50\" class=\"sub\">{}</text>\n",
        xml_escape(&subtitle)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{pill_stroke}\" stroke-width=\"1\"/>\n"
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
        "  <text x=\"24\" y=\"296\" class=\"meta\">{}</text>\n",
        xml_escape(&footer_left)
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"296\" text-anchor=\"end\" class=\"meta\">{}</text>\n",
        width - 24,
        xml_escape(footer_right)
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
    let ci_low = sanitize_non_negative(res.stats.ci95_low);
    let ci_high = sanitize_non_negative(res.stats.ci95_high);
    let data = SvgChartData {
        repo_name: title.clone(),
        metric: res.metric,
        baseline_value: sanitize_non_negative(res.stats.baseline.median_ms),
        best_value: sanitize_non_negative(res.stats.candidate.median_ms),
        cumulative_gain: sanitize_ratio(res.stats.paired_ratio_median),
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
                "95% CI [{ci_low:.2}x, {ci_high:.2}x] | n={}",
                res.stats.baseline.count
            ),
            value: sanitize_non_negative(res.stats.candidate.median_ms),
            gain: sanitize_ratio(res.stats.paired_ratio_median),
            p_value: Some(sanitize_prob(res.stats.mann_whitney_p)),
        }],
    };
    let rss_note = match (res.peak_rss_a_kb, res.peak_rss_b_kb) {
        (Some(b), Some(a)) if b > 0 => {
            let pct = sanitize_signed(((a as f64 - b as f64) / b as f64) * 100.0);
            format!(
                " | Peak RSS {:.1} -> {:.1} MiB ({:+.1}%)",
                b as f64 / 1024.0,
                a as f64 / 1024.0,
                pct
            )
        }
        _ => String::new(),
    };
    let chrome = BarChartChrome {
        aria_label: title,
        baseline_subtitle: res.cmd_a.clone(),
        footer_left: format!(
            "Verdict: {:?} | n={} pairs | 95% CI [{ci_low:.2}x, {ci_high:.2}x]{rss_note}",
            res.verdict, res.stats.baseline.count
        ),
        footer_right: "generated by oa compare --svg".to_string(),
    };
    render_bar_chart_svg(&data, &chrome, theme)
}

/// Renders a self-contained dark or light SVG bar chart for a multi-candidate `oa compare` matrix.
pub fn render_matrix_svg(res: &CompareMatrixResult, theme: SvgTheme) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        bar_base,
        bar_good,
        bar_neutral,
        bar_regress,
        pill_bg,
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
            if res.metric == MetricTarget::Rss {
                "#58a6ff"
            } else {
                "#3fb950"
            },
            "#8b949e",
            "#f85149",
            "#161b22",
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
            if res.metric == MetricTarget::Rss {
                "#0969da"
            } else {
                "#1a7f37"
            },
            "#57606a",
            "#cf222e",
            "#f6f8fa",
        ),
    };

    let width = 820usize;
    let bar_x = 246usize;
    let bar_max_w = 340.0f64;
    let row_h = 46usize;
    let shown: Vec<_> = res.candidates.iter().take(16).collect();
    let max_val = shown
        .iter()
        .map(|c| sanitize_non_negative(c.summary.median_ms))
        .fold(0.0f64, f64::max);

    let header_h = 74usize;
    let footer_h = 50usize;
    let height = header_h + shown.len().max(1) * row_h + footer_h;

    let metric_label = match res.metric {
        MetricTarget::Wall => "wall latency",
        MetricTarget::Rss => "peak RSS",
        MetricTarget::Pareto => "pareto (wall + RSS)",
    };
    let headline = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("oa compare matrix: {}", truncate_chars(b, 34)))
        .unwrap_or_else(|| format!("oa compare matrix ({metric_label})"));
    let subtitle = format!(
        "Balanced round-robin ({} candidates, n={} rounds) | shorter bar is better",
        res.candidates.len(),
        res.rounds
    );

    let top_gain = shown
        .first()
        .map(|c| sanitize_ratio(c.speedup_vs_baseline))
        .unwrap_or(1.0);
    let top_trend = classify_gain(top_gain);
    let pill_text = if res.all_outputs_identical {
        format!(
            "#1: {top_gain:.2}x {} | SHA-256 {}",
            gain_badge_phrase(top_gain, res.metric),
            truncate_chars(&res.baseline_stdout_sha256, 12)
        )
    } else {
        format!(
            "#1: {top_gain:.2}x {} | stdout differs",
            gain_badge_phrase(top_gain, res.metric)
        )
    };
    let pill_color = if !res.all_outputs_identical || top_trend == GainTrend::Regression {
        bar_regress
    } else if top_trend == GainTrend::Improvement {
        bar_good
    } else {
        bar_neutral
    };
    let pill_stroke = if !res.all_outputs_identical || top_trend == GainTrend::Regression {
        bar_regress
    } else {
        border
    };
    let pill_w = (pill_text.chars().count() * 7 + 24).clamp(190, 340);
    let pill_x = width - 24 - pill_w;

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&headline)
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
        "    .gain {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_good}; }}\n"
    ));
    svg.push_str(&format!(
        "    .neutral {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_neutral}; }}\n"
    ));
    svg.push_str(&format!(
        "    .regress {{ font: 700 13px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_regress}; }}\n"
    ));
    svg.push_str(&format!(
        "    .pill {{ font: 600 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_color}; }}\n"
    ));
    svg.push_str("  </style>\n");

    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>\n",
        width - 2,
        height - 2
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"32\" class=\"title\">{}</text>\n",
        xml_escape(&headline)
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"50\" class=\"sub\">{}</text>\n",
        xml_escape(&subtitle)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{pill_stroke}\" stroke-width=\"1\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">{}</text>\n",
        pill_x + pill_w / 2,
        xml_escape(&pill_text)
    ));
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        header_h - 8,
        width - 24,
        header_h - 8
    ));

    if shown.is_empty() {
        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"sub\">No matrix candidates recorded.</text>\n",
            header_h + 24
        ));
    } else {
        for (idx, c) in shown.iter().enumerate() {
            let y = header_h + idx * row_h;
            let val = sanitize_non_negative(c.summary.median_ms);
            let gain = sanitize_ratio(c.speedup_vs_baseline);
            let fill_w = bar_width(val, max_val, bar_max_w, 8.0);
            let (fill_color, gain_class) = if c.is_baseline {
                (bar_base, "meta")
            } else if c.verdict == BenchVerdict::Slower {
                (bar_regress, "regress")
            } else {
                match classify_gain(gain) {
                    GainTrend::Improvement => (bar_good, "gain"),
                    GainTrend::Neutral => (bar_neutral, "neutral"),
                    GainTrend::Regression => (bar_regress, "regress"),
                }
            };

            let row_label = format!("#{} {}", c.rank, truncate_chars(&c.label, 24));
            let row_sub = if c.is_baseline {
                "baseline".to_string()
            } else {
                let ci_lo = sanitize_non_negative(c.ci95_low);
                let ci_hi = sanitize_non_negative(c.ci95_high);
                let eq = if c.matches_baseline_output {
                    ""
                } else {
                    " | differs"
                };
                format!("95% CI [{ci_lo:.2}x, {ci_hi:.2}x]{eq}")
            };

            svg.push_str(&format!(
                "  <text x=\"24\" y=\"{}\" class=\"label\">{}</text>\n",
                y + 18,
                xml_escape(&row_label)
            ));
            svg.push_str(&format!(
                "  <text x=\"24\" y=\"{}\" class=\"meta\">{}</text>\n",
                y + 33,
                xml_escape(&truncate_chars(&row_sub, 34))
            ));
            svg.push_str(&format!(
                "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
                y + 13,
                bar_max_w as usize
            ));
            svg.push_str(&format!(
                "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{fill_w}\" height=\"14\" rx=\"4\" fill=\"{fill_color}\"/>\n",
                y + 13
            ));

            let val_str = format_metric_value(val, res.metric);
            let gain_str = if c.is_baseline {
                "1.00x".to_string()
            } else {
                format!("{gain:.2}x")
            };
            let p_str = if c.is_baseline {
                "baseline".to_string()
            } else {
                format!("p={:.4}", sanitize_prob(c.mann_whitney_p))
            };

            svg.push_str(&format!(
                "  <text x=\"656\" y=\"{}\" text-anchor=\"end\" class=\"{gain_class}\">{}</text>\n",
                y + 24,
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
    }

    let footer_y = header_h + shown.len().max(1) * row_h + 6;
    let eq_summary = if res.all_outputs_identical {
        "all outputs identical"
    } else {
        "stdout differs"
    };
    let footer_left = format!(
        "Fastest: {} | {eq_summary}",
        truncate_chars(&res.fastest_label, 42)
    );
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
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">generated by oa compare</text>\n",
        width - 24,
        footer_y + 24
    ));
    svg.push_str("</svg>\n");
    svg
}

/// Renders a dark or light SVG chart of commits tested during `oa bisect` (chronological order).
pub fn render_bisect_svg(res: &BisectResult, theme: SvgTheme) -> String {
    let (
        bg,
        border,
        divider,
        text_primary,
        text_secondary,
        text_muted,
        track_bg,
        bar_base,
        bar_good,
        bar_regress,
        pill_bg,
    ) = match theme {
        SvgTheme::Dark => (
            "#0d1117", "#30363d", "#21262d", "#e6edf3", "#8b949e", "#6e7681", "#161b22", "#30363d",
            "#3fb950", "#f85149", "#161b22",
        ),
        SvgTheme::Light => (
            "#ffffff", "#d0d7de", "#eaeef2", "#1f2328", "#57606a", "#6e7781", "#f6f8fa", "#d8dee4",
            "#1a7f37", "#cf222e", "#f6f8fa",
        ),
    };

    let mut ordered_steps = res.steps.clone();
    ordered_steps.sort_by_key(|s| s.commit_index);
    let shown: Vec<_> = ordered_steps.iter().take(16).collect();

    let good_baseline_ms = shown
        .first()
        .map(|s| sanitize_non_negative(s.good_median_ms))
        .unwrap_or(0.0);
    let max_val = shown
        .iter()
        .map(|s| sanitize_non_negative(s.commit_median_ms))
        .fold(good_baseline_ms, f64::max);

    let width = 820usize;
    let bar_x = 246usize;
    let bar_max_w = 340.0f64;
    let row_h = 46usize;
    let header_h = 74usize;
    let footer_h = 50usize;
    let total_rows = 1 + shown.len();
    let height = header_h + total_rows * row_h + footer_h;

    let headline = format!("oa bisect: {}", truncate_chars(&res.bench_cmd, 42));
    let subtitle = format!(
        "{}..{} ({} commit(s), {} tested, threshold >+{:.1}%)",
        truncate_chars(&res.good_ref, 18),
        truncate_chars(&res.bad_ref, 18),
        res.total_commits,
        res.steps.len(),
        sanitize_non_negative(res.threshold_pct)
    );
    let (pill_text, pill_color, pill_stroke) = match &res.culprit {
        Some(c) => (
            format!(
                "Culprit {} ({:+.1}%)",
                truncate_chars(&c.short_sha, 10),
                sanitize_signed(c.wall_delta_pct)
            ),
            bar_regress,
            bar_regress,
        ),
        None => ("No regression reproduced".to_string(), bar_good, border),
    };
    let pill_w = (pill_text.chars().count() * 7 + 24).clamp(180, 320);
    let pill_x = width - 24 - pill_w;

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&headline)
    ));
    svg.push_str("  <style>\n");
    svg.push_str(&format!(
        "    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}\n"
    ));
    svg.push_str(&format!(
        "    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}\n"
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
        "    .good {{ font: 700 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_good}; }}\n"
    ));
    svg.push_str(&format!(
        "    .bad {{ font: 700 12.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {bar_regress}; }}\n"
    ));
    svg.push_str(&format!(
        "    .pill {{ font: 600 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_color}; }}\n"
    ));
    svg.push_str("  </style>\n");

    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>\n",
        width - 2,
        height - 2
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"32\" class=\"title\">{}</text>\n",
        xml_escape(&headline)
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"50\" class=\"sub\">{}</text>\n",
        xml_escape(&subtitle)
    ));
    svg.push_str(&format!(
        "  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{pill_stroke}\" stroke-width=\"1\"/>\n"
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">{}</text>\n",
        pill_x + pill_w / 2,
        xml_escape(&pill_text)
    ));
    svg.push_str(&format!(
        "  <line x1=\"24\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{divider}\" stroke-width=\"1\"/>\n",
        header_h - 8,
        width - 24,
        header_h - 8
    ));

    // Row 0: Good baseline
    let y0 = header_h;
    let base_w = bar_width(good_baseline_ms, max_val, bar_max_w, 8.0);
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"{}\" class=\"label\">Good ({})</text>\n",
        y0 + 18,
        xml_escape(&truncate_chars(&res.good_ref, 22))
    ));
    svg.push_str(&format!(
        "  <text x=\"24\" y=\"{}\" class=\"meta\">{}</text>\n",
        y0 + 33,
        xml_escape(&truncate_chars(&res.good_sha, 12))
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
        y0 + 13,
        bar_max_w as usize
    ));
    svg.push_str(&format!(
        "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{base_w}\" height=\"14\" rx=\"4\" fill=\"{bar_base}\"/>\n",
        y0 + 13
    ));
    svg.push_str(&format!(
        "  <text x=\"656\" y=\"{}\" text-anchor=\"end\" class=\"meta\">0.0%</text>\n",
        y0 + 24
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"val\">{good_baseline_ms:.2} ms</text>\n",
        width - 24,
        y0 + 18
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">baseline</text>\n",
        width - 24,
        y0 + 33
    ));

    let culprit_sha = res.culprit.as_ref().map(|c| c.sha.as_str());
    for (i, s) in shown.iter().enumerate() {
        let y = header_h + (i + 1) * row_h;
        let val = sanitize_non_negative(s.commit_median_ms);
        let delta = sanitize_signed(s.wall_delta_pct);
        let p_val = sanitize_prob(s.mann_whitney_p);
        let fill_w = bar_width(val, max_val, bar_max_w, 8.0);
        let is_culprit = culprit_sha == Some(s.sha.as_str());
        let (fill_color, delta_class) = match s.outcome {
            BisectOutcome::Good => (bar_good, "good"),
            BisectOutcome::Bad => (bar_regress, "bad"),
        };
        let tag = if is_culprit {
            " [CULPRIT]"
        } else if s.outcome == BisectOutcome::Bad {
            " [BAD]"
        } else {
            " [GOOD]"
        };
        let row_label = format!("{}{tag}", truncate_chars(&s.short_sha, 10));
        let row_sub = format!("#{} {}", s.commit_index + 1, truncate_chars(&s.subject, 26));

        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"label\">{}</text>\n",
            y + 18,
            xml_escape(&row_label)
        ));
        svg.push_str(&format!(
            "  <text x=\"24\" y=\"{}\" class=\"meta\">{}</text>\n",
            y + 33,
            xml_escape(&row_sub)
        ));
        svg.push_str(&format!(
            "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{}\" height=\"14\" rx=\"4\" fill=\"{track_bg}\"/>\n",
            y + 13,
            bar_max_w as usize
        ));
        svg.push_str(&format!(
            "  <rect x=\"{bar_x}\" y=\"{}\" width=\"{fill_w}\" height=\"14\" rx=\"4\" fill=\"{fill_color}\"/>\n",
            y + 13
        ));
        svg.push_str(&format!(
            "  <text x=\"656\" y=\"{}\" text-anchor=\"end\" class=\"{delta_class}\">{delta:+.1}%</text>\n",
            y + 24
        ));
        svg.push_str(&format!(
            "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"val\">{val:.2} ms</text>\n",
            width - 24,
            y + 18
        ));
        svg.push_str(&format!(
            "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">p={p_val:.4}</text>\n",
            width - 24,
            y + 33
        ));
    }

    let footer_y = header_h + total_rows * row_h + 6;
    let footer_left = format!(
        "n={} interleaved runs | alpha={:.3} | SHA-256 {}",
        res.runs,
        sanitize_prob(res.alpha),
        truncate_chars(&res.good_stdout_sha256, 12)
    );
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
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"meta\">generated by oa bisect</text>\n",
        width - 24,
        footer_y + 24
    ));
    svg.push_str("</svg>\n");
    svg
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
        .map(|r| sanitize_signed(r.delta).abs())
        .fold(0.0f64, f64::max)
        .max(0.01);
    let unit_esc = xml_escape(unit);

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
        "  <text x=\"{}\" y=\"76\" text-anchor=\"end\" class=\"meta\">saved (-{unit_esc})</text>\n",
        zero_x - 8
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"76\" class=\"meta\">added (+{unit_esc})</text>\n",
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
            let delta = sanitize_signed(r.delta);
            let before = sanitize_non_negative(r.before);
            let after = sanitize_non_negative(r.after);
            let w = ((delta.abs() / max_abs) * half_w)
                .round()
                .clamp(4.0, half_w) as usize;
            let (bx, fill) = if delta <= 0.0 {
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
                "  <text x=\"{}\" y=\"{text_y}\" text-anchor=\"end\" style=\"font: 700 11.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {fill};\">{delta:+.1} {unit_esc}</text>\n",
                width - 24
            ));
            svg.push_str(&format!(
                "  <text x=\"24\" y=\"{}\" class=\"meta\">{before:.1} -> {after:.1} {unit_esc}</text>\n",
                y + 33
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
    let before_live = sanitize_non_negative(hd.before_peak_live_kb);
    let after_live = sanitize_non_negative(hd.after_peak_live_kb);
    let live_pct = sanitize_signed(hd.peak_live_delta_pct);
    let before_churn = sanitize_non_negative(hd.before_total_alloc_kb);
    let after_churn = sanitize_non_negative(hd.after_total_alloc_kb);
    let churn_pct = sanitize_signed(hd.total_alloc_delta_pct);
    let ratio = sanitize_ratio(res.stats.paired_ratio_median);

    let title = res
        .bench_cmd
        .as_deref()
        .map(|b| format!("Heap diff: {}", truncate_chars(b, 42)))
        .unwrap_or_else(|| "Peak-Live Heap Diff (--heap-track)".to_string());
    let subtitle = format!(
        "Peak live: {before_live:.1} -> {after_live:.1} KiB ({live_pct:+.1}%) | Total churn: {before_churn:.1} -> {after_churn:.1} KiB ({churn_pct:+.1}%)"
    );
    let pill = format!("{live_pct:+.1}% peak live | {churn_pct:+.1}% churn");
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
        "Wall {ratio:.2}x | SHA-256 {}",
        res.stdout_sha256_a.chars().take(12).collect::<String>()
    );
    render_diverging_diff_svg(
        &title,
        &subtitle,
        &pill,
        live_pct <= 0.0,
        "KiB",
        &rows,
        &footer_left,
        "generated by oa compare --heap-track --diff-svg",
        theme,
    )
}

/// Renders a dark or light diverging horizontal bar chart of CPU hotspot self-time deltas (`oa profile --diff-from ... --svg`).
pub fn render_profile_diff_svg(diff: &ProfileDiff, title: &str, theme: SvgTheme) -> String {
    let before_ms = sanitize_non_negative(diff.before_wall_ms);
    let after_ms = sanitize_non_negative(diff.after_wall_ms);
    let wall_pct = sanitize_signed(diff.wall_delta_pct);

    let subtitle = format!(
        "Wall: {before_ms:.2} ms -> {after_ms:.2} ms ({wall_pct:+.1}%){}",
        diff.new_top_hotspot
            .as_deref()
            .map(|h| format!(" | Top now: {h}"))
            .unwrap_or_default()
    );
    let pill = format!("{wall_pct:+.1}% wall time");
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
        wall_pct <= 0.0,
        "ms",
        &rows,
        "Green = CPU self-time removed | Red = CPU self-time added",
        "generated by oa profile --diff-from --svg",
        theme,
    )
}

/// Renders a dark or light diverging horizontal bar chart of percentage-point hotspot shifts (`oa profile-diff`).
pub fn render_profile_hotspot_diff_svg(rep: &ProfileDiffReport, theme: SvgTheme) -> String {
    let mode = if rep.inclusive { "inclusive" } else { "self" };
    let title = format!("oa profile-diff ({mode} share delta)");
    let subtitle = format!(
        "{} -> {} | {} regressed, {} improved, {} added, {} removed",
        rep.base_label,
        rep.cand_label,
        rep.regressed_count,
        rep.improved_count,
        rep.added_count,
        rep.removed_count
    );
    let pill = if rep.regressed_count == 0 && rep.added_count == 0 {
        format!("{} improved", rep.improved_count + rep.removed_count)
    } else {
        format!(
            "{} regressed / {} improved",
            rep.regressed_count + rep.added_count,
            rep.improved_count + rep.removed_count
        )
    };
    let rows: Vec<DivergingRow> = rep
        .entries
        .iter()
        .take(12)
        .map(|e| DivergingRow {
            label: e.function.clone(),
            before: sanitize_non_negative(e.base_pct),
            after: sanitize_non_negative(e.cand_pct),
            delta: sanitize_signed(e.delta_pp),
        })
        .collect();
    render_diverging_diff_svg(
        &title,
        &subtitle,
        &pill,
        rep.regressed_count == 0 && rep.added_count == 0,
        "pp",
        &rows,
        "Green = hotspot share reduced (pp) | Red = hotspot share increased (pp)",
        "generated by oa profile-diff",
        theme,
    )
}

/// Renders a dark or light diverging horizontal bar chart of wall-time percentage shifts across `oa suite` benchmarks.
pub fn render_suite_svg(rep: &SuiteReport, theme: SvgTheme) -> String {
    let title = format!("oa suite ({})", rep.config_path);
    let subtitle = format!(
        "{}/{} benchmarks | {} improved, {} passed, {} regressed, {} budget, {} mismatch",
        rep.selected_benches,
        rep.total_benches,
        rep.improved_count,
        rep.passed_count,
        rep.regressed_count,
        rep.budget_exceeded_count,
        rep.output_mismatch_count
    );
    let pill = if rep.dry_run {
        "DRY RUN".to_string()
    } else if rep.passed {
        format!("PASS ({}/{})", rep.executed_benches, rep.selected_benches)
    } else {
        let fails = rep.regressed_count
            + rep.budget_exceeded_count
            + rep.output_mismatch_count
            + rep.error_count;
        format!("FAIL ({fails} gated)")
    };
    let rows: Vec<DivergingRow> = rep
        .results
        .iter()
        .filter(|r| r.wall_delta_pct.is_some())
        .take(16)
        .map(|r| DivergingRow {
            label: r.name.clone(),
            before: sanitize_non_negative(r.baseline_median_ms.unwrap_or(0.0)),
            after: sanitize_non_negative(r.candidate_median_ms.unwrap_or(0.0)),
            delta: sanitize_signed(r.wall_delta_pct.unwrap_or(0.0)),
        })
        .collect();
    render_diverging_diff_svg(
        &title,
        &subtitle,
        &pill,
        rep.passed,
        "%",
        &rows,
        "Green = faster wall latency (%) | Red = slower wall latency (%)",
        "generated by oa suite",
        theme,
    )
}

/// Renders a self-contained dark or light SVG trend sparkline for `oa trend` reports.
pub fn render_trend_sparkline_svg(rep: &TrendReport, theme: SvgTheme) -> String {
    let (
        bg,
        border,
        grid,
        text_primary,
        text_secondary,
        text_muted,
        line_accent,
        area_fill,
        good,
        bad,
        pill_bg,
    ) = match theme {
        SvgTheme::Dark => (
            "#0d1117",
            "#30363d",
            "#21262d",
            "#e6edf3",
            "#8b949e",
            "#6e7681",
            "#58a6ff",
            "rgba(88, 166, 255, 0.14)",
            "#3fb950",
            "#f85149",
            "#161b22",
        ),
        SvgTheme::Light => (
            "#ffffff",
            "#d0d7de",
            "#eaeef2",
            "#1f2328",
            "#57606a",
            "#6e7781",
            "#0969da",
            "rgba(9, 105, 218, 0.10)",
            "#1a7f37",
            "#cf222e",
            "#f6f8fa",
        ),
    };

    let width = 820usize;
    let height = 270usize;
    let pad_l = 74.0f64;
    let pad_r = 28.0f64;
    let pad_t = 76.0f64;
    let pad_b = 58.0f64;
    let plot_w = (width as f64) - pad_l - pad_r;
    let plot_h = (height as f64) - pad_t - pad_b;

    let vals: Vec<f64> = rep
        .points
        .iter()
        .map(|p| sanitize_non_negative(p.wall_median_ms))
        .collect();
    let min_v = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = vals.iter().copied().fold(0.0f64, f64::max);
    let (y_min, y_max) = if !min_v.is_finite() || max_v <= 0.0 {
        (0.0, 1.0)
    } else if (max_v - min_v).abs() <= 1e-9 {
        let lo = (min_v * 0.85).max(0.0);
        let hi = (max_v * 1.15).max(lo + 1.0);
        (lo, hi)
    } else {
        let pad = (max_v - min_v) * 0.14;
        ((min_v - pad).max(0.0), max_v + pad)
    };
    let y_span = (y_max - y_min).max(1e-9);

    let map_x = |i: usize, n: usize| -> f64 {
        if n <= 1 {
            pad_l + plot_w * 0.5
        } else {
            pad_l + (i as f64 / (n - 1) as f64) * plot_w
        }
    };
    let map_y = |v: f64| -> f64 { pad_t + plot_h - ((v - y_min) / y_span) * plot_h };

    let latest_delta = sanitize_signed(rep.latest_vs_baseline_wall_pct);
    let pill_text = if rep.regressed {
        format!(
            "{} regression(s) | {latest_delta:+.1}%",
            rep.regression_count
        )
    } else {
        format!("0 regressions | {latest_delta:+.1}%")
    };
    let pill_color = if rep.regressed {
        bad
    } else if latest_delta < -0.5 {
        good
    } else {
        text_secondary
    };
    let pill_stroke = if rep.regressed { bad } else { border };
    let pill_w = (pill_text.chars().count() * 7 + 26).clamp(180, 320);
    let pill_x = width - 24 - pill_w;

    let mut svg = String::with_capacity(4096 + rep.points.len() * 180);
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"oa performance trend sparkline\">"
    );
    let _ = write!(
        svg,
        "  <style>
    .title {{ font: 600 15px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_primary}; }}
    .sub {{ font: 400 11.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; fill: {text_secondary}; }}
    .axis {{ font: 400 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {text_muted}; }}
    .pill {{ font: 700 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {pill_color}; }}
  </style>
  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{bg}\" stroke=\"{border}\" stroke-width=\"1.2\"/>
  <text x=\"24\" y=\"32\" class=\"title\">Wall-Time Longitudinal Trend (median ms, lower is better)</text>
  <text x=\"24\" y=\"50\" class=\"sub\">{} snapshot(s) | gate &gt;+{:.1}% (alpha={:.3})</text>
  <rect x=\"{pill_x}\" y=\"18\" width=\"{pill_w}\" height=\"26\" rx=\"13\" fill=\"{pill_bg}\" stroke=\"{pill_stroke}\" stroke-width=\"1\"/>
  <text x=\"{}\" y=\"35\" text-anchor=\"middle\" class=\"pill\">",
        width - 2,
        height - 2,
        rep.snapshot_count,
        sanitize_non_negative(rep.threshold_pct),
        sanitize_prob(rep.alpha),
        pill_x + pill_w / 2
    );
    write_xml_escaped(&mut svg, &pill_text);
    svg.push_str("</text>\n");

    // Horizontal grid lines (top, middle, bottom)
    for step in 0..=2 {
        let frac = step as f64 / 2.0;
        let y = pad_t + plot_h * frac;
        let val = y_max - y_span * frac;
        let _ = writeln!(
            svg,
            "  <line x1=\"{pad_l:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{grid}\" stroke-width=\"1\"/>",
            pad_l + plot_w
        );
        let _ = writeln!(
            svg,
            "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" class=\"axis\">{val:.1} ms</text>",
            pad_l - 8.0,
            y + 3.5
        );
    }

    // Dashed baseline reference line
    if let Some(&base_val) = vals.first() {
        let base_y = map_y(base_val);
        let _ = writeln!(
            svg,
            "  <line x1=\"{pad_l:.1}\" y1=\"{base_y:.1}\" x2=\"{:.1}\" y2=\"{base_y:.1}\" stroke=\"{text_muted}\" stroke-width=\"1\" stroke-dasharray=\"4 4\"/>",
            pad_l + plot_w
        );
    }

    // Area polygon + polyline sparkline
    if !vals.is_empty() {
        let n = vals.len();
        let bottom_y = pad_t + plot_h;
        let mut poly_pts = String::with_capacity(n * 18);
        let mut area_pts = String::with_capacity(n * 18 + 40);
        let first_x = map_x(0, n);
        let last_x = map_x(n - 1, n);
        let _ = write!(area_pts, "{first_x:.1},{bottom_y:.1}");
        for (i, &v) in vals.iter().enumerate() {
            let x = map_x(i, n);
            let y = map_y(v);
            if i > 0 {
                poly_pts.push(' ');
            }
            let _ = write!(poly_pts, "{x:.1},{y:.1}");
            let _ = write!(area_pts, " {x:.1},{y:.1}");
        }
        let _ = write!(area_pts, " {last_x:.1},{bottom_y:.1}");

        let _ = writeln!(
            svg,
            "  <polygon points=\"{area_pts}\" fill=\"{area_fill}\"/>"
        );
        let _ = writeln!(
            svg,
            "  <polyline fill=\"none\" stroke=\"{line_accent}\" stroke-width=\"2.2\" stroke-linejoin=\"round\" stroke-linecap=\"round\" points=\"{poly_pts}\"/>"
        );

        let label_stride = (n / 6).max(1);
        for (i, p) in rep.points.iter().enumerate() {
            let x = map_x(i, n);
            let y = map_y(vals[i]);
            let dot_fill = if p.index == 1 {
                text_secondary
            } else if p.regressed {
                bad
            } else if p.verdict_vs_base == BenchVerdict::Faster {
                good
            } else {
                line_accent
            };
            let _ = write!(
                svg,
                "  <circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"4.5\" fill=\"{dot_fill}\" stroke=\"{bg}\" stroke-width=\"1.5\"><title>#{} ",
                p.index
            );
            write_xml_escaped(&mut svg, &p.label);
            let _ = writeln!(
                svg,
                ": {:.2} ms ({:+.1}% vs base)</title></circle>",
                vals[i],
                sanitize_signed(p.wall_delta_vs_base_pct)
            );

            if i == 0 || i == n - 1 || i % label_stride == 0 {
                let anchor = if i == 0 {
                    "start"
                } else if i == n - 1 {
                    "end"
                } else {
                    "middle"
                };
                let short = truncate_chars(&p.label, 14);
                let _ = write!(
                    svg,
                    "  <text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"{anchor}\" class=\"axis\">",
                    bottom_y + 18.0
                );
                write_xml_escaped(&mut svg, &short);
                svg.push_str("</text>\n");
            }
        }
    }

    let _ = writeln!(
        svg,
        "  <text x=\"24\" y=\"{}\" class=\"axis\">Dashed = baseline | Green = faster | Red = regression</text>",
        height - 14
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"axis\">generated by oa trend</text>",
        width - 24,
        height - 14
    );
    svg.push_str("</svg>\n");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heaptrack::HeapSiteDelta;
    use crate::profiler::HotspotDelta;
    use crate::runner::HostInfo;
    use crate::session::MatrixCandidateResult;
    use crate::stats::{ComparisonStats, SampleSummary};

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
            env_warnings: vec![],
        };
        let svg = render_heap_diff_svg(&res, &hd, SvgTheme::Light);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("-14891.3 KiB"));
        assert!(svg.contains("#1a7f37"));
    }

    fn make_summary(median_ms: f64) -> SampleSummary {
        SampleSummary {
            count: 10,
            median_ms,
            mean_ms: median_ms,
            min_ms: median_ms,
            max_ms: median_ms,
            p95_ms: median_ms,
            iqr_ms: 0.0,
            mad_ms: 0.0,
            cv_pct: 0.0,
        }
    }

    fn make_compare(
        metric: MetricTarget,
        verdict: BenchVerdict,
        base_ms: f64,
        cand_ms: f64,
        ratio: f64,
        rss_a: Option<u64>,
        rss_b: Option<u64>,
    ) -> CompareResult {
        CompareResult {
            cmd_a: "baseline_cmd".to_string(),
            cmd_b: "candidate_cmd".to_string(),
            bench_cmd: Some("bench_app".to_string()),
            metric,
            verdict,
            reason: None,
            stats: ComparisonStats {
                baseline: make_summary(base_ms),
                candidate: make_summary(cand_ms),
                speedup_median: ratio,
                paired_ratio_median: ratio,
                ci95_low: ratio * 0.95,
                ci95_high: ratio * 1.05,
                mann_whitney_p: 0.001,
                verdict,
                reason: "ok".to_string(),
            },
            secondary_stats: None,
            peak_rss_a_kb: rss_a,
            peak_rss_b_kb: rss_b,
            heap_diff: None,
            stdout_sha256_a: "0123456789abcdef0123456789abcdef".to_string(),
            stdout_sha256_b: "0123456789abcdef0123456789abcdef".to_string(),
            outputs_identical: true,
            pair_samples: vec![],
            warnings: vec![],
            env_warnings: vec![],
        }
    }

    #[test]
    fn compare_svg_renders_clean_footer_immune_to_substring_collisions() {
        let mut res = make_compare(
            MetricTarget::Wall,
            BenchVerdict::Faster,
            100.0,
            50.0,
            2.0,
            None,
            None,
        );
        res.cmd_a = "cmd_a <refs/oa/baseline>".to_string();
        res.cmd_b = "generated by oa report --format svg".to_string();
        res.bench_cmd = Some("refs/oa/baseline & generated by oa report --format svg".to_string());

        let svg = render_compare_svg(&res, SvgTheme::Dark);
        assert!(svg.contains("generated by oa compare --svg"));
        assert!(svg.contains("Verdict: Faster | n=10 pairs"));
        assert!(!svg.contains("locked files"));
        assert!(!svg.contains("reverted"));
        // Dynamic command text containing the old sentinel strings must remain intact and escaped.
        assert!(svg.contains("cmd_a &lt;refs/oa/baseline&gt;"));
        assert!(svg.contains("generated by oa report --..."));
        assert!(svg.contains("refs/oa/baseline &amp;"));
    }

    #[test]
    fn styles_speedup_neutral_and_regression_distinctly_across_themes() {
        // 1. Speedup (> 1.0) in dark & light themes.
        let fast = make_compare(
            MetricTarget::Wall,
            BenchVerdict::Faster,
            100.0,
            50.0,
            2.0,
            None,
            None,
        );
        let fast_dark = render_compare_svg(&fast, SvgTheme::Dark);
        let fast_light = render_compare_svg(&fast, SvgTheme::Light);
        assert!(fast_dark.contains("2.00x faster"));
        assert!(fast_dark.contains("fill=\"#3fb950\""));
        assert!(!fast_dark.contains("fill=\"#f85149\""));
        assert!(fast_light.contains("2.00x faster"));
        assert!(fast_light.contains("fill=\"#1a7f37\""));
        assert!(!fast_light.contains("fill=\"#cf222e\""));

        // 2. Wall regression (< 1.0) uses red regression badge and bar, never "faster".
        let slow = make_compare(
            MetricTarget::Wall,
            BenchVerdict::Slower,
            100.0,
            150.0,
            0.67,
            None,
            None,
        );
        let slow_dark = render_compare_svg(&slow, SvgTheme::Dark);
        let slow_light = render_compare_svg(&slow, SvgTheme::Light);
        assert!(slow_dark.contains("0.67x slower"));
        assert!(!slow_dark.contains("faster"));
        assert!(slow_dark.contains("fill=\"#f85149\""));
        assert!(slow_dark.contains("class=\"regress\""));
        assert!(slow_light.contains("0.67x slower"));
        assert!(slow_light.contains("fill=\"#cf222e\""));
        assert!(slow_light.contains("class=\"regress\""));

        // 3. RSS regression (< 1.0) says "more RAM" with red regression color.
        let rss_slow = make_compare(
            MetricTarget::Rss,
            BenchVerdict::Slower,
            1024.0,
            2048.0,
            0.50,
            Some(1024),
            Some(2048),
        );
        let rss_svg = render_compare_svg(&rss_slow, SvgTheme::Dark);
        assert!(rss_svg.contains("0.50x more RAM"));
        assert!(!rss_svg.contains("less RAM"));
        assert!(rss_svg.contains("fill=\"#f85149\""));

        // 4. Neutral (1.00x) says "no change" with neutral color.
        let neutral = make_compare(
            MetricTarget::Wall,
            BenchVerdict::Noise,
            100.0,
            100.0,
            1.0,
            None,
            None,
        );
        let neutral_svg = render_compare_svg(&neutral, SvgTheme::Dark);
        assert!(neutral_svg.contains("1.00x no change"));
        assert!(neutral_svg.contains("class=\"neutral\""));
        assert!(neutral_svg.contains("fill=\"#8b949e\""));

        // 5. Dual-axis Pareto compare regression highlights red and marks slower.
        let pareto_slow = make_compare(
            MetricTarget::Pareto,
            BenchVerdict::Slower,
            100.0,
            140.0,
            0.71,
            Some(10240),
            Some(14336),
        );
        let pareto_svg = render_compare_svg(&pareto_slow, SvgTheme::Dark);
        assert!(pareto_svg.contains("0.71x slower"));
        assert!(pareto_svg.contains("fill=\"#f85149\""));
        assert!(pareto_svg.contains("stroke=\"#f85149\""));
    }

    #[test]
    fn guards_against_nan_inf_zero_and_negative_floats_across_all_svg_renderers() {
        let assert_clean_svg = |name: &str, svg: &str| {
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>\n"),
                "{name}: invalid svg envelope"
            );
            assert!(
                !svg.contains("NaN") && !svg.contains("nan"),
                "{name}: found NaN in SVG:\n{svg}"
            );
            assert!(
                !svg.contains("inf") && !svg.contains("Inf"),
                "{name}: found inf in SVG:\n{svg}"
            );
        };

        let session_data = SvgChartData {
            repo_name: "demo".to_string(),
            metric: MetricTarget::Wall,
            baseline_value: f64::NAN,
            best_value: f64::INFINITY,
            cumulative_gain: f64::NEG_INFINITY,
            rss_before_kb: Some(0),
            rss_after_kb: Some(512),
            sha256_prefix: "abcdef".to_string(),
            locked_files: 1,
            kept_count: 1,
            reverted_count: 0,
            steps: vec![
                SvgStep {
                    label: "neg".to_string(),
                    subtitle: "s1".to_string(),
                    value: -10.0,
                    gain: -2.0,
                    p_value: Some(f64::NAN),
                },
                SvgStep {
                    label: "zero".to_string(),
                    subtitle: "s2".to_string(),
                    value: 0.0,
                    gain: 0.0,
                    p_value: Some(f64::INFINITY),
                },
            ],
        };
        assert_clean_svg(
            "session_svg",
            &render_session_svg(&session_data, SvgTheme::Dark),
        );

        let mut cmp_single = make_compare(
            MetricTarget::Wall,
            BenchVerdict::Noise,
            f64::NAN,
            -5.0,
            f64::INFINITY,
            None,
            None,
        );
        cmp_single.stats.ci95_low = f64::NEG_INFINITY;
        cmp_single.stats.ci95_high = f64::NAN;
        cmp_single.stats.mann_whitney_p = f64::NAN;
        assert_clean_svg(
            "compare_single",
            &render_compare_svg(&cmp_single, SvgTheme::Light),
        );

        let mut cmp_pareto = cmp_single.clone();
        cmp_pareto.peak_rss_a_kb = Some(2048);
        cmp_pareto.peak_rss_b_kb = Some(4096);
        assert_clean_svg(
            "compare_pareto",
            &render_compare_svg(&cmp_pareto, SvgTheme::Dark),
        );

        let hd = HeapDiff {
            before_peak_live_kb: f64::NAN,
            after_peak_live_kb: f64::INFINITY,
            peak_live_delta_pct: f64::NEG_INFINITY,
            before_total_alloc_kb: -1.0,
            after_total_alloc_kb: 0.0,
            total_alloc_delta_pct: f64::NAN,
            sites: vec![HeapSiteDelta {
                site: "alloc_fn".to_string(),
                before_kb: f64::NAN,
                after_kb: -4.0,
                delta_kb: f64::INFINITY,
                delta_pct: f64::NAN,
            }],
        };
        assert_clean_svg(
            "heap_diff",
            &render_heap_diff_svg(&cmp_single, &hd, SvgTheme::Dark),
        );

        let pd = ProfileDiff {
            before_wall_ms: f64::NAN,
            after_wall_ms: -2.0,
            wall_delta_pct: f64::INFINITY,
            new_top_hotspot: Some("hot".to_string()),
            changes: vec![HotspotDelta {
                function: "work".to_string(),
                file: "src/lib.rs".to_string(),
                before_self_ms: f64::INFINITY,
                after_self_ms: f64::NAN,
                delta_ms: f64::NEG_INFINITY,
                delta_pct: f64::NAN,
            }],
        };
        assert_clean_svg(
            "profile_diff",
            &render_profile_diff_svg(&pd, "CPU Diff", SvgTheme::Light),
        );
    }

    #[test]
    fn xml_escapes_all_special_chars_in_dark_and_light_themes() {
        let xss = "<script>&\"'tag'</script>";
        let data = SvgChartData {
            repo_name: format!("repo {xss}"),
            metric: MetricTarget::Wall,
            baseline_value: 80.0,
            best_value: 40.0,
            cumulative_gain: 2.0,
            rss_before_kb: None,
            rss_after_kb: None,
            sha256_prefix: "a<b&c\"d'e>f".to_string(),
            locked_files: 2,
            kept_count: 1,
            reverted_count: 0,
            steps: vec![SvgStep {
                label: format!("opt {xss}"),
                subtitle: format!("sub {xss}"),
                value: 40.0,
                gain: 2.0,
                p_value: Some(0.001),
            }],
        };

        for (theme, expected_bg) in [(SvgTheme::Dark, "#0d1117"), (SvgTheme::Light, "#ffffff")] {
            let svg = render_session_svg(&data, theme);
            assert!(svg.contains(expected_bg));
            assert!(!svg.contains("<script>"));
            assert!(svg.contains("&lt;script&gt;&amp;&quot;&apos;"));
            assert!(svg.contains("a&lt;b&amp;c&quot;d&apos;e&gt;f"));
        }

        let mut cmp = make_compare(
            MetricTarget::Pareto,
            BenchVerdict::Faster,
            100.0,
            60.0,
            1.67,
            Some(8192),
            Some(4096),
        );
        cmp.cmd_a = format!("a {xss}");
        cmp.cmd_b = format!("b {xss}");
        cmp.bench_cmd = Some(format!("run {xss}"));
        let cmp_svg = render_compare_svg(&cmp, SvgTheme::Light);
        assert!(cmp_svg.contains("#ffffff"));
        assert!(!cmp_svg.contains("<script>"));
        assert!(cmp_svg.contains("&lt;script&gt;&amp;&quot;&apos;"));
    }

    #[test]
    fn matrix_svg_escapes_xml_guards_nonfinite_and_styles_ranks() {
        let xss = "<tag>&\"'";
        let mat = CompareMatrixResult {
            bench_cmd: Some(format!("bench {xss}")),
            metric: MetricTarget::Wall,
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: "CPU".to_string(),
                logical_cpus: 4,
            },
            baseline_label: format!("base {xss}"),
            baseline_stdout_sha256: "0123456789abcdef".to_string(),
            rounds: 6,
            warmup: 1,
            all_outputs_identical: true,
            fastest_label: format!("fast {xss}"),
            candidates: vec![
                MatrixCandidateResult {
                    index: 1,
                    rank: 1,
                    label: format!("fast {xss}"),
                    is_baseline: false,
                    verdict: BenchVerdict::Faster,
                    reason: None,
                    summary: make_summary(40.0),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 2.5,
                    ci95_low: 2.3,
                    ci95_high: 2.7,
                    mann_whitney_p: 0.001,
                    median_wall_ms: 40.0,
                    peak_rss_kb: None,
                    rss_delta_pct: None,
                    stdout_sha256: "0123456789abcdef".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 0,
                    rank: 2,
                    label: format!("base {xss}"),
                    is_baseline: true,
                    verdict: BenchVerdict::Noise,
                    reason: None,
                    summary: make_summary(100.0),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: 1.0,
                    ci95_low: 1.0,
                    ci95_high: 1.0,
                    mann_whitney_p: 1.0,
                    median_wall_ms: 100.0,
                    peak_rss_kb: None,
                    rss_delta_pct: None,
                    stdout_sha256: "0123456789abcdef".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 2,
                    rank: 3,
                    label: "slow_nan".to_string(),
                    is_baseline: false,
                    verdict: BenchVerdict::Slower,
                    reason: None,
                    summary: make_summary(f64::NAN),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: f64::INFINITY,
                    ci95_low: f64::NEG_INFINITY,
                    ci95_high: f64::NAN,
                    mann_whitney_p: f64::NAN,
                    median_wall_ms: 150.0,
                    peak_rss_kb: None,
                    rss_delta_pct: None,
                    stdout_sha256: "0123456789abcdef".to_string(),
                    matches_baseline_output: true,
                },
            ],
            round_samples: Vec::new(),
            warnings: Vec::new(),
            env_warnings: Vec::new(),
        };

        let dark = render_matrix_svg(&mat, SvgTheme::Dark);
        assert!(dark.starts_with("<svg ") && dark.ends_with("</svg>\n"));
        assert!(dark.contains("#0d1117"));
        assert!(dark.contains("#3fb950"));
        assert!(dark.contains("#f85149"));
        assert!(dark.contains("&lt;tag&gt;&amp;&quot;&apos;"));
        assert!(!dark.contains("<tag>"));
        assert!(!dark.contains("NaN") && !dark.contains("inf"));

        let light = render_matrix_svg(&mat, SvgTheme::Light);
        assert!(light.contains("#ffffff"));
        assert!(light.contains("#1a7f37"));
        assert!(light.contains("#cf222e"));
    }
}
