//! Plot data (TODO §16): the samples behind a Statistics row, with the
//! time each one happened, plus histogram and CDF binning. Port of V1's
//! `_MetricsPlotDialog` inputs (`_build_plot_points`). Samples come from
//! the same functions the Statistics tables summarise, so a plot never
//! disagrees with its table.

use btf_core::format::task_name::{is_idle_task_name, parse_task_name, task_display_name};
use btf_core::parser::migrations::segments_by_merge_key;
use btf_core::parser::segments::Segment;
use btf_core::trace::Trace;

use crate::scheduling::{
    core_utilization_over_time, preemption_chain_points, DEFAULT_CORE_TIME_BINS,
};
use crate::synchronization::{mutex_wait_points, sync_hold_points};
use crate::timing::{
    activation_latency_points_by_task, blocking_points, dispatch_latency_points_by_task,
    execution_points, inter_arrival_points, ready_gap_points_by_task, response_points,
    switch_overhead_points,
};
use crate::{summarize_duration_samples, EvidenceQuality, MetricSummary};

/// A plottable metric — one of V1's plot kinds (`exec`, `block`, `inter`,
/// `response`, `tick`, `mig_*`, `pair_*`, `idle`, `preempt`, `priority`,
/// `sync_hold`, `mutex_wait`, `interval`, `tag`, `tag_interval`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlotMetric {
    Execution,
    Blocking,
    InterArrival,
    Response,
    /// Ready signal → the slice that answered it.
    Dispatch,
    /// Distance of each activation from the ideal periodic grid.
    Activation,
    /// Arguably-ready off-CPU gaps (preempted, blocked or unknown).
    ReadyGap,
    TickInterval,
    MigrationDwell,
    MigrationRate,
    MigrationGap,
    PairGap,
    PairRate,
    IdleFragment,
    /// Gap between consecutive slices on a core.
    SwitchOverhead,
    /// Per-core busy share in V1's equal time bins (`core_time`); values
    /// are tenths of a percent.
    CoreBusy,
    Preemption,
    Priority,
    SyncHold,
    MutexWait,
    Interval,
    TagValue,
    TagInterval,
}

impl PlotMetric {
    /// The per-task metrics, in V1's tab order.
    pub const TASK: [PlotMetric; 7] = [
        PlotMetric::Execution,
        PlotMetric::Blocking,
        PlotMetric::InterArrival,
        PlotMetric::Response,
        PlotMetric::Dispatch,
        PlotMetric::Activation,
        PlotMetric::ReadyGap,
    ];
    pub const MIGRATION: [PlotMetric; 3] = [
        PlotMetric::MigrationDwell,
        PlotMetric::MigrationRate,
        PlotMetric::MigrationGap,
    ];
    pub const PAIR: [PlotMetric; 2] = [PlotMetric::PairGap, PlotMetric::PairRate];
    pub const TAG: [PlotMetric; 2] = [PlotMetric::TagValue, PlotMetric::TagInterval];
    pub const CORE: [PlotMetric; 3] = [
        PlotMetric::IdleFragment,
        PlotMetric::SwitchOverhead,
        PlotMetric::CoreBusy,
    ];

