//! One generic Statistics-section model (TODO §9, §15: "each section
//! returns a common `StatsSection`; the UI must not calculate
//! statistics"). Every section here is a reshaping of an existing,
//! golden-verified row function — nothing is recomputed — into a table the
//! Statistics UI, the HTML report and any future exporter can share.
//!
//! A [`Cell`] carries its display text and, for numeric columns, a raw sort
//! key, so a UI sorts without parsing text. A [`Row`] may name a
//! [`Target`] — the timeline row a click should highlight.
//!
//! Groups and section order follow V1's Statistics categories (`Overview`,
//! `Triage`, `Timing`, `Scheduling`, `Sync`, `Detail`). Section ids are
//! stable slugs, so links and saved sessions can name them.

use std::collections::HashMap;

use btf_core::format::task_name::task_display_name;
use btf_core::format::time::format_time;
use btf_core::numeric::{round_half_to_even, PySum};
use btf_core::trace::Trace;

use crate::application_events::{interval_stats_rows, tag_stats_rows, task_lifecycle_rows};
use crate::explore::{sparkline, waiter_owner_matrix, Explore, UxEvent, UxKind};
use crate::plots::{task_family_points, PlotKey, PlotMetric, TaskPoints};
use crate::scheduling::{
    concurrent_core_active_rows, core_pair_rows, core_utilization, core_utilization_over_time,
    preemption_chain_rows, preemption_matrix_rows, priority_stats_rows, sched_load_over_time,
    switch_reason_rows, task_core_affinity, task_core_matrix, task_cpu, task_migration_rows,
    PreemptionChainRow, PreemptionMatrixRow, TaskMigrationRow, DEFAULT_CORE_TIME_BINS,
};
use crate::synchronization::{
    mutex_blocking_rows, mutex_waits, queue_sem_level_rows, sync_object_stats_rows,
    SyncObjectStatsRow, SyncObjectStatus,
};
use crate::timing::{
    activation_latency_rows, blocking_rows, core_time_breakdown, dispatch_latency_rows,
    exec_slice_rows, idle_analysis, inter_arrival_rows, ready_gap_rows, summarize_samples,
    switch_overhead_by_core, tick_health_report, BlockingRow, ExecSliceRow, TaskSummaryRow,
    TickHealth,
};
use crate::{percentile_index, EvidenceQuality};

/// The Statistics UI's groups, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Overview,
    Triage,
    Timing,
    Scheduling,
    Sync,
    Detail,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::Overview,
        Group::Triage,
        Group::Timing,
        Group::Scheduling,
        Group::Sync,
        Group::Detail,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Overview => "Overview",
            Group::Triage => "Triage",
            Group::Timing => "Timing",
            Group::Scheduling => "Scheduling",
            Group::Sync => "Sync",
            Group::Detail => "Detail",
        }
    }
}

/// What a row click points at on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A task by merge key (`Trace::tasks` entry).
    Task(String),
    /// A core by name (`Core_0`).
    Core(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub text: String,
    /// Raw value for sorting numeric/time columns; `None` sorts by text.
    pub sort: Option<f64>,
}

impl Cell {
    fn text(text: impl Into<String>) -> Cell {
        Cell {
            text: text.into(),
            sort: None,
        }
    }

    fn num(text: impl Into<String>, value: f64) -> Cell {
        Cell {
            text: text.into(),
            sort: Some(value),
        }
    }

    fn count(n: usize) -> Cell {
        Cell::num(group_digits(n as i64), n as f64)
    }

    fn pct(p: f64) -> Cell {
        Cell::num(format!("{p:.1}%"), p)
    }

    /// An empty numeric cell; sorts below every value.
    fn blank() -> Cell {
        Cell::num("", -1.0)
    }

    /// A duration in trace units, shown in the matching unit.
    fn time(v: i64, scale: &str) -> Cell {
        Cell::num(format_time(v, scale), v as f64)
    }
}

/// `1234567` → `1,234,567`.
pub(crate) fn group_digits(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub target: Option<Target>,
    /// The samples a double-click plots (V1 opens a plot from the row).
    pub plot: Option<PlotKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub title: String,
    /// Right-aligned, sorts numerically.
    pub numeric: bool,
    /// `p50` / `p95` / `p99` columns: the quantile, so a click can jump to
    /// the sample behind the value (V1 percentile click).
    pub percentile: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatsSection {
    /// Stable slug, e.g. `exec_slice`.
    pub id: &'static str,
    pub group: Group,
    pub title: &'static str,
    /// One-line help under the title.
    pub help: &'static str,
    pub quality: EvidenceQuality,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

impl StatsSection {
    /// Row indices ordered by column `col` (`descending` reverses);
    /// numeric columns by raw value, others by case-insensitive text.
    /// Stable, so equal keys keep the section's own order.
    pub fn sorted(&self, col: usize, descending: bool) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&a, &b| {
            let (x, y) = (&self.rows[a].cells[col], &self.rows[b].cells[col]);
            let ord = match (x.sort, y.sort) {
                (Some(p), Some(q)) => p.total_cmp(&q),
                _ => x.text.to_lowercase().cmp(&y.text.to_lowercase()),
            };
            if descending {
                ord.reverse()
            } else {
                ord
            }
        });
        order
    }
}

impl Column {
    /// A numeric column named at run time (a core or task).
    fn numeric(title: String) -> Column {
        Column {
            title,
            numeric: true,
            percentile: None,
        }
    }
}

fn cols(spec: &[(&str, bool)]) -> Vec<Column> {
    spec.iter()
        .map(|&(title, numeric)| Column {
            title: title.to_string(),
            numeric,
            percentile: match title {
                "p50" => Some(0.50),
                "p95" => Some(0.95),
                "p99" => Some(0.99),
                _ => None,
            },
        })
        .collect()
}

/// Section id ↔ V1's Statistics section id (`STATS_PINNABLE_SECTIONS`),
/// for portable-session fields keyed by V1 ids. V1's Deadlines / CPU
/// budget section needs configured limits and has no counterpart.
pub const V1_SECTION_IDS: &[(&str, &str)] = &[
    ("core_utilization", "cores"),
    ("tick_health", "health"),
    ("task_health", "task_health"),
    ("anomalies", "anomalies"),
    ("worst_events", "worst"),
    ("recurring_patterns", "patterns"),
    ("response", "response"),
    ("exec_slice", "exec"),
    ("dispatch", "dispatch"),
    ("blocking", "block"),
    ("critical_path", "crit_path"),
    ("period_jitter", "period"),
    ("unified_jitter", "jitter"),
    ("inter_arrival", "inter"),
    ("activation", "activation"),
    ("ready_gap", "ready_gap"),
    ("task_core", "task_core"),
    ("core_time", "core_time"),
    ("task_migrations", "migrations"),
    ("core_pairs", "core_pairs"),
    ("affinity", "affinity"),
    ("preemption_matrix", "preempt_matrix"),
    ("preemption_chain", "preemption"),
    ("priority", "priority"),
    ("concurrency", "concurrency"),
    ("switch_reasons", "switch_reason"),
    ("sched_load", "sched_load"),
    ("mutex_blocking", "mutex_block"),
    ("waiter_owner", "wait_owner"),
    ("sync_objects", "sync"),
    ("pairing_issues", "sync"),
    ("queues", "queue"),
    ("queue_levels", "sync_level"),
    ("core_breakdown", "core_breakdown"),
    ("idle", "idle"),
    ("switch_overhead", "switch_overhead"),
    ("task_cpu", "tasks"),
    ("distribution", "distrib"),
    ("intervals", "intervals"),
    ("tags", "tags"),
    ("lifecycle", "lifecycle"),
];

fn label_of(trace: &Trace, mk: &str) -> String {
    task_display_name(trace.task_repr.get(mk).map_or(mk, String::as_str))
}

