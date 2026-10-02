//! Synchronization analysis.
//!
//! Implemented so far: mutex/semaphore, waiter × owner, mutex blocking,
//! queue backlog / semaphore level. "Queue analysis" is not a separate
//! function — V1's own Queue panel is `sync_object_stats_rows` filtered
//! to `kind == "queue"` (`_sync_object_stats_rows(..., kind_filter=
//! "queue")`), which this crate already returns unfiltered per its own
//! "return every row, let the presentation layer filter/limit" rule.
//!
//! All 5 Synchronization metrics are now covered.

use std::collections::HashMap;

use btf_core::numeric::round_half_to_even;
use btf_core::trace::Trace;

use crate::{percentile_index, EvidenceQuality};

/// A cross-core hold ratio this high on a meaningful sample is a warning
/// even with no explicit issue record (e.g. a queue whose holds almost
/// always move across cores). Below the sample floor, one stray issue on
/// a handful of holds is noise. Port of `_SYNC_MIN_SAMPLE`.
const SYNC_MIN_SAMPLE: usize = 20;
/// Port of `_SYNC_HIGH_BOUNCE_PCT`.
const SYNC_HIGH_BOUNCE_PCT: f64 = 25.0;

/// Port of `_sync_object_status`'s three string labels, kept structured
/// rather than as `"ok"`/`"warning"`/`"error"` strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncObjectStatus {
    Ok,
    Warning,
    Error,
}

/// One tracked sync object's summary. Port of `_sync_object_stats_rows`'s
/// tuple, whole-trace scope only (V1's own `lo`/`hi` scoping and
/// `kind_filter` are UI cursor-range/tab-filter concerns). Kept structured
/// (raw native-time-unit fields, a real `SyncObjectStatus` enum) rather
/// than V1's pre-formatted `_format_time` strings and `"OK"`/`"Warning"`/
/// `"Error"` labels — same "stable schema, not formatted strings" rule as
/// every other row in this crate. `EvidenceQuality::Derived` — every
/// field is arithmetic over already-measured hold data.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncObjectStatsRow {
    pub key: String,
    pub kind: String,
    pub ptr: String,
    pub label: String,
    pub hold_count: usize,
    pub issue_count: usize,
    pub avg_hold_ns: i64,
    pub status: SyncObjectStatus,
    pub bounces: usize,
    pub bounce_pct: f64,
    pub p95_hold_ns: i64,
    pub p99_hold_ns: i64,
    pub waiters: usize,
    pub max_nest: usize,
    pub quality: EvidenceQuality,
}

/// One row per tracked sync object (mutex/semaphore/queue), sorted by
/// status severity (error, then warning, then ok), then issue count
/// descending, then `"{kind} {ptr}"` label ascending — port of
/// `_sync_object_stats_rows`'s own
/// `sort(key=lambda r: (0 if error else 1 if warning else 2, -issues, label))`.
/// Empty when `Trace.has_sync_object_instrumentation` is `false`, matching
/// V1's own early return.
pub fn sync_object_stats_rows(trace: &Trace) -> Vec<SyncObjectStatsRow> {
    if !trace.has_sync_object_instrumentation {
        return Vec::new();
    }

    let mut rows: Vec<SyncObjectStatsRow> = trace
        .sync_objects
        .values()
        .map(|obj| {
            let n_holds = obj.holds.len();
            let avg_hold_ns = if n_holds > 0 {
                obj.holds.iter().map(|h| h.duration_ns).sum::<i64>() / n_holds as i64
            } else {
                0
            };
            let bounces = obj
                .holds
                .iter()
                .filter(|h| {
                    !h.take_core.is_empty() && !h.give_core.is_empty() && h.take_core != h.give_core
                })
                .count();
            let bounce_pct = if n_holds > 0 {
                round_half_to_even(1000.0 * bounces as f64 / n_holds as f64) as f64 / 10.0
            } else {
                0.0
            };

            let has_error = obj.issues.iter().any(|issue| issue.severity == "error");
            let mut status = if obj.issues.is_empty() {
                SyncObjectStatus::Ok
            } else if has_error {
                SyncObjectStatus::Error
            } else {
                SyncObjectStatus::Warning
            };
            if status == SyncObjectStatus::Ok
                && n_holds >= SYNC_MIN_SAMPLE
                && bounce_pct >= SYNC_HIGH_BOUNCE_PCT
            {
                status = SyncObjectStatus::Warning;
            }

            let mut hold_durations: Vec<i64> = obj.holds.iter().map(|h| h.duration_ns).collect();
            hold_durations.sort_unstable();
            let (p95_hold_ns, p99_hold_ns) = if hold_durations.is_empty() {
                (0, 0)
            } else {
                let n = hold_durations.len();
                (
                    hold_durations[percentile_index(n, 0.95)],
                    hold_durations[percentile_index(n, 0.99)],
                )
            };

            SyncObjectStatsRow {
                key: obj.key.clone(),
                kind: obj.kind.clone(),
                ptr: obj.ptr.clone(),
                label: format!("{} {}", obj.kind, obj.ptr),
                hold_count: n_holds,
                issue_count: obj.issues.len(),
                avg_hold_ns,
                status,
                bounces,
                bounce_pct,
                p95_hold_ns,
                p99_hold_ns,
                waiters: obj.waiters.len(),
                max_nest: obj.max_nest,
                quality: EvidenceQuality::Derived,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| {
                b.issue_count
                    .cmp(&a.issue_count)
                    .then_with(|| a.label.cmp(&b.label))
            })
    });
    rows
}

