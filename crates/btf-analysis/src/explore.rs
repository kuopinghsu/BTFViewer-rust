//! Timeline explore metrics: the episode stream V1 calls "UX events"
//! (`ux_explore.py`) and the Statistics sections built on it — Timeline
//! Anomalies, Worst Events, Critical Path, Recurring Patterns, Task Health,
//! Period / Jitter, Response Time and Unified Jitter. Ports of
//! `harvest_ux_events`, `detect_timeline_anomalies`,
//! `collect_worst_events`, `critical_path_rows`, `recurring_patterns`,
//! `health_inputs_from_events` + `task_health_scores`,
//! `analyze_task_periods`, `analyze_response_times`, `unified_jitter`
//! and `sparkline` (whole-trace scope).
//!
//! Event order matters: V1 breaks sort ties by insertion order, so the
//! harvest walks tasks in `seg_map_by_merge_key` order and every grouping
//! keeps first-appearance order.

use std::collections::HashMap;

use btf_core::format::task_name::{is_idle_task_name, parse_task_name, task_display_name};
use btf_core::numeric::{round_half_to_even, PySum};
use btf_core::parser::migrations::segments_by_merge_key;
use btf_core::parser::segments::Segment;
use btf_core::trace::Trace;

use crate::percentile_index;
use crate::synchronization::{mutex_waits, MutexWait};
use crate::timing::dispatch_latency_samples_by_task;

/// What an episode is. `Isr`, `Cpu`, `Idle`, `MutexBlock` and `Deadline`
/// only appear as anomalies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UxKind {
    Exec,
    Block,
    Inter,
    Migration,
    Response,
    Isr,
    Cpu,
    Idle,
    MutexBlock,
}

impl UxKind {
    /// V1 `KIND_LABEL`.
    pub fn label(self) -> &'static str {
        match self {
            UxKind::Exec => "execution",
            UxKind::Block => "blocking",
            UxKind::Inter => "inter-arrival",
            UxKind::Migration => "migration",
            UxKind::Response => "response",
            UxKind::Isr => "ISR",
            UxKind::Cpu => "CPU",
            UxKind::Idle => "idle",
            UxKind::MutexBlock => "mutex blocking",
        }
    }
}

/// One episode on the timeline. `task` is the display name; `mk` the merge
/// key (a core name for `Cpu`/`Idle`).
#[derive(Debug, Clone, PartialEq)]
pub struct UxEvent {
    pub kind: UxKind,
    pub task: String,
    pub mk: String,
    pub start: i64,
    pub stop: i64,
    pub duration: i64,
    pub jump_ns: i64,
    pub core: String,
    pub reason: String,
    /// Response events: the slice's own execution time.
    pub exec_ns: i64,
    /// Response events: `duration - exec_ns` (the wake-up wait).
    pub wait_ns: i64,
}

impl UxEvent {
    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: UxKind,
        task: &str,
        mk: &str,
        start: i64,
        stop: i64,
        duration: i64,
        jump_ns: i64,
        core: &str,
    ) -> UxEvent {
        UxEvent {
            kind,
            task: task.to_string(),
            mk: mk.to_string(),
            start,
            stop,
            duration,
            jump_ns,
            core: core.to_string(),
            reason: String::new(),
            exec_ns: 0,
            wait_ns: 0,
        }
    }

    /// V1's `ev.get("task") or ev.get("mk")`.
    fn who(&self) -> &str {
        if self.task.is_empty() {
            &self.mk
        } else {
            &self.task
        }
    }

    /// V1's `ev.get("mk") or ev.get("task")`: the grouping key.
    fn key(&self) -> &str {
        if self.mk.is_empty() {
            &self.task
        } else {
            &self.mk
        }
    }

    fn task_or(&self, mk: &str) -> String {
        if self.task.is_empty() { mk } else { &self.task }.to_string()
    }
}

fn is_user_task(raw: &str) -> bool {
    let (_, _, name) = parse_task_name(raw);
    !(is_idle_task_name(&name) || name == "TICK")
}

fn ordered(segs: Vec<&Segment>) -> Vec<&Segment> {
    let mut segs = segs;
    if segs.windows(2).any(|w| w[1].start < w[0].start) {
        segs.sort_by_key(|s| s.start);
    }
    segs
}

/// Exec / block / inter episodes per non-IDLE, non-TICK task, then
/// migrations. Port of `_harvest_ux_events_from_segments` (no scope).
pub fn harvest(trace: &Trace) -> Vec<UxEvent> {
    let mut events = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let raw = trace.task_repr.get(&mk).map_or(mk.as_str(), String::as_str);
        if !is_user_task(raw) {
            continue;
        }
        let name = task_display_name(raw);
        let segs = ordered(segs);
        for s in &segs {
            let dur = s.end - s.start;
            if dur > 0 {
                events.push(UxEvent::new(
                    UxKind::Exec,
                    &name,
                    &mk,
                    s.start,
                    s.end,
                    dur,
                    s.start,
                    trace.seg_core(s),
                ));
            }
        }
        for w in segs.windows(2) {
            let (prev, nxt) = (w[0], w[1]);
            let gap = nxt.start - prev.end;
            if gap > 0 {
                events.push(UxEvent::new(
                    UxKind::Block,
                    &name,
                    &mk,
                    prev.end,
                    nxt.start,
                    gap,
                    nxt.start,
                    trace.seg_core(nxt),
                ));
            }
            let arr = nxt.start - prev.start;
            if arr > 0 {
                events.push(UxEvent::new(
                    UxKind::Inter,
                    &name,
                    &mk,
                    prev.start,
                    nxt.start,
                    arr,
                    nxt.start,
                    trace.seg_core(nxt),
                ));
            }
        }
    }
    for m in &trace.migrations {
        let mk: &str = &m.merge_key;
        let raw = trace.task_repr.get(mk).map_or(mk, String::as_str);
        if !is_user_task(raw) {
            continue;
        }
        let gap = m.gap_ns.max(1);
        events.push(UxEvent::new(
            UxKind::Migration,
            &task_display_name(raw),
            mk,
            m.ns,
            m.ns + gap,
            gap,
            m.ns,
            "",
        ));
    }
    events
}

