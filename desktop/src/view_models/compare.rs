//! Trace Compare dialog tables (TODO §17): a [`TraceComparison`] reshaped
//! into rows of display text. Every number and status comes from
//! `btf_analysis::compare`; values are formatted as in the HTML report.

use btf_analysis::compare::{
    Kind, Matched, Metric, Pair, Polarity, Status, TaskRow, TraceComparison,
};
use btf_analysis::migration::core_short_name;
use btf_report::compare::{format_cell, format_change, format_delta};

/// One table row; `status` colours it (Unchanged: no colour).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub cells: Vec<String>,
    pub status: Status,
    /// Baseline and candidate bar lengths (0…1 of the table's largest
    /// value), for tables drawn with paired bars.
    pub bars: Option<(f64, f64)>,
}

impl Row {
    fn new(cells: Vec<String>, status: Status) -> Self {
        Row {
            cells,
            status,
            bars: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub headers: Vec<&'static str>,
    pub rows: Vec<Row>,
}

/// One page of the dialog's left rail.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub group: &'static str,
    pub title: &'static str,
    pub table: Table,
}

fn status_text(st: Status) -> String {
    match st {
        Status::Unchanged => String::new(),
        other => other.label().to_string(),
    }
}

/// The significant changes, largest relative change first (the order
/// `compare_traces` gives them). Row `i` is `c.changes[i]`.
pub fn changes(c: &TraceComparison) -> Table {
    Table {
        headers: vec![
            "Metric",
            "Task",
            "Baseline A",
            "Candidate B",
            "Δ = A − B",
            "Status",
        ],
        rows: c
            .changes
            .iter()
            .map(|x| {
                let m = &x.metric;
                Row::new(
                    vec![
                        m.label.clone(),
                        x.task.clone().unwrap_or_default(),
                        format_cell(m.kind, m.baseline),
                        format_cell(m.kind, m.candidate),
                        format_change(m.kind, m),
                        status_text(x.status),
                    ],
                    x.status,
                )
            })
            .collect(),
    }
}

/// Every trace-wide metric; a status only where the change is significant.
pub fn summary(c: &TraceComparison) -> Table {
    Table {
        headers: vec!["Metric", "Baseline A", "Candidate B", "Δ = A − B", "Status"],
        rows: c
            .summary
            .iter()
            .map(|m| {
                let st = if m.is_significant() {
                    m.status()
                } else {
                    Status::Unchanged
                };
                Row::new(
                    vec![
                        m.label.clone(),
                        format_cell(m.kind, m.baseline),
                        format_cell(m.kind, m.candidate),
                        m.delta()
                            .map_or("—".to_string(), |d| format_delta(m.kind, d)),
                        status_text(st),
                    ],
                    st,
                )
            })
            .collect(),
    }
}

/// Tasks side by side, coloured by their worst significant change
/// (a regression outranks an improvement).
pub fn tasks(c: &TraceComparison) -> Table {
    let worst = |name: &str| {
        let mine = || c.changes.iter().filter(|x| x.task.as_deref() == Some(name));
        if mine().any(|x| x.status == Status::Regressed) {
            Status::Regressed
        } else if mine().any(|x| x.status == Status::Improved) {
            Status::Improved
        } else if mine().any(|x| x.status == Status::Changed) {
            Status::Changed
        } else {
            Status::Unchanged
        }
    };
    let ks = |k: Option<f64>| k.map_or("—".to_string(), |k| format!("{k:.2}"));
    Table {
        headers: vec![
            "Task",
            "Match",
            "CPU A",
            "CPU B",
            "Exec max A",
            "Exec max B",
            "Resp. p99 A",
            "Resp. p99 B",
            "Migrations A",
            "Migrations B",
            "Shape KS",
        ],
        rows: c
            .tasks
            .iter()
            .map(|r| {
                let name = match &r.candidate_name {
                    Some(n) => format!("{} ↔ {n}", r.name),
                    None => r.name.clone(),
                };
                let matched = match r.matched {
                    Matched::Exact => "both",
                    Matched::ByName => "by name",
                    Matched::BaselineOnly => "A only",
                    Matched::CandidateOnly => "B only",
                };
                Row::new(
                    vec![
                        name,
                        matched.to_string(),
                        format_cell(Kind::Percent, r.cpu_pct.baseline),
                        format_cell(Kind::Percent, r.cpu_pct.candidate),
                        format_cell(Kind::Time, r.exec_max_ns.baseline),
                        format_cell(Kind::Time, r.exec_max_ns.candidate),
                        format_cell(Kind::Time, r.response_p99_ns.baseline),
                        format_cell(Kind::Time, r.response_p99_ns.candidate),
                        format_cell(Kind::Count, r.migrations.baseline),
                        format_cell(Kind::Count, r.migrations.candidate),
                        ks(r.exec_shape_ks),
                    ],
                    worst(&r.name),
                )
            })
            .collect(),
    }
}

/// Per-core utilization; a significant shift (either way) is "Changed".
pub fn cores(c: &TraceComparison) -> Table {
    Table {
        headers: vec!["Core", "Utilization A", "Utilization B", "Δ = A − B"],
        rows: c
            .cores
            .iter()
            .map(|r| {
                let m = Metric {
                    id: format!("core/{}/utilization", r.core),
                    section: "cores",
                    label: r.core.clone(),
                    kind: Kind::Percent,
                    polarity: Polarity::Neutral,
                    baseline: r.utilization_pct.baseline,
                    candidate: r.utilization_pct.candidate,
                };
                let mut row = Row::new(
                    vec![
                        r.core.clone(),
                        format_cell(Kind::Percent, m.baseline),
                        format_cell(Kind::Percent, m.candidate),
                        m.delta()
                            .map_or("—".to_string(), |d| format_delta(Kind::Percent, d)),
                    ],
                    if m.is_significant() {
                        m.status()
                    } else {
                        Status::Unchanged
                    },
                );
                row.bars = Some((
                    m.baseline.unwrap_or(0.0) / 100.0,
                    m.candidate.unwrap_or(0.0) / 100.0,
                ));
                row
            })
            .collect(),
    }
}

/// Migrations per directed core path (V1 corridors), largest change first,
/// with paired bars scaled to the busiest path.
pub fn core_paths(c: &TraceComparison) -> Table {
    let max = c
        .core_paths
        .iter()
        .flat_map(|r| [r.migrations.baseline, r.migrations.candidate])
        .flatten()
        .fold(0.0f64, f64::max);
    Table {
        headers: vec!["Core path", "Migr A", "Migr B", "Δ = A − B", "Status"],
        rows: c
            .core_paths
            .iter()
            .map(|r| {
                let st = pair_status(Kind::Count, r.migrations, Polarity::LowerIsBetter);
                let mut row = Row::new(
                    vec![
                        format!("{} → {}", core_short_name(&r.from), core_short_name(&r.to)),
                        format_cell(Kind::Count, r.migrations.baseline),
                        format_cell(Kind::Count, r.migrations.candidate),
                        delta_cell(Kind::Count, r.migrations),
                        status_text(st),
                    ],
                    st,
                );
                if max > 0.0 {
                    row.bars = Some((
                        r.migrations.baseline.unwrap_or(0.0) / max,
                        r.migrations.candidate.unwrap_or(0.0) / max,
                    ));
                }
                row
            })
            .collect(),
    }
}

fn display_name(r: &TaskRow) -> String {
    match &r.candidate_name {
        Some(n) => format!("{} ↔ {n}", r.name),
        None => r.name.clone(),
    }
}

/// The status of `pair` as a lower-is-better metric of `kind`, when the
/// difference is significant.
fn pair_status(kind: Kind, pair: Pair<f64>, polarity: Polarity) -> Status {
    let m = Metric {
        id: String::new(),
        section: "",
        label: String::new(),
        kind,
        polarity,
        baseline: pair.baseline,
        candidate: pair.candidate,
    };
    if m.is_significant() {
        m.status()
    } else {
        Status::Unchanged
    }
}

fn delta_cell(kind: Kind, pair: Pair<f64>) -> String {
    match (pair.baseline, pair.candidate) {
        (Some(a), Some(b)) => format_delta(kind, a - b),
        _ => "—".to_string(),
    }
}

/// A per-task page: one row per task that has `key` on either side,
/// largest `|Δ key|` first (a task on one side only ranks by its value),
/// with paired bars of `key` scaled to the page's largest value.
fn task_page(
    c: &TraceComparison,
    headers: Vec<&'static str>,
    key: impl Fn(&TaskRow) -> Pair<f64>,
    kind: Kind,
    polarity: Polarity,
    cells: impl Fn(&TaskRow) -> Vec<String>,
) -> Table {
    let mut rows: Vec<(&TaskRow, f64)> = c
        .tasks
        .iter()
        .filter(|r| {
            let p = key(r);
            p.baseline.is_some_and(|v| v != 0.0) || p.candidate.is_some_and(|v| v != 0.0)
        })
        .map(|r| {
            let p = key(r);
            let rank = match (p.baseline, p.candidate) {
                (Some(a), Some(b)) => (a - b).abs(),
                (a, b) => a.or(b).unwrap_or(0.0).abs(),
            };
            (r, rank)
        })
        .collect();
    rows.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.name.cmp(&y.0.name)));
    let max = rows
        .iter()
        .flat_map(|(r, _)| [key(r).baseline, key(r).candidate])
        .flatten()
        .fold(0.0f64, |m, v| m.max(v.abs()));
    Table {
        headers,
        rows: rows
            .into_iter()
            .map(|(r, _)| {
                let p = key(r);
                let scale = |v: Option<f64>| {
                    if max > 0.0 {
                        v.unwrap_or(0.0).abs() / max
                    } else {
                        0.0
                    }
                };
                let mut row = Row::new(cells(r), pair_status(kind, p, polarity));
                row.bars = Some((scale(p.baseline), scale(p.candidate)));
                row
            })
            .collect(),
    }
}