/// A row about one task: a click selects it, a double-click plots `metric`.
fn task_row(trace: &Trace, mk: &str, metric: PlotMetric, cells: Vec<Cell>) -> Row {
    Row {
        cells,
        plot: Some(PlotKey::task(trace, mk, metric)),
        target: Some(Target::Task(mk.to_string())),
    }
}

/// [`task_row`] when `mk` names a traced task (explore rows may name an
/// ISR or a core instead), otherwise a row with no link.
fn maybe_task_row(trace: &Trace, mk: &str, metric: PlotMetric, cells: Vec<Cell>) -> Row {
    if trace.tasks.iter().any(|t| t == mk) {
        task_row(trace, mk, metric, cells)
    } else {
        plain_row(cells)
    }
}

fn core_row(core: &str, metric: PlotMetric, cells: Vec<Cell>) -> Row {
    Row {
        cells,
        target: Some(Target::Core(core.to_string())),
        plot: Some(PlotKey::new(metric, core, "", core)),
    }
}

fn plain_row(cells: Vec<Cell>) -> Row {
    Row {
        cells,
        target: None,
        plot: None,
    }
}

/// The task metric an explore episode's samples come from.
fn episode_metric(kind: UxKind) -> PlotMetric {
    match kind {
        UxKind::Block | UxKind::MutexBlock => PlotMetric::Blocking,
        UxKind::Inter => PlotMetric::InterArrival,
        UxKind::Response => PlotMetric::Response,
        UxKind::Migration => PlotMetric::MigrationGap,
        _ => PlotMetric::Execution,
    }
}

/// The row inputs several sections share, computed once.
struct Inputs<'a> {
    trace: &'a Trace,
    scale: &'a str,
    explore: Explore,
    exec_rows: Vec<ExecSliceRow>,
    blocking: Vec<BlockingRow>,
    task_migrations: Vec<TaskMigrationRow>,
    chains: Vec<PreemptionChainRow>,
    matrix: Vec<PreemptionMatrixRow>,
    family: Vec<(String, TaskPoints)>,
    sync: Vec<SyncObjectStatsRow>,
}

impl Inputs<'_> {
    fn t(&self, v: i64) -> Cell {
        Cell::time(v, self.scale)
    }
}

/// Every section for a whole-trace scope, in V1's display order (empty
/// ones — e.g. sync objects in an uninstrumented trace — are omitted).
pub fn all_sections(trace: &Trace) -> Vec<StatsSection> {
    // The costly row sets don't depend on each other: compute them side by
    // side. The sections are still assembled in order below.
    fn join<T>(h: std::thread::ScopedJoinHandle<'_, T>) -> T {
        h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
    }
    let inputs = std::thread::scope(|s| {
        let explore = s.spawn(|| Explore::new(trace));
        let family = s.spawn(|| task_family_points(trace));
        let exec = s.spawn(|| exec_slice_rows(trace));
        let blocking = s.spawn(|| blocking_rows(trace));
        let migrations = s.spawn(|| task_migration_rows(trace));
        let chains = s.spawn(|| preemption_chain_rows(trace));
        let matrix = preemption_matrix_rows(trace);
        let sync = sync_object_stats_rows(trace);
        Inputs {
            trace,
            scale: trace.meta.time_scale(),
            explore: join(explore),
            exec_rows: join(exec),
            blocking: join(blocking),
            task_migrations: join(migrations),
            chains: join(chains),
            matrix,
            family: join(family),
            sync,
        }
    });

    let builders: &[fn(&Inputs) -> Option<StatsSection>] = &[
        core_utilization_section,
        tick_health_section,
        task_health_section,
        anomalies_section,
        worst_events_section,
        recurring_patterns_section,
        response_section,
        exec_slice_section,
        dispatch_section,
        blocking_section,
        critical_path_section,
        period_jitter_section,
        unified_jitter_section,
        inter_arrival_section,
        activation_section,
        ready_gap_section,
        task_core_section,
        core_time_section,
        task_migrations_section,
        core_pairs_section,
        affinity_section,
        preemption_matrix_section,
        preemption_chain_section,
        priority_section,
        concurrency_section,
        switch_reasons_section,
        sched_load_section,
        mutex_blocking_section,
        waiter_owner_section,
        sync_objects_section,
        pairing_issues_section,
        queues_section,
        queue_levels_section,
        core_breakdown_section,
        idle_section,
        switch_overhead_section,
        task_cpu_section,
        distribution_section,
        intervals_section,
        tags_section,
        lifecycle_section,
    ];
    builders
        .iter()
        .filter_map(|b| b(&inputs))
        .filter(|s| !s.rows.is_empty())
        .collect()
}

fn core_utilization_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "core_utilization",
        group: Group::Overview,
        title: "Core utilization",
        help: "Share of the trace span each core spent running non-IDLE, non-TICK tasks.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[("Core", false), ("Active", true), ("Utilization", true)]),
        rows: core_utilization(x.trace)
            .into_iter()
            .map(|r| {
                core_row(
                    &r.core,
                    PlotMetric::IdleFragment,
                    vec![Cell::text(&r.core), x.t(r.active_tu), Cell::pct(r.pct)],
                )
            })
            .collect(),
    })
}

fn tick_health_section(x: &Inputs) -> Option<StatsSection> {
    let tick = tick_health_report(x.trace);
    if tick.tick_count == 0 {
        return None;
    }
    let status = match tick.health {
        TickHealth::Unknown => "Unknown",
        TickHealth::Good => "Good",
        TickHealth::Warning => "Warning",
        TickHealth::Critical => "Critical",
    };
    let fmt = |v: i64| format_time(v, x.scale);
    let mut metrics = vec![
        ("Status", status.to_string()),
        (
            "Mode",
            if tick.is_tickless { "Tickless" } else { "Tick" }.to_string(),
        ),
        ("Interval CV", format!("{:.2}%", tick.tick_cv * 100.0)),
        ("Ticks", group_digits(tick.tick_count as i64)),
        ("Avg period", fmt(tick.avg_period_tu)),
        ("Max gap", fmt(tick.max_gap_tu)),
        ("Missed ticks (est.)", group_digits(tick.missed_estimate)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect::<Vec<_>>();
    for g in &tick.large_gaps {
        metrics.push((
            format!("Large gap at {}", fmt(g.start_ns)),
            format!("{} ({} missed)", fmt(g.gap_tu), g.missed),
        ));
    }
    Some(StatsSection {
        id: "tick_health",
        group: Group::Overview,
        title: "Trace health (TICK)",
        help: "Regularity of the scheduler tick: interval spread, large gaps and estimated missed ticks.",
        quality: EvidenceQuality::Measured,
        columns: cols(&[("Metric", false), ("Value", false)]),
        rows: metrics
            .into_iter()
            .map(|(k, v)| Row {
                cells: vec![Cell::text(k), Cell::text(v)],
                target: None,
                plot: Some(PlotKey::tick()),
            })
            .collect(),
    })
}

fn task_health_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "task_health",
        group: Group::Overview,
        title: "Task health",
        help: "Per-task score from execution, blocking, period, migration, deadline and CPU bands (✓ ok, ⚠ warn, ❌ fail).",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("Score", true),
            ("Exec", false),
            ("Block", false),
            ("Period", false),
            ("Mig", false),
            ("Deadline", false),
            ("CPU", false),
        ]),
        rows: x
            .explore
            .task_health
            .iter()
            .map(|r| {
                let mut cells = vec![
                    Cell::text(&r.task),
                    Cell::num(r.score.to_string(), r.score as f64),
                ];
                cells.extend(r.bands.iter().map(|b| Cell::text(b.mark())));
                maybe_task_row(x.trace, &r.mk, PlotMetric::Execution, cells)
            })
            .collect(),
    })
}

