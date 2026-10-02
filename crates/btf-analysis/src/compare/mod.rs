//! Trace Compare (TODO §17): one comparison of a *baseline* and a
//! *candidate* trace, shared by the CLI, the HTML report, the GUI and AI.
//!
//! Behavior follows V1 (`_build_trace_compare_rows`, `compare_notable_changes`,
//! `_compare_metric_polarity`, `_compare_change_is_significant`), but the
//! data model is structured — numbers with units, not formatted strings —
//! and three V1 unit problems are not carried over:
//!
//! * **Everything is in real nanoseconds.** V1 keeps values in each trace's
//!   own time unit under `_ns` names, so its "50 µs" significance threshold
//!   is really 50 ms on a µs trace, and `/s` rates divide a µs span as if it
//!   were ns (already noted for `verify`). Here `ns_multiplier` normalizes
//!   first, so two traces recorded in different scales compare correctly.
//! * **Rates are per real second.**
//! * Significance thresholds are V1's constants, applied to those true units.
//!
//! **Delta direction (documented in the README):** `Δ = Baseline A −
//! Candidate B`. A *positive* Δ therefore means the baseline was larger. A
//! metric's [`Status`] is always judged for the *candidate relative to the
//! baseline*: `Regressed` means the candidate got worse.
//!
//! Tasks are matched by display name (`Name[id]`); tasks whose ids differ
//! between builds are matched by base name when that is unambiguous on both
//! sides ([`Matched::ByName`]). Unmatched tasks are reported as appeared /
//! disappeared, never silently dropped.

use std::collections::{BTreeMap, HashMap};

use btf_core::format::task_name::{task_display_name, task_merge_key};
use btf_core::format::time::ns_multiplier;
use btf_core::parser::segments::Segment;
use btf_core::trace::Trace;

use crate::findings::load_balance_metrics;
use crate::scheduling::{core_utilization, preemption_chain_rows, task_migration_rows};
use crate::synchronization::{mutex_blocking_rows, sync_object_stats_rows};
use crate::timing::{
    blocking_rows, blocking_samples_ns, exec_slice_rows, execution_samples_ns,
    inter_arrival_time_by_task, response_time_by_task, tick_health_report,
};

/// Printed with every comparison so a reader never has to guess the sign.
pub const DELTA_CONVENTION: &str = "Δ = Baseline A − Candidate B";

// V1's `COMPARE_NOTABLE_*` (`ux_explore.py`).
const NOTABLE_REL: f64 = 0.05;
const NOTABLE_TIME_NS: f64 = 50_000.0;
const NOTABLE_COUNT: f64 = 2.0;
const NOTABLE_COUNT_ABS: f64 = 50.0;
const NOTABLE_PP: f64 = 1.0;
/// A per-task shape comparison needs at least this many samples per side.
const KS_MIN_SAMPLES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Nanoseconds.
    Time,
    Count,
    /// Percent (differences are percentage points).
    Percent,
    /// Per second.
    Rate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity {
    LowerIsBetter,
    HigherIsBetter,
    /// Direction has no good/bad meaning; a change is just "Changed".
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Regressed,
    Improved,
    Changed,
    Unchanged,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Regressed => "Regressed",
            Status::Improved => "Improved",
            Status::Changed => "Changed",
            Status::Unchanged => "Unchanged",
        }
    }
}

/// One compared number.
#[derive(Debug, Clone, PartialEq)]
pub struct Metric {
    /// Stable id: `summary/migrations`, `task/Med[93]/exec_max`, …
    pub id: String,
    pub section: &'static str,
    pub label: String,
    pub kind: Kind,
    pub polarity: Polarity,
    pub baseline: Option<f64>,
    pub candidate: Option<f64>,
}

impl Metric {
    /// `Δ = baseline − candidate`, when both exist.
    pub fn delta(&self) -> Option<f64> {
        Some(self.baseline? - self.candidate?)
    }

    /// Change of the candidate relative to the baseline, `(B − A) / |A|`:
    /// `+0.20` means the candidate is 20% larger. `None` without a nonzero
    /// baseline.
    pub fn relative_change(&self) -> Option<f64> {
        let (a, b) = (self.baseline?, self.candidate?);
        (a != 0.0).then(|| (b - a) / a.abs())
    }

    /// V1's `_compare_change_is_significant`.
    pub fn is_significant(&self) -> bool {
        let (Some(a), Some(b)) = (self.baseline, self.candidate) else {
            return false;
        };
        let mag = (a - b).abs();
        if mag <= 0.0 {
            return false;
        }
        let rel = mag / a.abs().max(b.abs()).max(1e-12);
        match self.kind {
            Kind::Time => mag >= NOTABLE_TIME_NS || rel >= NOTABLE_REL,
            Kind::Percent => mag >= NOTABLE_PP,
            Kind::Count => mag >= NOTABLE_COUNT_ABS || (mag >= NOTABLE_COUNT && rel >= NOTABLE_REL),
            Kind::Rate => rel >= NOTABLE_REL,
        }
    }

    /// V1's `_compare_status` — for the candidate versus the baseline.
    pub fn status(&self) -> Status {
        let Some(delta) = self.delta() else {
            return Status::Unchanged;
        };
        if delta == 0.0 {
            return Status::Unchanged;
        }
        match (self.polarity, delta < 0.0) {
            // Δ < 0: the candidate is larger.
            (Polarity::LowerIsBetter, true) => Status::Regressed,
            (Polarity::LowerIsBetter, false) => Status::Improved,
            (Polarity::HigherIsBetter, true) => Status::Improved,
            (Polarity::HigherIsBetter, false) => Status::Regressed,
            (Polarity::Neutral, _) => Status::Changed,
        }
    }
}

/// A value on each side.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pair<T> {
    pub baseline: Option<T>,
    pub candidate: Option<T>,
}

impl<T: Copy> Pair<T> {
    fn new(baseline: Option<T>, candidate: Option<T>) -> Self {
        Pair {
            baseline,
            candidate,
        }
    }
}

