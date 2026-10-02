//! Scheduling / SMP analysis.
//!
//! core utilization (+ over time), task CPU, task × core, migrations, core
//! pairs, affinity, preemption (+ matrix), concurrency, switch reason,
//! scheduling load over time, priority inheritance.
//!
//! All Phase-5 scheduling metrics are implemented, including the distinct
//! UX-event preemption matrix and the narrower preemption-chain analysis.

use std::collections::HashMap;

use btf_core::format::task_name::{
    is_idle_task_name, parse_task_name, task_display_name, task_merge_key,
};
use btf_core::format::time::format_time_web;
use btf_core::numeric::round_half_to_even;
use btf_core::numeric::PySum;
use btf_core::parser::migrations::segments_by_merge_key;
use btf_core::parser::migrations::Migration;
use btf_core::parser::priority::PriorityEpisode;
use btf_core::parser::segments::Segment;
use btf_core::parser::Sym;
use btf_core::trace::{core_sort_key, Trace};

use crate::timing::{classify_offcpu_gaps, OffCpuGapKind};
use crate::{core_util_stddev, gini_coefficient, EvidenceQuality};

fn is_idle_or_tick(mk: &str, trace: &Trace) -> bool {
    let raw = trace.task_repr.get(mk).map(String::as_str).unwrap_or(mk);
    let (_, _, name) = parse_task_name(raw);
    name == "TICK" || is_idle_task_name(&name)
}

/// Whole-trace active utilization for one core. `active_tu` is expressed in
/// the trace's native time unit; `pct` divides it by the drawable trace span.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreUtilizationRow {
    pub core: String,
    pub active_tu: i64,
    pub pct: f64,
    pub quality: EvidenceQuality,
}