fn ks_cell(k: Option<f64>) -> String {
    k.map_or("—".to_string(), |k| format!("{k:.2}"))
}

/// V1's "Top Tasks": CPU share on each side, largest change first.
pub fn top_tasks(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec!["Task", "CPU A", "CPU B", "Δ = A − B"],
        |r| r.cpu_pct,
        Percent,
        Polarity::Neutral,
        |r| {
            vec![
                display_name(r),
                format_cell(Percent, r.cpu_pct.baseline),
                format_cell(Percent, r.cpu_pct.candidate),
                delta_cell(Percent, r.cpu_pct),
            ]
        },
    )
}

/// Execution slices per task, ranked by the change in the longest slice.
pub fn execution(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec![
            "Task", "Runs A", "Runs B", "Avg A", "Avg B", "Max A", "Max B", "Δ max", "Shape KS",
        ],
        |r| r.exec_max_ns,
        Time,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Count, r.runs.baseline),
                format_cell(Count, r.runs.candidate),
                format_cell(Time, r.exec_avg_ns.baseline),
                format_cell(Time, r.exec_avg_ns.candidate),
                format_cell(Time, r.exec_max_ns.baseline),
                format_cell(Time, r.exec_max_ns.candidate),
                delta_cell(Time, r.exec_max_ns),
                ks_cell(r.exec_shape_ks),
            ]
        },
    )
}