/// How a task was paired across the traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    /// Identical display name (`Name[id]`).
    Exact,
    /// Same base name, different id (unique on both sides).
    ByName,
    BaselineOnly,
    CandidateOnly,
}

/// One task's numbers on both sides (times in ns).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub name: String,
    /// The candidate's name when it differs (`Matched::ByName`).
    pub candidate_name: Option<String>,
    pub matched: Matched,
    pub cpu_pct: Pair<f64>,
    pub runs: Pair<f64>,
    pub exec_avg_ns: Pair<f64>,
    pub exec_max_ns: Pair<f64>,
    pub blocking_gaps: Pair<f64>,
    pub blocking_avg_ns: Pair<f64>,
    pub blocking_max_ns: Pair<f64>,
    pub inter_arrival_avg_ns: Pair<f64>,
    pub inter_arrival_max_ns: Pair<f64>,
    pub migrations: Pair<f64>,
    /// Migrations per second of the task's own active time.
    pub migration_rate_per_s: Pair<f64>,
    pub migration_dwell_avg_ns: Pair<f64>,
    pub ping_pongs: Pair<f64>,
    /// Distinct cores the task ran on.
    pub cores_used: Pair<f64>,
    /// Times preempted, and the total time preemptors held its core.
    pub preemptions: Pair<f64>,
    pub preemption_total_ns: Pair<f64>,
    /// Total time spent waiting on mutexes.
    pub mutex_wait_ns: Pair<f64>,
    pub response_p99_ns: Pair<f64>,
    /// Two-sample Kolmogorov–Smirnov D between the execution-slice
    /// duration distributions (0 identical shape … 1 disjoint): catches a
    /// tail that widened while the mean barely moved. `None` with fewer
    /// than three samples on a side.
    pub exec_shape_ks: Option<f64>,
    pub blocking_shape_ks: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoreRow {
    pub core: String,
    pub utilization_pct: Pair<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorePathRow {
    pub from: String,
    pub to: String,
    pub migrations: Pair<f64>,
}

/// What kind of note a [`Warning`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Regressed,
    Improved,
    Mixed,
    Unchanged,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Regressed => "Regressed",
            Verdict::Improved => "Improved",
            Verdict::Mixed => "Mixed",
            Verdict::Unchanged => "No significant change",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceComparison {
    pub baseline_name: String,
    pub candidate_name: String,
    /// Trace-wide metrics.
    pub summary: Vec<Metric>,
    pub tasks: Vec<TaskRow>,
    pub cores: Vec<CoreRow>,
    /// Migrations per directed core path, largest change first.
    pub core_paths: Vec<CorePathRow>,
    /// Significant changes, largest relative change first.
    pub changes: Vec<Change>,
    /// Non-significant differences that were omitted.
    pub small_omitted: usize,
    pub verdict: Verdict,
    pub warnings: Vec<Warning>,
}

/// A significant change, ready to list as a finding.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub metric: Metric,
    /// The task it is about (per-task metrics).
    pub task: Option<String>,
    pub status: Status,
}

impl TraceComparison {
    pub fn regressions(&self) -> impl Iterator<Item = &Change> {
        self.changes
            .iter()
            .filter(|c| c.status == Status::Regressed)
    }

    pub fn improvements(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|c| c.status == Status::Improved)
    }
}

/// Per-trace numbers, all in ns.
struct Side {
    span_ns: f64,
    tasks: BTreeMap<String, TaskStats>,
    cores: Vec<(String, f64)>,
    summary: SideSummary,
    tick_mode: String,
    time_scale: String,
    core_count: usize,
    worst_response: Option<(String, f64)>,
}

#[derive(Default)]
struct TaskStats {
    cpu_pct: f64,
    runs: f64,
    exec_avg: f64,
    exec_max: f64,
    exec_samples: Vec<f64>,
    gaps: f64,
    blocking_avg: f64,
    blocking_max: f64,
    block_samples: Vec<f64>,
    inter_avg: Option<f64>,
    inter_max: Option<f64>,
    migrations: f64,
    migration_rate: Option<f64>,
    migration_dwell: Option<f64>,
    ping_pongs: f64,
    cores_used: f64,
    preemptions: f64,
    preemption_total: f64,
    mutex_wait: Option<f64>,
    response_p99: Option<f64>,
}

struct SideSummary {
    tasks: f64,
    segments: f64,
    sti_events: f64,
    context_switches: f64,
    gap_avg_ns: f64,
    gap_max_ns: f64,
    migrations: f64,
    migrated_tasks: f64,
    blocking_total_ns: f64,
    load_balance: Option<(f64, f64)>,
    tick_count: f64,
    missed_ticks: f64,
    sync_objects: f64,
    sync_holds: f64,
    sync_issues: f64,
    lock_bounce_migrations: f64,
    bounces: f64,
    mutex_objects: f64,
    sem_objects: f64,
    queue_objects: f64,
    mutex_blocking_ns: f64,
}

fn per_second(count: f64, span_ns: f64) -> Option<f64> {
    (span_ns > 0.0).then(|| count / (span_ns / 1e9))
}

fn ks_statistic(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut sa, mut sb) = (a.to_vec(), b.to_vec());
    sa.sort_by(f64::total_cmp);
    sb.sort_by(f64::total_cmp);
    let (na, nb) = (sa.len(), sb.len());
    let (mut ia, mut ib, mut d) = (0usize, 0usize, 0.0f64);
    while ia < na && ib < nb {
        let (va, vb) = (sa[ia], sb[ib]);
        if va <= vb {
            ia += 1;
        }
        if vb <= va {
            ib += 1;
        }
        d = d.max((ia as f64 / na as f64 - ib as f64 / nb as f64).abs());
    }
    d
}

fn ks(a: &[f64], b: &[f64]) -> Option<f64> {
    (a.len() >= KS_MIN_SAMPLES && b.len() >= KS_MIN_SAMPLES).then(|| ks_statistic(a, b))
}