/// Groups `items` by `key`, keeping first-appearance order of the keys.
fn group_ordered<'a, T>(
    items: impl IntoIterator<Item = &'a T>,
    key: impl Fn(&T) -> String,
) -> Vec<(String, Vec<&'a T>)>
where
    T: 'a,
{
    let mut groups: Vec<(String, Vec<&T>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in items {
        let k = key(item);
        let i = *index.entry(k.clone()).or_insert_with(|| {
            groups.push((k, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(item);
    }
    groups
}

/// Heuristic ready→completion episodes: previous slice end (the slice's
/// own start for a task's first slice) to this slice's end. Port of
/// `analyze_response_times`'s `events`.
pub fn response_events(events: &[UxEvent]) -> Vec<UxEvent> {
    let mut out = Vec::new();
    let execs = events.iter().filter(|e| e.kind == UxKind::Exec);
    for (mk, mut group) in group_ordered(execs, |e| e.key().to_string()) {
        if mk.is_empty() {
            continue;
        }
        group.sort_by_key(|e| e.start);
        let task = group[0].task_or(&mk);
        for (i, ev) in group.iter().enumerate() {
            let ready = if i == 0 {
                ev.start
            } else {
                let p = group[i - 1];
                if p.stop != 0 {
                    p.stop
                } else {
                    p.start
                }
            };
            let complete = if ev.stop != 0 { ev.stop } else { ev.start };
            let dur = (complete - ready).max(0);
            if dur <= 0 {
                continue;
            }
            let mut item = UxEvent::new(
                UxKind::Response,
                &task,
                &mk,
                ready,
                complete,
                dur,
                ready,
                &ev.core,
            );
            item.exec_ns = ev.duration;
            item.wait_ns = (dur - ev.duration).max(0);
            out.push(item);
        }
    }
    out
}

/// V1 `_duration_stats`: positive samples only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DurationStats {
    pub n: usize,
    pub min: i64,
    pub avg: i64,
    pub max: i64,
    pub p50: i64,
    pub p90: i64,
    pub p95: i64,
    pub p99: i64,
    pub p999: i64,
    pub jitter: i64,
    pub std: i64,
    /// `std / mean`, rounded to 4 decimals.
    pub cv: f64,
}

pub fn duration_stats(samples: &[i64]) -> Option<DurationStats> {
    let mut v: Vec<i64> = samples.iter().copied().filter(|&s| s > 0).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let n = v.len();
    let mean = v.iter().sum::<i64>() as f64 / n as f64;
    let std = (v.iter().map(|&x| (x as f64 - mean).powi(2)).py_sum() / n as f64).sqrt();
    let at = |p: f64| v[percentile_index(n, p)];
    Some(DurationStats {
        n,
        min: v[0],
        avg: round_half_to_even(mean),
        max: v[n - 1],
        p50: at(0.50),
        p90: at(0.90),
        p95: at(0.95),
        p99: at(0.99),
        p999: at(0.999),
        jitter: v[n - 1] - v[0],
        std: round_half_to_even(std),
        cv: crate::findings::py_round(if mean != 0.0 { std / mean } else { 0.0 }, 4),
    })
}

/// One Response Time row (heuristic: adjacent slices, not an explicit
/// release/completion pair).
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseRow {
    pub task: String,
    pub mk: String,
    pub stats: DurationStats,
}

/// Port of `analyze_response_times(events)["rows"]`, sorted by p99
/// descending then task.
pub fn response_rows(events: &[UxEvent]) -> Vec<ResponseRow> {
    let resp = response_events(events);
    let mut rows: Vec<ResponseRow> = group_ordered(&resp, |e| e.mk.clone())
        .into_iter()
        .filter_map(|(mk, group)| {
            let samples: Vec<i64> = group.iter().map(|e| e.duration).collect();
            Some(ResponseRow {
                task: group[0].task.clone(),
                mk,
                stats: duration_stats(&samples)?,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.stats
            .p99
            .cmp(&a.stats.p99)
            .then_with(|| a.task.cmp(&b.task))
    });
    rows
}

const SPARK_BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Compact unicode bars for a chronological series, at most 16 wide.
/// Port of `sparkline`.
pub fn sparkline(values: &[i64]) -> String {
    let vals: Vec<i64> = values.iter().copied().filter(|&v| v >= 0).collect();
    if vals.is_empty() {
        return String::new();
    }
    let width = 16usize;
    let vals = if vals.len() > width {
        let step = vals.len() as f64 / width as f64;
        (0..width)
            .map(|i| {
                let lo = (i as f64 * step) as usize;
                let hi = (lo + 1).max(((i + 1) as f64 * step) as usize);
                let chunk = &vals[lo..hi.min(vals.len())];
                if chunk.is_empty() {
                    0
                } else {
                    chunk.iter().sum::<i64>() / chunk.len() as i64
                }
            })
            .collect()
    } else {
        vals
    };
    let lo = *vals.iter().min().unwrap();
    let hi = *vals.iter().max().unwrap();
    let span = hi - lo;
    if span <= 0 {
        return SPARK_BARS[0].to_string().repeat(vals.len());
    }
    vals.iter()
        .map(|&v| SPARK_BARS[(((v - lo) * 7) as f64 / span as f64).min(7.0) as usize])
        .collect()
}

const PERIOD_MISS_RATIO: f64 = 1.5;
const PERIOD_EXTRA_RATIO: f64 = 0.5;
const PERIOD_BURST_RATIO: f64 = 0.25;

/// One Period / Jitter row: inter-arrival gaps against the median gap.
#[derive(Debug, Clone, PartialEq)]
pub struct PeriodRow {
    pub task: String,
    pub mk: String,
    pub n: usize,
    pub expected: i64,
    pub min: i64,
    pub avg: i64,
    pub max: i64,
    pub p95: i64,
    pub p99: i64,
    pub rms: i64,
    pub cv: f64,
    pub missed: usize,
    pub extra: usize,
    pub burst: usize,
    pub spark: String,
}

/// Port of `analyze_task_periods(events, 3)`.
pub fn period_rows(events: &[UxEvent]) -> Vec<PeriodRow> {
    let inters = events.iter().filter(|e| e.kind == UxKind::Inter);
    let mut rows = Vec::new();
    for (mk, mut group) in group_ordered(inters, |e| e.key().to_string()) {
        if mk.is_empty() {
            continue;
        }
        group.sort_by_key(|e| e.start);
        let gaps: Vec<i64> = group
            .iter()
            .map(|e| e.duration)
            .filter(|&d| d > 0)
            .collect();
        if gaps.len() < 3 {
            continue;
        }
        let mut v = gaps.clone();
        v.sort_unstable();
        let n = v.len();
        let mean = v.iter().sum::<i64>() as f64 / n as f64;
        let mut expected = v[percentile_index(n, 0.50)];
        if expected <= 0 {
            expected = round_half_to_even(mean).max(1);
        }
        let std = (v.iter().map(|&g| (g as f64 - mean).powi(2)).py_sum() / n as f64).sqrt();
        let cv = if mean != 0.0 { std / mean } else { 0.0 };
        let e = expected as f64;
        let rms = (v.iter().map(|&g| (g as f64 - e).powi(2)).py_sum() / n as f64).sqrt();
        rows.push(PeriodRow {
            task: group[0].task_or(&mk),
            mk,
            n,
            expected,
            min: v[0],
            avg: round_half_to_even(mean),
            max: v[n - 1],
            p95: v[percentile_index(n, 0.95)],
            p99: v[percentile_index(n, 0.99)],
            rms: round_half_to_even(rms),
            cv: crate::findings::py_round(cv, 4),
            missed: v
                .iter()
                .filter(|&&g| g as f64 > e * PERIOD_MISS_RATIO)
                .count(),
            extra: v
                .iter()
                .filter(|&&g| (g as f64) < e * PERIOD_EXTRA_RATIO)
                .count(),
            burst: v
                .iter()
                .filter(|&&g| (g as f64) < e * PERIOD_BURST_RATIO)
                .count(),
            spark: sparkline(&gaps),
        });
    }
    rows.sort_by(|a, b| {
        b.missed
            .cmp(&a.missed)
            .then_with(|| b.cv.total_cmp(&a.cv))
            .then_with(|| a.task.cmp(&b.task))
    });
    rows
}

/// One Unified Jitter row: `(jitter, cv)` per metric.
#[derive(Debug, Clone, PartialEq)]
pub struct JitterRow {
    pub task: String,
    pub mk: String,
    pub exec: (i64, f64),
    pub block: (i64, f64),
    pub inter: (i64, f64),
    pub response: (i64, f64),
    pub dispatch: (i64, f64),
    pub wakeup: (i64, f64),
}

/// Port of `unified_jitter(events, dispatch_by_mk)`. A task seen only in
/// the dispatch map is labelled by its merge key, as in V1.
pub fn jitter_rows(trace: &Trace, events: &[UxEvent]) -> Vec<JitterRow> {
    type Samples = [Vec<i64>; 6];
    let resp = response_events(events);
    let mut order: Vec<(String, String)> = Vec::new();
    let mut by_mk: HashMap<String, Samples> = HashMap::new();
    fn ensure<'a>(
        by_mk: &'a mut HashMap<String, Samples>,
        order: &mut Vec<(String, String)>,
        mk: &str,
        task: &str,
    ) -> &'a mut Samples {
        if !by_mk.contains_key(mk) {
            order.push((mk.to_string(), task.to_string()));
        }
        by_mk.entry(mk.to_string()).or_default()
    }
    for ev in events.iter().chain(&resp) {
        let slot = match ev.kind {
            UxKind::Exec => 0,
            UxKind::Block => 1,
            UxKind::Inter => 2,
            UxKind::Response => 3,
            _ => continue,
        };
        let mk = ev.key();
        if mk.is_empty() {
            continue;
        }
        let rec = ensure(&mut by_mk, &mut order, mk, &ev.task_or(mk));
        if ev.duration > 0 {
            rec[slot].push(ev.duration);
        }
        if ev.kind == UxKind::Response && ev.wait_ns > 0 {
            rec[5].push(ev.wait_ns);
        }
    }
    let mut dispatch: Vec<(String, Vec<i64>)> = dispatch_latency_samples_by_task(trace)
        .into_iter()
        .collect();
    dispatch.sort_by(|a, b| a.0.cmp(&b.0));
    for (mk, samples) in dispatch {
        if !samples.iter().any(|&s| s > 0) {
            continue;
        }
        ensure(&mut by_mk, &mut order, &mk, &mk)[4].extend(samples.into_iter().filter(|&s| s > 0));
    }
    let mut rows: Vec<JitterRow> = order
        .into_iter()
        .filter_map(|(mk, task)| {
            let rec = &by_mk[&mk];
            let st: Vec<Option<DurationStats>> = rec.iter().map(|s| duration_stats(s)).collect();
            if st.iter().all(Option::is_none) {
                return None;
            }
            let pick = |i: usize| st[i].map_or((0, 0.0), |s| (s.jitter, s.cv));
            Some(JitterRow {
                task,
                mk,
                exec: pick(0),
                block: pick(1),
                inter: pick(2),
                response: pick(3),
                dispatch: pick(4),
                wakeup: pick(5),
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        let key = |r: &JitterRow| r.response.0.max(r.exec.0).max(r.dispatch.0);
        key(b).cmp(&key(a)).then_with(|| a.task.cmp(&b.task))
    });
    rows
}

// ---- Anomalies ------------------------------------------------------------

const BURST_WINDOW_NS: i64 = 1_000_000;
const CORE_TIME_BINS: usize = 16;

/// V1 `format_burst_window_ns`.
fn burst_window_label(ns: i64) -> String {
    if ns <= 0 {
        "0 ns".into()
    } else if ns % 1_000_000_000 == 0 {
        format!("{} s", ns / 1_000_000_000)
    } else if ns % 1_000_000 == 0 {
        format!("{} ms", ns / 1_000_000)
    } else if ns % 1_000 == 0 {
        format!("{} µs", ns / 1_000)
    } else {
        format!("{ns} ns")
    }
}

fn burst_reason(count: usize, label: &str, window_ns: i64) -> String {
    let stem = label.replace(" burst", "");
    let stem = if stem.trim().is_empty() {
        "event"
    } else {
        stem.trim()
    };
    format!(
        "{} {stem}s within {}",
        crate::sections::group_digits(count as i64),
        burst_window_label(window_ns)
    )
}

/// Runs of at least `min_count` events of one kind starting within
/// `window_ns` of the run's first. Port of `_kind_bursts`.
fn bursts(group: Vec<&UxEvent>, window_ns: i64, min_count: usize, label: &str) -> Vec<UxEvent> {
    let mut group = group;
    group.sort_by_key(|e| e.start);
    let mut out = Vec::new();
    if group.len() < min_count {
        return out;
    }
    let mut i = 0;
    while i < group.len() {
        let mut j = i;
        while j + 1 < group.len() && group[j + 1].start - group[i].start <= window_ns {
            j += 1;
        }
        let count = j - i + 1;
        if count >= min_count {
            let mut item = group[j].clone();
            item.start = group[i].start;
            item.stop = if group[j].stop != 0 {
                group[j].stop
            } else {
                group[j].start
            };
            item.duration = (item.stop - item.start).max(count as i64);
            item.reason = burst_reason(count, label, window_ns);
            out.push(item);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    out
}

fn mean_sigma_p99(vals: &mut [i64]) -> (f64, f64, f64) {
    vals.sort_unstable();
    let n = vals.len();
    let mean = vals.iter().map(|&v| v as f64).py_sum() / n as f64;
    let var = vals.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / n as f64;
    (mean, var.sqrt(), vals[percentile_index(n, 0.99)] as f64)
}

fn is_isr_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["isr", "irq", "interrupt"]
        .iter()
        .any(|k| lower.contains(k))
}

/// Per-core busy share in 16 equal bins spanning the exec episodes; a bin
/// whose busiest core is ≥ 90% is a CPU spike. Port of
/// `core_busy_anomalies`.
fn core_busy_anomalies(events: &[UxEvent]) -> Vec<UxEvent> {
    let execs: Vec<&UxEvent> = events.iter().filter(|e| e.kind == UxKind::Exec).collect();
    if execs.is_empty() {
        return Vec::new();
    }
    let t0 = execs.iter().map(|e| e.start).min().unwrap();
    let mut t1 = execs.iter().map(|e| e.stop).max().unwrap();
    if t1 <= t0 {
        t1 = t0 + 1;
    }
    let n = CORE_TIME_BINS;
    let width = ((t1 - t0) as f64 / n as f64).max(1.0);
    let mut cores: Vec<String> = Vec::new();
    let mut busy: HashMap<String, Vec<f64>> = HashMap::new();
    for ev in &execs {
        if ev.core.is_empty() {
            continue;
        }
        if !cores.contains(&ev.core) {
            cores.push(ev.core.clone());
        }
        let row = busy.entry(ev.core.clone()).or_insert_with(|| vec![0.0; n]);
        let (a, b) = (ev.start, ev.stop);
        if b <= t0 || a >= t1 {
            continue;
        }
        let (a, b) = (a.max(t0) as f64, b.min(t1) as f64);
        let t0f = t0 as f64;
        let i0 = (((a - t0f) / width) as i64).clamp(0, n as i64 - 1) as usize;
        let i1 = (((b - 1.0 - t0f) / width) as i64).clamp(0, n as i64 - 1) as usize;
        for (i, cell) in row.iter_mut().enumerate().take(i1 + 1).skip(i0) {
            let blo = t0f + i as f64 * width;
            let bhi = t0f + (i + 1) as f64 * width;
            *cell += (b.min(bhi) - a.max(blo)).max(0.0);
        }
    }
    let mut out = Vec::new();
    // `i` indexes every core's bin row, not one slice.
    #[allow(clippy::needless_range_loop)]
    for i in 0..n {
        let start = (t0 as f64 + i as f64 * width) as i64;
        let stop = (t0 as f64 + (i + 1) as f64 * width) as i64;
        let (mut peak, mut peak_core) = (0.0f64, String::new());
        for c in &cores {
            let pct = 100.0 * busy[c][i] / width;
            if pct > peak {
                peak = pct;
                peak_core = c.clone();
            }
        }
        let peak = crate::findings::py_round(peak, 1);
        if peak < 90.0 {
            continue;
        }
        let task = if peak_core.is_empty() {
            "CPU"
        } else {
            &peak_core
        };
        let mut ev = UxEvent::new(
            UxKind::Cpu,
            task,
            &peak_core,
            start,
            stop,
            stop - start,
            start,
            &peak_core,
        );
        ev.reason = format!("CPU {peak_core} utilization spike {peak:?}%");
        out.push(ev);
    }
    out
}

/// Idle gaps between exec episodes on a core above mean+3σ. Port of
/// `idle_gap_anomalies`.
fn idle_gap_anomalies(events: &[UxEvent]) -> Vec<UxEvent> {
    let execs = events
        .iter()
        .filter(|e| e.kind == UxKind::Exec && !e.core.is_empty());
    let mut out = Vec::new();
    for (core, mut group) in group_ordered(execs, |e| e.core.clone()) {
        group.sort_by_key(|e| e.start);
        let gaps: Vec<(i64, i64, i64)> = group
            .windows(2)
            .map(|w| (w[1].start - w[0].stop, w[0].stop, w[1].start))
            .filter(|g| g.0 > 0)
            .collect();
        if gaps.len() < 4 {
            continue;
        }
        let vals: Vec<f64> = gaps.iter().map(|g| g.0 as f64).collect();
        let mean = vals.iter().py_sum() / vals.len() as f64;
        let sigma = (vals.iter().map(|v| (v - mean).powi(2)).py_sum() / vals.len() as f64).sqrt();
        let thresh = if sigma > 0.0 {
            mean + 3.0 * sigma
        } else {
            vals.iter().cloned().fold(f64::MIN, f64::max)
        };
        for &(gap, start, stop) in &gaps {
            if gap as f64 > thresh && gap as f64 >= mean {
                let mut ev =
                    UxEvent::new(UxKind::Idle, &core, &core, start, stop, gap, start, &core);
                ev.reason = format!("unusual idle on {core}");
                out.push(ev);
            }
        }
    }
    out
}

fn wait_event(w: &MutexWait) -> UxEvent {
    let mut ev = UxEvent::new(
        UxKind::MutexBlock,
        &w.waiter_label,
        &w.waiter_mk,
        w.start_ns,
        w.stop_ns,
        w.duration_ns,
        w.start_ns,
        "",
    );
    ev.reason = format!("mutex wait spike on {}", w.object_key);
    ev
}

/// Long tails (mean+3σ or ≥ p99 per task and kind), the longest exec and
/// block, bursts (migration, preemption, wake-up, ISR), response tails,
/// mutex-wait spikes, CPU spikes and unusual idle gaps — the `limit`
/// longest. Port of `detect_timeline_anomalies` (no deadlines).
pub fn timeline_anomalies(events: &[UxEvent], waits: &[MutexWait], limit: usize) -> Vec<UxEvent> {
    let lim = limit.clamp(1, 40);
    let mut flagged: Vec<UxEvent> = Vec::new();
    let mut seen: std::collections::HashSet<(UxKind, i64, String)> = Default::default();
    let mut add = |ev: &UxEvent, reason: String, flagged: &mut Vec<UxEvent>| {
        if seen.insert((ev.kind, ev.start, ev.who().to_string())) {
            let mut item = ev.clone();
            item.reason = reason;
            flagged.push(item);
        }
    };

    let tails = |group: &[&UxEvent],
                 label: &str,
                 task: &str,
                 flagged: &mut Vec<UxEvent>,
                 add: &mut dyn FnMut(&UxEvent, String, &mut Vec<UxEvent>)| {
        let mut vals: Vec<i64> = group.iter().map(|e| e.duration).collect();
        let (mean, sigma, p99) = mean_sigma_p99(&mut vals);
        let thresh = if sigma > 0.0 { mean + 3.0 * sigma } else { p99 };
        for ev in group {
            let dur = ev.duration as f64;
            if dur <= 0.0 {
                continue;
            }
            if sigma > 0.0 && dur > thresh {
                add(ev, format!("{label} > mean+3σ for {task}"), flagged);
            } else if dur >= p99 && dur >= mean {
                add(ev, format!("{label} ≥ p99 for {task}"), flagged);
            }
        }
    };

    let timed = events
        .iter()
        .filter(|e| matches!(e.kind, UxKind::Exec | UxKind::Block | UxKind::Inter));
    for (_, group) in group_ordered(timed, |e| format!("{:?}\u{1}{}", e.kind, e.who())) {
        if group.len() < 4 {
            continue;
        }
        let task = if group[0].who().is_empty() {
            "task"
        } else {
            group[0].who()
        };
        tails(&group, group[0].kind.label(), task, &mut flagged, &mut add);
    }

    for kind in [UxKind::Exec, UxKind::Block] {
        let best = events
            .iter()
            .filter(|e| e.kind == kind)
            .fold(None::<&UxEvent>, |best, e| match best {
                Some(b) if b.duration >= e.duration => Some(b),
                _ => Some(e),
            });
        if let Some(best) = best.filter(|b| b.duration > 0) {
            add(
                best,
                format!("longest {} in scope", kind.label()),
                &mut flagged,
            );
        }
    }

    let migs = events.iter().filter(|e| e.kind == UxKind::Migration);
    for (_, group) in group_ordered(migs, |e| e.key().to_string()) {
        if group.len() < 3 {
            continue;
        }
        for ev in bursts(group, 1000, 3, "migration") {
            let reason = ev.reason.clone();
            add(&ev, reason, &mut flagged);
        }
    }
    for (kind, label) in [
        (UxKind::Block, "preemption burst"),
        (UxKind::Inter, "wakeup burst"),
    ] {
        let group: Vec<&UxEvent> = events.iter().filter(|e| e.kind == kind).collect();
        for ev in bursts(group, BURST_WINDOW_NS, 4, label) {
            let reason = ev.reason.clone();
            add(&ev, reason, &mut flagged);
        }
    }
    let isr: Vec<&UxEvent> = events
        .iter()
        .filter(|e| e.kind == UxKind::Exec && is_isr_name(&e.task))
        .collect();
    for mut ev in bursts(isr, BURST_WINDOW_NS, 3, "ISR burst") {
        ev.kind = UxKind::Isr;
        let reason = ev.reason.clone();
        add(&ev, reason, &mut flagged);
    }

    let resp = response_events(events);
    if resp.len() >= 4 {
        let mut vals: Vec<i64> = resp.iter().map(|e| e.duration).collect();
        let (mean, sigma, p99) = mean_sigma_p99(&mut vals);
        let thresh = if sigma > 0.0 { mean + 3.0 * sigma } else { p99 };
        for ev in &resp {
            let dur = ev.duration as f64;
            if dur <= 0.0 {
                continue;
            }
            let task = if ev.task.is_empty() { "task" } else { &ev.task };
            if sigma > 0.0 && dur > thresh {
                add(ev, format!("response > mean+3σ for {task}"), &mut flagged);
            } else if dur >= p99 && dur >= mean {
                add(ev, format!("response ≥ p99 for {task}"), &mut flagged);
            }
        }
    }
    if let Some(best) = resp
        .iter()
        .fold(None::<&UxEvent>, |best, e| match best {
            Some(b) if b.duration >= e.duration => Some(b),
            _ => Some(e),
        })
        .filter(|b| b.duration > 0)
    {
        add(best, "longest response in scope".into(), &mut flagged);
    }

    let wait_events: Vec<UxEvent> = waits.iter().map(wait_event).collect();
    if wait_events.len() >= 4 {
        let mut vals: Vec<i64> = wait_events.iter().map(|e| e.duration).collect();
        let (mean, _, p99) = mean_sigma_p99(&mut vals);
        for ev in &wait_events {
            let dur = ev.duration as f64;
            if dur <= 0.0 || dur < p99 || dur < mean {
                continue;
            }
            let reason = ev.reason.clone();
            add(ev, reason, &mut flagged);
        }
    } else if let Some(best) = wait_events
        .iter()
        .fold(None::<&UxEvent>, |best, e| match best {
            Some(b) if b.duration >= e.duration => Some(b),
            _ => Some(e),
        })
        .filter(|b| b.duration > 0)
    {
        let reason = best.reason.clone();
        add(best, reason, &mut flagged);
    }

    for ev in core_busy_anomalies(events) {
        let reason = ev.reason.clone();
        add(&ev, reason, &mut flagged);
    }
    for ev in idle_gap_anomalies(events) {
        let reason = ev.reason.clone();
        add(&ev, reason, &mut flagged);
    }

    flagged.sort_by(|a, b| b.duration.cmp(&a.duration).then(a.start.cmp(&b.start)));
    flagged.truncate(lim);
    flagged
}

/// The `limit` longest exec / block / inter / response episodes, deduped.
/// Port of `collect_worst_events`.
pub fn worst_events(events: &[UxEvent], limit: usize) -> Vec<UxEvent> {
    let lim = limit.clamp(1, 40);
    let mut rows: Vec<UxEvent> = events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                UxKind::Exec | UxKind::Block | UxKind::Inter | UxKind::Response
            )
        })
        .cloned()
        .collect();
    if !rows.iter().any(|e| e.kind == UxKind::Response) {
        rows.extend(response_events(events));
    }
    rows.sort_by(|a, b| b.duration.cmp(&a.duration).then(a.start.cmp(&b.start)));
    let mut seen: std::collections::HashSet<(UxKind, i64, String)> = Default::default();
    let mut out = Vec::new();
    for ev in rows {
        if !seen.insert((ev.kind, ev.start, ev.who().to_string())) {
            continue;
        }
        out.push(ev);
        if out.len() >= lim {
            break;
        }
    }
    out
}

/// One worst response window split into on-CPU, preempted, waiting and
/// migration time (the parts overlap; they don't sum to the duration).
#[derive(Debug, Clone, PartialEq)]
pub struct CriticalPathRow {
    pub task: String,
    pub mk: String,
    pub start: i64,
    pub stop: i64,
    pub duration: i64,
    pub exec_ns: i64,
    pub preempt_ns: i64,
    pub wait_ns: i64,
    pub migration_ns: i64,
    pub other_ns: i64,
}

/// Port of `critical_path_rows(events, limit)`.
pub fn critical_path_rows(events: &[UxEvent], limit: usize) -> Vec<CriticalPathRow> {
    let mut resp = response_events(events);
    if resp.is_empty() {
        return Vec::new();
    }
    resp.sort_by_key(|e| std::cmp::Reverse(e.duration));
    resp.truncate(limit.clamp(1, 20));
    let execs = events
        .iter()
        .filter(|e| e.kind == UxKind::Exec && !e.core.is_empty());
    let by_core: Vec<(String, Vec<&UxEvent>)> = group_ordered(execs, |e| e.core.clone())
        .into_iter()
        .map(|(c, mut rows)| {
            rows.sort_by_key(|e| e.start);
            (c, rows)
        })
        .collect();
    let mut migs: HashMap<&str, Vec<&UxEvent>> = HashMap::new();
    let mut blocks: HashMap<&str, Vec<&UxEvent>> = HashMap::new();
    for e in events {
        if e.mk.is_empty() {
            continue;
        }
        match e.kind {
            UxKind::Migration => migs.entry(&e.mk).or_default().push(e),
            UxKind::Block => blocks.entry(&e.mk).or_default().push(e),
            _ => {}
        }
    }
    let overlap = |a: i64, b: i64, lo: i64, hi: i64| b.min(hi) - a.max(lo);
    resp.iter()
        .map(|ev| {
            let (lo, hi) = (ev.start, ev.stop);
            let (mut exec_ns, mut preempt_ns) = (0, 0);
            let pools: Vec<&Vec<&UxEvent>> = match by_core.iter().find(|(c, _)| *c == ev.core) {
                Some((_, rows)) if !ev.core.is_empty() => vec![rows],
                _ => by_core.iter().map(|(_, r)| r).collect(),
            };
            for rows in pools {
                if hi <= lo {
                    continue;
                }
                let first = rows.partition_point(|e| e.start <= lo).saturating_sub(1);
                for other in &rows[first..] {
                    if other.start >= hi {
                        break;
                    }
                    let b = other.stop;
                    if b <= lo {
                        continue;
                    }
                    let ov = overlap(other.start, b, lo, hi);
                    if ov <= 0 {
                        continue;
                    }
                    if other.mk == ev.mk {
                        exec_ns += ov;
                    } else {
                        preempt_ns += ov;
                    }
                }
            }
            let wait_ns: i64 = blocks.get(ev.mk.as_str()).map_or(0, |bs| {
                bs.iter()
                    .map(|b| overlap(b.start, b.stop, lo, hi).max(0))
                    .sum()
            });
            let migration_ns: i64 = migs.get(ev.mk.as_str()).map_or(0, |ms| {
                ms.iter()
                    .filter(|m| lo <= m.start && m.start <= hi)
                    .map(|m| if m.duration != 0 { m.duration } else { 1 })
                    .sum()
            });
            let total = ev.duration.max(1);
            CriticalPathRow {
                task: ev.task.clone(),
                mk: ev.mk.clone(),
                start: lo,
                stop: hi,
                duration: total,
                exec_ns,
                preempt_ns,
                wait_ns,
                migration_ns,
                other_ns: (total - exec_ns - preempt_ns - wait_ns - migration_ns).max(0),
            }
        })
        .collect()
}

/// An anomaly kind that recurs for one task.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternRow {
    pub task: String,
    pub mk: String,
    pub kind: UxKind,
    pub count: usize,
    pub worst: UxEvent,
}

impl PatternRow {
    pub fn reason(&self) -> String {
        format!("{}× {} for {}", self.count, self.kind.label(), self.task)
    }
}

/// Port of `recurring_patterns(anomalies, min_count)`.
pub fn recurring_patterns(anomalies: &[UxEvent], min_count: usize) -> Vec<PatternRow> {
    let mut rows: Vec<PatternRow> = Vec::new();
    for ev in anomalies {
        let task = ev.who();
        if task.is_empty() {
            continue;
        }
        match rows
            .iter_mut()
            .find(|r| r.task == task && r.kind == ev.kind)
        {
            Some(r) => {
                r.count += 1;
                if ev.duration > r.worst.duration {
                    r.worst = ev.clone();
                }
            }
            None => rows.push(PatternRow {
                task: task.to_string(),
                mk: if ev.mk.is_empty() {
                    task.to_string()
                } else {
                    ev.mk.clone()
                },
                kind: ev.kind,
                count: 1,
                worst: ev.clone(),
            }),
        }
    }
    rows.retain(|r| r.count >= min_count);
    rows.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(b.worst.duration.cmp(&a.worst.duration))
    });
    rows
}

/// ok / warn / fail per health dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Band {
    Ok,
    Warn,
    Fail,
}

impl Band {
    /// V1 `HEALTH_MARK`.
    pub fn mark(self) -> &'static str {
        match self {
            Band::Ok => "✓",
            Band::Warn => "⚠",
            Band::Fail => "❌",
        }
    }
}

