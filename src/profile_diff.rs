use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::profiler::ProfileReport;
use crate::session::{escape_md_table_cell, format_md_code_span, ProfileResponse};

/// Maximum folded-stack lines accepted to bound memory on adversarial inputs.
const MAX_FOLDED_LINES: usize = 2_000_000;

/// Detected input artifact format for `oa profile-diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSourceFormat {
    OaProfileJson,
    FoldedStacks,
}

impl ProfileSourceFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OaProfileJson => "oa_profile_json",
            Self::FoldedStacks => "folded_stacks",
        }
    }
}

/// Output format for `oa profile-diff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProfileDiffFormat {
    #[default]
    Text,
    Json,
    Markdown,
    Html,
}

impl ProfileDiffFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "html" => Ok(Self::Html),
            other => Err(format!(
                "invalid --format '{other}' for profile-diff: expected text, json, md, markdown, or html"
            )),
        }
    }
}

/// Classification of a hotspot's share change between baseline and candidate profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotspotStatus {
    Regressed,
    Improved,
    Added,
    Removed,
    Unchanged,
}

impl HotspotStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Regressed => "REGRESSED",
            Self::Improved => "IMPROVED",
            Self::Added => "ADDED",
            Self::Removed => "REMOVED",
            Self::Unchanged => "UNCHANGED",
        }
    }
}

/// Aggregated per-function timing or sample counts from a single profile artifact.
#[derive(Debug, Clone)]
pub struct ParsedFunctionMetric {
    pub function: String,
    pub file: Option<String>,
    pub self_samples: f64,
    pub inclusive_samples: f64,
    pub self_pct: Option<f64>,
    pub inclusive_pct: Option<f64>,
}

/// Normalized profile artifact parsed from either `oa profile` JSON or folded stacks.
#[derive(Debug, Clone)]
pub struct ParsedProfile {
    pub label: String,
    pub format: ProfileSourceFormat,
    pub profiler: Option<String>,
    pub unit: String,
    pub total_samples: f64,
    pub functions: BTreeMap<String, ParsedFunctionMetric>,
}

/// Side-by-side comparison entry for a single hotspot function.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDiffEntry {
    pub function: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub status: HotspotStatus,
    pub base_samples: f64,
    pub cand_samples: f64,
    pub delta_samples: f64,
    pub base_pct: f64,
    pub cand_pct: f64,
    pub delta_pp: f64,
    pub base_self_samples: f64,
    pub cand_self_samples: f64,
    pub base_self_pct: f64,
    pub cand_self_pct: f64,
    pub self_delta_pp: f64,
    pub base_inclusive_samples: f64,
    pub cand_inclusive_samples: f64,
    pub base_inclusive_pct: f64,
    pub cand_inclusive_pct: f64,
    pub inclusive_delta_pp: f64,
}

/// Complete side-by-side profile hotspot comparison report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDiffReport {
    pub base_label: String,
    pub cand_label: String,
    pub base_format: ProfileSourceFormat,
    pub cand_format: ProfileSourceFormat,
    pub unit: String,
    pub inclusive: bool,
    pub top: usize,
    pub min_delta_pp: f64,
    pub base_total_samples: f64,
    pub cand_total_samples: f64,
    pub total_functions: usize,
    pub displayed_functions: usize,
    pub regressed_count: usize,
    pub improved_count: usize,
    pub added_count: usize,
    pub removed_count: usize,
    pub unchanged_count: usize,
    pub entries: Vec<ProfileDiffEntry>,
}

/// Parameters controlling `oa profile-diff`.
#[derive(Debug, Clone)]
pub struct ProfileDiffParams {
    pub base_path: String,
    pub cand_path: String,
    pub top: usize,
    pub min_delta_pp: f64,
    pub inclusive: bool,
}

impl Default for ProfileDiffParams {
    fn default() -> Self {
        Self {
            base_path: String::new(),
            cand_path: String::new(),
            top: 20,
            min_delta_pp: 0.5,
            inclusive: false,
        }
    }
}

fn sanitize_non_neg(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        0.0
    }
}

