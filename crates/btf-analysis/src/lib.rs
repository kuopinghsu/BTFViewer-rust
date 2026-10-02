//! `btf-analysis` — Statistics, Findings, Evidence, and Trace Compare over a
//! `btf_core::Trace`.
//!
//! Every metric carries an `EvidenceQuality`; the UI, CLI, reports, and AI
//! must consume these results as-is and never recompute or reinterpret them
//! independently — the UI must not calculate statistics itself.

use btf_core::numeric::round_half_to_even;
use btf_core::numeric::PySum;

pub mod application_events;
pub mod compare;
pub mod evidence;
pub mod explore;
pub mod find;
pub mod findings;
pub mod health;
pub mod investigation;
pub mod migration;
pub mod plots;
pub mod scheduling;
pub mod sections;
pub mod synchronization;
pub mod timing;

/// How a metric or finding was derived. UI and AI must not infer quality
/// independently — it always comes from this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvidenceQuality {
    /// Read directly from recorded trace events.
    Measured,
    /// Computed from measured values (e.g. a percentile, a rate).
    Derived,
    /// Inferred where the trace does not directly record the fact.
    Heuristic,
    /// Comes from user-supplied configuration, not the trace itself.
    Configured,
}

/// Stable statistics schema every `timing`/`scheduling`/`synchronization`/
/// `application_events` metric returns — the UI/CLI/reports/AI consume
/// this struct as-is and never compute their own count/percentile/sigma
/// from raw samples. This is a deliberately new, stable schema, not a
/// mechanical port of any one V1 dict shape — V1 computes the same
/// underlying numbers in several
/// slightly different ad hoc dicts across `parser.py`/`ux_explore.py`
/// (e.g. `_duration_stats`, `_summarize_time_samples`); this struct is
/// this crate's single, deliberately minimal replacement for all of them.
/// Each metric function's own doc comment says which V1 function(s) its
/// *numbers* were verified against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricSummary {
    pub count: u64,
    pub min: f64,
    pub avg: f64,
    pub max: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: Option<f64>,
    pub sigma: f64,
    pub quality: EvidenceQuality,
}

/// Nearest-rank percentile index into a sorted `n`-sample slice. Port of
/// `ux_explore.py`'s `percentile_index` (equivalently `parser.py`'s
/// `_nearest_rank_index`, same formula): `p` is clamped to `[0, 1]` first,
/// then `min(n-1, max(0, ceil(n*p) - 1))`. Returns `0` for `n <= 0`
/// (matching V1's own guard) — callers must not index an empty slice with
/// this regardless.
pub fn percentile_index(n: usize, p: f64) -> usize {
    if n == 0 {
        return 0;
    }
    let pp = p.clamp(0.0, 1.0);
    let n_i = n as i64;
    let idx = (n_i as f64 * pp).ceil() as i64 - 1;
    idx.clamp(0, n_i - 1) as usize
}

/// Population standard deviation. Port of `_core_util_stddev`. Shared by
/// `scheduling::sched_load_over_time` and `findings::load_balance_finding`
/// — promoted here on that second real use, same "extract on the second
/// recurrence" pattern as `strip_ci_prefix` in `btf-core`.
pub(crate) fn core_util_stddev(values: &[f64]) -> f64 {
    let n = values.len();
    if n < 2 {
        return 0.0;
    }
    let mean = values.iter().py_sum() / n as f64;
    (values.iter().map(|v| (v - mean).powi(2)).py_sum() / n as f64).sqrt()
}