fn episode_rows(x: &Inputs, events: &[UxEvent], worst: bool) -> Vec<Row> {
    events
        .iter()
        .map(|e| {
            let why = if worst && e.reason.is_empty() {
                e.kind.label().to_string()
            } else {
                e.reason.clone()
            };
            maybe_task_row(
                x.trace,
                &e.mk,
                episode_metric(e.kind),
                vec![
                    x.t(e.start),
                    Cell::text(e.kind.label()),
                    Cell::text(&e.task),
                    x.t(e.duration),
                    Cell::text(why),
                ],
            )
        })
        .collect()
}

const EPISODE_COLUMNS: &[(&str, bool)] = &[
    ("Time", true),
    ("Kind", false),
    ("Task", false),
    ("Duration", true),
    ("Why", false),
];

fn anomalies_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "anomalies",
        group: Group::Triage,
        title: "Timeline anomalies",
        help: "Episodes far outside their task's usual range: long slices, gaps, ISR bursts, idle holes and mutex blocks.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(EPISODE_COLUMNS),
        rows: episode_rows(x, &x.explore.anomalies, false),
    })
}

fn worst_events_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "worst_events",
        group: Group::Triage,
        title: "Worst events",
        help: "The longest individual episodes of any kind in the trace.",
        quality: EvidenceQuality::Derived,
        columns: cols(EPISODE_COLUMNS),
        rows: episode_rows(x, &x.explore.worst, true),
    })
}

fn recurring_patterns_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "recurring_patterns",
        group: Group::Triage,
        title: "Recurring patterns",
        help: "Anomaly kinds that repeat for the same task: a systematic cause is more likely than a one-off.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("Kind", false),
            ("Count", true),
            ("Worst", true),
            ("Why", false),
        ]),
        rows: x
            .explore
            .patterns
            .iter()
            .map(|r| {
                maybe_task_row(
                    x.trace,
                    &r.mk,
                    episode_metric(r.kind),
                    vec![
                        Cell::text(&r.task),
                        Cell::text(r.kind.label()),
                        Cell::count(r.count),
                        x.t(r.worst.duration),
                        Cell::text(r.reason()),
                    ],
                )
            })
            .collect(),
    })
}

fn response_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "response",
        group: Group::Timing,
        title: "Response time",
        help: "From the end of one slice to the end of the next of the same task. Heuristic: not an explicit release/completion pair.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("N", true),
            ("Min", true),
            ("Avg", true),
            ("p50", true),
            ("p90", true),
            ("p95", true),
            ("p99", true),
            ("p99.9", true),
            ("Max", true),
            ("Jitter", true),
            ("CV", true),
        ]),
        rows: x
            .explore
            .responses
            .iter()
            .map(|r| {
                let s = &r.stats;
                maybe_task_row(
                    x.trace,
                    &r.mk,
                    PlotMetric::Response,
                    vec![
                        Cell::text(&r.task),
                        Cell::count(s.n),
                        x.t(s.min),
                        x.t(s.avg),
                        x.t(s.p50),
                        x.t(s.p90),
                        x.t(s.p95),
                        x.t(s.p99),
                        x.t(s.p999),
                        x.t(s.max),
                        x.t(s.jitter),
                        Cell::pct(s.cv * 100.0),
                    ],
                )
            })
            .collect(),
    })
}

fn exec_slice_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "exec_slice",
        group: Group::Timing,
        title: "Execution time per slice",
        help: "Duration of each uninterrupted run on a core. Maxima are observed values, not proven WCET.",
        quality: EvidenceQuality::Measured,
        columns: cols(&[
            ("Task", false),
            ("Runs", true),
            ("CPU", true),
            ("Min", true),
            ("Avg", true),
            ("Trim mean", true),
            ("Max", true),
            ("Jitter", true),
            ("σ", true),
            ("p50", true),
            ("p95", true),
        ]),
        rows: x
            .exec_rows
            .iter()
            .map(|r| {
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::Execution,
                    vec![
                        Cell::text(&r.label),
                        Cell::count(r.count),
                        Cell::pct(r.cpu_pct),
                        x.t(r.min_ns),
                        x.t(r.avg_ns),
                        x.t(r.trimmed_mean_ns),
                        x.t(r.max_ns),
                        x.t(r.jitter_ns),
                        x.t(r.sigma_ns),
                        x.t(r.p50_ns),
                        x.t(r.p95_ns),
                    ],
                )
            })
            .collect(),
    })
}

/// Rows of `(task, label, samples)` summarised by [`summarize_samples`]:
/// count, min, avg, max, jitter, σ, p50, p95, p99.
fn spread_rows(x: &Inputs, metric: PlotMetric, rows: Vec<TaskSummaryRow<Vec<i64>>>) -> Vec<Row> {
    rows.into_iter()
        .filter_map(|(mk, label, samples)| {
            let s = summarize_samples(&samples)?;
            let mut cells = vec![Cell::text(label), Cell::count(samples.len())];
            cells.extend(s.iter().map(|&v| x.t(v)));
            Some(task_row(x.trace, &mk, metric, cells))
        })
        .collect()
}

const SPREAD_COLUMNS: &[(&str, bool)] = &[
    ("Task", false),
    ("Activations", true),
    ("Min", true),
    ("Avg", true),
    ("Max", true),
    ("Jitter", true),
    ("σ", true),
    ("p50", true),
    ("p95", true),
    ("p99", true),
];

fn dispatch_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "dispatch",
        group: Group::Timing,
        title: "Dispatch / scheduling latency",
        help: "From a ready signal (create or resume) to the slice that answered it.",
        quality: EvidenceQuality::Derived,
        columns: cols(SPREAD_COLUMNS),
        rows: spread_rows(x, PlotMetric::Dispatch, dispatch_latency_rows(x.trace)),
    })
}

fn blocking_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "blocking",
        group: Group::Timing,
        title: "Off-CPU gaps",
        help: "Time between one slice of a task and its next. Off-CPU time is not necessarily resource blocking.",
        quality: EvidenceQuality::Measured,
        columns: cols(&[
            ("Task", false),
            ("Gaps", true),
            ("Min", true),
            ("Avg", true),
            ("Trim mean", true),
            ("Max", true),
            ("Jitter", true),
            ("σ", true),
            ("p50", true),
            ("p95", true),
        ]),
        rows: x
            .blocking
            .iter()
            .map(|r| {
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::Blocking,
                    vec![
                        Cell::text(&r.label),
                        Cell::count(r.count),
                        x.t(r.min_ns),
                        x.t(r.avg_ns),
                        x.t(r.trimmed_mean_ns),
                        x.t(r.max_ns),
                        x.t(r.jitter_ns),
                        x.t(r.sigma_ns),
                        x.t(r.p50_ns),
                        x.t(r.p95_ns),
                    ],
                )
            })
            .collect(),
    })
}

fn critical_path_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "critical_path",
        group: Group::Timing,
        title: "Critical path",
        help: "The longest responses split into execution, preemption, wait and migration. Preempt, Wait and Mig overlap (Wait includes preemption gaps), so they do not sum to Duration.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("Start", true),
            ("Duration", true),
            ("Exec", true),
            ("Preempt", true),
            ("Wait", true),
            ("Mig", true),
            ("Other", true),
        ]),
        rows: x
            .explore
            .critical_path
            .iter()
            .map(|r| {
                maybe_task_row(
                    x.trace,
                    &r.mk,
                    PlotMetric::Response,
                    vec![
                        Cell::text(&r.task),
                        x.t(r.start),
                        x.t(r.duration),
                        x.t(r.exec_ns),
                        x.t(r.preempt_ns),
                        x.t(r.wait_ns),
                        x.t(r.migration_ns),
                        x.t(r.other_ns),
                    ],
                )
            })
            .collect(),
    })
}