fn analyze(trace: &Trace) -> Side {
    let mult = ns_multiplier(trace.meta.time_scale()) as f64;
    let span_ns = (trace.time_max - trace.time_min) as f64 * mult;
    let display = |mk: &str| task_display_name(trace.task_repr.get(mk).map_or(mk, String::as_str));

    // Samples per task (merge key) for the shape comparison and totals.
    let mut segs_by_mk: HashMap<String, Vec<Segment>> = HashMap::new();
    for s in &trace.segments {
        segs_by_mk
            .entry(task_merge_key(trace.seg_task(s)))
            .or_default()
            .push(*s);
    }
    let mut tasks: BTreeMap<String, TaskStats> = BTreeMap::new();
    let entry = |tasks: &mut BTreeMap<String, TaskStats>, mk: &str| -> String {
        let name = display(mk);
        tasks.entry(name.clone()).or_default();
        name
    };
    for r in exec_slice_rows(trace) {
        let name = entry(&mut tasks, &r.task_mk);
        let t = tasks.get_mut(&name).unwrap();
        t.cpu_pct = r.cpu_pct;
        t.runs = r.count as f64;
        t.exec_avg = r.avg_ns as f64 * mult;
        t.exec_max = r.max_ns as f64 * mult;
    }
    for r in blocking_rows(trace) {
        let name = entry(&mut tasks, &r.task_mk);
        let t = tasks.get_mut(&name).unwrap();
        t.gaps = r.count as f64;
        t.blocking_avg = r.avg_ns as f64 * mult;
        t.blocking_max = r.max_ns as f64 * mult;
    }
    // Integer sum in trace units: float addition in map order is not
    // reproducible run to run, and a phantom 1e-9 difference would make a
    // trace compare unequal to itself.
    let mut blocking_total_units: i64 = 0;
    let mut samples_by_name: Vec<(String, Vec<f64>, Vec<f64>)> = Vec::new();
    for (mk, segs) in &segs_by_mk {
        let exec: Vec<f64> = execution_samples_ns(&trace.without_cut_slices(segs))
            .iter()
            .map(|&v| v as f64 * mult)
            .collect();
        let raw_block = blocking_samples_ns(&trace.without_cut_slices(segs));
        blocking_total_units += raw_block.iter().sum::<i64>();
        let block: Vec<f64> = raw_block.iter().map(|&v| v as f64 * mult).collect();
        samples_by_name.push((display(mk), exec, block));
    }
    for (name, exec, block) in samples_by_name {
        if let Some(t) = tasks.get_mut(&name) {
            t.exec_samples = exec;
            t.block_samples = block;
        }
    }
    for (mk, s) in inter_arrival_time_by_task(trace) {
        let name = display(&mk);
        if let Some(t) = tasks.get_mut(&name) {
            t.inter_avg = Some(s.avg * mult);
            t.inter_max = Some(s.max * mult);
        }
    }
    let mut worst_response: Option<(String, f64)> = None;
    // Sorted by name so ties for the worst task resolve the same way every
    // run (the map's own iteration order is not stable).
    let mut responses: Vec<(String, f64)> = response_time_by_task(trace)
        .into_iter()
        .map(|(mk, s)| (display(&mk), s.p99 * mult))
        .collect();
    responses.sort_by(|x, y| x.0.cmp(&y.0));
    for (name, p99) in responses {
        if let Some(t) = tasks.get_mut(&name) {
            t.response_p99 = Some(p99);
        }
        // IDLE and TICK are bookkeeping, not workload: never the "worst".
        let system = {
            let raw = trace
                .task_repr
                .get(&task_merge_key(&name))
                .map_or(name.as_str(), String::as_str);
            let (_, _, bare) = btf_core::format::task_name::parse_task_name(raw);
            bare == "TICK" || btf_core::format::task_name::is_idle_task_name(&bare)
        };
        if !system && worst_response.as_ref().map_or(true, |(_, w)| p99 > *w) {
            worst_response = Some((name, p99));
        }
    }
    let migration_rows = task_migration_rows(trace);
    for r in &migration_rows {
        let name = display(&r.task_mk);
        if let Some(t) = tasks.get_mut(&name) {
            t.migrations = r.migration_count as f64;
            t.migration_rate = r.rate_per_s;
            t.migration_dwell = (r.migration_count > 0).then_some(r.avg_dwell_tu as f64 * mult);
            t.ping_pongs = r.ping_pong_count as f64;
            t.cores_used = r.core_count as f64;
        }
    }
    for r in preemption_chain_rows(trace) {
        let name = display(&r.victim_mk);
        if let Some(t) = tasks.get_mut(&name) {
            t.preemptions += r.count as f64;
            t.preemption_total += r.total_tu as f64 * mult;
        }
    }

    let util = core_utilization(trace);
    let pcts: Vec<f64> = util.iter().map(|r| r.pct).collect();
    let (gap_avg, gap_max) = btf_core::parser::scheduling::gap_avg_max_ns(&trace.core_gaps_ns);
    let tick = tick_health_report(trace);
    let sync = sync_object_stats_rows(trace);
    let kind_count = |k: &str| sync.iter().filter(|r| r.kind == k).count() as f64;
    let mutex_rows = mutex_blocking_rows(trace);
    let mutex_blocking_ns: f64 = mutex_rows
        .iter()
        .map(|r| r.total_wait_ns as f64 * mult)
        .sum();
    for r in &mutex_rows {
        if let Some(t) = tasks.get_mut(&display(&r.waiter_mk)) {
            *t.mutex_wait.get_or_insert(0.0) += r.total_wait_ns as f64 * mult;
        }
    }
    Side {
        span_ns,
        core_count: trace.core_names.len(),
        cores: util.into_iter().map(|r| (r.core, r.pct)).collect(),
        tick_mode: match (tick.tick_count, tick.is_tickless) {
            (0, _) => "unknown",
            (_, true) => "TICKLESS",
            (_, false) => "TICK",
        }
        .to_string(),
        time_scale: trace.meta.time_scale().to_string(),
        worst_response,
        summary: SideSummary {
            tasks: trace.tasks.len() as f64,
            segments: trace.segments.len() as f64,
            sti_events: trace.sti_event_count as f64,
            context_switches: trace.context_switches as f64,
            gap_avg_ns: gap_avg as f64 * mult,
            gap_max_ns: gap_max as f64 * mult,
            migrations: trace.migrations.len() as f64,
            migrated_tasks: trace.migrated_task_keys().len() as f64,
            blocking_total_ns: blocking_total_units as f64 * mult,
            load_balance: load_balance_metrics(&pcts).map(|m| (m.score, m.stddev)),
            tick_count: tick.tick_count as f64,
            missed_ticks: tick.missed_estimate as f64,
            sync_objects: sync.len() as f64,
            sync_holds: sync.iter().map(|r| r.hold_count).sum::<usize>() as f64,
            sync_issues: sync.iter().map(|r| r.issue_count).sum::<usize>() as f64,
            lock_bounce_migrations: trace.lock_bounce_migration_ns.len() as f64,
            bounces: sync.iter().map(|r| r.bounces).sum::<usize>() as f64,
            mutex_objects: kind_count("mutex"),
            sem_objects: kind_count("sem"),
            queue_objects: kind_count("queue"),
            mutex_blocking_ns,
        },
        tasks,
    }
}