fn sanitize_pct(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn from_oa_profile_report(report: &ProfileReport, label: &str) -> ParsedProfile {
    let mut sum_self = 0.0_f64;
    let mut functions: BTreeMap<String, ParsedFunctionMetric> = BTreeMap::new();

    for h in &report.hotspots {
        let name = h.function.trim();
        if name.is_empty() {
            continue;
        }
        let self_ms = sanitize_non_neg(h.self_ms);
        let cum_ms = sanitize_non_neg(h.cum_ms).max(self_ms);
        let self_pct = if h.self_pct.is_finite() && h.self_pct >= 0.0 {
            Some(sanitize_pct(h.self_pct))
        } else {
            None
        };
        let cum_pct = if h.cum_pct.is_finite() && h.cum_pct >= 0.0 {
            Some(sanitize_pct(h.cum_pct))
        } else {
            None
        };
        let file = (!h.file.trim().is_empty()).then(|| h.file.trim().to_string());
        sum_self += self_ms;

        if let Some(existing) = functions.get_mut(name) {
            existing.self_samples += self_ms;
            existing.inclusive_samples = existing.inclusive_samples.max(cum_ms);
            if let Some(p) = self_pct {
                existing.self_pct = Some(sanitize_pct(existing.self_pct.unwrap_or(0.0) + p));
            }
            if let Some(p) = cum_pct {
                existing.inclusive_pct =
                    Some(sanitize_pct(existing.inclusive_pct.unwrap_or(0.0).max(p)));
            }
            if existing.file.is_none() {
                existing.file = file;
            }
        } else {
            functions.insert(
                name.to_string(),
                ParsedFunctionMetric {
                    function: name.to_string(),
                    file,
                    self_samples: self_ms,
                    inclusive_samples: cum_ms,
                    self_pct,
                    inclusive_pct: cum_pct,
                },
            );
        }
    }

    let wall_ms = sanitize_non_neg(report.wall_ms);
    let total_samples = if wall_ms > 0.0 { wall_ms } else { sum_self };

    ParsedProfile {
        label: label.to_string(),
        format: ProfileSourceFormat::OaProfileJson,
        profiler: (!report.profiler.trim().is_empty()).then(|| report.profiler.clone()),
        unit: "ms".to_string(),
        total_samples,
        functions,
    }
}

fn parse_folded_stacks(raw: &str, label: &str) -> Result<ParsedProfile, String> {
    let mut functions: BTreeMap<String, ParsedFunctionMetric> = BTreeMap::new();
    let mut total_samples = 0.0_f64;
    let mut parsed_lines = 0usize;

    for (idx, raw_line) in raw.lines().enumerate() {
        if idx >= MAX_FOLDED_LINES {
            return Err(format!(
                "folded stack input '{label}' exceeds maximum line limit ({MAX_FOLDED_LINES})"
            ));
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(split_pos) = line.rfind(|c: char| c.is_ascii_whitespace()) else {
            return Err(format!(
                "invalid folded stack line {} in '{label}': expected '<stack> <count>'",
                idx + 1
            ));
        };
        let stack_part = line[..split_pos].trim();
        let count_part = line[split_pos..].trim();
        if stack_part.is_empty() || count_part.is_empty() {
            return Err(format!(
                "invalid folded stack line {} in '{label}': missing stack or sample count",
                idx + 1
            ));
        }
        let count = count_part.parse::<f64>().map_err(|_| {
            format!(
                "invalid sample count '{count_part}' on line {} in '{label}'",
                idx + 1
            )
        })?;
        if !count.is_finite() || count < 0.0 {
            return Err(format!(
                "sample count must be a finite non-negative number on line {} in '{label}'",
                idx + 1
            ));
        }

        let frames: Vec<&str> = stack_part
            .split(';')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .collect();
        if frames.is_empty() {
            return Err(format!(
                "empty stack frame list on line {} in '{label}'",
                idx + 1
            ));
        }

        parsed_lines += 1;
        if count == 0.0 {
            continue;
        }

        total_samples += count;
        if !total_samples.is_finite() {
            return Err(format!(
                "sample count overflow while parsing folded stack '{label}'"
            ));
        }

        let leaf = *frames.last().unwrap();
        let leaf_entry =
            functions
                .entry(leaf.to_string())
                .or_insert_with(|| ParsedFunctionMetric {
                    function: leaf.to_string(),
                    file: None,
                    self_samples: 0.0,
                    inclusive_samples: 0.0,
                    self_pct: None,
                    inclusive_pct: None,
                });
        leaf_entry.self_samples += count;

        // Deduplicate frames within a single stack so recursive stacks never exceed 100% inclusive.
        let mut seen: HashSet<&str> = HashSet::with_capacity(frames.len());
        for frame in frames {
            if seen.insert(frame) {
                let entry =
                    functions
                        .entry(frame.to_string())
                        .or_insert_with(|| ParsedFunctionMetric {
                            function: frame.to_string(),
                            file: None,
                            self_samples: 0.0,
                            inclusive_samples: 0.0,
                            self_pct: None,
                            inclusive_pct: None,
                        });
                entry.inclusive_samples += count;
            }
        }
    }

    if parsed_lines == 0 || total_samples <= 0.0 {
        return Err(format!(
            "no valid folded stack samples found in '{label}' (expected '<frame1>;<frame2> <count>' lines or oa profile JSON)"
        ));
    }

    Ok(ParsedProfile {
        label: label.to_string(),
        format: ProfileSourceFormat::FoldedStacks,
        profiler: None,
        unit: "samples".to_string(),
        total_samples,
        functions,
    })
}

/// Parses a profile artifact from text, auto-detecting `oa profile` JSON vs folded stacks.
pub fn parse_profile_artifact_str(raw: &str, label: &str) -> Result<ParsedProfile, String> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(format!("profile artifact '{label}' is empty"));
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(resp) = serde_json::from_str::<ProfileResponse>(trimmed) {
            return Ok(from_oa_profile_report(&resp.report, label));
        }
        if let Ok(report) = serde_json::from_str::<ProfileReport>(trimmed) {
            return Ok(from_oa_profile_report(&report, label));
        }
        return Err(format!(
            "failed to parse '{label}' as oa profile JSON (expected ProfileReport or oa profile --json output)"
        ));
    }

    parse_folded_stacks(trimmed, label)
}