fn period_jitter_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "period_jitter",
        group: Group::Timing,
        title: "Period / jitter",
        help: "Inter-arrival times against each task's expected period: spread, RMS error, and missed, extra and burst activations.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("N", true),
            ("Expected", true),
            ("Min", true),
            ("Avg", true),
            ("Max", true),
            ("P95", true),
            ("P99", true),
            ("RMS", true),
            ("CV", true),
            ("Missed", true),
            ("Extra", true),
            ("Burst", true),
            ("Trend", false),
        ]),
        rows: x
            .explore
            .periods
            .iter()
            .map(|r| {
                maybe_task_row(
                    x.trace,
                    &r.mk,
                    PlotMetric::InterArrival,
                    vec![
                        Cell::text(&r.task),
                        Cell::count(r.n),
                        x.t(r.expected),
                        x.t(r.min),
                        x.t(r.avg),
                        x.t(r.max),
                        x.t(r.p95),
                        x.t(r.p99),
                        x.t(r.rms),
                        Cell::pct(r.cv * 100.0),
                        Cell::count(r.missed),
                        Cell::count(r.extra),
                        Cell::count(r.burst),
                        Cell::text(&r.spark),
                    ],
                )
            })
            .collect(),
    })
}

fn unified_jitter_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "unified_jitter",
        group: Group::Timing,
        title: "Unified jitter",
        help: "Jitter (max − min) and coefficient of variation of every timing metric per task, side by side.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Exec", true),
            ("Exec CV", true),
            ("Block", true),
            ("Block CV", true),
            ("Inter", true),
            ("Inter CV", true),
            ("Response", true),
            ("Resp CV", true),
            ("Dispatch", true),
            ("Disp CV", true),
            ("Wake", true),
            ("Wake CV", true),
        ]),
        rows: x
            .explore
            .jitter
            .iter()
            .map(|r| {
                let mut cells = vec![Cell::text(&r.task)];
                for (j, cv) in [r.exec, r.block, r.inter, r.response, r.dispatch, r.wakeup] {
                    cells.push(x.t(j));
                    cells.push(Cell::pct(cv * 100.0));
                }
                maybe_task_row(x.trace, &r.mk, PlotMetric::Execution, cells)
            })
            .collect(),
    })
}

fn inter_arrival_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "inter_arrival",
        group: Group::Timing,
        title: "Inter-arrival time",
        help: "Start-to-start time between consecutive dispatches of a task: how regularly it gets scheduled.",
        quality: EvidenceQuality::Measured,
        columns: cols(&[
            ("Task", false),
            ("Runs", true),
            ("Min", true),
            ("Avg", true),
            ("Trim mean", true),
            ("Max", true),
            ("Jitter", true),
            ("σ", true),
            ("p50", true),
            ("p95", true),
        ]),
        rows: inter_arrival_rows(x.trace)
            .into_iter()
            .map(|r| {
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::InterArrival,
                    vec![
                        Cell::text(&r.label),
                        Cell::count(r.runs),
                        x.t(r.min_ns),
                        x.t(r.avg_ns),
                        x.t(r.trimmed_mean_ns),
                        x.t(r.max_ns),
                        x.t(r.jitter_ns),
                        x.t(r.sigma_ns),
                        x.t(r.p50_ns),
                        x.t(r.p95_ns),
                    ],
                )
            })
            .collect(),
    })
}

fn activation_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "activation",
        group: Group::Timing,
        title: "Activation latency",
        help: "Distance of each activation from the ideal periodic grid anchored at the first one.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(SPREAD_COLUMNS),
        rows: activation_latency_rows(x.trace)
            .into_iter()
            .map(|(mk, label, s)| {
                task_row(
                    x.trace,
                    &mk,
                    PlotMetric::Activation,
                    vec![
                        Cell::text(label),
                        Cell::count(s.count as usize),
                        x.t(s.min_ns),
                        x.t(s.avg_ns),
                        x.t(s.max_ns),
                        x.t(s.jitter_ns),
                        x.t(s.sigma_ns),
                        x.t(s.p50_ns),
                        x.t(s.p95_ns),
                        x.t(s.p99_ns),
                    ],
                )
            })
            .collect(),
    })
}

fn ready_gap_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "ready_gap",
        group: Group::Timing,
        title: "Ready gap (starvation)",
        help: "Off-CPU gaps during which the task was arguably ready (preempted, or blocked with no wait reason), and how much was preemption.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Task", false),
            ("Gaps", true),
            ("Longest", true),
            ("Total", true),
            ("Avg", true),
            ("p95", true),
            ("Preempted", true),
        ]),
        rows: ready_gap_rows(x.trace)
            .into_iter()
            .map(|(mk, label, s)| {
                task_row(
                    x.trace,
                    &mk,
                    PlotMetric::ReadyGap,
                    vec![
                        Cell::text(label),
                        Cell::count(s.count as usize),
                        x.t(s.longest_ns),
                        x.t(s.total_ns),
                        x.t(s.avg_ns),
                        x.t(s.p95_ns),
                        Cell::num(format!("{:.0}%", s.preempt_pct), s.preempt_pct),
                    ],
                )
            })
            .collect(),
    })
}

fn task_core_section(x: &Inputs) -> Option<StatsSection> {
    let cores = &x.trace.core_names;
    let mut columns = cols(&[("Task", false)]);
    columns.extend(cores.iter().map(|c| Column::numeric(c.clone())));
    Some(StatsSection {
        id: "task_core",
        group: Group::Scheduling,
        title: "Task × core",
        help: "Share of the trace span each task ran on each core.",
        quality: EvidenceQuality::Derived,
        columns,
        rows: task_core_matrix(x.trace)
            .into_iter()
            .map(|r| {
                let mut cells = vec![Cell::text(label_of(x.trace, &r.task_mk))];
                for c in cores {
                    cells.push(match r.cells.iter().find(|v| &v.core == c) {
                        Some(v) if v.active_tu != 0 => Cell::pct(v.pct_span),
                        _ => Cell::blank(),
                    });
                }
                task_row(x.trace, &r.task_mk, PlotMetric::MigrationDwell, cells)
            })
            .collect(),
    })
}

fn core_time_section(x: &Inputs) -> Option<StatsSection> {
    let grid = core_utilization_over_time(x.trace, DEFAULT_CORE_TIME_BINS);
    let mut columns = cols(&[("Time", true)]);
    columns.extend(grid.cores.iter().map(|c| Column::numeric(c.clone())));
    Some(StatsSection {
        id: "core_time",
        group: Group::Scheduling,
        title: "Core utilization over time",
        help: "Busy share of each core in equal time bins. Double-click a bin to plot its busiest core.",
        quality: EvidenceQuality::Derived,
        columns,
        rows: grid
            .bins
            .iter()
            .map(|b| {
                let mut cells = vec![x.t(b.start_ns)];
                let mut busiest: Option<(&str, f64)> = None;
                for c in &grid.cores {
                    let pct = b.cells.iter().find(|v| &v.core == c).map_or(0.0, |v| v.pct);
                    if busiest.map_or(true, |(_, p)| pct > p) {
                        busiest = Some((c, pct));
                    }
                    cells.push(Cell::pct(pct));
                }
                match busiest {
                    Some((core, _)) => core_row(core, PlotMetric::CoreBusy, cells),
                    None => plain_row(cells),
                }
            })
            .collect(),
    })
}

fn task_migrations_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "task_migrations",
        group: Group::Scheduling,
        title: "Task migrations",
        help: "Core changes between consecutive slices of the same task.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Migrations", true),
            ("Cores", false),
            ("Primary", false),
            ("Ping-pong", true),
            ("Rate", false),
            ("Avg dwell", true),
        ]),
        rows: x
            .task_migrations
            .iter()
            .map(|r| Row {
                cells: vec![
                    Cell::text(r.label.clone()),
                    Cell::count(r.migration_count),
                    Cell::text(r.cores_str.clone()),
                    Cell::text(format!("{} ({:.0}%)", r.primary_core, r.primary_pct)),
                    Cell::count(r.ping_pong_count),
                    Cell::num(r.rate_label(), r.rate_per_s.unwrap_or(-1.0)),
                    x.t(r.avg_dwell_tu),
                ],
                plot: Some(PlotKey::new(
                    PlotMetric::MigrationDwell,
                    &r.task_mk,
                    "",
                    &r.label,
                )),
                target: Some(Target::Task(r.task_mk.clone())),
            })
            .collect(),
    })
}

