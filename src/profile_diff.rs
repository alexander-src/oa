use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::profiler::ProfileReport;
use crate::session::{
    escape_csv_field, escape_md_table_cell, format_md_code_span, ProfileResponse,
};

/// Maximum folded-stack lines accepted to bound memory on adversarial inputs.
const MAX_FOLDED_LINES: usize = 2_000_000;

/// Fast, deterministic, zero-unsafe FxHash multiplier for internal profile aggregation maps.
const FX_SEED_K: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_SEED_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add_word(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;
            self.add_word(word);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]) as u64;
            self.add_word(word);
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_word(b as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_word(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }
}

#[derive(Clone, Copy, Default)]
struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher::default()
    }
}

type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
type FxHashSet<T> = HashSet<T, FxBuildHasher>;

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
    Csv,
    Html,
}

impl ProfileDiffFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "html" => Ok(Self::Html),
            other => Err(format!(
                "invalid --format '{other}' for profile-diff: expected text, json, md, markdown, csv, or html"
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
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Regressed => "regressed",
            Self::Improved => "improved",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Unchanged => "unchanged",
        }
    }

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

#[inline]
fn fast_trim(s: &str) -> &str {
    let b = s.as_bytes();
    if b.is_empty() {
        return s;
    }
    if b[0] > 0x20 && b[0] < 0x7f && b[b.len() - 1] > 0x20 && b[b.len() - 1] < 0x7f {
        return s;
    }
    s.trim()
}

/// Fast-path parser for unsigned ASCII integer sample counts (exact for <= 15 digits < 2^53),
/// falling back to `str::parse::<f64>()` for fractional, scientific, or oversized values.
#[inline]
fn parse_folded_count(s: &str) -> Result<f64, ()> {
    let bytes = s.as_bytes();
    if !bytes.is_empty() && bytes.len() <= 15 && bytes.iter().all(|b| b.is_ascii_digit()) {
        let mut acc: u64 = 0;
        for &b in bytes {
            acc = acc * 10 + (b - b'0') as u64;
        }
        return Ok(acc as f64);
    }
    s.parse::<f64>().map_err(|_| ())
}

struct FoldedProfile {
    label: String,
    total_samples: f64,
    functions: FxHashMap<String, (f64, f64)>,
}

impl FoldedProfile {
    fn into_parsed_profile(self) -> ParsedProfile {
        let mut functions = BTreeMap::new();
        for (name, (self_samples, inclusive_samples)) in self.functions {
            functions.insert(
                name.clone(),
                ParsedFunctionMetric {
                    function: name,
                    file: None,
                    self_samples,
                    inclusive_samples,
                    self_pct: None,
                    inclusive_pct: None,
                },
            );
        }
        ParsedProfile {
            label: self.label,
            format: ProfileSourceFormat::FoldedStacks,
            profiler: None,
            unit: "samples".to_string(),
            total_samples: self.total_samples,
            functions,
        }
    }
}

struct FoldedAccumulator {
    map: FxHashMap<String, (f64, f64)>,
    frames: Vec<(usize, usize)>,
    total_samples: f64,
    parsed_lines: usize,
}

impl FoldedAccumulator {
    fn new() -> Self {
        Self {
            map: HashMap::with_capacity_and_hasher(256, FxBuildHasher),
            frames: Vec::with_capacity(32),
            total_samples: 0.0,
            parsed_lines: 0,
        }
    }

    #[inline]
    fn add_sample_map(
        map: &mut FxHashMap<String, (f64, f64)>,
        frame: &str,
        self_delta: f64,
        inc_delta: f64,
    ) {
        if let Some(entry) = map.get_mut(frame) {
            entry.0 += self_delta;
            entry.1 += inc_delta;
        } else {
            map.insert(frame.to_string(), (self_delta, inc_delta));
        }
    }