/// `Med[93]` → `Med`: a task name without its trailing `[id]`.
fn base_name(display: &str) -> &str {
    match display.rfind('[') {
        Some(i) if display.ends_with(']') => &display[..i],
        _ => display,
    }
}

fn metric(
    id: &str,
    section: &'static str,
    label: &str,
    kind: Kind,
    polarity: Polarity,
    a: Option<f64>,
    b: Option<f64>,
) -> Metric {
    Metric {
        id: id.to_string(),
        section,
        label: label.to_string(),
        kind,
        polarity,
        baseline: a,
        candidate: b,
    }
}

/// Compares `candidate` against `baseline`.
pub fn compare_traces(
    baseline: &Trace,
    candidate: &Trace,
    baseline_name: &str,
    candidate_name: &str,
) -> TraceComparison {
    use Kind::*;
    use Polarity::*;
    let (a, b) = (analyze(baseline), analyze(candidate));
    let (sa, sb) = (&a.summary, &b.summary);
    let both = |f: &dyn Fn(&SideSummary) -> f64| (Some(f(sa)), Some(f(sb)));
    let mut summary: Vec<Metric> = Vec::new();
    let mut push = |id: &str, section, label: &str, kind, pol, v: (Option<f64>, Option<f64>)| {
        summary.push(metric(
            &format!("summary/{id}"),
            section,
            label,
            kind,
            pol,
            v.0,
            v.1,
        ));
    };
    push(
        "span",
        "Summary",
        "Span",
        Time,
        Neutral,
        (Some(a.span_ns), Some(b.span_ns)),
    );
    push(
        "tasks",
        "Summary",
        "Tasks",
        Count,
        Neutral,
        both(&|s| s.tasks),
    );
    push(
        "segments",
        "Summary",
        "Segments",
        Count,
        Neutral,
        both(&|s| s.segments),
    );
    push(
        "sti_events",
        "Summary",
        "STI events",
        Count,
        Neutral,
        both(&|s| s.sti_events),
    );
    push(
        "context_switches",
        "Scheduling",
        "Context switches",
        Count,
        LowerIsBetter,
        both(&|s| s.context_switches),
    );
    push(
        "context_switches_per_s",
        "Scheduling",
        "Context switches /s",
        Rate,
        LowerIsBetter,
        (
            per_second(sa.context_switches, a.span_ns),
            per_second(sb.context_switches, b.span_ns),
        ),
    );
    push(
        "gap_avg",
        "Scheduling",
        "Core gap avg",
        Time,
        LowerIsBetter,
        both(&|s| s.gap_avg_ns),
    );
    push(
        "gap_max",
        "Scheduling",
        "Core gap max",
        Time,
        LowerIsBetter,
        both(&|s| s.gap_max_ns),
    );
    push(
        "migrations",
        "Migrations",
        "Migrations (total)",
        Count,
        LowerIsBetter,
        both(&|s| s.migrations),
    );
    push(
        "migrations_per_s",
        "Migrations",
        "Migrations /s",
        Rate,
        LowerIsBetter,
        (
            per_second(sa.migrations, a.span_ns),
            per_second(sb.migrations, b.span_ns),
        ),
    );
    push(
        "migrated_tasks",
        "Migrations",
        "Migrated tasks",
        Count,
        LowerIsBetter,
        both(&|s| s.migrated_tasks),
    );
    push(
        "blocking_per_s",
        "Blocking",
        "Blocking time per second",
        Time,
        LowerIsBetter,
        (
            per_second(sa.blocking_total_ns, a.span_ns),
            per_second(sb.blocking_total_ns, b.span_ns),
        ),
    );
    push(
        "load_balance_score",
        "Scheduling",
        "Load Balance Score",
        Percent,
        HigherIsBetter,
        (sa.load_balance.map(|m| m.0), sb.load_balance.map(|m| m.0)),
    );
    push(
        "load_balance_sigma",
        "Scheduling",
        "Load Balance σ",
        Percent,
        LowerIsBetter,
        (sa.load_balance.map(|m| m.1), sb.load_balance.map(|m| m.1)),
    );
    push(
        "tick_count",
        "Tick",
        "Tick count",
        Count,
        Neutral,
        both(&|s| s.tick_count),
    );
    push(
        "missed_ticks",
        "Tick",
        "Missed ticks (est.)",
        Count,
        LowerIsBetter,
        both(&|s| s.missed_ticks),
    );
    push(
        "sync_objects",
        "Sync",
        "Sync objects",
        Count,
        Neutral,
        both(&|s| s.sync_objects),
    );
    push(
        "sync_holds",
        "Sync",
        "Holds (paired)",
        Count,
        Neutral,
        both(&|s| s.sync_holds),
    );
    push(
        "sync_issues",
        "Sync",
        "Issues",
        Count,
        LowerIsBetter,
        both(&|s| s.sync_issues),
    );
    push(
        "lock_bounce_migrations",
        "Sync",
        "Lock-bounce migrations",
        Count,
        LowerIsBetter,
        both(&|s| s.lock_bounce_migrations),
    );
    push(
        "bounces",
        "Sync",
        "Core Affinity Violations (bounce)",
        Count,
        LowerIsBetter,
        both(&|s| s.bounces),
    );
    push(
        "mutex_objects",
        "Sync",
        "Mutex objects",
        Count,
        Neutral,
        both(&|s| s.mutex_objects),
    );
    push(
        "sem_objects",
        "Sync",
        "Semaphore objects",
        Count,
        Neutral,
        both(&|s| s.sem_objects),
    );
    push(
        "queue_objects",
        "Sync",
        "Queue objects",
        Count,
        Neutral,
        both(&|s| s.queue_objects),
    );
    push(
        "mutex_blocking",
        "Sync",
        "Mutex blocking (total)",
        Time,
        LowerIsBetter,
        both(&|s| s.mutex_blocking_ns),
    );
    push(
        "mutex_blocking_per_s",
        "Sync",
        "Mutex blocking per second",
        Time,
        LowerIsBetter,
        (
            per_second(sa.mutex_blocking_ns, a.span_ns),
            per_second(sb.mutex_blocking_ns, b.span_ns),
        ),
    );
    push(
        "response_p99_worst",
        "Timing",
        "Response P99 (worst task)",
        Time,
        LowerIsBetter,
        (
            a.worst_response.as_ref().map(|r| r.1),
            b.worst_response.as_ref().map(|r| r.1),
        ),
    );

    // ---- pair the tasks
    let mut rows: Vec<TaskRow> = Vec::new();
    let mut used_b: std::collections::HashSet<&str> = Default::default();
    let mut unmatched_a: Vec<&str> = Vec::new();
    for name in a.tasks.keys() {
        if b.tasks.contains_key(name) {
            used_b.insert(name);
        } else {
            unmatched_a.push(name);
        }
    }
    // By base name, when unique among the unmatched on both sides.
    let unmatched_b: Vec<&str> = b
        .tasks
        .keys()
        .map(String::as_str)
        .filter(|n| !used_b.contains(n))
        .collect();
    let count_base =
        |names: &[&str], base: &str| names.iter().filter(|n| base_name(n) == base).count();
    let mut by_name: HashMap<&str, &str> = HashMap::new();
    for &na in &unmatched_a {
        let base = base_name(na);
        if count_base(&unmatched_a, base) == 1 && count_base(&unmatched_b, base) == 1 {
            if let Some(&nb) = unmatched_b.iter().find(|n| base_name(n) == base) {
                by_name.insert(na, nb);
            }
        }
    }
    let matched_b: std::collections::HashSet<&str> = by_name.values().copied().collect();

    let task_row = |name: &str,
                    ta: Option<&TaskStats>,
                    tb: Option<&TaskStats>,
                    matched: Matched,
                    cand_name: Option<String>| {
        let p = |f: &dyn Fn(&TaskStats) -> Option<f64>| Pair::new(ta.and_then(f), tb.and_then(f));
        TaskRow {
            name: name.to_string(),
            candidate_name: cand_name,
            matched,
            cpu_pct: p(&|t| Some(t.cpu_pct)),
            runs: p(&|t| (t.runs > 0.0).then_some(t.runs)),
            exec_avg_ns: p(&|t| (t.runs > 0.0).then_some(t.exec_avg)),
            exec_max_ns: p(&|t| (t.runs > 0.0).then_some(t.exec_max)),
            blocking_gaps: p(&|t| (t.gaps > 0.0).then_some(t.gaps)),
            blocking_avg_ns: p(&|t| (t.gaps > 0.0).then_some(t.blocking_avg)),
            blocking_max_ns: p(&|t| (t.gaps > 0.0).then_some(t.blocking_max)),
            inter_arrival_avg_ns: p(&|t| t.inter_avg),
            inter_arrival_max_ns: p(&|t| t.inter_max),
            migrations: p(&|t| Some(t.migrations)),
            migration_rate_per_s: p(&|t| t.migration_rate),
            migration_dwell_avg_ns: p(&|t| t.migration_dwell),
            ping_pongs: p(&|t| Some(t.ping_pongs)),
            cores_used: p(&|t| (t.cores_used > 0.0).then_some(t.cores_used)),
            preemptions: p(&|t| Some(t.preemptions)),
            preemption_total_ns: p(&|t| Some(t.preemption_total)),
            mutex_wait_ns: p(&|t| t.mutex_wait),
            response_p99_ns: p(&|t| t.response_p99),
            exec_shape_ks: match (ta, tb) {
                (Some(x), Some(y)) => ks(&x.exec_samples, &y.exec_samples),
                _ => None,
            },
            blocking_shape_ks: match (ta, tb) {
                (Some(x), Some(y)) => ks(&x.block_samples, &y.block_samples),
                _ => None,
            },
        }
    };
    for (name, ta) in &a.tasks {
        if let Some(tb) = b.tasks.get(name) {
            rows.push(task_row(name, Some(ta), Some(tb), Matched::Exact, None));
        } else if let Some(&nb) = by_name.get(name.as_str()) {
            rows.push(task_row(
                name,
                Some(ta),
                b.tasks.get(nb),
                Matched::ByName,
                Some(nb.to_string()),
            ));
        } else {
            rows.push(task_row(name, Some(ta), None, Matched::BaselineOnly, None));
        }
    }
    for (name, tb) in &b.tasks {
        if !a.tasks.contains_key(name) && !matched_b.contains(name.as_str()) {
            rows.push(task_row(name, None, Some(tb), Matched::CandidateOnly, None));
        }
    }
    // Largest CPU share on either side first, then name (V1's order).
    rows.sort_by(|x, y| {
        let key = |r: &TaskRow| {
            r.cpu_pct
                .baseline
                .unwrap_or(0.0)
                .max(r.cpu_pct.candidate.unwrap_or(0.0))
        };
        key(y)
            .total_cmp(&key(x))
            .then_with(|| x.name.to_lowercase().cmp(&y.name.to_lowercase()))
    });

    // ---- cores
    let mut core_names: Vec<&str> = a
        .cores
        .iter()
        .chain(&b.cores)
        .map(|c| c.0.as_str())
        .collect();
    core_names.sort_by_key(|c| btf_core::trace::core_sort_key(c));
    core_names.dedup();
    let cores: Vec<CoreRow> = core_names
        .into_iter()
        .map(|c| {
            let find = |side: &Side| side.cores.iter().find(|x| x.0 == c).map(|x| x.1);
            CoreRow {
                core: c.to_string(),
                utilization_pct: Pair::new(find(&a), find(&b)),
            }
        })
        .collect();
    let core_paths = core_path_rows(baseline, candidate);

    // ---- significant changes
    let mut all: Vec<(Metric, Option<String>)> =
        summary.iter().cloned().map(|m| (m, None)).collect();
    for r in &rows {
        if r.matched == Matched::BaselineOnly || r.matched == Matched::CandidateOnly {
            continue;
        }
        let mut add = |key: &str, label: &str, section, kind, pol, pair: Pair<f64>| {
            all.push((
                metric(
                    &format!("task/{}/{key}", r.name),
                    section,
                    label,
                    kind,
                    pol,
                    pair.baseline,
                    pair.candidate,
                ),
                Some(r.name.clone()),
            ));
        };
        add("cpu", "CPU share", "CPU", Percent, Neutral, r.cpu_pct);
        add(
            "exec_max",
            "Execution max",
            "Execution",
            Time,
            LowerIsBetter,
            r.exec_max_ns,
        );
        add(
            "exec_avg",
            "Execution avg",
            "Execution",
            Time,
            LowerIsBetter,
            r.exec_avg_ns,
        );
        add(
            "blocking_avg",
            "Off-CPU gap avg",
            "Blocking",
            Time,
            LowerIsBetter,
            r.blocking_avg_ns,
        );
        add(
            "blocking_max",
            "Off-CPU gap max",
            "Blocking",
            Time,
            LowerIsBetter,
            r.blocking_max_ns,
        );
        add(
            "inter_arrival_avg",
            "Inter-arrival avg",
            "Inter-arrival",
            Time,
            LowerIsBetter,
            r.inter_arrival_avg_ns,
        );
        add(
            "response_p99",
            "Response P99",
            "Response",
            Time,
            LowerIsBetter,
            r.response_p99_ns,
        );
        add(
            "migrations",
            "Migrations",
            "Migrations",
            Count,
            LowerIsBetter,
            r.migrations,
        );
        add(
            "preemptions",
            "Preemptions (as victim)",
            "Preemption",
            Count,
            LowerIsBetter,
            r.preemptions,
        );
    }
    let mut changes: Vec<Change> = Vec::new();
    let mut small_omitted = 0usize;
    for (m, task) in all {
        if m.delta().map_or(true, |d| d == 0.0) {
            continue;
        }
        if !m.is_significant() {
            small_omitted += 1;
            continue;
        }
        let status = m.status();
        changes.push(Change {
            metric: m,
            task,
            status,
        });
    }
    // Largest relative change first (V1 sorted by |Δ| in mixed units).
    let magnitude = |c: &Change| c.metric.relative_change().map_or(f64::INFINITY, f64::abs);
    changes.sort_by(|x, y| {
        magnitude(y)
            .total_cmp(&magnitude(x))
            .then_with(|| x.metric.id.cmp(&y.metric.id))
    });

    let (regs, imps) = (
        changes
            .iter()
            .filter(|c| c.status == Status::Regressed)
            .count(),
        changes
            .iter()
            .filter(|c| c.status == Status::Improved)
            .count(),
    );
    let verdict = match (regs, imps) {
        (0, 0) => Verdict::Unchanged,
        (_, 0) => Verdict::Regressed,
        (0, _) => Verdict::Improved,
        _ => Verdict::Mixed,
    };

    // ---- warnings
    let mut warnings: Vec<Warning> = Vec::new();
    let skip = ["unknown", ""];
    if !skip.contains(&a.tick_mode.as_str())
        && !skip.contains(&b.tick_mode.as_str())
        && a.tick_mode != b.tick_mode
    {
        warnings.push(Warning(format!(
            "Tick mode differs: Baseline A is {}, Candidate B is {}.",
            a.tick_mode, b.tick_mode
        )));
    }
    for (name, mode, side) in [
        (baseline_name, &a.tick_mode, "Baseline A"),
        (candidate_name, &b.tick_mode, "Candidate B"),
    ] {
        let low = name.to_lowercase();
        if low.contains("tickful") && mode == "TICKLESS" {
            warnings.push(Warning(format!(
                "{side} filename suggests tickful, but detection is {mode}."
            )));
        }
        if low.contains("tickless") && mode == "TICK" {
            warnings.push(Warning(format!(
                "{side} filename suggests tickless, but detection is {mode}."
            )));
        }
    }
    if let (Some((ta, _)), Some((tb, _))) = (&a.worst_response, &b.worst_response) {
        if ta != tb {
            warnings.push(Warning(format!(
                "Worst response P99 compares different tasks (Baseline A: {ta}, Candidate B: {tb})."
            )));
        }
    }
    if a.time_scale != b.time_scale {
        warnings.push(Warning(format!(
            "The traces use different time scales ({} vs {}); values are compared in nanoseconds.",
            a.time_scale, b.time_scale
        )));
    }
    if a.core_count != b.core_count {
        warnings.push(Warning(format!(
            "The traces have different core counts ({} vs {}); per-core and migration metrics may not be comparable.",
            a.core_count, b.core_count
        )));
    }
    if a.span_ns > 0.0
        && b.span_ns > 0.0
        && (a.span_ns / b.span_ns).max(b.span_ns / a.span_ns) >= 2.0
    {
        warnings.push(Warning(
            "The traces differ in length by 2× or more; compare equivalent workload phases (use a range) for rates and counts."
                .to_string(),
        ));
    }
    let matched = rows
        .iter()
        .filter(|r| matches!(r.matched, Matched::Exact | Matched::ByName))
        .count();
    let smaller = a.tasks.len().min(b.tasks.len());
    if smaller > 0 && (matched as f64) < 0.5 * smaller as f64 {
        warnings.push(Warning(format!(
            "Only {matched} of {smaller} tasks match by name; per-task changes may not be meaningful."
        )));
    }

    TraceComparison {
        baseline_name: baseline_name.to_string(),
        candidate_name: candidate_name.to_string(),
        summary,
        tasks: rows,
        cores,
        core_paths,
        changes,
        small_omitted,
        verdict,
        warnings,
    }
}