    /// The metrics of the same target a plot can switch between (its tabs).
    pub fn family(self) -> &'static [PlotMetric] {
        use PlotMetric::*;
        match self {
            Execution | Blocking | InterArrival | Response | Dispatch | Activation | ReadyGap => {
                &Self::TASK
            }
            MigrationDwell | MigrationRate | MigrationGap => &Self::MIGRATION,
            PairGap | PairRate => &Self::PAIR,
            TagValue | TagInterval => &Self::TAG,
            TickInterval => &[TickInterval],
            IdleFragment | SwitchOverhead | CoreBusy => &Self::CORE,
            Preemption => &[Preemption],
            Priority => &[Priority],
            SyncHold => &[SyncHold],
            MutexWait => &[MutexWait],
            Interval => &[Interval],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PlotMetric::Execution => "Execution",
            PlotMetric::Blocking => "Blocking",
            PlotMetric::InterArrival => "Inter-arrival",
            PlotMetric::Response => "Response",
            PlotMetric::Dispatch => "Dispatch",
            PlotMetric::Activation => "Activation",
            PlotMetric::ReadyGap => "Ready gap",
            PlotMetric::TickInterval => "Tick interval",
            PlotMetric::MigrationDwell => "On-core dwell",
            PlotMetric::MigrationRate => "Between migrations",
            PlotMetric::MigrationGap => "Post-migration gap",
            PlotMetric::PairGap => "Post-migration gap",
            PlotMetric::PairRate => "Between pair migrations",
            PlotMetric::IdleFragment => "Idle fragment",
            PlotMetric::SwitchOverhead => "Switch overhead",
            PlotMetric::CoreBusy => "Busy % over time",
            PlotMetric::Preemption => "Preemption",
            PlotMetric::Priority => "Boost duration",
            PlotMetric::SyncHold => "Hold duration",
            PlotMetric::MutexWait => "Mutex wait",
            PlotMetric::Interval => "Duration",
            PlotMetric::TagValue => "Value",
            PlotMetric::TagInterval => "Interval",
        }
    }

    pub fn quality(self) -> EvidenceQuality {
        match self {
            PlotMetric::Response
            | PlotMetric::MutexWait
            | PlotMetric::Activation
            | PlotMetric::ReadyGap => EvidenceQuality::Heuristic,
            PlotMetric::Execution
            | PlotMetric::Blocking
            | PlotMetric::InterArrival
            | PlotMetric::TickInterval
            | PlotMetric::Interval
            | PlotMetric::TagValue
            | PlotMetric::TagInterval => EvidenceQuality::Measured,
            _ => EvidenceQuality::Derived,
        }
    }

    /// False for tag values and busy shares: not durations.
    pub fn is_duration(self) -> bool {
        !matches!(self, PlotMetric::TagValue | PlotMetric::CoreBusy)
    }

    /// A sample value as shown: a duration in the trace's time scale, a
    /// percentage, or a plain number.
    pub fn format_value(self, v: i64, time_scale: &str) -> String {
        match self {
            PlotMetric::TagValue => v.to_string(),
            PlotMetric::CoreBusy => format!("{:.1}%", v as f64 / 10.0),
            _ => btf_core::format::time::format_time(v, time_scale),
        }
    }

    /// Whether the plot's target is a task (merge key): its samples can
    /// highlight that task on the timeline.
    pub fn targets_task(self) -> bool {
        use PlotMetric::*;
        matches!(
            self,
            Execution
                | Blocking
                | InterArrival
                | Response
                | Dispatch
                | Activation
                | ReadyGap
                | MigrationDwell
                | MigrationRate
                | MigrationGap
                | Preemption
                | Priority
                | MutexWait
        )
    }
}

/// What a plot shows: `metric` of `target` (a task merge key, core, sync
/// object, interval id or tag channel; empty for the tick interval), with
/// `other` naming the second half of a pair (destination core, preemptor
/// display name, or mutex object). `name` is the target's display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlotKey {
    pub metric: PlotMetric,
    pub target: String,
    pub other: String,
    pub name: String,
}

impl PlotKey {
    pub fn new(
        metric: PlotMetric,
        target: impl Into<String>,
        other: impl Into<String>,
        name: impl Into<String>,
    ) -> PlotKey {
        PlotKey {
            metric,
            target: target.into(),
            other: other.into(),
            name: name.into(),
        }
    }

    /// A per-task metric, named like the Statistics rows.
    pub fn task(trace: &Trace, merge_key: &str, metric: PlotMetric) -> PlotKey {
        let raw = trace
            .task_repr
            .get(merge_key)
            .map_or(merge_key, String::as_str);
        PlotKey::new(metric, merge_key, "", task_display_name(raw))
    }

    pub fn tick() -> PlotKey {
        PlotKey::new(PlotMetric::TickInterval, "", "", "TICK")
    }

    /// The same target, another metric of its family.
    pub fn with_metric(&self, metric: PlotMetric) -> PlotKey {
        PlotKey {
            metric,
            ..self.clone()
        }
    }

    /// V1's plot title, without the scope suffix.
    pub fn title(&self) -> String {
        let (n, o) = (&self.name, &self.other);
        match self.metric {
            PlotMetric::TickInterval => "Tick interval distribution".into(),
            PlotMetric::PairGap | PlotMetric::PairRate => {
                format!("{n} → {o} — {}", self.metric.label())
            }
            PlotMetric::Preemption => format!("{n} ← preempted by {o}"),
            PlotMetric::Priority => format!("{n} — Priority boost"),
            PlotMetric::MutexWait => format!("{n} ← {o} — Mutex wait"),
            m => format!("{n} — {}", m.label()),
        }
    }
}

