use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;

use oa::bisect::{binary_search_first_bad, BisectOutcome, BisectResult, BisectStep};
use oa::env_audit::{evaluate_env_audit, EnvAuditInputs};
use oa::guard::{EquivalencePolicy, OutputSnapshot, TamperViolation};
use oa::heaptrack::{parse_addr2line_line, parse_heaptrack_tsv};
use oa::html::{
    escape_html, render_bisect_html, render_compare_html, render_matrix_html,
    render_profile_diff_html, render_session_html, render_suite_html, render_trend_html,
};
use oa::mcp::serve_rpc;
use oa::profile_diff::{
    compare_parsed_profiles, parse_profile_artifact_str, render_profile_diff_csv,
    render_profile_diff_markdown, render_profile_diff_text,
};
use oa::profiler::{
    parse_go_pprof_mem_top, parse_go_pprof_top, parse_macos_sample, parse_pahole_packable,
    parse_perf_page_faults, parse_perf_report_srcline, parse_v8_cpuprofile, parse_v8_heapprofile,
};
use oa::runner::HostInfo;
use oa::session::{
    escape_csv_field, render_compare_sarif, render_matrix_sarif, render_matrix_summary_csv,
    render_session_csv, render_session_sarif, BaselineRecord, CompareMatrixResult,
    ComparePairSample, CompareResult, LedgerEntry, LedgerResponse, MatrixCandidateResult,
    MatrixRoundSample, MetricTarget, SessionConfig,
};
use oa::stats::{
    bootstrap_speedup_ci, compare_samples, mann_whitney_u_pvalue, summarize, BenchVerdict,
    ComparisonStats, SampleSummary,
};
use oa::suite::{
    parse_suite_toml, render_suite_csv, render_suite_list_csv, render_suite_list_markdown,
    render_suite_list_text, render_suite_markdown, render_suite_sarif, render_suite_summary_csv,
    render_suite_summary_markdown, render_suite_summary_text, render_suite_text, summarize_suite,
    SuiteBenchResult, SuiteBenchStatus, SuiteListEntry, SuiteListReport, SuiteReport,
};
use oa::svg::{
    render_bisect_svg, render_compare_svg, render_matrix_svg, render_profile_hotspot_diff_svg,
    render_session_svg, render_suite_svg, render_trend_sparkline_svg, SvgChartData, SvgStep,
    SvgTheme,
};
use oa::trend::{
    build_snapshot_info_report, compare_snapshots, parse_snapshot_str, render_snapshot_diff_text,
    render_snapshot_info_csv, render_snapshot_info_markdown, render_snapshot_info_text,
    render_trend_csv, render_trend_markdown, render_trend_text, BenchmarkSnapshot,
    SnapshotInfoSort, TrendPoint, TrendReport, TrendSort, SNAPSHOT_SCHEMA_VERSION,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e3779b97f4a7c15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn next_f64_unit(&mut self) -> f64 {
        // 53 bits of precision in [0.0, 1.0)
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.next_usize(items.len())]
    }
}

fn gen_adversarial_float(rng: &mut Rng) -> f64 {
    match rng.next_usize(12) {
        0 => 0.0,
        1 => -0.0,
        2 => f64::NAN,
        3 => f64::INFINITY,
        4 => f64::NEG_INFINITY,
        5 => f64::MIN_POSITIVE / 1024.0, // subnormal
        6 => f64::MIN_POSITIVE,
        7 => -(rng.next_f64_unit() * 100.0 + 1e-6),
        8 => 10f64.powf(rng.next_f64_unit() * 15.0 - 6.0), // 1e-6 .. 1e9
        9 => 1e300,
        _ => rng.next_f64_unit() * 500.0 + 0.001,
    }
}

fn gen_sample_vec(rng: &mut Rng, mode: usize, len: usize) -> Vec<f64> {
    match mode % 8 {
        0 => {
            // Normal positive timings
            let base = rng.next_f64_unit() * 200.0 + 1.0;
            (0..len)
                .map(|_| base * (0.85 + 0.3 * rng.next_f64_unit()))
                .collect()
        }
        1 => {
            // Constant / zero-variance values
            let v = if rng.next_usize(3) == 0 {
                0.0
            } else {
                rng.next_f64_unit() * 100.0 + 0.1
            };
            vec![v; len]
        }
        2 => {
            // Heavy ties from a small discrete bucket
            let buckets = [1.0, 2.0, 5.0, 10.0];
            (0..len).map(|_| rng.pick(&buckets)).collect()
        }
        3 => {
            // Tiny subnormal / near-zero magnitudes
            (0..len)
                .map(|_| f64::MIN_POSITIVE * (rng.next_f64_unit() * 4.0))
                .collect()
        }
        4 => {
            // Huge magnitudes
            (0..len)
                .map(|_| 1e9 * (1.0 + rng.next_f64_unit() * 10.0))
                .collect()
        }
        5 => {
            // Mixed NaN / Inf / negative / subnormal / normal
            (0..len).map(|_| gen_adversarial_float(rng)).collect()
        }
        6 => {
            // Outlier-contaminated timings
            let base = rng.next_f64_unit() * 50.0 + 5.0;
            (0..len)
                .map(|i| {
                    if i == 0 && len > 2 {
                        base * 100.0
                    } else {
                        base * (0.95 + 0.1 * rng.next_f64_unit())
                    }
                })
                .collect()
        }
        _ => {
            // All non-finite
            let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
            (0..len).map(|_| rng.pick(&bad)).collect()
        }
    }
}

fn gen_adversarial_string(rng: &mut Rng, max_chunks: usize) -> String {
    const TOKENS: &[&str] = &[
        "<script>alert('x')</script>",
        "</script><img src=x onerror=1>",
        "]]>",
        "<!-- comment -->",
        "&amp; & < > \" '",
        "plain_ident",
        "a,b,c",
        "quote\"inside\"cell",
        "line1\nline2",
        "crlf\r\nnext",
        "pipe | `backtick` ``double``",
        "NaN inf -inf Infinity",
        "path/to/file.rs:42",
        "данные/测试/🚀",
        "\t\x07\x1b[31m",
        "===",
    ];
    let n = 1 + rng.next_usize(max_chunks.max(1));
    let mut s = String::new();
    for i in 0..n {
        if i > 0 && rng.next_usize(2) == 0 {
            s.push(' ');
        }
        s.push_str(rng.pick(TOKENS));
    }
    s
}

