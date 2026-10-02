//! Timing analysis.
//!
//! execution, blocking, response, dispatch, inter-arrival, period, jitter,
//! activation latency, ready-gap, switch overhead, idle analysis,
//! deadline / CPU budget.
//!
//! Results use the stable [`crate::MetricSummary`] schema:
//! count/min/avg/max/p50/p90/p95/p99/p99.9/sigma + `EvidenceQuality`.
//! **period**, **activation latency**, and **jitter** are exceptions —
//! their real outputs (a period estimate with missed/extra/burst counts;
//! error against a fitted periodic grid; a per-category jitter-and-cv
//! dashboard) don't fit that schema exactly, so they get their own
//! [`PeriodSummary`]/[`ActivationLatencySummary`]/[`TaskJitterSummary`]
//! instead of being forced into `MetricSummary`.
//!
//! **switch overhead** and **idle analysis** are per-*core*, not
//! per-task — their rows are [`SwitchOverheadRow`]/[`CoreIdleRow`], not
//! `MetricSummary`.
//!
//! Only **execution**, **blocking**, **response**, **dispatch**,
//! **inter-arrival**, **period**, **activation latency**, **jitter**,
//! **ready-gap**, **switch overhead**, **idle analysis**, and **deadline /
//! CPU budget** are implemented. This completes the Timing list above.
//!
//! [`tick_health_report`] is also here (closest conceptual fit — a
//! periodicity/timing analysis) even though it isn't one of the Timing
//! metrics listed above: it exists specifically because the Findings
//! rule engine (`crate::findings`) and the CLI's `info` output both need
//! it, not because it was part of the original Statistics metric list.

use btf_core::numeric::PySum;
use std::collections::HashMap;

use btf_core::format::task_name::{
    is_idle_task_name, parse_task_name, task_display_name, task_merge_key,
};
use btf_core::numeric::round_half_to_even;
use btf_core::parser::migrations::segments_by_merge_key;
use btf_core::parser::segments::Segment;
use btf_core::trace::Trace;

use crate::{percentile_index, summarize_duration_samples, EvidenceQuality, MetricSummary};

/// Every positive-duration segment slice, in whatever order `segs` was
/// given (this crate's own callers already have per-task segments sorted
/// by start via `Trace.core_segs`'s sibling table — order doesn't matter
/// here regardless, since [`crate::summarize_duration_samples`] sorts
/// internally). Port of `_exec_slice_samples` (whole-trace scope only;
/// V1's `lo`/`hi` scoped variant additionally requires the segment be
/// *fully* inside the range — not ported, matching every other
/// whole-trace-only query in this workspace so far).
pub fn execution_samples_ns(segs: &[Segment]) -> Vec<i64> {
    values(execution_points(segs))
}

/// [`execution_samples_ns`] with each sample's time (the slice start).
pub fn execution_points(segs: &[Segment]) -> Vec<(i64, i64)> {
    segs.iter()
        .map(|s| (s.start, s.end - s.start))
        .filter(|&(_, d)| d > 0)
        .collect()
}

fn values(points: Vec<(i64, i64)>) -> Vec<i64> {
    points.into_iter().map(|(_, v)| v).collect()
}

/// Per-task execution-time distribution: how long each dispatch of a task
/// actually ran for, one [`MetricSummary`] per merge key with at least one
/// positive-duration segment. `EvidenceQuality::Measured` — these are
/// literal recorded segment durations, nothing derived or inferred. Port
/// of `_exec_slice_samples` + `_duration_stats`, applied per
/// `trace.seg_map_by_merge_key`'s entries.
pub fn execution_time_by_task(trace: &Trace) -> HashMap<String, MetricSummary> {
    per_task_summary(trace, EvidenceQuality::Measured, |segs| {
        execution_samples_ns(&trace.without_cut_slices(segs))
    })
}

/// Execution-time distribution across every segment in the whole trace
/// (all tasks combined) — the "how long does a dispatch typically run"
/// question with no per-task breakdown. `EvidenceQuality::Measured`.
pub fn execution_time_overall(trace: &Trace) -> Option<MetricSummary> {
    let samples = execution_samples_ns(&trace.without_cut_slices(&trace.segments));
    summarize_duration_samples(&samples, EvidenceQuality::Measured)
}

/// The off-CPU gap (ns) between one dispatch's *end* and the next
/// dispatch's start, for every consecutive pair of `segs` sorted by
/// start — how long a task sat idle/blocked between two of its own runs,
/// deliberately excluding the run's own execution time (unlike
/// [`inter_arrival_samples_ns`], which measures start-to-start and so
/// *includes* it). Non-positive gaps are dropped; fewer than 2 segments
/// produces no samples at all (matching V1's own early-return, rather
/// than relying on `windows(2)` naturally producing zero pairs — same
/// observable result, ported literally anyway since V1 states it as an
/// explicit guard). Port of `_blocking_time_samples` (whole-trace scope
/// only).
pub fn blocking_samples_ns(segs: &[Segment]) -> Vec<i64> {
    values(blocking_points(segs))
}

/// [`blocking_samples_ns`] with each sample's time (the next slice's
/// start, V1's `jump_ns` for a block event).
pub fn blocking_points(segs: &[Segment]) -> Vec<(i64, i64)> {
    if segs.len() < 2 {
        return Vec::new();
    }
    let mut ordered: Vec<&Segment> = segs.iter().collect();
    ordered.sort_by_key(|s| s.start);
    ordered
        .windows(2)
        .map(|w| (w[1].start, w[1].start - w[0].end))
        .filter(|&(_, gap)| gap > 0)
        .collect()
}

/// Per-task off-CPU (blocking) time distribution. `EvidenceQuality::Measured`
/// — directly derived from recorded segment start/end times, nothing
/// inferred (V1's own `_blocking_time_samples` doc comment calls this
/// "off-CPU gaps," not specifically "waiting on a mutex/queue" — it
/// can't distinguish a voluntary yield/sleep from contended blocking,
/// which is exactly why it's `Measured`, not `Derived`: the number
/// itself is a plain measurement, and *interpreting* it as contention is
/// a `synchronization`-layer concern this function doesn't make any
/// claim about). Port of `_blocking_time_samples` + `_duration_stats`.
pub fn blocking_time_by_task(trace: &Trace) -> HashMap<String, MetricSummary> {
    per_task_summary(trace, EvidenceQuality::Measured, blocking_samples_ns)
}

/// `(min, avg, trimmed_mean, max, jitter, sigma, p50, p95)` for a sample
/// list — a different, leaner statistic set than [`crate::MetricSummary`]
/// (no p90/p99/p99.9, but adds a 5%-trimmed mean), used only by
/// [`exec_slice_rows`]/[`blocking_rows`] below. Port of
/// `_summarize_samples_export`, values only (V1's own version returns
/// pre-formatted `_format_time` strings; this crate's "stable schema, not
/// formatted strings" rule applies here too). `avg`/`trimmed_mean`/`sigma`
/// are each independently rounded to the nearest integer
/// (round-half-to-even), matching V1's own `int(round(...))` on each.
struct ExportSampleSummary {
    min_ns: i64,
    avg_ns: i64,
    trimmed_mean_ns: i64,
    max_ns: i64,
    jitter_ns: i64,
    sigma_ns: i64,
    p50_ns: i64,
    p95_ns: i64,
}

fn summarize_export_samples(samples: &[i64]) -> Option<ExportSampleSummary> {
    if samples.is_empty() {
        return None;
    }
    let mut vals = samples.to_vec();
    vals.sort_unstable();
    let n = vals.len();
    let mean = vals.iter().sum::<i64>() as f64 / n as f64;

    // 5%-trimmed mean: drop the bottom and top 5% of sorted samples,
    // falling back to the full set if trimming would remove everything
    // (matches V1's own `if (2 * trim_n) < n else vals` guard).
    let trim_n = (n as f64 * 0.05).floor() as usize;
    let trimmed = if 2 * trim_n < n {
        &vals[trim_n..n - trim_n]
    } else {
        &vals[..]
    };
    let trimmed_mean =
        round_half_to_even(trimmed.iter().sum::<i64>() as f64 / trimmed.len() as f64);

    let variance = vals.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / n as f64;

    Some(ExportSampleSummary {
        min_ns: vals[0],
        avg_ns: round_half_to_even(mean),
        trimmed_mean_ns: trimmed_mean,
        max_ns: vals[n - 1],
        jitter_ns: vals[n - 1] - vals[0],
        sigma_ns: round_half_to_even(variance.sqrt()),
        p50_ns: vals[percentile_index(n, 0.50)],
        p95_ns: vals[percentile_index(n, 0.95)],
    })
}

/// One task's execution-slice profile, combining a CPU-share percentage
/// with the same leaner [`ExportSampleSummary`] shape `blocking_rows`
/// also uses. Port of `_exec_slice_rows_export`'s tuple, whole-trace
/// scope only. `EvidenceQuality::Measured` — every field is a plain
/// statistic over directly recorded segment durations, no inference.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecSliceRow {
    pub task_mk: String,
    pub label: String,
    pub count: usize,
    pub cpu_pct: f64,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub trimmed_mean_ns: i64,
    pub max_ns: i64,
    pub jitter_ns: i64,
    pub sigma_ns: i64,
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub quality: EvidenceQuality,
}