fn core_pairs_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "core_pairs",
        group: Group::Scheduling,
        title: "Core-pair migrations",
        help: "Migrations per (from → to) core pair. A bounce is a migration during which a mutex was held across the same core switch.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("From", false),
            ("To", false),
            ("Count", true),
            ("Bounces", true),
            ("Bounce %", true),
            ("Avg gap", true),
        ]),
        rows: core_pair_rows(x.trace)
            .into_iter()
            .map(|r| {
                let pct = if r.count > 0 {
                    100.0 * r.bounces as f64 / r.count as f64
                } else {
                    0.0
                };
                Row {
                    target: Some(Target::Core(r.from_core.clone())),
                    plot: Some(PlotKey::new(
                        PlotMetric::PairGap,
                        &r.from_core,
                        &r.to_core,
                        &r.from_core,
                    )),
                    cells: vec![
                        Cell::text(r.from_core),
                        Cell::text(r.to_core),
                        Cell::count(r.count),
                        Cell::count(r.bounces),
                        Cell::pct(pct),
                        x.t(r.avg_gap_tu),
                    ],
                }
            })
            .collect(),
    })
}

fn affinity_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "affinity",
        group: Group::Scheduling,
        title: "Core affinity",
        help:
            "Affinity masks set per task, the cores it was observed on, and cores outside its mask.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Mask", false),
            ("Observed cores", false),
            ("Violations", false),
        ]),
        rows: task_core_affinity(x.trace)
            .into_iter()
            .map(|r| {
                let mut masks: Vec<String> = Vec::new();
                for m in &r.mask_history {
                    let hx = format!("0x{m:X}");
                    if masks.last() != Some(&hx) {
                        masks.push(hx);
                    }
                }
                let violations = if r.violation_cores.is_empty() {
                    "—".to_string()
                } else {
                    r.violation_cores.join(", ")
                };
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::MigrationDwell,
                    vec![
                        Cell::text(&r.label),
                        Cell::text(masks.join(" → ")),
                        Cell::text(r.observed_cores.join(", ")),
                        Cell::text(violations),
                    ],
                )
            })
            .collect(),
    })
}

fn preemption_matrix_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "preemption_matrix",
        group: Group::Scheduling,
        title: "Preemption matrix",
        help: "Victim off-CPU windows overlapped with execution on the core where the victim next ran. This UX-event metric intentionally uses broader block windows than Preemption chain.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Victim", false),
            ("Count", true),
            ("Total", true),
            ("Max", true),
            ("Top preemptors", false),
            ("Story", false),
        ]),
        rows: x
            .matrix
            .iter()
            .take(16)
            .map(|r| Row {
                plot: r.top.first().map(|p| {
                    PlotKey::new(
                        PlotMetric::Preemption,
                        &r.victim_mk,
                        &p.preemptor_label,
                        &r.victim_label,
                    )
                }),
                cells: vec![
                    Cell::text(&r.victim_label),
                    Cell::count(r.count),
                    x.t(r.total_tu),
                    x.t(r.max_tu),
                    Cell::text(&r.top_label),
                    Cell::text(&r.story),
                ],
                target: Some(Target::Task(r.victim_mk.clone())),
            })
            .collect(),
    })
}

fn preemption_chain_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "preemption_chain",
        group: Group::Scheduling,
        title: "Preemption chain",
        help: "Which task preempted which, and for how long in total.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Victim", false),
            ("Preemptor", false),
            ("Count", true),
            ("Total", true),
            ("Avg", true),
            ("Max", true),
        ]),
        rows: x
            .chains
            .iter()
            .map(|r| Row {
                plot: Some(PlotKey::new(
                    PlotMetric::Preemption,
                    &r.victim_mk,
                    &r.preemptor_label,
                    &r.victim_label,
                )),
                cells: vec![
                    Cell::text(&r.victim_label),
                    Cell::text(&r.preemptor_label),
                    Cell::count(r.count),
                    x.t(r.total_tu),
                    x.t(r.avg_tu),
                    x.t(r.max_tu),
                ],
                target: Some(Target::Task(r.victim_mk.clone())),
            })
            .collect(),
    })
}

fn priority_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "priority",
        group: Group::Scheduling,
        title: "Priority inheritance",
        help: "Tasks whose priority was boosted, the boost episodes, and time spent in a suspected priority inversion.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Base", true),
            ("Peak", true),
            ("Episodes", true),
            ("Total", true),
            ("Worst inversion", true),
            ("Inversion total", true),
            ("Pattern", false),
        ]),
        rows: priority_stats_rows(x.trace)
            .into_iter()
            .map(|r| Row {
                plot: Some(PlotKey::new(
                    PlotMetric::Priority,
                    &r.task_mk,
                    "",
                    &r.label,
                )),
                cells: vec![
                    Cell::text(r.label),
                    Cell::num(r.base_pri.to_string(), r.base_pri as f64),
                    Cell::num(r.peak_pri.to_string(), r.peak_pri as f64),
                    Cell::count(r.episode_count),
                    x.t(r.total_ns),
                    x.t(r.inversion_worst_ns),
                    x.t(r.inversion_total_ns),
                    Cell::text(r.pattern),
                ],
                target: Some(Target::Task(r.task_mk)),
            })
            .collect(),
    })
}

fn concurrency_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "concurrency",
        group: Group::Scheduling,
        title: "Concurrent core activity",
        help: "How long exactly N cores were running a non-IDLE task at once.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Active cores", true),
            ("Duration", true),
            ("Share of span", true),
        ]),
        rows: concurrent_core_active_rows(x.trace)
            .into_iter()
            .map(|r| {
                plain_row(vec![
                    Cell::count(r.active_cores),
                    x.t(r.duration_tu),
                    Cell::pct(r.pct),
                ])
            })
            .collect(),
    })
}

fn switch_reasons_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "switch_reasons",
        group: Group::Scheduling,
        title: "Switch reasons",
        help: "Why each task left the CPU: preempted, blocked, suspended, waiting for its period, or unknown.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Preempted", true),
            ("Blocked", true),
            ("Suspended", true),
            ("Period", true),
            ("Other", true),
            ("Total", true),
            ("Preempt/s", true),
        ]),
        rows: switch_reason_rows(x.trace)
            .into_iter()
            .map(|r| {
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::Blocking,
                    vec![
                        Cell::text(&r.label),
                        Cell::count(r.preempted),
                        Cell::count(r.blocked),
                        Cell::count(r.suspended),
                        Cell::count(r.period_wait),
                        Cell::count(r.unknown),
                        Cell::count(r.total),
                        Cell::num(format!("{:.1}", r.preempt_rate_per_s), r.preempt_rate_per_s),
                    ],
                )
            })
            .collect(),
    })
}

fn sched_load_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "sched_load",
        group: Group::Scheduling,
        title: "Scheduling load over time",
        help: "Context switches and load balance per time bin. Double-click a bin to plot its busiest core.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Time", true),
            ("Ctx sw", true),
            ("Ctx sw/s", true),
            ("Busiest core", false),
            ("Util σ", true),
            ("LB score", true),
        ]),
        rows: sched_load_over_time(x.trace, DEFAULT_CORE_TIME_BINS)
            .into_iter()
            .map(|b| {
                let cells = vec![
                    x.t(b.start_ns),
                    Cell::count(b.ctx),
                    Cell::num(format!("{:.0}", b.ctx_per_s), b.ctx_per_s),
                    Cell::text(&b.busiest_core),
                    Cell::pct(b.sigma_pct),
                    b.lb_score
                        .map_or_else(Cell::blank, |s| Cell::num(format!("{s:.0}"), s)),
                ];
                if b.busiest_core.is_empty() {
                    plain_row(cells)
                } else {
                    core_row(&b.busiest_core, PlotMetric::CoreBusy, cells)
                }
            })
            .collect(),
    })
}