/// `(time, value)` samples for `key`, sorted by time.
pub fn points(trace: &Trace, key: &PlotKey) -> Vec<(i64, i64)> {
    let (target, other) = (key.target.as_str(), key.other.as_str());
    let task_segs = || -> Vec<Segment> {
        segments_by_merge_key(&trace.segments, &trace.symbols)
            .into_iter()
            .find(|(mk, _)| mk == target)
            .map(|(_, segs)| segs.into_iter().cloned().collect())
            .unwrap_or_default()
    };
    let pair = || {
        let mut migs: Vec<_> = trace
            .migrations
            .iter()
            .filter(|m| &*m.from_core == target && &*m.to_core == other)
            .collect();
        migs.sort_by_key(|m| m.ns);
        migs
    };
    let gaps = |times: Vec<i64>| -> Vec<(i64, i64)> {
        times
            .windows(2)
            .map(|w| (w[1], w[1] - w[0]))
            .filter(|&(_, g)| g > 0)
            .collect()
    };
    let mut pts = match key.metric {
        PlotMetric::TickInterval => trace
            .tick_sti_times
            .windows(2)
            .map(|w| (w[1], w[1] - w[0]))
            .collect(),
        PlotMetric::Execution => {
            let segs = task_segs();
            execution_points(&trace.without_cut_slices(&segs))
        }
        PlotMetric::Blocking => blocking_points(&trace.without_cut_slices(&task_segs())),
        PlotMetric::InterArrival => inter_arrival_points(&task_segs()),
        PlotMetric::Response => response_points(&task_segs()),
        PlotMetric::Dispatch => dispatch_latency_points_by_task(trace)
            .remove(target)
            .unwrap_or_default(),
        PlotMetric::Activation => activation_latency_points_by_task(trace)
            .remove(target)
            .unwrap_or_default(),
        PlotMetric::ReadyGap => ready_gap_points_by_task(trace)
            .remove(target)
            .unwrap_or_default(),
        PlotMetric::SwitchOverhead => switch_overhead_points(trace, target),
        PlotMetric::MigrationDwell => task_segs()
            .iter()
            .filter(|s| s.end > s.start)
            .map(|s| (s.start, s.end - s.start))
            .collect(),
        PlotMetric::MigrationRate => {
            let mut times: Vec<i64> = trace
                .migrations_by_mk
                .get(target)
                .map_or_else(Vec::new, |m| m.iter().map(|m| m.ns).collect());
            times.sort_unstable();
            gaps(times)
        }
        PlotMetric::MigrationGap => trace
            .migrations_by_mk
            .get(target)
            .map_or_else(Vec::new, |m| {
                m.iter()
                    .filter(|m| m.gap_ns > 0)
                    .map(|m| (m.ns, m.gap_ns))
                    .collect()
            }),
        PlotMetric::PairGap => pair()
            .into_iter()
            .filter(|m| m.gap_ns > 0)
            .map(|m| (m.ns, m.gap_ns))
            .collect(),
        PlotMetric::PairRate => gaps(pair().into_iter().map(|m| m.ns).collect()),
        PlotMetric::IdleFragment => trace.core_segs.get(target).map_or_else(Vec::new, |segs| {
            segs.iter()
                .filter(|s| {
                    s.end > s.start && is_idle_task_name(&parse_task_name(trace.seg_task(s)).2)
                })
                .map(|s| (s.start, s.end - s.start))
                .collect()
        }),
        PlotMetric::CoreBusy => core_utilization_over_time(trace, DEFAULT_CORE_TIME_BINS)
            .bins
            .iter()
            .filter_map(|b| {
                let c = b.cells.iter().find(|c| c.core == target)?;
                Some((b.start_ns, (c.pct * 10.0).round() as i64))
            })
            .collect(),
        PlotMetric::Preemption => preemption_chain_points(trace, target, other),
        PlotMetric::Priority => {
            trace
                .priority_episodes_by_mk
                .get(target)
                .map_or_else(Vec::new, |eps| {
                    eps.iter()
                        .map(|e| (e.stop_ns, e.stop_ns - e.start_ns))
                        .collect()
                })
        }
        PlotMetric::SyncHold => sync_hold_points(trace, target),
        PlotMetric::MutexWait => mutex_wait_points(trace, target, other),
        PlotMetric::Interval => {
            trace
                .sti
                .instances_by_id
                .get(target)
                .map_or_else(Vec::new, |insts| {
                    insts
                        .iter()
                        .map(|i| (i.stop_ns, i.stop_ns - i.start_ns))
                        .collect()
                })
        }
        PlotMetric::TagValue => {
            trace
                .sti
                .tag_samples_by_channel
                .get(target)
                .map_or_else(Vec::new, |samples| {
                    samples
                        .iter()
                        .map(|s| (s.time_ns, s.raw_uint32 as i64))
                        .collect()
                })
        }
        PlotMetric::TagInterval => gaps(
            trace
                .sti
                .tag_samples_by_channel
                .get(target)
                .map_or_else(Vec::new, |s| s.iter().map(|s| s.time_ns).collect()),
        ),
    };
    pts.sort_by_key(|&(t, _)| t);
    pts
}