/// Strict RFC 4180 single-field decoder to verify round-trip fidelity of `escape_csv_field`.
fn parse_rfc4180_single_field(encoded: &str) -> Result<String, String> {
    if !encoded.starts_with('"') {
        if encoded.contains([',', '"', '\n', '\r']) {
            return Err(format!("unquoted RFC 4180 special char in {encoded:?}"));
        }
        return Ok(encoded.to_string());
    }
    if encoded.len() < 2 || !encoded.ends_with('"') {
        return Err(format!("unterminated quoted CSV field {encoded:?}"));
    }
    let inner = &encoded[1..encoded.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if chars.peek() == Some(&'"') {
                chars.next();
                out.push('"');
            } else {
                return Err(format!("unescaped quote inside CSV field {encoded:?}"));
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

#[test]
fn fuzz_stats_invariants_over_2500_randomized_pairs() {
    let mut rng = Rng::new(0x5EED_CAFE_BEEF_1337);

    for iter in 0..2500usize {
        let len_a = if iter % 25 == 0 {
            0
        } else {
            1 + rng.next_usize(50)
        };
        let len_b = if iter % 3 == 0 {
            len_a
        } else if iter % 29 == 0 {
            0
        } else {
            1 + rng.next_usize(50)
        };
        let mode_a = rng.next_usize(8);
        let mode_b = if iter % 5 == 0 {
            mode_a
        } else {
            rng.next_usize(8)
        };

        let a = gen_sample_vec(&mut rng, mode_a, len_a);
        let b = gen_sample_vec(&mut rng, mode_b, len_b);

        // 1. summarize invariants
        for s in [summarize(&a), summarize(&b)] {
            assert!(s.min_ms.is_finite());
            assert!(s.median_ms.is_finite());
            assert!(s.mean_ms.is_finite());
            assert!(s.p95_ms.is_finite());
            assert!(s.max_ms.is_finite());
            assert!(s.mad_ms.is_finite() && s.mad_ms >= 0.0);
            assert!(s.iqr_ms.is_finite() && s.iqr_ms >= 0.0);
            assert!(s.cv_pct.is_finite() && s.cv_pct >= 0.0);
            if s.count > 0 {
                assert!(s.min_ms <= s.median_ms + 1e-12);
                assert!(s.median_ms <= s.max_ms + 1e-12);
                assert!(s.min_ms <= s.p95_ms + 1e-12);
                assert!(s.p95_ms <= s.max_ms + 1e-12);
            }
        }

        // 2. Mann-Whitney U bounds & symmetry
        let p_ab = mann_whitney_u_pvalue(&a, &b);
        let p_ba = mann_whitney_u_pvalue(&b, &a);
        assert!(
            p_ab.is_finite() && (0.0..=1.0).contains(&p_ab),
            "iter {iter}: invalid p_ab={p_ab}"
        );
        assert!(
            p_ba.is_finite() && (0.0..=1.0).contains(&p_ba),
            "iter {iter}: invalid p_ba={p_ba}"
        );
        assert!(
            (p_ab - p_ba).abs() <= 1e-12,
            "iter {iter}: Mann-Whitney asymmetry p_ab={p_ab} vs p_ba={p_ba}"
        );

        // 3. Bootstrap CI finite, non-negative, ordered
        let resamples = if iter % 37 == 0 { 0 } else { 32 };
        let (lo, hi) = bootstrap_speedup_ci(&a, &b, resamples);
        assert!(
            lo.is_finite() && hi.is_finite() && lo >= 0.0 && lo <= hi,
            "iter {iter}: invalid bootstrap CI ({lo}, {hi})"
        );

        // 4. Full 2000-resample compare_samples on 100 diverse cases
        if iter < 100 {
            let min_speedup = match iter % 5 {
                0 => f64::NAN,
                1 => -1.0,
                2 => 0.5,
                3 => 1.05,
                _ => 1.25,
            };
            let alpha = match iter % 4 {
                0 => f64::NAN,
                1 => 0.0,
                2 => 0.01,
                _ => 0.05,
            };
            let cmp = compare_samples(&a, &b, min_speedup, alpha);
            assert!(cmp.speedup_median.is_finite());
            assert!(cmp.paired_ratio_median.is_finite());
            assert!(cmp.ci95_low.is_finite() && cmp.ci95_high.is_finite());
            assert!(cmp.ci95_low <= cmp.ci95_high);
            assert!(cmp.mann_whitney_p.is_finite() && (0.0..=1.0).contains(&cmp.mann_whitney_p));
            if cmp.verdict == BenchVerdict::Faster {
                assert!(cmp.ci95_low > 1.0);
            }
            if cmp.verdict == BenchVerdict::Slower {
                assert!(cmp.ci95_high < 1.0);
            }
        }
    }
}

#[test]
fn fuzz_profiler_heaptrack_and_stack_parsers_over_2500_mutated_inputs() {
    let mut rng = Rng::new(0xA11C_E55E_D00D_4242);
    let cwd = Path::new("/tmp/oa_fuzz_cwd");

    const SEEDS: &[&str] = &[
        "  42.50%\tapp\t[.] hot_loop\t/tmp/oa_fuzz_cwd/src/lib.rs:42\n  12.1%\tlibc.so.6\t[.] memcpy\t??:0\n",
        "  NaN%\tapp\t[.] nan_fn\tsrc/a.rs:1\n  inf%\tapp\t[.] inf_fn\tsrc/b.rs:99999999999999999999\n",
        "  38.10%  app  app  [.] compute_sum\n  # comment line\n  5.0% a b [k] sym\n",
        "  55.0%\t12\t1200\tapp\t[.] alloc_buf\t/tmp/oa_fuzz_cwd/src/buf.rs:17\t1.2\n",
        "struct Node {\n    int a;\n    /* XXX 4 bytes hole, try to pack */\n    long b;\n    /* size: 24, cachelines: 1, members: 2 */\n    /* sum members: 12, holes: 1, sum holes: 4 */\n};\n",
        "{\"nodes\":[{\"id\":1,\"callFrame\":{\"functionName\":\"root\",\"url\":\"\",\"lineNumber\":0},\"children\":[2]},{\"id\":2,\"callFrame\":{\"functionName\":\"hot\",\"url\":\"/tmp/oa_fuzz_cwd/app.js\",\"lineNumber\":9},\"children\":[1]}],\"samples\":[2,2,1],\"timeDeltas\":[1000,-50,2000]}",
        "{\"head\":{\"callFrame\":{\"functionName\":\"(root)\",\"url\":\"\",\"lineNumber\":0},\"selfSize\":0,\"children\":[{\"callFrame\":{\"functionName\":\"alloc\",\"url\":\"/tmp/oa_fuzz_cwd/app.js\",\"lineNumber\":3},\"selfSize\":65536,\"children\":[]}]},\"samples\":[]}",
        "Showing nodes accounting for 120ms, 100% of 120ms total\n      flat  flat%   sum%        cum   cum%   \n     80ms 66.67% 66.67%      120ms   100%  main.work /tmp/oa_fuzz_cwd/main.go:12\n",
        "Showing nodes accounting for 1024kB, 100% of 1024kB total\n      flat  flat%   sum%        cum   cum%   \n    512kB 50.00% 50.00%     1024kB   100%  main.alloc\n",
        "Call graph:\n    100 Thread_1\n      100 start\n        80 hot_fn  (in app) + 12\nSort by top of stack, same collapsed (when >= 5):\n        hot_fn  (in app)        80\n        libc_fn  (in libSystem.B.dylib)        20\n",
        "SUMMARY\t/tmp/oa_fuzz_cwd/app\t65536\t262144\t128\t1024\nSITE\t32768\t131072\t64\t/tmp/oa_fuzz_cwd/app\t0x1000\t0x100\thot_alloc\tlibc.so.6\t0x2000\t0x200\tmalloc\n",
        "hot_fn at /tmp/oa_fuzz_cwd/src/main.c:42 (discriminator 3)\n",
    ];

    const MUT_CHARS: &[char] = &[
        '\t', '\n', '\r', ' ', '%', ':', '.', '/', '\\', '{', '}', '[', ']', '"', ',', '-', '0',
        '9', 'a', 'N', 'n', 'i', 'f', '#', '(', ')', '+', '?', '\0', 'λ',
    ];

    for iter in 0..2600usize {
        let base = rng.pick(SEEDS);
        let mut mutated = String::from(base);

        // Apply 1..=5 random mutations (truncate, splice, inject delimiters/bytes).
        let ops = 1 + rng.next_usize(5);
        for _ in 0..ops {
            match rng.next_usize(4) {
                0 => {
                    // Truncate at a valid char boundary
                    let char_count = mutated.chars().count();
                    if char_count > 1 {
                        let cut = rng.next_usize(char_count);
                        mutated = mutated.chars().take(cut).collect();
                    }
                }
                1 => {
                    // Append mutated fragment
                    let frag_len = 1 + rng.next_usize(24);
                    for _ in 0..frag_len {
                        mutated.push(rng.pick(MUT_CHARS));
                    }
                }
                2 => {
                    // Combine two seeds
                    mutated.push('\n');
                    mutated.push_str(rng.pick(SEEDS));
                }
                _ => {
                    // Prefix with random garbage
                    let mut pfx = String::new();
                    for _ in 0..rng.next_usize(12) {
                        pfx.push(rng.pick(MUT_CHARS));
                    }
                    pfx.push_str(&mutated);
                    mutated = pfx;
                }
            }
        }

        let top_k = 1 + rng.next_usize(12);
        let wall_ms = gen_adversarial_float(&mut rng);

        match iter % 10 {
            0 => {
                let hs = parse_perf_report_srcline(&mutated, wall_ms, cwd, top_k);
                assert!(hs.len() <= top_k);
            }
            1 => {
                let (_, sites) = parse_perf_page_faults(&mutated, cwd, top_k);
                assert!(sites.len() <= top_k);
            }
            2 => {
                let st = parse_pahole_packable(&mutated, top_k);
                assert!(st.len() <= top_k);
            }
            3 => {
                if let Ok(rep) = parse_v8_cpuprofile(&mutated, wall_ms, cwd, top_k) {
                    assert!(rep.hotspots.len() <= top_k);
                }
            }
            4 => {
                let _ = parse_v8_heapprofile(&mutated, cwd, top_k);
            }
            5 => {
                if let Ok(rep) = parse_go_pprof_top(&mutated, wall_ms, cwd, top_k) {
                    assert!(rep.hotspots.len() <= top_k);
                }
            }
            6 => {
                let _ = parse_go_pprof_mem_top(&mutated, cwd, top_k);
            }
            7 => {
                if let Ok(rep) = parse_macos_sample(&mutated, wall_ms, top_k) {
                    assert!(rep.hotspots.len() <= top_k);
                }
            }
            8 => {
                let _ = parse_heaptrack_tsv(&mutated);
            }
            _ => {
                let _ = parse_addr2line_line(&mutated, cwd, cwd);
            }
        }
    }
}

#[test]
fn fuzz_html_svg_csv_sarif_escaping_and_nonfinite_safety_over_1200_cases() {
    let mut rng = Rng::new(0xD00D_F00D_1234_5678);

    // 1. 1,200 adversarial strings for HTML escaping and RFC 4180 CSV round-trip
    for iter in 0..1200usize {
        let s = gen_adversarial_string(&mut rng, 4);

        let html_esc = escape_html(&s);
        assert!(
            !html_esc.contains('<')
                && !html_esc.contains('>')
                && !html_esc.contains('"')
                && !html_esc.contains('\''),
            "iter {iter}: raw HTML char leaked in {html_esc:?}"
        );

        let csv_esc = escape_csv_field(&s);
        let decoded = parse_rfc4180_single_field(&csv_esc)
            .unwrap_or_else(|e| panic!("iter {iter}: RFC 4180 violation: {e}"));
        assert_eq!(
            decoded, s,
            "iter {iter}: CSV round-trip mismatch for {s:?} -> {csv_esc:?}"
        );
    }

    // 2. 120 full end-to-end renders across HTML, SVG, CSV, and SARIF with adversarial strings + non-finite floats
    for iter in 0..120usize {
        let adv_a = gen_adversarial_string(&mut rng, 2);
        let adv_b = gen_adversarial_string(&mut rng, 2);
        let theme = if iter % 2 == 0 {
            SvgTheme::Dark
        } else {
            SvgTheme::Light
        };
        let metric = match iter % 3 {
            0 => MetricTarget::Wall,
            1 => MetricTarget::Rss,
            _ => MetricTarget::Pareto,
        };
        let f1 = gen_adversarial_float(&mut rng);
        let f2 = gen_adversarial_float(&mut rng);
        let f3 = gen_adversarial_float(&mut rng);
        let f4 = gen_adversarial_float(&mut rng);

        let summary_a = SampleSummary {
            count: 5,
            min_ms: f1,
            median_ms: f2,
            mean_ms: f3,
            p95_ms: f4,
            max_ms: f1,
            mad_ms: f2,
            iqr_ms: f3,
            cv_pct: f4,
        };
        let summary_b = SampleSummary {
            count: 5,
            min_ms: f4,
            median_ms: f3,
            mean_ms: f2,
            p95_ms: f1,
            max_ms: f4,
            mad_ms: f3,
            iqr_ms: f2,
            cv_pct: f1,
        };
        let cmp = CompareResult {
            cmd_a: adv_a.clone(),
            cmd_b: adv_b.clone(),
            bench_cmd: Some(adv_a.clone()),
            metric,
            verdict: match iter % 3 {
                0 => BenchVerdict::Faster,
                1 => BenchVerdict::Slower,
                _ => BenchVerdict::Noise,
            },
            reason: Some(adv_b.clone()),
            stats: ComparisonStats {
                baseline: summary_a.clone(),
                candidate: summary_b.clone(),
                speedup_median: f1,
                paired_ratio_median: f2,
                ci95_low: f3,
                ci95_high: f4,
                mann_whitney_p: f1,
                verdict: BenchVerdict::Slower,
                reason: adv_b.clone(),
            },
            secondary_stats: None,
            peak_rss_a_kb: Some(4096),
            peak_rss_b_kb: Some(8192),
            heap_diff: None,
            stdout_sha256_a: adv_a.clone(),
            stdout_sha256_b: adv_b.clone(),
            outputs_identical: iter % 2 == 0,
            pair_samples: vec![ComparePairSample {
                pair: 1,
                order: "AB".to_string(),
                value_a: f1,
                value_b: f2,
                ratio: f3,
            }],
            warnings: vec![adv_a.clone()],
            env_warnings: vec![adv_b.clone()],
        };

        let cmp_svg = render_compare_svg(&cmp, theme);
        let cmp_html = render_compare_html(&cmp, theme);
        let cmp_sarif = render_compare_sarif(&cmp);

        assert!(cmp_svg.starts_with("<svg ") && cmp_svg.ends_with("</svg>\n"));
        assert!(!cmp_svg.contains("<script>"));
        assert!(!cmp_html.contains("<script>"));
        assert!(
            !cmp_html.contains("NaN ms")
                && !cmp_html.contains("inf ms")
                && !cmp_html.contains("infx")
        );
        let sarif_json: serde_json::Value =
            serde_json::from_str(&cmp_sarif).expect("valid compare SARIF JSON");
        assert_eq!(sarif_json["version"], "2.1.0");

        let mat = CompareMatrixResult {
            bench_cmd: Some(adv_a.clone()),
            metric,
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: adv_b.clone(),
                logical_cpus: 4,
            },
            baseline_label: adv_a.clone(),
            baseline_stdout_sha256: "0123456789abcdef".to_string(),
            rounds: 3,
            warmup: 1,
            all_outputs_identical: iter % 2 == 0,
            fastest_label: adv_b.clone(),
            candidates: vec![
                MatrixCandidateResult {
                    index: 0,
                    rank: 1,
                    label: adv_a.clone(),
                    is_baseline: true,
                    verdict: BenchVerdict::Noise,
                    reason: Some(adv_a.clone()),
                    summary: summary_a.clone(),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: f1,
                    ci95_low: f2,
                    ci95_high: f3,
                    mann_whitney_p: f4,
                    median_wall_ms: f1,
                    peak_rss_kb: Some(4096),
                    rss_delta_pct: Some(f2),
                    stdout_sha256: "0123456789abcdef".to_string(),
                    matches_baseline_output: true,
                },
                MatrixCandidateResult {
                    index: 1,
                    rank: 2,
                    label: adv_b.clone(),
                    is_baseline: false,
                    verdict: BenchVerdict::Slower,
                    reason: Some(adv_b.clone()),
                    summary: summary_b.clone(),
                    vs_baseline: None,
                    secondary_vs_baseline: None,
                    speedup_vs_baseline: f2,
                    ci95_low: f3,
                    ci95_high: f4,
                    mann_whitney_p: f1,
                    median_wall_ms: f2,
                    peak_rss_kb: Some(8192),
                    rss_delta_pct: Some(f3),
                    stdout_sha256: "fedcba9876543210".to_string(),
                    matches_baseline_output: iter % 2 == 0,
                },
            ],
            round_samples: vec![MatrixRoundSample {
                round: 1,
                order: vec![0, 1],
                values: vec![f1, f2],
            }],
            warnings: vec![adv_b.clone()],
            env_warnings: vec![adv_a.clone()],
        };
        let mat_svg = render_matrix_svg(&mat, theme);
        let mat_html = render_matrix_html(&mat, theme);
        let mat_sarif = render_matrix_sarif(&mat);
        let mat_sum_csv = render_matrix_summary_csv(&mat);
        assert!(mat_svg.starts_with("<svg ") && mat_svg.ends_with("</svg>\n"));
        assert!(!mat_svg.contains("<script>"));
        assert!(!mat_html.contains("<script>"));
        assert!(mat_sum_csv.starts_with(
            "rank,label,command,median_ms,p95_ms,iqr_ms,cv_pct,peak_rss_kib,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,verdict,rss_delta_pct,outputs_identical\n"
        ));
        assert!(
            !mat_sum_csv.contains(",NaN,")
                && !mat_sum_csv.contains(",inf,")
                && !mat_sum_csv.contains(",-inf,")
        );
        let mat_sarif_json: serde_json::Value =
            serde_json::from_str(&mat_sarif).expect("valid matrix SARIF JSON");
        assert_eq!(mat_sarif_json["version"], "2.1.0");

        let config = SessionConfig {
            version: "0.11.0".to_string(),
            created_at_unix: 0,
            host: mat.host.clone(),
            bench_cmd: adv_a.clone(),
            test_cmd: Some(adv_b.clone()),
            build_cmd: None,
            prepare_cmd: None,
            cleanup_cmd: None,
            profile_cmd: adv_a.clone(),
            metric,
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
            best_commit: "2222".to_string(),
            best_median_ms: f2,
            best_peak_rss_kb: Some(4096),
            best_cumulative_gain: Some(f3),
            pre_session_ref: None,
        };
        let baseline = BaselineRecord {
            commit: "1111".to_string(),
            output_snapshot: OutputSnapshot {
                exit_code: 0,
                stdout_sha256: "abcdef0123456789".to_string(),
                stdout_bytes: 4,
                stdout_preview: adv_a.clone(),
                output_file_hashes: BTreeMap::new(),
            },
            timing: summary_a.clone(),
            peak_rss_kb: Some(4096),
            test_passed: Some(true),
        };
        let ledger = LedgerResponse {
            repo_root: "/tmp/r".to_string(),
            baseline_commit: "1111".to_string(),
            best_commit: "2222".to_string(),
            baseline_median_ms: f1,
            best_median_ms: f2,
            cumulative_speedup: f3,
            total_experiments: 1,
            kept_count: 1,
            reverted_count: 0,
            pareto_frontier_ids: vec![1],
            dead_ends: vec![adv_b.clone()],
            entries: vec![LedgerEntry {
                id: 1,
                timestamp_unix: 0,
                action: "KEPT".to_string(),
                verdict: "KeepRecommended".to_string(),
                hypothesis: adv_a.clone(),
                dead_end: None,
                commit: Some("2222".to_string()),
                changed_files: vec![adv_b.clone()],
                speedup_vs_prev: Some(f1),
                speedup_vs_baseline: Some(f2),
                ci95_low: Some(f3),
                ci95_high: Some(f4),
                mann_whitney_p: Some(f1),
                candidate_median_ms: Some(f2),
                candidate_peak_rss_kb: Some(4096),
                stdout_sha256: Some("abcdef0123456789".to_string()),
            }],
        };

        let sess_svg = render_session_svg(
            &SvgChartData {
                repo_name: adv_a.clone(),
                metric,
                baseline_value: f1,
                best_value: f2,
                cumulative_gain: f3,
                rss_before_kb: Some(4096),
                rss_after_kb: Some(2048),
                sha256_prefix: adv_b.clone(),
                locked_files: 1,
                kept_count: 1,
                reverted_count: 0,
                steps: vec![SvgStep {
                    label: adv_a.clone(),
                    subtitle: adv_b.clone(),
                    value: f2,
                    gain: f3,
                    p_value: Some(f4),
                }],
            },
            theme,
        );
        let sess_html = render_session_html(&adv_a, &config, &baseline, &ledger, 1, theme);
        let sess_csv = render_session_csv(&config, &baseline, &ledger);
        let sess_sarif = render_session_sarif(
            &config,
            &baseline,
            &ledger,
            &[TamperViolation {
                path: adv_b.clone(),
                reason: adv_a.clone(),
            }],
            None,
        );
        assert!(sess_svg.starts_with("<svg ") && sess_svg.ends_with("</svg>\n"));
        assert!(!sess_svg.contains("<script>"));
        assert!(!sess_html.contains("<script>"));
        assert!(sess_csv.starts_with("id,label,commit,"));
        let sess_sarif_json: serde_json::Value =
            serde_json::from_str(&sess_sarif).expect("valid session SARIF JSON");
        assert_eq!(sess_sarif_json["version"], "2.1.0");

        let bstep = BisectStep {
            step: 1,
            commit_index: 0,
            sha: "abcdef123456".to_string(),
            short_sha: "abcdef12".to_string(),
            author: adv_a.clone(),
            date: "2026-11-30T00:00:00Z".to_string(),
            subject: adv_b.clone(),
            outcome: BisectOutcome::Bad,
            reason: adv_a.clone(),
            good_median_ms: f1,
            commit_median_ms: f2,
            wall_delta_pct: f3,
            paired_ratio_median: f4,
            ci95_low: f1,
            ci95_high: f2,
            mann_whitney_p: f3,
            good_peak_rss_kb: Some(4096),
            commit_peak_rss_kb: Some(8192),
            rss_delta_pct: Some(f4),
            stdout_sha256: "0123456789abcdef".to_string(),
            outputs_identical: iter % 2 == 0,
        };
        let bres = BisectResult {
            repo_root: "/tmp/r".to_string(),
            host: mat.host.clone(),
            good_ref: adv_a.clone(),
            good_sha: "11111111".to_string(),
            bad_ref: adv_b.clone(),
            bad_sha: "abcdef123456".to_string(),
            bench_cmd: adv_a.clone(),
            total_commits: 4,
            runs: 5,
            warmup: 1,
            threshold_pct: f1,
            alpha: f2,
            max_rss_regression_pct: Some(f3),
            check_output: true,
            good_stdout_sha256: "0123456789abcdef".to_string(),
            regression_found: true,
            culprit: Some(bstep.clone()),
            steps: vec![bstep],
            summary: adv_b.clone(),
        };
        let b_svg = render_bisect_svg(&bres, theme);
        let b_html = render_bisect_html(&bres, theme);
        assert!(b_svg.starts_with("<svg ") && b_svg.ends_with("</svg>\n"));
        assert!(!b_svg.contains("<script>"));
        assert!(!b_html.contains("<script>"));
    }
}

#[test]
fn fuzz_mcp_jsonrpc_parser_over_1200_malformed_and_nested_payloads() {
    let mut rng = Rng::new(0xC0DE_BABE_9999_0001);

    const TEMPLATES: &[&str] = &[
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unknown_method\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"abc\",\"method\":\"tools/call\",\"params\":{\"name\":\"oa_nonexistent\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"oa_report\",\"arguments\":{\"format\":12345}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"oa_init\",\"arguments\":{\"bench_cmd\":null}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"tools/call\",\"params\":\"bad\"}\n",
        "{not valid json at all\n",
        "Content-Length: 9999999999999999\r\n\r\n{}",
        "Content-Length: -5\r\n\r\n{}",
        "Content-Length: abc\r\n\r\n{}",
        "Content-Length: 10\r\nContent-Length: 20\r\n\r\n{\"jsonrpc\":\"2.0\"}",
        "Content-Length: 50\r\n\r\n{\"truncated\":",
        "Content-Type: application/json\r\n\r\n{}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "[]\n",
        "null\n",
        "42\n",
    ];

    for iter in 0..1200usize {
        let payload: Vec<u8> = match iter % 6 {
            0 => {
                // Direct malformed / edge-case template
                rng.pick(TEMPLATES).as_bytes().to_vec()
            }
            1 => {
                // Deeply nested JSON (depth 20..120)
                let depth = 20 + rng.next_usize(100);
                let mut s = String::from(
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":",
                );
                for _ in 0..depth {
                    s.push('[');
                }
                s.push('1');
                for _ in 0..depth {
                    s.push(']');
                }
                s.push_str("}\n");
                s.into_bytes()
            }
            2 => {
                // Random byte-mutated template (truncated or corrupted)
                let mut bytes = rng.pick(TEMPLATES).as_bytes().to_vec();
                if !bytes.is_empty() {
                    let cut = rng.next_usize(bytes.len());
                    bytes.truncate(cut);
                    if rng.next_usize(2) == 0 {
                        bytes.push(b'\n');
                    }
                }
                bytes
            }
            3 => {
                // Valid Content-Length framing around malformed body
                let body = gen_adversarial_string(&mut rng, 2);
                format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
            }
            4 => {
                // Multi-line mixed garbage + valid ping
                let mut s = gen_adversarial_string(&mut rng, 2).replace('\r', "");
                s.push_str("\n{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n");
                s.into_bytes()
            }
            _ => {
                // Random UTF-8 printable/control noise line
                let len = 1 + rng.next_usize(64);
                let mut bytes = Vec::with_capacity(len + 1);
                for _ in 0..len {
                    bytes.push((32 + rng.next_usize(95)) as u8);
                }
                bytes.push(b'\n');
                bytes
            }
        };

        let mut reader = Cursor::new(payload);
        let mut out = Vec::new();
        // Must never panic; clean Ok(()) or Err(_) are both valid outcomes on malformed framing.
        let _ = serve_rpc(&mut reader, &mut out);

        // If any NDJSON responses were emitted, verify they parse as valid JSON-RPC 2.0 objects.
        if !out.is_empty() {
            let text = String::from_utf8_lossy(&out);
            if !text.starts_with("Content-Length:") {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| {
                        panic!("iter {iter}: invalid JSON-RPC output line {line:?}: {e}")
                    });
                    assert_eq!(v["jsonrpc"], "2.0");
                }
            }
        }
    }
}