/// Off-CPU gaps per task, ranked by the change in the average gap.
pub fn blocking(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec![
            "Task", "Gaps A", "Gaps B", "Avg A", "Avg B", "Max A", "Max B", "Δ avg", "Shape KS",
        ],
        |r| r.blocking_avg_ns,
        Time,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Count, r.blocking_gaps.baseline),
                format_cell(Count, r.blocking_gaps.candidate),
                format_cell(Time, r.blocking_avg_ns.baseline),
                format_cell(Time, r.blocking_avg_ns.candidate),
                format_cell(Time, r.blocking_max_ns.baseline),
                format_cell(Time, r.blocking_max_ns.candidate),
                delta_cell(Time, r.blocking_avg_ns),
                ks_cell(r.blocking_shape_ks),
            ]
        },
    )
}

/// Time between consecutive activations, ranked by the change in the
/// average.
pub fn inter_arrival(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec![
            "Task", "Runs A", "Runs B", "Avg A", "Avg B", "Max A", "Max B", "Δ avg",
        ],
        |r| r.inter_arrival_avg_ns,
        Time,
        Polarity::Neutral,
        |r| {
            vec![
                display_name(r),
                format_cell(Count, r.runs.baseline),
                format_cell(Count, r.runs.candidate),
                format_cell(Time, r.inter_arrival_avg_ns.baseline),
                format_cell(Time, r.inter_arrival_avg_ns.candidate),
                format_cell(Time, r.inter_arrival_max_ns.baseline),
                format_cell(Time, r.inter_arrival_max_ns.candidate),
                delta_cell(Time, r.inter_arrival_avg_ns),
            ]
        },
    )
}