/// Per-core utilization excluding IDLE and TICK segments. Rows follow
/// `Trace.core_names`' numeric core order. Port of `_core_util_pct_rows`'s
/// whole-trace path and the parse-time `core_util_pct` cache it consumes.
pub fn core_utilization(trace: &Trace) -> Vec<CoreUtilizationRow> {
    let span = trace.time_max - trace.time_min;
    if span <= 0 {
        return Vec::new();
    }
    trace
        .core_names
        .iter()
        .map(|core| {
            let active_tu = trace
                .core_segs
                .get(core)
                .into_iter()
                .flatten()
                .filter(|seg| {
                    let (_, _, name) = parse_task_name(trace.seg_task(seg));
                    name != "TICK" && !is_idle_task_name(&name)
                })
                .map(|seg| seg.end - seg.start)
                .sum();
            CoreUtilizationRow {
                core: core.clone(),
                active_tu,
                pct: 100.0 * active_tu as f64 / span as f64,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect()
}

/// Whole-trace CPU use for one task, sorted by active time descending.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskCpuRow {
    pub task_mk: String,
    pub active_tu: i64,
    pub pct: f64,
    pub quality: EvidenceQuality,
}

/// Per-task CPU utilization excluding IDLE/TICK and zero-duration tasks.
/// Port of V1's parse-time `task_cpu_ns` cache plus
/// `StatsPanel._task_cpu_rows`'s whole-trace percentage calculation. The
/// function returns every qualifying task; presentation layers may apply a
/// top-N limit without recomputing the metric.
pub fn task_cpu(trace: &Trace) -> Vec<TaskCpuRow> {
    let span = trace.time_max - trace.time_min;
    if span <= 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
        let (_, _, name) = parse_task_name(raw);
        if name == "TICK" || is_idle_task_name(&name) {
            continue;
        }
        let active_tu: i64 = segs.iter().map(|seg| seg.end - seg.start).sum();
        if active_tu <= 0 {
            continue;
        }
        rows.push(TaskCpuRow {
            task_mk: mk,
            active_tu,
            pct: 100.0 * active_tu as f64 / span as f64,
            quality: EvidenceQuality::Derived,
        });
    }
    // Stable over first-appearance order, like V1's
    // `sorted(task_times.items(), key=..., reverse=True)` over its dict.
    rows.sort_by_key(|r| std::cmp::Reverse(r.active_tu));
    rows
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskCoreCell {
    pub core: String,
    pub active_tu: i64,
    pub pct_span: f64,
    pub pct_task: f64,
    pub first_start_ns: Option<i64>,
    pub first_stop_ns: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskCoreRow {
    pub task_mk: String,
    pub total_tu: i64,
    pub cells: Vec<TaskCoreCell>,
    pub quality: EvidenceQuality,
}

/// Per-task execution time split across every core, including zero-valued
/// cells so every row has the same `Trace.core_names`-ordered shape. Port of
/// `ux_explore.task_core_matrix`'s whole-trace calculation without its
/// presentation-only 40/80-row cap.
pub fn task_core_matrix(trace: &Trace) -> Vec<TaskCoreRow> {
    let span = (trace.time_max - trace.time_min).max(1);
    let mut rows = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
        let (_, _, name) = parse_task_name(raw);
        if name == "TICK" || is_idle_task_name(&name) {
            continue;
        }
        let total_tu: i64 = segs.iter().map(|seg| seg.end - seg.start).sum();
        if total_tu <= 0 {
            continue;
        }
        let cells = trace
            .core_names
            .iter()
            .map(|core| {
                let on_core: Vec<_> = segs
                    .iter()
                    .filter(|seg| *trace.seg_core(seg) == **core)
                    .collect();
                let active_tu: i64 = on_core.iter().map(|seg| seg.end - seg.start).sum();
                let first = on_core.first();
                TaskCoreCell {
                    core: core.clone(),
                    active_tu,
                    pct_span: 100.0 * active_tu as f64 / span as f64,
                    pct_task: 100.0 * active_tu as f64 / total_tu as f64,
                    first_start_ns: first.map(|seg| seg.start),
                    first_stop_ns: first.map(|seg| seg.end),
                }
            })
            .collect();
        rows.push(TaskCoreRow {
            task_mk: mk,
            total_tu,
            cells,
            quality: EvidenceQuality::Derived,
        });
    }
    rows.sort_by(|a, b| {
        let a_name = trace
            .task_repr
            .get(&a.task_mk)
            .map(|raw| task_display_name(raw))
            .unwrap_or_else(|| task_display_name(&a.task_mk));
        let b_name = trace
            .task_repr
            .get(&b.task_mk)
            .map(|raw| task_display_name(raw))
            .unwrap_or_else(|| task_display_name(&b.task_mk));
        b.total_tu
            .cmp(&a.total_tu)
            .then_with(|| a_name.cmp(&b_name))
    });
    rows
}

pub const DEFAULT_CORE_TIME_BINS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct CoreTimeCell {
    pub core: String,
    pub active_tu: i64,
    pub pct: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoreTimeBin {
    pub index: usize,
    pub start_ns: i64,
    pub stop_ns: i64,
    pub cells: Vec<CoreTimeCell>,
    pub peak_pct: f64,
    pub peak_core: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoreUtilizationOverTime {
    pub cores: Vec<String>,
    pub bins: Vec<CoreTimeBin>,
    pub bin_tu: i64,
    pub lo: i64,
    pub hi: i64,
    pub quality: EvidenceQuality,
}

/// Fixed-bin per-core utilization over the active non-IDLE/TICK span. Port
/// of `ux_explore.core_util_over_time`'s whole-trace path, including its
/// 4..32 bin clamp, floating-width bin geometry, integer-truncated active
/// values/bounds, and one-decimal half-to-even percentage rounding.
pub fn core_utilization_over_time(trace: &Trace, bins: usize) -> CoreUtilizationOverTime {
    let active_segments: Vec<_> = trace
        .segments
        .iter()
        .filter(|seg| {
            let mk = btf_core::format::task_name::task_merge_key(trace.seg_task(seg));
            !is_idle_or_tick(&mk, trace)
        })
        .collect();
    let cores = trace.core_names.clone();
    if active_segments.is_empty() {
        return CoreUtilizationOverTime {
            cores,
            bins: Vec::new(),
            bin_tu: 0,
            lo: 0,
            hi: 0,
            quality: EvidenceQuality::Derived,
        };
    }

    let lo = active_segments.iter().map(|seg| seg.start).min().unwrap();
    let mut hi = active_segments.iter().map(|seg| seg.end).max().unwrap();
    if hi <= lo {
        hi = lo + 1;
    }
    let count = bins.clamp(4, 32);
    let width = ((hi - lo) as f64 / count as f64).max(1.0);
    let mut busy = vec![vec![0.0f64; count]; cores.len()];
    for seg in active_segments {
        let Some(core_index) = cores.iter().position(|core| **core == *trace.seg_core(seg)) else {
            continue;
        };
        let start = seg.start.max(lo);
        let stop = seg.end.min(hi);
        if stop <= lo || start >= hi || stop <= start {
            continue;
        }
        let i0 = (((start - lo) as f64 / width) as usize).min(count - 1);
        let i1 = ((((stop - 1 - lo) as f64 / width) as usize).min(count - 1)).max(i0);
        for (offset, cell) in busy[core_index][i0..=i1].iter_mut().enumerate() {
            let index = i0 + offset;
            let bin_lo = lo as f64 + index as f64 * width;
            let bin_hi = lo as f64 + (index + 1) as f64 * width;
            *cell += (stop as f64).min(bin_hi) - (start as f64).max(bin_lo);
        }
    }

    let rows = (0..count)
        .map(|index| {
            let mut cells = Vec::with_capacity(cores.len());
            let mut peak_pct = 0.0;
            let mut peak_core = String::new();
            for (core_index, core) in cores.iter().enumerate() {
                let active = busy[core_index][index];
                let pct = round_half_to_even(1000.0 * active / width) as f64 / 10.0;
                if pct > peak_pct {
                    peak_pct = pct;
                    peak_core = core.clone();
                }
                cells.push(CoreTimeCell {
                    core: core.clone(),
                    active_tu: active as i64,
                    pct,
                });
            }
            CoreTimeBin {
                index,
                start_ns: (lo as f64 + index as f64 * width) as i64,
                stop_ns: (lo as f64 + (index + 1) as f64 * width) as i64,
                cells,
                peak_pct,
                peak_core,
            }
        })
        .collect();

    CoreUtilizationOverTime {
        cores,
        bins: rows,
        bin_tu: width as i64,
        lo,
        hi,
        quality: EvidenceQuality::Derived,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopMigrationTask {
    pub task_mk: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopMigrationPair {
    pub from_core: String,
    pub to_core: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationSummary {
    pub total: usize,
    pub rate_per_s: f64,
    pub top_task: Option<TopMigrationTask>,
    pub top_pair: Option<TopMigrationPair>,
    pub median_dwell_tu: i64,
    pub ping_pong_count: usize,
    pub quality: EvidenceQuality,
}

/// Compact whole-trace migration summary: total/rate, busiest task and core
/// corridor, median migrated-task dwell, and rapid A→B→A ping-pong count.
/// Port of `_migration_summary`'s numeric core. Lock-bounce attribution belongs
/// to the later core-pairs/synchronization metrics and is intentionally not
/// folded into this summary.
pub fn migration_summary(trace: &Trace) -> MigrationSummary {
    let span_tu = (trace.time_max - trace.time_min).max(0);
    let multiplier = match trace.meta.time_scale() {
        "ns" => 1.0,
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        _ => 1.0,
    };
    let span_s = span_tu as f64 * multiplier / 1_000_000_000.0;

    let mut task_counts: Vec<(String, usize)> = trace
        .migrations_by_mk
        .iter()
        .map(|(mk, migrations)| (mk.clone(), migrations.len()))
        .collect();
    task_counts.sort_by(|a, b| {
        let a_name = trace
            .task_repr
            .get(&a.0)
            .map(|raw| task_display_name(raw).to_lowercase())
            .unwrap_or_else(|| task_display_name(&a.0).to_lowercase());
        let b_name = trace
            .task_repr
            .get(&b.0)
            .map(|raw| task_display_name(raw).to_lowercase())
            .unwrap_or_else(|| task_display_name(&b.0).to_lowercase());
        b.1.cmp(&a.1).then_with(|| a_name.cmp(&b_name))
    });

    let mut pair_counts: std::collections::HashMap<(&str, &str), usize> =
        std::collections::HashMap::new();
    for migration in &trace.migrations {
        *pair_counts
            .entry((&migration.from_core, &migration.to_core))
            .or_default() += 1;
    }
    let top_pair = pair_counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|((from, to), count)| TopMigrationPair {
            from_core: from.to_string(),
            to_core: to.to_string(),
            count,
        });

    let mut dwell: Vec<i64> = segments_by_merge_key(&trace.segments, &trace.symbols)
        .into_iter()
        .filter(|(mk, _)| trace.migrations_by_mk.contains_key(mk))
        .flat_map(|(_, segments)| segments.into_iter().map(|seg| seg.end - seg.start))
        .filter(|&duration| duration > 0)
        .collect();
    dwell.sort_unstable();
    let median_dwell_tu = dwell.get(dwell.len() / 2).copied().unwrap_or(0);
    let ping_pong_count = trace
        .migrations_by_mk
        .values()
        .map(|migrations| count_ping_pong(migrations, 1_000))
        .sum();

    MigrationSummary {
        total: trace.migrations.len(),
        rate_per_s: if span_s > 0.0 {
            trace.migrations.len() as f64 / span_s
        } else {
            0.0
        },
        top_task: task_counts.first().map(|(mk, count)| TopMigrationTask {
            task_mk: mk.clone(),
            count: *count,
        }),
        top_pair,
        median_dwell_tu,
        ping_pong_count,
        quality: EvidenceQuality::Derived,
    }
}

/// Per `(from_core, to_core)` migration summary. Port of `_core_pair_rows`
/// (whole-trace scope only).
#[derive(Debug, Clone, PartialEq)]
pub struct CorePairRow {
    pub from_core: String,
    pub to_core: String,
    pub count: usize,
    /// How many of `count` were cache-line "bounce" migrations — a mutex
    /// held across exactly this core switch (`Trace.lock_bounce_migration_ns`
    /// membership).
    pub bounces: usize,
    /// Average inter-slice gap (`Migration::gap_ns`) across this pair's
    /// migrations, floor-divided (matching V1's own `//`) — always exact
    /// since every `gap_ns` is non-negative.
    pub avg_gap_tu: i64,
    pub quality: EvidenceQuality,
}

/// One row per distinct `(from_core, to_core)` pair that migrated at
/// least once, sorted by `count` descending; equal counts keep the order
/// the pairs first migrated (V1's stable sort over an insertion-ordered
/// dict). `EvidenceQuality::Derived` — counts/sums over recorded
/// migrations, plus bounce membership from `lock_bounce_migration_ns`.
pub fn core_pair_rows(trace: &Trace) -> Vec<CorePairRow> {
    let mut index: std::collections::HashMap<(&str, &str), usize> =
        std::collections::HashMap::new();
    // `(from, to)` → (count, bounces, gap sum), in first-appearance order.
    type Tally<'a> = ((&'a str, &'a str), (usize, usize, i64));
    let mut pairs: Vec<Tally> = Vec::new();
    for migration in &trace.migrations {
        let key = (&*migration.from_core, &*migration.to_core);
        let i = *index.entry(key).or_insert_with(|| {
            pairs.push((key, (0, 0, 0)));
            pairs.len() - 1
        });
        let entry = &mut pairs[i].1;
        entry.0 += 1;
        if trace.lock_bounce_migration_ns.contains(&migration.ns) {
            entry.1 += 1;
        }
        entry.2 += migration.gap_ns;
    }
    let mut rows: Vec<CorePairRow> = pairs
        .into_iter()
        .map(|((from, to), (count, bounces, gap_sum))| CorePairRow {
            from_core: from.to_string(),
            to_core: to.to_string(),
            count,
            bounces,
            avg_gap_tu: gap_sum / (count.max(1) as i64),
            quality: EvidenceQuality::Derived,
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.count));
    rows
}

/// One task's observed cores, affinity-mask history, and which observed
/// cores fell outside the mask in effect when that slice started. Port
/// of the tuple `_task_core_affinity_rows` returns, kept as structured
/// data (raw mask values, unsorted-until-needed core name lists) rather
/// than V1's pre-formatted display strings (`"0x1 → 0x2"`,
/// `"Core_0, Core_1"`) — matching this crate's "stable schema, not
/// formatted strings" rule used everywhere else in this crate.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskCoreAffinityRow {
    pub task_mk: String,
    pub label: String,
    /// Consecutive-duplicate-collapsed mask history, in time order —
    /// e.g. `[0x1, 0x2]` for a task whose mask changed once. Port of
    /// `_format_affinity_mask_history`'s dedup step, without the hex
    /// formatting/arrow-joining (a presentation concern).
    pub mask_history: Vec<i64>,
    pub observed_cores: Vec<String>,
    /// Cores the task actually ran on that weren't in the mask active at
    /// the time — empty if none. A slice before the task's first
    /// `affinity_set` is always unrestricted and can never violate,
    /// matching V1's own `if mask is None: continue`.
    pub violation_cores: Vec<String>,
    pub quality: EvidenceQuality,
}

/// One row per task with at least one recorded `affinity_set` history
/// *and* at least one segment, sorted by merge key (matching V1's own
/// `sorted(histories.items())` — a plain string sort of the merge-key,
/// which is *not* the same as sorting by task id or display name; ported
/// literally since nothing here has a reason to prefer a different
/// order). `EvidenceQuality::Derived` — violations are computed by
/// pairing two independently recorded facts (a mask-history lookup and a
/// segment's core), not read directly. Port of `_task_core_affinity_rows`
/// (whole-trace scope only).
pub fn task_core_affinity(trace: &Trace) -> Vec<TaskCoreAffinityRow> {
    let mut histories: std::collections::HashMap<&str, Vec<(i64, i64)>> =
        std::collections::HashMap::new();
    for (mk, time_ns, mask) in &trace.task_affinity_signals {
        histories
            .entry(mk.as_str())
            .or_default()
            .push((*time_ns, *mask));
    }
    if histories.is_empty() {
        return Vec::new();
    }
    for history in histories.values_mut() {
        history.sort();
    }

    let mut mks: Vec<&str> = histories.keys().copied().collect();
    mks.sort_unstable();

    let seg_by_mk: std::collections::HashMap<String, Vec<_>> =
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .collect();

    let mut rows = Vec::new();
    for mk in mks {
        let history = &histories[mk];
        let raw = trace.task_repr.get(mk).map(String::as_str).unwrap_or(mk);
        let label = task_display_name(raw);

        let mut observed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut violations: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        if let Some(segs) = seg_by_mk.get(mk) {
            for seg in segs {
                observed.insert(trace.seg_core(seg).to_string());
                let Some(mask) = affinity_mask_at_time(history, seg.start) else {
                    continue;
                };
                let allowed = cores_allowed_by_mask(mask, &trace.core_names);
                if !allowed.is_empty() && !allowed.contains(trace.seg_core(seg)) {
                    violations.insert(trace.seg_core(seg).to_string());
                }
            }
        }
        if observed.is_empty() {
            continue;
        }

        let mut mask_history: Vec<i64> = Vec::new();
        for &(_, mask) in history {
            if mask_history.last() != Some(&mask) {
                mask_history.push(mask);
            }
        }

        rows.push(TaskCoreAffinityRow {
            task_mk: mk.to_string(),
            label,
            mask_history,
            observed_cores: observed.into_iter().collect(),
            violation_cores: violations.into_iter().collect(),
            quality: EvidenceQuality::Derived,
        });
    }
    rows
}

/// The mask in effect at time `t`: the most recent `(ts, mask)` entry
/// with `ts <= t`, or `None` before the first entry (unrestricted). Port
/// of `_affinity_mask_at_time` — `history` must already be sorted by
/// `ts`, same precondition V1's own callers uphold.
fn affinity_mask_at_time(history: &[(i64, i64)], t: i64) -> Option<i64> {
    let mut active = None;
    for &(ts, mask) in history {
        if ts > t {
            break;
        }
        active = Some(mask);
    }
    active
}

/// Cores whose bit is set in `mask` (`Core_N` → bit `N`). Port of
/// `_cores_allowed_by_mask`. Bounds the checked bit index to `0..64`
/// rather than V1's own `0..4096` — a real divergence, but one that
/// can't change any reachable result: `mask` here is an `i64` (bounded
/// by [`btf_core::format::task_name::parse_unsigned_int_token`]'s own
/// parse limits), so no bit at index ≥64 can ever be set, and `1i64 <<
/// idx` for `idx >= 64` would panic in Rust rather than just evaluating
/// to a bit that's already guaranteed unset the way Python's arbitrary-
/// precision `1 << idx` does.
fn cores_allowed_by_mask(mask: i64, core_names: &[String]) -> std::collections::HashSet<String> {
    core_names
        .iter()
        .filter(|core| {
            let idx = core
                .rsplit('_')
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(-1);
            (0..64).contains(&idx) && (mask & (1i64 << idx)) != 0
        })
        .cloned()
        .collect()
}

/// One raw preemption event: the victim task's merge key, the preemptor's
/// display name at the time, when the overlap began, and the overlap
/// between the victim's off-CPU gap and the preemptor's run on the same
/// core. Port of the tuple `_collect_preemption_events` yields
/// (`(victim_mk, preemptor_disp, time_ns, duration_ns, preemptor_seg)`),
/// dropping the segment reference since nothing downstream needs it.
fn collect_preemption_events(trace: &Trace) -> Vec<(String, String, i64, i64)> {
    let mut events = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        if segs.len() < 2 {
            continue;
        }
        let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
        let (_, _, tname) = parse_task_name(raw);
        if is_idle_task_name(&tname) || tname == "TICK" {
            continue;
        }

        let mut ordered = segs;
        ordered.sort_by_key(|s| s.start);
        for i in 1..ordered.len() {
            let prev = ordered[i - 1];
            let nxt = ordered[i];
            let gap_start = prev.end;
            let gap_end = nxt.start;
            if gap_end <= gap_start {
                continue;
            }

            // Preemptors ran on the same core the victim was on when
            // descheduled.
            let Some(core_seg_list) = trace.core_segs.get(trace.seg_core(prev)) else {
                continue;
            };
            // `bisect_right(starts, gap_end - 1)`: count of segments whose
            // start is <= gap_end - 1 (equivalently, < gap_end for integer
            // starts), on a list already sorted by start (`Trace::from_text`
            // builds `core_segs` that way).
            let i0 = core_seg_list.partition_point(|s| s.start < gap_end);
            let i_start = i0.saturating_sub(1);
            for cs in &core_seg_list[i_start..] {
                if cs.start >= gap_end {
                    break;
                }
                if cs.end <= gap_start {
                    continue;
                }
                let preemptor_mk = task_merge_key(trace.seg_task(cs));
                if preemptor_mk == mk {
                    continue;
                }
                let pre_raw = trace
                    .task_repr
                    .get(&preemptor_mk)
                    .map(String::as_str)
                    .unwrap_or(trace.seg_task(cs));
                let (_, _, pre_tname) = parse_task_name(pre_raw);
                if is_idle_task_name(&pre_tname) {
                    continue;
                }
                let ov_lo = cs.start.max(gap_start);
                let ov_hi = cs.end.min(gap_end);
                let overlap = ov_hi - ov_lo;
                if overlap <= 0 {
                    continue;
                }
                events.push((mk.clone(), task_display_name(pre_raw), ov_lo, overlap));
            }
        }
    }
    events
}

/// One victim/preemptor pair: how often, and for how long in total, one
/// task preempted another. Port of `_preemption_chain_rows`'s tuple,
/// keeping raw native-time-unit values (`total_tu`/`avg_tu`/`max_tu`)
/// rather than V1's pre-formatted `_format_time` strings — same "stable
/// schema, not formatted strings" rule as every other row in this module.
/// `EvidenceQuality::Derived` — aggregated from raw segment-gap/overlap
/// arithmetic, not read directly off a single event.
#[derive(Debug, Clone, PartialEq)]
pub struct PreemptionChainRow {
    pub victim_mk: String,
    pub victim_label: String,
    pub preemptor_label: String,
    pub count: usize,
    pub total_tu: i64,
    pub avg_tu: i64,
    pub max_tu: i64,
    pub quality: EvidenceQuality,
}

/// Every (victim, preemptor) pair with at least one recorded preemption,
/// sorted by total preempted time descending, ties broken by
/// case-insensitive victim label then preemptor label ascending — port of
/// `_preemption_chain_rows`'s own
/// `sort(key=lambda r: (-r[4], r[1].lower(), r[2].lower()))`. Unlike V1,
/// this returns every row uncapped rather than applying
/// `PREEMPTION_CHAIN_MAX_ROWS`: that cap is a display-layer concern (see
/// `task_cpu`'s own doc comment on the same point), not part of the
/// metric itself.
pub fn preemption_chain_rows(trace: &Trace) -> Vec<PreemptionChainRow> {
    let mut data: std::collections::HashMap<(String, String), Vec<i64>> =
        std::collections::HashMap::new();
    for (mk, pre_label, _, duration) in collect_preemption_events(trace) {
        data.entry((mk, pre_label)).or_default().push(duration);
    }

    let mut rows: Vec<PreemptionChainRow> = data
        .into_iter()
        .map(|((mk, preemptor_label), durations)| {
            let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
            let victim_label = task_display_name(raw);
            let total_tu: i64 = durations.iter().sum();
            let avg_tu = round_half_to_even(total_tu as f64 / durations.len() as f64);
            let max_tu = durations.iter().copied().max().unwrap_or(0);
            PreemptionChainRow {
                victim_mk: mk,
                victim_label,
                preemptor_label,
                count: durations.len(),
                total_tu,
                avg_tu,
                max_tu,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.total_tu.cmp(&a.total_tu).then_with(|| {
            a.victim_label
                .to_lowercase()
                .cmp(&b.victim_label.to_lowercase())
                .then_with(|| {
                    a.preemptor_label
                        .to_lowercase()
                        .cmp(&b.preemptor_label.to_lowercase())
                })
        })
    });
    rows
}

/// `(time, duration)` of every preemption of `victim_mk` by the task shown
/// as `preemptor_label` — the samples behind one [`PreemptionChainRow`].
/// Port of `_preemption_chain_plot_points`.
pub fn preemption_chain_points(
    trace: &Trace,
    victim_mk: &str,
    preemptor_label: &str,
) -> Vec<(i64, i64)> {
    collect_preemption_events(trace)
        .into_iter()
        .filter(|(mk, pre, _, _)| mk == victim_mk && pre == preemptor_label)
        .map(|(_, _, t, d)| (t, d))
        .collect()
}

/// One overlap between a victim's off-CPU gap and another task executing on
/// the core where the victim next ran. This is V1 `preemption_pairs`, whose
/// block windows intentionally differ from the narrower preemption-chain
/// heuristic above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreemptionPair {
    pub victim_mk: Sym,
    pub victim_label: Sym,
    pub preemptor_mk: Sym,
    pub preemptor_label: Sym,
    pub core: Sym,
    pub start_tu: i64,
    pub stop_tu: i64,
    pub duration_tu: i64,
}

/// Build V1's UX-event block × same-core execution overlaps directly from
/// the immutable segment model. IDLE and TICK never become victim or
/// preemptor events. Rows follow victim task/segment order and then core
/// execution order, matching Python's insertion order.
pub fn preemption_pairs(trace: &Trace) -> Vec<PreemptionPair> {
    let grouped = segments_by_merge_key(&trace.segments, &trace.symbols);
    // Each task's key and label, made once and shared by all its pairs.
    let names: HashMap<&str, (Sym, Sym)> = grouped
        .iter()
        .map(|(mk, _)| {
            let label = trace
                .task_repr
                .get(mk)
                .map(|raw| task_display_name(raw))
                .unwrap_or_else(|| task_display_name(mk));
            (mk.as_str(), (Sym::from(mk.as_str()), Sym::from(label)))
        })
        .collect();
    type Exec<'a> = (&'a (Sym, Sym), &'a Segment);
    let mut execs_by_core: HashMap<&str, Vec<Exec>> = HashMap::new();
    for (mk, segments) in &grouped {
        if is_idle_or_tick(mk, trace) {
            continue;
        }
        let task = &names[mk.as_str()];
        for segment in segments {
            if segment.end > segment.start {
                execs_by_core
                    .entry(trace.seg_core(segment))
                    .or_default()
                    .push((task, segment));
            }
        }
    }
    for rows in execs_by_core.values_mut() {
        rows.sort_by_key(|(_, segment)| segment.start);
    }

    let mut pairs = Vec::new();
    for (victim_mk, segments) in &grouped {
        if is_idle_or_tick(victim_mk, trace) || segments.len() < 2 {
            continue;
        }
        let (victim, victim_label) = &names[victim_mk.as_str()];
        for adjacent in segments.windows(2) {
            let lo = adjacent[0].end;
            let hi = adjacent[1].start;
            if hi <= lo {
                continue;
            }
            let core = trace.symbols.core(adjacent[1].core);
            let Some(execs) = execs_by_core.get(&**core) else {
                continue;
            };
            let mut index = execs.partition_point(|(_, segment)| segment.start <= lo);
            index = index.saturating_sub(1);
            while let Some(((preemptor, preemptor_label), segment)) = execs.get(index) {
                if segment.start >= hi {
                    break;
                }
                // One `names` entry per task, so pointer identity is task identity.
                if !Sym::ptr_eq(preemptor, victim) && segment.end > lo {
                    let start = segment.start.max(lo);
                    let stop = segment.end.min(hi);
                    if stop > start {
                        pairs.push(PreemptionPair {
                            victim_mk: victim.clone(),
                            victim_label: victim_label.clone(),
                            preemptor_mk: preemptor.clone(),
                            preemptor_label: preemptor_label.clone(),
                            core: core.clone(),
                            start_tu: start,
                            stop_tu: stop,
                            duration_tu: stop - start,
                        });
                    }
                }
                index += 1;
            }
        }
    }
    pairs
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreemptorRank {
    pub preemptor_mk: String,
    pub preemptor_label: String,
    pub count: usize,
    pub total_tu: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreemptionMatrixRow {
    pub victim_mk: String,
    pub victim_label: String,
    pub count: usize,
    pub total_tu: i64,
    pub max_tu: i64,
    pub top: Vec<PreemptorRank>,
    pub top_label: String,
    pub story: String,
    pub worst_start_tu: i64,
    pub quality: EvidenceQuality,
}

/// V1 `preemptor_ranking`, uncapped so presentation layers can choose 16 or
/// another limit without changing the metric.
pub fn preemption_matrix_rows(trace: &Trace) -> Vec<PreemptionMatrixRow> {
    struct Aggregate {
        victim_mk: String,
        victim_label: String,
        count: usize,
        total_tu: i64,
        max_tu: i64,
        worst_start_tu: i64,
        preemptors: Vec<PreemptorRank>,
        preemptor_index: HashMap<Sym, usize>,
        /// Indices into `pairs`, in `pairs` order.
        pairs: Vec<usize>,
    }

    let pairs = preemption_pairs(trace);
    // Victims and preemptors keep first-seen order; the maps only find them.
    let mut aggregates: Vec<Aggregate> = Vec::new();
    let mut victim_index: HashMap<&str, usize> = HashMap::new();
    for (pair_index, pair) in pairs.iter().enumerate() {
        let index = *victim_index.entry(&pair.victim_mk).or_insert_with(|| {
            aggregates.push(Aggregate {
                victim_mk: pair.victim_mk.to_string(),
                victim_label: pair.victim_label.to_string(),
                count: 0,
                total_tu: 0,
                max_tu: 0,
                worst_start_tu: pair.start_tu,
                preemptors: Vec::new(),
                preemptor_index: HashMap::new(),
                pairs: Vec::new(),
            });
            aggregates.len() - 1
        });
        let aggregate = &mut aggregates[index];
        aggregate.pairs.push(pair_index);
        aggregate.count += 1;
        aggregate.total_tu += pair.duration_tu;
        if pair.duration_tu > aggregate.max_tu {
            aggregate.max_tu = pair.duration_tu;
            aggregate.worst_start_tu = pair.start_tu;
        }
        match aggregate.preemptor_index.get(&pair.preemptor_mk) {
            Some(&rank) => {
                let rank = &mut aggregate.preemptors[rank];
                rank.count += 1;
                rank.total_tu += pair.duration_tu;
            }
            None => {
                aggregate
                    .preemptor_index
                    .insert(pair.preemptor_mk.clone(), aggregate.preemptors.len());
                aggregate.preemptors.push(PreemptorRank {
                    preemptor_mk: pair.preemptor_mk.to_string(),
                    preemptor_label: pair.preemptor_label.to_string(),
                    count: 1,
                    total_tu: pair.duration_tu,
                });
            }
        }
    }

    let mut rows = aggregates
        .into_iter()
        .map(|mut aggregate| {
            aggregate.preemptors.sort_by(|a, b| {
                b.count
                    .cmp(&a.count)
                    .then_with(|| b.total_tu.cmp(&a.total_tu))
            });
            aggregate.preemptors.truncate(4);
            let top_label = aggregate
                .preemptors
                .iter()
                .map(|rank| format!("{} ({})", rank.preemptor_label, rank.count))
                .collect::<Vec<_>>()
                .join(", ");
            let mut story_names = Vec::<String>::new();
            let mut victim_pairs = aggregate
                .pairs
                .iter()
                .map(|&i| &pairs[i])
                .collect::<Vec<_>>();
            victim_pairs.sort_by(|a, b| {
                a.start_tu
                    .cmp(&b.start_tu)
                    .then_with(|| b.duration_tu.cmp(&a.duration_tu))
            });
            for pair in victim_pairs {
                if story_names.last().map(String::as_str) != Some(&*pair.preemptor_label) {
                    story_names.push(pair.preemptor_label.to_string());
                }
                if story_names.len() >= 6 {
                    break;
                }
            }
            let story = if story_names.is_empty() {
                format!("{} → resumed", aggregate.victim_label)
            } else {
                format!(
                    "{} → {} → resumed",
                    aggregate.victim_label,
                    story_names.join(" → ")
                )
            };
            PreemptionMatrixRow {
                victim_mk: aggregate.victim_mk,
                victim_label: aggregate.victim_label,
                count: aggregate.count,
                total_tu: aggregate.total_tu,
                max_tu: aggregate.max_tu,
                top: aggregate.preemptors,
                top_label,
                story,
                worst_start_tu: aggregate.worst_start_tu,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        b.total_tu
            .cmp(&a.total_tu)
            .then_with(|| a.victim_label.cmp(&b.victim_label))
    });
    rows
}

/// Time spent with exactly `active_cores` cores concurrently running a
/// real (non-IDLE, non-TICK) task, and that as a percentage of the whole
/// trace span. Port of `_concurrent_core_active_rows`'s tuple, whole-trace
/// scope only (V1's own `lo`/`hi` scoping is a UI cursor-range concern,
/// same as every other whole-trace-only function in this module).
#[derive(Debug, Clone, PartialEq)]
pub struct ConcurrencyRow {
    pub active_cores: usize,
    pub duration_tu: i64,
    pub pct: f64,
    pub quality: EvidenceQuality,
}

/// A sweep-line histogram of concurrent core activity: for each level
/// `0..=core_names.len()`, how long the trace spent with exactly that many
/// cores active, skipping any level with zero duration. Port of
/// `_concurrent_core_active_rows` — same open/close-event sweep as
/// `core_utilization_over_time`, just bucketed by active-core *count*
/// rather than by time bin.
pub fn concurrent_core_active_rows(trace: &Trace) -> Vec<ConcurrencyRow> {
    let t0 = trace.time_min;
    let t1 = trace.time_max;
    let span = (t1 - t0).max(1);
    let n_cores = trace.core_names.len();
    if n_cores == 0 || t1 <= t0 {
        return Vec::new();
    }

    let mut events: Vec<(i64, i32)> = Vec::new();
    for core in &trace.core_names {
        let Some(segs) = trace.core_segs.get(core) else {
            continue;
        };
        for seg in segs {
            let (_, _, tname) = parse_task_name(trace.seg_task(seg));
            if is_idle_task_name(&tname) || tname == "TICK" {
                continue;
            }
            let mut a = seg.start;
            let mut b = seg.end;
            if b <= t0 || a >= t1 {
                continue;
            }
            if a < t0 {
                a = t0;
            }
            if b > t1 {
                b = t1;
            }
            if b <= a {
                continue;
            }
            events.push((a, 1));
            events.push((b, -1));
        }
    }
    events.sort_by(|x, y| x.0.cmp(&y.0).then(x.1.cmp(&y.1)));

    let mut dur = vec![0i64; n_cores + 1];
    let mut active: i32 = 0;
    let mut prev_t = t0;
    for &(t, delta) in &events {
        if t > prev_t {
            let level = active.clamp(0, n_cores as i32) as usize;
            dur[level] += t - prev_t;
            prev_t = t;
        }
        active += delta;
    }
    if t1 > prev_t {
        let level = active.clamp(0, n_cores as i32) as usize;
        dur[level] += t1 - prev_t;
    }

    dur.into_iter()
        .enumerate()
        .filter(|&(_, d)| d > 0)
        .map(|(active_cores, duration_tu)| ConcurrencyRow {
            active_cores,
            duration_tu,
            pct: 100.0 * duration_tu as f64 / span as f64,
            quality: EvidenceQuality::Derived,
        })
        .collect()
}

/// Per-task off-CPU switch-reason breakdown. Port of `_switch_reason_rows`'s
/// tuple, reusing [`classify_offcpu_gaps`] (already shared with
/// `timing::ready_gap_by_task`, the other consumer) rather than
/// reclassifying gaps a second way. `EvidenceQuality::Heuristic` — same as
/// `ready_gap_by_task`, since the gap-cause classification itself is
/// inferred from neighboring activity/STI proximity, not read directly.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchReasonRow {
    pub task_mk: String,
    pub label: String,
    pub preempted: usize,
    pub blocked: usize,
    pub suspended: usize,
    pub period_wait: usize,
    pub unknown: usize,
    pub total: usize,
    /// Involuntary (preempted) switches per second of trace span — the
    /// number V1 flags as "most worth ranking on", and what this list is
    /// sorted by.
    pub preempt_rate_per_s: f64,
    pub quality: EvidenceQuality,
}

/// One row per task with at least one off-CPU gap, sorted by preempted
/// count descending, then total switches descending, then case-insensitive
/// label ascending — port of `_switch_reason_rows`'s own
/// `sort(key=lambda r: (-r[2], -r[7], r[1].lower()))`. Whole-trace scope
/// only, no new `Trace` field (reuses `classify_offcpu_gaps`).
pub fn switch_reason_rows(trace: &Trace) -> Vec<SwitchReasonRow> {
    let span_tu = (trace.time_max - trace.time_min).max(0);
    let multiplier = match trace.meta.time_scale() {
        "ns" => 1.0,
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        _ => 1.0,
    };
    let span_s = span_tu as f64 * multiplier / 1_000_000_000.0;

    let mut rows: Vec<SwitchReasonRow> = classify_offcpu_gaps(trace)
        .into_iter()
        .map(|(mk, gaps)| {
            let mut preempted = 0usize;
            let mut blocked = 0usize;
            let mut suspended = 0usize;
            let mut period_wait = 0usize;
            let mut unknown = 0usize;
            for gap in &gaps {
                match gap.kind {
                    OffCpuGapKind::Preempted => preempted += 1,
                    OffCpuGapKind::Blocked => blocked += 1,
                    OffCpuGapKind::Suspended => suspended += 1,
                    OffCpuGapKind::PeriodWait => period_wait += 1,
                    OffCpuGapKind::Unknown => unknown += 1,
                }
            }
            let total = gaps.len();
            let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
            let label = task_display_name(raw);
            let preempt_rate_per_s = if span_s > 0.0 {
                preempted as f64 / span_s
            } else {
                0.0
            };
            SwitchReasonRow {
                task_mk: mk,
                label,
                preempted,
                blocked,
                suspended,
                period_wait,
                unknown,
                total,
                preempt_rate_per_s,
                quality: EvidenceQuality::Heuristic,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.preempted.cmp(&a.preempted).then_with(|| {
            b.total
                .cmp(&a.total)
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
        })
    });
    rows
}

/// One time bin's scheduling load: context-switch rate plus how evenly
/// spread the load was across cores. Port of `_sched_load_over_time_rows`'s
/// dict, structured. `EvidenceQuality::Derived` — every field is arithmetic
/// over already-measured segment/percentage data.
#[derive(Debug, Clone, PartialEq)]
pub struct SchedLoadBin {
    pub start_ns: i64,
    pub stop_ns: i64,
    /// Segment starts across every core within `[start_ns, stop_ns)` —
    /// V1's own proxy for context-switch count. Includes IDLE segment
    /// starts (an idle-to-task or task-to-idle switch is still a real
    /// context switch); TICK is already excluded, since `Trace.core_segs`
    /// excludes it the same way V1's own `core_segs` does.
    pub ctx: usize,
    pub ctx_per_s: f64,
    pub sigma_pct: f64,
    /// `None` when fewer than two cores have any data, or every core was
    /// at 0% (nothing to balance) — matches V1's own `lb_score = None`
    /// default, not a synthesized zero.
    pub lb_score: Option<f64>,
    pub busiest_core: String,
    pub peak_pct: f64,
    pub quality: EvidenceQuality,
}

/// Per-time-bin scheduling load, built on top of
/// [`core_utilization_over_time`]'s own bin/cell grid rather than
/// recomputing bin geometry a second way — confirmed empirically (not
/// just by name) that V1's `_sched_load_over_time_rows` gets its grid
/// from `core_util_over_time(events, ...)`, and that function's `events`
/// are just one-to-one "exec" projections of the same non-IDLE/TICK
/// segments `core_utilization_over_time` already sweeps: on the golden
/// fixture, both report the identical `lo`/`hi`/`bin_ns`/per-bin cells.
/// Port of `_sched_load_over_time_rows` for the `ctx`/`sigma_pct`/
/// `lb_score` fields it adds on top of that shared grid.
pub fn sched_load_over_time(trace: &Trace, bins: usize) -> Vec<SchedLoadBin> {
    let grid = core_utilization_over_time(trace, bins);
    if grid.bins.is_empty() {
        return Vec::new();
    }
    let multiplier = match trace.meta.time_scale() {
        "ns" => 1.0,
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        _ => 1.0,
    };

    grid.bins
        .iter()
        .map(|bin| {
            let mut ctx = 0usize;
            for core in &trace.core_names {
                let Some(segs) = trace.core_segs.get(core) else {
                    continue;
                };
                let lo_idx = segs.partition_point(|s| s.start < bin.start_ns);
                let hi_idx = segs.partition_point(|s| s.start < bin.stop_ns);
                ctx += hi_idx - lo_idx;
            }

            let pcts: Vec<f64> = bin.cells.iter().map(|c| c.pct).collect();
            let sigma_pct = if pcts.len() >= 2 {
                core_util_stddev(&pcts)
            } else {
                0.0
            };
            let lb_score = if pcts.len() >= 2 && pcts.iter().py_sum() > 0.0 {
                Some((100.0 * (1.0 - gini_coefficient(&pcts))).max(0.0))
            } else {
                None
            };

            let span_tu = (bin.stop_ns - bin.start_ns).max(1);
            let span_s = span_tu as f64 * multiplier / 1_000_000_000.0;
            let ctx_per_s = if span_s > 0.0 {
                ctx as f64 / span_s
            } else {
                0.0
            };

            SchedLoadBin {
                start_ns: bin.start_ns,
                stop_ns: bin.stop_ns,
                ctx,
                ctx_per_s,
                sigma_pct,
                lb_score,
                busiest_core: bin.peak_core.clone(),
                peak_pct: bin.peak_pct,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect()
}

/// One task's priority-boost/inheritance summary. Port of
/// `_priority_stats_rows`'s tuple, whole-trace scope only (V1's own
/// `lo`/`hi` clipping degenerates to the episode's own `start_ns`/
/// `stop_ns` exactly when both are `None`, so nothing is lost by not
/// porting the clipping itself). Field names keep
/// [`PriorityEpisode`]'s own `_ns` suffix even though the values are
/// native time units, not true nanoseconds — same naming this crate
/// already carried over for `PriorityEpisode.start_ns`/`stop_ns`
/// themselves, kept consistent within this one data family rather than
/// silently renaming only the new struct.
#[derive(Debug, Clone, PartialEq)]
pub struct PriorityStatsRow {
    pub task_mk: String,
    pub label: String,
    pub base_pri: i64,
    pub peak_pri: i64,
    pub episode_count: usize,
    pub total_ns: i64,
    pub inversion_worst_ns: i64,
    pub inversion_total_ns: i64,
    pub pattern: String,
    pub quality: EvidenceQuality,
}

/// One row per task with at least one recorded priority episode, sorted
/// by inversion total descending, then episode total descending, then
/// plain (not lowercased) label ascending — port of
/// `_priority_stats_rows`'s own
/// `sort(key=lambda r: (-r[11], -r[9], r[1]))`. `EvidenceQuality::Derived`
/// — every field is arithmetic over already-recorded episode/segment
/// data. Empty when `Trace.has_priority_instrumentation` is `false`,
/// matching V1's own early return.
pub fn priority_stats_rows(trace: &Trace) -> Vec<PriorityStatsRow> {
    if !trace.has_priority_instrumentation {
        return Vec::new();
    }

    // Display name -> merge key, for every task with a known base
    // priority — used to resolve `PriorityEpisode.medium_tasks`' display
    // names back to merge keys for `priority_inversion_time`.
    let base_by_name: std::collections::HashMap<String, &str> = trace
        .task_base_priority
        .keys()
        .map(|mk| {
            let raw = trace.task_repr.get(mk).map(String::as_str).unwrap_or(mk);
            (task_display_name(raw), mk.as_str())
        })
        .collect();

    let mut rows: Vec<PriorityStatsRow> = trace
        .priority_episodes_by_mk
        .iter()
        .filter(|(_, eps)| !eps.is_empty())
        .map(|(mk, eps)| {
            let base_pri = trace
                .task_base_priority
                .get(mk)
                .copied()
                .unwrap_or(eps[0].base_pri);
            let peak_pri = eps.iter().map(|ep| ep.peak_pri).max().unwrap();

            let mut total_ns = 0i64;
            let mut inversion_worst_ns = 0i64;
            let mut inversion_total_ns = 0i64;
            let mut inv_count = 0usize;
            let mut inherit_count = 0usize;
            let mut lmh_count = 0usize;
            for ep in eps {
                total_ns += (ep.stop_ns - ep.start_ns).max(0);
                if ep.inversion_suspect {
                    inv_count += 1;
                }
                if ep.inherited {
                    inherit_count += 1;
                }
                if !ep.medium_tasks.is_empty() || ep.pattern.contains("L/M/H") {
                    lmh_count += 1;
                }

                let med_mks: std::collections::HashSet<&str> = ep
                    .medium_tasks
                    .iter()
                    .filter_map(|name| base_by_name.get(name).copied())
                    .collect();
                let ep_inv = priority_inversion_time(trace, ep, &med_mks);
                if ep_inv > 0 {
                    inversion_total_ns += ep_inv;
                    inversion_worst_ns = inversion_worst_ns.max(ep_inv);
                }
            }

            let pattern = if inherit_count > 0 {
                if lmh_count > 0 {
                    "Mutex inherit + L/M/H"
                } else {
                    "Mutex inherit"
                }
            } else if lmh_count > 0 || inv_count > 0 {
                "L/M/H pattern"
            } else {
                "Boost only"
            }
            .to_string();

            PriorityStatsRow {
                task_mk: mk.clone(),
                label: eps[0].task_label.clone(),
                base_pri,
                peak_pri,
                episode_count: eps.len(),
                total_ns,
                inversion_worst_ns,
                inversion_total_ns,
                pattern,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.inversion_total_ns
            .cmp(&a.inversion_total_ns)
            .then_with(|| {
                b.total_ns
                    .cmp(&a.total_ns)
                    .then_with(|| a.label.cmp(&b.label))
            })
    });
    rows
}

/// Wall-clock time within `ep` where a medium-priority task actually runs
/// while the boosted holder does not — the measured inversion duration.
/// `0` when the episode has no medium candidates. Port of
/// `_priority_inversion_time`.
fn priority_inversion_time(
    trace: &Trace,
    ep: &PriorityEpisode,
    med_mks: &std::collections::HashSet<&str>,
) -> i64 {
    let (lo, hi) = (ep.start_ns, ep.stop_ns);
    if med_mks.is_empty() || hi <= lo {
        return 0;
    }

    let mut med_iv: Vec<(i64, i64)> = Vec::new();
    for segs in trace.core_segs.values() {
        let k = segs.partition_point(|s| s.start < lo).saturating_sub(1);
        for seg in &segs[k..] {
            if seg.start >= hi {
                break;
            }
            if seg.end <= lo {
                continue;
            }
            if med_mks.contains(task_merge_key(trace.seg_task(seg)).as_str()) {
                med_iv.push((seg.start.max(lo), seg.end.min(hi)));
            }
        }
    }
    if med_iv.is_empty() {
        return 0;
    }

    let med_union = merge_intervals(med_iv);
    let hold_iv: Vec<(i64, i64)> = trace
        .segments
        .iter()
        .filter(|s| task_merge_key(trace.seg_task(s)) == ep.mk)
        .map(|s| (s.start.max(lo), s.end.min(hi)))
        .filter(|&(a, b)| b > a)
        .collect();
    let hold_union = merge_intervals(hold_iv);

    let med_total: i64 = med_union.iter().map(|(a, b)| b - a).sum();
    med_total - intervals_overlap_measure(&med_union, &hold_union)
}

/// Sort + coalesce overlapping/touching `(a, b)` intervals (`a < b`).
/// Port of `_merge_intervals`.
fn merge_intervals(mut intervals: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    if intervals.is_empty() {
        return Vec::new();
    }
    intervals.sort();
    let mut out: Vec<(i64, i64)> = vec![intervals[0]];
    for &(a, b) in &intervals[1..] {
        let last = out.last_mut().expect("out is never empty here");
        if a <= last.1 {
            if b > last.1 {
                last.1 = b;
            }
        } else {
            out.push((a, b));
        }
    }
    out
}

/// Total length of the intersection of two coalesced (sorted,
/// non-overlapping) interval lists. Port of `_intervals_overlap_measure`.
fn intervals_overlap_measure(a: &[(i64, i64)], b: &[(i64, i64)]) -> i64 {
    let (mut i, mut j) = (0usize, 0usize);
    let mut total = 0i64;
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if hi > lo {
            total += hi - lo;
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    total
}

fn count_ping_pong(migrations: &[Migration], window: i64) -> usize {
    migrations
        .windows(3)
        .filter(|triple| {
            let [a, b, c] = triple else { unreachable!() };
            b.ns - a.ns <= window
                && c.ns - b.ns <= window
                && a.to_core == b.from_core
                && b.to_core == c.from_core
                && a.from_core == c.to_core
        })
        .count()
}

/// One migrated task's per-task migration profile — the "Core Migrations"
/// table row. Port of the tuple `_migration_rows` returns, whole-trace
/// scope only (V1's own `lo`/`hi` scoping is a UI cursor-range concern),
/// carrying every *numeric* field of V1's 15-field row; the display
/// strings V1 pre-formats into the same tuple (rate label, dwell/gap
/// times) are built from these by the consumer instead — see
/// `btf_report::csv::migrations_csv`.
/// `EvidenceQuality::Derived` — every field is arithmetic over
/// already-measured segments/migrations.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskMigrationRow {
    pub task_mk: String,
    pub label: String,
    pub migration_count: usize,
    pub core_count: usize,
    /// Every core this task ran on, in core order, joined with `", "` —
    /// V1's `cores_str`.
    pub cores_str: String,
    pub primary_core: String,
    pub primary_pct: f64,
    pub ping_pong_count: usize,
    /// Migrations per second of this task's own active time, or `None`
    /// when it can't be computed (no active time at all) — port of
    /// `_format_migration_rate`'s numeric return value, which V1 itself
    /// represents as a `-1.0` sentinel rather than `None`; every
    /// threshold check that reads it only ever compares with `>=`
    /// against a positive constant, so the two representations are
    /// behaviorally identical and `Option<f64>` is clearer here.
    pub rate_per_s: Option<f64>,
    pub avg_dwell_tu: i64,
    /// `TICK` events that landed while this task was on-CPU — port of
    /// `_tick_count_for_task`; feeds the rate label's `/tick` half.
    pub tick_count: usize,
    /// Migrations with at least one STI event within
    /// [`MIGRATION_STI_WINDOW`] trace time units — port of
    /// `_migration_sti_near_count`.
    pub sti_near_count: usize,
    /// Mean positive post-migration gap (`Migration::gap_ns`), truncated
    /// like V1's own `int(avg_after)`; `None` when no migration has a
    /// positive gap (V1's `"-"`).
    pub avg_gap_after_tu: Option<i64>,
    /// Mean positive off-CPU gap between *any* two consecutive slices of
    /// this task (port of `_blocking_time_samples`), truncated the same
    /// way; `None` when there are no such gaps.
    pub avg_gap_other_tu: Option<i64>,
    pub quality: EvidenceQuality,
}

impl TaskMigrationRow {
    /// Port of `_format_migration_rate`'s display label (the numeric half
    /// is [`Self::rate_per_s`]): `"<n>/s · <n>/tick"`, either half alone
    /// when the other can't be computed, `"-"` when neither can. Shared by
    /// the migrations CSV and the `thrashing` finding's text, exactly as
    /// V1 shares the one pre-formatted tuple field.
    pub fn rate_label(&self) -> String {
        if self.migration_count == 0 {
            return "-".to_string();
        }
        let per_s = self.rate_per_s.map(|r| format!("{r:.2}/s"));
        let per_tick = (self.tick_count > 0).then(|| {
            format!(
                "{:.3}/tick",
                self.migration_count as f64 / self.tick_count as f64
            )
        });
        match (per_s, per_tick) {
            (Some(s), Some(t)) => format!("{s} \u{b7} {t}"),
            (Some(s), None) => s,
            (None, Some(t)) => t,
            (None, None) => "-".to_string(),
        }
    }

    /// V1's `avg_dwell` display field: `_format_time_web(avg_dwell_tu)`,
    /// or `"-"` when zero.
    pub fn dwell_label(&self, time_scale: &str) -> String {
        web_time_or_dash(Some(self.avg_dwell_tu), time_scale)
    }
}

/// `_format_time_web(v)` when `v` is truthy, else V1's `"-"` placeholder —
/// the pattern every `_migration_rows` display column uses.
pub fn web_time_or_dash(value: Option<i64>, time_scale: &str) -> String {
    match value {
        Some(v) if v != 0 => format_time_web(v, time_scale),
        _ => "-".to_string(),
    }
}

/// Port of `_MIGRATION_STI_WINDOW`: a migration counts as "STI near" when
/// an STI event lands within this many trace time units either side.
pub const MIGRATION_STI_WINDOW: i64 = 500;

/// Port of `_migration_sti_near_count` — `sti_times` must be sorted
/// (`Trace::sti_event_times` is).
fn migration_sti_near_count(sti_times: &[i64], migrations: &[Migration]) -> usize {
    migrations
        .iter()
        .filter(|m| {
            // bisect_left(lo) .. bisect_right(hi) non-empty.
            let i0 = sti_times.partition_point(|&t| t < m.ns - MIGRATION_STI_WINDOW);
            let i1 = sti_times.partition_point(|&t| t <= m.ns + MIGRATION_STI_WINDOW);
            i1 > i0
        })
        .count()
}

/// Port of `_tick_count_for_task` (full-trace scope): TICKs falling
/// inside one of `segs`' closed `[start, end]` intervals, walked with V1's
/// own single monotonic cursor (so it assumes `tick_times` is sorted,
/// exactly like V1 does).
fn tick_count_for_task(segs: &[&Segment], tick_times: &[i64]) -> usize {
    let mut clipped: Vec<(i64, i64)> = segs
        .iter()
        .filter(|s| s.start <= s.end)
        .map(|s| (s.start, s.end))
        .collect();
    clipped.sort_by_key(|&(lo, _)| lo);
    if clipped.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    for &t in tick_times {
        while i + 1 < clipped.len() && clipped[i + 1].0 <= t {
            i += 1;
        }
        let (lo, hi) = clipped[i];
        if lo <= t && t <= hi {
            count += 1;
        }
    }
    count
}

/// Port of `int(sum(xs) / len(xs))` over positive samples — `None` for
/// an empty list (V1's own falsy-average `"-"` branch; every sample is
/// `> 0`, so a non-empty mean is always `>= 1` and never collides with
/// that branch).
fn truncated_mean(samples: &[i64]) -> Option<i64> {
    if samples.is_empty() {
        return None;
    }
    Some((samples.iter().sum::<i64>() as f64 / samples.len() as f64) as i64)
}

/// One row per migrated task — [`Trace::migrated_task_keys`], V1's
/// `_is_migrated_task` over `trace.tasks`, including its fallback to
/// "ran on 2+ cores" when the trace records no migrations at all — sorted
/// by migration count descending then label ascending, stable over task
/// order (port of `_migration_rows`' own
/// `sort(key=lambda r: (-r[2], r[1].lower()))`). Reuses [`count_ping_pong`]
/// with the same window `migration_summary` already uses.
pub fn task_migration_rows(trace: &Trace) -> Vec<TaskMigrationRow> {
    let segs_by_mk: std::collections::HashMap<String, Vec<&Segment>> =
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .collect();
    let multiplier = match trace.meta.time_scale() {
        "ns" => 1.0,
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        _ => 1.0,
    };

    let no_migrations: Vec<Migration> = Vec::new();
    let mut rows: Vec<TaskMigrationRow> = trace
        .migrated_task_keys()
        .into_iter()
        .filter_map(|mk| {
            let migs = trace.migrations_by_mk.get(mk).unwrap_or(&no_migrations);
            let empty: Vec<&Segment> = Vec::new();
            let segs = segs_by_mk.get(mk).unwrap_or(&empty);

            // Insertion-ordered (first-seen core first), so the strict `>`
            // scan below breaks exact ties the way Python's
            // `max(core_time, key=core_time.get)` does over its dict.
            let mut core_time: Vec<(&str, i64)> = Vec::new();
            let mut cores: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for seg in segs {
                cores.insert(trace.seg_core(seg));
                let dur = (seg.end - seg.start).max(0);
                match core_time
                    .iter_mut()
                    .find(|(c, _)| **c == *trace.seg_core(seg))
                {
                    Some((_, t)) => *t += dur,
                    None => core_time.push((trace.seg_core(seg), dur)),
                }
            }
            let total: i64 = core_time.iter().map(|(_, t)| t).sum();
            if total <= 0 && migs.is_empty() {
                return None;
            }

            let (primary_core, primary_pct) = if total > 0 {
                let mut best_core = "";
                let mut best_time = i64::MIN;
                for &(core, t) in &core_time {
                    if t > best_time {
                        best_time = t;
                        best_core = core;
                    }
                }
                (
                    best_core.to_string(),
                    100.0 * best_time as f64 / total as f64,
                )
            } else {
                let mut sorted_cores: Vec<&str> = cores.iter().copied().collect();
                sorted_cores.sort();
                (
                    sorted_cores.first().copied().unwrap_or("-").to_string(),
                    0.0,
                )
            };

            let ping_pong_count = count_ping_pong(migs, 1_000);

            // `_core_dwell_samples` keeps only positive-length runs.
            let dwell_samples: Vec<i64> = segs
                .iter()
                .map(|s| s.end - s.start)
                .filter(|&d| d > 0)
                .collect();
            let avg_dwell_tu = if dwell_samples.is_empty() {
                0
            } else {
                round_half_to_even(
                    dwell_samples.iter().sum::<i64>() as f64 / dwell_samples.len() as f64,
                )
            };

            let active_s = total as f64 * multiplier / 1_000_000_000.0;
            // `_format_migration_rate` returns -1 (no rate) for 0 migrations.
            let rate_per_s = if !migs.is_empty() && total > 0 && active_s > 0.0 {
                Some(migs.len() as f64 / active_s)
            } else {
                None
            };

            let gaps_after: Vec<i64> = migs.iter().map(|m| m.gap_ns).filter(|&g| g > 0).collect();
            // `_blocking_time_samples`: positive gaps between consecutive
            // slices (`segs` is already sorted by start) lying fully inside
            // the scope, so slices cut at its edges are left out.
            let whole: Vec<&Segment> = segs
                .iter()
                .copied()
                .filter(|s| !trace.is_cut_slice(s))
                .collect();
            let gaps_other: Vec<i64> = whole
                .windows(2)
                .map(|w| w[1].start - w[0].end)
                .filter(|&g| g > 0)
                .collect();

            let raw = trace.task_repr.get(mk).map(String::as_str).unwrap_or(mk);
            let mut core_list: Vec<&str> = cores.iter().copied().collect();
            core_list.sort_by_key(|c| core_sort_key(c));
            Some(TaskMigrationRow {
                cores_str: core_list.join(", "),
                task_mk: mk.to_string(),
                label: task_display_name(raw),
                migration_count: migs.len(),
                core_count: cores.len(),
                primary_core,
                primary_pct,
                ping_pong_count,
                rate_per_s,
                avg_dwell_tu,
                tick_count: tick_count_for_task(segs, &trace.tick_sti_times),
                sti_near_count: migration_sti_near_count(&trace.sti_event_times, migs),
                avg_gap_after_tu: truncated_mean(&gaps_after),
                avg_gap_other_tu: truncated_mean(&gaps_other),
                quality: EvidenceQuality::Derived,
            })
        })
        .collect();

    // Stable over `trace.tasks` order, like V1's
    // `rows.sort(key=lambda r: (-r[2], r[1].lower()))`.
    rows.sort_by(|a, b| {
        b.migration_count
            .cmp(&a.migration_count)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_trace() -> Trace {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        Trace::from_text(&text)
    }

    #[test]
    fn zero_span_has_no_utilization_rows() {
        let trace = Trace::from_text("");
        assert!(core_utilization(&trace).is_empty());
        assert!(task_cpu(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_core_utilization_exactly() {
        // Live V1 `_core_util_pct_rows(trace)`.
        let trace = fixture_trace();
        let rows = core_utilization(&trace);
        assert_eq!(rows.len(), 2);
        assert_eq!(&*rows[0].core, "Core_0");
        assert_eq!(rows[0].active_tu, 207_039);
        assert!((rows[0].pct - 69.628_984_415_462_13).abs() < 1e-12);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
        assert_eq!(&*rows[1].core, "Core_1");
        assert_eq!(rows[1].active_tu, 116_425);
        assert!((rows[1].pct - 39.154_722_108_250_99).abs() < 1e-12);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_task_cpu_exactly() {
        // Live V1 `trace.task_cpu_ns` and `_task_cpu_rows`: 57 tasks,
        // total active time 323464, led by Med[93].
        let trace = fixture_trace();
        let rows = task_cpu(&trace);
        assert_eq!(rows.len(), 57);
        assert_eq!(rows.iter().map(|row| row.active_tu).sum::<i64>(), 323_464);
        assert_eq!(
            rows[0].task_mk,
            btf_core::format::task_name::task_merge_key("Med[93]")
        );
        assert_eq!(rows[0].active_tu, 52_970);
        assert!((rows[0].pct - 17.814_263_517_921_884).abs() < 1e-12);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_task_core_matrix_exactly() {
        // Live V1 `task_core_matrix(..., limit=80)`: 57 rows. Runner[1]
        // is the first multi-core row and splits 23757 units 14685/9072.
        let trace = fixture_trace();
        let rows = task_core_matrix(&trace);
        assert_eq!(rows.len(), 57);
        let runner_mk = btf_core::format::task_name::task_merge_key("Runner[1]");
        let runner = rows
            .iter()
            .find(|row| row.task_mk == runner_mk)
            .expect("Runner[1] is present");
        assert_eq!(runner.total_tu, 23_757);
        assert_eq!(runner.cells.len(), 2);
        assert_eq!(runner.cells[0].core, "Core_0");
        assert_eq!(runner.cells[0].active_tu, 14_685);
        assert!((runner.cells[0].pct_span - 4.938_690_952_627_579).abs() < 1e-12);
        assert!((runner.cells[0].pct_task - 61.813_360_272_761_71).abs() < 1e-12);
        assert_eq!(runner.cells[0].first_start_ns, Some(1_013_370));
        assert_eq!(runner.cells[0].first_stop_ns, Some(1_014_756));
        assert_eq!(runner.cells[1].core, "Core_1");
        assert_eq!(runner.cells[1].active_tu, 9_072);
        assert!((runner.cells[1].pct_task - 38.186_639_727_238_29).abs() < 1e-12);
        assert_eq!(runner.cells[1].first_start_ns, Some(1_062_680));
        assert_eq!(runner.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_core_utilization_over_time() {
        // Live V1 `core_util_over_time(events, core_names)`, default 16
        // bins. Pin the complete geometry and first two cells.
        let trace = fixture_trace();
        let grid = core_utilization_over_time(&trace, DEFAULT_CORE_TIME_BINS);
        assert_eq!(grid.cores, ["Core_0", "Core_1"]);
        assert_eq!(grid.lo, 1_013_370);
        assert_eq!(grid.hi, 1_310_623);
        assert_eq!(grid.bin_tu, 18_578);
        assert_eq!(grid.bins.len(), 16);
        let first = &grid.bins[0];
        assert_eq!(first.start_ns, 1_013_370);
        assert_eq!(first.stop_ns, 1_031_948);
        assert_eq!(first.cells[0].active_tu, 16_455);
        assert_eq!(first.cells[0].pct, 88.6);
        assert_eq!(first.cells[1].active_tu, 14_719);
        assert_eq!(first.cells[1].pct, 79.2);
        assert_eq!(first.peak_pct, 88.6);
        assert_eq!(first.peak_core, "Core_0");
        assert_eq!(grid.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_migration_summary() {
        // Live V1 `_migration_summary(trace)`.
        let trace = fixture_trace();
        let summary = migration_summary(&trace);
        assert_eq!(summary.total, 610);
        assert!((summary.rate_per_s - 2_051.482_111_748_602_6).abs() < 1e-9);
        let top_task = summary.top_task.expect("a migrated task exists");
        assert_eq!(
            top_task.task_mk,
            btf_core::format::task_name::task_merge_key("CS[6]")
        );
        assert_eq!(top_task.count, 61);
        let top_pair = summary.top_pair.expect("a migration pair exists");
        assert_eq!(&*top_pair.from_core, "Core_0");
        assert_eq!(&*top_pair.to_core, "Core_1");
        assert_eq!(top_pair.count, 306);
        assert_eq!(summary.median_dwell_tu, 77);
        assert_eq!(summary.ping_pong_count, 0);
        assert_eq!(summary.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn a_trace_with_no_migrations_has_no_core_pair_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(core_pair_rows(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_core_pair_rows_exactly() {
        // Live V1 `_core_pair_rows(trace)`: two rows, count-descending —
        // ("Core_0", "Core_1", 306, 0, 805) and
        // ("Core_1", "Core_0", 304, 0, 345). Both counts sum to 610,
        // matching `trace.migrations.len()` exactly (every migration in
        // this two-core fixture is between these same two cores).
        let trace = fixture_trace();
        let rows = core_pair_rows(&trace);
        assert_eq!(rows.len(), 2);

        assert_eq!(&*rows[0].from_core, "Core_0");
        assert_eq!(&*rows[0].to_core, "Core_1");
        assert_eq!(rows[0].count, 306);
        assert_eq!(rows[0].bounces, 0);
        assert_eq!(rows[0].avg_gap_tu, 805);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(&*rows[1].from_core, "Core_1");
        assert_eq!(&*rows[1].to_core, "Core_0");
        assert_eq!(rows[1].count, 304);
        assert_eq!(rows[1].bounces, 0);
        assert_eq!(rows[1].avg_gap_tu, 345);

        let total: usize = rows.iter().map(|r| r.count).sum();
        assert_eq!(total, trace.migrations.len());
    }

    #[test]
    fn core_pair_rows_count_a_lock_bounce_migration() {
        // Same shape as `parser::sync`'s own
        // `lock_bounce_detects_a_migration_during_a_cross_core_mutex_hold`
        // test: a mutex held across the exact core switch counts toward
        // this pair's `bounces`, not just its `count`.
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
5100,Core_0,0,T,Worker[1],0,preempt,\n\
5150,Core_1,0,T,Worker[1],0,resume,\n\
6000,Core_1,0,STI,mutex,0,trigger,give 0x1000\n\
6100,Core_1,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = core_pair_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(&*rows[0].from_core, "Core_0");
        assert_eq!(&*rows[0].to_core, "Core_1");
        assert_eq!(rows[0].count, 1);
        assert_eq!(rows[0].bounces, 1);
    }

    #[test]
    fn a_task_with_no_affinity_history_has_no_row() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(task_core_affinity(&trace).is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_task_core_affinity_exactly() {
        // Live V1 `_task_core_affinity_rows(trace)`: three rows, sorted by
        // merge key ("\x00103\x00Aff" < "\x00104\x00Aff" < "\x00105\x00AffM"),
        // none with violations on this fixture —
        // [('Aff[103]', '0x1', 'Core_0', '—'),
        //  ('Aff[104]', '0x2', 'Core_1', '—'),
        //  ('AffM[105]', '0x1 → 0x2', 'Core_0, Core_1', '—')].
        let trace = fixture_trace();
        let rows = task_core_affinity(&trace);
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0].label, "Aff[103]");
        assert_eq!(rows[0].mask_history, vec![0x1]);
        assert_eq!(rows[0].observed_cores, vec!["Core_0".to_string()]);
        assert!(rows[0].violation_cores.is_empty());
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].label, "Aff[104]");
        assert_eq!(rows[1].mask_history, vec![0x2]);
        assert_eq!(rows[1].observed_cores, vec!["Core_1".to_string()]);
        assert!(rows[1].violation_cores.is_empty());

        assert_eq!(rows[2].label, "AffM[105]");
        assert_eq!(rows[2].mask_history, vec![0x1, 0x2]);
        assert_eq!(
            rows[2].observed_cores,
            vec!["Core_0".to_string(), "Core_1".to_string()]
        );
        assert!(rows[2].violation_cores.is_empty());
    }

    #[test]
    fn task_core_affinity_flags_a_slice_that_violates_its_active_mask() {
        // Hand-built positive case: this fixture's golden data has zero
        // violations, so this exercises the branch the golden check can't —
        // matching the lesson `core_pair_rows`/`build_lock_bounce_migration_set`
        // already established (an empty golden result alone doesn't prove
        // the logic works).
        //
        // Worker[1] is restricted to Core_0 only (mask 0x1) at t=1000, then
        // runs on Core_1 at t=2000 — a violation — before being re-permitted
        // for both cores (mask 0x3) at t=3000 and running on Core_1 again at
        // t=4000, which must NOT be flagged.
        let text = "\
1000,Core_0,0,STI,task,0,trigger,affinity_set Worker[1] 0x1\n\
1500,Core_0,0,T,Worker[1],0,resume,\n\
1600,Core_0,0,T,Worker[1],0,preempt,\n\
2000,Core_1,0,T,Worker[1],0,resume,\n\
2100,Core_1,0,T,Worker[1],0,preempt,\n\
3000,Core_1,0,STI,task,0,trigger,affinity_set Worker[1] 0x3\n\
4000,Core_1,0,T,Worker[1],0,resume,\n\
4100,Core_1,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = task_core_affinity(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mask_history, vec![0x1, 0x3]);
        assert_eq!(
            rows[0].observed_cores,
            vec!["Core_0".to_string(), "Core_1".to_string()]
        );
        assert_eq!(rows[0].violation_cores, vec!["Core_1".to_string()]);
    }

    #[test]
    fn a_task_that_is_never_preempted_has_no_preemption_chain_row() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(preemption_chain_rows(&trace).is_empty());
    }

    #[test]
    fn preemption_chain_groups_repeated_preemptions_by_the_same_task() {
        // A runs, is preempted twice by B on the same core, for two
        // different durations — must collapse to one (A, B) row with
        // count 2, summed total, and the correct avg/max. B necessarily
        // runs twice to do this, so it also has >=2 segments of its own
        // and is preempted once by A in between — that reciprocal (B, A)
        // row is expected, not a bug, and is asserted too.
        let text = "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1100,Core_0,0,T,B,0,resume,\n\
1200,Core_0,0,T,B,0,preempt,\n\
1200,Core_0,0,T,A,0,resume,\n\
1300,Core_0,0,T,A,0,preempt,\n\
1300,Core_0,0,T,B,0,resume,\n\
1350,Core_0,0,T,B,0,preempt,\n\
1350,Core_0,0,T,A,0,resume,\n\
1400,Core_0,0,T,A,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let mut rows = preemption_chain_rows(&trace);
        rows.sort_by(|a, b| a.preemptor_label.cmp(&b.preemptor_label));
        assert_eq!(rows.len(), 2);

        assert_eq!(rows[0].victim_label, "B");
        assert_eq!(rows[0].preemptor_label, "A");
        assert_eq!(rows[0].count, 1);
        assert_eq!(rows[0].total_tu, 100);
        assert_eq!(rows[0].avg_tu, 100);
        assert_eq!(rows[0].max_tu, 100);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].victim_label, "A");
        assert_eq!(rows[1].preemptor_label, "B");
        assert_eq!(rows[1].count, 2);
        assert_eq!(rows[1].total_tu, 150);
        assert_eq!(rows[1].avg_tu, 75);
        assert_eq!(rows[1].max_tu, 100);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_preemption_chain_rows_exactly() {
        // Live V1 `_preemption_chain_rows(trace)`: 202 (victim, preemptor)
        // pairs from 1425 raw preemption events, totaling 142605 native
        // time units summed across every row's `total`. Top two rows by
        // total time descending:
        // ('MX[16]','MX[20]', 24, 3966, 165, 240) and
        // ('MX[20]','MX[18]', 25, 3943, 158, 239).
        let trace = fixture_trace();
        let rows = preemption_chain_rows(&trace);
        assert_eq!(rows.len(), 202);
        assert_eq!(rows.iter().map(|r| r.count).sum::<usize>(), 1425);
        assert_eq!(rows.iter().map(|r| r.total_tu).sum::<i64>(), 142_605);

        assert_eq!(rows[0].victim_label, "MX[16]");
        assert_eq!(rows[0].preemptor_label, "MX[20]");
        assert_eq!(rows[0].count, 24);
        assert_eq!(rows[0].total_tu, 3_966);
        assert_eq!(rows[0].avg_tu, 165);
        assert_eq!(rows[0].max_tu, 240);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].victim_label, "MX[20]");
        assert_eq!(rows[1].preemptor_label, "MX[18]");
        assert_eq!(rows[1].count, 25);
        assert_eq!(rows[1].total_tu, 3_943);
        assert_eq!(rows[1].avg_tu, 158);
        assert_eq!(rows[1].max_tu, 239);
    }

    #[test]
    fn preemption_matrix_uses_the_broader_between_slice_block_window() {
        let text = "\
100,Core_0,0,T,A,0,resume,\n\
150,Core_0,0,T,A,0,preempt,\n\
150,Core_0,0,T,B,0,resume,\n\
250,Core_0,0,T,B,0,preempt,\n\
250,Core_0,0,T,A,0,resume,\n\
300,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        let pairs = preemption_pairs(&trace);
        assert_eq!(pairs.len(), 1);
        assert_eq!(&*pairs[0].victim_label, "A");
        assert_eq!(&*pairs[0].preemptor_label, "B");
        assert_eq!(pairs[0].duration_tu, 100);
        let rows = preemption_matrix_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].top_label, "B (1)");
        assert_eq!(rows[0].story, "A → B → resumed");
    }

    #[test]
    fn real_fixture_matches_v1s_preemption_matrix_exactly() {
        // Live V1 harvest_ux_events → preemption_pairs: 8,953 UX events,
        // 6,657 overlap pairs totaling 695,404 native time units.
        let trace = fixture_trace();
        let pairs = preemption_pairs(&trace);
        assert_eq!(pairs.len(), 6_657);
        assert_eq!(
            pairs.iter().map(|pair| pair.duration_tu).sum::<i64>(),
            695_404
        );
        let rows = preemption_matrix_rows(&trace);
        assert_eq!(rows[0].victim_label, "Runner[1]");
        assert_eq!(rows[0].count, 1_068);
        assert_eq!(rows[0].total_tu, 117_083);
        assert_eq!(rows[0].max_tu, 1_406);
        assert_eq!(
            rows[0].top_label,
            "CS[5] (91), CS[7] (88), CS[10] (83), CS[9] (80)"
        );
        assert_eq!(rows[0].worst_start_tu, 1_140_459);
        assert_eq!(
            rows[0].story,
            "Runner[1] → CS[5] → CS[7] → CS[9] → CS[5] → CS[7] → CS[5] → resumed"
        );
    }

    #[test]
    fn a_trace_with_no_segments_has_no_concurrency_rows() {
        assert!(concurrent_core_active_rows(&Trace::from_text("")).is_empty());
    }

    #[test]
    fn concurrency_levels_are_computed_from_overlapping_and_solo_core_spans() {
        // Core_0 runs A for [1000,1100); Core_1 runs B for [1050,1150) —
        // overlapping by 50 units in the middle. Sweep: [1000,1050) is
        // 1-active (Core_0 only), [1050,1100) is 2-active (both), and
        // [1100,1150) is 1-active (Core_1 only) — so level 1 totals 100
        // and level 2 totals 50, out of a 150-unit span. Level 0 never
        // occurs and must not appear as a zero-duration row.
        let text = "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1050,Core_1,0,T,B,0,resume,\n\
1150,Core_1,0,T,B,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = concurrent_core_active_rows(&trace);
        assert_eq!(rows.len(), 2);

        assert_eq!(rows[0].active_cores, 1);
        assert_eq!(rows[0].duration_tu, 100);
        assert!((rows[0].pct - (100.0 / 150.0 * 100.0)).abs() < 1e-9);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].active_cores, 2);
        assert_eq!(rows[1].duration_tu, 50);
        assert!((rows[1].pct - (50.0 / 150.0 * 100.0)).abs() < 1e-9);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_concurrent_core_active_rows_exactly() {
        // Live V1 `_concurrent_core_active_rows(trace)`: three rows
        // covering the full 297346-unit span (`time_max - time_min`)
        // exactly — 0 active for 70225 (23.617...%), 1 active for 130778
        // (43.982...%), 2 active for 96343 (32.401...%).
        let trace = fixture_trace();
        let rows = concurrent_core_active_rows(&trace);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(|r| r.duration_tu).sum::<i64>(),
            trace.time_max - trace.time_min
        );

        assert_eq!(rows[0].active_cores, 0);
        assert_eq!(rows[0].duration_tu, 70_225);
        assert!((rows[0].pct - 23.617_267_425_827_15).abs() < 1e-9);

        assert_eq!(rows[1].active_cores, 1);
        assert_eq!(rows[1].duration_tu, 130_778);
        assert!((rows[1].pct - 43.981_758_624_632_58).abs() < 1e-9);

        assert_eq!(rows[2].active_cores, 2);
        assert_eq!(rows[2].duration_tu, 96_343);
        assert!((rows[2].pct - 32.400_973_949_540_27).abs() < 1e-9);
    }

    #[test]
    fn a_task_with_no_offcpu_gaps_has_no_switch_reason_row() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(switch_reason_rows(&trace).is_empty());
    }

    #[test]
    fn switch_reason_counts_a_preempted_gap_and_computes_its_rate() {
        // A is preempted once by B for a gap spanning exactly the second
        // half of a 1-second (1e9 ns) trace span, so the preempted rate
        // comes out to a clean 1.0/s. B only runs once, so it doesn't get
        // its own row (needs >=2 segments, same precondition as every
        // other `classify_offcpu_gaps` consumer).
        let text = "\
0,Core_0,0,T,A,0,resume,\n\
500000000,Core_0,0,T,A,0,preempt,\n\
500000000,Core_0,0,T,B,0,resume,\n\
600000000,Core_0,0,T,B,0,preempt,\n\
600000000,Core_0,0,T,A,0,resume,\n\
1000000000,Core_0,0,T,A,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = switch_reason_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "A");
        assert_eq!(rows[0].preempted, 1);
        assert_eq!(rows[0].blocked, 0);
        assert_eq!(rows[0].suspended, 0);
        assert_eq!(rows[0].period_wait, 0);
        assert_eq!(rows[0].unknown, 0);
        assert_eq!(rows[0].total, 1);
        assert!((rows[0].preempt_rate_per_s - 1.0).abs() < 1e-9);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_switch_reason_rows_exactly() {
        // Live V1 `_switch_reason_rows(trace)`: 54 rows. Column totals
        // across every row match the already-verified
        // `timing::classify_offcpu_gaps` golden counts exactly (1425
        // preempted, 61 blocked, 6 suspended, 16 period_wait, 1254
        // unknown), summing to 2762 total gaps. Top two rows by preempted
        // count descending: CS[7] (96/1/0/0/75, total 172) and CS[6]
        // (96/0/0/0/73, total 169) — both share the same preempted count
        // and preempt rate, tie-broken by total switches descending.
        let trace = fixture_trace();
        let rows = switch_reason_rows(&trace);
        assert_eq!(rows.len(), 54);

        assert_eq!(rows.iter().map(|r| r.preempted).sum::<usize>(), 1_425);
        assert_eq!(rows.iter().map(|r| r.blocked).sum::<usize>(), 61);
        assert_eq!(rows.iter().map(|r| r.suspended).sum::<usize>(), 6);
        assert_eq!(rows.iter().map(|r| r.period_wait).sum::<usize>(), 16);
        assert_eq!(rows.iter().map(|r| r.unknown).sum::<usize>(), 1_254);
        assert_eq!(rows.iter().map(|r| r.total).sum::<usize>(), 2_762);

        assert_eq!(rows[0].label, "CS[7]");
        assert_eq!(rows[0].preempted, 96);
        assert_eq!(rows[0].blocked, 1);
        assert_eq!(rows[0].suspended, 0);
        assert_eq!(rows[0].period_wait, 0);
        assert_eq!(rows[0].unknown, 75);
        assert_eq!(rows[0].total, 172);
        assert!((rows[0].preempt_rate_per_s - 322.856_201_193_222_7).abs() < 1e-9);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);

        assert_eq!(rows[1].label, "CS[6]");
        assert_eq!(rows[1].preempted, 96);
        assert_eq!(rows[1].total, 169);
        assert!((rows[1].preempt_rate_per_s - 322.856_201_193_222_7).abs() < 1e-9);
    }

    #[test]
    fn a_trace_with_no_segments_has_no_sched_load_bins() {
        assert!(sched_load_over_time(&Trace::from_text(""), DEFAULT_CORE_TIME_BINS).is_empty());
    }

    #[test]
    fn sched_load_over_time_has_no_load_balance_score_with_a_single_core() {
        // One continuous segment on one core spans the entire 1600-unit
        // grid: every bin is 100% busy on the only core there is, so
        // there's nothing to balance (`lb_score` must be `None`, not a
        // synthesized 100 or 0) and `sigma_pct` is exactly 0.0. The single
        // segment start (t=0) falls in bin 0 only, so `ctx` is 1 there and
        // 0 everywhere else.
        let text = "0,Core_0,0,T,A,0,resume,\n1600,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        let bins = sched_load_over_time(&trace, DEFAULT_CORE_TIME_BINS);
        assert_eq!(bins.len(), 16);
        assert_eq!(bins[0].start_ns, 0);
        assert_eq!(bins[0].stop_ns, 100);
        assert_eq!(bins[0].ctx, 1);
        assert!((bins[0].ctx_per_s - 10_000_000.0).abs() < 1e-6);
        assert_eq!(bins[0].sigma_pct, 0.0);
        assert_eq!(bins[0].lb_score, None);
        assert_eq!(bins[0].peak_pct, 100.0);
        assert_eq!(bins[0].busiest_core, "Core_0");
        assert_eq!(bins[0].quality, EvidenceQuality::Derived);

        for bin in &bins[1..] {
            assert_eq!(bin.ctx, 0);
            assert_eq!(bin.lb_score, None);
        }
    }

    #[test]
    fn real_fixture_matches_v1s_golden_sched_load_over_time_exactly() {
        // Live V1 `_sched_load_over_time_rows(trace, harvest_ux_events(trace))`
        // — confirmed empirically that its grid (`core_util_over_time`)
        // reports the identical lo/hi/bin_ns/cells as
        // `core_utilization_over_time`'s own already-verified golden grid,
        // so this only needs to check the fields this function adds:
        // ctx / ctx_per_s / sigma_pct / lb_score. 16 bins; bin 0, bin 1,
        // and the last bin (15) pinned exactly.
        let trace = fixture_trace();
        let bins = sched_load_over_time(&trace, DEFAULT_CORE_TIME_BINS);
        assert_eq!(bins.len(), 16);

        assert_eq!(bins[0].start_ns, 1_013_370);
        assert_eq!(bins[0].stop_ns, 1_031_948);
        assert_eq!(bins[0].ctx, 343);
        assert!((bins[0].ctx_per_s - 18_462.697_814_619_44).abs() < 1e-6);
        assert!((bins[0].sigma_pct - 4.699_999_999_999_996).abs() < 1e-9);
        assert!((bins[0].lb_score.unwrap() - 97.199_046_483_909_4).abs() < 1e-9);
        assert_eq!(bins[0].busiest_core, "Core_0");
        assert_eq!(bins[0].peak_pct, 88.6);
        assert_eq!(bins[0].quality, EvidenceQuality::Derived);

        assert_eq!(bins[1].ctx, 371);
        assert!((bins[1].ctx_per_s - 19_969.856_819_894_5).abs() < 1e-6);
        assert!((bins[1].sigma_pct - 1.549_999_999_999_997_2).abs() < 1e-9);
        assert!((bins[1].lb_score.unwrap() - 99.101_449_275_362_31).abs() < 1e-9);

        let last = &bins[15];
        assert_eq!(last.start_ns, 1_292_044);
        assert_eq!(last.stop_ns, 1_310_623);
        assert_eq!(last.ctx, 3);
        assert!((last.ctx_per_s - 161.472_630_389_149_06).abs() < 1e-6);
        assert!((last.sigma_pct - 0.55).abs() < 1e-9);
        assert!((last.lb_score.unwrap() - 50.0).abs() < 1e-9);
        assert_eq!(last.busiest_core, "Core_1");
        assert_eq!(last.peak_pct, 1.1);
    }

    #[test]
    fn a_trace_with_no_priority_instrumentation_has_no_priority_stats_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(!trace.has_priority_instrumentation);
        assert!(priority_stats_rows(&trace).is_empty());
    }

    #[test]
    fn priority_stats_measures_inversion_time_against_a_medium_priority_task() {
        // Holder (base pri 2) inherits pri 5 from t=1000 to t=3000 — a
        // classic mutex priority-inheritance episode. Med (base pri 3)
        // sits strictly between Holder's base and its boosted peak, so
        // it's flagged a medium-priority blocker. Holder itself never
        // actually runs (no resume/preempt beyond the synthetic
        // `create pri:2` note), so its `hold_union` is empty and the
        // full 1000 units Med spends running inside the episode window
        // counts as measured inversion time.
        let text = "\
0,Core_0,0,T,Holder[10],0,preempt,create pri:2\n\
0,Core_0,0,T,Med[20],0,preempt,create pri:3\n\
1000,Core_0,0,STI,task,0,trigger,priority_inherit Holder[10] pri:5\n\
1000,Core_0,0,T,Med[20],0,resume,\n\
2000,Core_0,0,T,Med[20],0,preempt,\n\
3000,Core_0,0,STI,task,0,trigger,priority_disinherit Holder[10] pri:2\n\
";
        let trace = Trace::from_text(text);
        assert!(trace.has_priority_instrumentation);
        let rows = priority_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Holder[10]");
        assert_eq!(rows[0].base_pri, 2);
        assert_eq!(rows[0].peak_pri, 5);
        assert_eq!(rows[0].episode_count, 1);
        assert_eq!(rows[0].total_ns, 2_000);
        assert_eq!(rows[0].inversion_worst_ns, 1_000);
        assert_eq!(rows[0].inversion_total_ns, 1_000);
        assert_eq!(rows[0].pattern, "Mutex inherit + L/M/H");
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_priority_stats_rows_exactly() {
        // Live V1 `_priority_stats_rows(trace)`: 3 rows, sorted by
        // inversion total descending. Low[92] has a genuine measured
        // inversion (14577/43729 worst/total); Med[93] and PS[78] have
        // boost/inherit episodes with no measured inversion.
        let trace = fixture_trace();
        assert!(trace.has_priority_instrumentation);
        let rows = priority_stats_rows(&trace);
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0].label, "Low[92]");
        assert_eq!(rows[0].base_pri, 2);
        assert_eq!(rows[0].peak_pri, 4);
        assert_eq!(rows[0].episode_count, 3);
        assert_eq!(rows[0].total_ns, 80_163);
        assert_eq!(rows[0].inversion_worst_ns, 14_577);
        assert_eq!(rows[0].inversion_total_ns, 43_729);
        assert_eq!(rows[0].pattern, "Mutex inherit + L/M/H");
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].label, "Med[93]");
        assert_eq!(rows[1].base_pri, 3);
        assert_eq!(rows[1].peak_pri, 4);
        assert_eq!(rows[1].episode_count, 3);
        assert_eq!(rows[1].total_ns, 48_674);
        assert_eq!(rows[1].inversion_worst_ns, 0);
        assert_eq!(rows[1].inversion_total_ns, 0);
        assert_eq!(rows[1].pattern, "Mutex inherit");

        assert_eq!(rows[2].label, "PS[78]");
        assert_eq!(rows[2].base_pri, 2);
        assert_eq!(rows[2].peak_pri, 4);
        assert_eq!(rows[2].episode_count, 1);
        assert_eq!(rows[2].total_ns, 241);
        assert_eq!(rows[2].inversion_worst_ns, 0);
        assert_eq!(rows[2].inversion_total_ns, 0);
        assert_eq!(rows[2].pattern, "L/M/H pattern");
    }

    #[test]
    fn task_migration_rows_carries_tick_sti_near_and_gap_averages() {
        // A: Core_0 [1000,1100] -> Core_1 [1300,1500] -> Core_0 [2000,2100]
        // -> Core_0 [2300,2400]: two migrations (gaps 200, 500) plus one
        // same-core gap (200). A migration is stamped at the previous
        // slice's end (1100, 1500): the STI at 700 is near the first only.
        // TICKs at 1050/1400 land on-CPU, 1700 doesn't.
        let text = "\
700,Core_0,0,STI,chan,0,trigger,x\n1000,Core_0,0,T,A,0,resume,\n\
1050,Core_0,0,STI,TICK,0,trigger,0\n1100,Core_0,0,T,A,0,preempt,\n\
1300,Core_1,0,T,A,0,resume,\n1400,Core_0,0,STI,TICK,0,trigger,1\n\
1500,Core_1,0,T,A,0,preempt,\n1700,Core_0,0,STI,TICK,0,trigger,2\n\
2000,Core_0,0,T,A,0,resume,\n2100,Core_0,0,T,A,0,preempt,\n\
2300,Core_0,0,T,A,0,resume,\n2400,Core_0,0,T,A,0,preempt,\n";
        let rows = task_migration_rows(&Trace::from_text(text));
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.migration_count, 2);
        assert_eq!(row.tick_count, 2);
        assert_eq!(row.sti_near_count, 1);
        assert_eq!(row.avg_gap_after_tu, Some(350));
        assert_eq!(row.avg_gap_other_tu, Some(300));
        assert_eq!(row.avg_dwell_tu, 125);
        assert_eq!(row.primary_core, "Core_0");
    }

    #[test]
    fn a_trace_with_no_migrations_has_no_task_migration_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(task_migration_rows(&trace).is_empty());
    }

    #[test]
    fn task_migration_rows_pairs_with_a_bounced_cross_core_mutex_hold() {
        // A single task W bounces Core_0<->Core_1 five times, each of the
        // first five hand-offs happening while a mutex is held across the
        // core switch — confirmed against the live V1 function directly:
        // 9 total migrations, 2 cores used, primary core Core_0 at
        // ~51.28% of active time, no ping-pong (gaps are 6000-10000 units
        // apart, well past the 1000-unit ping-pong window), and (with the
        // default "ns" time scale on this hand-built trace) a very high
        // rate given how short each slice is.
        let mut text = String::from("0,Core_0,0,STI,mutex,0,trigger,create 0x1000\n");
        let mut t: i64 = 10_000;
        for _ in 0..5 {
            let base = t;
            text.push_str(&format!("{base},Core_0,0,T,W,0,resume,\n"));
            text.push_str(&format!(
                "{},Core_0,0,STI,mutex,0,trigger,take 0x1000\n",
                base + 1000
            ));
            text.push_str(&format!("{},Core_0,0,T,W,0,preempt,\n", base + 2000));
            text.push_str(&format!("{},Core_1,0,T,W,0,resume,\n", base + 2100));
            text.push_str(&format!(
                "{},Core_1,0,STI,mutex,0,trigger,give 0x1000\n",
                base + 3000
            ));
            text.push_str(&format!("{},Core_1,0,T,W,0,preempt,\n", base + 4000));
            t = base + 10_000;
        }
        let trace = Trace::from_text(&text);
        let rows = task_migration_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "W");
        assert_eq!(rows[0].migration_count, 9);
        assert_eq!(rows[0].core_count, 2);
        assert_eq!(rows[0].primary_core, "Core_0");
        assert!((rows[0].primary_pct - 51.282_051_282_051_285).abs() < 1e-9);
        assert_eq!(rows[0].ping_pong_count, 0);
        assert!((rows[0].rate_per_s.unwrap() - 461_538.461_538_461_56).abs() < 1e-3);
        assert_eq!(rows[0].avg_dwell_tu, 1_950);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_task_migration_rows_exactly() {
        // Live V1 `_migration_rows(trace)`: 43 rows, migration counts
        // summing to exactly 610 (the same total `migration_summary`
        // already established). Top row by migration count: CS[6].
        let trace = fixture_trace();
        let rows = task_migration_rows(&trace);
        assert_eq!(rows.len(), 43);
        assert_eq!(rows.iter().map(|r| r.migration_count).sum::<usize>(), 610);

        assert_eq!(rows[0].label, "CS[6]");
        assert_eq!(rows[0].migration_count, 61);
        assert_eq!(rows[0].core_count, 2);
        assert_eq!(rows[0].primary_core, "Core_1");
        assert!((rows[0].primary_pct - 50.587_837_837_837_85).abs() < 1e-9);
        assert_eq!(rows[0].ping_pong_count, 0);
        assert!((rows[0].rate_per_s.unwrap() - 4_121.621_621_621_622).abs() < 1e-6);
        assert_eq!(rows[0].avg_dwell_tu, 87);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }
}