#[test]
fn fuzz_bisect_binary_search_invariants_over_1000_random_ranges() {
    let mut rng = Rng::new(0xB15E_C700_0000_7777);

    for iter in 0..1000usize {
        let len = 1 + rng.next_usize(200);
        let commits: Vec<usize> = (0..len).collect();
        let first_bad = if rng.next_usize(10) == 0 {
            None
        } else {
            Some(rng.next_usize(len))
        };
        let max_steps = 1 + (len as f64).log2().ceil() as usize;

        let (found, visited) = binary_search_first_bad(&commits, |idx, &val, step_no| {
            assert_eq!(idx, val);
            assert!(step_no >= 1);
            let outcome = match first_bad {
                Some(fb) if idx >= fb => BisectOutcome::Bad,
                _ => BisectOutcome::Good,
            };
            Ok((outcome, idx))
        })
        .expect("bisect search should succeed");

        assert_eq!(
            found, first_bad,
            "iter {iter}: len={len}, expected {first_bad:?}, got {found:?}"
        );
        if first_bad.is_none() {
            assert_eq!(visited, vec![len - 1]);
        } else {
            assert!(
                visited.len() <= max_steps,
                "iter {iter}: len={len} took {} steps > max {max_steps}",
                visited.len()
            );
            let unique: BTreeSet<usize> = visited.iter().copied().collect();
            assert_eq!(unique.len(), visited.len(), "iter {iter}: duplicate evals");
        }
    }
}

