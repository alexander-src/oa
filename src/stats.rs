use serde::{Deserialize, Serialize};

/// Summary statistics for a series of timing samples (in milliseconds).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleSummary {
    pub count: usize,
    pub min_ms: f64,
    pub median_ms: f64,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub mad_ms: f64,
    pub iqr_ms: f64,
    pub cv_pct: f64,
}

/// Statistical verdict comparing a candidate against a reference baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BenchVerdict {
    Faster,
    Noise,
    Slower,
}

/// Paired interleaved A/B statistical comparison result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonStats {
    pub baseline: SampleSummary,
    pub candidate: SampleSummary,
    pub speedup_median: f64,
    pub paired_ratio_median: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub mann_whitney_p: f64,
    pub verdict: BenchVerdict,
    pub reason: String,
}

pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = idx - lo as f64;
        sorted[lo] * (1.0 - frac) + sorted[hi] * frac
    }
}

/// Computes the exact `p = 0.5` median in-place in O(n) time without heap allocation,
/// matching `percentile_sorted(&sorted, 0.5)` bit-for-bit.
fn median_in_place(buf: &mut [f64]) -> f64 {
    let len = buf.len();
    if len == 0 {
        return 0.0;
    }
    if len == 1 {
        return buf[0];
    }
    let idx = 0.5 * (len - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let (left, hi_val, _) = buf.select_nth_unstable_by(hi, |x, y| x.total_cmp(y));
    if lo == hi {
        *hi_val
    } else {
        let lo_val = left
            .iter()
            .copied()
            .max_by(|x, y| x.total_cmp(y))
            .unwrap_or(*hi_val);
        let frac = idx - lo as f64;
        lo_val * (1.0 - frac) + *hi_val * frac
    }
}

/// Computes two ordered percentiles (`p_lo <= p_hi`) in-place in O(n) time without heap
/// allocation, matching `(percentile_sorted(&sorted, p_lo), percentile_sorted(&sorted, p_hi))`
/// bit-for-bit.
fn percentile_pair_in_place(buf: &mut [f64], p_lo: f64, p_hi: f64) -> (f64, f64) {
    let len = buf.len();
    if len == 0 {
        return (0.0, 0.0);
    }
    if len == 1 {
        return (buf[0], buf[0]);
    }
    let idx_lo = p_lo.clamp(0.0, 1.0) * (len - 1) as f64;
    let lo1 = idx_lo.floor() as usize;
    let hi1 = idx_lo.ceil() as usize;

    let idx_hi = p_hi.clamp(0.0, 1.0) * (len - 1) as f64;
    let lo2 = idx_hi.floor() as usize;
    let hi2 = idx_hi.ceil() as usize;

    let (left2, val_hi2_ref, _) = buf.select_nth_unstable_by(hi2, |x, y| x.total_cmp(y));
    let val_hi2 = *val_hi2_ref;
    let res_hi = if lo2 == hi2 {
        val_hi2
    } else {
        let val_lo2 = left2
            .iter()
            .copied()
            .max_by(|x, y| x.total_cmp(y))
            .unwrap_or(val_hi2);
        let frac2 = idx_hi - lo2 as f64;
        val_lo2 * (1.0 - frac2) + val_hi2 * frac2
    };

    let res_lo = if hi1 == hi2 {
        if lo1 == hi1 {
            val_hi2
        } else {
            let val_lo1 = left2
                .iter()
                .copied()
                .max_by(|x, y| x.total_cmp(y))
                .unwrap_or(val_hi2);
            let frac1 = idx_lo - lo1 as f64;
            val_lo1 * (1.0 - frac1) + val_hi2 * frac1
        }
    } else {
        let (left1, val_hi1_ref, _) = left2.select_nth_unstable_by(hi1, |x, y| x.total_cmp(y));
        let val_hi1 = *val_hi1_ref;
        if lo1 == hi1 {
            val_hi1
        } else {
            let val_lo1 = left1
                .iter()
                .copied()
                .max_by(|x, y| x.total_cmp(y))
                .unwrap_or(val_hi1);
            let frac1 = idx_lo - lo1 as f64;
            val_lo1 * (1.0 - frac1) + val_hi1 * frac1
        }
    };

    (res_lo, res_hi)
}

pub fn summarize(samples: &[f64]) -> SampleSummary {
    let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return SampleSummary {
            count: 0,
            min_ms: 0.0,
            median_ms: 0.0,
            mean_ms: 0.0,
            p95_ms: 0.0,
            max_ms: 0.0,
            mad_ms: 0.0,
            iqr_ms: 0.0,
            cv_pct: 0.0,
        };
    }
    sorted.sort_unstable_by(|a, b| a.total_cmp(b));
    let n = sorted.len() as f64;
    let mean = sorted.iter().sum::<f64>() / n;
    let median = percentile_sorted(&sorted, 0.5);
    let q1 = percentile_sorted(&sorted, 0.25);
    let q3 = percentile_sorted(&sorted, 0.75);
    let p95 = percentile_sorted(&sorted, 0.95);
    let mut abs_devs: Vec<f64> = sorted.iter().map(|&v| (v - median).abs()).collect();
    let mad = median_in_place(&mut abs_devs);

    let variance = if sorted.len() > 1 {
        sorted.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)
    } else {
        0.0
    };
    let stddev = variance.max(0.0).sqrt();
    let cv_pct = if mean > 1e-12 && stddev.is_finite() {
        (stddev / mean) * 100.0
    } else {
        0.0
    };

    SampleSummary {
        count: sorted.len(),
        min_ms: sorted[0],
        median_ms: median,
        mean_ms: mean,
        p95_ms: p95,
        max_ms: *sorted.last().unwrap_or(&0.0),
        mad_ms: mad,
        iqr_ms: q3 - q1,
        cv_pct,
    }
}