fn mutex_blocking_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "mutex_blocking",
        group: Group::Sync,
        title: "Mutex blocking",
        help: "Tasks that waited on a mutex, and who held it during the worst wait. Owner attribution is inferred from take/give order.",
        quality: EvidenceQuality::Heuristic,
        columns: cols(&[
            ("Waiter", false),
            ("Object", false),
            ("Waits", true),
            ("Total", true),
            ("Worst", true),
            ("Worst owner", false),
        ]),
        rows: mutex_blocking_rows(x.trace)
            .into_iter()
            .map(|r| Row {
                plot: Some(PlotKey::new(
                    PlotMetric::MutexWait,
                    &r.waiter_mk,
                    &r.object_key,
                    &r.waiter_label,
                )),
                cells: vec![
                    Cell::text(r.waiter_label),
                    Cell::text(r.object_key),
                    Cell::count(r.wait_count),
                    x.t(r.total_wait_ns),
                    x.t(r.worst_wait_ns),
                    Cell::text(r.owner_label),
                ],
                target: Some(Target::Task(r.waiter_mk)),
            })
            .collect(),
    })
}

fn waiter_owner_section(x: &Inputs) -> Option<StatsSection> {
    let wo = waiter_owner_matrix(&mutex_waits(x.trace), 16);
    let mut columns = cols(&[("Waiter \\ owner", false)]);
    columns.extend(
        wo.tasks
            .iter()
            .map(|(_, name)| Column::numeric(name.clone())),
    );
    Some(StatsSection {
        id: "waiter_owner",
        group: Group::Sync,
        title: "Waiter × owner",
        help: "Total mutex wait per waiting task (rows) and the task holding the mutex (columns). Owner attribution is inferred from take/give order.",
        quality: EvidenceQuality::Heuristic,
        columns,
        rows: wo
            .tasks
            .iter()
            .map(|(wk, wn)| {
                let mut cells = vec![Cell::text(wn)];
                let mut worst: Option<(i64, &str)> = None;
                for (ok, _) in &wo.tasks {
                    let cell = (wk != ok)
                        .then(|| wo.cells.get(&(wk.clone(), ok.clone())))
                        .flatten()
                        .filter(|c| c.0 != 0);
                    match cell {
                        Some((ns, _, w)) => {
                            if worst.map_or(true, |(n, _)| *ns > n) {
                                worst = Some((*ns, &w.object_key));
                            }
                            cells.push(x.t(*ns));
                        }
                        None => cells.push(Cell::blank()),
                    }
                }
                Row {
                    cells,
                    target: Some(Target::Task(wk.clone())),
                    plot: worst.map(|(_, obj)| PlotKey::new(PlotMetric::MutexWait, wk, obj, wn)),
                }
            })
            .collect(),
    })
}

fn sync_columns() -> Vec<Column> {
    cols(&[
        ("Object", false),
        ("Kind", false),
        ("Status", false),
        ("Holds", true),
        ("Avg hold", true),
        ("p95", true),
        ("p99", true),
        ("Waiters", true),
        ("Max nest", true),
        ("Bounces", true),
        ("Issues", true),
    ])
}

fn sync_row(x: &Inputs, r: &SyncObjectStatsRow) -> Row {
    Row {
        target: None,
        plot: Some(PlotKey::new(PlotMetric::SyncHold, &r.key, "", &r.label)),
        cells: vec![
            Cell::text(&r.label),
            Cell::text(&r.kind),
            Cell::num(
                match r.status {
                    SyncObjectStatus::Ok => "OK",
                    SyncObjectStatus::Warning => "Warning",
                    SyncObjectStatus::Error => "Error",
                },
                match r.status {
                    SyncObjectStatus::Error => 0.0,
                    SyncObjectStatus::Warning => 1.0,
                    SyncObjectStatus::Ok => 2.0,
                },
            ),
            Cell::count(r.hold_count),
            x.t(r.avg_hold_ns),
            x.t(r.p95_hold_ns),
            x.t(r.p99_hold_ns),
            Cell::count(r.waiters),
            Cell::count(r.max_nest),
            Cell::num(
                format!("{} ({:.0}%)", r.bounces, r.bounce_pct),
                r.bounces as f64,
            ),
            Cell::count(r.issue_count),
        ],
    }
}

fn sync_objects_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "sync_objects",
        group: Group::Sync,
        title: "Mutex / semaphore / queue objects",
        help: "Hold times, waiters, nesting and core bounces per synchronization object.",
        quality: EvidenceQuality::Derived,
        columns: sync_columns(),
        rows: x.sync.iter().map(|r| sync_row(x, r)).collect(),
    })
}

fn pairing_issues_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "pairing_issues",
        group: Group::Sync,
        title: "Pairing issues",
        help: "Take/give events that did not pair up: gives without a take, double takes, holds still open at the end.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Object", false),
            ("Time", true),
            ("Issue", false),
            ("Detail", false),
            ("Task", false),
            ("Core", false),
        ]),
        rows: x
            .trace
            .sync_issues
            .iter()
            .map(|i| {
                let obj = i.obj_key.clone().unwrap_or_default();
                let cells = vec![
                    Cell::text(&obj),
                    x.t(i.time_ns),
                    Cell::text(&i.kind),
                    Cell::text(&i.detail),
                    Cell::text(&i.task_label),
                    Cell::text(&i.core),
                ];
                Row {
                    cells,
                    target: i.task_mk.clone().map(Target::Task),
                    plot: (!obj.is_empty())
                        .then(|| PlotKey::new(PlotMetric::SyncHold, &obj, "", &obj)),
                }
            })
            .collect(),
    })
}

fn queues_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "queues",
        group: Group::Sync,
        title: "Queues",
        help: "The queue objects of the synchronization table.",
        quality: EvidenceQuality::Derived,
        columns: sync_columns(),
        rows: x
            .sync
            .iter()
            .filter(|r| r.kind == "queue")
            .map(|r| sync_row(x, r))
            .collect(),
    })
}

fn queue_levels_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "queue_levels",
        group: Group::Sync,
        title: "Queue backlog / semaphore level",
        help: "Peak fill level of each queue or counting semaphore, when it peaked, its final level, and how often a taker found it empty.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Object", false),
            ("Kind", false),
            ("Peak", true),
            ("Time at peak", true),
            ("End level", true),
            ("Starved", true),
        ]),
        rows: queue_sem_level_rows(x.trace)
            .into_iter()
            .map(|r| Row {
                target: None,
                plot: Some(PlotKey::new(PlotMetric::SyncHold, &r.key, "", &r.label)),
                cells: vec![
                    Cell::text(&r.label),
                    Cell::text(&r.kind),
                    Cell::num(r.max_level.to_string(), r.max_level as f64),
                    x.t(r.time_at_max_ns),
                    Cell::num(r.end_level.to_string(), r.end_level as f64),
                    Cell::count(r.starved),
                ],
            })
            .collect(),
    })
}

fn core_breakdown_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "core_breakdown",
        group: Group::Detail,
        title: "Core time breakdown",
        help: "Each core's span split into task execution, IDLE, TICK and untraced gaps.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Core", false),
            ("Active", true),
            ("Idle", true),
            ("Tick", true),
            ("Gap", true),
        ]),
        rows: core_time_breakdown(x.trace)
            .into_iter()
            .map(|b| {
                let span = b.span_ns.max(1) as f64;
                let p = |v: i64| Cell::pct(100.0 * v as f64 / span);
                core_row(
                    &b.core,
                    PlotMetric::CoreBusy,
                    vec![
                        Cell::text(&b.core),
                        p(b.active_ns),
                        p(b.idle_ns),
                        p(b.tick_ns),
                        p(b.gap_ns),
                    ],
                )
            })
            .collect(),
    })
}