/// One row per task with at least one positive-duration segment, sorted
/// by CPU share descending, then sample count descending, then
/// case-insensitive label ascending — port of `_exec_slice_rows_export`'s
/// own `sort(key=lambda r: (-r[3], -r[2], r[1].lower()))`. Empty when the
/// trace has no drawable span at all.
pub fn exec_slice_rows(trace: &Trace) -> Vec<ExecSliceRow> {
    let span = trace.time_max - trace.time_min;
    if span <= 0 {
        return Vec::new();
    }

    let mut rows: Vec<ExecSliceRow> = segments_by_merge_key(&trace.segments, &trace.symbols)
        .into_iter()
        .filter_map(|(mk, segs)| {
            if is_idle_or_tick(&mk, &trace.task_repr) {
                return None;
            }
            let owned: Vec<Segment> = segs.into_iter().cloned().collect();
            let samples = execution_samples_ns(&trace.without_cut_slices(&owned));
            let summary = summarize_export_samples(&samples)?;
            let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
            let label = task_display_name(raw);
            let cpu_pct = 100.0 * samples.iter().sum::<i64>() as f64 / span as f64;
            Some(ExecSliceRow {
                task_mk: mk,
                label,
                count: samples.len(),
                cpu_pct,
                min_ns: summary.min_ns,
                avg_ns: summary.avg_ns,
                trimmed_mean_ns: summary.trimmed_mean_ns,
                max_ns: summary.max_ns,
                jitter_ns: summary.jitter_ns,
                sigma_ns: summary.sigma_ns,
                p50_ns: summary.p50_ns,
                p95_ns: summary.p95_ns,
                quality: EvidenceQuality::Measured,
            })
        })
        .collect();

    rows.sort_by(|a, b| {
        b.cpu_pct
            .partial_cmp(&a.cpu_pct)
            .unwrap()
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    rows
}

/// One task's off-CPU (blocking) gap profile — the same
/// [`ExportSampleSummary`] shape as [`ExecSliceRow`], but for
/// [`blocking_samples_ns`] instead of [`execution_samples_ns`], and with
/// no CPU-share column (blocking gaps aren't CPU time). Port of
/// `_blocking_time_rows_export`'s tuple, whole-trace scope only.
/// `EvidenceQuality::Measured`, same rationale as [`blocking_time_by_task`].
#[derive(Debug, Clone, PartialEq)]
pub struct BlockingRow {
    pub task_mk: String,
    pub label: String,
    pub count: usize,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub trimmed_mean_ns: i64,
    pub max_ns: i64,
    pub jitter_ns: i64,
    pub sigma_ns: i64,
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub quality: EvidenceQuality,
}

/// One row per task with at least two segments (so at least one gap is
/// possible) that has a real positive gap, sorted by sample count
/// descending then case-insensitive label ascending — port of
/// `_blocking_time_rows_export`'s own
/// `sort(key=lambda r: (-r[2], r[1].lower()))`.
pub fn blocking_rows(trace: &Trace) -> Vec<BlockingRow> {
    let mut rows: Vec<BlockingRow> = segments_by_merge_key(&trace.segments, &trace.symbols)
        .into_iter()
        .filter_map(|(mk, segs)| {
            if segs.len() < 2 || is_idle_or_tick(&mk, &trace.task_repr) {
                return None;
            }
            let owned: Vec<Segment> = segs.into_iter().cloned().collect();
            let samples = blocking_samples_ns(&trace.without_cut_slices(&owned));
            let summary = summarize_export_samples(&samples)?;
            let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
            let label = task_display_name(raw);
            Some(BlockingRow {
                task_mk: mk,
                label,
                count: samples.len(),
                min_ns: summary.min_ns,
                avg_ns: summary.avg_ns,
                trimmed_mean_ns: summary.trimmed_mean_ns,
                max_ns: summary.max_ns,
                jitter_ns: summary.jitter_ns,
                sigma_ns: summary.sigma_ns,
                p50_ns: summary.p50_ns,
                p95_ns: summary.p95_ns,
                quality: EvidenceQuality::Measured,
            })
        })
        .collect();

    rows.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    rows
}

/// A heuristic "ready → completion" duration for every dispatch of a
/// task, sorted by start: the first dispatch's sample is just its own
/// execution duration (`end - start`, "ready" is its own start since
/// there's no earlier dispatch to have made it ready); every later
/// dispatch's sample is `this dispatch's end - the previous dispatch's
/// end` — deliberately *not* the same shape as [`blocking_samples_ns`] or
/// [`inter_arrival_samples_ns`]: it includes the current dispatch's own
/// execution time (unlike blocking) but is anchored to the *previous*
/// dispatch's end, not its start (unlike inter-arrival, which measures
/// start-to-start). Non-positive durations are dropped. Port of
/// `ux_explore.py`'s `analyze_response_times` — but **only** its
/// sample-generation core; V1 additionally pairs each sample with the
/// actual event that produced it (`worst_ev`/`min_ev`/`p50_ev`/…) for
/// evidence drill-down, which this crate's `MetricSummary` schema
/// deliberately doesn't carry (see `response_time_by_task`'s own doc
/// comment for why that's not ported here, not merely forgotten).
pub fn response_samples_ns(segs: &[Segment]) -> Vec<i64> {
    values(response_points(segs))
}

/// [`response_samples_ns`] with each sample's time (the slice start).
pub fn response_points(segs: &[Segment]) -> Vec<(i64, i64)> {
    let mut ordered: Vec<&Segment> = segs.iter().collect();
    ordered.sort_by_key(|s| s.start);
    let mut samples = Vec::with_capacity(ordered.len());
    let mut prev_end: Option<i64> = None;
    for seg in ordered {
        let ready = prev_end.unwrap_or(seg.start);
        let duration = (seg.end - ready).max(0);
        if duration > 0 {
            samples.push((seg.start, duration));
        }
        prev_end = Some(seg.end); // unconditional — matches V1 updating
                                  // `ready` from the raw previous slice
                                  // regardless of whether it produced a
                                  // usable (>0) sample of its own.
    }
    samples
}

/// Per-task heuristic response-time distribution.
/// `EvidenceQuality::Heuristic` — V1's own doc comment on
/// `analyze_response_times` is explicit that this is "not an explicit
/// BTF release/completion pair," and the real UI attaches a disclaimer
/// string to every row saying so; this crate has no per-metric
/// disclaimer-text field (that's a `findings`/report-rendering concern),
/// but the `EvidenceQuality` classification carries the same "don't
/// treat this as ground truth" signal structurally instead of as prose.
/// **Not ported**: pairing each sample with its producing event
/// (`worst_ev`/`min_ev`/`p50_ev`/… in V1) for evidence drill-down — that
/// belongs with `findings`/`evidence` once those exist, not bolted onto
/// `MetricSummary` itself, which every other metric in this module also
/// returns with no event pairing.
pub fn response_time_by_task(trace: &Trace) -> HashMap<String, MetricSummary> {
    per_task_summary(trace, EvidenceQuality::Heuristic, response_samples_ns)
}

/// Per-task dispatch latency: the gap between a task becoming "ready" to
/// run again — either its own creation time, or a `task`-channel STI
/// `resume Name` signal (`Trace.task_create_times`/
/// `task_resume_ready_signals`) — and the *earliest* segment of that task
/// starting at or after that ready time. `EvidenceQuality::Derived`, not
/// `Measured`: this pairs two independently recorded facts (a ready
/// signal and a segment start) rather than reading one quantity
/// directly. V1's own docstring on `_dispatch_latency_by_mk` notes real
/// limitations rather than calling the result a heuristic outright ("ISR
/// resumes without a task name are skipped. Sync-object wakes are not
/// attributed") — those limitations are already baked into which ready
/// signals exist at all
/// (`btf_core::parser::lifecycle::task_resume_ready_signals` drops
/// unnamed resumes itself), not something this function has to
/// re-apply. Port of `_dispatch_latency_by_mk`, but — same decision as
/// `response_time_by_task` — only its sample-generation core: V1
/// additionally records the matched `Segment` for each sample
/// (`min_seg`/`max_seg`/`points`) for evidence drill-down, deferred to
/// `findings`/`evidence` rather than bolted onto `MetricSummary`.
pub fn dispatch_latency_by_task(trace: &Trace) -> HashMap<String, MetricSummary> {
    let mut out = HashMap::new();
    for (mk, samples) in dispatch_latency_samples_by_task(trace) {
        if let Some(summary) = summarize_duration_samples(&samples, EvidenceQuality::Derived) {
            out.insert(mk, summary);
        }
    }
    out
}

/// The raw per-task dispatch-latency sample lists [`dispatch_latency_by_task`]
/// summarizes — split out as its own function because [`jitter_by_task`]
/// needs the same raw samples too (for `dispatch_jitter_ns`/`dispatch_cv`),
/// not a [`MetricSummary`] of them. A merge key with no ready signal that
/// found a matching segment is simply absent from the map, same as
/// `dispatch_latency_by_task` omitting it from its own result.
pub fn dispatch_latency_samples_by_task(trace: &Trace) -> HashMap<String, Vec<i64>> {
    let mut ready_by_mk: HashMap<&str, Vec<i64>> = HashMap::new();
    for (mk, &ready_ns) in &trace.task_create_times {
        ready_by_mk.entry(mk.as_str()).or_default().push(ready_ns);
    }
    for (mk, ready_ns) in &trace.task_resume_ready_signals {
        ready_by_mk.entry(mk.as_str()).or_default().push(*ready_ns);
    }

    let seg_by_mk: HashMap<String, Vec<&Segment>> =
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .collect();

    let mut out = HashMap::new();
    for (mk, ready_times) in ready_by_mk {
        let Some(segs) = seg_by_mk.get(mk) else {
            continue;
        };
        let mut samples = Vec::new();
        for ready_ns in ready_times {
            let best = segs
                .iter()
                .filter(|s| s.start >= ready_ns)
                .min_by_key(|s| s.start);
            if let Some(seg) = best {
                let latency = seg.start - ready_ns;
                if latency >= 0 {
                    samples.push(latency);
                }
            }
        }
        if !samples.is_empty() {
            out.insert(mk.to_string(), samples);
        }
    }
    out
}

/// The gap (ns) between one dispatch's start and the *next* dispatch's
/// start, for every consecutive pair of `segs` sorted by start — how
/// regularly a task gets scheduled, independent of how long each run
/// lasted. Non-positive gaps are dropped. Port of `_inter_arrival_samples`
/// (whole-trace scope only). V1 re-sorts `segs` by start defensively even
/// though its one real caller (`seg_map_by_merge_key`'s per-mk lists)
/// already is — ported literally rather than assuming that invariant
/// holds for every caller this function might get in the future.
pub fn inter_arrival_samples_ns(segs: &[Segment]) -> Vec<i64> {
    values(inter_arrival_points(segs))
}

/// [`inter_arrival_samples_ns`] with each sample's time (the later start).
pub fn inter_arrival_points(segs: &[Segment]) -> Vec<(i64, i64)> {
    let mut starts: Vec<i64> = segs.iter().map(|s| s.start).collect();
    starts.sort_unstable();
    starts
        .windows(2)
        .map(|w| (w[1], w[1] - w[0]))
        .filter(|&(_, gap)| gap > 0)
        .collect()
}

/// Per-task inter-arrival-time distribution. `EvidenceQuality::Measured`
/// — directly derived from recorded dispatch start times, nothing
/// inferred. Port of `_inter_arrival_samples` + `_duration_stats`.
pub fn inter_arrival_time_by_task(trace: &Trace) -> HashMap<String, MetricSummary> {
    per_task_summary(trace, EvidenceQuality::Measured, inter_arrival_samples_ns)
}

/// Groups `trace.segments` by merge key and summarizes `sample_fn`'s
/// output for each group that produces at least one positive sample.
/// Shared building block for every per-task timing metric in this module.
fn per_task_summary(
    trace: &Trace,
    quality: EvidenceQuality,
    sample_fn: impl Fn(&[Segment]) -> Vec<i64>,
) -> HashMap<String, MetricSummary> {
    let mut out = HashMap::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let owned: Vec<Segment> = segs.into_iter().cloned().collect();
        let samples = sample_fn(&owned);
        if let Some(summary) = summarize_duration_samples(&samples, quality) {
            out.insert(mk, summary);
        }
    }
    out
}

/// V1's own default `min_gaps` for `analyze_task_periods` (`max(2,
/// min_gaps=3)` — the default is always what the real pipeline uses, so
/// this port only implements the default, not the parameter itself, same
/// as every other whole-trace-only query in this workspace not
/// implementing V1's `lo`/`hi` scoping either).
const PERIOD_MIN_GAPS: usize = 3;
const PERIOD_MISS_RATIO: f64 = 1.5;
const PERIOD_EXTRA_RATIO: f64 = 0.5;
const PERIOD_BURST_RATIO: f64 = 0.25;

/// A task's period/jitter summary — deliberately not [`MetricSummary`]:
/// V1's `analyze_task_periods` produces a genuinely different shape (a
/// period *estimate*, plus missed/extra/burst dispatch counts relative
/// to it) that doesn't reduce to count/min/avg/max/percentiles/sigma.
/// Port of the per-row dict `analyze_task_periods` builds (minus, same
/// decision as `response`/`dispatch`, the per-sample event pairing:
/// `min_ev`/`max_ev`/`p50_ev`/`p95_ev`/`p99_ev`/`worst_ev`/`miss_ev`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeriodSummary {
    pub count: u64,
    /// The task's estimated period: the median inter-arrival gap, or —
    /// when that's non-positive (degenerate/no real periodicity) — the
    /// rounded mean gap, falling back to `1` if that itself rounds to
    /// `0`. Port of `expected = ordered[percentile_index(n, 0.50)]` +
    /// its fallback branch.
    pub expected: f64,
    pub min: f64,
    pub avg: f64,
    pub max: f64,
    pub p95: f64,
    pub p99: f64,
    /// `max - min`.
    pub jitter: f64,
    /// Root-mean-square deviation from `expected` (not from `avg` — a
    /// deliberately different reference point than `cv`'s own standard
    /// deviation, which V1 computes separately from the mean).
    pub rms: f64,
    /// Coefficient of variation (`std / avg`, `std` computed from the
    /// mean — not `rms`), rounded to 4 decimal places, matching V1's own
    /// `round(cv, 4)`.
    pub cv: f64,
    /// Gaps more than `1.5×expected` — a dispatch that came noticeably
    /// late (a "missed" period).
    pub missed: u64,
    /// Gaps less than `0.5×expected` — noticeably early.
    pub extra: u64,
    /// Gaps less than `0.25×expected` — a subset of `extra`, tight
    /// enough to call a burst rather than ordinary jitter.
    pub burst: u64,
    pub quality: EvidenceQuality,
}

/// Same samples as [`inter_arrival_samples_ns`] — V1's own
/// `analyze_task_periods` reads its gaps from the identical
/// `nxt.start - prev.start` computation (just reached via the
/// `harvest_ux_events` "inter" event pipeline rather than calling
/// `_inter_arrival_samples` directly); reusing the already-verified
/// function here rather than re-deriving the same formula a second time.
pub fn period_samples_ns(segs: &[Segment]) -> Vec<i64> {
    inter_arrival_samples_ns(segs)
}

/// Per-task period/jitter summary. `EvidenceQuality::Heuristic` — unlike
/// `inter_arrival_time_by_task` (which reports the same underlying gaps
/// as a plain, unclassified `MetricSummary`), this metric's headline
/// numbers (`missed`/`extra`/`burst`) are threshold-based judgment calls
/// about what counts as "off-schedule," not direct measurements. Tasks
/// classified as IDLE/TICK, or with fewer than [`PERIOD_MIN_GAPS`] gaps,
/// produce no entry at all — matching `_harvest_ux_events_from_segments`
/// excluding IDLE/TICK from the "inter" events `analyze_task_periods`
/// reads, and that function's own `if len(gaps) < need: continue`.
/// Port of `analyze_task_periods` (minus event-pairing — see
/// [`PeriodSummary`]'s own doc comment).
pub fn period_by_task(trace: &Trace) -> HashMap<String, PeriodSummary> {
    let mut out = HashMap::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        if is_idle_or_tick(&mk, &trace.task_repr) {
            continue;
        }
        let owned: Vec<Segment> = segs.into_iter().cloned().collect();
        let gaps = period_samples_ns(&owned);
        if let Some(summary) = summarize_period(&gaps, EvidenceQuality::Heuristic) {
            out.insert(mk, summary);
        }
    }
    out
}

fn is_idle_or_tick(mk: &str, task_repr: &HashMap<String, String>) -> bool {
    let raw = task_repr.get(mk).map(String::as_str).unwrap_or(mk);
    let (_, _, name) = parse_task_name(raw);
    is_idle_task_name(&name) || name == "TICK"
}

fn summarize_period(gaps: &[i64], quality: EvidenceQuality) -> Option<PeriodSummary> {
    if gaps.len() < PERIOD_MIN_GAPS {
        return None;
    }
    let mut ordered = gaps.to_vec();
    ordered.sort_unstable();
    let n = ordered.len();
    let mean = ordered.iter().sum::<i64>() as f64 / n as f64;

    let mut expected = ordered[percentile_index(n, 0.50)] as f64;
    if expected <= 0.0 {
        let rounded_mean = round_half_to_even(mean);
        expected = if rounded_mean == 0 {
            1.0
        } else {
            rounded_mean as f64
        };
    }

    let variance = ordered.iter().map(|&g| (g as f64 - mean).powi(2)).py_sum() / n as f64;
    let std = variance.sqrt();
    let cv = if mean != 0.0 { std / mean } else { 0.0 };
    let rms_variance = ordered
        .iter()
        .map(|&g| (g as f64 - expected).powi(2))
        .py_sum()
        / n as f64;
    let rms = rms_variance.sqrt();

    let missed = ordered
        .iter()
        .filter(|&&g| g as f64 > expected * PERIOD_MISS_RATIO)
        .count();
    let extra = ordered
        .iter()
        .filter(|&&g| (g as f64) < expected * PERIOD_EXTRA_RATIO)
        .count();
    let burst = ordered
        .iter()
        .filter(|&&g| (g as f64) < expected * PERIOD_BURST_RATIO)
        .count();

    Some(PeriodSummary {
        count: n as u64,
        expected,
        min: ordered[0] as f64,
        avg: round_half_to_even(mean) as f64,
        max: ordered[n - 1] as f64,
        p95: ordered[percentile_index(n, 0.95)] as f64,
        p99: ordered[percentile_index(n, 0.99)] as f64,
        jitter: (ordered[n - 1] - ordered[0]) as f64,
        rms: round_half_to_even(rms) as f64,
        cv: round_to_4_decimals(cv),
        missed: missed as u64,
        extra: extra as u64,
        burst: burst as u64,
        quality,
    })
}