/// Abramowitz & Stegun 7.1.26 error function approximation (max error < 1.5e-7).
fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let ans = t
        * (-z * z - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 {
        ans
    } else {
        2.0 - ans
    }
}

/// Two-sided Mann-Whitney U p-value with tie correction and continuity correction.
pub fn mann_whitney_u_pvalue(a: &[f64], b: &[f64]) -> f64 {
    let mut combined: Vec<(f64, u8)> = Vec::with_capacity(a.len() + b.len());
    let mut n1 = 0usize;
    let mut n2 = 0usize;
    for &v in a {
        if v.is_finite() {
            combined.push((v, 0));
            n1 += 1;
        }
    }
    for &v in b {
        if v.is_finite() {
            combined.push((v, 1));
            n2 += 1;
        }
    }
    if n1 == 0 || n2 == 0 {
        return 1.0;
    }
    combined.sort_unstable_by(|x, y| x.0.total_cmp(&y.0));

    let total = combined.len();
    let mut rank_sum_a = 0.0;
    let mut tie_term = 0.0;
    let mut i = 0;
    while i < total {
        let mut j = i + 1;
        while j < total && (combined[j].0 - combined[i].0).abs() <= 1e-12 {
            j += 1;
        }
        let tie_count = (j - i) as f64;
        if tie_count > 1.0 {
            tie_term += tie_count.powi(3) - tie_count;
        }
        let avg_rank = (i + 1 + j) as f64 / 2.0;
        for item in &combined[i..j] {
            if item.1 == 0 {
                rank_sum_a += avg_rank;
            }
        }
        i = j;
    }

    let n1f = n1 as f64;
    let n2f = n2 as f64;
    let nf = (n1 + n2) as f64;
    let u1 = rank_sum_a - n1f * (n1f + 1.0) / 2.0;
    let u2 = n1f * n2f - u1;
    let u = u1.min(u2);
    let mu = n1f * n2f / 2.0;

    let var_factor = if nf > 1.0 {
        (nf + 1.0) - tie_term / (nf * (nf - 1.0))
    } else {
        0.0
    };
    let sigma = ((n1f * n2f / 12.0) * var_factor.max(0.0)).sqrt();
    if sigma <= 1e-12 {
        return 1.0;
    }
    let z = ((mu - u - 0.5).max(0.0)) / sigma;
    erfc_approx(z / std::f64::consts::SQRT_2).clamp(0.0, 1.0)
}