/// Loads and parses a profile artifact file from disk.
pub fn load_profile_artifact(path: &Path) -> Result<ParsedProfile, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read profile '{}': {e}", path.display()))?;
    let label = path.display().to_string();
    parse_profile_artifact_str(&raw, &label)
}

fn resolve_share_pct(explicit_pct: Option<f64>, samples: f64, total: f64) -> f64 {
    if let Some(p) = explicit_pct {
        if p > 0.0 || samples == 0.0 {
            return sanitize_pct(p);
        }
    }
    if total > 0.0 && samples.is_finite() && samples >= 0.0 {
        sanitize_pct((samples / total) * 100.0)
    } else {
        0.0
    }
}

/// Compares two parsed profiles side-by-side and returns a ranked `ProfileDiffReport`.
pub fn compare_parsed_profiles(
    base: &ParsedProfile,
    cand: &ParsedProfile,
    top: usize,
    min_delta_pp: f64,
    inclusive: bool,
) -> Result<ProfileDiffReport, String> {
    if top == 0 {
        return Err("invalid --top value 0: must be at least 1".to_string());
    }
    if !min_delta_pp.is_finite() || min_delta_pp < 0.0 {
        return Err(format!(
            "invalid --min-delta value '{min_delta_pp}': must be a finite number >= 0"
        ));
    }

    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for k in base.functions.keys() {
        all_keys.insert(k.as_str());
    }
    for k in cand.functions.keys() {
        all_keys.insert(k.as_str());
    }

    let total_functions = all_keys.len();
    let mut regressed_count = 0usize;
    let mut improved_count = 0usize;
    let mut added_count = 0usize;
    let mut removed_count = 0usize;
    let mut unchanged_count = 0usize;

    let eps = if min_delta_pp > 0.0 {
        min_delta_pp
    } else {
        1e-9
    };

    let mut entries = Vec::with_capacity(total_functions);
    for key in all_keys {
        let b = base.functions.get(key);
        let c = cand.functions.get(key);

        let base_self_samples = b.map(|m| sanitize_non_neg(m.self_samples)).unwrap_or(0.0);
        let cand_self_samples = c.map(|m| sanitize_non_neg(m.self_samples)).unwrap_or(0.0);
        let base_self_pct = b
            .map(|m| resolve_share_pct(m.self_pct, base_self_samples, base.total_samples))
            .unwrap_or(0.0);
        let cand_self_pct = c
            .map(|m| resolve_share_pct(m.self_pct, cand_self_samples, cand.total_samples))
            .unwrap_or(0.0);
        let self_delta_pp = cand_self_pct - base_self_pct;

        let base_inclusive_samples = b
            .map(|m| sanitize_non_neg(m.inclusive_samples))
            .unwrap_or(0.0);
        let cand_inclusive_samples = c
            .map(|m| sanitize_non_neg(m.inclusive_samples))
            .unwrap_or(0.0);
        let base_inclusive_pct = b
            .map(|m| resolve_share_pct(m.inclusive_pct, base_inclusive_samples, base.total_samples))
            .unwrap_or(0.0);
        let cand_inclusive_pct = c
            .map(|m| resolve_share_pct(m.inclusive_pct, cand_inclusive_samples, cand.total_samples))
            .unwrap_or(0.0);
        let inclusive_delta_pp = cand_inclusive_pct - base_inclusive_pct;

        let (base_samples, cand_samples, base_pct, cand_pct, delta_pp) = if inclusive {
            (
                base_inclusive_samples,
                cand_inclusive_samples,
                base_inclusive_pct,
                cand_inclusive_pct,
                inclusive_delta_pp,
            )
        } else {
            (
                base_self_samples,
                cand_self_samples,
                base_self_pct,
                cand_self_pct,
                self_delta_pp,
            )
        };
        let delta_samples = cand_samples - base_samples;

        let active_in_base = b.is_some() && (base_samples > 0.0 || base_pct > 0.0);
        let active_in_cand = c.is_some() && (cand_samples > 0.0 || cand_pct > 0.0);

        let status = match (active_in_base, active_in_cand) {
            (false, true) => {
                added_count += 1;
                HotspotStatus::Added
            }
            (true, false) => {
                removed_count += 1;
                HotspotStatus::Removed
            }
            (false, false) => {
                unchanged_count += 1;
                HotspotStatus::Unchanged
            }
            (true, true) => {
                if delta_pp >= eps {
                    regressed_count += 1;
                    HotspotStatus::Regressed
                } else if delta_pp <= -eps {
                    improved_count += 1;
                    HotspotStatus::Improved
                } else {
                    unchanged_count += 1;
                    HotspotStatus::Unchanged
                }
            }
        };

        if min_delta_pp > 0.0 && delta_pp.abs() < min_delta_pp {
            continue;
        }

        let file = c
            .and_then(|m| m.file.clone())
            .or_else(|| b.and_then(|m| m.file.clone()));

        entries.push(ProfileDiffEntry {
            function: key.to_string(),
            file,
            status,
            base_samples,
            cand_samples,
            delta_samples,
            base_pct,
            cand_pct,
            delta_pp,
            base_self_samples,
            cand_self_samples,
            base_self_pct,
            cand_self_pct,
            self_delta_pp,
            base_inclusive_samples,
            cand_inclusive_samples,
            base_inclusive_pct,
            cand_inclusive_pct,
            inclusive_delta_pp,
        });
    }

    entries.sort_by(|a, b| {
        b.delta_pp
            .abs()
            .total_cmp(&a.delta_pp.abs())
            .then_with(|| {
                b.cand_pct
                    .max(b.base_pct)
                    .total_cmp(&a.cand_pct.max(a.base_pct))
            })
            .then_with(|| a.function.cmp(&b.function))
    });
    entries.truncate(top);

    let unit = if base.unit == cand.unit {
        base.unit.clone()
    } else {
        "mixed".to_string()
    };

    let displayed_functions = entries.len();
    Ok(ProfileDiffReport {
        base_label: base.label.clone(),
        cand_label: cand.label.clone(),
        base_format: base.format,
        cand_format: cand.format,
        unit,
        inclusive,
        top,
        min_delta_pp,
        base_total_samples: base.total_samples,
        cand_total_samples: cand.total_samples,
        total_functions,
        displayed_functions,
        regressed_count,
        improved_count,
        added_count,
        removed_count,
        unchanged_count,
        entries,
    })
}