/// A periodic task's distance from its fitted ideal activation grid.
/// This deliberately includes zero-valued errors: an activation landing
/// exactly on the grid is real evidence (and V1's `_sample_variability`
/// keeps it), unlike duration summaries where non-positive values are
/// invalid samples and get filtered out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActivationLatencySummary {
    pub count: u64,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub max_ns: i64,
    pub jitter_ns: i64,
    pub sigma_ns: i64,
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub p99_ns: i64,
    pub quality: EvidenceQuality,
}

/// Per-task activation latency against a fitted periodic grid `anchor + k*T`.
/// `T` is the median inter-arrival period from [`period_by_task`], and the
/// anchor is the first qualifying inter-arrival event's start. For each such
/// start `t`, the sample is the absolute distance to its nearest grid point.
///
/// This ports `_activation_latency_rows`'s whole-trace numeric core. It uses
/// `EvidenceQuality::Heuristic`: the timestamps are measured, but both the
/// period and ideal grid are inferred from observed scheduling rather than an
/// explicit release/deadline signal in the trace.
pub fn activation_latency_by_task(trace: &Trace) -> HashMap<String, ActivationLatencySummary> {
    let mut out = HashMap::new();
    for (mk, points) in activation_latency_points_by_task(trace) {
        let mut errors: Vec<i64> = points.into_iter().map(|(_, e)| e).collect();
        errors.sort_unstable();
        let n = errors.len();
        let mean = errors.iter().sum::<i64>() as f64 / n as f64;
        let variance = errors.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / n as f64;
        out.insert(
            mk,
            ActivationLatencySummary {
                count: n as u64,
                min_ns: errors[0],
                avg_ns: round_half_to_even(mean),
                max_ns: errors[n - 1],
                jitter_ns: errors[n - 1] - errors[0],
                sigma_ns: round_half_to_even(variance.sqrt()),
                p50_ns: errors[percentile_index(n, 0.50)],
                p95_ns: errors[percentile_index(n, 0.95)],
                p99_ns: errors[percentile_index(n, 0.99)],
                quality: EvidenceQuality::Heuristic,
            },
        );
    }
    out
}

/// `(activation time, distance from the ideal periodic grid)` per task —
/// the samples [`activation_latency_by_task`] summarises. Tasks with fewer
/// than three activations or no expected period are absent.
pub fn activation_latency_points_by_task(trace: &Trace) -> HashMap<String, Vec<(i64, i64)>> {
    let periods = period_by_task(trace);
    let mut out = HashMap::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let Some(period_summary) = periods.get(&mk) else {
            continue;
        };
        let period = period_summary.expected as i64;
        if period <= 0 {
            continue;
        }
        // V1 consumes the `start` field of each positive inter-arrival
        // event. That field is the earlier segment's start, so reproduce
        // that event shape exactly instead of taking every segment start.
        let starts: Vec<i64> = segs
            .windows(2)
            .filter(|w| w[1].start - w[0].start > 0)
            .map(|w| w[0].start)
            .collect();
        if starts.len() < 3 {
            continue;
        }
        let anchor = starts[0];
        let points = starts
            .into_iter()
            .map(|t| {
                let grid_index = round_half_to_even((t - anchor) as f64 / period as f64);
                (t, (t - (anchor + grid_index * period)).abs())
            })
            .collect();
        out.insert(mk, points);
    }
    out
}

/// `(resume time, gap)` of each arguably-ready off-CPU gap per task — the
/// samples [`ready_gap_by_task`] summarises.
pub fn ready_gap_points_by_task(trace: &Trace) -> HashMap<String, Vec<(i64, i64)>> {
    classify_offcpu_gaps(trace)
        .into_iter()
        .filter_map(|(mk, gaps)| {
            let pts: Vec<(i64, i64)> = gaps
                .iter()
                .filter(|g| {
                    matches!(
                        g.kind,
                        OffCpuGapKind::Preempted | OffCpuGapKind::Blocked | OffCpuGapKind::Unknown
                    )
                })
                .map(|g| (g.resume_ns, g.duration_ns))
                .collect();
            (!pts.is_empty()).then_some((mk, pts))
        })
        .collect()
}

/// `(next switch-in, gap)` between consecutive slices on `core` — the
/// samples behind a Kernel Switch Overhead row.
pub fn switch_overhead_points(trace: &Trace, core: &str) -> Vec<(i64, i64)> {
    trace.core_segs.get(core).map_or_else(Vec::new, |segs| {
        segs.windows(2)
            .map(|w| (w[1].start, (w[1].start - w[0].end).max(0)))
            .collect()
    })
}

const OFFCPU_STI_WINDOW: i64 = 50;

/// Shared with `scheduling::switch_reason_rows`, the other consumer of
/// [`classify_offcpu_gaps`] (promoted to `pub(crate)` on that second use,
/// same "extract on the second recurrence" pattern as `strip_ci_prefix`
/// in `btf-core`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OffCpuGapKind {
    Preempted,
    Blocked,
    Suspended,
    PeriodWait,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OffCpuGap {
    pub(crate) duration_ns: i64,
    pub(crate) kind: OffCpuGapKind,
    pub(crate) resume_ns: i64,
}

/// A task's arguably-ready off-CPU time. Voluntary suspend and period-wait
/// gaps are excluded; preempted, synchronization-blocked, and unknown gaps
/// remain, matching V1's `_READY_GAP_KINDS` policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadyGapSummary {
    pub count: u64,
    pub longest_ns: i64,
    pub total_ns: i64,
    pub avg_ns: i64,
    pub p95_ns: i64,
    pub preempt_pct: f64,
    pub quality: EvidenceQuality,
}

/// Per-task ready-gap/starvation summary. `EvidenceQuality::Heuristic`:
/// durations are measured, but their cause is inferred from neighboring
/// core activity and STI signals within a 50-unit window.
pub fn ready_gap_by_task(trace: &Trace) -> HashMap<String, ReadyGapSummary> {
    let mut out = HashMap::new();
    for (mk, gaps) in classify_offcpu_gaps(trace) {
        let mut ready: Vec<i64> = gaps
            .iter()
            .filter(|g| {
                matches!(
                    g.kind,
                    OffCpuGapKind::Preempted | OffCpuGapKind::Blocked | OffCpuGapKind::Unknown
                )
            })
            .map(|g| g.duration_ns)
            .collect();
        if ready.is_empty() {
            continue;
        }
        ready.sort_unstable();
        let preempted: i64 = gaps
            .iter()
            .filter(|g| g.kind == OffCpuGapKind::Preempted)
            .map(|g| g.duration_ns)
            .sum();
        let total: i64 = ready.iter().sum();
        let n = ready.len();
        out.insert(
            mk,
            ReadyGapSummary {
                count: n as u64,
                longest_ns: ready[n - 1],
                total_ns: total,
                avg_ns: round_half_to_even(total as f64 / n as f64),
                p95_ns: ready[percentile_index(n, 0.95)],
                preempt_pct: if total > 0 {
                    100.0 * preempted as f64 / total as f64
                } else {
                    0.0
                },
                quality: EvidenceQuality::Heuristic,
            },
        );
    }
    out
}

/// Port of V1 `_classify_offcpu_gaps` (whole-trace scope). The core-segment
/// search intentionally starts at the last segment whose start precedes the
/// gap end, matching V1's `bisect_right(...)-1` behavior exactly rather than
/// broadening the scan to every segment that might overlap the gap.
pub(crate) fn classify_offcpu_gaps(trace: &Trace) -> HashMap<String, Vec<OffCpuGap>> {
    let mut suspend_by_mk: HashMap<&str, Vec<i64>> = HashMap::new();
    for (mk, time) in &trace.task_suspend_signals {
        suspend_by_mk.entry(mk).or_default().push(*time);
    }
    for times in suspend_by_mk.values_mut() {
        times.sort_unstable();
    }

    let wait_times: Vec<i64> = trace.sync_wait_signals.iter().map(|x| x.0).collect();
    let mut out = HashMap::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        if segs.len() < 2 || is_idle_or_tick(&mk, &trace.task_repr) {
            continue;
        }
        let mut gaps = Vec::new();
        let suspend_times = suspend_by_mk
            .get(mk.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for pair in segs.windows(2) {
            let prev = pair[0];
            let next = pair[1];
            let gap_start = prev.end;
            let gap_end = next.start;
            if gap_end <= gap_start {
                continue;
            }
            let duration = gap_end - gap_start;
            let core_segs = trace
                .core_segs
                .get(trace.seg_core(prev))
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let mut non_idle_overlap = 0i64;
            let mut idle_overlap = 0i64;
            if !core_segs.is_empty() {
                let upper = core_segs.partition_point(|s| s.start < gap_end);
                let start_index = upper.saturating_sub(1);
                for core_seg in &core_segs[start_index..] {
                    if core_seg.start >= gap_end {
                        break;
                    }
                    if core_seg.end <= gap_start {
                        continue;
                    }
                    let overlap = core_seg.end.min(gap_end) - core_seg.start.max(gap_start);
                    if overlap <= 0 || task_merge_key(trace.seg_task(core_seg)) == mk {
                        continue;
                    }
                    let core_mk = task_merge_key(trace.seg_task(core_seg));
                    let raw = trace
                        .task_repr
                        .get(&core_mk)
                        .map(String::as_str)
                        .unwrap_or(trace.seg_task(core_seg));
                    let (_, _, name) = parse_task_name(raw);
                    if is_idle_task_name(&name) {
                        idle_overlap += overlap;
                    } else if name != "TICK" {
                        non_idle_overlap += overlap;
                    }
                }
            }

            let kind = if non_idle_overlap > 0 {
                OffCpuGapKind::Preempted
            } else if has_time_near(suspend_times, gap_start, OFFCPU_STI_WINDOW) {
                OffCpuGapKind::Suspended
            } else if has_sync_cause(
                &wait_times,
                &trace.sync_wait_signals,
                gap_start,
                trace.seg_core(prev),
                OFFCPU_STI_WINDOW,
            ) {
                OffCpuGapKind::Blocked
            } else if idle_overlap as f64 >= 0.8 * duration as f64 {
                OffCpuGapKind::PeriodWait
            } else {
                OffCpuGapKind::Unknown
            };
            gaps.push(OffCpuGap {
                duration_ns: duration,
                kind,
                resume_ns: gap_end,
            });
        }
        if !gaps.is_empty() {
            out.insert(mk, gaps);
        }
    }
    out
}

fn has_time_near(sorted_times: &[i64], target: i64, window: i64) -> bool {
    let index = sorted_times.partition_point(|&t| t < target - window);
    index < sorted_times.len() && sorted_times[index] <= target + window
}

fn has_sync_cause(
    sorted_times: &[i64],
    events: &[(i64, String)],
    target: i64,
    core: &str,
    window: i64,
) -> bool {
    let mut index = sorted_times.partition_point(|&t| t < target - window);
    while index < sorted_times.len() && sorted_times[index] <= target + window {
        if events[index].1 == core {
            return true;
        }
        index += 1;
    }
    false
}

/// One execution slice whose duration exceeded the configured per-task
/// deadline. Deadline values are supplied in true nanoseconds while
/// `duration_tu`/`limit_tu` use the trace's native time unit.
#[derive(Debug, Clone, PartialEq)]
pub struct SliceDeadlineViolation {
    pub task_mk: String,
    pub start_ns: i64,
    pub duration_tu: i64,
    pub limit_tu: f64,
    pub over_by_tu: f64,
    pub quality: EvidenceQuality,
}

/// One task whose total active time exceeded the configured CPU budget.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuBudgetViolation {
    pub task_mk: String,
    pub cpu_pct: f64,
    pub budget_pct: f64,
    pub quality: EvidenceQuality,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeadlineBudgetAnalysis {
    pub slice_violations: Vec<SliceDeadlineViolation>,
    pub cpu_violations: Vec<CpuBudgetViolation>,
}