/// Heuristic 0–100 task score from measured statistics (not an AI
/// probability). Bands: execution, blocking, period, migration, deadline,
/// CPU.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskHealthRow {
    pub task: String,
    pub mk: String,
    pub score: i64,
    pub bands: [Band; 6],
}

fn cv_ratio(samples: &[i64]) -> (f64, f64, usize) {
    let v: Vec<i64> = samples.iter().copied().filter(|&s| s > 0).collect();
    if v.is_empty() {
        return (0.0, 0.0, 0);
    }
    let n = v.len();
    let mean = v.iter().sum::<i64>() as f64 / n as f64;
    let var = v.iter().map(|&x| (x as f64 - mean).powi(2)).py_sum() / n as f64;
    if mean == 0.0 {
        return (0.0, 0.0, n);
    }
    (var.sqrt() / mean, *v.iter().max().unwrap() as f64 / mean, n)
}

fn dim(value: f64, warn_at: f64, fail_at: f64, warn_pen: i64, fail_pen: i64) -> (Band, i64) {
    if value >= fail_at {
        (Band::Fail, fail_pen)
    } else if value >= warn_at {
        (Band::Warn, warn_pen)
    } else {
        (Band::Ok, 0)
    }
}

fn worse(a: (Band, i64), b: (Band, i64)) -> (Band, i64) {
    (if a.0 >= b.0 { a.0 } else { b.0 }, a.1.max(b.1))
}