/// Loads two profile artifacts from disk and computes a `ProfileDiffReport`.
pub fn run_profile_diff(params: ProfileDiffParams) -> Result<ProfileDiffReport, String> {
    if params.base_path.trim().is_empty() {
        return Err("missing baseline profile path".to_string());
    }
    if params.cand_path.trim().is_empty() {
        return Err("missing candidate profile path".to_string());
    }
    let base = load_profile_artifact(Path::new(&params.base_path))?;
    let cand = load_profile_artifact(Path::new(&params.cand_path))?;
    compare_parsed_profiles(
        &base,
        &cand,
        params.top,
        params.min_delta_pp,
        params.inclusive,
    )
}

fn format_sample_value(val: f64, unit: &str) -> String {
    let v = sanitize_non_neg(val);
    if unit == "ms" {
        format!("{v:.2} ms")
    } else if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.2}")
    }
}

fn format_delta_pp(delta_pp: f64) -> String {
    let d = if delta_pp.is_finite() { delta_pp } else { 0.0 };
    if d.abs() < 0.005 {
        "0.00pp".to_string()
    } else {
        format!("{d:+.2}pp")
    }
}

/// Renders a human-readable terminal table for `oa profile-diff`.
pub fn render_profile_diff_text(rep: &ProfileDiffReport) -> String {
    let mut out = String::with_capacity(512 + rep.entries.len() * 96);
    let mode = if rep.inclusive { "inclusive" } else { "self" };
    let _ = writeln!(
        out,
        "oa profile-diff ({mode} share | min-delta {:.2}pp | top {})",
        rep.min_delta_pp, rep.top
    );
    let _ = writeln!(
        out,
        "Base   : {} ({}, total {})",
        rep.base_label,
        rep.base_format.as_str(),
        format_sample_value(rep.base_total_samples, &rep.unit)
    );
    let _ = writeln!(
        out,
        "Cand   : {} ({}, total {})",
        rep.cand_label,
        rep.cand_format.as_str(),
        format_sample_value(rep.cand_total_samples, &rep.unit)
    );
    let _ = writeln!(
        out,
        "Summary: {} regressed | {} improved | {} added | {} removed | {} unchanged ({} total)",
        rep.regressed_count,
        rep.improved_count,
        rep.added_count,
        rep.removed_count,
        rep.unchanged_count,
        rep.total_functions
    );

    if rep.entries.is_empty() {
        let _ = writeln!(
            out,
            "\nNo hotspot shifts >= {:.2}pp detected.",
            rep.min_delta_pp
        );
        return out;
    }

    let _ = writeln!(
        out,
        "\n{:<10} {:>8} {:>8} {:>10} {:>11} {:>11}  Function",
        "Status", "Base %", "Cand %", "Delta", "Base", "Cand"
    );
    let _ = writeln!(out, "{}", "-".repeat(86));
    for e in &rep.entries {
        let base_val = format_sample_value(e.base_samples, &rep.unit);
        let cand_val = format_sample_value(e.cand_samples, &rep.unit);
        let _ = writeln!(
            out,
            "{:<10} {:>7.2}% {:>7.2}% {:>10} {:>11} {:>11}  {}",
            e.status.label(),
            sanitize_pct(e.base_pct),
            sanitize_pct(e.cand_pct),
            format_delta_pp(e.delta_pp),
            base_val,
            cand_val,
            e.function
        );
    }
    out
}