/// Configured per-slice deadline and whole-trace CPU-budget checks. Deadline
/// keys may be a merge key, parsed task name, or display name, in that order,
/// matching V1 `_deadline_violations`. This API deliberately accepts settings
/// as arguments: deadlines and budgets are user configuration, not immutable
/// facts stored in the trace.
pub fn deadline_budget_analysis(
    trace: &Trace,
    cpu_budget_pct: f64,
    task_deadlines_ns: &HashMap<String, i64>,
) -> DeadlineBudgetAnalysis {
    let mut result = DeadlineBudgetAnalysis::default();
    let span = (trace.time_max - trace.time_min).max(1);
    let multiplier = match trace.meta.time_scale() {
        "ns" => 1.0,
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        _ => 1.0,
    };

    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        if is_idle_or_tick(&mk, &trace.task_repr) {
            continue;
        }
        let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
        let (_, _, task_name) = parse_task_name(raw);
        let display = task_display_name(raw);

        let limit_ns = [&mk, &task_name, &display]
            .into_iter()
            .find_map(|key| task_deadlines_ns.get(key).copied())
            .filter(|&limit| limit > 0);
        if let Some(limit_ns) = limit_ns {
            let limit_tu = limit_ns as f64 / multiplier;
            for seg in &segs {
                let duration = seg.end - seg.start;
                if duration as f64 > limit_tu {
                    result.slice_violations.push(SliceDeadlineViolation {
                        task_mk: mk.clone(),
                        start_ns: seg.start,
                        duration_tu: duration,
                        limit_tu,
                        over_by_tu: duration as f64 - limit_tu,
                        quality: EvidenceQuality::Configured,
                    });
                }
            }
        }

        if cpu_budget_pct > 0.0 {
            let active: i64 = segs.iter().map(|s| s.end - s.start).sum();
            let pct = 100.0 * active as f64 / span as f64;
            if pct > cpu_budget_pct {
                result.cpu_violations.push(CpuBudgetViolation {
                    task_mk: mk,
                    cpu_pct: pct,
                    budget_pct: cpu_budget_pct,
                    quality: EvidenceQuality::Configured,
                });
            }
        }
    }

    result
        .slice_violations
        .sort_by_key(|row| std::cmp::Reverse(row.duration_tu));
    result.cpu_violations.sort_by(|a, b| {
        b.cpu_pct
            .partial_cmp(&a.cpu_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    result
}

/// Port of Python's `round(x, 4)` (round-half-to-even at the 4th decimal
/// place), used for `PeriodSummary::cv` and every `*_cv` field below.
fn round_to_4_decimals(x: f64) -> f64 {
    round_half_to_even(x * 10_000.0) as f64 / 10_000.0
}

/// A cross-cutting jitter dashboard: for six different sample categories,
/// how spread-out (`jitter_ns` = max − min) and how relatively variable
/// (`cv` = population std / mean, rounded to 4 places) a task's numbers
/// are. Port of `unified_jitter`'s per-row output (minus, same decision
/// as every other event-pairing metric in this module, the `worst`/
/// per-category drill-down `_ev_for` lookups V1 also computes).
///
/// A category with no samples at all reports `0`/`0.0` here rather than
/// `None` — matching V1's own `int(stats["jitter_ns"]) if stats else 0` /
/// `float(stats["cv"]) if stats else 0.0`; whether *any* category had
/// real data is what decides whether a task gets an entry in
/// [`jitter_by_task`]'s map at all, not a per-field option.
///
/// Deliberately has **no single `quality` field**: its six categories
/// don't share one — exec/block/inter/wakeup are `Measured`, `dispatch`
/// is `Derived`, `response` is `Heuristic` (matching each category's own
/// dedicated function elsewhere in this module). Picking one quality for
/// the whole struct would misrepresent at least one category; this is a
/// second-order dashboard *over* already-quality-tagged metrics, not a
/// new measurement itself, and its own doc comment says so rather than
/// silently picking a value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskJitterSummary {
    pub exec_jitter_ns: i64,
    pub exec_cv: f64,
    pub block_jitter_ns: i64,
    pub block_cv: f64,
    pub inter_jitter_ns: i64,
    pub inter_cv: f64,
    pub response_jitter_ns: i64,
    pub response_cv: f64,
    pub dispatch_jitter_ns: i64,
    pub dispatch_cv: f64,
    /// Identical to `block_jitter_ns`/`block_cv` by construction — see
    /// this function's own doc comment for the algebra. Kept as its own
    /// pair of fields (not simply omitted/aliased) because V1's own
    /// schema has both, and a future `findings` rule keyed on
    /// `"wakeup_jitter_ns"` by name shouldn't have to know they're the
    /// same underlying number.
    pub wakeup_jitter_ns: i64,
    pub wakeup_cv: f64,
}

/// Per-task jitter dashboard across exec/block/inter-arrival/response/
/// dispatch/wakeup. Port of `unified_jitter`.
///
/// Two things worth knowing before touching this function again:
///
/// - **`wakeup` is mathematically identical to `block`.** V1's own
///   `wait_ns` is `dur - exec_ns` where `dur` is a `response` sample
///   (`this_seg.end - ready`) and `exec_ns` is that same segment's own
///   execution duration (`this_seg.end - this_seg.start`); for the first
///   dispatch of a task `ready == this_seg.start`, so `wait_ns` is
///   always exactly `0` (and gets filtered out, same as everywhere else
///   in this module, by requiring `> 0`); for every later dispatch
///   `ready` is the *previous* segment's own end, so `wait_ns` reduces
///   algebraically to `this_seg.start - prev_seg.end` — [`blocking_samples_ns`]'s
///   exact formula. Verified against the real V1 output (not just this
///   derivation) for merge key "CS[10]": `wakeup_jitter_ns`/`wakeup_cv`
///   match `block_jitter_ns`/`block_cv` exactly (1502 / 1.9429, both).
/// - **exec/block/inter/response exclude IDLE/TICK tasks; dispatch does
///   not.** V1 reaches the first four through `harvest_ux_events`, which
///   drops IDLE/TICK per-task before generating *any* of those events
///   (confirmed by reading `_harvest_ux_events_from_segments`); but
///   `_dispatch_latency_by_mk` (which `dispatch`'s samples come from) has
///   no such filter — it reads straight from `task_create_times` and STI
///   resume signals, both of which exist for IDLE tasks in a real trace.
///   So an IDLE task can still get a jitter row (with only `dispatch`/
///   `wakeup`... no — `wakeup` comes from `response`, which *is*
///   IDLE-excluded, so an IDLE task's row has non-zero `dispatch` only,
///   confirmed against the real fixture: IDLE0[2]/IDLE1[3] each appear in
///   `unified_jitter`'s 59 rows with exactly one dispatch-latency sample
///   and everything else zero). Reproduced here by computing
///   exec/block/inter/response only when the task isn't IDLE/TICK, and
///   dispatch unconditionally either way.
pub fn jitter_by_task(trace: &Trace) -> HashMap<String, TaskJitterSummary> {
    let seg_by_mk: HashMap<String, Vec<Segment>> =
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .map(|(mk, segs)| (mk, segs.into_iter().cloned().collect()))
            .collect();
    let dispatch_samples = dispatch_latency_samples_by_task(trace);

    let mut mks: std::collections::HashSet<&str> = seg_by_mk.keys().map(String::as_str).collect();
    mks.extend(dispatch_samples.keys().map(String::as_str));

    let mut out = HashMap::new();
    for mk in mks {
        let (exec, block, inter, response) = if is_idle_or_tick(mk, &trace.task_repr) {
            (None, None, None, None)
        } else {
            match seg_by_mk.get(mk) {
                Some(segs) => (
                    jitter_and_cv(&execution_samples_ns(&trace.without_cut_slices(segs))),
                    jitter_and_cv(&blocking_samples_ns(&trace.without_cut_slices(segs))),
                    jitter_and_cv(&inter_arrival_samples_ns(segs)),
                    jitter_and_cv(&response_samples_ns(segs)),
                ),
                None => (None, None, None, None),
            }
        };
        let wakeup = block; // identical sample set — see doc comment above.
        let dispatch = dispatch_samples.get(mk).and_then(|s| jitter_and_cv(s));

        if exec.is_none()
            && block.is_none()
            && inter.is_none()
            && response.is_none()
            && dispatch.is_none()
        {
            continue;
        }

        out.insert(
            mk.to_string(),
            TaskJitterSummary {
                exec_jitter_ns: exec.map_or(0, |x| x.0),
                exec_cv: exec.map_or(0.0, |x| x.1),
                block_jitter_ns: block.map_or(0, |x| x.0),
                block_cv: block.map_or(0.0, |x| x.1),
                inter_jitter_ns: inter.map_or(0, |x| x.0),
                inter_cv: inter.map_or(0.0, |x| x.1),
                response_jitter_ns: response.map_or(0, |x| x.0),
                response_cv: response.map_or(0.0, |x| x.1),
                dispatch_jitter_ns: dispatch.map_or(0, |x| x.0),
                dispatch_cv: dispatch.map_or(0.0, |x| x.1),
                wakeup_jitter_ns: wakeup.map_or(0, |x| x.0),
                wakeup_cv: wakeup.map_or(0.0, |x| x.1),
            },
        );
    }
    out
}

/// `(jitter_ns, cv)` from a sample list, after filtering to `> 0` (same
/// filter [`crate::summarize_duration_samples`] applies) — `None` if
/// nothing survives. Port of the `jitter_ns`/`cv` half of
/// `ux_explore.py`'s `_duration_stats`, which every jitter category in
/// V1 reads from (V1 doesn't have a separate "just jitter and cv" helper;
/// it always computes the full stats dict and only reads two fields).
fn jitter_and_cv(samples: &[i64]) -> Option<(i64, f64)> {
    let positive: Vec<i64> = samples.iter().copied().filter(|&s| s > 0).collect();
    if positive.is_empty() {
        return None;
    }
    let n = positive.len();
    let min = *positive.iter().min().unwrap();
    let max = *positive.iter().max().unwrap();
    let mean = positive.iter().sum::<i64>() as f64 / n as f64;
    let variance = positive.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / n as f64;
    let std = variance.sqrt();
    let cv = if mean != 0.0 { std / mean } else { 0.0 };
    Some((max - min, round_to_4_decimals(cv)))
}

/// Per-*core* kernel switch-overhead row — how much of a core's own
/// timeline is inter-slice idle gap (the same gaps
/// `btf_core::parser::scheduling::scheduling_stats` sums across every
/// core; this breaks them out core by core with min/avg/max/total/
/// percent-of-span instead). Port of the tuple `_switch_overhead_rows`
/// returns.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchOverheadRow {
    pub core: String,
    pub switches: usize,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub max_ns: i64,
    pub total_ns: i64,
    pub pct_of_span: f64,
    pub quality: EvidenceQuality,
}

/// One row per core with at least one context switch, in `Trace.core_names`
/// order (already the numeric `Core_<N>` sort V1's own `trace.core_names`
/// is). `EvidenceQuality::Measured` — every field is a direct sum/min/max/
/// average over recorded segment-gap measurements, nothing inferred.
/// Port of `_switch_overhead_rows` (whole-trace scope only).
pub fn switch_overhead_by_core(trace: &Trace) -> Vec<SwitchOverheadRow> {
    let span_ns = (trace.time_max - trace.time_min).max(1);
    let mut rows = Vec::new();
    for core in &trace.core_names {
        let Some(segs) = trace.core_segs.get(core) else {
            continue;
        };
        let samples: Vec<i64> = segs
            .windows(2)
            .map(|w| (w[1].start - w[0].end).max(0))
            .collect();
        if samples.is_empty() {
            continue;
        }
        let total: i64 = samples.iter().sum();
        let avg = round_half_to_even(total as f64 / samples.len() as f64);
        rows.push(SwitchOverheadRow {
            core: core.clone(),
            switches: samples.len(),
            min_ns: *samples.iter().min().unwrap(),
            avg_ns: avg,
            max_ns: *samples.iter().max().unwrap(),
            total_ns: total,
            pct_of_span: 100.0 * total as f64 / span_ns as f64,
            quality: EvidenceQuality::Measured,
        });
    }
    rows
}

/// One core's IDLE-time summary. Port of the tuple `_idle_analysis_rows`
/// returns per core.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreIdleRow {
    pub core: String,
    pub total_ns: i64,
    pub longest_ns: i64,
    pub longest_start_ns: i64,
    pub fragments: usize,
    pub p95_ns: i64,
    pub quality: EvidenceQuality,
}

/// [`idle_analysis`]'s full result: per-core rows plus the longest
/// stretch where *every* core was IDLE at once (`all_idle_span_ns == 0`
/// when that never happened, or when any core never went IDLE at all —
/// matching V1's own `all(idle_by_core.get(c) for c in cores)` guard,
/// where an empty list is falsy, not just an absent key).
#[derive(Debug, Clone, PartialEq)]
pub struct IdleAnalysis {
    pub rows: Vec<CoreIdleRow>,
    pub all_idle_span_ns: i64,
    pub all_idle_start_ns: i64,
}

/// Per-core IDLE-time breakdown plus the longest all-cores-idle window.
/// `EvidenceQuality::Measured` — every number is a direct measurement
/// over recorded IDLE segments, nothing inferred. Port of
/// `_idle_analysis_rows` (whole-trace scope only).
pub fn idle_analysis(trace: &Trace) -> IdleAnalysis {
    let eff_lo = trace.time_min;
    let eff_hi = trace.time_max;

    let mut idle_by_core: HashMap<&str, Vec<(i64, i64)>> = HashMap::new();
    let mut rows = Vec::new();

    for core in &trace.core_names {
        let mut spans: Vec<(i64, i64)> = Vec::new();
        if let Some(segs) = trace.core_segs.get(core) {
            // core_segs is already start-sorted, matching V1's own
            // "segments are start-sorted" comment on the loop it mirrors.
            for seg in segs {
                let slo = seg.start.max(eff_lo);
                let shi = seg.end.min(eff_hi);
                if slo >= shi {
                    continue;
                }
                let (_, _, name) = parse_task_name(trace.seg_task(seg));
                if is_idle_task_name(&name) {
                    spans.push((slo, shi));
                }
            }
        }
        if !spans.is_empty() {
            let mut durs: Vec<i64> = spans.iter().map(|&(a, b)| b - a).collect();
            durs.sort_unstable();
            // First-occurrence-wins on a duration tie, matching Python's
            // `max()` — not `Iterator::max_by_key`, which keeps the
            // *last* maximal element on a tie instead.
            let mut longest = spans[0];
            for &(a, b) in &spans[1..] {
                if b - a > longest.1 - longest.0 {
                    longest = (a, b);
                }
            }
            let p95 = durs[percentile_index(durs.len(), 0.95)];
            rows.push(CoreIdleRow {
                core: core.clone(),
                total_ns: durs.iter().sum(),
                longest_ns: longest.1 - longest.0,
                longest_start_ns: longest.0,
                fragments: spans.len(),
                p95_ns: p95,
                quality: EvidenceQuality::Measured,
            });
        }
        idle_by_core.insert(core.as_str(), spans);
    }
    rows.sort_by(|a, b| {
        b.total_ns
            .cmp(&a.total_ns)
            .then_with(|| a.core.cmp(&b.core))
    });

    let (all_idle_span_ns, all_idle_start_ns) =
        all_cores_idle_window(&trace.core_names, &idle_by_core, eff_lo);

    IdleAnalysis {
        rows,
        all_idle_span_ns,
        all_idle_start_ns,
    }
}