fn status_rank(status: SyncObjectStatus) -> u8 {
    match status {
        SyncObjectStatus::Error => 0,
        SyncObjectStatus::Warning => 1,
        SyncObjectStatus::Ok => 2,
    }
}

/// A near-zero (or small positive) gap this large between one mutex hold
/// ending and the next beginning still counts as the second holder having
/// waited out the first, rather than an unrelated later acquisition. Port
/// of `MUTEX_HANDOFF_SLACK_NS`. Despite the historical `_ns` naming (kept
/// for consistency with `Hold.start_ns`/`stop_ns`, same rationale as
/// `PriorityStatsRow`), this is compared directly against native
/// time-unit gaps, not converted nanoseconds.
const MUTEX_HANDOFF_SLACK_NS: i64 = 1_000_000;

/// One `(waiter, owner)` pair's aggregated mutex hand-off wait time. Port
/// of `waiter_owner_matrix`'s per-cell aggregate over
/// `pair_mutex_waits(harvest_mutex_holds(trace))`, without that
/// function's own top-N-task matrix restriction (returns every pair
/// uncapped, same "presentation layer applies its own limit" precedent as
/// `task_cpu`/`preemption_chain_rows`) and without its UI-navigation
/// fields (`jump_ns`, `section`). `EvidenceQuality::Heuristic`, matching
/// V1's own docstring on `pair_mutex_waits`: *"the next distinct acquirer
/// of a mutex waited out the prior hold"* is inferred from hold adjacency,
/// not measured directly — there is no actual "started waiting" event in
/// the trace format.
#[derive(Debug, Clone, PartialEq)]
pub struct MutexWaitRow {
    pub waiter_mk: String,
    pub waiter_label: String,
    pub owner_mk: String,
    pub owner_label: String,
    pub wait_count: usize,
    pub total_wait_ns: i64,
    pub worst_wait_ns: i64,
    pub quality: EvidenceQuality,
}

/// One inferred mutex hand-off: `nxt`'s holder waited out `prev`'s hold.
/// Shared by [`mutex_waiter_owner_rows`] and [`mutex_blocking_rows`] — the
/// two Synchronization metrics that both group this same underlying data,
/// just by a different key (`(waiter, owner)` vs. `(waiter, object)`).
/// Port of one `pair_mutex_waits` entry (`harvest_mutex_holds`'s own
/// filtering is inlined here directly from `Trace.sync_objects`, no
/// separate harvest step needed).
struct MutexHandoffWait {
    object_key: String,
    waiter_mk: String,
    waiter_label: String,
    owner_mk: String,
    owner_label: String,
    /// The owner's hold start (V1 `start` / `jump_ns`).
    start_ns: i64,
    duration_ns: i64,
}

/// For each mutex object, holds sorted by start, with each adjacent pair
/// of two different, known holders whose gap falls within
/// `[-1, MUTEX_HANDOFF_SLACK_NS]` counted as one hand-off wait. Port of
/// `pair_mutex_waits`'s loop body.
fn mutex_handoff_waits(trace: &Trace) -> Vec<MutexHandoffWait> {
    let mut waits = Vec::new();
    for obj in trace.sync_objects.values() {
        if obj.kind != "mutex" {
            continue;
        }
        let mut holds: Vec<&btf_core::parser::sync::Hold> = obj
            .holds
            .iter()
            .filter(|h| h.stop_ns > h.start_ns)
            .collect();
        holds.sort_by_key(|h| h.start_ns);

        for i in 1..holds.len() {
            let prev = holds[i - 1];
            let nxt = holds[i];
            let (Some(owner_mk), Some(waiter_mk)) = (&prev.holder_mk, &nxt.holder_mk) else {
                continue;
            };
            if owner_mk.is_empty() || waiter_mk.is_empty() || owner_mk == waiter_mk {
                continue;
            }
            let gap = nxt.start_ns - prev.stop_ns;
            if !(-1..=MUTEX_HANDOFF_SLACK_NS).contains(&gap) {
                continue;
            }
            waits.push(MutexHandoffWait {
                object_key: obj.key.clone(),
                waiter_mk: waiter_mk.clone(),
                waiter_label: nxt.holder_label.clone(),
                owner_mk: owner_mk.clone(),
                owner_label: prev.holder_label.clone(),
                start_ns: prev.start_ns,
                duration_ns: (prev.stop_ns - prev.start_ns).max(1),
            });
        }
    }
    waits
}