fn idle_section(x: &Inputs) -> Option<StatsSection> {
    let idle = idle_analysis(x.trace);
    let mut rows: Vec<Row> = idle
        .rows
        .iter()
        .map(|r| {
            core_row(
                &r.core,
                PlotMetric::IdleFragment,
                vec![
                    Cell::text(&r.core),
                    x.t(r.total_ns),
                    x.t(r.longest_ns),
                    x.t(r.longest_start_ns),
                    Cell::count(r.fragments),
                    x.t(r.p95_ns),
                ],
            )
        })
        .collect();
    if idle.all_idle_span_ns > 0 {
        rows.push(plain_row(vec![
            Cell::text("All cores at once"),
            Cell::blank(),
            x.t(idle.all_idle_span_ns),
            x.t(idle.all_idle_start_ns),
            Cell::blank(),
            Cell::blank(),
        ]));
    }
    Some(StatsSection {
        id: "idle",
        group: Group::Detail,
        title: "Idle analysis",
        help: "IDLE time per core: total, longest window and fragmentation. The last row is the longest window with every core idle.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Core", false),
            ("Idle total", true),
            ("Longest", true),
            ("Longest at", true),
            ("Fragments", true),
            ("p95", true),
        ]),
        rows,
    })
}

fn switch_overhead_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "switch_overhead",
        group: Group::Detail,
        title: "Kernel switch overhead",
        help: "Gaps between consecutive slices on a core: time spent in the kernel switching tasks (or untraced).",
        quality: EvidenceQuality::Measured,
        columns: cols(&[
            ("Core", false),
            ("Switches", true),
            ("Min", true),
            ("Avg", true),
            ("Max", true),
            ("Total", true),
            ("Share of span", true),
        ]),
        rows: switch_overhead_by_core(x.trace)
            .into_iter()
            .map(|r| {
                core_row(
                    &r.core,
                    PlotMetric::SwitchOverhead,
                    vec![
                        Cell::text(&r.core),
                        Cell::count(r.switches),
                        x.t(r.min_ns),
                        x.t(r.avg_ns),
                        x.t(r.max_ns),
                        x.t(r.total_ns),
                        Cell::num(format!("{:.2}%", r.pct_of_span), r.pct_of_span),
                    ],
                )
            })
            .collect(),
    })
}

fn task_cpu_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "task_cpu",
        group: Group::Detail,
        title: "CPU by task",
        help: "Each task's share of the trace span (IDLE and TICK excluded). A high share is not the same as a long worst-case slice.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[("Task", false), ("Active", true), ("CPU", true)]),
        rows: task_cpu(x.trace)
            .into_iter()
            .map(|r| {
                task_row(
                    x.trace,
                    &r.task_mk,
                    PlotMetric::Execution,
                    vec![
                        Cell::text(label_of(x.trace, &r.task_mk)),
                        x.t(r.active_tu),
                        Cell::pct(r.pct),
                    ],
                )
            })
            .collect(),
    })
}

fn distribution_section(x: &Inputs) -> Option<StatsSection> {
    let by_mk: HashMap<&str, &TaskPoints> =
        x.family.iter().map(|(mk, m)| (mk.as_str(), m)).collect();
    let mut rows = Vec::new();
    for r in task_cpu(x.trace) {
        let Some(metrics) = by_mk.get(r.task_mk.as_str()) else {
            continue;
        };
        let label = label_of(x.trace, &r.task_mk);
        for (metric, pts) in metrics.iter() {
            if pts.is_empty() {
                continue;
            }
            let values: Vec<i64> = pts.iter().map(|&(_, v)| v).collect();
            let mut sorted = values.clone();
            sorted.sort_unstable();
            let n = sorted.len();
            let at = |p: f64| sorted[percentile_index(n, p)];
            let mean = sorted.iter().map(|&v| v as f64).py_sum() / n as f64;
            let sigma =
                (sorted.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / n as f64).sqrt();
            let cv = if mean != 0.0 { sigma / mean } else { 0.0 };
            rows.push(task_row(
                x.trace,
                &r.task_mk,
                *metric,
                vec![
                    Cell::text(&label),
                    Cell::text(metric.label()),
                    Cell::count(n),
                    x.t(sorted[0]),
                    x.t(round_half_to_even(mean)),
                    x.t(at(0.50)),
                    x.t(at(0.90)),
                    x.t(at(0.95)),
                    x.t(at(0.99)),
                    x.t(at(0.999)),
                    x.t(sorted[n - 1]),
                    Cell::pct(cv * 100.0),
                    Cell::text(sparkline(&values)),
                ],
            ));
        }
    }
    Some(StatsSection {
        id: "distribution",
        group: Group::Detail,
        title: "Distribution explorer",
        help: "Every per-task timing distribution. Double-click a row for its scatter, histogram and CDF.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Task", false),
            ("Metric", false),
            ("N", true),
            ("Min", true),
            ("Avg", true),
            ("p50", true),
            ("p90", true),
            ("p95", true),
            ("p99", true),
            ("p99.9", true),
            ("Max", true),
            ("CV", true),
            ("Trend", false),
        ]),
        rows,
    })
}

fn intervals_section(x: &Inputs) -> Option<StatsSection> {
    Some(StatsSection {
        id: "intervals",
        group: Group::Detail,
        title: "Intervals",
        help: "Durations of paired interval_start / interval_stop spans.",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Interval", false),
            ("Count", true),
            ("Min", true),
            ("Avg", true),
            ("Max", true),
            ("Jitter", true),
            ("σ", true),
            ("p50", true),
            ("p95", true),
            ("p99", true),
        ]),
        rows: interval_stats_rows(x.trace)
            .into_iter()
            .map(|r| Row {
                target: None,
                plot: Some(PlotKey::new(PlotMetric::Interval, &r.id, "", &r.label)),
                cells: vec![
                    Cell::text(r.label),
                    Cell::count(r.count),
                    x.t(r.min_ns),
                    x.t(r.avg_ns),
                    x.t(r.max_ns),
                    x.t(r.jitter_ns),
                    x.t(r.sigma_ns),
                    x.t(r.p50_ns),
                    x.t(r.p95_ns),
                    x.t(r.p99_ns),
                ],
            })
            .collect(),
    })
}