/// Port of `task_health_scores(health_inputs_from_events(events, span))`
/// (no deadlines configured), sorted by score then task.
pub fn task_health_rows(trace: &Trace, events: &[UxEvent]) -> Vec<TaskHealthRow> {
    let span = (trace.time_max - trace.time_min).max(1) as f64;
    let mut rows = Vec::new();
    for (mk, group) in group_ordered(events, |e| e.key().to_string()) {
        if mk.is_empty() {
            continue;
        }
        let (mut exec, mut block, mut inter, mut mig, mut cpu) = (vec![], vec![], vec![], 0, 0i64);
        for e in &group {
            match e.kind {
                UxKind::Exec if e.duration > 0 => {
                    exec.push(e.duration);
                    cpu += e.duration;
                }
                UxKind::Block if e.duration > 0 => block.push(e.duration),
                UxKind::Inter if e.duration > 0 => inter.push(e.duration),
                UxKind::Migration => mig += 1,
                _ => {}
            }
        }
        if exec.is_empty() {
            continue;
        }
        let (e_cv, e_ratio, e_n) = cv_ratio(&exec);
        let (b_cv, b_ratio, _) = cv_ratio(&block);
        let (p_cv, _, _) = cv_ratio(&inter);
        let mut missed = 0;
        if !inter.is_empty() {
            let mut v = inter.clone();
            v.sort_unstable();
            let expected = v[percentile_index(v.len(), 0.50)];
            if expected > 0 {
                missed = v
                    .iter()
                    .filter(|&&g| g as f64 > expected as f64 * PERIOD_MISS_RATIO)
                    .count();
            }
        }
        let mut pen = 0;
        let e = worse(dim(e_cv, 0.5, 1.0, 10, 20), dim(e_ratio, 3.0, 8.0, 10, 20));
        pen += e.1;
        let b = worse(dim(b_cv, 0.6, 1.2, 10, 20), dim(b_ratio, 4.0, 10.0, 10, 20));
        pen += b.1;
        let mut p = dim(p_cv, 0.15, 0.40, 8, 16);
        if missed >= 3 {
            p = (Band::Fail, p.1.max(16));
        } else if missed > 0 && p.0 == Band::Ok {
            p = (Band::Warn, p.1.max(8));
        }
        pen += p.1;
        let m = dim(mig as f64 / e_n.max(1) as f64, 0.3, 0.7, 8, 16);
        pen += m.1;
        let c = dim(100.0 * cpu as f64 / span, 80.0, 95.0, 8, 16);
        pen += c.1;
        rows.push(TaskHealthRow {
            task: group[0].task_or(&mk),
            mk,
            score: (100 - pen).clamp(0, 100),
            bands: [e.0, b.0, p.0, m.0, Band::Ok, c.0],
        });
    }
    rows.sort_by(|a, b| a.score.cmp(&b.score).then_with(|| a.task.cmp(&b.task)));
    rows
}