    fn push_line(&mut self, raw_line: &str, idx: usize, label: &str) -> Result<(), String> {
        if idx >= MAX_FOLDED_LINES {
            return Err(format!(
                "folded stack input '{label}' exceeds maximum line limit ({MAX_FOLDED_LINES})"
            ));
        }
        let line = fast_trim(raw_line);
        if line.is_empty() || line.as_bytes()[0] == b'#' {
            return Ok(());
        }
        let Some(split_pos) = line
            .as_bytes()
            .iter()
            .rposition(|b| b.is_ascii_whitespace())
        else {
            return Err(format!(
                "invalid folded stack line {} in '{label}': expected '<stack> <count>'",
                idx + 1
            ));
        };
        let stack_part = fast_trim(&line[..split_pos]);
        let count_part = fast_trim(&line[split_pos + 1..]);
        if stack_part.is_empty() || count_part.is_empty() {
            return Err(format!(
                "invalid folded stack line {} in '{label}': missing stack or sample count",
                idx + 1
            ));
        }
        let count = parse_folded_count(count_part).map_err(|_| {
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

        self.frames.clear();
        let stack_bytes = stack_part.as_bytes();
        let mut start = 0usize;
        for (pos, &b) in stack_bytes.iter().enumerate() {
            if b == b';' {
                let raw_seg = &stack_part[start..pos];
                let seg = fast_trim(raw_seg);
                if !seg.is_empty() {
                    let seg_start = seg.as_ptr() as usize - stack_part.as_ptr() as usize;
                    self.frames.push((seg_start, seg_start + seg.len()));
                }
                start = pos + 1;
            }
        }
        if start <= stack_bytes.len() {
            let raw_seg = &stack_part[start..];
            let seg = fast_trim(raw_seg);
            if !seg.is_empty() {
                let seg_start = seg.as_ptr() as usize - stack_part.as_ptr() as usize;
                self.frames.push((seg_start, seg_start + seg.len()));
            }
        }

        if self.frames.is_empty() {
            return Err(format!(
                "empty stack frame list on line {} in '{label}'",
                idx + 1
            ));
        }

        self.parsed_lines += 1;
        if count == 0.0 {
            return Ok(());
        }

        self.total_samples += count;
        if !self.total_samples.is_finite() {
            return Err(format!(
                "sample count overflow while parsing folded stack '{label}'"
            ));
        }

        let frame_count = self.frames.len();
        let (ls, le) = self.frames[frame_count - 1];
        let leaf = &stack_part[ls..le];
        let leaf_len = leaf.len();

        // Deduplicate frames within a single stack so recursive stacks never exceed 100% inclusive.
        if frame_count <= 24 {
            let mut leaf_seen = false;
            for (i, &(s, e)) in self.frames[..frame_count - 1].iter().enumerate() {
                let frame_len = e - s;
                let frame = &stack_part[s..e];
                let duplicate = self.frames[..i]
                    .iter()
                    .any(|&(ps, pe)| pe - ps == frame_len && &stack_part[ps..pe] == frame);
                if !duplicate {
                    let self_delta = if frame_len == leaf_len && frame == leaf {
                        leaf_seen = true;
                        count
                    } else {
                        0.0
                    };
                    Self::add_sample_map(&mut self.map, frame, self_delta, count);
                }
            }
            if !leaf_seen {
                Self::add_sample_map(&mut self.map, leaf, count, count);
            }
        } else {
            let mut seen: FxHashSet<&str> =
                HashSet::with_capacity_and_hasher(frame_count, FxBuildHasher);
            for &(s, e) in &self.frames {
                let frame = &stack_part[s..e];
                if seen.insert(frame) {
                    let self_delta = if frame.len() == leaf_len && frame == leaf {
                        count
                    } else {
                        0.0
                    };
                    Self::add_sample_map(&mut self.map, frame, self_delta, count);
                }
            }
        }

        Ok(())
    }

    fn finish(self, label: &str) -> Result<FoldedProfile, String> {
        if self.parsed_lines == 0 || self.total_samples <= 0.0 {
            return Err(format!(
                "no valid folded stack samples found in '{label}' (expected '<frame1>;<frame2> <count>' lines or oa profile JSON)"
            ));
        }
        Ok(FoldedProfile {
            label: label.to_string(),
            total_samples: self.total_samples,
            functions: self.map,
        })
    }
}

fn parse_folded_stacks_compact(raw: &str, label: &str) -> Result<FoldedProfile, String> {
    let mut acc = FoldedAccumulator::new();
    for (idx, raw_line) in raw.lines().enumerate() {
        acc.push_line(raw_line, idx, label)?;
    }
    acc.finish(label)
}

fn parse_folded_stacks(raw: &str, label: &str) -> Result<ParsedProfile, String> {
    Ok(parse_folded_stacks_compact(raw, label)?.into_parsed_profile())
}

enum CompactProfile {
    Folded(FoldedProfile),
    Parsed(ParsedProfile),
}

impl CompactProfile {
    fn into_parsed(self) -> ParsedProfile {
        match self {
            Self::Folded(f) => f.into_parsed_profile(),
            Self::Parsed(p) => p,
        }
    }
}

fn parse_json_profile(trimmed: &str, label: &str) -> Result<ParsedProfile, String> {
    if let Ok(resp) = serde_json::from_str::<ProfileResponse>(trimmed) {
        return Ok(from_oa_profile_report(&resp.report, label));
    }
    if let Ok(report) = serde_json::from_str::<ProfileReport>(trimmed) {
        return Ok(from_oa_profile_report(&report, label));
    }
    Err(format!(
        "failed to parse '{label}' as oa profile JSON (expected ProfileReport or oa profile --json output)"
    ))
}

/// Parses a profile artifact from text, auto-detecting `oa profile` JSON vs folded stacks.
pub fn parse_profile_artifact_str(raw: &str, label: &str) -> Result<ParsedProfile, String> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(format!("profile artifact '{label}' is empty"));
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return parse_json_profile(trimmed, label);
    }