/// One inferred mutex hand-off wait (V1 `pair_mutex_waits` entry): the
/// waiter waited out the owner's hold `[start_ns, stop_ns)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutexWait {
    pub object_key: String,
    pub waiter_mk: String,
    pub waiter_label: String,
    pub owner_mk: String,
    pub owner_label: String,
    pub start_ns: i64,
    pub stop_ns: i64,
    /// `max(1, stop - start)`.
    pub duration_ns: i64,
}

/// Every inferred mutex hand-off wait, objects in key order. Heuristic,
/// like [`mutex_blocking_rows`].
pub fn mutex_waits(trace: &Trace) -> Vec<MutexWait> {
    let mut waits: Vec<MutexWait> = mutex_handoff_waits(trace)
        .into_iter()
        .map(|w| MutexWait {
            stop_ns: w.start_ns + w.duration_ns,
            object_key: w.object_key,
            waiter_mk: w.waiter_mk,
            waiter_label: w.waiter_label,
            owner_mk: w.owner_mk,
            owner_label: w.owner_label,
            start_ns: w.start_ns,
            duration_ns: w.duration_ns,
        })
        .collect();
    waits.sort_by(|a, b| a.object_key.cmp(&b.object_key));
    waits
}

/// `(start, duration)` of each hand-off wait of `waiter_mk` on mutex
/// `object_key` — the samples behind one [`MutexBlockingRow`]. Port of
/// `_mutex_wait_plot_points`.
pub fn mutex_wait_points(trace: &Trace, waiter_mk: &str, object_key: &str) -> Vec<(i64, i64)> {
    mutex_handoff_waits(trace)
        .into_iter()
        .filter(|w| w.waiter_mk == waiter_mk && w.object_key == object_key)
        .map(|w| (w.start_ns, w.duration_ns))
        .collect()
}

/// `(start, duration)` of each completed hold of sync object `key`. Port
/// of `_sync_hold_plot_points`.
pub fn sync_hold_points(trace: &Trace, key: &str) -> Vec<(i64, i64)> {
    if !trace.has_sync_object_instrumentation {
        return Vec::new();
    }
    trace.sync_objects.get(key).map_or_else(Vec::new, |obj| {
        obj.holds
            .iter()
            .filter(|h| h.stop_ns > h.start_ns)
            .map(|h| (h.start_ns, h.stop_ns - h.start_ns))
            .collect()
    })
}

/// `(total_wait_ns, wait_count, worst_wait_ns, waiter_label, owner_label)`
/// accumulator, keyed by `(waiter_mk, owner_mk)`.
type WaitTotals = HashMap<(String, String), (i64, usize, i64, String, String)>;

/// One row per distinct `(waiter, owner)` mutex pair, sorted by total wait
/// time descending, then case-sensitive waiter label then owner label
/// ascending (V1 itself never sorts the flat pair list — only the
/// top-N *task* ranking inside `waiter_owner_matrix` — so this ordering is
/// this port's own choice, not a silently-assumed V1 behavior). Port of
/// `waiter_owner_matrix`'s cell aggregation.
pub fn mutex_waiter_owner_rows(trace: &Trace) -> Vec<MutexWaitRow> {
    let mut totals: WaitTotals = HashMap::new();
    for w in mutex_handoff_waits(trace) {
        let entry = totals.entry((w.waiter_mk, w.owner_mk)).or_insert((
            0,
            0,
            0,
            w.waiter_label,
            w.owner_label,
        ));
        entry.0 += w.duration_ns;
        entry.1 += 1;
        entry.2 = entry.2.max(w.duration_ns);
    }

    let mut rows: Vec<MutexWaitRow> = totals
        .into_iter()
        .map(
            |(
                (waiter_mk, owner_mk),
                (total_wait_ns, wait_count, worst_wait_ns, waiter_label, owner_label),
            )| {
                MutexWaitRow {
                    waiter_mk,
                    waiter_label,
                    owner_mk,
                    owner_label,
                    wait_count,
                    total_wait_ns,
                    worst_wait_ns,
                    quality: EvidenceQuality::Heuristic,
                }
            },
        )
        .collect();

    rows.sort_by(|a, b| {
        b.total_wait_ns.cmp(&a.total_wait_ns).then_with(|| {
            a.waiter_label
                .cmp(&b.waiter_label)
                .then_with(|| a.owner_label.cmp(&b.owner_label))
        })
    });
    rows
}