/// The longest stretch where every core in `core_names` was IDLE
/// simultaneously, via a sweep line over every core's IDLE spans. Port
/// of `_idle_analysis_rows`'s own inline sweep — split out only for
/// readability, not a behavior change.
fn all_cores_idle_window(
    core_names: &[String],
    idle_by_core: &HashMap<&str, Vec<(i64, i64)>>,
    default_start: i64,
) -> (i64, i64) {
    let all_have_idle = !core_names.is_empty()
        && core_names
            .iter()
            .all(|c| idle_by_core.get(c.as_str()).is_some_and(|v| !v.is_empty()));
    if !all_have_idle {
        return (0, default_start);
    }

    let mut events: Vec<(i64, i32)> = Vec::new();
    for core in core_names {
        for &(a, b) in &idle_by_core[core.as_str()] {
            events.push((a, 1));
            events.push((b, -1));
        }
    }
    // Tuple order matches Python's `evts.sort()`: ties on `t` break by
    // `delta` ascending, so an "end" (-1) is processed before a "start"
    // (+1) at the same instant — closing a window before immediately
    // reopening it, rather than briefly double-counting.
    events.sort();

    let n = core_names.len() as i32;
    let mut active = 0i32;
    let mut seg_start: Option<i64> = None;
    let mut best_span = 0i64;
    let mut best_start = default_start;
    for (t, delta) in events {
        if let Some(start) = seg_start {
            if active == n && t > start && t - start > best_span {
                best_span = t - start;
                best_start = start;
            }
        }
        active += delta;
        seg_start = if active == n { Some(t) } else { None };
    }
    (best_span, best_start)
}

/// Expected tick period in native trace time units (1 ms at us-scale) —
/// a fixed assumption V1 itself bakes in, not user configuration, so
/// `EvidenceQuality::Configured` doesn't apply here. Port of
/// `_TICK_HEALTH_PERIOD`.
const TICK_HEALTH_PERIOD: i64 = 1_000;
/// Port of `_TICK_HEALTH_GAP_FACTOR`.
const TICK_HEALTH_GAP_FACTOR: f64 = 2.0;
/// Port of `_TICK_HEALTH_TICKLESS_CV`.
const TICK_HEALTH_TICKLESS_CV: f64 = 0.05;

/// One gap between consecutive (non-catch-up-replay) TICK events wider
/// than the health-check threshold. Port of one `large_gaps` tuple entry
/// from `_tick_health_report`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LargeTickGap {
    pub start_ns: i64,
    pub stop_ns: i64,
    pub gap_tu: i64,
    pub missed: i64,
}

/// Port of `_tick_health_report`'s own three-valued `health` string
/// (`"good"`/`"warning"`/`"critical"`) plus its `"unknown"` empty-trace
/// case, kept as a real enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickHealth {
    Unknown,
    Good,
    Warning,
    Critical,
}

/// Summary of STI `TICK` timestamps: gaps, a missed-tick estimate, and
/// tick-vs-tickless mode detection via the coefficient of variation (CV)
/// of tick intervals. Port of `_tick_health_report`'s dict, whole-trace
/// scope only (V1's own `lo`/`hi` scoping is a UI cursor-range concern).
/// `EvidenceQuality::Heuristic` — `tick_count`/`avg_period_tu`/
/// `max_gap_tu` are directly measured, but `health`/`is_tickless` are
/// threshold classifications over them.
#[derive(Debug, Clone, PartialEq)]
pub struct TickHealthReport {
    pub tick_count: usize,
    pub avg_period_tu: i64,
    pub max_gap_tu: i64,
    pub large_gaps: Vec<LargeTickGap>,
    /// Every counted TICK interval (catch-up replays excluded), in order —
    /// V1's `tick_deltas`.
    pub tick_deltas: Vec<i64>,
    pub missed_estimate: i64,
    pub health: TickHealth,
    pub is_tickless: bool,
    pub tick_cv: f64,
    pub quality: EvidenceQuality,
}

/// Port of `_tick_health_report`. Two consecutive TICK rows sharing the
/// same parsed tick count are the same logical tick replayed by
/// `xTaskResumeAll()` catching up on pended ticks, not a second timer
/// IRQ — excluded from the delta/CV computation so a handful of these
/// catch-up replays can't inflate the CV enough to misclassify a real
/// tick-full trace as tickless, ported literally from V1's own
/// `prev_count == cur_count` skip.
pub fn tick_health_report(trace: &Trace) -> TickHealthReport {
    let times = &trace.tick_sti_times;
    let counts = &trace.tick_sti_counts;
    if times.is_empty() {
        return TickHealthReport {
            tick_count: 0,
            avg_period_tu: 0,
            max_gap_tu: 0,
            large_gaps: Vec::new(),
            tick_deltas: Vec::new(),
            missed_estimate: 0,
            health: TickHealth::Unknown,
            is_tickless: false,
            tick_cv: 0.0,
            quality: EvidenceQuality::Heuristic,
        };
    }

    let threshold = TICK_HEALTH_PERIOD as f64 * TICK_HEALTH_GAP_FACTOR;
    let mut large_gaps = Vec::new();
    let mut tick_deltas: Vec<i64> = Vec::new();
    let mut sum_delta: i64 = 0;
    let mut max_gap: i64 = 0;
    let mut missed_total: i64 = 0;

    for i in 1..times.len() {
        let prev_count = counts.get(i - 1).copied().flatten();
        let cur_count = counts.get(i).copied().flatten();
        if let (Some(p), Some(c)) = (prev_count, cur_count) {
            if p == c {
                continue; // catch-up replay of the same tick, not a real interval.
            }
        }
        let delta = times[i] - times[i - 1];
        tick_deltas.push(delta);
        sum_delta += delta;
        max_gap = max_gap.max(delta);
        if delta as f64 > threshold {
            let missed = (round_half_to_even(delta as f64 / TICK_HEALTH_PERIOD as f64) - 1).max(0);
            missed_total += missed;
            large_gaps.push(LargeTickGap {
                start_ns: times[i - 1],
                stop_ns: times[i],
                gap_tu: delta,
                missed,
            });
        }
    }

    let n = tick_deltas.len();
    let avg_period = if n > 0 {
        sum_delta as f64 / n as f64
    } else {
        TICK_HEALTH_PERIOD as f64
    };

    let tick_cv = if n > 1 && avg_period > 0.0 {
        let variance = tick_deltas
            .iter()
            .map(|&d| (d as f64 - avg_period).powi(2))
            .py_sum()
            / n as f64;
        // V1 writes `variance ** 0.5` — C `pow(v, 0.5)`, which can differ
        // from `sqrt` in the last bit; `powf` calls the same libm `pow`.
        variance.powf(0.5) / avg_period
    } else {
        0.0
    };
    let is_tickless = tick_cv > TICK_HEALTH_TICKLESS_CV;

    let health = if large_gaps.is_empty() {
        TickHealth::Good
    } else if max_gap as f64 / TICK_HEALTH_PERIOD as f64 > 10.0 {
        TickHealth::Critical
    } else {
        TickHealth::Warning
    };

    TickHealthReport {
        tick_count: times.len(),
        avg_period_tu: round_half_to_even(avg_period),
        max_gap_tu: max_gap,
        large_gaps,
        tick_deltas,
        missed_estimate: missed_total,
        health,
        is_tickless,
        tick_cv,
        quality: EvidenceQuality::Heuristic,
    }
}

/// One task's inter-arrival profile: `runs` is its slice count, the
/// summary is over the start-to-start gaps. Port of
/// `_inter_arrival_rows_export` (whole trace).
#[derive(Debug, Clone, PartialEq)]
pub struct InterArrivalRow {
    pub task_mk: String,
    pub label: String,
    pub runs: usize,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub trimmed_mean_ns: i64,
    pub max_ns: i64,
    pub jitter_ns: i64,
    pub sigma_ns: i64,
    pub p50_ns: i64,
    pub p95_ns: i64,
}