    parse_folded_stacks(trimmed, label)
}

fn load_profile_compact(path: &Path) -> Result<CompactProfile, String> {
    const CHUNK_SIZE: usize = 64 * 1024;
    let label = path.display().to_string();
    let mut file =
        File::open(path).map_err(|e| format!("failed to read profile '{label}': {e}"))?;
    let mut buf: Vec<u8> = vec![0u8; CHUNK_SIZE];
    let mut carry = 0usize;
    let mut is_first_chunk = true;
    let mut detected_folded = false;
    let mut acc = FoldedAccumulator::new();
    let mut idx = 0usize;

    loop {
        if buf.len() - carry < CHUNK_SIZE {
            buf.resize(carry + CHUNK_SIZE, 0);
        }
        let n = file
            .read(&mut buf[carry..carry + CHUNK_SIZE])
            .map_err(|e| format!("failed to read profile '{label}': {e}"))?;
        let valid_end = carry + n;
        let eof = n == 0;

        if valid_end == 0 {
            break;
        }

        let process_end = if eof {
            valid_end
        } else if let Some(nl) = buf[..valid_end].iter().rposition(|&b| b == b'\n') {
            nl + 1
        } else {
            carry = valid_end;
            continue;
        };

        let chunk_str = std::str::from_utf8(&buf[..process_end])
            .map_err(|e| format!("failed to read profile '{label}': {e}"))?;
        let chunk_str = if is_first_chunk {
            is_first_chunk = false;
            chunk_str.trim_start_matches('\u{feff}')
        } else {
            chunk_str
        };

        if !detected_folded {
            let trimmed = chunk_str.trim_start();
            if trimmed.is_empty() {
                let rem = valid_end - process_end;
                if rem > 0 {
                    buf.copy_within(process_end..valid_end, 0);
                }
                carry = rem;
                if eof {
                    break;
                }
                continue;
            }
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                let mut raw_bytes = Vec::with_capacity(valid_end + 4096);
                raw_bytes.extend_from_slice(trimmed.as_bytes());
                if process_end < valid_end {
                    raw_bytes.extend_from_slice(&buf[process_end..valid_end]);
                }
                if !eof {
                    file.read_to_end(&mut raw_bytes)
                        .map_err(|e| format!("failed to read profile '{label}': {e}"))?;
                }
                let full_json = String::from_utf8(raw_bytes)
                    .map_err(|e| format!("failed to read profile '{label}': {e}"))?;
                let parsed = parse_json_profile(full_json.trim(), &label)?;
                return Ok(CompactProfile::Parsed(parsed));
            }
            detected_folded = true;
            let body = trimmed.strip_suffix('\n').unwrap_or(trimmed);
            for line in body.split('\n') {
                acc.push_line(line, idx, &label)?;
                idx += 1;
            }
        } else {
            let body = chunk_str.strip_suffix('\n').unwrap_or(chunk_str);
            for line in body.split('\n') {
                acc.push_line(line, idx, &label)?;
                idx += 1;
            }
        }

        let rem = valid_end - process_end;
        if rem > 0 {
            buf.copy_within(process_end..valid_end, 0);
        }
        carry = rem;
        if eof {
            break;
        }
    }

    if !detected_folded {
        return Err(format!("profile artifact '{label}' is empty"));
    }
    Ok(CompactProfile::Folded(acc.finish(&label)?))
}