/// One task's mutex-blocking summary for one specific object it waited
/// on. Port of `mutex_blocking_table`'s dict, grouped by `(waiter,
/// object)` rather than `(waiter, owner)` — the same underlying hand-off
/// facts as [`MutexWaitRow`], answering "which object blocks this task
/// the most" instead of "which task blocks this task the most".
/// `owner_label` is whichever owner was responsible for the *worst*
/// (longest) wait for this `(waiter, object)` pair, not every owner that
/// ever held it — matches V1's own `rec["owner"]` update, only touched
/// when a new max is found. `EvidenceQuality::Heuristic`, same rationale
/// as [`MutexWaitRow`].
#[derive(Debug, Clone, PartialEq)]
pub struct MutexBlockingRow {
    pub waiter_mk: String,
    pub waiter_label: String,
    pub object_key: String,
    pub owner_label: String,
    pub wait_count: usize,
    pub total_wait_ns: i64,
    pub worst_wait_ns: i64,
    pub quality: EvidenceQuality,
}

/// `(wait_count, total_wait_ns, worst_wait_ns, waiter_label,
/// owner_label_of_worst)` accumulator, keyed by `(waiter_mk, object_key)`.
type BlockingTotals = HashMap<(String, String), (usize, i64, i64, String, String)>;

/// One row per distinct `(waiter, object)` pair, sorted by total wait time
/// descending, then case-sensitive waiter label ascending — port of
/// `mutex_blocking_table`'s own
/// `sort(key=lambda r: (-r["total_ns"], r["task"]))`. Returns every row
/// uncapped rather than porting V1's own `limit` (default 24, clamped to
/// `[1, 60]`) — a presentation-layer top-N concern, same precedent as
/// `task_cpu`/`preemption_chain_rows`.
pub fn mutex_blocking_rows(trace: &Trace) -> Vec<MutexBlockingRow> {
    let mut totals: BlockingTotals = HashMap::new();
    for w in mutex_handoff_waits(trace) {
        let entry = totals.entry((w.waiter_mk, w.object_key)).or_insert((
            0,
            0,
            0,
            w.waiter_label,
            w.owner_label.clone(),
        ));
        entry.0 += 1;
        entry.1 += w.duration_ns;
        if w.duration_ns > entry.2 {
            entry.2 = w.duration_ns;
            entry.4 = w.owner_label;
        }
    }

    let mut rows: Vec<MutexBlockingRow> = totals
        .into_iter()
        .map(
            |(
                (waiter_mk, object_key),
                (wait_count, total_wait_ns, worst_wait_ns, waiter_label, owner_label),
            )| {
                MutexBlockingRow {
                    waiter_mk,
                    waiter_label,
                    object_key,
                    owner_label,
                    wait_count,
                    total_wait_ns,
                    worst_wait_ns,
                    quality: EvidenceQuality::Heuristic,
                }
            },
        )
        .collect();

    rows.sort_by(|a, b| {
        b.total_wait_ns
            .cmp(&a.total_wait_ns)
            .then_with(|| a.waiter_label.cmp(&b.waiter_label))
    });
    rows
}

/// One queue/semaphore's running fill-level summary over the whole trace.
/// Port of `_sync_level_rows`'s tuple (whole-trace scope only — V1's own
/// `lo`/`hi` scoping is a UI cursor-range concern), replaying
/// `Trace.sync_level_signals`' `(time, delta)` history: `+1` on
/// give/send, `-1` on take/recv (floored at 0), `0` (`create`) resets the
/// level. `EvidenceQuality::Derived` — a deterministic replay of already-
/// recorded events, not a heuristic inference.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueSemLevelRow {
    pub key: String,
    pub kind: String,
    pub ptr: String,
    pub label: String,
    pub max_level: i32,
    pub time_at_max_ns: i64,
    pub end_level: i32,
    /// Number of take/recv actions issued while the level was already 0.
    pub starved: usize,
    /// First time the level reached `max_level`, or `None` if `max_level`
    /// is 0 (never actually filled).
    pub peak_start_ns: Option<i64>,
    /// First starved take/recv's timestamp, or `None` if it never
    /// starved.
    pub first_starve_ns: Option<i64>,
    pub quality: EvidenceQuality,
}