/// Response time p99 per task.
pub fn response(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec!["Task", "P99 A", "P99 B", "Δ = A − B"],
        |r| r.response_p99_ns,
        Time,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Time, r.response_p99_ns.baseline),
                format_cell(Time, r.response_p99_ns.candidate),
                delta_cell(Time, r.response_p99_ns),
            ]
        },
    )
}

/// How often each task was preempted, and for how long in total.
pub fn preemption(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec!["Victim", "Count A", "Count B", "Δ", "Total A", "Total B"],
        |r| r.preemptions,
        Count,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Count, r.preemptions.baseline),
                format_cell(Count, r.preemptions.candidate),
                delta_cell(Count, r.preemptions),
                format_cell(Time, r.preemption_total_ns.baseline),
                format_cell(Time, r.preemption_total_ns.candidate),
            ]
        },
    )
}

/// Total mutex wait per waiting task.
pub fn mutex(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec!["Task", "Total A", "Total B", "Δ = A − B"],
        |r| r.mutex_wait_ns,
        Time,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Time, r.mutex_wait_ns.baseline),
                format_cell(Time, r.mutex_wait_ns.candidate),
                delta_cell(Time, r.mutex_wait_ns),
            ]
        },
    )
}

/// Core migrations per task, ranked by the change in count.
pub fn migrations(c: &TraceComparison) -> Table {
    use Kind::*;
    task_page(
        c,
        vec![
            "Task", "Migr A", "Migr B", "Δ", "Rate A", "Rate B", "Dwell A", "Dwell B", "Ping A",
            "Ping B", "Cores A", "Cores B",
        ],
        |r| r.migrations,
        Count,
        Polarity::LowerIsBetter,
        |r| {
            vec![
                display_name(r),
                format_cell(Count, r.migrations.baseline),
                format_cell(Count, r.migrations.candidate),
                delta_cell(Count, r.migrations),
                format_cell(Rate, r.migration_rate_per_s.baseline),
                format_cell(Rate, r.migration_rate_per_s.candidate),
                format_cell(Time, r.migration_dwell_avg_ns.baseline),
                format_cell(Time, r.migration_dwell_avg_ns.candidate),
                format_cell(Count, r.ping_pongs.baseline),
                format_cell(Count, r.ping_pongs.candidate),
                format_cell(Count, r.cores_used.baseline),
                format_cell(Count, r.cores_used.candidate),
            ]
        },
    )
}

/// The trace-wide metrics of one summary section.
fn summary_section(c: &TraceComparison, section: &str) -> Table {
    let mut t = summary(c);
    let keep: Vec<bool> = c.summary.iter().map(|m| m.section == section).collect();
    let mut i = 0;
    t.rows.retain(|_| {
        i += 1;
        keep[i - 1]
    });
    t
}

/// Every page of the dialog, in V1's rail order. Page 0 is the list of
/// significant changes, whose rows map to `c.changes`.
pub fn pages(c: &TraceComparison) -> Vec<Page> {
    let page = |group, title, table| Page {
        group,
        title,
        table,
    };
    vec![
        page("Overview", "Changes", changes(c)),
        page("Overview", "Summary", summary(c)),
        page("Overview", "All tasks", tasks(c)),
        page("CPU & Cores", "Top Tasks", top_tasks(c)),
        page("CPU & Cores", "Core Utilization", cores(c)),
        page("CPU & Cores", "Core Migrations", migrations(c)),
        page("CPU & Cores", "Core Paths", core_paths(c)),
        page("Timing", "Execution", execution(c)),
        page("Timing", "Blocking", blocking(c)),
        page("Timing", "Inter-Arrival", inter_arrival(c)),
        page("Timing", "Response", response(c)),
        page("Contention", "Preemption", preemption(c)),
        page("Contention", "Sync", summary_section(c, "Sync")),
        page("Contention", "Mutex", mutex(c)),
    ]
}