/// Renders a GitHub-flavored Markdown comparison table for `oa profile-diff --format md`.
pub fn render_profile_diff_markdown(rep: &ProfileDiffReport) -> String {
    let mut out = String::with_capacity(512 + rep.entries.len() * 110);
    let mode = if rep.inclusive { "inclusive" } else { "self" };
    let _ = writeln!(out, "### oa profile-diff ({mode} share)\n");
    let _ = writeln!(
        out,
        "- Base: {} ({}, total `{}`)",
        format_md_code_span(&rep.base_label, false),
        rep.base_format.as_str(),
        format_sample_value(rep.base_total_samples, &rep.unit)
    );
    let _ = writeln!(
        out,
        "- Candidate: {} ({}, total `{}`)",
        format_md_code_span(&rep.cand_label, false),
        rep.cand_format.as_str(),
        format_sample_value(rep.cand_total_samples, &rep.unit)
    );
    let _ = writeln!(
        out,
        "- Summary: **{} regressed**, **{} improved**, {} added, {} removed, {} unchanged (threshold `{:.2}pp`)\n",
        rep.regressed_count,
        rep.improved_count,
        rep.added_count,
        rep.removed_count,
        rep.unchanged_count,
        rep.min_delta_pp
    );

    if rep.entries.is_empty() {
        let _ = writeln!(
            out,
            "No hotspot shifts >= `{:.2}pp` detected.",
            rep.min_delta_pp
        );
        return out;
    }

    let _ = writeln!(
        out,
        "| Status | Function | Base % | Cand % | Delta | Base ({}) | Cand ({}) |",
        escape_md_table_cell(&rep.unit),
        escape_md_table_cell(&rep.unit)
    );
    let _ = writeln!(out, "| --- | --- | ---: | ---: | ---: | ---: | ---: |");
    for e in &rep.entries {
        let fn_cell = format_md_code_span(&e.function, true);
        let _ = writeln!(
            out,
            "| {} | {} | {:.2}% | {:.2}% | **{}** | {} | {} |",
            e.status.label(),
            fn_cell,
            sanitize_pct(e.base_pct),
            sanitize_pct(e.cand_pct),
            format_delta_pp(e.delta_pp),
            format_sample_value(e.base_samples, &rep.unit),
            format_sample_value(e.cand_samples, &rep.unit)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiler::Hotspot;
    use std::sync::atomic::{AtomicU64, Ordering};

    static PDIFF_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn parses_folded_stacks_with_deduped_recursive_inclusive_shares() {
        let base_raw = "\
# folded comment
main;parse;lex 60
main;parse;parse 20
main;format 20
";
        let cand_raw = "\
main;parse;lex 20
main;parse;parse 10
main;format 20
main;fast_hash 50
";
        let base = parse_profile_artifact_str(base_raw, "base.folded").unwrap();
        let cand = parse_profile_artifact_str(cand_raw, "cand.folded").unwrap();

        assert_eq!(base.format, ProfileSourceFormat::FoldedStacks);
        assert_eq!(base.total_samples, 100.0);
        // `parse` appears twice in `main;parse;parse 20`, so inclusive must be 60 + 20 = 80 (not 100).
        let base_parse = base.functions.get("parse").unwrap();
        assert!((base_parse.self_samples - 20.0).abs() < 1e-9);
        assert!((base_parse.inclusive_samples - 80.0).abs() < 1e-9);

        // Self diff
        let rep = compare_parsed_profiles(&base, &cand, 20, 0.0, false).unwrap();
        assert_eq!(rep.added_count, 1); // fast_hash
        assert_eq!(rep.improved_count, 2); // lex (-40pp), parse (-10pp)
        assert_eq!(rep.unchanged_count, 2); // format (0pp), main (0 self in both)

        let fast = rep
            .entries
            .iter()
            .find(|e| e.function == "fast_hash")
            .unwrap();
        assert_eq!(fast.status, HotspotStatus::Added);
        assert!((fast.delta_pp - 50.0).abs() < 1e-9);

        let lex = rep.entries.iter().find(|e| e.function == "lex").unwrap();
        assert_eq!(lex.status, HotspotStatus::Improved);
        assert!((lex.delta_pp - (-40.0)).abs() < 1e-9);

        // Inclusive diff
        let inc = compare_parsed_profiles(&base, &cand, 20, 0.5, true).unwrap();
        let inc_parse = inc.entries.iter().find(|e| e.function == "parse").unwrap();
        assert_eq!(inc_parse.status, HotspotStatus::Improved);
        assert!((inc_parse.base_pct - 80.0).abs() < 1e-9);
        assert!((inc_parse.cand_pct - 30.0).abs() < 1e-9);
        assert!((inc_parse.delta_pp - (-50.0)).abs() < 1e-9);
    }

    #[test]
    fn parses_oa_profile_json_both_report_and_response_wrappers() {
        let make_report = |wall_ms: f64, hot_ms: f64, hot_pct: f64, extra: Option<Hotspot>| {
            let mut hotspots = vec![
                Hotspot {
                    function: "decode".into(),
                    file: "src/codec.rs".into(),
                    line: 42,
                    self_ms: hot_ms,
                    cum_ms: hot_ms + 10.0,
                    self_pct: hot_pct,
                    cum_pct: (hot_pct + 10.0).min(100.0),
                    calls: 1000,
                    in_project: true,
                    snippet: None,
                },
                Hotspot {
                    function: "checksum".into(),
                    file: "src/codec.rs".into(),
                    line: 90,
                    self_ms: 20.0,
                    cum_ms: 20.0,
                    self_pct: 20.0,
                    cum_pct: 20.0,
                    calls: 100,
                    in_project: true,
                    snippet: None,
                },
            ];
            if let Some(h) = extra {
                hotspots.push(h);
            }
            ProfileReport {
                profiler: "python:cProfile+tracemalloc".into(),
                wall_ms,
                user_ms: None,
                sys_ms: None,
                peak_rss_kb: Some(12000),
                peak_alloc_kb: None,
                bottleneck_class: "CPU_ALGORITHMIC".into(),
                diagnosis: "test".into(),
                counters: None,
                hotspots,
                alloc_sites: vec![],
                struct_padding: vec![],
                notes: vec![],
            }
        };

        let base_resp = ProfileResponse {
            report: make_report(
                100.0,
                50.0,
                50.0,
                Some(Hotspot {
                    function: "legacy_scan".into(),
                    file: "src/old.rs".into(),
                    line: 10,
                    self_ms: 30.0,
                    cum_ms: 30.0,
                    self_pct: 30.0,
                    cum_pct: 30.0,
                    calls: 5,
                    in_project: true,
                    snippet: None,
                }),
            ),
            diff: None,
        };
        let cand_rep = make_report(100.0, 62.5, 62.5, None);

        let base_json = serde_json::to_string_pretty(&base_resp).unwrap();
        let cand_json = serde_json::to_string_pretty(&cand_rep).unwrap();

        let base = parse_profile_artifact_str(&base_json, "base.json").unwrap();
        let cand = parse_profile_artifact_str(&cand_json, "cand.json").unwrap();
        assert_eq!(base.format, ProfileSourceFormat::OaProfileJson);
        assert_eq!(cand.format, ProfileSourceFormat::OaProfileJson);

        let diff = compare_parsed_profiles(&base, &cand, 10, 0.5, false).unwrap();
        assert_eq!(diff.regressed_count, 1); // decode +12.5pp
        assert_eq!(diff.removed_count, 1); // legacy_scan -30.0pp
        assert_eq!(diff.unchanged_count, 1); // checksum 0.0pp

        let text = render_profile_diff_text(&diff);
        assert!(text.contains("REGRESSED"));
        assert!(text.contains("REMOVED"));
        assert!(text.contains("+12.50pp"));
        assert!(text.contains("-30.00pp"));

        let md = render_profile_diff_markdown(&diff);
        assert!(md.contains("| Status | Function |"));
        assert!(md.contains("`decode`"));
    }

    #[test]
    fn rejects_invalid_profile_artifacts_and_params() {
        assert!(parse_profile_artifact_str("", "empty").is_err());
        assert!(parse_profile_artifact_str("{\"not_a_profile\": true}", "bad.json").is_err());
        assert!(parse_profile_artifact_str("just_one_token", "bad.folded").is_err());
        assert!(parse_profile_artifact_str("a;b -5", "neg.folded").is_err());
        assert!(parse_profile_artifact_str("a;b NaN", "nan.folded").is_err());
        assert!(ProfileDiffFormat::parse_str("pdf").is_err());

        let base = parse_profile_artifact_str("a;b 10\n", "b").unwrap();
        let cand = parse_profile_artifact_str("a;b 10\n", "c").unwrap();
        assert!(compare_parsed_profiles(&base, &cand, 0, 0.5, false).is_err());
        assert!(compare_parsed_profiles(&base, &cand, 10, -1.0, false).is_err());
        assert!(compare_parsed_profiles(&base, &cand, 10, f64::NAN, false).is_err());
    }

    #[test]
    fn loads_artifacts_from_disk_and_respects_top_and_min_delta() {
        let seq = PDIFF_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("oa_pdiff_{}_{}", std::process::id(), seq));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let base_file = dir.join("base.folded");
        let cand_file = dir.join("cand.folded");
        fs::write(&base_file, "a 50\nb 30\nc 20\n").unwrap();
        fs::write(&cand_file, "a 50\nb 40\nc 10\n").unwrap();

        let rep = run_profile_diff(ProfileDiffParams {
            base_path: base_file.to_string_lossy().into_owned(),
            cand_path: cand_file.to_string_lossy().into_owned(),
            top: 1,
            min_delta_pp: 5.0,
            inclusive: false,
        })
        .unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(rep.total_functions, 3);
        assert_eq!(rep.displayed_functions, 1);
        assert_eq!(rep.regressed_count, 1);
        assert_eq!(rep.improved_count, 1);
        assert_eq!(rep.unchanged_count, 1);
    }
}