/// One row per queue/semaphore with at least one recorded level signal,
/// sorted by max level descending, then starved count descending, then
/// `"{kind} {ptr}"` label ascending — port of `_sync_level_rows`'s own
/// `sort(key=lambda r: (-r[4], -r[7], r[3]))`. Empty when
/// `Trace.sync_level_signals` is empty (no queue/semaphore instrumentation
/// at all), matching V1's own behavior for that case.
pub fn queue_sem_level_rows(trace: &Trace) -> Vec<QueueSemLevelRow> {
    let eff_hi = trace.time_max;

    let mut rows: Vec<QueueSemLevelRow> = trace
        .sync_level_signals
        .iter()
        .filter_map(|(key, evts)| {
            if evts.is_empty() {
                return None;
            }

            // Pass 1: max_level / starved / first_starve.
            let mut lvl = 0i32;
            let mut max_level = 0i32;
            let mut starved = 0usize;
            let mut first_starve_ns: Option<i64> = None;
            for &(t, d) in evts {
                if d == 0 {
                    lvl = 0;
                } else if d < 0 && lvl == 0 {
                    starved += 1;
                    if first_starve_ns.is_none() {
                        first_starve_ns = Some(t);
                    }
                } else {
                    lvl = (lvl + d).max(0);
                    max_level = max_level.max(lvl);
                }
            }

            // Pass 2: time_at_max / peak_start / end_level, now that
            // max_level is known.
            let mut lvl = 0i32;
            let mut time_at_max_ns: i64 = 0;
            let mut last_t = evts[0].0;
            let mut peak_start_ns: Option<i64> = None;
            for &(t, d) in evts {
                if t > last_t && lvl == max_level && max_level > 0 {
                    time_at_max_ns += t - last_t;
                }
                last_t = t;
                if d == 0 {
                    lvl = 0;
                } else if d < 0 && lvl == 0 {
                    // Starved take/recv: level stays at 0.
                } else {
                    lvl = (lvl + d).max(0);
                    if max_level > 0 && lvl == max_level && peak_start_ns.is_none() {
                        peak_start_ns = Some(t);
                    }
                }
            }
            if eff_hi > last_t && lvl == max_level && max_level > 0 {
                time_at_max_ns += eff_hi - last_t;
            }

            let obj = trace.sync_objects.get(key)?;
            Some(QueueSemLevelRow {
                key: key.clone(),
                kind: obj.kind.clone(),
                ptr: obj.ptr.clone(),
                label: format!("{} {}", obj.kind, obj.ptr),
                max_level,
                time_at_max_ns,
                end_level: lvl,
                starved,
                peak_start_ns,
                first_starve_ns,
                quality: EvidenceQuality::Derived,
            })
        })
        .collect();

    rows.sort_by(|a, b| {
        b.max_level.cmp(&a.max_level).then_with(|| {
            b.starved
                .cmp(&a.starved)
                .then_with(|| a.label.cmp(&b.label))
        })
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
    fn a_trace_with_no_sync_instrumentation_has_no_sync_object_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(!trace.has_sync_object_instrumentation);
        assert!(sync_object_stats_rows(&trace).is_empty());
    }

    #[test]
    fn a_high_bounce_ratio_on_a_large_sample_is_flagged_warning_with_no_issues() {
        // 20 independent give-then-take (signal/consume) cycles on a
        // queue, each one signaled on Core_1 and consumed on Core_0 — a
        // 100% cross-core bounce ratio on a sample right at
        // `SYNC_MIN_SAMPLE`, with zero correctness issues (confirmed
        // against the live V1 function on this exact input before
        // writing this test — a queue's give-before-take pairing is not
        // the same open/close order as a mutex's take-then-give, and a
        // naive take-then-give construction here left a dangling
        // unmatched take/give at each end instead). Must still be
        // promoted from "ok" to "warning" by the bounce ratio alone,
        // matching the real fixture's own `queue:0x8001cf60` case.
        let mut text = String::new();
        for i in 0..20 {
            let base = 1000 + i * 100;
            text.push_str(&format!(
                "{t0},Core_1,0,STI,queue,0,trigger,give 0x1000\n{t1},Core_0,0,STI,queue,0,trigger,take 0x1000\n",
                t0 = base,
                t1 = base + 10,
            ));
        }
        let trace = Trace::from_text(&text);
        assert!(trace.has_sync_object_instrumentation);
        let rows = sync_object_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "queue 0x1000");
        assert_eq!(rows[0].hold_count, 20);
        assert_eq!(rows[0].issue_count, 0);
        assert_eq!(rows[0].avg_hold_ns, 10);
        assert_eq!(rows[0].bounces, 20);
        assert_eq!(rows[0].bounce_pct, 100.0);
        assert_eq!(rows[0].p95_hold_ns, 10);
        assert_eq!(rows[0].p99_hold_ns, 10);
        assert_eq!(rows[0].status, SyncObjectStatus::Warning);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_sync_object_stats_rows_exactly() {
        // Live V1 `_sync_object_stats_rows(trace)`: 22 rows, sorted
        // warning-before-ok. Top three are the sem objects flagged
        // "warning" purely from an orphan-give/orphan-take issue found
        // earlier in this project (1 issue each); the fourth is
        // `queue:0x8001cf60`, promoted to "warning" by a high bounce
        // ratio (72 holds, 43 bounces, 59.7%) with zero issues of its
        // own — exercising the `SYNC_MIN_SAMPLE`/`SYNC_HIGH_BOUNCE_PCT`
        // promotion path for real, not just in a hand-built case.
        let trace = fixture_trace();
        assert!(trace.has_sync_object_instrumentation);
        let rows = sync_object_stats_rows(&trace);
        assert_eq!(rows.len(), 22);

        assert_eq!(rows[0].label, "sem 0x8001a260");
        assert_eq!(rows[0].hold_count, 3);
        assert_eq!(rows[0].issue_count, 1);
        assert_eq!(rows[0].avg_hold_ns, 1_102);
        assert_eq!(rows[0].status, SyncObjectStatus::Warning);
        assert_eq!(rows[0].bounces, 2);
        assert_eq!(rows[0].bounce_pct, 66.7);
        assert_eq!(rows[0].p95_hold_ns, 1_296);
        assert_eq!(rows[0].p99_hold_ns, 1_296);
        assert_eq!(rows[0].waiters, 0);
        assert_eq!(rows[0].max_nest, 1);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].label, "sem 0x8001a310");
        assert_eq!(rows[1].hold_count, 1);
        assert_eq!(rows[1].issue_count, 1);
        assert_eq!(rows[1].status, SyncObjectStatus::Warning);

        assert_eq!(rows[2].label, "sem 0x8001a600");
        assert_eq!(rows[2].hold_count, 0);
        assert_eq!(rows[2].issue_count, 1);
        assert_eq!(rows[2].avg_hold_ns, 0);
        assert_eq!(rows[2].status, SyncObjectStatus::Warning);
        assert_eq!(rows[2].p95_hold_ns, 0);
        assert_eq!(rows[2].p99_hold_ns, 0);

        assert_eq!(rows[3].label, "queue 0x8001cf60");
        assert_eq!(rows[3].hold_count, 72);
        assert_eq!(rows[3].issue_count, 0);
        assert_eq!(rows[3].avg_hold_ns, 246);
        assert_eq!(rows[3].status, SyncObjectStatus::Warning);
        assert_eq!(rows[3].bounces, 43);
        assert_eq!(rows[3].bounce_pct, 59.7);
        assert_eq!(rows[3].p95_hold_ns, 439);
        assert_eq!(rows[3].p99_hold_ns, 468);

        assert_eq!(rows[4].label, "mutex 0x80019ed0");
        assert_eq!(rows[4].hold_count, 6);
        assert_eq!(rows[4].issue_count, 0);
        assert_eq!(rows[4].avg_hold_ns, 15_247);
        assert_eq!(rows[4].status, SyncObjectStatus::Ok);
        assert_eq!(rows[4].bounces, 0);
        assert_eq!(rows[4].bounce_pct, 0.0);
        assert_eq!(rows[4].p95_hold_ns, 30_402);
        assert_eq!(rows[4].p99_hold_ns, 30_402);
        assert_eq!(rows[4].max_nest, 1);

        let ok_rows = rows
            .iter()
            .filter(|r| r.status == SyncObjectStatus::Ok)
            .count();
        assert_eq!(ok_rows, 18);
    }

    #[test]
    fn a_trace_with_no_mutex_holds_has_no_waiter_owner_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(mutex_waiter_owner_rows(&trace).is_empty());
    }

    #[test]
    fn mutex_waiter_owner_rows_pairs_a_handoff_between_two_distinct_holders() {
        // A holds mutex 0x1000 from t=0 to t=2000; B takes it at t=2010,
        // 10 native units after A gave it up — well within the handoff
        // slack, so B counts as having waited out A's 2000-unit hold. The
        // first give sits well past `POST_CREATE_GIVE_MAX_NS` (1000 units)
        // after creation — a first draft of this test put it right at
        // that boundary and V1 silently treats a give that close to
        // creation as the kernel's own post-create unlock, not a real
        // give, leaving the take permanently unmatched (confirmed against
        // the live V1 function directly, not assumed).
        let text = "\
0,Core_0,0,T,A,0,resume,\n\
0,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
0,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
2000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
2000,Core_0,0,T,A,0,preempt,\n\
2010,Core_0,0,T,B,0,resume,\n\
2010,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
2500,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
2500,Core_0,0,T,B,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = mutex_waiter_owner_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].waiter_label, "B");
        assert_eq!(rows[0].owner_label, "A");
        assert_eq!(rows[0].wait_count, 1);
        assert_eq!(rows[0].total_wait_ns, 2_000);
        assert_eq!(rows[0].worst_wait_ns, 2_000);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_waiter_owner_rows_exactly() {
        // Live V1 `waiter_owner_matrix(pair_mutex_waits(harvest_mutex_holds(trace)))`
        // (its cell aggregation, not its own top-N task-matrix shaping):
        // 12 mutex holds produce 10 hand-off waits across 4 distinct
        // (waiter, owner) pairs, summing to 179770 total wait units and
        // 10 total wait events — sorted by total wait time descending:
        // High←Low (91185/3/30402), Low←Med (85127/3/28387),
        // Med←Low (3252/2/1638), Low←High (206/2/115).
        let trace = fixture_trace();
        let rows = mutex_waiter_owner_rows(&trace);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().map(|r| r.wait_count).sum::<usize>(), 10);
        assert_eq!(rows.iter().map(|r| r.total_wait_ns).sum::<i64>(), 179_770);

        assert_eq!(rows[0].waiter_label, "High[94]");
        assert_eq!(rows[0].owner_label, "Low[92]");
        assert_eq!(rows[0].wait_count, 3);
        assert_eq!(rows[0].total_wait_ns, 91_185);
        assert_eq!(rows[0].worst_wait_ns, 30_402);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);

        assert_eq!(rows[1].waiter_label, "Low[92]");
        assert_eq!(rows[1].owner_label, "Med[93]");
        assert_eq!(rows[1].wait_count, 3);
        assert_eq!(rows[1].total_wait_ns, 85_127);
        assert_eq!(rows[1].worst_wait_ns, 28_387);

        assert_eq!(rows[2].waiter_label, "Med[93]");
        assert_eq!(rows[2].owner_label, "Low[92]");
        assert_eq!(rows[2].wait_count, 2);
        assert_eq!(rows[2].total_wait_ns, 3_252);
        assert_eq!(rows[2].worst_wait_ns, 1_638);

        assert_eq!(rows[3].waiter_label, "Low[92]");
        assert_eq!(rows[3].owner_label, "High[94]");
        assert_eq!(rows[3].wait_count, 2);
        assert_eq!(rows[3].total_wait_ns, 206);
        assert_eq!(rows[3].worst_wait_ns, 115);
    }

    #[test]
    fn a_trace_with_no_mutex_holds_has_no_blocking_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(mutex_blocking_rows(&trace).is_empty());
    }

    #[test]
    fn mutex_blocking_rows_groups_by_object_not_by_owner() {
        // C is blocked on the same mutex twice, by two different owners
        // (A, then later B). `mutex_waiter_owner_rows` keeps these split
        // by owner into two separate rows (C←A, C←B); this metric groups
        // by `(waiter, object)` instead, merging both into one row for
        // C on this object: count 2, total 2090 (2000 + 90), worst 2000
        // attributed to A (the owner of the longer of the two waits) —
        // confirmed against the live V1 function before writing the
        // assertions, not just reasoned from the docstring.
        let text = "\
0,Core_0,0,T,A,0,resume,\n\
0,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
0,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
2000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
2000,Core_0,0,T,A,0,preempt,\n\
2010,Core_0,0,T,C,0,resume,\n\
2010,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
2500,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
2500,Core_0,0,T,C,0,preempt,\n\
2510,Core_0,0,T,B,0,resume,\n\
2510,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
2600,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
2600,Core_0,0,T,B,0,preempt,\n\
2610,Core_0,0,T,C,0,resume,\n\
2610,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
5000,Core_0,0,T,C,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let rows = mutex_blocking_rows(&trace);
        assert_eq!(rows.len(), 2);

        assert_eq!(rows[0].waiter_label, "C");
        assert_eq!(rows[0].object_key, "mutex:0x1000");
        assert_eq!(rows[0].owner_label, "A");
        assert_eq!(rows[0].wait_count, 2);
        assert_eq!(rows[0].total_wait_ns, 2_090);
        assert_eq!(rows[0].worst_wait_ns, 2_000);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);

        assert_eq!(rows[1].waiter_label, "B");
        assert_eq!(rows[1].object_key, "mutex:0x1000");
        assert_eq!(rows[1].owner_label, "C");
        assert_eq!(rows[1].wait_count, 1);
        assert_eq!(rows[1].total_wait_ns, 490);
        assert_eq!(rows[1].worst_wait_ns, 490);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_mutex_blocking_rows_exactly() {
        // Live V1 `mutex_blocking_table(pair_mutex_waits(harvest_mutex_holds(trace)))`:
        // on this fixture, every (waiter, object) pair happens to
        // involve only one owner, so the 4 rows here carry the same
        // count/total/worst values as `mutex_waiter_owner_rows`'s own 4
        // rows — but grouped and sorted independently, confirming this
        // is a real, separately-verified metric rather than a
        // rename of the other one.
        let trace = fixture_trace();
        let rows = mutex_blocking_rows(&trace);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().map(|r| r.wait_count).sum::<usize>(), 10);
        assert_eq!(rows.iter().map(|r| r.total_wait_ns).sum::<i64>(), 179_770);

        assert_eq!(rows[0].waiter_label, "High[94]");
        assert_eq!(rows[0].object_key, "mutex:0x80019ed0");
        assert_eq!(rows[0].owner_label, "Low[92]");
        assert_eq!(rows[0].wait_count, 3);
        assert_eq!(rows[0].total_wait_ns, 91_185);
        assert_eq!(rows[0].worst_wait_ns, 30_402);
        assert_eq!(rows[0].quality, EvidenceQuality::Heuristic);

        assert_eq!(rows[1].waiter_label, "Low[92]");
        assert_eq!(rows[1].object_key, "mutex:0x80019f80");
        assert_eq!(rows[1].owner_label, "Med[93]");
        assert_eq!(rows[1].wait_count, 3);
        assert_eq!(rows[1].total_wait_ns, 85_127);
        assert_eq!(rows[1].worst_wait_ns, 28_387);

        assert_eq!(rows[2].waiter_label, "Med[93]");
        assert_eq!(rows[2].object_key, "mutex:0x80019f80");
        assert_eq!(rows[2].owner_label, "Low[92]");
        assert_eq!(rows[2].wait_count, 2);
        assert_eq!(rows[2].total_wait_ns, 3_252);
        assert_eq!(rows[2].worst_wait_ns, 1_638);

        assert_eq!(rows[3].waiter_label, "Low[92]");
        assert_eq!(rows[3].object_key, "mutex:0x80019ed0");
        assert_eq!(rows[3].owner_label, "High[94]");
        assert_eq!(rows[3].wait_count, 2);
        assert_eq!(rows[3].total_wait_ns, 206);
        assert_eq!(rows[3].worst_wait_ns, 115);
    }

    #[test]
    fn a_trace_with_no_queue_or_sem_activity_has_no_level_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(queue_sem_level_rows(&trace).is_empty());
    }

    #[test]
    fn queue_sem_level_rows_tracks_max_level_starvation_and_time_at_peak() {
        // A take with nothing given yet (starved, at t=1000), then two
        // gives (level climbs to 2, its peak, first reached at t=2500),
        // then a take (drops to 1, holding the peak for exactly the 500
        // units from t=2500 to t=3000), then a final give returns the
        // level to 2 again without moving `peak_start_ns` (already set).
        // Verified against the live V1 function on this exact input
        // before writing these assertions — the tie-break at t=1000
        // between the take (delta -1) and the create (delta 0) matters:
        // both this port's `Vec<(i64,i32)>::sort()` and V1's own tuple
        // `sort()` order `(1000, -1)` before `(1000, 0)`.
        let text = "\
1000,Core_0,0,STI,sem,0,trigger,create 0x1000\n\
1000,Core_0,0,STI,sem,0,trigger,take 0x1000\n\
2000,Core_0,0,STI,sem,0,trigger,give 0x1000\n\
2500,Core_0,0,STI,sem,0,trigger,give 0x1000\n\
3000,Core_0,0,STI,sem,0,trigger,take 0x1000\n\
4000,Core_0,0,STI,sem,0,trigger,give 0x1000\n\
";
        let trace = Trace::from_text(text);
        let rows = queue_sem_level_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "sem 0x1000");
        assert_eq!(rows[0].max_level, 2);
        assert_eq!(rows[0].time_at_max_ns, 500);
        assert_eq!(rows[0].end_level, 2);
        assert_eq!(rows[0].starved, 1);
        assert_eq!(rows[0].peak_start_ns, Some(2_500));
        assert_eq!(rows[0].first_starve_ns, Some(1_000));
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_queue_sem_level_rows_exactly() {
        // Live V1 `_sync_level_rows(trace)`: 20 rows, sorted by max level
        // descending then starved descending then label. Top row is the
        // queue with the deepest backlog (max_level 3); the busiest
        // semaphore (`sem:0x80019ed0`) is the only object that ever
        // starved (4 starved takes) on this fixture, and one queue
        // (`queue:0x800163b8`) has zero level activity at all beyond its
        // own creation, sorting last.
        let trace = fixture_trace();
        let rows = queue_sem_level_rows(&trace);
        assert_eq!(rows.len(), 20);

        assert_eq!(rows[0].label, "queue 0x8001cf60");
        assert_eq!(rows[0].max_level, 3);
        assert_eq!(rows[0].time_at_max_ns, 3_880);
        assert_eq!(rows[0].end_level, 0);
        assert_eq!(rows[0].starved, 0);
        assert_eq!(rows[0].peak_start_ns, Some(1_127_930));
        assert_eq!(rows[0].first_starve_ns, None);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        assert_eq!(rows[1].label, "sem 0x80019ed0");
        assert_eq!(rows[1].max_level, 2);
        assert_eq!(rows[1].time_at_max_ns, 17_591);
        assert_eq!(rows[1].end_level, 0);
        assert_eq!(rows[1].starved, 4);
        assert_eq!(rows[1].peak_start_ns, Some(1_065_546));
        assert_eq!(rows[1].first_starve_ns, Some(1_014_841));

        let last = rows.last().expect("20 rows");
        assert_eq!(last.label, "queue 0x800163b8");
        assert_eq!(last.max_level, 0);
        assert_eq!(last.time_at_max_ns, 0);
        assert_eq!(last.end_level, 0);
        assert_eq!(last.starved, 0);
        assert_eq!(last.peak_start_ns, None);
        assert_eq!(last.first_starve_ns, None);
    }
}