fn tags_section(x: &Inputs) -> Option<StatsSection> {
    let num = |v: f64| {
        Cell::num(
            format!("{v:.6}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string(),
            v,
        )
    };
    Some(StatsSection {
        id: "tags",
        group: Group::Detail,
        title: "Tag values",
        help: "Statistics over the numeric tag samples of each tag channel (read as UInt32).",
        quality: EvidenceQuality::Derived,
        columns: cols(&[
            ("Channel", false),
            ("Samples", true),
            ("Min", true),
            ("Avg", true),
            ("Max", true),
            ("Jitter", true),
            ("σ", true),
        ]),
        rows: tag_stats_rows(x.trace)
            .into_iter()
            .map(|r| Row {
                target: None,
                plot: Some(PlotKey::new(PlotMetric::TagValue, &r.channel, "", &r.label)),
                cells: vec![
                    Cell::text(r.label),
                    Cell::count(r.count),
                    num(r.min),
                    num(r.avg),
                    num(r.max),
                    num(r.jitter),
                    num(r.sigma),
                ],
            })
            .collect(),
    })
}

fn lifecycle_section(x: &Inputs) -> Option<StatsSection> {
    let opt = |v: Option<i64>| v.map_or_else(Cell::blank, |v| x.t(v));
    Some(StatsSection {
        id: "lifecycle",
        group: Group::Detail,
        title: "Task lifecycle",
        help: "Create, delete, suspend and resume events per task, its alive span, and how many times it ran.",
        quality: EvidenceQuality::Measured,
        columns: cols(&[
            ("Task", false),
            ("Created", true),
            ("Deleted", true),
            ("Suspend / resume", false),
            ("Alive span", true),
            ("Events", true),
            ("Runs", true),
        ]),
        rows: task_lifecycle_rows(x.trace)
            .into_iter()
            .map(|r| {
                maybe_task_row(
                    x.trace,
                    &r.mk,
                    PlotMetric::Execution,
                    vec![
                        Cell::text(&r.label),
                        opt(r.create_ns),
                        opt(r.delete_ns),
                        Cell::text(format!("{}/{}", r.suspend_count, r.resume_count)),
                        opt(r.alive_ns.filter(|&v| v != 0)),
                        Cell::count(r.event_count),
                        Cell::count(r.run_count),
                    ],
                )
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> Trace {
        Trace::from_text(
            "100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,A,0,preempt,\n\
             160,Core_1,0,T,B,0,resume,\n400,Core_1,0,T,B,0,preempt,\n\
             410,Core_0,0,T,A,0,resume,\n430,Core_0,0,T,A,0,preempt,\n",
        )
    }

    #[test]
    fn sections_reshape_the_row_functions_without_recomputing() {
        let t = trace();
        let sections = all_sections(&t);
        let ids: Vec<_> = sections.iter().map(|s| s.id).collect();
        assert_eq!(ids.first(), Some(&"core_utilization"));
        assert!(ids.contains(&"task_cpu") && ids.contains(&"exec_slice"));
        // Empty sections are dropped (this trace has no sync or interval data).
        assert!(!ids.contains(&"sync_objects") && !ids.contains(&"intervals"));
        let exec = sections.iter().find(|s| s.id == "exec_slice").unwrap();
        let rows = exec_slice_rows(&t);
        assert_eq!(exec.rows.len(), rows.len());
        assert_eq!(exec.columns.len(), exec.rows[0].cells.len());
        for s in &sections {
            for r in &s.rows {
                assert_eq!(r.cells.len(), s.columns.len(), "{}", s.id);
            }
        }
        // Groups appear in display order.
        assert!(sections.windows(2).all(|w| w[0].group <= w[1].group));
    }

    #[test]
    fn real_fixtures_produce_well_formed_sections() {
        let text = include_str!("../../../tests/traces/smp_basic.btf");
        let t = Trace::from_text(text);
        let sections = all_sections(&t);
        let ids: Vec<_> = sections.iter().map(|s| s.id).collect();
        for want in [
            "core_utilization",
            "task_cpu",
            "exec_slice",
            "blocking",
            "task_migrations",
            "core_pairs",
            "preemption_chain",
            "preemption_matrix",
            "sync_objects",
            "intervals",
            "tags",
            "task_health",
            "worst_events",
            "response",
            "dispatch",
            "critical_path",
            "unified_jitter",
            "inter_arrival",
            "ready_gap",
            "task_core",
            "core_time",
            "concurrency",
            "switch_reasons",
            "sched_load",
            "core_breakdown",
            "idle",
            "switch_overhead",
            "distribution",
            "lifecycle",
        ] {
            assert!(ids.contains(&want), "{want} missing from {ids:?}");
        }
        for s in &sections {
            assert!(!s.rows.is_empty() && !s.help.is_empty(), "{}", s.id);
            for r in &s.rows {
                assert_eq!(r.cells.len(), s.columns.len(), "{}", s.id);
                for (c, col) in r.cells.iter().zip(&s.columns) {
                    assert!(!col.numeric || c.sort.is_some(), "{}: {}", s.id, col.title);
                }
            }
        }
        // The exec-slice top row is the report's CPU leader.
        let exec = sections.iter().find(|s| s.id == "exec_slice").unwrap();
        assert!(
            exec.rows[0].cells[0].text.contains("Med[93]"),
            "{:?}",
            exec.rows[0].cells[0]
        );
    }

    #[test]
    fn every_section_has_a_v1_id() {
        let t = Trace::from_text(include_str!("../../../tests/traces/smp_basic.btf"));
        for s in all_sections(&t) {
            assert!(V1_SECTION_IDS.iter().any(|&(id, _)| id == s.id), "{}", s.id);
        }
    }

    #[test]
    fn row_plots_have_as_many_samples_as_the_row_counts() {
        let text = include_str!("../../../tests/traces/smp_basic.btf");
        let t = Trace::from_text(text);
        let counted = [
            ("exec_slice", "Runs"),
            ("blocking", "Gaps"),
            ("preemption_chain", "Count"),
            ("mutex_blocking", "Waits"),
            ("sync_objects", "Holds"),
            ("intervals", "Count"),
            ("tags", "Samples"),
            ("dispatch", "Activations"),
            ("activation", "Activations"),
            ("ready_gap", "Gaps"),
            ("switch_overhead", "Switches"),
            ("distribution", "N"),
            ("response", "N"),
        ];
        let (mut checked, mut jumps) = (0, 0);
        for s in all_sections(&t) {
            let col = counted
                .iter()
                .find(|(id, _)| *id == s.id)
                .and_then(|(_, title)| s.columns.iter().position(|c| c.title == *title));
            for r in &s.rows {
                let Some(key) = &r.plot else { continue };
                let pts = crate::plots::points(&t, key);
                assert!(!key.title().is_empty());
                // A percentile cell names the sample a click jumps to.
                for (cell, colm) in r.cells.iter().zip(&s.columns) {
                    let Some(p) = colm.percentile else { continue };
                    // A row without samples (an object never held) has
                    // nothing to jump to.
                    let Some((_, v)) = crate::plots::sample_at_percentile(&pts, p) else {
                        continue;
                    };
                    assert_eq!(Some(v as f64), cell.sort, "{} {}", s.id, colm.title);
                    jumps += 1;
                }
                if let Some(c) = col {
                    let n = r.cells[c].sort.unwrap() as usize;
                    assert_eq!(pts.len(), n, "{} {}", s.id, r.cells[0].text);
                    checked += 1;
                }
            }
        }
        assert!(checked > 20, "{checked}");
        assert!(jumps > 20, "{jumps}");
    }

    #[test]
    fn sorting_uses_raw_values_not_text() {
        let s = StatsSection {
            id: "x",
            group: Group::Detail,
            title: "x",
            help: "",
            quality: EvidenceQuality::Measured,
            columns: cols(&[("Name", false), ("Time", true)]),
            rows: vec![
                Row {
                    cells: vec![Cell::text("b"), Cell::time(1_500, "ns")],
                    target: None,
                    plot: None,
                },
                Row {
                    cells: vec![Cell::text("A"), Cell::time(900, "ns")],
                    target: None,
                    plot: None,
                },
                Row {
                    cells: vec![Cell::text("c"), Cell::time(20_000, "ns")],
                    target: None,
                    plot: None,
                },
            ],
        };
        // "20.000 µs" < "900.000 ns" as text, but 20 µs is the largest.
        assert_eq!(s.sorted(1, true), [2, 0, 1]);
        assert_eq!(s.sorted(0, false), [1, 0, 2], "case-insensitive text");
        assert_eq!(group_digits(1234567), "1,234,567");
    }

    #[test]
    fn rows_link_to_the_timeline_row_they_describe() {
        let sections = all_sections(&trace());
        let cpu = sections.iter().find(|s| s.id == "task_cpu").unwrap();
        assert!(matches!(&cpu.rows[0].target, Some(Target::Task(_))));
        let cores = sections
            .iter()
            .find(|s| s.id == "core_utilization")
            .unwrap();
        assert_eq!(cores.rows[0].target, Some(Target::Core("Core_0".into())));
    }
}
