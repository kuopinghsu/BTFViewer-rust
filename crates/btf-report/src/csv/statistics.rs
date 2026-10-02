//! `report --format csv`: every Statistics table, in V1's order, headers
//! and cell formats. Port of `write_statistics_csv_report` (whole trace,
//! no filters, no deadlines configured). Cells go through V1's
//! `_SafeCsvWriter`: formula guard on strings, minimal quoting, UTF-8 BOM,
//! CRLF records.

use btf_analysis::application_events::{interval_stats_rows, tag_stats_rows, task_lifecycle_rows};
use btf_analysis::explore::{waiter_owner_matrix, Explore};
use btf_analysis::findings::{analysis_findings, load_balance_metrics, NO_FINDINGS_UNDER_RULES};
use btf_analysis::scheduling::{
    concurrent_core_active_rows, core_pair_rows, core_utilization, core_utilization_over_time,
    preemption_chain_rows, preemption_matrix_rows, priority_stats_rows, sched_load_over_time,
    switch_reason_rows, task_core_affinity, task_core_matrix, task_cpu, task_migration_rows,
    web_time_or_dash, DEFAULT_CORE_TIME_BINS,
};
use btf_analysis::synchronization::{
    mutex_blocking_rows, mutex_waits, queue_sem_level_rows, sync_object_stats_rows,
    SyncObjectStatsRow, SyncObjectStatus,
};
use btf_analysis::timing::{
    activation_latency_rows, blocking_rows, core_time_breakdown, dispatch_latency_rows,
    exec_slice_rows, idle_analysis, inter_arrival_rows, pooled_timing_samples, ready_gap_rows,
    resolution_note, summarize_samples, switch_overhead_by_core, tick_health_report,
    DeadlineBudgetAnalysis, TickHealth,
};
use btf_core::format::task_name::task_display_name;
use btf_core::format::time::format_time;
use btf_core::numeric::round_half_to_even;
use btf_core::trace::{Scope, Trace};

use super::CsvCell;

impl From<&str> for CsvCell {
    fn from(s: &str) -> CsvCell {
        CsvCell::Str(s.to_string())
    }
}

impl From<String> for CsvCell {
    fn from(s: String) -> CsvCell {
        CsvCell::Str(s)
    }
}

impl From<&String> for CsvCell {
    fn from(s: &String) -> CsvCell {
        CsvCell::Str(s.clone())
    }
}

impl From<i64> for CsvCell {
    fn from(n: i64) -> CsvCell {
        CsvCell::Int(n)
    }
}

impl From<usize> for CsvCell {
    fn from(n: usize) -> CsvCell {
        CsvCell::Int(n as i64)
    }
}