/// One task's `(metric, points)` for each [`PlotMetric::TASK`] metric.
pub type TaskPoints = Vec<(PlotMetric, Vec<(i64, i64)>)>;

/// [`points`] for every task × [`PlotMetric::TASK`] metric, in
/// `segments_by_merge_key` order, sharing the whole-trace passes so a
/// full sweep stays linear in the trace.
pub fn task_family_points(trace: &Trace) -> Vec<(String, TaskPoints)> {
    let mut dispatch = dispatch_latency_points_by_task(trace);
    let mut activation = activation_latency_points_by_task(trace);
    let mut ready = ready_gap_points_by_task(trace);
    segments_by_merge_key(&trace.segments, &trace.symbols)
        .into_iter()
        .map(|(mk, segs)| {
            let segs: Vec<Segment> = segs.into_iter().cloned().collect();
            let kept = trace.without_cut_slices(&segs);
            let mut by_metric = vec![
                (PlotMetric::Execution, execution_points(&kept)),
                (PlotMetric::Blocking, blocking_points(&kept)),
                (PlotMetric::InterArrival, inter_arrival_points(&segs)),
                (PlotMetric::Response, response_points(&segs)),
                (
                    PlotMetric::Dispatch,
                    dispatch.remove(&mk).unwrap_or_default(),
                ),
                (
                    PlotMetric::Activation,
                    activation.remove(&mk).unwrap_or_default(),
                ),
                (PlotMetric::ReadyGap, ready.remove(&mk).unwrap_or_default()),
            ];
            for (_, pts) in &mut by_metric {
                pts.sort_by_key(|&(t, _)| t);
            }
            (mk, by_metric)
        })
        .collect()
}

/// The sample at quantile `p` of the values (the Statistics tables'
/// nearest-rank formula), so a percentile cell can jump to the event
/// behind it. Port of `_find_percentile_*_segment`.
pub fn sample_at_percentile(points: &[(i64, i64)], p: f64) -> Option<(i64, i64)> {
    let mut by_value = points.to_vec();
    by_value.sort_by_key(|&(_, v)| v);
    by_value
        .get(crate::percentile_index(by_value.len(), p))
        .copied()
}

/// The same summary the Statistics tables show for these samples.
pub fn summary(points: &[(i64, i64)], metric: PlotMetric) -> Option<MetricSummary> {
    let values: Vec<i64> = points.iter().map(|&(_, v)| v).collect();
    summarize_duration_samples(&values, metric.quality())
}

/// `bins` equal-width buckets over `[min, max]` of the values: the range
/// and each bucket's count. `None` without samples.
pub fn histogram(points: &[(i64, i64)], bins: usize) -> Option<(i64, i64, Vec<usize>)> {
    let lo = points.iter().map(|&(_, v)| v).min()?;
    let hi = points.iter().map(|&(_, v)| v).max()?;
    let bins = bins.max(1);
    let mut counts = vec![0usize; bins];
    let width = (hi - lo).max(1) as f64;
    for &(_, v) in points {
        let i = (((v - lo) as f64 / width) * bins as f64) as usize;
        counts[i.min(bins - 1)] += 1;
    }
    Some((lo, hi, counts))
}