#[test]
fn fuzz_malformed_snapshots_and_trend_renders_over_1500_cases() {
    let mut rng = Rng::new(0x5A95_0700_BEEF_1234);

    // 1. 1,500 malformed, mutated, truncated, and adversarial snapshot payloads must never panic.
    let templates = [
        "",
        "{}",
        "null",
        "[]",
        "{\"schema_version\":0,\"wall_ms\":[1.0]}",
        "{\"schema_version\":999,\"wall_ms\":[1.0]}",
        "{\"schema_version\":1,\"created_at\":\"\",\"created_at_unix\":0,\"label\":\"\",\"command\":\"\",\"host\":{\"os\":\"linux\",\"arch\":\"x86_64\",\"cpu_model\":\"x\",\"logical_cpus\":1},\"wall_ms\":[],\"wall_summary\":{\"count\":0,\"min_ms\":0,\"median_ms\":0,\"mean_ms\":0,\"p95_ms\":0,\"max_ms\":0,\"mad_ms\":0,\"iqr_ms\":0,\"cv_pct\":0}}",
        "{\"schema_version\":1,\"created_at\":\"2026-01-01T00:00:00Z\",\"created_at_unix\":1,\"label\":\"a\",\"command\":\"b\",\"host\":{\"os\":\"linux\",\"arch\":\"x86_64\",\"cpu_model\":\"x\",\"logical_cpus\":1},\"wall_ms\":[-5.0,1.0],\"wall_summary\":{\"count\":2,\"min_ms\":0,\"median_ms\":0,\"mean_ms\":0,\"p95_ms\":0,\"max_ms\":0,\"mad_ms\":0,\"iqr_ms\":0,\"cv_pct\":0}}",
        "{\"schema_version\":1,\"created_at\":\"2026-01-01T00:00:00Z\",\"created_at_unix\":1,\"label\":\"ok\",\"command\":\"echo\",\"host\":{\"os\":\"linux\",\"arch\":\"x86_64\",\"cpu_model\":\"x\",\"logical_cpus\":1},\"wall_ms\":[10.0,11.0,9.5],\"wall_summary\":{\"count\":3,\"min_ms\":9.5,\"median_ms\":10.0,\"mean_ms\":10.1,\"p95_ms\":11.0,\"max_ms\":11.0,\"mad_ms\":0.5,\"iqr_ms\":0.75,\"cv_pct\":5.0}}",
    ];

    for iter in 0..1500usize {
        let base = templates[iter % templates.len()];
        let payload = match iter % 6 {
            0 => base.to_string(),
            1 => {
                // Random truncation at a valid char boundary
                let chars: Vec<char> = base.chars().collect();
                let cut = if chars.is_empty() {
                    0
                } else {
                    rng.next_usize(chars.len() + 1)
                };
                chars[..cut].iter().collect()
            }
            2 => gen_adversarial_string(&mut rng, 4),
            3 => format!(
                "{{\"schema_version\":{},\"created_at\":{:?},\"created_at_unix\":{},\"label\":{:?},\"command\":{:?},\"host\":{{\"os\":\"linux\",\"arch\":\"x86_64\",\"cpu_model\":\"cpu\",\"logical_cpus\":4}},\"wall_ms\":[{},{}],\"wall_summary\":{{\"count\":0,\"min_ms\":0,\"median_ms\":0,\"mean_ms\":0,\"p95_ms\":0,\"max_ms\":0,\"mad_ms\":0,\"iqr_ms\":0,\"cv_pct\":0}}}}",
                rng.next_usize(4),
                gen_adversarial_string(&mut rng, 1),
                rng.next_u64() % 2_000_000_000,
                gen_adversarial_string(&mut rng, 1),
                gen_adversarial_string(&mut rng, 1),
                if iter % 12 == 3 { -1.0 } else { (rng.next_usize(500) as f64) * 0.25 },
                (rng.next_usize(500) as f64) * 0.25,
            ),
            4 => format!("{base}{}", gen_adversarial_string(&mut rng, 2)),
            _ => base.replace('1', &rng.next_usize(1000).to_string()),
        };

        if let Ok(snap) = parse_snapshot_str(&payload, Some("fallback")) {
            assert_eq!(snap.schema_version, SNAPSHOT_SCHEMA_VERSION);
            assert!(!snap.wall_ms.is_empty());
            assert!(snap.wall_ms.iter().all(|v| v.is_finite() && *v >= 0.0));
            assert!(snap.wall_summary.median_ms.is_finite());
            assert!(!snap.label.trim().is_empty());
        }
    }

    // 2. 100 adversarial TrendReport renders across HTML, SVG sparkline, Markdown, CSV, and text.
    for iter in 0..100usize {
        let adv_a = gen_adversarial_string(&mut rng, 2);
        let adv_b = gen_adversarial_string(&mut rng, 2);
        let f1 = gen_adversarial_float(&mut rng);
        let f2 = gen_adversarial_float(&mut rng);
        let theme = if iter % 2 == 0 {
            SvgTheme::Dark
        } else {
            SvgTheme::Light
        };
        let rep = TrendReport {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            sort: TrendSort::Time,
            metric: MetricTarget::Pareto,
            threshold_pct: f1,
            alpha: f2,
            snapshot_count: 2,
            baseline_label: adv_a.clone(),
            latest_label: adv_b.clone(),
            latest_vs_baseline_wall_pct: f1,
            latest_vs_baseline_rss_pct: Some(f2),
            regression_count: usize::from(iter % 2 == 0),
            regressed: iter % 2 == 0,
            points: vec![
                TrendPoint {
                    index: 1,
                    source_path: adv_a.clone(),
                    label: adv_a.clone(),
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                    created_at_unix: 100,
                    command: adv_a.clone(),
                    git_sha: Some(adv_a.clone()),
                    host_summary: adv_b.clone(),
                    sample_count: 5,
                    wall_median_ms: f1,
                    wall_p95_ms: f2,
                    wall_iqr_ms: f1,
                    wall_delta_vs_base_pct: 0.0,
                    wall_delta_vs_prev_pct: 0.0,
                    speedup_vs_base: 1.0,
                    speedup_vs_prev: 1.0,
                    ci95_low_vs_base: 1.0,
                    ci95_high_vs_base: 1.0,
                    p_vs_base: 1.0,
                    verdict_vs_base: BenchVerdict::Noise,
                    ci95_low_vs_prev: 1.0,
                    ci95_high_vs_prev: 1.0,
                    p_vs_prev: 1.0,
                    verdict_vs_prev: BenchVerdict::Noise,
                    peak_rss_median_kib: Some(4096),
                    rss_delta_vs_base_pct: Some(0.0),
                    rss_delta_vs_prev_pct: Some(0.0),
                    output_matches_baseline: Some(true),
                    regressed: false,
                    regression_reasons: Vec::new(),
                },
                TrendPoint {
                    index: 2,
                    source_path: adv_b.clone(),
                    label: adv_b.clone(),
                    created_at: "2026-01-02T00:00:00Z".to_string(),
                    created_at_unix: 200,
                    command: adv_b.clone(),
                    git_sha: None,
                    host_summary: adv_a.clone(),
                    sample_count: 5,
                    wall_median_ms: f2,
                    wall_p95_ms: f1,
                    wall_iqr_ms: f2,
                    wall_delta_vs_base_pct: f1,
                    wall_delta_vs_prev_pct: f2,
                    speedup_vs_base: f1,
                    speedup_vs_prev: f2,
                    ci95_low_vs_base: f1,
                    ci95_high_vs_base: f2,
                    p_vs_base: f1,
                    verdict_vs_base: BenchVerdict::Slower,
                    ci95_low_vs_prev: f2,
                    ci95_high_vs_prev: f1,
                    p_vs_prev: f2,
                    verdict_vs_prev: BenchVerdict::Slower,
                    peak_rss_median_kib: Some(8192),
                    rss_delta_vs_base_pct: Some(f1),
                    rss_delta_vs_prev_pct: Some(f2),
                    output_matches_baseline: Some(false),
                    regressed: iter % 2 == 0,
                    regression_reasons: vec![adv_b.clone()],
                },
            ],
            warnings: vec![adv_a.clone()],
        };

        let svg = render_trend_sparkline_svg(&rep, theme);
        let html = render_trend_html(&rep, theme);
        let md = render_trend_markdown(&rep);
        let csv = render_trend_csv(&rep);
        let txt = render_trend_text(&rep);
        let sarif = oa::trend::render_trend_sarif(&rep);
        let junit = oa::junit::render_trend_junit(&rep);

        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>\n"));
        assert!(!svg.contains("<script>"));
        assert!(html.starts_with("<!DOCTYPE html>") && !html.contains("<script>"));
        assert!(!html.contains("NaN ms") && !html.contains("inf ms"));
        assert!(md.starts_with("# oa Performance Trend Report"));
        assert!(csv.starts_with("index,label,created_at,"));
        assert!(txt.starts_with("oa trend:"));
        let sarif_val: serde_json::Value =
            serde_json::from_str(&sarif).expect("valid trend SARIF JSON");
        assert_eq!(sarif_val["version"], "2.1.0");
        assert!(junit.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(junit.ends_with("</testsuites>\n"));
        assert!(!junit.contains("<script>"));
        assert!(junit.chars().all(|c| matches!(
            c as u32,
            0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
        )));

        // Also fuzz offline `compare_snapshots` + text/HTML/SARIF/JUnit/CSV renders on adversarial snapshots.
        let s1 = BenchmarkSnapshot::from_samples(
            adv_a.clone(),
            adv_b.clone(),
            None,
            HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: adv_a.clone(),
                logical_cpus: 4,
            },
            vec![10.0, 10.2, 9.8, 10.1, 9.9],
            vec![4096, 4100, 4092, 4096, 4096],
            Some("a".repeat(64)),
        )
        .unwrap();
        let s2 = BenchmarkSnapshot::from_samples(
            adv_b.clone(),
            adv_a.clone(),
            None,
            HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: adv_b.clone(),
                logical_cpus: 4,
            },
            vec![14.0, 14.3, 13.7, 14.1, 13.9],
            vec![5120, 5130, 5110, 5120, 5120],
            Some("a".repeat(64)),
        )
        .unwrap();
        let diff_res = compare_snapshots(
            &s1,
            &s2,
            MetricTarget::Pareto,
            Some(1.05),
            Some(1.05),
            1.03,
            0.05,
            true,
        )
        .expect("valid compare_snapshots");
        let diff_txt = render_snapshot_diff_text(&diff_res);
        let diff_html = render_compare_html(&diff_res, theme);
        let diff_junit = oa::junit::render_compare_junit(&diff_res);
        assert!(diff_txt.starts_with("Verdict : "));
        assert!(diff_html.starts_with("<!DOCTYPE html>") && !diff_html.contains("<script>"));
        assert!(diff_junit.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(!diff_junit.contains("<script>"));

        let info_sort = match iter % 5 {
            0 => SnapshotInfoSort::None,
            1 => SnapshotInfoSort::Name,
            2 => SnapshotInfoSort::Median,
            3 => SnapshotInfoSort::Rss,
            _ => SnapshotInfoSort::Timestamp,
        };
        let info_rep =
            build_snapshot_info_report(vec![(adv_a.clone(), s1), (adv_b.clone(), s2)], info_sort)
                .expect("valid build_snapshot_info_report");
        let info_txt = render_snapshot_info_text(&info_rep);
        let info_md = render_snapshot_info_markdown(&info_rep);
        let info_csv = render_snapshot_info_csv(&info_rep);
        assert!(info_txt.starts_with("oa snapshot-info"));
        assert!(info_md.starts_with("### oa Snapshot Info"));
        assert!(info_csv.starts_with("label,path,command,runs,sample_count,"));
        assert!(
            !info_csv.contains(",NaN,")
                && !info_csv.contains(",inf,")
                && !info_csv.contains(",-inf,")
        );
    }
}