/// The headline: verdict, counts, and how much was left out.
pub fn verdict_line(c: &TraceComparison) -> String {
    format!(
        "{} — {} regression(s), {} improvement(s) above threshold; {} small change(s) omitted",
        c.verdict.label(),
        c.regressions().count(),
        c.improvements().count(),
        c.small_omitted
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_core::trace::Trace;

    const A: &str = "#timeScale ns\n\
        0,Core_0,0,C,Core_0,0,set_frequency,100\n\
        0,Core_0,0,T,Fast[1],0,preempt,create pri:2\n\
        0,Core_0,0,T,Slow[2],0,preempt,create pri:1\n\
        100,Core_0,0,T,Fast[1],0,resume,\n\
        200,Core_0,0,T,Fast[1],0,preempt,\n\
        300,Core_0,0,T,Slow[2],0,resume,\n\
        400,Core_0,0,T,Slow[2],0,preempt,\n\
        1000,Core_0,0,T,Fast[1],0,resume,\n\
        1100,Core_0,0,T,Fast[1],0,preempt,\n";

    #[test]
    fn tables_line_up_with_the_comparison() {
        let a = Trace::from_text(A);
        let slower = A.replace(
            "200,Core_0,0,T,Fast[1],0,preempt",
            "290,Core_0,0,T,Fast[1],0,preempt",
        );
        let b = Trace::from_text(&slower);
        let c = btf_analysis::compare::compare_traces(&a, &b, "a.btf", "b.btf");

        let ch = changes(&c);
        assert_eq!(ch.rows.len(), c.changes.len());
        for (row, x) in ch.rows.iter().zip(&c.changes) {
            assert_eq!(row.cells.len(), ch.headers.len());
            assert_eq!(row.status, x.status);
            assert_eq!(row.cells[0], x.metric.label);
        }
        assert!(
            ch.rows
                .iter()
                .any(|r| r.cells[1] == "Fast[1]" && r.status == Status::Regressed),
            "a longer Fast run is a regression: {ch:?}"
        );

        let t = tasks(&c);
        let fast = t.rows.iter().find(|r| r.cells[0] == "Fast[1]").unwrap();
        assert_eq!(
            (fast.cells[1].as_str(), fast.status),
            ("both", Status::Regressed)
        );
        assert!(t.rows.iter().all(|r| r.cells.len() == t.headers.len()));

        let s = summary(&c);
        assert_eq!(s.rows.len(), c.summary.len());
        assert!(s
            .rows
            .iter()
            .all(|r| r.status == Status::Unchanged || !r.cells[4].is_empty()));
        assert_eq!(cores(&c).rows.len(), c.cores.len());
        assert!(verdict_line(&c).starts_with(c.verdict.label()));

        let all = pages(&c);
        assert_eq!(all[0].table, ch, "page 0 rows map to c.changes");
        for p in &all {
            assert!(
                p.table
                    .rows
                    .iter()
                    .all(|r| r.cells.len() == p.table.headers.len()),
                "{}",
                p.title
            );
        }
        let exec = &all.iter().find(|p| p.title == "Execution").unwrap().table;
        assert_eq!(exec.rows[0].cells[0], "Fast[1]", "largest Δ max first");
        assert_eq!(exec.rows[0].status, Status::Regressed);
        let (a, b) = exec.rows[0].bars.unwrap();
        assert!(
            a < b && (b - 1.0).abs() < 1e-9,
            "bars scale to the largest value"
        );
        let sync = &all.iter().find(|p| p.title == "Sync").unwrap().table;
        assert!(sync.rows.iter().all(|r| c
            .summary
            .iter()
            .any(|m| m.section == "Sync" && m.label == r.cells[0])));
    }

    #[test]
    fn core_paths_compare_migrations_per_direction() {
        let one = "#timeScale ns\n\
            0,Core_0,0,T,A,0,resume,\n100,Core_0,0,T,A,0,preempt,\n\
            150,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n";
        let more = format!(
            "{one}250,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n\
             350,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n"
        );
        let (a, b) = (Trace::from_text(one), Trace::from_text(&more));
        let c = btf_analysis::compare::compare_traces(&a, &b, "a", "b");
        let t = core_paths(&c);
        let cells: Vec<Vec<&str>> = t
            .rows
            .iter()
            .map(|r| r.cells[..3].iter().map(String::as_str).collect())
            .collect();
        assert_eq!(cells, [["c0 → c1", "1", "2"], ["c1 → c0", "0", "1"]]);
        assert_eq!(t.rows[0].bars, Some((0.5, 1.0)));
        assert!(pages(&c).iter().any(|p| p.title == "Core Paths"));
    }
}