/// Empirical CDF: sorted values with the fraction of samples at or below.
pub fn cdf(points: &[(i64, i64)]) -> Vec<(i64, f64)> {
    let mut values: Vec<i64> = points.iter().map(|&(_, v)| v).collect();
    values.sort_unstable();
    let n = values.len() as f64;
    values
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, (i + 1) as f64 / n))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::{execution_time_by_task, inter_arrival_time_by_task};

    fn metric_points(t: &Trace, mk: &str, m: PlotMetric) -> Vec<(i64, i64)> {
        points(t, &PlotKey::task(t, mk, m))
    }

    fn trace() -> Trace {
        Trace::from_text(
            "100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,A,0,preempt,\n\
             300,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n\
             700,Core_0,0,T,A,0,resume,\n710,Core_0,0,T,A,0,preempt,\n",
        )
    }

    #[test]
    fn plot_points_carry_times_and_agree_with_the_statistics_tables() {
        let t = trace();
        let mk = t.tasks[0].clone();
        let exec = metric_points(&t, &mk, PlotMetric::Execution);
        assert_eq!(exec, [(100, 50), (300, 100), (700, 10)]);
        let inter = metric_points(&t, &mk, PlotMetric::InterArrival);
        assert_eq!(inter, [(300, 200), (700, 400)]);
        let block = metric_points(&t, &mk, PlotMetric::Blocking);
        assert_eq!(block, [(300, 150), (700, 300)]);
        assert_eq!(
            summary(&exec, PlotMetric::Execution),
            execution_time_by_task(&t).get(&mk).cloned()
        );
        assert_eq!(
            summary(&inter, PlotMetric::InterArrival),
            inter_arrival_time_by_task(&t).get(&mk).cloned()
        );
        assert!(metric_points(&t, "nope", PlotMetric::Execution).is_empty());
    }

    #[test]
    fn migration_pair_and_idle_plots_come_from_the_trace_indexes() {
        let t = Trace::from_text(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             300,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n\
             500,Core_0,0,T,A,0,resume,\n600,Core_0,0,T,A,0,preempt,\n\
             200,Core_0,0,T,IDLE,0,resume,\n500,Core_0,0,T,IDLE,0,preempt,\n",
        );
        let mk = t.tasks.iter().find(|m| m.contains('A')).unwrap().clone();
        let key = |m| PlotKey::new(m, &mk, "", "A");
        assert_eq!(
            points(&t, &key(PlotMetric::MigrationDwell)),
            [(100, 100), (300, 100), (500, 100)]
        );
        let migs: Vec<i64> = t.migrations_by_mk[&mk].iter().map(|m| m.ns).collect();
        assert_eq!(migs.len(), 2);
        assert_eq!(
            points(&t, &key(PlotMetric::MigrationRate)),
            [(migs[1], migs[1] - migs[0])]
        );
        let pair = PlotKey::new(PlotMetric::PairGap, "Core_0", "Core_1", "Core_0");
        assert!(points(&t, &pair).iter().all(|&(_, g)| g > 0));
        assert!(points(&t, &pair.with_metric(PlotMetric::PairRate)).is_empty());
        let idle = PlotKey::new(PlotMetric::IdleFragment, "Core_0", "", "Core_0");
        assert_eq!(points(&t, &idle), [(200, 300)]);
        let busy = points(&t, &idle.with_metric(PlotMetric::CoreBusy));
        assert!(!busy.is_empty() && busy.iter().all(|&(_, v)| (0..=1000).contains(&v)));
        assert_eq!(PlotMetric::CoreBusy.format_value(625, "ns"), "62.5%");
        assert_eq!(pair.title(), "Core_0 → Core_1 — Post-migration gap");
        assert!(!PlotMetric::TagValue.is_duration());
    }

    #[test]
    fn task_family_sweep_matches_single_plots() {
        let t = Trace::from_text(include_str!("../../../tests/traces/smp_basic.btf"));
        let family = task_family_points(&t);
        assert!(!family.is_empty());
        let mut non_empty = [0usize; 7];
        for (mk, metrics) in &family {
            assert_eq!(metrics.len(), PlotMetric::TASK.len());
            for (i, (metric, pts)) in metrics.iter().enumerate() {
                assert_eq!(*metric, PlotMetric::TASK[i]);
                assert_eq!(pts, &metric_points(&t, mk, *metric), "{mk} {metric:?}");
                non_empty[i] += usize::from(!pts.is_empty());
            }
        }
        assert!(non_empty.iter().all(|&n| n > 0), "{non_empty:?}");
        let core = &t.core_names[0];
        let sw = points(
            &t,
            &PlotKey::new(PlotMetric::SwitchOverhead, core, "", core),
        );
        assert_eq!(sw.len(), t.core_segs[core].len() - 1);
        assert_eq!(PlotMetric::Dispatch.family(), &PlotMetric::TASK);
        assert_eq!(PlotMetric::SwitchOverhead.family(), &PlotMetric::CORE);
    }

    #[test]
    fn histogram_and_cdf_bin_every_sample() {
        let pts = [(0, 10), (1, 20), (2, 20), (3, 50)];
        let (lo, hi, counts) = histogram(&pts, 4).unwrap();
        assert_eq!((lo, hi), (10, 50));
        assert_eq!(counts, [1, 2, 0, 1]);
        assert_eq!(counts.iter().sum::<usize>(), pts.len());
        assert!(histogram(&[], 4).is_none());
        assert_eq!(sample_at_percentile(&pts, 0.5), Some((1, 20)));
        assert_eq!(sample_at_percentile(&pts, 0.99), Some((3, 50)));
        assert_eq!(sample_at_percentile(&[], 0.5), None);
        let c = cdf(&pts);
        assert_eq!(c.first(), Some(&(10, 0.25)));
        assert_eq!(c.last(), Some(&(50, 1.0)));
    }
}