#[test]
fn fuzz_profile_diff_and_env_audit_over_1500_cases() {
    let mut rng = Rng::new(0xD1FF_A0D1_7777_4242);

    // 1. 1,000 malformed, truncated, and adversarial folded-stack & JSON profile payloads.
    let templates = [
        "",
        "# comment only\n",
        "main;parse;lex 42\nmain;parse;parse 10\n",
        "a;b;c 0\n",
        "a;b -12\n",
        "a;b NaN\n",
        "a;b inf\n",
        "missing_count_token\n",
        "{}",
        "{\"report\":{}}",
        "{\"profiler\":\"p\",\"wall_ms\":100.0,\"user_ms\":null,\"sys_ms\":null,\"peak_rss_kb\":null,\"peak_alloc_kb\":null,\"bottleneck_class\":\"CPU\",\"diagnosis\":\"d\",\"counters\":null,\"hotspots\":[{\"function\":\"f\",\"file\":\"a.rs\",\"line\":1,\"self_ms\":50.0,\"cum_ms\":60.0,\"self_pct\":50.0,\"cum_pct\":60.0,\"calls\":1,\"in_project\":true,\"snippet\":null}],\"alloc_sites\":[],\"notes\":[]}",
    ];

    for iter in 0..1000usize {
        let base = templates[iter % templates.len()];
        let payload = match iter % 5 {
            0 => base.to_string(),
            1 => {
                let chars: Vec<char> = base.chars().collect();
                let cut = if chars.is_empty() {
                    0
                } else {
                    rng.next_usize(chars.len() + 1)
                };
                chars[..cut].iter().collect()
            }
            2 => gen_adversarial_string(&mut rng, 3),
            3 => format!(
                "{};{};{} {}\n",
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
                if iter % 10 == 0 {
                    "-5".to_string()
                } else {
                    format!("{}", rng.next_usize(10_000) + 1)
                }
            ),
            _ => format!("{base}\n{}", gen_adversarial_string(&mut rng, 2)),
        };

        if let Ok(parsed) = parse_profile_artifact_str(&payload, "fuzz.prof") {
            assert!(parsed.total_samples.is_finite() && parsed.total_samples >= 0.0);
            for m in parsed.functions.values() {
                assert!(m.self_samples.is_finite() && m.self_samples >= 0.0);
                assert!(m.inclusive_samples.is_finite() && m.inclusive_samples >= 0.0);
            }
        }
    }

    // 2. 250 adversarial profile-diff comparisons and renders across HTML/SVG/MD/text.
    for iter in 0..250usize {
        let fn_a = format!(
            "fn_a_{}",
            gen_adversarial_string(&mut rng, 1).replace(['\n', '\r', ';'], "_")
        );
        let fn_b = format!(
            "fn_b_{}",
            gen_adversarial_string(&mut rng, 1).replace(['\n', '\r', ';'], "_")
        );
        let c1 = (rng.next_usize(500) + 1) as f64;
        let c2 = (rng.next_usize(500) + 1) as f64;
        let c3 = (rng.next_usize(500) + 1) as f64;

        let base_raw = format!("root;{fn_a} {c1}\nroot;{fn_a};{fn_a} {c2}\n");
        let cand_raw = format!("root;{fn_a} {c2}\nroot;{fn_b} {c3}\n");

        let base = parse_profile_artifact_str(&base_raw, "base.folded").expect("valid base");
        let cand = parse_profile_artifact_str(&cand_raw, "cand.folded").expect("valid cand");
        let inclusive = iter % 2 == 1;
        let min_delta = if iter % 3 == 0 { 0.0 } else { 0.5 };
        let theme = if iter % 2 == 0 {
            SvgTheme::Dark
        } else {
            SvgTheme::Light
        };

        let rep = compare_parsed_profiles(&base, &cand, 10, min_delta, inclusive)
            .expect("valid profile diff");
        for e in &rep.entries {
            assert!(e.base_pct.is_finite() && (0.0..=100.0).contains(&e.base_pct));
            assert!(e.cand_pct.is_finite() && (0.0..=100.0).contains(&e.cand_pct));
            assert!(e.delta_pp.is_finite() && (-100.0..=100.0).contains(&e.delta_pp));
        }

        let txt = render_profile_diff_text(&rep);
        let md = render_profile_diff_markdown(&rep);
        let csv = render_profile_diff_csv(&rep);
        let svg = render_profile_hotspot_diff_svg(&rep, theme);
        let html = render_profile_diff_html(&rep, theme);

        assert!(txt.starts_with("oa profile-diff"));
        assert!(md.starts_with("### oa profile-diff"));
        assert!(csv.starts_with(
            "frame,baseline_pct,candidate_pct,delta_pct,baseline_samples,candidate_samples,status\n"
        ));
        assert!(!csv.contains(",NaN,") && !csv.contains(",inf,") && !csv.contains(",-inf,"));
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>\n"));
        assert!(!svg.contains("<script>"));
        assert!(html.starts_with("<!DOCTYPE html>") && !html.contains("<script>"));
        assert!(!html.contains("NaNpp") && !html.contains("infpp"));
    }

    // 3. 250 randomized & malformed EnvAuditInputs must never panic and preserve stable == warnings.is_empty().
    let gov_choices = [
        "performance",
        "powersave",
        "schedutil",
        "ondemand",
        "",
        "  ",
    ];
    let turbo_choices = [Some("0"), Some("1"), Some("bad"), None];
    for iter in 0..250usize {
        let gov_count = rng.next_usize(5);
        let cpu_governors = (0..gov_count)
            .map(|_| rng.pick(&gov_choices).to_string())
            .collect();
        let inputs = EnvAuditInputs {
            logical_cpus: rng.next_usize(17),
            cpu_governors,
            intel_no_turbo: rng.pick(&turbo_choices).map(ToString::to_string),
            cpufreq_boost: rng.pick(&turbo_choices).map(ToString::to_string),
            proc_loadavg: match iter % 4 {
                0 => Some(format!(
                    "{:.2} 0.50 0.25 1/100 10",
                    rng.next_usize(30) as f64 * 0.5
                )),
                1 => Some(gen_adversarial_string(&mut rng, 1)),
                2 => Some("NaN inf -1.0".to_string()),
                _ => None,
            },
            proc_meminfo: match iter % 4 {
                0 => Some(format!(
                    "MemTotal: {} kB\nMemAvailable: {} kB\n",
                    (rng.next_usize(32) + 1) * 1_048_576,
                    rng.next_usize(8_000_000)
                )),
                1 => Some(gen_adversarial_string(&mut rng, 2)),
                2 => Some("MemTotal: 0 kB\nMemFree: 100 kB\n".to_string()),
                _ => None,
            },
            proc_cpuinfo: if iter % 3 == 0 {
                Some(format!(
                    "flags : fpu {}",
                    if iter % 2 == 0 { "hypervisor" } else { "avx2" }
                ))
            } else {
                Some(gen_adversarial_string(&mut rng, 1))
            },
            dmi_hint: if iter % 3 == 0 {
                Some(gen_adversarial_string(&mut rng, 1))
            } else {
                Some("QEMU Virtual".to_string())
            },
            ci_env: if iter % 4 == 0 {
                Some("GITHUB_ACTIONS".to_string())
            } else {
                None
            },
            in_container: iter % 5 == 0,
        };
        let audit = evaluate_env_audit(&inputs);
        assert_eq!(audit.stable, audit.warnings.is_empty());
    }
}