/// Gini coefficient of non-negative values (0 = equality, 1 = max
/// inequality). Port of `_gini_coefficient`. Shared the same way as
/// [`core_util_stddev`] above.
pub(crate) fn gini_coefficient(values: &[f64]) -> f64 {
    let n = values.len();
    if n < 2 {
        return 0.0;
    }
    let total: f64 = values.iter().py_sum();
    if total == 0.0 {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut cumsum = 0.0;
    let mut gini_num = 0.0;
    for v in sorted {
        cumsum += v;
        gini_num += cumsum;
    }
    let gini = (n as f64 + 1.0) / n as f64 - (2.0 * gini_num) / (n as f64 * total);
    gini.clamp(0.0, 1.0)
}

/// Summarizes a list of positive-duration samples (ns) into a
/// [`MetricSummary`], or `None` if `samples` has no positive value at
/// all. Port of `ux_explore.py`'s `_duration_stats` — `avg`/`sigma` are
/// each independently rounded to the nearest integer (round-half-to-even,
/// matching Python's `round()`) before being stored as `f64`, exactly as
/// V1 stores `avg_ns`/`std_ns`; the *unrounded* mean is what the variance
/// (and so `sigma`) is computed from, same as V1. Non-positive samples
/// (`<= 0`) are dropped before sorting/counting, matching V1's own
/// `int(s or 0) > 0` filter — so `count` can be less than `samples.len()`.
pub fn summarize_duration_samples(
    samples: &[i64],
    quality: EvidenceQuality,
) -> Option<MetricSummary> {
    let mut ordered: Vec<i64> = samples.iter().copied().filter(|&s| s > 0).collect();
    if ordered.is_empty() {
        return None;
    }
    ordered.sort_unstable();
    let n = ordered.len();
    let sum: i64 = ordered.iter().sum();
    let mean = sum as f64 / n as f64;
    let variance: f64 = ordered
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .py_sum()
        / n as f64;
    let sigma = variance.sqrt();
    let at = |p: f64| ordered[percentile_index(n, p)] as f64;

    Some(MetricSummary {
        count: n as u64,
        min: ordered[0] as f64,
        avg: round_half_to_even(mean) as f64,
        max: ordered[n - 1] as f64,
        p50: at(0.50),
        p90: at(0.90),
        p95: at(0.95),
        p99: at(0.99),
        p999: Some(at(0.999)),
        sigma: round_half_to_even(sigma) as f64,
        quality,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_index_matches_the_nearest_rank_formula() {
        assert_eq!(percentile_index(10, 0.50), 4);
        assert_eq!(percentile_index(10, 0.90), 8);
        assert_eq!(percentile_index(10, 0.95), 9);
        assert_eq!(percentile_index(1, 0.999), 0);
        assert_eq!(percentile_index(0, 0.5), 0);
    }

    #[test]
    fn summarize_duration_samples_drops_non_positive_values() {
        let summary = summarize_duration_samples(&[0, -5, 10, 20], EvidenceQuality::Measured)
            .expect("two positive samples remain");
        assert_eq!(summary.count, 2);
        assert_eq!(summary.min, 10.0);
        assert_eq!(summary.max, 20.0);
    }

    #[test]
    fn summarize_duration_samples_of_all_non_positive_is_none() {
        assert!(summarize_duration_samples(&[0, -1, -2], EvidenceQuality::Measured).is_none());
    }

    #[test]
    fn summarize_duration_samples_matches_v1s_golden_cs10_exec_time_exactly() {
        // Cross-checked directly against the real V1 parser's
        // `_duration_stats(_exec_slice_samples(segs))` for merge key
        // "CS[10]" on tests/traces/smp_basic.btf: 175 samples,
        // min=16 avg=83 max=301 p50=69 p90=174 p95=175 p99=301 p999=301
        // sigma(std_ns)=64.
        let samples: Vec<i64> = CS10_EXEC_SAMPLES_NS.to_vec();
        let summary = summarize_duration_samples(&samples, EvidenceQuality::Measured)
            .expect("all 175 samples are positive");
        assert_eq!(summary.count, 175);
        assert_eq!(summary.min, 16.0);
        assert_eq!(summary.avg, 83.0);
        assert_eq!(summary.max, 301.0);
        assert_eq!(summary.p50, 69.0);
        assert_eq!(summary.p90, 174.0);
        assert_eq!(summary.p95, 175.0);
        assert_eq!(summary.p99, 301.0);
        assert_eq!(summary.p999, Some(301.0));
        assert_eq!(summary.sigma, 64.0);
    }

    // The *actual* 175 segment durations (ns) for merge key "CS[10]" on
    // tests/traces/smp_basic.btf, dumped directly from the real V1 parser
    // (`_exec_slice_samples(trace.seg_map_by_merge_key[mk])`) so this test
    // exercises the exact same distribution V1 does, not a synthetic one.
    #[rustfmt::skip]
    const CS10_EXEC_SAMPLES_NS: [i64; 175] = [
        200, 138, 139, 152, 138, 37, 32, 35, 106, 70, 35, 175, 33, 34, 116, 70, 35, 175, 33, 35,
        106, 70, 35, 301, 139, 131, 139, 139, 37, 32, 34, 106, 70, 34, 174, 32, 27, 123, 69, 34,
        174, 32, 35, 106, 70, 33, 174, 33, 34, 106, 69, 34, 174, 33, 35, 107, 70, 35, 174, 32, 34,
        106, 32, 35, 175, 33, 34, 106, 70, 34, 301, 138, 139, 139, 139, 37, 32, 35, 106, 70, 35,
        174, 33, 35, 115, 70, 35, 174, 33, 35, 107, 70, 35, 300, 138, 168, 138, 138, 37, 33, 34,
        106, 69, 34, 174, 32, 34, 116, 70, 35, 175, 33, 34, 106, 69, 75, 260, 138, 73, 33, 18,
        111, 18, 32, 174, 32, 34, 116, 69, 35, 174, 33, 35, 106, 70, 35, 301, 139, 139, 138, 130,
        151, 37, 32, 34, 121, 22, 27, 223, 35, 17, 103, 34, 34, 182, 35, 18, 122, 106, 16, 16, 89,
        16, 16, 68, 17, 16, 90, 16, 17, 68, 16, 17, 89, 62,
    ];
}