struct Xorshift64(u64);

impl Xorshift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e3779b97f4a7c15 } else { seed })
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x as usize) % bound
    }
}

fn safe_ratio(a: f64, b: f64) -> f64 {
    if !a.is_finite() || !b.is_finite() || a < 0.0 || b < 0.0 {
        return 1.0;
    }
    if a <= 1e-12 && b <= 1e-12 {
        return 1.0;
    }
    if b <= 1e-12 {
        return 1.0;
    }
    let r = a / b;
    if r.is_finite() {
        r
    } else {
        1.0
    }
}

fn sanitize_min_speedup(min_speedup: f64) -> f64 {
    if min_speedup.is_finite() && min_speedup > 1.0 {
        min_speedup
    } else if min_speedup.is_finite() {
        1.001
    } else {
        1.03
    }
}

fn sanitize_alpha(alpha: f64) -> f64 {
    if alpha.is_finite() {
        alpha.clamp(1e-6, 1.0)
    } else {
        0.01
    }
}

/// Deterministic bootstrap 95% confidence interval for the speedup ratio (`baseline / candidate`).
pub fn bootstrap_speedup_ci(baseline: &[f64], candidate: &[f64], resamples: usize) -> (f64, f64) {
    if baseline.is_empty() || candidate.is_empty() || resamples == 0 {
        return (1.0, 1.0);
    }
    let paired = baseline.len() == candidate.len();
    let mut rng = Xorshift64::new(0x0a5e_ed20_2611_2601);
    let mut ratios = Vec::with_capacity(resamples);

    if paired {
        let base_ratios: Vec<f64> = baseline
            .iter()
            .zip(candidate.iter())
            .filter_map(|(&a, &b)| {
                if a.is_finite() && b.is_finite() {
                    Some(safe_ratio(a, b))
                } else {
                    None
                }
            })
            .collect();
        if base_ratios.is_empty() {
            return (1.0, 1.0);
        }
        let first = base_ratios[0];
        if base_ratios.iter().all(|&r| (r - first).abs() <= 1e-12) {
            return (first, first);
        }
        let n = base_ratios.len();
        let mut scratch = vec![0.0; n];
        for _ in 0..resamples {
            for slot in &mut scratch {
                *slot = base_ratios[rng.next_usize(n)];
            }
            ratios.push(median_in_place(&mut scratch));
        }
    } else {
        let clean_a: Vec<f64> = baseline
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        let clean_b: Vec<f64> = candidate
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if clean_a.is_empty() || clean_b.is_empty() {
            return (1.0, 1.0);
        }
        let a0 = clean_a[0];
        let b0 = clean_b[0];
        if clean_a.iter().all(|&v| (v - a0).abs() <= 1e-12)
            && clean_b.iter().all(|&v| (v - b0).abs() <= 1e-12)
        {
            let r = safe_ratio(a0, b0);
            return (r, r);
        }
        let na = clean_a.len();
        let nb = clean_b.len();
        let mut sa = vec![0.0; na];
        let mut sb = vec![0.0; nb];
        for _ in 0..resamples {
            for slot in &mut sa {
                *slot = clean_a[rng.next_usize(na)];
            }
            for slot in &mut sb {
                *slot = clean_b[rng.next_usize(nb)];
            }
            let ma = median_in_place(&mut sa);
            let mb = median_in_place(&mut sb);
            ratios.push(safe_ratio(ma, mb));
        }
    }

    let (lo, hi) = percentile_pair_in_place(&mut ratios, 0.025, 0.975);
    if lo.is_finite() && hi.is_finite() {
        if lo <= hi {
            (lo, hi)
        } else {
            (hi, lo)
        }
    } else {
        (1.0, 1.0)
    }
}