#[test]
fn fuzz_suite_toml_and_renders_over_1500_cases() {
    let mut rng = Rng::new(0x5017_E703_9999_BEEF);

    // 1. 1,500 malformed, truncated, mutated, and adversarial oa.toml inputs must never panic.
    let templates = [
        "",
        "[defaults]\nruns = 5\n",
        "[[bench]]\nname = \"a\"\nbaseline = \"echo 1\"\ncandidate = \"echo 1\"\n",
        "[defaults]\nenv = { A = \"1\", B = '2' }\n[[bench]]\nname = \"x\"\nbaseline = \"a\"\ncandidate = \"b\"\ntags = [\"t1\", \"t2\"]\n",
        "[[bench]]\nname = \"unclosed\nbaseline = \"a\"\n",
        "[defaults]\nruns = 999999999999999999999999999\n",
        "[defaults]\nalpha = NaN\nthreshold = inf\n",
        "[unknown.section]\nkey = [1, 2, 3\n",
        "[[bench]]\nname = \"dup\"\nbaseline = \"a\"\ncandidate = \"b\"\n[[bench]]\nname = \"dup\"\nbaseline = \"a\"\ncandidate = \"b\"\n",
        "[[bench]]\nname = \"deep\"\nenv = { a = { b = { c = { d = { e = { f = { g = { h = { i = \"x\" } } } } } } } } }\n",
    ];

    for iter in 0..1500usize {
        let base = templates[iter % templates.len()];
        let payload = match iter % 6 {
            0 => base.to_string(),
            1 => {
                let chars: Vec<char> = base.chars().collect();
                let cut = if chars.is_empty() {
                    0
                } else {
                    rng.next_usize(chars.len() + 1)
                };
                chars[..cut].iter().collect()
            }
            2 => gen_adversarial_string(&mut rng, 4),
            3 => format!(
                "[defaults]\nruns = {}\nthreshold = {}\nalpha = {}\n[[bench]]\nname = {:?}\nbaseline = {:?}\ncandidate = {:?}\n",
                rng.next_usize(20),
                if iter % 7 == 0 { "-2.0".to_string() } else { format!("{}.5", rng.next_usize(50)) },
                if iter % 5 == 0 { "0.0".to_string() } else { "0.05".to_string() },
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
                gen_adversarial_string(&mut rng, 1).replace(['\n', '\r'], "_"),
            ),
            4 => format!("{base}\n{}", gen_adversarial_string(&mut rng, 2)),
            _ => base.replace('"', "'"),
        };

        if let Ok(cfg) = parse_suite_toml(&payload) {
            assert!(!cfg.benches.is_empty());
            assert!(cfg.defaults.runs >= 3);
            assert!(cfg.defaults.threshold.is_finite() && cfg.defaults.threshold >= 0.0);
            assert!(
                cfg.defaults.alpha.is_finite()
                    && cfg.defaults.alpha > 0.0
                    && cfg.defaults.alpha < 1.0
            );
            let mut names = BTreeSet::new();
            for b in &cfg.benches {
                assert!(!b.name.trim().is_empty());
                assert!(names.insert(b.name.clone()));
                assert!(b.baseline.is_some() ^ b.baseline_snapshot.is_some());
            }
        }
    }

    // 2. 100 adversarial SuiteReport renders across text, Markdown, SVG, HTML, and SARIF 2.1.0.
    for iter in 0..100usize {
        let adv_a = gen_adversarial_string(&mut rng, 2);
        let adv_b = gen_adversarial_string(&mut rng, 2);
        let f1 = gen_adversarial_float(&mut rng);
        let f2 = gen_adversarial_float(&mut rng);
        let theme = if iter % 2 == 0 {
            SvgTheme::Dark
        } else {
            SvgTheme::Light
        };
        let rep = SuiteReport {
            config_path: adv_a.clone(),
            host: HostInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu_model: adv_b.clone(),
                logical_cpus: 4,
            },
            dry_run: false,
            passed: false,
            total_benches: 1,
            selected_benches: 1,
            executed_benches: 1,
            improved_count: 0,
            passed_count: 0,
            regressed_count: 1,
            budget_exceeded_count: 1,
            output_mismatch_count: 1,
            error_count: 0,
            skipped_count: 0,
            results: vec![SuiteBenchResult {
                name: adv_a.clone(),
                status: SuiteBenchStatus::BudgetExceeded,
                passed: false,
                metric: MetricTarget::Pareto,
                runs: 5,
                warmup: 1,
                threshold: f1,
                alpha: f2,
                check_output: true,
                baseline: Some(adv_a.clone()),
                baseline_snapshot: None,
                candidate: adv_b.clone(),
                tags: vec![adv_b.clone()],
                max_wall_ms: Some(f1),
                max_rss_kib: Some(1024),
                verdict: Some(BenchVerdict::Slower),
                baseline_median_ms: Some(f1),
                candidate_median_ms: Some(f2),
                wall_delta_pct: Some(f1),
                speedup_ratio: Some(f2),
                ci95_low: Some(f1),
                ci95_high: Some(f2),
                mann_whitney_p: Some(f1),
                baseline_peak_rss_kib: Some(2048),
                candidate_peak_rss_kib: Some(4096),
                rss_delta_pct: Some(f2),
                outputs_identical: Some(false),
                stdout_sha256_a: Some(adv_a.clone()),
                stdout_sha256_b: Some(adv_b.clone()),
                wall_regressed: true,
                rss_regressed: true,
                wall_budget_exceeded: true,
                rss_budget_exceeded: true,
                output_mismatch: true,
                failure_reasons: vec![adv_b.clone()],
                warnings: vec![adv_a.clone()],
                snapshot_path: None,
            }],
            filtered_out_benches: vec![adv_b.clone()],
            env_warnings: vec![adv_a.clone()],
        };

        let txt = render_suite_text(&rep);
        let md = render_suite_markdown(&rep);
        let csv = render_suite_csv(&rep);
        let sum = summarize_suite(&rep);
        let sum_txt = render_suite_summary_text(&rep);
        let sum_md = render_suite_summary_markdown(&rep);
        let sum_csv = render_suite_summary_csv(&rep);
        let svg = render_suite_svg(&rep, theme);
        let html = render_suite_html(&rep, theme);
        let sarif = render_suite_sarif(&rep);
        let junit = oa::junit::render_suite_junit(&rep);

        assert!(txt.starts_with("oa suite"));
        assert!(md.starts_with("# oa Suite Report"));
        assert!(csv.starts_with("name,status,passed,metric,"));
        assert!(!csv.contains(",NaN,") && !csv.contains(",inf,") && !csv.contains(",-inf,"));
        assert!(sum.geomean_speedup_passing.map_or(true, |v| v.is_finite()));
        assert!(sum.worst_regression_pct.map_or(true, |v| v.is_finite()));
        assert!(sum.max_rss_delta_pct.map_or(true, |v| v.is_finite()));
        assert!(sum_txt.starts_with("oa suite summary"));
        assert!(sum_md.starts_with("### oa Suite Summary"));
        assert!(sum_csv.starts_with("config_path,passed,dry_run,total_benches,"));
        assert!(
            !sum_csv.contains(",NaN,") && !sum_csv.contains(",inf,") && !sum_csv.contains(",-inf,")
        );
        let list_rep = SuiteListReport {
            config_path: adv_a.clone(),
            valid: true,
            total_benches: 1,
            selected_benches: 1,
            benches: vec![SuiteListEntry {
                name: adv_a.clone(),
                baseline: Some(adv_a.clone()),
                baseline_snapshot: None,
                candidate: adv_b.clone(),
                metric: MetricTarget::Pareto,
                runs: 5,
                warmup: 1,
                threshold: f1,
                min_speedup: f2,
                alpha: f1,
                check_output: true,
                verify_equivalence: true,
                fail_on_regression: true,
                max_wall_ms: Some(f1),
                max_rss_kib: Some(1024),
                pin_core: None,
                timeout_secs: None,
                prepare: Some(adv_b.clone()),
                cleanup: None,
                cwd: None,
                tags: vec![adv_b.clone()],
                env: BTreeMap::new(),
            }],
            filtered_out_benches: Vec::new(),
        };
        let list_txt = render_suite_list_text(&list_rep);
        let list_md = render_suite_list_markdown(&list_rep);
        let list_csv = render_suite_list_csv(&list_rep);
        assert!(list_txt.starts_with("oa suite list [VALID]"));
        assert!(list_md.starts_with("### oa Suite Manifest"));
        assert!(list_csv.starts_with("name,baseline,baseline_snapshot,candidate,"));
        assert!(
            !list_csv.contains(",NaN,")
                && !list_csv.contains(",inf,")
                && !list_csv.contains(",-inf,")
        );
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>\n"));
        assert!(!svg.contains("<script>"));
        assert!(html.starts_with("<!DOCTYPE html>") && !html.contains("<script>"));
        assert!(!html.contains("NaN ms") && !html.contains("inf%"));
        let sarif_json: serde_json::Value =
            serde_json::from_str(&sarif).expect("valid suite SARIF JSON");
        assert_eq!(sarif_json["version"], "2.1.0");
        assert!(junit.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(junit.ends_with("</testsuites>\n"));
        assert!(!junit.contains("<script>"));
        assert!(
            !junit.contains("time=\"NaN")
                && !junit.contains("time=\"inf")
                && !junit.contains("value=\"NaN\"")
                && !junit.contains("value=\"inf\"")
                && !junit.contains("value=\"-inf\"")
        );
        assert!(junit.chars().all(|c| matches!(
            c as u32,
            0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
        )));
    }
}