/// `_csv_sanitize_cell` + `csv.writer` minimal quoting.
fn cell(c: &CsvCell) -> String {
    let s = match c {
        CsvCell::Str(s) if s.starts_with(['=', '+', '-', '@', '\t', '\r']) => format!("'{s}"),
        CsvCell::Str(s) => s.clone(),
        CsvCell::Int(n) => n.to_string(),
    };
    if s.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

/// V1's `_us`: `µs` → `us`, then drop zero fraction padding
/// (`945.000 us` → `945 us`, `3.290 ms` → `3.29 ms`).
fn us(v: &str) -> String {
    let s = v.replace(['µ', 'μ'], "u");
    let Some((num, unit)) = s.split_once(char::is_whitespace) else {
        return s;
    };
    let unit = unit.trim_start();
    let Some((int, frac)) = num.split_once('.') else {
        return s;
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let int_ok = digits(int.strip_prefix('-').unwrap_or(int));
    if !int_ok || !digits(frac) || !matches!(unit, "us" | "ns" | "ms" | "s") {
        return s;
    }
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{int} {unit}")
    } else {
        format!("{int}.{frac} {unit}")
    }
}

/// V1's `_fmt_rate_per_s`.
fn rate_per_s(rate: f64) -> String {
    if rate.abs() < 0.005 {
        "0/s".into()
    } else {
        format!("{rate:.2}/s")
    }
}

/// Python's `f"{v:g}"` (six significant digits).
fn py_g(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let exp = v.abs().log10().floor() as i32;
    let strip = |t: String| {
        if t.contains('.') {
            t.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            t
        }
    };
    if (-4..6).contains(&exp) {
        strip(format!("{v:.*}", (5 - exp).max(0) as usize))
    } else {
        let m = strip(format!("{:.5}", v / 10f64.powi(exp)));
        format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// V1's `_format_tag_value`.
fn tag_value(v: f64) -> String {
    if v.fract() == 0.0 && v.is_finite() {
        crate::csv::group_digits(v as i64)
    } else {
        py_g(v)
    }
}

struct Writer {
    lines: Vec<String>,
    scale: String,
}

impl Writer {
    fn row<I: Into<CsvCell>>(&mut self, cells: impl IntoIterator<Item = I>) {
        let cells: Vec<String> = cells.into_iter().map(|c| cell(&c.into())).collect();
        self.lines.push(cells.join(","));
    }

    fn cells(&mut self, cells: Vec<CsvCell>) {
        self.lines
            .push(cells.iter().map(cell).collect::<Vec<_>>().join(","));
    }

    fn blank(&mut self) {
        self.lines.push(String::new());
    }

    fn title(&mut self, title: &str) {
        self.blank();
        self.row([title]);
    }

    /// An empty-table placeholder followed by `blanks` empty cells.
    fn none(&mut self, text: &str, blanks: usize) {
        let mut cells = vec![text.to_string()];
        cells.extend(std::iter::repeat(String::new()).take(blanks));
        self.row(cells);
    }

    /// `_us(_format_time(v))`.
    fn t(&self, v: i64) -> String {
        us(&format_time(v, &self.scale))
    }
}

macro_rules! cells {
    ($($c:expr),* $(,)?) => { vec![$(CsvCell::from($c)),*] };
}

fn pct1(p: f64) -> String {
    format!("{p:.1}%")
}

fn label_of(trace: &Trace, mk: &str) -> String {
    task_display_name(trace.task_repr.get(mk).map_or(mk, String::as_str))
}

fn sync_row(w: &mut Writer, r: &SyncObjectStatsRow) {
    let held = r.hold_count > 0;
    let time = |v: i64| if held { w.t(v) } else { "—".into() };
    let status = match r.status {
        SyncObjectStatus::Ok => "OK",
        SyncObjectStatus::Warning => "Warning",
        SyncObjectStatus::Error => "Error",
    };
    let c = cells![
        &r.label,
        &r.kind,
        r.hold_count,
        r.issue_count,
        r.bounces,
        if held {
            pct1(r.bounce_pct)
        } else {
            "—".into()
        },
        time(r.avg_hold_ns),
        time(r.p95_hold_ns),
        time(r.p99_hold_ns),
        r.waiters,
        r.max_nest,
        status,
    ];
    w.cells(c);
}

/// Every Statistics table as V1's CSV report bytes.
pub fn statistics_csv(trace: &Trace, trace_name: &str) -> Vec<u8> {
    let scale = trace.meta.time_scale().to_string();
    let mut w = Writer {
        lines: Vec::new(),
        scale,
    };
    let explore = Explore::new(trace);

    w.row(["Summary"]);
    w.row(["Metric", "Value"]);
    w.row(["Trace file", trace_name]);
    let scope = match trace.scope {
        Scope::Full => "Full Trace".to_string(),
        Scope::Range { lo, hi } => format!("C1–C2 · {}", w.t(hi - lo)),
    };
    w.row(["Scope", &scope]);
    w.row(["Filters", "None"]);
    let span = w.t(trace.time_max - trace.time_min);
    w.row(["Span", &span]);
    w.cells(cells!["Tasks", trace.tasks.len()]);
    w.cells(cells!["Segments", trace.segments.len()]);
    w.cells(cells!["STI Events", trace.sti_event_count]);
    w.cells(cells!["Context switches", trace.context_switches]);
    let gaps = &trace.core_gaps_ns;
    if !gaps.is_empty() {
        let avg = round_half_to_even(gaps.iter().sum::<i64>() as f64 / gaps.len() as f64);
        let max = *gaps.iter().max().unwrap();
        let (a, m) = (w.t(avg), w.t(max));
        w.row(["Core gap avg", &a]);
        w.row(["Core gap max", &m]);
    }

    w.title("Analysis Findings");
    w.row(["#", "Severity", "Finding", "Detail", "Evidence"]);
    let findings = analysis_findings(trace, &DeadlineBudgetAnalysis::default());
    if findings.is_empty() {
        w.row(["", "", NO_FINDINGS_UNDER_RULES, "", ""]);
    }
    for (i, f) in findings.iter().enumerate() {
        let evidence = f
            .evidence_refs
            .iter()
            .map(|e| format!("{} @ {}", e.label, e.time_ns))
            .collect::<Vec<_>>()
            .join("; ");
        w.cells(cells![
            i + 1,
            format!("{:?}", f.severity).to_uppercase(),
            &f.title,
            us(&f.observation),
            evidence,
        ]);
    }

    w.title("Core Utilization (excl. IDLE/TICK)");
    w.row(["Core", "CPU %"]);
    let cores = core_utilization(trace);
    if cores.is_empty() {
        w.none("No data", 1);
    }
    for r in &cores {
        w.row([r.core.clone(), pct1(r.pct)]);
    }
    if cores.len() >= 2 {
        let pcts: Vec<f64> = cores.iter().map(|r| r.pct).collect();
        if let Some(m) = load_balance_metrics(&pcts) {
            w.row([
                "Load Balance Score".to_string(),
                format!("{:.0}%", (100.0 * (1.0 - m.gini)).max(0.0)),
            ]);
            w.row(["Core Utilization Std Dev (σ)".to_string(), pct1(m.stddev)]);
            w.row(["Gini Coefficient (G)".to_string(), format!("{:.4}", m.gini)]);
        }
    }

    w.title("Trace Health (TICK)");
    let tick = tick_health_report(trace);
    if tick.tick_count == 0 {
        w.none("No STI TICK events", 1);
    } else {
        let status = match tick.health {
            TickHealth::Unknown => "UNKNOWN",
            TickHealth::Good => "GOOD",
            TickHealth::Warning => "WARNING",
            TickHealth::Critical => "CRITICAL",
        };
        w.row(["Status", status]);
        w.row(["Mode", if tick.is_tickless { "TICKLESS" } else { "TICK" }]);
        w.row([
            "Interval CV".to_string(),
            format!("{:.2}%", tick.tick_cv * 100.0),
        ]);
        w.cells(cells!["Ticks", tick.tick_count]);
        let (avg, max) = (w.t(tick.avg_period_tu), w.t(tick.max_gap_tu));
        w.row(["Avg period", &avg]);
        w.row(["Max gap", &max]);
        w.cells(cells!["Missed ticks (est.)", tick.missed_estimate]);
        w.blank();
        w.row(["Large TICK gaps"]);
        w.row(["Start", "End", "Gap", "Missed"]);
        if tick.large_gaps.is_empty() {
            w.none("No large gaps", 3);
        }
        for g in &tick.large_gaps {
            let c = cells![w.t(g.start_ns), w.t(g.stop_ns), w.t(g.gap_tu), g.missed];
            w.cells(c);
        }
    }

    w.title("Core Time Breakdown");
    w.row(["Core", "Active %", "Idle %", "Tick %", "Gap %"]);
    let breakdown = core_time_breakdown(trace);
    if breakdown.is_empty() {
        w.none("No core data", 4);
    }
    for b in &breakdown {
        let s = b.span_ns.max(1) as f64;
        let p = |v: i64| pct1(100.0 * v as f64 / s);
        w.row([
            b.core.clone(),
            p(b.active_ns),
            p(b.idle_ns),
            p(b.tick_ns),
            p(b.gap_ns),
        ]);
    }

    w.title("Concurrent Core Active Distribution");
    w.row(["Active Cores", "Duration", "% of Span"]);
    let conc = concurrent_core_active_rows(trace);
    if conc.is_empty() {
        w.none("No data", 2);
    }
    for r in &conc {
        let c = cells![r.active_cores, w.t(r.duration_tu), pct1(r.pct)];
        w.cells(c);
    }

    w.title("Kernel Switch Overhead");
    w.row([
        "Core",
        "Switches",
        "Min",
        "Avg",
        "Max",
        "Total Overhead",
        "% of Core",
    ]);
    let sw = switch_overhead_by_core(trace);
    if sw.is_empty() {
        w.none("No data", 6);
    } else {
        for r in &sw {
            let c = cells![
                &r.core,
                r.switches,
                w.t(r.min_ns),
                w.t(r.avg_ns),
                w.t(r.max_ns),
                w.t(r.total_ns),
                format!("{:.2}%", r.pct_of_span),
            ];
            w.cells(c);
        }
        let switches: usize = sw.iter().map(|r| r.switches).sum();
        let total: i64 = sw.iter().map(|r| r.total_ns).sum();
        let mean = sw.iter().map(|r| r.pct_of_span).sum::<f64>() / sw.len() as f64;
        let c = cells![
            "All cores",
            switches,
            "",
            "",
            "",
            w.t(total),
            format!("{mean:.2}%"),
        ];
        w.cells(c);
    }

    w.title("Switch Reason Breakdown");
    w.row([
        "Task",
        "Preempted",
        "Blocked",
        "Suspended",
        "Period",
        "Other",
        "Total",
        "Preempt/s",
    ]);
    let reasons = switch_reason_rows(trace);
    if reasons.is_empty() {
        w.none("No data", 7);
    }
    for r in &reasons {
        w.cells(cells![
            &r.label,
            r.preempted,
            r.blocked,
            r.suspended,
            r.period_wait,
            r.unknown,
            r.total,
            rate_per_s(r.preempt_rate_per_s),
        ]);
    }

    w.title("Scheduling Load Over Time");
    w.row([
        "Time",
        "Ctx sw",
        "Ctx sw/s",
        "Busiest core",
        "Util sigma",
        "LB score",
    ]);
    let load = sched_load_over_time(trace, DEFAULT_CORE_TIME_BINS);
    if load.is_empty() {
        w.none("No data", 5);
    }
    for b in &load {
        let c = cells![
            w.t(b.start_ns),
            b.ctx,
            format!("{:.0}", b.ctx_per_s),
            &b.busiest_core,
            pct1(b.sigma_pct),
            b.lb_score.map_or(String::new(), |s| format!("{s:.0}")),
        ];
        w.cells(c);
    }

    w.title("Idle Analysis");
    let idle = idle_analysis(trace);
    if idle.all_idle_span_ns > 0 {
        let c = cells![
            "Longest all-cores-idle window",
            w.t(idle.all_idle_span_ns),
            "at",
            w.t(idle.all_idle_start_ns),
        ];
        w.cells(c);
    }
    w.row(["Core", "Idle total", "Longest", "Frags", "p95"]);
    if idle.rows.is_empty() {
        w.none("No data", 4);
    }
    for r in &idle.rows {
        let c = cells![
            &r.core,
            w.t(r.total_ns),
            w.t(r.longest_ns),
            r.fragments,
            w.t(r.p95_ns),
        ];
        w.cells(c);
    }

    w.title("Top Tasks by CPU (excl. IDLE/TICK)");
    w.row(["Task", "CPU %"]);
    let top: Vec<_> = task_cpu(trace)
        .into_iter()
        .take(10)
        .filter(|r| r.active_tu > 0)
        .collect();
    if top.is_empty() {
        w.none("No data", 1);
    }
    for r in &top {
        w.row([label_of(trace, &r.task_mk), pct1(r.pct)]);
    }

    w.title("Core Migrations");
    w.row([
        "Task",
        "Migrations",
        "Migr rate",
        "Avg dwell",
        "Core count",
        "Primary core",
        "Primary %",
        "Ping-pong",
        "STI near",
        "Avg gap after",
        "Avg gap other",
    ]);
    let migs = task_migration_rows(trace);
    if migs.is_empty() {
        w.none("No data", 10);
    }
    for r in &migs {
        w.cells(cells![
            &r.label,
            r.migration_count,
            r.rate_label(),
            r.dwell_label(&w.scale),
            r.core_count,
            &r.primary_core,
            format!("{:.1}", r.primary_pct),
            r.ping_pong_count,
            r.sti_near_count,
            web_time_or_dash(r.avg_gap_after_tu, &w.scale),
            web_time_or_dash(r.avg_gap_other_tu, &w.scale),
        ]);
    }

    w.title("Core-Pair Migration Summary");
    w.row(["From", "To", "Count", "Bounces", "Bounce %", "Avg Gap"]);
    let pairs = core_pair_rows(trace);
    if pairs.is_empty() {
        w.none("No migrations in scope", 5);
    }
    for r in &pairs {
        let pct = if r.count > 0 {
            100.0 * r.bounces as f64 / r.count as f64
        } else {
            0.0
        };
        let c = cells![
            &r.from_core,
            &r.to_core,
            r.count,
            r.bounces,
            pct1(pct),
            w.t(r.avg_gap_tu),
        ];
        w.cells(c);
    }

    w.title("Core Affinity");
    w.row(["Task", "Mask", "Observed Cores", "Violations"]);
    let aff = task_core_affinity(trace);
    if aff.is_empty() {
        w.none("No affinity_set events", 3);
    }
    for r in &aff {
        let mut masks: Vec<String> = Vec::new();
        for m in &r.mask_history {
            let hx = format!("0x{m:X}");
            if masks.last() != Some(&hx) {
                masks.push(hx);
            }
        }
        let viol = if r.violation_cores.is_empty() {
            "—".to_string()
        } else {
            r.violation_cores.join(", ")
        };
        w.row([
            r.label.clone(),
            masks.join(" → "),
            r.observed_cores.join(", "),
            viol,
        ]);
    }

    let core_names = trace.core_names.clone();
    w.title("Task × Core");
    w.row(std::iter::once("Task".to_string()).chain(core_names.iter().cloned()));
    let tc: Vec<_> = task_core_matrix(trace).into_iter().take(40).collect();
    if tc.is_empty() {
        w.none("No on-CPU slices", core_names.len());
    }
    for r in &tc {
        let mut row = vec![label_of(trace, &r.task_mk)];
        for c in &core_names {
            row.push(match r.cells.iter().find(|x| &x.core == c) {
                Some(x) if x.active_tu != 0 => pct1(x.pct_span),
                _ => String::new(),
            });
        }
        w.row(row);
    }

    let grid = core_utilization_over_time(trace, DEFAULT_CORE_TIME_BINS);
    w.title("Core Utilization Over Time");
    w.row(std::iter::once("Time".to_string()).chain(grid.cores.iter().cloned()));
    if grid.bins.is_empty() {
        w.none("No on-CPU slices", grid.cores.len());
    }
    for b in &grid.bins {
        let mut row = vec![w.t(b.start_ns)];
        for c in &grid.cores {
            let pct = b.cells.iter().find(|x| &x.core == c).map_or(0.0, |x| x.pct);
            row.push(pct1(pct));
        }
        w.row(row);
    }

    w.title("Task Lifecycle");
    w.row([
        "Task",
        "Created",
        "Deleted",
        "Susp/Res",
        "Alive span",
        "Events",
        "Runs",
    ]);
    let life = task_lifecycle_rows(trace);
    if life.is_empty() {
        w.none("No lifecycle events", 6);
    }
    for r in &life {
        let c = cells![
            &r.label,
            r.create_ns.map_or(String::new(), |v| w.t(v)),
            r.delete_ns.map_or(String::new(), |v| w.t(v)),
            format!("{}/{}", r.suspend_count, r.resume_count),
            r.alive_ns
                .filter(|&v| v != 0)
                .map_or(String::new(), |v| w.t(v)),
            r.event_count,
            r.run_count,
        ];
        w.cells(c);
    }

    w.title("Task Health");
    w.row([
        "Task", "Score", "Exec", "Block", "Period", "Mig", "Deadline", "CPU",
    ]);
    if explore.task_health.is_empty() {
        w.none("No task slices", 7);
    }
    for r in &explore.task_health {
        let mut c = cells![&r.task, r.score];
        c.extend(r.bands.iter().map(|b| CsvCell::from(b.mark())));
        w.cells(c);
    }

    w.title("Timeline Anomalies");
    w.row(["Time", "Kind", "Task", "Duration", "Why"]);
    if explore.anomalies.is_empty() {
        w.none("No timeline anomalies in this scope", 4);
    }
    for e in &explore.anomalies {
        let c = cells![
            w.t(e.start),
            e.kind.label(),
            &e.task,
            w.t(e.duration),
            &e.reason
        ];
        w.cells(c);
    }

    w.title("Worst Events");
    w.row(["Time", "Kind", "Task", "Duration", "Why"]);
    if explore.worst.is_empty() {
        w.none("No episodes in this scope", 4);
    }
    for e in &explore.worst {
        let why = if e.reason.is_empty() {
            e.kind.label().to_string()
        } else {
            e.reason.clone()
        };
        let c = cells![w.t(e.start), e.kind.label(), &e.task, w.t(e.duration), why];
        w.cells(c);
    }

    w.title("Critical Path");
    w.row([
        "Note",
        "Preempt, Wait and Migration overlap (Wait includes preemption gaps); \
         these columns do not sum to Duration.",
    ]);
    w.row([
        "Task", "Duration", "Exec", "Preempt", "Wait", "Mig", "Other",
    ]);
    if explore.critical_path.is_empty() {
        w.none("Need at least one on-CPU slice", 5);
    }
    for r in &explore.critical_path {
        let c = cells![
            &r.task,
            w.t(r.duration),
            w.t(r.exec_ns),
            w.t(r.preempt_ns),
            w.t(r.wait_ns),
            w.t(r.migration_ns),
            w.t(r.other_ns),
        ];
        w.cells(c);
    }

    w.title("Recurring Patterns");
    w.row(["Task", "Kind", "Count", "Worst", "Why"]);
    if explore.patterns.is_empty() {
        w.none("No repeating anomaly kinds in this scope", 4);
    }
    for r in &explore.patterns {
        let c = cells![
            &r.task,
            r.kind.label(),
            r.count,
            w.t(r.worst.duration),
            r.reason()
        ];
        w.cells(c);
    }

    w.title("Execution Time Per Slice");
    w.row([
        "Task",
        "Runs",
        "CPU%",
        "Min",
        "Avg",
        "TrimMean(5%)",
        "Max",
        "Jitter",
        "StdDev (population)",
        "p50",
        "p95",
    ]);
    let exec = exec_slice_rows(trace);
    if exec.is_empty() {
        w.none("No data", 10);
    } else {
        for r in &exec {
            let c = cells![
                &r.label,
                r.count,
                pct1(r.cpu_pct),
                w.t(r.min_ns),
                w.t(r.avg_ns),
                w.t(r.trimmed_mean_ns),
                w.t(r.max_ns),
                w.t(r.jitter_ns),
                w.t(r.sigma_ns),
                w.t(r.p50_ns),
                w.t(r.p95_ns),
            ];
            w.cells(c);
        }
        if let Some(note) = resolution_note(trace, &pooled_timing_samples(trace, false)) {
            w.row(["Resolution note".to_string(), note]);
        }
    }

    w.title("Blocking Time (off-CPU gap)");
    w.row([
        "Task",
        "Gaps",
        "Min",
        "Avg",
        "TrimMean(5%)",
        "Max",
        "Jitter",
        "StdDev (population)",
        "p50",
        "p95",
    ]);
    let block = blocking_rows(trace);
    if block.is_empty() {
        w.none("No data", 9);
    } else {
        for r in &block {
            let c = cells![
                &r.label,
                r.count,
                w.t(r.min_ns),
                w.t(r.avg_ns),
                w.t(r.trimmed_mean_ns),
                w.t(r.max_ns),
                w.t(r.jitter_ns),
                w.t(r.sigma_ns),
                w.t(r.p50_ns),
                w.t(r.p95_ns),
            ];
            w.cells(c);
        }
        if let Some(note) = resolution_note(trace, &pooled_timing_samples(trace, true)) {
            w.row(["Resolution note".to_string(), note]);
        }
    }

    w.title("Dispatch / Scheduling Latency");
    w.row([
        "Task",
        "Activations",
        "Min",
        "Avg",
        "Max",
        "Jitter",
        "StdDev (population)",
        "p50",
        "p95",
        "p99",
    ]);
    let mut any = false;
    for (_, label, samples) in dispatch_latency_rows(trace) {
        let Some(s) = summarize_samples(&samples) else {
            continue;
        };
        any = true;
        let mut c = cells![label, samples.len()];
        c.extend(s.iter().map(|&v| CsvCell::Str(w.t(v))));
        w.cells(c);
    }
    if !any {
        w.none("No data", 8);
    }

    w.title("Inter-Arrival Time");
    w.row([
        "Task",
        "Runs",
        "Min",
        "Avg",
        "TrimMean(5%)",
        "Max",
        "Jitter",
        "StdDev (population)",
        "p50",
        "p95",
    ]);
    let inter = inter_arrival_rows(trace);
    if inter.is_empty() {
        w.none("No data", 9);
    }
    for r in &inter {
        let c = cells![
            &r.label,
            r.runs,
            w.t(r.min_ns),
            w.t(r.avg_ns),
            w.t(r.trimmed_mean_ns),
            w.t(r.max_ns),
            w.t(r.jitter_ns),
            w.t(r.sigma_ns),
            w.t(r.p50_ns),
            w.t(r.p95_ns),
        ];
        w.cells(c);
    }

    w.title("Activation Latency");
    w.row([
        "Task",
        "Activations",
        "Min",
        "Avg",
        "Max",
        "Jitter",
        "StdDev (population)",
        "p50",
        "p95",
        "p99",
    ]);
    let act = activation_latency_rows(trace);
    if act.is_empty() {
        w.none("No data", 9);
    }
    for (_, label, s) in &act {
        let c = cells![
            label,
            s.count as usize,
            w.t(s.min_ns),
            w.t(s.avg_ns),
            w.t(s.max_ns),
            w.t(s.jitter_ns),
            w.t(s.sigma_ns),
            w.t(s.p50_ns),
            w.t(s.p95_ns),
            w.t(s.p99_ns),
        ];
        w.cells(c);
    }

    w.title("Ready-Gap (Starvation)");
    w.row([
        "Task",
        "Gaps",
        "Longest",
        "Total",
        "Avg",
        "p95",
        "% preempt",
    ]);
    let ready = ready_gap_rows(trace);
    if ready.is_empty() {
        w.none("No data", 6);
    }
    for (_, label, s) in &ready {
        let c = cells![
            label,
            s.count as usize,
            w.t(s.longest_ns),
            w.t(s.total_ns),
            w.t(s.avg_ns),
            w.t(s.p95_ns),
            format!("{:.0}%", s.preempt_pct),
        ];
        w.cells(c);
    }

    w.title("Period / Jitter");
    w.row([
        "Task", "N", "Expected", "Min", "Avg", "Max", "p95", "p99", "RMS", "CV", "Missed", "Extra",
        "Burst", "Spark",
    ]);
    if explore.periods.is_empty() {
        w.none("Need at least 3 inter-arrival gaps per task", 13);
    }
    for r in &explore.periods {
        let c = cells![
            &r.task,
            r.n,
            w.t(r.expected),
            w.t(r.min),
            w.t(r.avg),
            w.t(r.max),
            w.t(r.p95),
            w.t(r.p99),
            w.t(r.rms),
            pct1(r.cv * 100.0),
            r.missed,
            r.extra,
            r.burst,
            &r.spark,
        ];
        w.cells(c);
    }

    w.title("Response Time");
    w.row([
        "Task", "N", "Min", "Avg", "Max", "p50", "p90", "p95", "p99", "p99.9", "Jitter", "CV",
    ]);
    if explore.responses.is_empty() {
        w.none("Need at least one on-CPU slice", 11);
    }
    for r in &explore.responses {
        let s = &r.stats;
        let c = cells![
            &r.task,
            s.n,
            w.t(s.min),
            w.t(s.avg),
            w.t(s.max),
            w.t(s.p50),
            w.t(s.p90),
            w.t(s.p95),
            w.t(s.p99),
            w.t(s.p999),
            w.t(s.jitter),
            pct1(s.cv * 100.0),
        ];
        w.cells(c);
    }

    w.title("Unified Jitter");
    w.row([
        "Task", "Exec", "Exec CV", "Block", "Block CV", "Inter", "Inter CV", "Response", "Resp CV",
        "Dispatch", "Disp CV", "Wake", "Wake CV",
    ]);
    if explore.jitter.is_empty() {
        w.none("No timing samples in this scope", 12);
    }
    for r in &explore.jitter {
        let mut row = vec![r.task.clone()];
        for (j, cv) in [r.exec, r.block, r.inter, r.response, r.dispatch, r.wakeup] {
            row.push(w.t(j));
            row.push(pct1(cv * 100.0));
        }
        w.row(row);
    }

    w.title("Preemption Chain Analysis");
    w.row(["Victim", "Preemptor", "Count", "Total", "Avg", "Max"]);
    let chains = preemption_chain_rows(trace);
    if chains.is_empty() {
        w.none("No preemption events found", 5);
    }
    for r in &chains {
        let c = cells![
            &r.victim_label,
            &r.preemptor_label,
            r.count,
            w.t(r.total_tu),
            w.t(r.avg_tu),
            w.t(r.max_tu),
        ];
        w.cells(c);
    }

    w.title("Preemption Matrix");
    w.row(["Victim", "Count", "Total", "Max", "Top preemptors"]);
    let matrix: Vec<_> = preemption_matrix_rows(trace).into_iter().take(16).collect();
    if matrix.is_empty() {
        w.none("No preemption overlaps in this scope", 4);
    }
    for r in &matrix {
        let c = cells![
            &r.victim_label,
            r.count,
            w.t(r.total_tu),
            w.t(r.max_tu),
            &r.top_label,
        ];
        w.cells(c);
    }

    w.title("Priority Inheritance");
    w.row([
        "Task",
        "Base",
        "Peak",
        "Boosts",
        "Boosted",
        "Invert (worst)",
        "Invert (total)",
        "Pattern",
    ]);
    let pri = priority_stats_rows(trace);
    if pri.is_empty() && trace.has_priority_instrumentation {
        w.none("No priority boosts in scope", 7);
    }
    for r in &pri {
        let dash = |v: i64| if v != 0 { w.t(v) } else { "—".into() };
        let c = cells![
            &r.label,
            r.base_pri,
            r.peak_pri,
            r.episode_count,
            w.t(r.total_ns),
            dash(r.inversion_worst_ns),
            dash(r.inversion_total_ns),
            &r.pattern,
        ];
        w.cells(c);
    }

    w.title("Mutex / Semaphore");
    let sync_header = [
        "Object", "Kind", "Holds", "Issues", "Bounces", "Bounce %", "Avg hold", "p95 hold",
        "p99 hold", "Waiters", "MaxNest", "Status",
    ];
    w.row(sync_header);
    let sync = sync_object_stats_rows(trace);
    if sync.is_empty() {
        if trace.has_sync_object_instrumentation {
            w.none("No mutex/sem activity in scope", 11);
        }
    } else {
        for r in &sync {
            sync_row(&mut w, r);
        }
        if sync.iter().any(|r| r.bounces > 0) {
            w.title("Core Affinity Violations (lock bounce)");
            w.row(["Object", "Bounces", "Description"]);
            for r in sync.iter().filter(|r| r.bounces > 0) {
                w.cells(cells![
                    &r.label,
                    r.bounces,
                    format!("{} hold(s) crossed core boundaries", r.bounces),
                ]);
            }
        }
    }

    if trace.has_sync_object_instrumentation {
        w.title("Pairing Issues");
        w.row(["Object", "Time", "Detail", "Issue", "Task", "Core"]);
        if trace.sync_issues.is_empty() {
            w.none("No pairing issues in scope", 5);
        }
        for i in &trace.sync_issues {
            let c = cells![
                i.obj_key.clone().unwrap_or_default(),
                w.t(i.time_ns),
                &i.detail,
                &i.kind,
                &i.task_label,
                &i.core,
            ];
            w.cells(c);
        }
    }

    let waits = mutex_waits(trace);
    let wo = waiter_owner_matrix(&waits, 16);
    w.title("Waiter × Owner");
    w.row(
        std::iter::once("Waiter \\ Owner".to_string()).chain(wo.tasks.iter().map(|t| t.1.clone())),
    );
    if wo.tasks.is_empty() {
        w.row(["No mutex handoffs in this scope"]);
    }
    for (wk, wn) in &wo.tasks {
        let mut row = vec![wn.clone()];
        for (ok, _) in &wo.tasks {
            row.push(if wk == ok {
                String::new()
            } else {
                match wo.cells.get(&(wk.clone(), ok.clone())) {
                    Some(&(ns, _, _)) if ns != 0 => w.t(ns),
                    _ => String::new(),
                }
            });
        }
        w.row(row);
    }

    w.title("Mutex Blocking");
    w.row(["Task", "Object", "Owner", "Count", "Total", "Max"]);
    let blocking = mutex_blocking_rows(trace);
    if blocking.is_empty() {
        w.none("No mutex waits in this scope", 5);
    }
    for r in &blocking {
        let c = cells![
            &r.waiter_label,
            &r.object_key,
            &r.owner_label,
            r.wait_count,
            w.t(r.total_wait_ns),
            w.t(r.worst_wait_ns),
        ];
        w.cells(c);
    }

    w.title("Queue");
    w.row(sync_header);
    let queues: Vec<_> = sync.iter().filter(|r| r.kind == "queue").collect();
    if queues.is_empty() {
        w.none("No queue activity in scope", 11);
    }
    for r in queues {
        sync_row(&mut w, r);
    }

    w.title("Queue Backlog / Semaphore Level");
    w.row([
        "Object",
        "Kind",
        "Peak",
        "Time at peak",
        "End level",
        "Starved",
    ]);
    let levels = queue_sem_level_rows(trace);
    if levels.is_empty() {
        w.none("No data", 5);
    }
    for r in &levels {
        let c = cells![
            &r.label,
            &r.kind,
            r.max_level as i64,
            w.t(r.time_at_max_ns),
            r.end_level as i64,
            r.starved,
        ];
        w.cells(c);
    }

    w.title("Interval Analysis");
    w.row([
        "ID", "Label", "Count", "Min", "Avg", "Max", "Jitter", "Std Dev", "p50", "p95", "p99",
    ]);
    let intervals = interval_stats_rows(trace);
    if intervals.is_empty() {
        w.none("No interval data", 10);
    }
    for r in &intervals {
        let id = match r.id.parse::<i64>() {
            Ok(n) => CsvCell::Int(n),
            Err(_) => CsvCell::Str(r.id.clone()),
        };
        let mut c = vec![id];
        c.extend(cells![
            &r.label,
            r.count,
            w.t(r.min_ns),
            w.t(r.avg_ns),
            w.t(r.max_ns),
            w.t(r.jitter_ns),
            w.t(r.sigma_ns),
            w.t(r.p50_ns),
            w.t(r.p95_ns),
            w.t(r.p99_ns),
        ]);
        w.cells(c);
    }

    w.title("Tag Analysis");
    w.row([
        "Channel", "Label", "Count", "Min", "Avg", "Max", "Jitter", "Std Dev", "p50", "p95", "p99",
    ]);
    let tags = tag_stats_rows(trace);
    if tags.is_empty() {
        w.none("No tag data", 10);
    }
    for r in &tags {
        let mut c = cells![&r.channel, &r.label, r.count];
        c.extend(
            [r.min, r.avg, r.max, r.jitter, r.sigma, r.p50, r.p95, r.p99]
                .iter()
                .map(|&v| CsvCell::Str(tag_value(v))),
        );
        w.cells(c);
    }

    let mut out = vec![0xef, 0xbb, 0xbf];
    out.extend_from_slice(w.lines.join("\r\n").as_bytes());
    out.extend_from_slice(b"\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn us_trims_padding_like_v1() {
        assert_eq!(us("945.000 µs"), "945 us");
        assert_eq!(us("3.290 ms"), "3.29 ms");
        assert_eq!(us("0.000 ns"), "0 ns");
        assert_eq!(us("CPU 12.0%"), "CPU 12.0%");
    }

    #[test]
    fn py_g_matches_python() {
        assert_eq!(py_g(17101.1), "17101.1");
        assert_eq!(py_g(0.5), "0.5");
        assert_eq!(py_g(1234567.5), "1.23457e+06");
        assert_eq!(py_g(0.000012345), "1.2345e-05");
        assert_eq!(tag_value(8320.0), "8,320");
    }

    /// Every fixture's CSV report equals V1's byte for byte.
    #[test]
    fn statistics_csv_matches_every_v1_golden() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests");
        let fixtures = [
            ("smp_basic", "smp_basic.btf"),
            ("basic_single_core", "basic_single_core.btf"),
            ("tick_health", "tick_health.btf.gz"),
            ("mutex_contention", "mutex_contention.btf"),
            ("queue_activity", "queue_activity.btf"),
            ("intervals", "intervals.btf"),
            ("priority_inheritance", "priority_inheritance.btf"),
            ("lifecycle", "lifecycle.btf"),
            ("tags", "tags.btf"),
            ("smp_migration", "smp_migration.btf"),
            ("migration_ping_pong", "migration_ping_pong.btf"),
            ("preemption", "preemption.btf"),
            ("malformed_lines", "malformed_lines.btf"),
            ("large_lod", "large_lod.btf.gz"),
        ];
        let mut failures = Vec::new();
        for (dir, file) in fixtures {
            let path = format!("{root}/traces/{file}");
            let trace = Trace::from_path_scoped(std::path::Path::new(&path), Scope::Full).unwrap();
            let got = statistics_csv(&trace, file);
            let want = std::fs::read(format!("{root}/expected/{dir}/statistics.csv")).unwrap();
            if got != want {
                let (g, w) = (
                    String::from_utf8_lossy(&got),
                    String::from_utf8_lossy(&want),
                );
                let (gl, wl): (Vec<&str>, Vec<&str>) = (g.lines().collect(), w.lines().collect());
                let first = (0..gl.len().max(wl.len()))
                    .find(|&i| gl.get(i) != wl.get(i))
                    .unwrap_or(0);
                failures.push(format!(
                    "{dir} line {}:\n  got:  {:?}\n  want: {:?}",
                    first + 1,
                    gl.get(first),
                    wl.get(first)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