/// Compares interleaved baseline vs candidate timing samples (ms) using strict significance thresholds.
pub fn compare_samples(
    baseline_ms: &[f64],
    candidate_ms: &[f64],
    min_speedup: f64,
    alpha: f64,
) -> ComparisonStats {
    let min_speedup = sanitize_min_speedup(min_speedup);
    let alpha = sanitize_alpha(alpha);
    let baseline = summarize(baseline_ms);
    let candidate = summarize(candidate_ms);
    let speedup_median = if baseline.count > 0 && candidate.count > 0 {
        safe_ratio(baseline.median_ms, candidate.median_ms)
    } else {
        1.0
    };

    let paired_ratio_median = if baseline_ms.len() == candidate_ms.len() && !baseline_ms.is_empty()
    {
        let mut pair_ratios: Vec<f64> = baseline_ms
            .iter()
            .zip(candidate_ms.iter())
            .filter_map(|(&a, &b)| {
                if a.is_finite() && b.is_finite() {
                    Some(safe_ratio(a, b))
                } else {
                    None
                }
            })
            .collect();
        if pair_ratios.is_empty() {
            1.0
        } else {
            median_in_place(&mut pair_ratios)
        }
    } else {
        speedup_median
    };

    let (ci95_low, ci95_high) = bootstrap_speedup_ci(baseline_ms, candidate_ms, 2000);
    let mann_whitney_p = mann_whitney_u_pvalue(baseline_ms, candidate_ms);

    let (verdict, reason) = if baseline.count == 0 || candidate.count == 0 {
        (
            BenchVerdict::Noise,
            "insufficient finite timing samples".to_string(),
        )
    } else if ci95_low >= min_speedup && mann_whitney_p <= alpha {
        (
            BenchVerdict::Faster,
            format!(
                "verified {:.2}x speedup (95% CI [{:.2}x, {:.2}x], p={:.4})",
                paired_ratio_median, ci95_low, ci95_high, mann_whitney_p
            ),
        )
    } else if ci95_high <= (1.0 / min_speedup) && mann_whitney_p <= alpha {
        (
            BenchVerdict::Slower,
            format!(
                "regression {:.2}x (95% CI [{:.2}x, {:.2}x], p={:.4})",
                paired_ratio_median, ci95_low, ci95_high, mann_whitney_p
            ),
        )
    } else {
        (
            BenchVerdict::Noise,
            format!(
                "not statistically significant ({:.2}x, 95% CI [{:.2}x, {:.2}x], p={:.4}, threshold >={:.2}x at alpha={:.3})",
                paired_ratio_median, ci95_low, ci95_high, mann_whitney_p, min_speedup, alpha
            ),
        )
    };

    ComparisonStats {
        baseline,
        candidate,
        speedup_median,
        paired_ratio_median,
        ci95_low,
        ci95_high,
        mann_whitney_p,
        verdict,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_handles_identical_zero_empty_single_and_zero_resamples() {
        assert_eq!(bootstrap_speedup_ci(&[], &[1.0], 2000), (1.0, 1.0));
        assert_eq!(bootstrap_speedup_ci(&[1.0], &[], 2000), (1.0, 1.0));
        assert_eq!(bootstrap_speedup_ci(&[10.0], &[5.0], 0), (1.0, 1.0));

        // Identical constant samples collapse to exact (1.0, 1.0).
        let (lo, hi) = bootstrap_speedup_ci(&[12.5; 8], &[12.5; 8], 2000);
        assert_eq!((lo, hi), (1.0, 1.0));

        // Zero samples return deterministic finite (1.0, 1.0) without NaN/inf.
        let (zlo, zhi) = bootstrap_speedup_ci(&[0.0; 6], &[0.0; 6], 2000);
        assert_eq!((zlo, zhi), (1.0, 1.0));
        let (dlo, dhi) = bootstrap_speedup_ci(&[10.0; 4], &[0.0; 4], 2000);
        assert!(dlo.is_finite() && dhi.is_finite() && dlo <= dhi);

        // Single paired sample gives exact deterministic ratio.
        let (slo, shi) = bootstrap_speedup_ci(&[20.0], &[10.0], 500);
        assert!((slo - 2.0).abs() < 1e-12 && (shi - 2.0).abs() < 1e-12);

        // Unpaired constant samples return exact ratio.
        let (ulo, uhi) = bootstrap_speedup_ci(&[30.0; 3], &[15.0; 5], 500);
        assert!((ulo - 2.0).abs() < 1e-12 && (uhi - 2.0).abs() < 1e-12);
    }

    #[test]
    fn bootstrap_is_deterministic_ordered_and_handles_outliers_and_non_finite() {
        let base = [10.0, 10.2, 9.8, 10.1, 9.9, 10.3, 10.0, 9500.0];
        let cand = [5.0, 5.1, 4.9, 5.05, 4.95, 5.2, 5.0, 5.1];
        let first = bootstrap_speedup_ci(&base, &cand, 2000);
        let second = bootstrap_speedup_ci(&base, &cand, 2000);
        assert_eq!(first, second, "bootstrap RNG must be deterministic");
        assert!(first.0.is_finite() && first.1.is_finite());
        assert!(first.0 <= first.1);
        assert!(first.0 > 1.8 && first.1 < 2.2);

        // Unpaired non-constant samples remain ordered and deterministic.
        let u1 = bootstrap_speedup_ci(&[10.0, 11.0, 12.0, 9.5], &[5.0, 5.5, 4.8], 1000);
        let u2 = bootstrap_speedup_ci(&[10.0, 11.0, 12.0, 9.5], &[5.0, 5.5, 4.8], 1000);
        assert_eq!(u1, u2);
        assert!(u1.0.is_finite() && u1.1.is_finite() && u1.0 <= u1.1);

        // Non-finite samples never produce NaN or inf.
        let nf = compare_samples(
            &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY],
            &[f64::NAN, 1.0, 2.0],
            1.03,
            0.01,
        );
        assert_eq!(nf.verdict, BenchVerdict::Noise);
        assert!(nf.ci95_low.is_finite() && nf.ci95_high.is_finite());
        assert!(nf.speedup_median.is_finite() && nf.paired_ratio_median.is_finite());
        assert!(nf.mann_whitney_p.is_finite());
    }

    #[test]
    fn compare_samples_validates_min_speedup_and_alpha_boundaries() {
        let base = [50.0, 50.5, 49.5, 50.2, 49.8, 50.1, 49.9, 50.4, 49.6, 50.3];
        let slower = [80.0, 81.0, 79.0, 80.5, 79.5, 80.2, 79.8, 80.6, 79.4, 80.1];

        // Non-positive, <= 1.0, and non-finite min_speedup must never misclassify a regression as Faster.
        for bad_threshold in [0.0, -2.0, 0.5, 1.0, f64::NAN, f64::INFINITY] {
            let res = compare_samples(&base, &slower, bad_threshold, 0.01);
            assert_eq!(
                res.verdict,
                BenchVerdict::Slower,
                "regression with min_speedup={bad_threshold:?} must remain Slower"
            );
            assert!(res.ci95_low <= res.ci95_high);
            assert!(!res.reason.contains("NaN") && !res.reason.contains("inf"));
        }

        // Identical zero samples stay Noise with finite stats even on invalid thresholds.
        let zeros = compare_samples(&[0.0; 6], &[0.0; 6], f64::NAN, f64::NAN);
        assert_eq!(zeros.verdict, BenchVerdict::Noise);
        assert_eq!(zeros.speedup_median, 1.0);
        assert_eq!(zeros.paired_ratio_median, 1.0);
        assert_eq!((zeros.ci95_low, zeros.ci95_high), (1.0, 1.0));
        assert_eq!(zeros.mann_whitney_p, 1.0);
    }

    #[test]
    fn in_place_selection_matches_full_sort_bit_for_bit() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_f64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed % 10_000) as f64) / 13.0
        };

        for len in [0usize, 1, 2, 3, 4, 5, 6, 7, 15, 16, 31, 64, 127, 2000] {
            let mut data: Vec<f64> = (0..len).map(|_| next_f64()).collect();
            if len >= 4 {
                data[0] = data[1];
                data[len - 1] = -0.0;
            }
            let mut sorted = data.clone();
            sorted.sort_by(|a, b| a.total_cmp(b));

            let mut buf_med = data.clone();
            let fast_med = median_in_place(&mut buf_med);
            let ref_med = percentile_sorted(&sorted, 0.5);
            assert_eq!(
                fast_med.to_bits(),
                ref_med.to_bits(),
                "median_in_place mismatch for len={len}"
            );

            let mut buf_pair = data.clone();
            let (fast_lo, fast_hi) = percentile_pair_in_place(&mut buf_pair, 0.025, 0.975);
            let ref_lo = percentile_sorted(&sorted, 0.025);
            let ref_hi = percentile_sorted(&sorted, 0.975);
            assert_eq!(
                fast_lo.to_bits(),
                ref_lo.to_bits(),
                "percentile_pair lo mismatch for len={len}"
            );
            assert_eq!(
                fast_hi.to_bits(),
                ref_hi.to_bits(),
                "percentile_pair hi mismatch for len={len}"
            );
        }

        // Verify bootstrap_speedup_ci matches naive full-sort reference bit-for-bit (paired & unpaired).
        let ref_bootstrap = |baseline: &[f64], candidate: &[f64], resamples: usize| -> (f64, f64) {
            let mut rng = Xorshift64::new(0x0a5e_ed20_2611_2601);
            let mut ratios = Vec::with_capacity(resamples);
            if baseline.len() == candidate.len() {
                let base_ratios: Vec<f64> = baseline
                    .iter()
                    .zip(candidate.iter())
                    .filter_map(|(&a, &b)| {
                        if a.is_finite() && b.is_finite() {
                            Some(safe_ratio(a, b))
                        } else {
                            None
                        }
                    })
                    .collect();
                let n = base_ratios.len();
                let mut scratch = Vec::with_capacity(n);
                for _ in 0..resamples {
                    scratch.clear();
                    for _ in 0..n {
                        scratch.push(base_ratios[rng.next_usize(n)]);
                    }
                    scratch.sort_by(|x, y| x.total_cmp(y));
                    ratios.push(percentile_sorted(&scratch, 0.5));
                }
            } else {
                let clean_a: Vec<f64> = baseline
                    .iter()
                    .copied()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .collect();
                let clean_b: Vec<f64> = candidate
                    .iter()
                    .copied()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .collect();
                let mut sa = Vec::with_capacity(clean_a.len());
                let mut sb = Vec::with_capacity(clean_b.len());
                for _ in 0..resamples {
                    sa.clear();
                    sb.clear();
                    for _ in 0..clean_a.len() {
                        sa.push(clean_a[rng.next_usize(clean_a.len())]);
                    }
                    for _ in 0..clean_b.len() {
                        sb.push(clean_b[rng.next_usize(clean_b.len())]);
                    }
                    sa.sort_by(|x, y| x.total_cmp(y));
                    sb.sort_by(|x, y| x.total_cmp(y));
                    ratios.push(safe_ratio(
                        percentile_sorted(&sa, 0.5),
                        percentile_sorted(&sb, 0.5),
                    ));
                }
            }
            ratios.sort_by(|x, y| x.total_cmp(y));
            (
                percentile_sorted(&ratios, 0.025),
                percentile_sorted(&ratios, 0.975),
            )
        };

        let p_a = [12.3, 11.9, 12.8, 12.1, 13.0, 11.7, 12.4, 12.5, 11.8];
        let p_b = [6.1, 5.9, 6.4, 6.0, 6.2, 5.8, 6.3, 6.05, 5.95];
        let fast_p = bootstrap_speedup_ci(&p_a, &p_b, 2000);
        let ref_p = ref_bootstrap(&p_a, &p_b, 2000);
        assert_eq!(fast_p.0.to_bits(), ref_p.0.to_bits());
        assert_eq!(fast_p.1.to_bits(), ref_p.1.to_bits());

        let u_a = [10.1, 10.4, 9.8, 11.2, 10.0, 10.3];
        let u_b = [4.9, 5.1, 5.0, 4.8, 5.2];
        let fast_u = bootstrap_speedup_ci(&u_a, &u_b, 2000);
        let ref_u = ref_bootstrap(&u_a, &u_b, 2000);
        assert_eq!(fast_u.0.to_bits(), ref_u.0.to_bits());
        assert_eq!(fast_u.1.to_bits(), ref_u.1.to_bits());
    }
}