/// Mutex wait time per waiter × owner among the `limit` most involved
/// tasks. Port of `waiter_owner_matrix`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaiterOwnerMatrix {
    /// `(merge key, display name)`, most involved first.
    pub tasks: Vec<(String, String)>,
    /// `(waiter mk, owner mk)` → `(total wait, count, worst wait)`.
    pub cells: HashMap<(String, String), WaitTally>,
}

/// Total wait, wait count and the worst wait of one waiter × owner cell.
pub type WaitTally = (i64, usize, MutexWait);

pub fn waiter_owner_matrix(waits: &[MutexWait], limit: usize) -> WaiterOwnerMatrix {
    let mut totals: Vec<((String, String), WaitTally)> = Vec::new();
    let mut names: HashMap<String, String> = HashMap::new();
    for w in waits {
        if w.waiter_mk.is_empty() || w.owner_mk.is_empty() {
            continue;
        }
        let k = (w.waiter_mk.clone(), w.owner_mk.clone());
        match totals.iter_mut().find(|(key, _)| *key == k) {
            Some((_, rec)) => {
                rec.0 += w.duration_ns;
                rec.1 += 1;
                if w.duration_ns > rec.2.duration_ns {
                    rec.2 = w.clone();
                }
            }
            None => totals.push((k, (w.duration_ns, 1, w.clone()))),
        }
        names.insert(w.waiter_mk.clone(), w.waiter_label.clone());
        names.insert(w.owner_mk.clone(), w.owner_label.clone());
    }
    let mut invol: Vec<(String, i64)> = Vec::new();
    for ((wk, ok), rec) in &totals {
        for mk in [wk, ok] {
            match invol.iter_mut().find(|(m, _)| m == mk) {
                Some((_, ns)) => *ns += rec.0,
                None => invol.push((mk.clone(), rec.0)),
            }
        }
    }
    let name = |mk: &str| names.get(mk).cloned().unwrap_or_else(|| mk.to_string());
    invol.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| name(&a.0).cmp(&name(&b.0))));
    invol.truncate(limit.clamp(2, 24));
    let tasks: Vec<(String, String)> = invol
        .into_iter()
        .map(|(mk, _)| (name(&mk), mk))
        .map(|(n, mk)| (mk, n))
        .collect();
    let cells = totals
        .into_iter()
        .filter(|((wk, ok), _)| {
            tasks.iter().any(|(m, _)| m == wk) && tasks.iter().any(|(m, _)| m == ok)
        })
        .collect();
    WaiterOwnerMatrix { tasks, cells }
}