/// Tasks with two or more slices, by run count descending then label.
pub fn inter_arrival_rows(trace: &Trace) -> Vec<InterArrivalRow> {
    let mut rows: Vec<InterArrivalRow> = segments_by_merge_key(&trace.segments, &trace.symbols)
        .into_iter()
        .filter_map(|(mk, segs)| {
            if segs.len() < 2 || is_idle_or_tick(&mk, &trace.task_repr) {
                return None;
            }
            let owned: Vec<Segment> = segs.iter().map(|s| *(*s)).collect();
            let s = summarize_export_samples(&inter_arrival_samples_ns(&owned))?;
            let raw = trace.task_repr.get(&mk).map_or(mk.as_str(), String::as_str);
            Some(InterArrivalRow {
                label: task_display_name(raw),
                task_mk: mk,
                runs: segs.len(),
                min_ns: s.min_ns,
                avg_ns: s.avg_ns,
                trimmed_mean_ns: s.trimmed_mean_ns,
                max_ns: s.max_ns,
                jitter_ns: s.jitter_ns,
                sigma_ns: s.sigma_ns,
                p50_ns: s.p50_ns,
                p95_ns: s.p95_ns,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.runs
            .cmp(&a.runs)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    rows
}

/// A per-task summary row: merge key, display label, summary.
pub type TaskSummaryRow<T> = (String, String, T);

fn labelled<T>(trace: &Trace, map: HashMap<String, T>) -> Vec<TaskSummaryRow<T>> {
    let mut rows: Vec<TaskSummaryRow<T>> = map
        .into_iter()
        .filter(|(mk, _)| !is_idle_or_tick(mk, &trace.task_repr))
        .map(|(mk, s)| {
            let raw = trace.task_repr.get(&mk).map_or(mk.as_str(), String::as_str);
            (task_display_name(raw), mk, s)
        })
        .map(|(label, mk, s)| (mk, label, s))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

/// Dispatch-latency rows (zero latencies included): activations
/// descending, then label. Port of the Statistics "Dispatch / Scheduling
/// Latency" table (`_dispatch_latency_by_mk` + `_summarize_samples`).
pub fn dispatch_latency_rows(trace: &Trace) -> Vec<TaskSummaryRow<Vec<i64>>> {
    let mut rows = labelled(trace, dispatch_latency_samples_by_task(trace));
    rows.sort_by(|a, b| {
        b.2.len()
            .cmp(&a.2.len())
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    rows
}

/// `(switch-in time, latency)` of every dispatch per task: the slice that
/// answered each ready signal. Zero latencies are kept.
pub fn dispatch_latency_points_by_task(trace: &Trace) -> HashMap<String, Vec<(i64, i64)>> {
    let mut ready_by_mk: HashMap<&str, Vec<i64>> = HashMap::new();
    for (mk, &ready_ns) in &trace.task_create_times {
        ready_by_mk.entry(mk.as_str()).or_default().push(ready_ns);
    }
    for (mk, ready_ns) in &trace.task_resume_ready_signals {
        ready_by_mk.entry(mk.as_str()).or_default().push(*ready_ns);
    }
    let seg_by_mk: HashMap<String, Vec<&Segment>> =
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .collect();
    let mut out = HashMap::new();
    for (mk, ready_times) in ready_by_mk {
        let Some(segs) = seg_by_mk.get(mk) else {
            continue;
        };
        let mut pts: Vec<(i64, i64)> = ready_times
            .into_iter()
            .filter_map(|r| {
                let seg = segs
                    .iter()
                    .filter(|s| s.start >= r)
                    .min_by_key(|s| s.start)?;
                Some((seg.start, seg.start - r))
            })
            .collect();
        if !pts.is_empty() {
            pts.sort_by_key(|&(t, _)| t);
            out.insert(mk.to_string(), pts);
        }
    }
    out
}

/// Min, avg, max, jitter, σ, p50, p95, p99 of `samples`, zeros kept.
/// Port of `_summarize_samples`.
pub fn summarize_samples(samples: &[i64]) -> Option<[i64; 8]> {
    if samples.is_empty() {
        return None;
    }
    let mut v = samples.to_vec();
    v.sort_unstable();
    let n = v.len();
    let mean = v.iter().sum::<i64>() as f64 / n as f64;
    let var = v.iter().map(|&x| (x as f64 - mean).powi(2)).py_sum() / n as f64;
    let at = |p: f64| v[percentile_index(n, p)];
    Some([
        v[0],
        round_half_to_even(mean),
        v[n - 1],
        v[n - 1] - v[0],
        round_half_to_even(var.sqrt()),
        at(0.50),
        at(0.95),
        at(0.99),
    ])
}

/// Activation-latency rows: max descending, then avg descending, then
/// label (V1 `_activation_latency_rows` order).
pub fn activation_latency_rows(trace: &Trace) -> Vec<TaskSummaryRow<ActivationLatencySummary>> {
    let mut rows = labelled(trace, activation_latency_by_task(trace));
    rows.sort_by(|a, b| {
        b.2.max_ns
            .cmp(&a.2.max_ns)
            .then(b.2.avg_ns.cmp(&a.2.avg_ns))
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    rows
}

/// Ready-gap rows: longest descending, then total descending, then label
/// (V1 `_ready_gap_rows` order).
pub fn ready_gap_rows(trace: &Trace) -> Vec<TaskSummaryRow<ReadyGapSummary>> {
    let mut rows = labelled(trace, ready_gap_by_task(trace));
    rows.sort_by(|a, b| {
        b.2.longest_ns
            .cmp(&a.2.longest_ns)
            .then(b.2.total_ns.cmp(&a.2.total_ns))
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    rows
}

/// Effective timestamp grid: the GCD of the first 4,000 segment
/// boundaries (zero skipped), at least 1. Port of `_nominal_resolution`.
pub fn nominal_resolution(trace: &Trace) -> i64 {
    fn gcd(a: i64, b: i64) -> i64 {
        let (mut a, mut b) = (a.abs(), b.abs());
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    let (mut g, mut n) = (0i64, 0usize);
    'outer: for (_, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        for s in segs {
            for v in [s.start, s.end] {
                if v != 0 {
                    g = gcd(g, v);
                }
            }
            n += 1;
            if n >= 4000 || g == 1 {
                break 'outer;
            }
        }
    }
    g.max(1)
}

/// Every execution (`blocking = false`) or off-CPU gap sample of the
/// non-IDLE, non-TICK tasks, pooled. Port of `_all_timing_samples`.
pub fn pooled_timing_samples(trace: &Trace, blocking: bool) -> Vec<i64> {
    let mut out = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        if is_idle_or_tick(&mk, &trace.task_repr) {
            continue;
        }
        let owned: Vec<Segment> = segs.into_iter().cloned().collect();
        let segs = trace.without_cut_slices(&owned);
        out.extend(if blocking {
            blocking_samples_ns(&segs)
        } else {
            execution_samples_ns(&segs)
        });
    }
    out
}

/// A caveat when at least 15% of `samples` sit at or below the trace's
/// timestamp grid. Port of `_resolution_note`.
pub fn resolution_note(trace: &Trace, samples: &[i64]) -> Option<String> {
    if samples.is_empty() {
        return None;
    }
    let res = nominal_resolution(trace);
    if res <= 1 {
        return None;
    }
    let low = samples.iter().filter(|&&s| s <= res).count();
    let pct = 100.0 * low as f64 / samples.len() as f64;
    (pct >= 15.0).then(|| {
        format!(
            "{pct:.0}% of samples are at or below the ~{} timestamp grid; \
             tail percentiles near that value may be quantisation artefacts.",
            btf_core::format::time::format_time(res, trace.meta.time_scale())
        )
    })
}

/// One core's span split into running, IDLE, TICK and uncovered time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreTimeBreakdown {
    pub core: String,
    pub active_ns: i64,
    pub idle_ns: i64,
    pub tick_ns: i64,
    pub gap_ns: i64,
    pub span_ns: i64,
}

/// Port of `_core_time_breakdown` (whole trace).
pub fn core_time_breakdown(trace: &Trace) -> Vec<CoreTimeBreakdown> {
    let (lo, hi) = (trace.time_min, trace.time_max);
    let span = (hi - lo).max(1);
    trace
        .core_names
        .iter()
        .map(|core| {
            let (mut active, mut idle, mut tick, mut total) = (0, 0, 0, 0);
            for seg in trace.core_segs.get(core).map_or(&[][..], Vec::as_slice) {
                let (a, b) = (seg.start.max(lo), seg.end.min(hi));
                if a >= b {
                    continue;
                }
                let dur = b - a;
                let (_, _, name) = parse_task_name(trace.seg_task(seg));
                if is_idle_task_name(&name) {
                    idle += dur;
                } else if name.to_uppercase() == "TICK" {
                    tick += dur;
                } else {
                    active += dur;
                }
                total += dur;
            }
            CoreTimeBreakdown {
                core: core.clone(),
                active_ns: active,
                idle_ns: idle,
                tick_ns: tick,
                gap_ns: (span - total).max(0),
                span_ns: span,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_core::trace::Trace;

    fn fixture_trace() -> Trace {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        Trace::from_text(&text)
    }

    #[test]
    fn execution_samples_drops_zero_and_negative_durations() {
        let segs = vec![seg("A", 100, 200), seg("A", 200, 200)]; // second is zero-length
        assert_eq!(execution_samples_ns(&segs), vec![100]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_exec_time_for_a_specific_task() {
        // Cross-checked against the real V1 parser's
        // `_duration_stats(_exec_slice_samples(trace.seg_map_by_merge_key[mk]))`
        // for merge key "CS[10]": 175 samples, min=16 avg=83 max=301
        // p50=69 p90=174 p95=175 p99=301 p999=301 sigma=64 — see
        // `btf_analysis::tests::summarize_duration_samples_matches_v1s_golden_cs10_exec_time_exactly`
        // for the raw sample values themselves.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = execution_time_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has exec-time samples");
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
        assert_eq!(summary.quality, EvidenceQuality::Measured);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_overall_exec_time() {
        // Cross-checked the same way, over every segment in the trace:
        // 2899 samples, min=16 avg=191 max=20163 p50=116 p90=192 p95=300
        // p99=973 p999=19238 sigma=1122.
        let trace = fixture_trace();
        let summary = execution_time_overall(&trace).expect("2899 positive-duration segments");
        assert_eq!(summary.count, 2899);
        assert_eq!(summary.min, 16.0);
        assert_eq!(summary.avg, 191.0);
        assert_eq!(summary.max, 20_163.0);
        assert_eq!(summary.p50, 116.0);
        assert_eq!(summary.p90, 192.0);
        assert_eq!(summary.p95, 300.0);
        assert_eq!(summary.p99, 973.0);
        assert_eq!(summary.p999, Some(19_238.0));
        assert_eq!(summary.sigma, 1122.0);
    }

    #[test]
    fn blocking_samples_needs_at_least_two_segments() {
        assert!(blocking_samples_ns(&[seg("A", 100, 200)]).is_empty());
        assert!(blocking_samples_ns(&[]).is_empty());
    }

    #[test]
    fn blocking_samples_measure_end_to_start_not_start_to_start() {
        let segs = vec![seg("A", 100, 150), seg("A", 300, 350)];
        // inter-arrival would be 300-100=200; blocking is 300-150=150.
        assert_eq!(blocking_samples_ns(&segs), vec![150]);
        assert_eq!(inter_arrival_samples_ns(&segs), vec![200]);
    }

    #[test]
    fn blocking_samples_drop_non_positive_gaps() {
        // Overlapping/adjacent segments -> gap <= 0 -> dropped.
        let segs = vec![seg("A", 100, 200), seg("A", 150, 250)];
        assert!(blocking_samples_ns(&segs).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_blocking_time_for_a_specific_task() {
        // Cross-checked against the real V1 parser's
        // `_duration_stats(_blocking_time_samples(trace.seg_map_by_merge_key[mk]))`
        // for merge key "CS[10]": 174 samples, min=13 avg=218 max=1515
        // p50=36 p90=1251 p95=1261 p99=1424 p999=1515 sigma=423.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = blocking_time_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has blocking-time samples");
        assert_eq!(summary.count, 174);
        assert_eq!(summary.min, 13.0);
        assert_eq!(summary.avg, 218.0);
        assert_eq!(summary.max, 1515.0);
        assert_eq!(summary.p50, 36.0);
        assert_eq!(summary.p90, 1251.0);
        assert_eq!(summary.p95, 1261.0);
        assert_eq!(summary.p99, 1424.0);
        assert_eq!(summary.p999, Some(1515.0));
        assert_eq!(summary.sigma, 423.0);
    }

    #[test]
    fn response_samples_first_dispatch_is_its_own_execution_duration() {
        let segs = vec![seg("A", 100, 150)];
        assert_eq!(response_samples_ns(&segs), vec![50]);
    }

    #[test]
    fn response_samples_later_dispatch_is_end_to_previous_end() {
        let segs = vec![seg("A", 100, 150), seg("A", 300, 400)];
        // First: 150-100=50. Second: 400 - (previous end 150) = 250 —
        // includes this dispatch's own 100ns execution *plus* the 150ns
        // gap after the previous one, unlike blocking (gap only) or
        // inter-arrival (start-to-start).
        assert_eq!(response_samples_ns(&segs), vec![50, 250]);
        assert_eq!(blocking_samples_ns(&segs), vec![150]);
        assert_eq!(inter_arrival_samples_ns(&segs), vec![200]);
    }

    #[test]
    fn response_samples_drops_non_positive_durations_but_still_advances_prev_end() {
        let segs = vec![
            seg("A", 100, 150),
            seg("A", 140, 145), // starts before previous ended -> non-positive "ready" gap dropped
            seg("A", 200, 260), // anchored to the *previous* segment's own end (145), not skipped back to 150
        ];
        assert_eq!(response_samples_ns(&segs), vec![50, 115]); // [150-100, 260-145]
    }

    #[test]
    fn real_fixture_matches_v1s_golden_response_time_for_a_specific_task() {
        // Cross-checked against the real V1 parser's actual
        // `analyze_response_times(harvest_ux_events(trace))` output (not a
        // hand re-derivation) for merge key "CS[10]": 175 samples, min=29
        // avg=299 max=1653 p50=129 p90=1299 p95=1391 p99=1562 p999=1653
        // sigma=440.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = response_time_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has response-time samples");
        assert_eq!(summary.count, 175);
        assert_eq!(summary.min, 29.0);
        assert_eq!(summary.avg, 299.0);
        assert_eq!(summary.max, 1653.0);
        assert_eq!(summary.p50, 129.0);
        assert_eq!(summary.p90, 1299.0);
        assert_eq!(summary.p95, 1391.0);
        assert_eq!(summary.p99, 1562.0);
        assert_eq!(summary.p999, Some(1653.0));
        assert_eq!(summary.sigma, 440.0);
        assert_eq!(summary.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn dispatch_latency_pairs_a_ready_signal_with_the_next_segment_start() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,task_create\n\
1100,Core_0,0,T,Worker[1],0,preempt,\n\
1400,Core_0,0,STI,task,0,trigger,resume Worker[1]\n\
1500,Core_0,0,T,Worker[1],0,resume,\n\
1600,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let mk = btf_core::format::task_name::task_merge_key("Worker[1]");
        let by_task = dispatch_latency_by_task(&trace);
        let summary = by_task
            .get(&mk)
            .expect("Worker[1] has dispatch-latency samples");
        // Two ready signals: task_create at 1000 -> earliest segment start
        // at/after 1000 is 1000 itself, latency 0; resume-note ready at
        // 1400 -> next segment start is 1500, latency 100.
        // `dispatch_latency_by_task` itself keeps a zero latency (V1's own
        // `_add` only rejects *negative* latencies — a same-instant
        // dispatch is a real, valid measurement at that layer), but
        // `summarize_duration_samples` — same as V1's own downstream
        // `_duration_stats` — filters samples to `> 0` before computing
        // any statistic, so the zero never surfaces in the returned
        // `MetricSummary` regardless: only the 100ns sample survives.
        assert_eq!(summary.count, 1);
        assert_eq!(summary.min, 100.0);
        assert_eq!(summary.max, 100.0);
    }

    #[test]
    fn dispatch_latency_ignores_a_task_with_no_segments_at_all() {
        // A resume-ready signal for a task that's created but never
        // scheduled has nothing to pair with -> no MetricSummary at all
        // (not a zero-sample one), matching `summarize_duration_samples`
        // returning `None` for an empty sample list.
        let text = "1000,Core_0,0,STI,task,0,trigger,resume Ghost[1]\n";
        let trace = Trace::from_text(text);
        let mk = btf_core::format::task_name::task_merge_key("Ghost[1]");
        let by_task = dispatch_latency_by_task(&trace);
        assert!(!by_task.contains_key(&mk));
    }

    #[test]
    fn real_fixture_matches_v1s_golden_dispatch_latency_for_a_specific_task() {
        // Cross-checked against the real V1 parser's actual
        // `_dispatch_latency_by_mk(trace)` output for merge key "SR0[97]"
        // (the task with the most dispatch-latency samples in this
        // fixture): 5 samples = [738, 35, 211, 182, 160], min=35 avg=265
        // max=738 p50=182 sigma=244.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("SR0[97]");
        let by_task = dispatch_latency_by_task(&trace);
        let summary = by_task
            .get(&mk)
            .expect("SR0[97] has dispatch-latency samples");
        assert_eq!(summary.count, 5);
        assert_eq!(summary.min, 35.0);
        assert_eq!(summary.avg, 265.0);
        assert_eq!(summary.max, 738.0);
        assert_eq!(summary.p50, 182.0);
        assert_eq!(summary.sigma, 244.0);
        assert_eq!(summary.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_total_dispatch_latency_sample_count() {
        // The live V1 parser's `_dispatch_latency_by_mk(trace)` produces
        // 67 samples total across all 59 merge keys (59 task_create ready
        // signals + 8 resume-note ready signals, all of which found a
        // matching segment — none dropped).
        let trace = fixture_trace();
        let by_task = dispatch_latency_by_task(&trace);
        let total: u64 = by_task.values().map(|s| s.count).sum();
        assert_eq!(total, 67);
    }

    #[test]
    fn inter_arrival_samples_drops_non_positive_gaps_and_sorts_first() {
        let segs = vec![
            seg("A", 200, 250),
            seg("A", 100, 150), // out of order on purpose
            seg("A", 200, 260), // duplicate start -> zero gap, dropped
        ];
        assert_eq!(inter_arrival_samples_ns(&segs), vec![100]); // 200 - 100
    }

    #[test]
    fn real_fixture_matches_v1s_golden_inter_arrival_time_for_a_specific_task() {
        // Cross-checked against the real V1 parser's
        // `_duration_stats(_inter_arrival_samples(trace.seg_map_by_merge_key[mk]))`
        // for merge key "CS[10]": 174 samples (175 dispatches -> 174 gaps),
        // min=29 avg=301 max=1715 p50=106 p90=1390 p95=1404 p99=1684
        // p999=1715 sigma=464.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = inter_arrival_time_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has inter-arrival samples");
        assert_eq!(summary.count, 174);
        assert_eq!(summary.min, 29.0);
        assert_eq!(summary.avg, 301.0);
        assert_eq!(summary.max, 1715.0);
        assert_eq!(summary.p50, 106.0);
        assert_eq!(summary.p90, 1390.0);
        assert_eq!(summary.p95, 1404.0);
        assert_eq!(summary.p99, 1684.0);
        assert_eq!(summary.p999, Some(1715.0));
        assert_eq!(summary.sigma, 464.0);
    }

    #[test]
    fn period_by_task_requires_at_least_three_gaps() {
        // Two segments -> one gap -> below PERIOD_MIN_GAPS (3) -> no entry.
        let segs = vec![seg("A", 0, 10), seg("A", 100, 110)];
        assert!(summarize_period(&period_samples_ns(&segs), EvidenceQuality::Heuristic).is_none());
    }

    #[test]
    fn period_by_task_excludes_idle_and_tick() {
        let text = "\
1000,Core_0,0,T,idle,0,resume,\n\
1010,Core_0,0,T,idle,0,preempt,\n\
2000,Core_0,0,T,idle,0,resume,\n\
2010,Core_0,0,T,idle,0,preempt,\n\
3000,Core_0,0,T,idle,0,resume,\n\
3010,Core_0,0,T,idle,0,preempt,\n\
4000,Core_0,0,T,idle,0,resume,\n\
4010,Core_0,0,T,idle,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        // idle has 4 segments -> 3 gaps -> would otherwise qualify.
        assert!(period_by_task(&trace).is_empty());
    }

    #[test]
    fn period_summary_falls_back_to_rounded_mean_when_the_median_gap_is_non_positive() {
        // Never reachable through `period_by_task` itself
        // (`inter_arrival_samples_ns` already filters gaps to `> 0`, so a
        // sorted all-positive list can never have a non-positive median)
        // — `summarize_period` is called directly with a hand-built slice
        // to exercise the fallback branch V1's own code still has to
        // guard against.
        let gaps = [-5i64, -5, -5, 100]; // sorted median (index 1) is -5 <= 0.
        let summary = summarize_period(&gaps, EvidenceQuality::Heuristic).unwrap();
        // Falls back to the rounded mean: (-5-5-5+100)/4 = 21.25 -> 21.
        assert_eq!(summary.expected, 21.0);
    }

    #[test]
    fn period_summary_expected_fallback_floors_at_one_when_the_mean_also_rounds_to_zero() {
        let gaps = [-1i64, -1, 1, 1]; // median (index 1) is -1 <= 0; mean is 0.
        let summary = summarize_period(&gaps, EvidenceQuality::Heuristic).unwrap();
        assert_eq!(summary.expected, 1.0); // rounded mean is 0 -> "or 1" fallback.
    }

    #[test]
    fn real_fixture_matches_v1s_golden_period_for_a_specific_task() {
        // Cross-checked against the real V1 parser's actual
        // `analyze_task_periods(harvest_ux_events(trace))` output for
        // merge key "CS[10]": n=174 expected=106 min=29 avg=301 max=1715
        // p95=1404 p99=1684 jitter=1686 rms=503 cv=1.5445 missed=65
        // extra=75 burst=0.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = period_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has a period summary");
        assert_eq!(summary.count, 174);
        assert_eq!(summary.expected, 106.0);
        assert_eq!(summary.min, 29.0);
        assert_eq!(summary.avg, 301.0);
        assert_eq!(summary.max, 1715.0);
        assert_eq!(summary.p95, 1404.0);
        assert_eq!(summary.p99, 1684.0);
        assert_eq!(summary.jitter, 1686.0);
        assert_eq!(summary.rms, 503.0);
        assert_eq!(summary.cv, 1.5445);
        assert_eq!(summary.missed, 65);
        assert_eq!(summary.extra, 75);
        assert_eq!(summary.burst, 0);
        assert_eq!(summary.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_period_row_count() {
        // The live V1 parser's `analyze_task_periods` produces 53 rows
        // for this fixture (out of 59 tasks — the rest are IDLE/TICK or
        // have fewer than 3 inter-arrival gaps).
        let trace = fixture_trace();
        let by_task = period_by_task(&trace);
        assert_eq!(by_task.len(), 53);
    }

    #[test]
    fn activation_latency_is_zero_for_a_perfect_periodic_grid() {
        let text = "\
100,Core_0,0,T,Worker[1],0,resume,\n\
110,Core_0,0,T,Worker[1],0,preempt,\n\
200,Core_0,0,T,Worker[1],0,resume,\n\
210,Core_0,0,T,Worker[1],0,preempt,\n\
300,Core_0,0,T,Worker[1],0,resume,\n\
310,Core_0,0,T,Worker[1],0,preempt,\n\
400,Core_0,0,T,Worker[1],0,resume,\n\
410,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let mk = btf_core::format::task_name::task_merge_key("Worker[1]");
        let by_task = activation_latency_by_task(&trace);
        let summary = by_task
            .get(&mk)
            .expect("three inter-arrival events qualify");
        assert_eq!(summary.count, 3);
        assert_eq!(summary.min_ns, 0);
        assert_eq!(summary.avg_ns, 0);
        assert_eq!(summary.max_ns, 0);
        assert_eq!(summary.jitter_ns, 0);
        assert_eq!(summary.sigma_ns, 0);
        assert_eq!(summary.p50_ns, 0);
        assert_eq!(summary.p95_ns, 0);
        assert_eq!(summary.p99_ns, 0);
        assert_eq!(summary.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_activation_latency_for_cs10() {
        // Cross-checked against the real V1 parser's actual
        // `_activation_latency_rows(trace, prepare_ux_events(trace))`
        // numeric core for CS[10]: 174 fitted-grid error samples with
        // period 106ns, min=0 avg=26 max=52 jitter=52 sigma=15,
        // p50=27 p95=49 p99=52.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = activation_latency_by_task(&trace);
        let summary = by_task
            .get(&mk)
            .expect("CS[10] has activation-latency samples");
        assert_eq!(summary.count, 174);
        assert_eq!(summary.min_ns, 0);
        assert_eq!(summary.avg_ns, 26);
        assert_eq!(summary.max_ns, 52);
        assert_eq!(summary.jitter_ns, 52);
        assert_eq!(summary.sigma_ns, 15);
        assert_eq!(summary.p50_ns, 27);
        assert_eq!(summary.p95_ns, 49);
        assert_eq!(summary.p99_ns, 52);
        assert_eq!(summary.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_activation_latency_row_count() {
        // The live V1 `_activation_latency_rows` produces 53 rows for
        // this fixture, one for every task that also qualified for the
        // period analysis used to fit its grid.
        let trace = fixture_trace();
        assert_eq!(activation_latency_by_task(&trace).len(), 53);
    }

    #[test]
    fn ready_gap_excludes_a_gap_filled_by_idle_time() {
        let text = "\
0,Core_0,0,T,Worker[1],0,resume,\n\
10,Core_0,0,T,Worker[1],0,preempt,\n\
10,Core_0,0,T,idle0,0,resume,\n\
50,Core_0,0,T,idle0,0,preempt,\n\
50,Core_0,0,T,Worker[1],0,resume,\n\
60,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        assert!(ready_gap_by_task(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_ready_gap_for_cs10() {
        // Cross-checked against the real V1 parser's actual
        // `_ready_gap_rows(trace)` output for CS[10].
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = ready_gap_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has ready gaps");
        assert_eq!(summary.count, 173);
        assert_eq!(summary.longest_ns, 1515);
        assert_eq!(summary.total_ns, 37712);
        assert_eq!(summary.avg_ns, 218);
        assert_eq!(summary.p95_ns, 1261);
        assert!((summary.preempt_pct - 96.974_437_844_717_85).abs() < 1e-12);
        assert_eq!(summary.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_offcpu_classification_and_ready_gap_counts() {
        // Live V1 `_classify_offcpu_gaps`: 1425 preempted, 61 blocked,
        // 6 suspended, 16 period_wait, 1254 unknown across 54 tasks.
        // `_ready_gap_rows` also has 54 rows for this fixture.
        let trace = fixture_trace();
        let classified = classify_offcpu_gaps(&trace);
        assert_eq!(classified.len(), 54);
        let mut counts = [0usize; 5];
        for gap in classified.values().flatten() {
            let index = match gap.kind {
                OffCpuGapKind::Preempted => 0,
                OffCpuGapKind::Blocked => 1,
                OffCpuGapKind::Suspended => 2,
                OffCpuGapKind::PeriodWait => 3,
                OffCpuGapKind::Unknown => 4,
            };
            counts[index] += 1;
        }
        assert_eq!(counts, [1425, 61, 6, 16, 1254]);
        assert_eq!(ready_gap_by_task(&trace).len(), 54);
    }

    #[test]
    fn deadline_budget_analysis_is_empty_without_configuration() {
        let trace = fixture_trace();
        let analysis = deadline_budget_analysis(&trace, 0.0, &HashMap::new());
        assert!(analysis.slice_violations.is_empty());
        assert!(analysis.cpu_violations.is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_deadline_and_cpu_budget_violations() {
        // Live V1 `_deadline_violations(trace, 5.0,
        // {"CS[10]": 100_000})`: 67 slice violations and 4 CPU-budget
        // violations. The three worst CS[10] slices are 301 native us;
        // the top CPU row is Med[93] at 17.814263517921884%.
        let trace = fixture_trace();
        let deadlines = HashMap::from([("CS[10]".to_string(), 100_000i64)]);
        let analysis = deadline_budget_analysis(&trace, 5.0, &deadlines);
        assert_eq!(analysis.slice_violations.len(), 67);
        assert_eq!(analysis.cpu_violations.len(), 4);

        let cs10 = btf_core::format::task_name::task_merge_key("CS[10]");
        let worst = &analysis.slice_violations[0];
        assert_eq!(worst.task_mk, cs10);
        assert_eq!(worst.start_ns, 1_024_353);
        assert_eq!(worst.duration_tu, 301);
        assert_eq!(worst.limit_tu, 100.0);
        assert_eq!(worst.over_by_tu, 201.0);
        assert_eq!(worst.quality, EvidenceQuality::Configured);

        let med = btf_core::format::task_name::task_merge_key("Med[93]");
        assert_eq!(analysis.cpu_violations[0].task_mk, med);
        assert!((analysis.cpu_violations[0].cpu_pct - 17.814_263_517_921_884).abs() < 1e-12);
        assert_eq!(analysis.cpu_violations[0].budget_pct, 5.0);
        assert_eq!(
            analysis.cpu_violations[0].quality,
            EvidenceQuality::Configured
        );
    }

    #[test]
    fn jitter_and_cv_of_a_single_repeated_value_is_zero() {
        assert_eq!(jitter_and_cv(&[100, 100, 100]), Some((0, 0.0)));
    }

    #[test]
    fn jitter_and_cv_of_empty_or_all_non_positive_is_none() {
        assert_eq!(jitter_and_cv(&[]), None);
        assert_eq!(jitter_and_cv(&[0, -5]), None);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_jitter_for_a_specific_task() {
        // Cross-checked against the real V1 parser's actual
        // `unified_jitter(harvest_ux_events(trace), dispatch_by_mk)`
        // output for merge key "CS[10]": exec=285/0.7676,
        // block=1502/1.9429, inter=1686/1.5445, response=1624/1.4708,
        // dispatch=0/0.0 (only 1 dispatch-latency sample), and —
        // confirming the wakeup==block identity — wakeup=1502/1.9429,
        // identical to block.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("CS[10]");
        let by_task = jitter_by_task(&trace);
        let summary = by_task.get(&mk).expect("CS[10] has a jitter summary");
        assert_eq!(summary.exec_jitter_ns, 285);
        assert_eq!(summary.exec_cv, 0.7676);
        assert_eq!(summary.block_jitter_ns, 1502);
        assert_eq!(summary.block_cv, 1.9429);
        assert_eq!(summary.inter_jitter_ns, 1686);
        assert_eq!(summary.inter_cv, 1.5445);
        assert_eq!(summary.response_jitter_ns, 1624);
        assert_eq!(summary.response_cv, 1.4708);
        assert_eq!(summary.dispatch_jitter_ns, 0);
        assert_eq!(summary.dispatch_cv, 0.0);
        assert_eq!(summary.wakeup_jitter_ns, summary.block_jitter_ns);
        assert_eq!(summary.wakeup_cv, summary.block_cv);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_jitter_for_an_idle_task() {
        // Cross-checked the same way for merge key "IDLE0[2]": excluded
        // from exec/block/inter/response/wakeup (IDLE, per
        // `_harvest_ux_events_from_segments`'s own exclusion) but still
        // gets a row because `_dispatch_latency_by_mk` has no such
        // filter — with exactly one dispatch-latency sample, its own
        // jitter is 0.
        let trace = fixture_trace();
        let mk = btf_core::format::task_name::task_merge_key("IDLE0[2]");
        let by_task = jitter_by_task(&trace);
        let summary = by_task.get(&mk).expect("IDLE0[2] has a jitter summary");
        assert_eq!(summary.exec_jitter_ns, 0);
        assert_eq!(summary.exec_cv, 0.0);
        assert_eq!(summary.block_jitter_ns, 0);
        assert_eq!(summary.inter_jitter_ns, 0);
        assert_eq!(summary.response_jitter_ns, 0);
        assert_eq!(summary.dispatch_jitter_ns, 0);
        assert_eq!(summary.dispatch_cv, 0.0);
        assert_eq!(summary.wakeup_jitter_ns, 0);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_jitter_row_count() {
        // The live V1 parser's `unified_jitter` produces 59 rows for this
        // fixture — every task, including IDLE0[2]/IDLE1[3], each of
        // which has a dispatch-latency sample keeping their row from
        // being empty in all six categories.
        let trace = fixture_trace();
        let by_task = jitter_by_task(&trace);
        assert_eq!(by_task.len(), 59);
    }

    #[test]
    fn switch_overhead_needs_at_least_two_segments_on_a_core() {
        let text = "1000,Core_0,0,T,A,0,resume,\n2000,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(switch_overhead_by_core(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_switch_overhead_exactly() {
        // Cross-checked against the real V1 parser's actual
        // `_switch_overhead_rows(trace)` output: two rows, in
        // `core_names` order —
        // ("Core_0", 1728, 11, 14, 17, 23444, 7.884417479972826) and
        // ("Core_1", 1169, 11, 14, 17, 16276, 5.473757844396763). Their
        // switch counts (1728 + 1169 = 2897) also match
        // `Trace.context_switches` exactly — a cross-check the golden
        // dump itself doesn't assert, but this test does, since both
        // numbers come from the same underlying gaps.
        let trace = fixture_trace();
        let rows = switch_overhead_by_core(&trace);
        assert_eq!(rows.len(), 2);

        assert_eq!(&*rows[0].core, "Core_0");
        assert_eq!(rows[0].switches, 1728);
        assert_eq!(rows[0].min_ns, 11);
        assert_eq!(rows[0].avg_ns, 14);
        assert_eq!(rows[0].max_ns, 17);
        assert_eq!(rows[0].total_ns, 23444);
        assert!((rows[0].pct_of_span - 7.884_417_479_972_826).abs() < 1e-9);
        assert_eq!(rows[0].quality, EvidenceQuality::Measured);

        assert_eq!(&*rows[1].core, "Core_1");
        assert_eq!(rows[1].switches, 1169);
        assert_eq!(rows[1].min_ns, 11);
        assert_eq!(rows[1].avg_ns, 14);
        assert_eq!(rows[1].max_ns, 17);
        assert_eq!(rows[1].total_ns, 16276);
        assert!((rows[1].pct_of_span - 5.473_757_844_396_763).abs() < 1e-9);

        let total_switches: usize = rows.iter().map(|r| r.switches).sum();
        assert_eq!(total_switches, trace.context_switches);
    }

    #[test]
    fn idle_analysis_of_a_trace_with_no_idle_segments_is_empty() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1100,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let analysis = idle_analysis(&trace);
        assert!(analysis.rows.is_empty());
        assert_eq!(analysis.all_idle_span_ns, 0);
    }

    #[test]
    fn idle_analysis_finds_the_longest_all_cores_idle_window() {
        // "idle0"/"idle1" (not the bare "idle") deliberately — the same
        // raw string on two different cores would collide in the
        // segment-reconstruction state machine (`open_seg` is keyed by
        // raw task name, not per-core), which would silently produce the
        // wrong segments for *this specific test's own input*, not a
        // bug in `idle_analysis` itself. Real traces use a per-core IDLE
        // name for exactly this reason (see the golden fixture's own
        // "IDLE0[2]"/"IDLE1[3]").
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1100,Core_0,0,T,Worker[1],0,preempt,\n\
1100,Core_0,0,T,idle0,0,resume,\n\
1300,Core_0,0,T,idle0,0,preempt,\n\
1000,Core_1,0,T,idle1,0,resume,\n\
1200,Core_1,0,T,idle1,0,preempt,\n\
1200,Core_1,0,T,Worker[2],0,resume,\n\
1300,Core_1,0,T,Worker[2],0,preempt,\n\
";
        // Core_0 idle: [1100,1300). Core_1 idle: [1000,1200). Overlap
        // (both idle at once): [1100,1200), a 100ns window.
        let trace = Trace::from_text(text);
        let analysis = idle_analysis(&trace);
        assert_eq!(analysis.all_idle_span_ns, 100);
        assert_eq!(analysis.all_idle_start_ns, 1100);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_idle_analysis_exactly() {
        // Cross-checked against the real V1 parser's actual
        // `_idle_analysis_rows(trace)` output: two rows, most-idle-first —
        // ("Core_1", 164527, 19193, 1251185, 49, 18993) and
        // ("Core_0", 66816, 20163, 1290473, 31, 19986) — and an
        // all-cores-idle window of 19157ns starting at 1251221.
        let trace = fixture_trace();
        let analysis = idle_analysis(&trace);
        assert_eq!(analysis.rows.len(), 2);

        assert_eq!(analysis.rows[0].core, "Core_1");
        assert_eq!(analysis.rows[0].total_ns, 164527);
        assert_eq!(analysis.rows[0].longest_ns, 19193);
        assert_eq!(analysis.rows[0].longest_start_ns, 1251185);
        assert_eq!(analysis.rows[0].fragments, 49);
        assert_eq!(analysis.rows[0].p95_ns, 18993);
        assert_eq!(analysis.rows[0].quality, EvidenceQuality::Measured);

        assert_eq!(analysis.rows[1].core, "Core_0");
        assert_eq!(analysis.rows[1].total_ns, 66816);
        assert_eq!(analysis.rows[1].longest_ns, 20163);
        assert_eq!(analysis.rows[1].longest_start_ns, 1290473);
        assert_eq!(analysis.rows[1].fragments, 31);
        assert_eq!(analysis.rows[1].p95_ns, 19986);

        assert_eq!(analysis.all_idle_span_ns, 19157);
        assert_eq!(analysis.all_idle_start_ns, 1251221);
    }

    #[test]
    fn tick_health_report_of_an_empty_trace_is_unknown() {
        let report = tick_health_report(&Trace::from_text(""));
        assert_eq!(report.tick_count, 0);
        assert_eq!(report.health, TickHealth::Unknown);
        assert!(report.large_gaps.is_empty());
        assert_eq!(report.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn tick_health_report_flags_a_large_gap_and_catch_up_replays() {
        // Confirmed directly against the live V1 function before writing
        // these assertions. Ticks 0,1000,2000 are a normal ~1000-unit
        // cadence; ticks at 2500 and 3000 both report count 2 again (a
        // catch-up replay of the same logical tick — `xTaskResumeAll()`
        // pending-tick replay, not a second timer IRQ) and are excluded
        // from the delta/CV computation entirely, so the interval from
        // 3000 to the next real tick at 8000 (count 3) is a genuine
        // 5000-unit gap — well past the 2000-unit threshold
        // (`TICK_HEALTH_PERIOD * TICK_HEALTH_GAP_FACTOR`) — followed by a
        // final normal tick at 9000 (count 4).
        let text = "\
0,Core_0,0,STI,TICK,0,trigger,0\n\
1000,Core_0,0,STI,TICK,0,trigger,1\n\
2000,Core_0,0,STI,TICK,0,trigger,2\n\
2500,Core_0,0,STI,TICK,0,trigger,2\n\
3000,Core_0,0,STI,TICK,0,trigger,2\n\
8000,Core_0,0,STI,TICK,0,trigger,3\n\
9000,Core_0,0,STI,TICK,0,trigger,4\n\
";
        let trace = Trace::from_text(text);
        let report = tick_health_report(&trace);
        assert_eq!(report.tick_count, 7);
        assert_eq!(report.avg_period_tu, 2_000);
        assert_eq!(report.max_gap_tu, 5_000);
        assert_eq!(report.large_gaps.len(), 1);
        assert_eq!(report.large_gaps[0].start_ns, 3_000);
        assert_eq!(report.large_gaps[0].stop_ns, 8_000);
        assert_eq!(report.large_gaps[0].gap_tu, 5_000);
        assert_eq!(report.large_gaps[0].missed, 4);
        assert_eq!(report.missed_estimate, 4);
        assert_eq!(report.health, TickHealth::Warning);
        assert!(report.is_tickless);
        assert!((report.tick_cv - 0.866_025_403_784_438_6).abs() < 1e-9);
        assert_eq!(report.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_tick_health_report_exactly() {
        // Live V1 `_tick_health_report(trace)`: 321 ticks, avg period 996
        // (rounded), max gap 1051 (well under the 2000-unit threshold, so
        // no large gaps at all and health stays "good"), CV ≈ 0.020004
        // (well under the 0.05 tickless threshold).
        let trace = fixture_trace();
        let report = tick_health_report(&trace);
        assert_eq!(report.tick_count, 321);
        assert_eq!(report.avg_period_tu, 996);
        assert_eq!(report.max_gap_tu, 1_051);
        assert!(report.large_gaps.is_empty());
        assert_eq!(report.missed_estimate, 0);
        assert_eq!(report.health, TickHealth::Good);
        assert!(!report.is_tickless);
        assert!((report.tick_cv - 0.020_004_063_000_708_314).abs() < 1e-9);
        assert_eq!(report.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn exec_slice_rows_of_a_trace_with_no_span_is_empty() {
        assert!(exec_slice_rows(&Trace::from_text("")).is_empty());
    }

    #[test]
    fn exec_slice_rows_computes_cpu_share_and_the_export_summary() {
        // A runs three slices of 100, 200, 300 native units, each
        // separated by a 1-unit gap (a preempt immediately followed by a
        // resume of the *same* task at the identical timestamp would
        // reopen the same segment instead of starting a new one — the
        // same same-tick trap documented elsewhere in this crate for
        // segment/migration reconstruction). Confirmed against the live
        // V1 function directly: span is 602 (0 to 602), so cpu_pct is
        // 99.668%, not a clean 100%. min=100, max=300, avg=200,
        // jitter=200. With n=3, `trim_n = floor(3*0.05) = 0`, so the
        // trimmed mean equals the plain mean here (no real trimming with
        // this few samples).
        let text = "\
0,Core_0,0,T,A,0,resume,\n\
100,Core_0,0,T,A,0,preempt,\n\
101,Core_0,0,T,A,0,resume,\n\
301,Core_0,0,T,A,0,preempt,\n\
302,Core_0,0,T,A,0,resume,\n\
602,Core_0,0,T,A,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = exec_slice_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "A");
        assert_eq!(rows[0].count, 3);
        assert!((rows[0].cpu_pct - 99.667_774_086_378_74).abs() < 1e-9);
        assert_eq!(rows[0].min_ns, 100);
        assert_eq!(rows[0].avg_ns, 200);
        assert_eq!(rows[0].trimmed_mean_ns, 200);
        assert_eq!(rows[0].max_ns, 300);
        assert_eq!(rows[0].jitter_ns, 200);
        assert_eq!(rows[0].p50_ns, 200);
        assert_eq!(rows[0].quality, EvidenceQuality::Measured);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_exec_slice_rows_exactly() {
        // Live V1 `_exec_slice_rows_export(trace)`: 57 rows, top by CPU
        // share is Med[93] (already the same task/count `task_cpu`'s own
        // golden test established — this is a genuinely different combined
        // shape, not a duplicate metric, so it gets its own full check).
        let trace = fixture_trace();
        let rows = exec_slice_rows(&trace);
        assert_eq!(rows.len(), 57);

        assert_eq!(rows[0].label, "Med[93]");
        assert_eq!(rows[0].count, 445);
        assert!((rows[0].cpu_pct - 17.814_263_517_921_884).abs() < 1e-9);
        assert_eq!(rows[0].min_ns, 51);
        assert_eq!(rows[0].avg_ns, 119);
        assert_eq!(rows[0].trimmed_mean_ns, 119);
        assert_eq!(rows[0].max_ns, 201);
        assert_eq!(rows[0].jitter_ns, 150);
        assert_eq!(rows[0].sigma_ns, 13);
        assert_eq!(rows[0].p50_ns, 117);
        assert_eq!(rows[0].p95_ns, 140);
        assert_eq!(rows[0].quality, EvidenceQuality::Measured);
    }

    #[test]
    fn blocking_rows_needs_at_least_two_segments() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(blocking_rows(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_blocking_rows_exactly() {
        // Live V1 `_blocking_time_rows_export(trace)`: 54 rows, top by
        // sample count is Med[93] again (444 blocking gaps).
        let trace = fixture_trace();
        let rows = blocking_rows(&trace);
        assert_eq!(rows.len(), 54);

        assert_eq!(rows[0].label, "Med[93]");
        assert_eq!(rows[0].count, 444);
        assert_eq!(rows[0].min_ns, 13);
        assert_eq!(rows[0].avg_ns, 112);
        assert_eq!(rows[0].trimmed_mean_ns, 13);
        assert_eq!(rows[0].max_ns, 9_135);
        assert_eq!(rows[0].jitter_ns, 9_122);
        assert_eq!(rows[0].sigma_ns, 873);
        assert_eq!(rows[0].p50_ns, 13);
        assert_eq!(rows[0].p95_ns, 14);
        assert_eq!(rows[0].quality, EvidenceQuality::Measured);
    }

    fn seg(_task: &str, start: i64, end: i64) -> Segment {
        Segment {
            task: btf_core::symbols::TaskId(0),
            start,
            end,
            core: btf_core::symbols::CoreId(0),
        }
    }
}