/// Migrations per directed core path on each side (V1 corridor counts),
/// the largest change first, then the busiest.
fn core_path_rows(baseline: &Trace, candidate: &Trace) -> Vec<CorePathRow> {
    let mut paths: BTreeMap<(String, String), (f64, f64)> = BTreeMap::new();
    for (trace, side) in [(baseline, 0), (candidate, 1)] {
        for m in &trace.migrations {
            let e = paths
                .entry((m.from_core.to_string(), m.to_core.to_string()))
                .or_default();
            if side == 0 {
                e.0 += 1.0;
            } else {
                e.1 += 1.0;
            }
        }
    }
    let mut rows: Vec<CorePathRow> = paths
        .into_iter()
        .map(|((from, to), (a, b))| CorePathRow {
            from,
            to,
            migrations: Pair::new(Some(a), Some(b)),
        })
        .collect();
    let key = |r: &CorePathRow| {
        let (a, b) = (
            r.migrations.baseline.unwrap_or(0.0),
            r.migrations.candidate.unwrap_or(0.0),
        );
        ((b - a).abs(), a + b)
    };
    rows.sort_by(|x, y| {
        let (kx, ky) = (key(x), key(y));
        ky.0.total_cmp(&kx.0)
            .then(ky.1.total_cmp(&kx.1))
            .then_with(|| x.from.cmp(&y.from))
            .then_with(|| x.to.cmp(&y.to))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(kind: Kind, pol: Polarity, a: f64, b: f64) -> Metric {
        metric("x", "S", "x", kind, pol, Some(a), Some(b))
    }

    #[test]
    fn delta_is_baseline_minus_candidate_and_status_is_for_the_candidate() {
        // Candidate blocks longer (200 > 100): Δ = 100 − 200 = −100 → Regressed.
        let worse = m(Kind::Time, Polarity::LowerIsBetter, 100.0, 200.0);
        assert_eq!(worse.delta(), Some(-100.0));
        assert_eq!(worse.status(), Status::Regressed);
        assert_eq!(
            worse.relative_change(),
            Some(1.0),
            "the candidate is 100% larger"
        );
        let better = m(Kind::Time, Polarity::LowerIsBetter, 200.0, 100.0);
        assert_eq!(
            (better.delta(), better.status()),
            (Some(100.0), Status::Improved)
        );
        // Higher-is-better metrics flip.
        assert_eq!(
            m(Kind::Percent, Polarity::HigherIsBetter, 90.0, 80.0).status(),
            Status::Regressed
        );
        assert_eq!(
            m(Kind::Percent, Polarity::HigherIsBetter, 80.0, 90.0).status(),
            Status::Improved
        );
        assert_eq!(
            m(Kind::Count, Polarity::Neutral, 1.0, 2.0).status(),
            Status::Changed
        );
        assert_eq!(
            m(Kind::Count, Polarity::LowerIsBetter, 5.0, 5.0).status(),
            Status::Unchanged
        );
        assert_eq!(
            metric(
                "x",
                "S",
                "x",
                Kind::Count,
                Polarity::LowerIsBetter,
                Some(1.0),
                None
            )
            .status(),
            Status::Unchanged
        );
    }

    #[test]
    fn significance_uses_v1s_thresholds_in_real_units() {
        // Time: ≥ 50 µs absolute or ≥ 5% relative.
        assert!(m(
            Kind::Time,
            Polarity::LowerIsBetter,
            1_000_000.0,
            1_060_000.0
        )
        .is_significant());
        assert!(
            m(
                Kind::Time,
                Polarity::LowerIsBetter,
                10_000_000.0,
                10_060_000.0
            )
            .is_significant(),
            "≥ 50 µs"
        );
        assert!(!m(
            Kind::Time,
            Polarity::LowerIsBetter,
            10_000_000.0,
            10_020_000.0
        )
        .is_significant());
        // Percent: ≥ 1 pp.
        assert!(m(Kind::Percent, Polarity::Neutral, 50.0, 51.0).is_significant());
        assert!(!m(Kind::Percent, Polarity::Neutral, 50.0, 50.9).is_significant());
        // Count: ≥ 50 absolute, or ≥ 2 and ≥ 5%.
        assert!(m(Kind::Count, Polarity::Neutral, 10_000.0, 10_050.0).is_significant());
        assert!(m(Kind::Count, Polarity::Neutral, 10.0, 12.0).is_significant());
        assert!(!m(Kind::Count, Polarity::Neutral, 10_000.0, 10_010.0).is_significant());
        assert!(!m(Kind::Count, Polarity::Neutral, 100.0, 101.0).is_significant());
        // Rate: ≥ 5% relative.
        // (relative to the larger side, as in V1: 6/106 ≥ 5%, 5/105 < 5%)
        assert!(m(Kind::Rate, Polarity::Neutral, 100.0, 106.0).is_significant());
        assert!(!m(Kind::Rate, Polarity::Neutral, 100.0, 105.0).is_significant());
    }

    #[test]
    fn ks_measures_shape_not_location() {
        let same: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(ks_statistic(&same, &same), 0.0);
        let disjoint: Vec<f64> = (100..=120).map(f64::from).collect();
        assert_eq!(ks_statistic(&same, &disjoint), 1.0);
        assert_eq!(ks(&[1.0, 2.0], &same), None, "needs three samples per side");
        assert_eq!(base_name("Med[93]"), "Med");
        assert_eq!(base_name("plain"), "plain");
    }

    fn trace(scale: &str, tasks: &[(&str, i64, i64)]) -> Trace {
        // `tasks`: (name, start, end) on Core_0, one slice each.
        let mut text = format!("#timeScale {scale}\n");
        for (n, s, e) in tasks {
            text.push_str(&format!(
                "{s},Core_0,0,T,{n},0,resume,\n{e},Core_0,0,T,{n},0,preempt,\n"
            ));
        }
        Trace::from_text(&text)
    }

    #[test]
    fn identical_traces_have_no_changes() {
        let t = trace("us", &[("A[1]", 100, 200), ("B[2]", 300, 400)]);
        let c = compare_traces(&t, &t, "a.btf", "b.btf");
        assert_eq!(c.verdict, Verdict::Unchanged);
        assert!(
            c.changes.is_empty() && c.warnings.is_empty(),
            "{:?}",
            c.warnings
        );
        assert!(c.tasks.iter().all(|r| r.matched == Matched::Exact));
    }

    #[test]
    fn a_slower_task_is_a_regression_and_units_are_normalized() {
        // Same workload, but the candidate is recorded in ns and its task A
        // runs 3× longer (300 µs vs 100 µs).
        let base = trace("us", &[("A[1]", 100, 200), ("B[2]", 300, 400)]);
        let cand = trace(
            "ns",
            &[("A[1]", 100_000, 400_000), ("B[2]", 500_000, 600_000)],
        );
        let c = compare_traces(&base, &cand, "old", "new");
        let exec_max = c
            .changes
            .iter()
            .find(|x| x.metric.id == "task/A[1]/exec_max")
            .expect("A's execution max regressed");
        assert_eq!(exec_max.status, Status::Regressed);
        assert_eq!(exec_max.metric.baseline, Some(100_000.0), "µs → ns");
        assert_eq!(exec_max.metric.candidate, Some(300_000.0));
        assert_eq!(
            exec_max.metric.delta(),
            Some(-200_000.0),
            "Δ = baseline − candidate"
        );
        assert!(c.regressions().count() >= 1);
        assert!(c
            .warnings
            .iter()
            .any(|w| w.0.contains("different time scales")));
        // B is unchanged (100 µs both ways) and produces no change entry.
        assert!(!c
            .changes
            .iter()
            .any(|x| x.metric.id == "task/B[2]/exec_max"));
    }

    #[test]
    fn tasks_are_matched_by_name_when_only_the_id_differs_and_the_rest_are_reported() {
        let base = trace("us", &[("Worker[5]", 100, 200), ("Gone[6]", 300, 400)]);
        let cand = trace("us", &[("Worker[9]", 100, 200), ("New[7]", 300, 400)]);
        let c = compare_traces(&base, &cand, "a", "b");
        let by = |n: &str| c.tasks.iter().find(|r| r.name == n).unwrap();
        assert_eq!(by("Worker[5]").matched, Matched::ByName);
        assert_eq!(by("Worker[5]").candidate_name.as_deref(), Some("Worker[9]"));
        assert_eq!(by("Gone[6]").matched, Matched::BaselineOnly);
        assert_eq!(by("New[7]").matched, Matched::CandidateOnly);
        assert_eq!(c.tasks.len(), 3, "the matched pair is one row, not two");
        // Ambiguous base names are not guessed.
        let base = trace("us", &[("W[1]", 100, 200), ("W[2]", 300, 400)]);
        let cand = trace("us", &[("W[8]", 100, 200), ("W[9]", 300, 400)]);
        let c = compare_traces(&base, &cand, "a", "b");
        assert!(c
            .tasks
            .iter()
            .all(|r| matches!(r.matched, Matched::BaselineOnly | Matched::CandidateOnly)));
        assert!(c
            .warnings
            .iter()
            .any(|w| w.0.contains("tasks match by name")));
    }

    #[test]
    fn real_fixtures_compare_and_report_a_mixed_or_regressed_verdict() {
        let a = Trace::from_text(include_str!("../../../../tests/traces/smp_basic.btf"));
        let b = Trace::from_text(include_str!(
            "../../../../tests/traces/basic_single_core.btf"
        ));
        let c = compare_traces(&a, &b, "smp_basic.btf", "basic_single_core.btf");
        assert!(!c.summary.is_empty() && !c.tasks.is_empty() && !c.cores.is_empty());
        assert!(
            c.warnings
                .iter()
                .any(|w| w.0.contains("different core counts")),
            "{:?}",
            c.warnings
        );
        assert_ne!(c.verdict, Verdict::Unchanged);
        // The list is ordered by relative change, largest first.
        let mags: Vec<f64> = c
            .changes
            .iter()
            .map(|x| x.metric.relative_change().map_or(f64::INFINITY, f64::abs))
            .collect();
        assert!(mags.windows(2).all(|w| w[0] >= w[1]));
        // Comparing a trace with itself is a clean no-op.
        let same = compare_traces(&a, &a, "x", "x");
        assert_eq!((same.verdict, same.changes.len()), (Verdict::Unchanged, 0));
    }
}