/// Everything the explore sections need, computed once.
#[derive(Debug, Clone)]
pub struct Explore {
    pub events: Vec<UxEvent>,
    pub anomalies: Vec<UxEvent>,
    pub worst: Vec<UxEvent>,
    pub critical_path: Vec<CriticalPathRow>,
    pub patterns: Vec<PatternRow>,
    pub task_health: Vec<TaskHealthRow>,
    pub periods: Vec<PeriodRow>,
    pub responses: Vec<ResponseRow>,
    pub jitter: Vec<JitterRow>,
}

impl Explore {
    /// V1's Statistics limits: 12 anomalies and worst events, 8 critical
    /// paths, patterns recurring at least twice among those anomalies.
    pub fn new(trace: &Trace) -> Explore {
        let events = harvest(trace);
        let anomalies = timeline_anomalies(&events, &mutex_waits(trace), 12);
        Explore {
            worst: worst_events(&events, 12),
            critical_path: critical_path_rows(&events, 8),
            patterns: recurring_patterns(&anomalies, 2),
            task_health: task_health_rows(trace, &events),
            periods: period_rows(&events),
            responses: response_rows(&events),
            jitter: jitter_rows(trace, &events),
            anomalies,
            events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> Trace {
        Trace::from_text(
            "100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,A,0,preempt,\n\
             150,Core_0,0,T,B,0,resume,\n300,Core_0,0,T,B,0,preempt,\n\
             300,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n\
             700,Core_0,0,T,A,0,resume,\n710,Core_0,0,T,A,0,preempt,\n",
        )
    }

    #[test]
    fn the_harvest_has_exec_block_and_inter_episodes_per_task() {
        let ev = harvest(&trace());
        let a: Vec<_> = ev
            .iter()
            .filter(|e| e.task == "A")
            .map(|e| (e.kind, e.start, e.duration))
            .collect();
        assert_eq!(
            a,
            [
                (UxKind::Exec, 100, 50),
                (UxKind::Exec, 300, 100),
                (UxKind::Exec, 700, 10),
                (UxKind::Block, 150, 150),
                (UxKind::Inter, 100, 200),
                (UxKind::Block, 400, 300),
                (UxKind::Inter, 300, 400),
            ]
        );
    }

    #[test]
    fn response_is_previous_end_to_this_end() {
        let ev = harvest(&trace());
        let r: Vec<_> = response_events(&ev)
            .into_iter()
            .filter(|e| e.task == "A")
            .map(|e| (e.start, e.duration, e.exec_ns, e.wait_ns))
            .collect();
        assert_eq!(
            r,
            [(100, 50, 50, 0), (150, 250, 100, 150), (400, 310, 10, 300)]
        );
    }

    #[test]
    fn sparkline_scales_to_eight_levels_and_sixteen_columns() {
        assert_eq!(sparkline(&[1, 2, 3, 4, 5, 6, 7, 8]), "▁▂▃▄▅▆▇█");
        assert_eq!(sparkline(&[5, 5, 5]), "▁▁▁");
        assert_eq!(sparkline(&(0..64).collect::<Vec<_>>()).chars().count(), 16);
        assert_eq!(sparkline(&[]), "");
    }

    #[test]
    fn health_scores_penalise_irregular_tasks() {
        let t = trace();
        let rows = task_health_rows(&t, &harvest(&t));
        assert_eq!(rows.len(), 2);
        let a = rows.iter().find(|r| r.task == "A").unwrap();
        assert!(a.score < 100 && a.score >= 0);
        assert_eq!(a.bands[4], Band::Ok, "no deadlines configured");
    }

    #[test]
    fn bursts_count_events_within_the_window() {
        let ev = |start| UxEvent::new(UxKind::Block, "A", "A", start, start + 5, 5, start, "");
        let evs = [ev(0), ev(10), ev(20), ev(30), ev(5_000_000)];
        let out = bursts(evs.iter().collect(), BURST_WINDOW_NS, 4, "preemption burst");
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].start, out[0].stop), (0, 35));
        assert_eq!(out[0].reason, "4 preemptions within 1 ms");
        assert_eq!(burst_window_label(1000), "1 µs");
    }
}