/// Loads and parses a profile artifact file from disk.
pub fn load_profile_artifact(path: &Path) -> Result<ParsedProfile, String> {
    Ok(load_profile_compact(path)?.into_parsed())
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

#[inline]
fn cmp_diff_entry(a: &ProfileDiffEntry, b: &ProfileDiffEntry) -> Ordering {
    b.delta_pp
        .abs()
        .total_cmp(&a.delta_pp.abs())
        .then_with(|| {
            b.cand_pct
                .max(b.base_pct)
                .total_cmp(&a.cand_pct.max(a.base_pct))
        })
        .then_with(|| a.function.cmp(&b.function))
}

#[inline]
fn select_top_entries(entries: &mut Vec<ProfileDiffEntry>, top: usize) {
    if entries.len() > top {
        entries.select_nth_unstable_by(top, cmp_diff_entry);
        entries.truncate(top);
    }
    entries.sort_unstable_by(cmp_diff_entry);
}

#[allow(clippy::too_many_arguments)]
fn push_diff_item(
    key: &str,
    b_self: f64,
    b_inc: f64,
    b_self_pct_opt: Option<f64>,
    b_inc_pct_opt: Option<f64>,
    b_present: bool,
    b_file: Option<&str>,
    base_total: f64,
    c_self: f64,
    c_inc: f64,
    c_self_pct_opt: Option<f64>,
    c_inc_pct_opt: Option<f64>,
    c_present: bool,
    c_file: Option<&str>,
    cand_total: f64,
    inclusive: bool,
    min_delta_pp: f64,
    eps: f64,
    regressed_count: &mut usize,
    improved_count: &mut usize,
    added_count: &mut usize,
    removed_count: &mut usize,
    unchanged_count: &mut usize,
    entries: &mut Vec<ProfileDiffEntry>,
) {
    let base_self_samples = if b_present {
        sanitize_non_neg(b_self)
    } else {
        0.0
    };
    let cand_self_samples = if c_present {
        sanitize_non_neg(c_self)
    } else {
        0.0
    };
    let base_self_pct = if b_present {
        resolve_share_pct(b_self_pct_opt, base_self_samples, base_total)
    } else {
        0.0
    };
    let cand_self_pct = if c_present {
        resolve_share_pct(c_self_pct_opt, cand_self_samples, cand_total)
    } else {
        0.0
    };
    let self_delta_pp = cand_self_pct - base_self_pct;

    let base_inclusive_samples = if b_present {
        sanitize_non_neg(b_inc)
    } else {
        0.0
    };
    let cand_inclusive_samples = if c_present {
        sanitize_non_neg(c_inc)
    } else {
        0.0
    };
    let base_inclusive_pct = if b_present {
        resolve_share_pct(b_inc_pct_opt, base_inclusive_samples, base_total)
    } else {
        0.0
    };
    let cand_inclusive_pct = if c_present {
        resolve_share_pct(c_inc_pct_opt, cand_inclusive_samples, cand_total)
    } else {
        0.0
    };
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

    let active_in_base = b_present && (base_samples > 0.0 || base_pct > 0.0);
    let active_in_cand = c_present && (cand_samples > 0.0 || cand_pct > 0.0);

    let status = match (active_in_base, active_in_cand) {
        (false, true) => {
            *added_count += 1;
            HotspotStatus::Added
        }
        (true, false) => {
            *removed_count += 1;
            HotspotStatus::Removed
        }
        (false, false) => {
            *unchanged_count += 1;
            HotspotStatus::Unchanged
        }
        (true, true) => {
            if delta_pp >= eps {
                *regressed_count += 1;
                HotspotStatus::Regressed
            } else if delta_pp <= -eps {
                *improved_count += 1;
                HotspotStatus::Improved
            } else {
                *unchanged_count += 1;
                HotspotStatus::Unchanged
            }
        }
    };

    if min_delta_pp > 0.0 && delta_pp.abs() < min_delta_pp {
        return;
    }

    let file = c_file.or(b_file).map(ToString::to_string);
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

fn compare_folded_profiles(
    base: &FoldedProfile,
    cand: &FoldedProfile,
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

    let mut total_functions = 0usize;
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
    let mut entries = Vec::with_capacity(top.saturating_mul(2).min(256));

    for (key, &(b_self, b_inc)) in &base.functions {
        total_functions += 1;
        let (c_self, c_inc, c_present) = match cand.functions.get(key.as_str()) {
            Some(&(cs, ci)) => (cs, ci, true),
            None => (0.0, 0.0, false),
        };
        push_diff_item(
            key,
            b_self,
            b_inc,
            None,
            None,
            true,
            None,
            base.total_samples,
            c_self,
            c_inc,
            None,
            None,
            c_present,
            None,
            cand.total_samples,
            inclusive,
            min_delta_pp,
            eps,
            &mut regressed_count,
            &mut improved_count,
            &mut added_count,
            &mut removed_count,
            &mut unchanged_count,
            &mut entries,
        );
    }

    for (key, &(c_self, c_inc)) in &cand.functions {
        if base.functions.contains_key(key.as_str()) {
            continue;
        }
        total_functions += 1;
        push_diff_item(
            key,
            0.0,
            0.0,
            None,
            None,
            false,
            None,
            base.total_samples,
            c_self,
            c_inc,
            None,
            None,
            true,
            None,
            cand.total_samples,
            inclusive,
            min_delta_pp,
            eps,
            &mut regressed_count,
            &mut improved_count,
            &mut added_count,
            &mut removed_count,
            &mut unchanged_count,
            &mut entries,
        );
    }

    select_top_entries(&mut entries, top);
    let displayed_functions = entries.len();
    Ok(ProfileDiffReport {
        base_label: base.label.clone(),
        cand_label: cand.label.clone(),
        base_format: ProfileSourceFormat::FoldedStacks,
        cand_format: ProfileSourceFormat::FoldedStacks,
        unit: "samples".to_string(),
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

    let mut total_functions = 0usize;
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

    let mut entries = Vec::with_capacity(
        base.functions
            .len()
            .max(cand.functions.len())
            .min(top.saturating_mul(2).max(64)),
    );

    // Zero-allocation linear two-pointer merge over the already-sorted BTreeMaps.
    let mut b_iter = base.functions.iter().peekable();
    let mut c_iter = cand.functions.iter().peekable();
    loop {
        let (key, b, c) = match (b_iter.peek(), c_iter.peek()) {
            (Some(&(bk, _)), Some(&(ck, _))) => match bk.cmp(ck) {
                Ordering::Less => {
                    let (k, bm) = b_iter.next().unwrap();
                    (k.as_str(), Some(bm), None)
                }
                Ordering::Greater => {
                    let (k, cm) = c_iter.next().unwrap();
                    (k.as_str(), None, Some(cm))
                }
                Ordering::Equal => {
                    let (k, bm) = b_iter.next().unwrap();
                    let (_, cm) = c_iter.next().unwrap();
                    (k.as_str(), Some(bm), Some(cm))
                }
            },
            (Some(_), None) => {
                let (k, bm) = b_iter.next().unwrap();
                (k.as_str(), Some(bm), None)
            }
            (None, Some(_)) => {
                let (k, cm) = c_iter.next().unwrap();
                (k.as_str(), None, Some(cm))
            }
            (None, None) => break,
        };
        total_functions += 1;

        push_diff_item(
            key,
            b.map(|m| m.self_samples).unwrap_or(0.0),
            b.map(|m| m.inclusive_samples).unwrap_or(0.0),
            b.and_then(|m| m.self_pct),
            b.and_then(|m| m.inclusive_pct),
            b.is_some(),
            b.and_then(|m| m.file.as_deref()),
            base.total_samples,
            c.map(|m| m.self_samples).unwrap_or(0.0),
            c.map(|m| m.inclusive_samples).unwrap_or(0.0),
            c.and_then(|m| m.self_pct),
            c.and_then(|m| m.inclusive_pct),
            c.is_some(),
            c.and_then(|m| m.file.as_deref()),
            cand.total_samples,
            inclusive,
            min_delta_pp,
            eps,
            &mut regressed_count,
            &mut improved_count,
            &mut added_count,
            &mut removed_count,
            &mut unchanged_count,
            &mut entries,
        );
    }

    select_top_entries(&mut entries, top);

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
    let base = load_profile_compact(Path::new(&params.base_path))?;
    let cand = load_profile_compact(Path::new(&params.cand_path))?;
    match (base, cand) {
        (CompactProfile::Folded(b), CompactProfile::Folded(c)) => {
            compare_folded_profiles(&b, &c, params.top, params.min_delta_pp, params.inclusive)
        }
        (b, c) => compare_parsed_profiles(
            &b.into_parsed(),
            &c.into_parsed(),
            params.top,
            params.min_delta_pp,
            params.inclusive,
        ),
    }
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

fn format_csv_sample_num(val: f64) -> String {
    let v = sanitize_non_neg(val);
    if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.2}")
    }
}

/// Renders an RFC 4180 CSV report for `oa profile-diff --format csv` and `--csv <FILE>`.
pub fn render_profile_diff_csv(rep: &ProfileDiffReport) -> String {
    let mut out = String::with_capacity(128 + rep.entries.len() * 84);
    out.push_str(
        "frame,baseline_pct,candidate_pct,delta_pct,baseline_samples,candidate_samples,status\n",
    );
    for e in &rep.entries {
        let base_pct = sanitize_pct(e.base_pct);
        let cand_pct = sanitize_pct(e.cand_pct);
        let delta_pct = if e.delta_pp.is_finite() {
            e.delta_pp.clamp(-100.0, 100.0)
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "{},{:.2},{:.2},{:.2},{},{},{}",
            escape_csv_field(&e.function),
            base_pct,
            cand_pct,
            delta_pct,
            format_csv_sample_num(e.base_samples),
            format_csv_sample_num(e.cand_samples),
            escape_csv_field(e.status.as_str()),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiler::Hotspot;
    use std::fs;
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

    #[test]
    fn streaming_multichunk_folded_loader_matches_in_memory_parser_bit_for_bit() {
        let seq = PDIFF_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "oa_pdiff_multichunk_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Build >100 KiB folded stack files spanning multiple 64 KiB chunks with BOM, CRLF,
        // comments, zero counts, float counts, and >24-frame recursive stacks.
        let mut base_raw = String::from("\u{feff}\r\n# header comment\r\n");
        let mut cand_raw = String::from("\u{feff}\n# candidate header\n");
        let deep_chain: String = (0..28)
            .map(|i| format!("deep_{}", i % 10))
            .collect::<Vec<_>>()
            .join(";");
        base_raw.push_str(&format!("{deep_chain};deep_leaf 12.5\r\n"));
        cand_raw.push_str(&format!("{deep_chain};deep_leaf 25.0\n"));
        base_raw.push_str("main;zero_fn 0\r\n");
        cand_raw.push_str("main;zero_fn 0\n");

        for i in 0..2200usize {
            let f_a = format!("crate::mod_{}::fn_{}", i % 17, i % 43);
            let f_b = format!("crate::leaf_{}", i % 31);
            let b_cnt = (i % 19) + 1;
            let c_cnt = if i % 31 == 0 {
                b_cnt * 5
            } else if i % 31 == 1 {
                1
            } else {
                b_cnt
            };
            let _ = writeln!(base_raw, "main;run;{f_a};{f_a};{f_b} {b_cnt}\r");
            let _ = writeln!(cand_raw, "main;run;{f_a};{f_a};{f_b} {c_cnt}");
        }
        assert!(
            base_raw.len() > 100 * 1024,
            "must span >64 KiB chunk boundary"
        );

        let base_file = dir.join("base.folded");
        let cand_file = dir.join("cand.folded");
        fs::write(&base_file, &base_raw).unwrap();
        fs::write(&cand_file, &cand_raw).unwrap();

        let disk_rep = run_profile_diff(ProfileDiffParams {
            base_path: base_file.to_string_lossy().into_owned(),
            cand_path: cand_file.to_string_lossy().into_owned(),
            top: 20,
            min_delta_pp: 0.25,
            inclusive: false,
        })
        .unwrap();

        let mem_base =
            parse_profile_artifact_str(&base_raw, &base_file.display().to_string()).unwrap();
        let mem_cand =
            parse_profile_artifact_str(&cand_raw, &cand_file.display().to_string()).unwrap();
        let mem_rep = compare_parsed_profiles(&mem_base, &mem_cand, 20, 0.25, false).unwrap();

        let _ = fs::remove_dir_all(&dir);

        assert_eq!(
            serde_json::to_string(&disk_rep).unwrap(),
            serde_json::to_string(&mem_rep).unwrap(),
            "streaming disk fast-path must match in-memory BTreeMap path bit-for-bit"
        );
    }

    #[test]
    fn profile_diff_csv_escapes_rfc4180_and_sanitizes_nonfinite() {
        let rep = ProfileDiffReport {
            base_label: "base.folded".to_string(),
            cand_label: "cand.folded".to_string(),
            base_format: ProfileSourceFormat::FoldedStacks,
            cand_format: ProfileSourceFormat::FoldedStacks,
            unit: "samples".to_string(),
            inclusive: false,
            top: 20,
            min_delta_pp: 0.5,
            base_total_samples: 100.0,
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
                    function: "pkg::parse, \"quoted\"\nline2".to_string(),
                    file: None,
                    status: HotspotStatus::Regressed,
                    base_samples: 20.0,
                    cand_samples: 60.0,
                    delta_samples: 40.0,
                    base_pct: 20.0,
                    cand_pct: 60.0,
                    delta_pp: 40.0,
                    base_self_samples: 20.0,
                    cand_self_samples: 60.0,
                    base_self_pct: 20.0,
                    cand_self_pct: 60.0,
                    self_delta_pp: 40.0,
                    base_inclusive_samples: 20.0,
                    cand_inclusive_samples: 60.0,
                    base_inclusive_pct: 20.0,
                    cand_inclusive_pct: 60.0,
                    inclusive_delta_pp: 40.0,
                },
                ProfileDiffEntry {
                    function: "pkg::nan_case".to_string(),
                    file: None,
                    status: HotspotStatus::Improved,
                    base_samples: f64::NAN,
                    cand_samples: f64::INFINITY,
                    delta_samples: f64::NEG_INFINITY,
                    base_pct: f64::NAN,
                    cand_pct: f64::INFINITY,
                    delta_pp: f64::NAN,
                    base_self_samples: 0.0,
                    cand_self_samples: 0.0,
                    base_self_pct: 0.0,
                    cand_self_pct: 0.0,
                    self_delta_pp: 0.0,
                    base_inclusive_samples: 0.0,
                    cand_inclusive_samples: 0.0,
                    base_inclusive_pct: 0.0,
                    cand_inclusive_pct: 0.0,
                    inclusive_delta_pp: 0.0,
                },
            ],
        };
        assert_eq!(
            ProfileDiffFormat::parse_str("csv").unwrap(),
            ProfileDiffFormat::Csv
        );
        let csv = render_profile_diff_csv(&rep);
        assert!(csv.starts_with(
            "frame,baseline_pct,candidate_pct,delta_pct,baseline_samples,candidate_samples,status\n"
        ));
        assert!(csv
            .contains("\"pkg::parse, \"\"quoted\"\"\nline2\",20.00,60.00,40.00,20,60,regressed\n"));
        assert!(csv.contains("pkg::nan_case,0.00,0.00,0.00,0,0,improved\n"));
        assert!(!csv.contains("NaN") && !csv.contains("inf"));
    }
}
