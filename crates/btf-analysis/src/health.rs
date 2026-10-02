//! Deterministic structural trace-health checks. Port of V1
//! `trace_health.py` (+ `trace_quality.py`'s warning collection), which is
//! in lockstep with the web app's `traceHealth.js`.
//!
//! This is distinct from *TICK health* ([`crate::timing::tick_health_report`],
//! which only measures tick-interval regularity). Trace health asks whether
//! the parsed event model is internally consistent enough to trust the
//! statistics derived from it, and records which metrics are limited when it
//! is not. It is a pure function of the trace: no clock, no randomness.
//!
//! Whole-trace scope only; V1's `lo`/`hi` scoping waits on the canonical
//! scope design (see `PROGRESS.md`). The stable check ids, severities,
//! summaries and metric-limitation lists are V1's, verbatim, because they
//! are persisted in exports and asserted by V1's tests.

use btf_core::format::time::format_time;
use btf_core::trace::Trace;

pub const CHECK_IDS: [&str; 12] = [
    "empty_trace",
    "timestamp_units",
    "timestamp_skips",
    "core_interval_overlap",
    "unknown_core",
    "missing_task_identity",
    "unmatched_intervals",
    "sync_pairing_issues",
    "capture_truncation",
    "long_data_gap",
    "metric_prerequisites",
    // V2 only: present only for a scoped analysis.
    "scope_state_unknown",
];

/// Overall status (V1's `pass` / `caution` / `insufficient`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthStatus {
    Pass,
    Caution,
    Insufficient,
}

impl HealthStatus {
    /// The stable token used in JSON and rule files.
    pub fn token(self) -> &'static str {
        match self {
            HealthStatus::Pass => "pass",
            HealthStatus::Caution => "caution",
            HealthStatus::Insufficient => "insufficient",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HealthStatus::Pass => "Pass",
            HealthStatus::Caution => "Caution",
            HealthStatus::Insufficient => "Insufficient data",
        }
    }

    /// V1's `_HEALTH_RANK` (0 best): used by `verify`'s numeric limit.
    pub fn rank(self) -> u8 {
        match self {
            HealthStatus::Pass => 0,
            HealthStatus::Caution => 1,
            HealthStatus::Insufficient => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckSeverity {
    Info,
    Warning,
    Error,
}

impl CheckSeverity {
    pub fn token(self) -> &'static str {
        match self {
            CheckSeverity::Info => "info",
            CheckSeverity::Warning => "warning",
            CheckSeverity::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HealthCheck {
    pub id: &'static str,
    pub severity: CheckSeverity,
    pub summary: String,
    pub affected_range: Option<(i64, i64)>,
    pub affected_entities: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub metric_limitations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceHealth {
    pub status: HealthStatus,
    /// Most severe first, then by id.
    pub checks: Vec<HealthCheck>,
    /// Warning + error checks.
    pub issue_count: usize,
    /// De-duplicated union of the checks' limitations, in first-seen order.
    pub metric_limitations: Vec<String>,
}

impl TraceHealth {
    /// V1's `trace_health_summary`.
    pub fn summary(&self) -> String {
        let status = self.status.label();
        match self.issue_count {
            0 => format!("Trace health: {status}"),
            n => format!("Trace health: {status} · {n} issue(s)"),
        }
    }
}

const KNOWN_TIME_SCALES: [&str; 6] = ["ps", "ns", "us", "µs", "ms", "s"];
/// A gap is reported only when it exceeds this share of the span.
const LONG_GAP_SPAN_FRACTION: f64 = 0.20;
/// Overlap ratio above which the schedule is "broken" (error) not merely
/// suspicious (warning).
const OVERLAP_ERROR_RATIO: f64 = 0.02;
/// Evidence references kept per check.
const EVIDENCE_CAP: usize = 4;

fn check(
    id: &'static str,
    severity: CheckSeverity,
    summary: impl Into<String>,
    limits: &[&str],
) -> HealthCheck {
    HealthCheck {
        id,
        severity,
        summary: summary.into(),
        affected_range: None,
        affected_entities: Vec::new(),
        evidence_refs: Vec::new(),
        metric_limitations: limits.iter().map(|s| s.to_string()).collect(),
    }
}

/// `1234567` → `1,234,567` (Python's `{n:,}`).
fn commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn truthy(v: Option<&str>) -> bool {
    v.is_some_and(|s| matches!(s.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Port of `collect_trace_quality_warnings` over the header metadata (a text
/// header can only carry flat strings, so V1's dict-valued `traceQuality`
/// form never occurs here). Order kept, duplicates dropped.
pub fn quality_warnings(trace: &Trace) -> Vec<String> {
    let meta = &trace.meta;
    let mut out: Vec<String> = Vec::new();
    // V1 sets `_version_warning` while parsing; the rule is reproduced here.
    if let Some(ver) = meta.get("version").filter(|v| !v.is_empty()) {
        let major = ver.split('.').next().unwrap_or("");
        match major.trim().parse::<i64>() {
            Ok(2) => {}
            Ok(_) => out.push(format!(
                "Unsupported BTF format version: {ver} (expected 2.x)"
            )),
            Err(_) => out.push(format!("Unrecognized BTF version: {ver}")),
        }
    }
    for key in [
        "_version_warning",
        "_versionWarning",
        "_trace_quality_warning",
        "_traceQualityWarning",
    ] {
        if let Some(msg) = meta.get(key).filter(|m| !m.trim().is_empty()) {
            out.push(msg.trim().to_string());
        }
    }
    if let Some(flags) = meta
        .get("traceQuality")
        .or_else(|| meta.get("trace_quality"))
    {
        if !flags.trim().is_empty() {
            out.push(flags.trim().to_string());
        }
    }
    for (key, msg) in [
        (
            "ringOverflow",
            "Trace ring buffer overflow — oldest events may be missing.",
        ),
        (
            "taskTableOverflow",
            "Task table overflow — tracing was disabled for new tasks.",
        ),
        ("truncated", "Trace was truncated before normal stop."),
    ] {
        if truthy(meta.get(key)) {
            out.push(msg.to_string());
        }
    }
    if let Some(comment) = meta.get("comment").filter(|c| !c.is_empty()) {
        let low = comment.to_lowercase();
        if low.contains("overflow") || low.contains("truncat") {
            let line = comment.trim().to_string();
            if !out.contains(&line) {
                out.push(line);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|l| !l.is_empty() && seen.insert(l.clone()));
    out
}

/// `^(?:Core_|CPU|C)(\d{1,2})$`, case-insensitive: the core number.
fn valid_core_number(name: &str) -> Option<u32> {
    let s = name.trim();
    let lower = s.to_ascii_lowercase();
    let rest = ["core_", "cpu", "c"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))?;
    (!rest.is_empty() && rest.len() <= 2 && rest.bytes().all(|b| b.is_ascii_digit()))
        .then(|| rest.parse().ok())
        .flatten()
}

/// `^\[[^\]]*\]\s*$`.
fn is_placeholder_task(name: &str) -> bool {
    let s = name.trim_end();
    s.starts_with('[') && s.ends_with(']') && !s[1..s.len() - 1].contains(']')
}

/// Runs every check over the whole trace. Times in evidence references are
/// raw trace units, as in V1 when no formatter is passed (CLI and exports);
/// see [`trace_health_with`].
pub fn trace_health(trace: &Trace) -> TraceHealth {
    trace_health_with(trace, false)
}

/// [`trace_health`], optionally writing evidence times as readable durations
/// (`1.146 s`) — what V1's GUI does by passing `format_ns`.
pub fn trace_health_with(trace: &Trace, readable_times: bool) -> TraceHealth {
    let scale = trace.meta.time_scale().to_string();
    let fmt = |v: i64| {
        if readable_times {
            format_time(v, &scale)
        } else {
            v.to_string()
        }
    };
    let mut checks: Vec<HealthCheck> = Vec::new();
    if let Some(check) = malformed_input_check(trace) {
        checks.push(check);
    }

    if trace.segments.is_empty() && trace.sti_events.is_empty() {
        checks.push(check(
            "empty_trace",
            CheckSeverity::Error,
            "No task slices or STI events in the analysed range.",
            &["All statistics"],
        ));
    } else {
        // timestamp_units
        let unit = scale.trim().to_lowercase();
        if !unit.is_empty() && !KNOWN_TIME_SCALES.contains(&unit.as_str()) {
            checks.push(check(
                "timestamp_units",
                CheckSeverity::Error,
                format!(
                    "Unrecognised timestamp unit '{unit}'. Tick/cycle-to-time conversion cannot be verified, so every time-based value is unreliable."
                ),
                &["All time-based statistics"],
            ));
        }
        checks.extend(core_overlap(trace, &fmt));
        // unknown_core
        let bad: Vec<String> = trace
            .core_names
            .iter()
            .filter(|n| !valid_core_number(n).is_some_and(|c| c <= 31))
            .cloned()
            .collect();
        if !bad.is_empty() {
            let mut c = check(
                "unknown_core",
                CheckSeverity::Warning,
                format!(
                    "Core identifier(s) outside the valid 0-31 range or in an unexpected format: {}.",
                    bad.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
                ),
                &["Core Migrations", "Core Affinity", "Task × Core"],
            );
            c.affected_entities = bad;
            checks.push(c);
        }
        // missing_task_identity
        let overflow = truthy(trace.meta.get("taskTableOverflow"))
            || truthy(trace.meta.get("task_table_overflow"));
        let names: Vec<&str> = if trace.task_repr.is_empty() {
            trace.tasks.iter().map(String::as_str).collect()
        } else {
            trace.task_repr.values().map(String::as_str).collect()
        };
        let placeholders = names
            .iter()
            .filter(|n| n.trim().is_empty() || is_placeholder_task(n))
            .count();
        if overflow || placeholders > 0 {
            let mut bits = Vec::new();
            if overflow {
                bits.push("task-table overflow was flagged during capture".to_string());
            }
            if placeholders > 0 {
                bits.push(format!("{placeholders} task(s) have no readable name"));
            }
            let mut summary = bits.join("; ");
            summary[..1].make_ascii_uppercase();
            checks.push(check(
                "missing_task_identity",
                CheckSeverity::Warning,
                format!("{summary}. Per-task attribution for those slices is unreliable."),
                &["Top Tasks by CPU", "Task × Core", "Task Health"],
            ));
        }
        // unmatched_intervals
        if trace.sti.unmatched > 0 {
            checks.push(check(
                "unmatched_intervals",
                CheckSeverity::Warning,
                format!(
                    "{} interval_start event(s) never received a matching interval_stop. Those spans are dropped from interval statistics.",
                    commas(trace.sti.unmatched)
                ),
                &["Interval Analysis", "Period / Jitter"],
            ));
        }
        // sync_pairing_issues
        if !trace.sync_issues.is_empty() {
            let mut c = check(
                "sync_pairing_issues",
                CheckSeverity::Warning,
                format!(
                    "{} mutex/semaphore pairing issue(s) (orphan give, unmatched take, or lock held across a migration).",
                    commas(trace.sync_issues.len())
                ),
                &["Mutex / Semaphore", "Mutex Blocking", "Waiter × Owner", "Priority Inheritance"],
            );
            c.evidence_refs = trace
                .sync_issues
                .iter()
                .take(EVIDENCE_CAP)
                .map(|i| {
                    let kind = if !i.kind.is_empty() {
                        &i.kind
                    } else {
                        &i.detail
                    };
                    let kind = if kind.is_empty() { "issue" } else { kind };
                    format!("{kind} @ {}", fmt(i.time_ns))
                })
                .collect();
            checks.push(c);
        }
        // capture_truncation
        let warnings = quality_warnings(trace);
        if !warnings.is_empty() {
            checks.push(check(
                "capture_truncation",
                CheckSeverity::Warning,
                warnings.join(" "),
                &[
                    "Timeline Anomalies",
                    "Worst Events",
                    "Response Time",
                    "Execution Time Per Slice",
                ],
            ));
        }
        checks.extend(long_gap(trace, &fmt));
        checks.extend(prerequisites(trace));
        checks.extend(scope_note(trace));
    }

    checks.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(b.id)));
    let status = if checks.iter().any(|c| c.severity == CheckSeverity::Error) {
        HealthStatus::Insufficient
    } else if checks.iter().any(|c| c.severity == CheckSeverity::Warning) {
        HealthStatus::Caution
    } else {
        HealthStatus::Pass
    };
    let mut limitations: Vec<String> = Vec::new();
    for c in &checks {
        for m in &c.metric_limitations {
            if !limitations.contains(m) {
                limitations.push(m.clone());
            }
        }
    }
    TraceHealth {
        status,
        issue_count: checks
            .iter()
            .filter(|c| c.severity >= CheckSeverity::Warning)
            .count(),
        checks,
        metric_limitations: limitations,
    }
}

fn malformed_input_check(trace: &Trace) -> Option<HealthCheck> {
    if trace.malformed_lines == 0 {
        return None;
    }
    let mut examples = trace
        .parse_diagnostics
        .iter()
        .take(3)
        .map(|diagnostic| format!("line {}: {}", diagnostic.line_number, diagnostic.reason))
        .collect::<Vec<_>>()
        .join("; ");
    if trace.malformed_lines > trace.parse_diagnostics.len() {
        examples.push_str("; additional diagnostics omitted");
    }
    Some(check(
        "timestamp_skips",
        CheckSeverity::Warning,
        format!(
            "{} malformed trace line(s) were dropped before analysis ({examples}).",
            commas(trace.malformed_lines)
        ),
        &["Event counts", "Timeline coverage"],
    ))
}

/// A scoped analysis (V2 only; never present for a whole trace, so the V1
/// health goldens are unaffected). Events before the window are not seen, so
/// state they established is unknown: an object's kind (a mutex shows up as a
/// semaphore if its `create` was earlier), a lock already held, a priority
/// boost already active. Say so instead of presenting the resulting pairing
/// issues as findings about the window.
fn scope_note(trace: &Trace) -> Option<HealthCheck> {
    let btf_core::trace::Scope::Range { lo, hi } = trace.scope else {
        return None;
    };
    let mut c = check(
        "scope_state_unknown",
        CheckSeverity::Info,
        format!(
            "This analysis covers only {lo}–{hi}. Synchronization and priority state established before it (object kinds, held locks, active boosts) is unknown, so those sections may show pairing issues that are artifacts of the window. Timing, scheduling and migration metrics are unaffected. A task slice cut by the window edge counts as a slice with its clipped duration."
        ),
        &["Mutex / Semaphore", "Mutex Blocking", "Waiter × Owner", "Priority Inheritance"],
    );
    c.affected_range = Some((lo, hi));
    Some(c)
}

fn core_overlap(trace: &Trace, fmt: &dyn Fn(i64) -> String) -> Option<HealthCheck> {
    // Cores in first-appearance order (V1 iterates a dict built in segment
    // order); only the count and the evidence order depend on it.
    let mut order: Vec<&str> = Vec::new();
    let mut by_core: std::collections::HashMap<&str, Vec<(i64, i64)>> = Default::default();
    for s in &trace.segments {
        by_core
            .entry(trace.seg_core(s))
            .or_insert_with(|| {
                order.push(trace.seg_core(s));
                Vec::new()
            })
            .push((s.start, s.end));
    }
    let (mut overlaps, mut total) = (0usize, 0usize);
    let mut evidence = Vec::new();
    let mut cores: Vec<String> = Vec::new();
    let (mut rng_lo, mut rng_hi): (Option<i64>, Option<i64>) = (None, None);
    for core in order {
        let mut segs = by_core[core].clone();
        segs.sort();
        total += segs.len();
        let mut prev_end: Option<i64> = None;
        let mut hit = false;
        for (start, end) in segs {
            if prev_end.is_some_and(|p| start < p) {
                overlaps += 1;
                hit = true;
                let (a, b) = (start, prev_end.unwrap().min(end));
                rng_lo = Some(rng_lo.map_or(a, |x| x.min(a)));
                rng_hi = Some(rng_hi.map_or(b, |x| x.max(b)));
                if evidence.len() < EVIDENCE_CAP {
                    evidence.push(format!("{core} @ {}", fmt(start)));
                }
            }
            if prev_end.map_or(true, |p| end > p) {
                prev_end = Some(end);
            }
        }
        if hit {
            cores.push(core.to_string());
        }
    }
    if overlaps == 0 {
        return None;
    }
    let ratio = overlaps as f64 / total.max(1) as f64;
    let severity = if ratio > OVERLAP_ERROR_RATIO {
        CheckSeverity::Error
    } else {
        CheckSeverity::Warning
    };
    let mut c = check(
        "core_interval_overlap",
        severity,
        format!(
            "{} task slice(s) overlap in time on the same core ({:.1}% of slices on {} core(s)). Two tasks cannot run at once on one core, so the reconstructed schedule is inconsistent here.",
            commas(overlaps),
            ratio * 100.0,
            cores.len()
        ),
        &["Core Utilization", "Core Time Breakdown", "Preemption Chain Analysis", "Response Time"],
    );
    c.affected_range = rng_lo.zip(rng_hi);
    cores.sort();
    c.affected_entities = cores;
    c.evidence_refs = evidence;
    Some(c)
}

fn long_gap(trace: &Trace, fmt: &dyn Fn(i64) -> String) -> Option<HealthCheck> {
    if trace.segments.len() < 2 || trace.time_max <= trace.time_min {
        return None;
    }
    let span = (trace.time_max - trace.time_min) as f64;
    let mut ordered: Vec<(i64, i64)> = trace.segments.iter().map(|s| (s.start, s.end)).collect();
    ordered.sort_by_key(|&(s, _)| s);
    let (mut gap, mut gap_lo, mut gap_hi) = (0i64, 0i64, 0i64);
    let mut covered = ordered[0].1;
    for &(start, end) in &ordered[1..] {
        if start > covered && start - covered > gap {
            gap = start - covered;
            gap_lo = covered;
            gap_hi = start;
        }
        covered = covered.max(end);
    }
    if gap as f64 <= span * LONG_GAP_SPAN_FRACTION {
        return None;
    }
    let mut c = check(
        "long_data_gap",
        CheckSeverity::Info,
        format!(
            "No task was scheduled for {} ({:.0}% of the analysed span). This may be genuine idle time or a gap in the capture; rates and utilization include it in the denominator.",
            fmt(gap),
            gap as f64 / span * 100.0
        ),
        &["Scheduling Load Over Time", "Core Utilization"],
    );
    c.affected_range = Some((gap_lo, gap_hi));
    Some(c)
}

fn prerequisites(trace: &Trace) -> Option<HealthCheck> {
    let channels: Vec<String> = trace
        .sti
        .sti_channels
        .iter()
        .map(|c| c.to_lowercase())
        .collect();
    let has_channel = |names: &[&str]| channels.iter().any(|c| names.contains(&c.as_str()));
    let cores: std::collections::HashSet<&str> = if trace.segments.is_empty() {
        trace.core_names.iter().map(String::as_str).collect()
    } else {
        trace.segments.iter().map(|s| trace.seg_core(s)).collect()
    };
    let mut missing: Vec<&str> = Vec::new();
    let mut limits: Vec<&str> = Vec::new();
    if trace.tick_sti_times.is_empty() {
        missing.push("no TICK events");
        limits.push("Trace Health (TICK)");
    }
    if !trace.has_sync_object_instrumentation && !has_channel(&["mutex", "sem", "queue"]) {
        missing.push("no mutex/semaphore/queue STI events");
        limits.extend(["Mutex / Semaphore", "Mutex Blocking", "Waiter × Owner"]);
    }
    if trace.sti.interval_ids.is_empty() && !channels.iter().any(|c| c == "interval_start") {
        missing.push("no interval_start/stop events");
        limits.push("Interval Analysis");
    }
    if !trace.has_priority_instrumentation {
        missing.push("no priority (create pri:/set_priority) events");
        limits.push("Priority Inheritance");
    }
    if cores.len() < 2 {
        missing.push("single core in scope");
        limits.extend(["Core Migrations", "Core Affinity", "Load Balance Score"]);
    }
    if missing.is_empty() {
        return None;
    }
    Some(check(
        "metric_prerequisites",
        CheckSeverity::Info,
        format!(
            "Some metrics need event types this trace does not contain: {}.",
            missing.join("; ")
        ),
        &limits,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(text: &str) -> TraceHealth {
        trace_health(&Trace::from_text(text))
    }

    #[test]
    fn an_empty_trace_is_insufficient() {
        let h = health("#timeScale us\n");
        assert_eq!(h.status, HealthStatus::Insufficient);
        assert_eq!(h.checks.len(), 1);
        assert_eq!(h.checks[0].id, "empty_trace");
        assert_eq!(h.summary(), "Trace health: Insufficient data · 1 issue(s)");
    }

    #[test]
    fn malformed_rows_report_line_numbers_and_reasons() {
        let h = health(
            "#timeScale us\nshort\n100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n",
        );
        let check = h
            .checks
            .iter()
            .find(|check| check.id == "timestamp_skips")
            .unwrap();
        assert!(check.summary.contains("1 malformed trace line(s)"));
        assert!(check.summary.contains("line 2: fewer than 7 CSV fields"));
    }

    #[test]
    fn malformed_only_input_reports_both_empty_trace_and_parse_failure() {
        let h = health("bad,row\n");
        assert!(h.checks.iter().any(|check| check.id == "empty_trace"));
        assert!(h.checks.iter().any(|check| check.id == "timestamp_skips"));
    }

    #[test]
    fn overlapping_slices_on_one_core_are_an_error_above_two_percent() {
        // A runs 100–200, B 150–250 on the same core: 1 of 2 slices overlaps.
        let h = health(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             150,Core_0,0,T,B,0,resume,\n250,Core_0,0,T,B,0,preempt,\n",
        );
        assert_eq!(h.status, HealthStatus::Insufficient);
        let c = h
            .checks
            .iter()
            .find(|c| c.id == "core_interval_overlap")
            .unwrap();
        assert_eq!(c.severity, CheckSeverity::Error);
        assert!(
            c.summary.starts_with("1 task slice(s) overlap"),
            "{}",
            c.summary
        );
        assert!(c.summary.contains("(50.0% of slices on 1 core(s))"));
        assert_eq!(c.affected_range, Some((150, 200)));
        assert_eq!(c.affected_entities, ["Core_0"]);
        assert_eq!(
            c.evidence_refs,
            ["Core_0 @ 150"],
            "raw units, like V1's CLI"
        );
        // Errors sort before infos.
        assert_eq!(h.checks[0].id, "core_interval_overlap");
    }

    #[test]
    fn evidence_times_can_be_written_readably() {
        let t = Trace::from_text(
            "#timeScale us\n100,Core_0,0,T,A,0,resume,\n2000000,Core_0,0,T,A,0,preempt,\n\
             150,Core_0,0,T,B,0,resume,\n250,Core_0,0,T,B,0,preempt,\n",
        );
        let c = |h: &TraceHealth| {
            h.checks
                .iter()
                .find(|c| c.id == "core_interval_overlap")
                .unwrap()
                .evidence_refs
                .clone()
        };
        assert_eq!(c(&trace_health(&t)), ["Core_0 @ 150"]);
        assert_eq!(c(&trace_health_with(&t, true)), ["Core_0 @ 150.000 µs"]);
    }

    #[test]
    fn header_flags_produce_a_caution() {
        let h = health(
            "#version 1.0\n#timeScale us\n#ringOverflow true\n\
             100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n",
        );
        let c = h
            .checks
            .iter()
            .find(|c| c.id == "capture_truncation")
            .unwrap();
        assert_eq!(c.severity, CheckSeverity::Warning);
        assert!(c
            .summary
            .contains("Unsupported BTF format version: 1.0 (expected 2.x)"));
        assert!(c.summary.contains("ring buffer overflow"));
        assert_eq!(h.status, HealthStatus::Caution);
    }

    #[test]
    fn a_healthy_multicore_trace_with_everything_passes() {
        let h = health(
            "#version 2.2.0\n#timeScale us\n\
             90,Core_0,0,T,A,0,preempt,create pri:2\n\
             100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             100,Core_1,0,T,B,0,resume,\n200,Core_1,0,T,B,0,preempt,\n\
             120,Core_0,0,STI,mutex,0,trigger,create 0x10\n\
             130,Core_0,0,STI,interval_start,0,trigger,1\n140,Core_0,0,STI,interval_stop,0,trigger,1\n\
             110,Core_0,0,STI,TICK,0,trigger,1\n",
        );
        assert!(
            h.checks.iter().all(|c| c.severity == CheckSeverity::Info),
            "{:?}",
            h.checks
        );
        assert!(matches!(h.status, HealthStatus::Pass));
    }

    #[test]
    fn core_and_task_name_grammars() {
        assert_eq!(valid_core_number("Core_7"), Some(7));
        assert_eq!(valid_core_number("cpu12"), Some(12));
        assert_eq!(valid_core_number("C3"), Some(3));
        assert_eq!(valid_core_number("Core_100"), None);
        assert_eq!(valid_core_number("core"), None);
        assert_eq!(valid_core_number("Core_"), None);
        assert!(is_placeholder_task("[7]  "));
        assert!(!is_placeholder_task("[a]b]"));
        assert!(!is_placeholder_task("Task[7]"));
    }

    #[test]
    fn a_scoped_trace_says_what_it_cannot_know() {
        let text = "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
                    300,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n";
        assert!(!health(text)
            .checks
            .iter()
            .any(|c| c.id == "scope_state_unknown"));
        let scoped = trace_health(&Trace::from_text_scoped(
            text,
            btf_core::trace::Scope::Range { lo: 150, hi: 350 },
        ));
        let c = scoped
            .checks
            .iter()
            .find(|c| c.id == "scope_state_unknown")
            .unwrap();
        assert_eq!(
            (c.severity, c.affected_range),
            (CheckSeverity::Info, Some((150, 350)))
        );
        assert!(c.summary.contains("only 150–350"));
    }

    #[test]
    fn a_long_idle_gap_is_reported_as_info() {
        let h = health(
            "100,Core_0,0,T,A,0,resume,\n110,Core_0,0,T,A,0,preempt,\n\
             900,Core_0,0,T,A,0,resume,\n1000,Core_0,0,T,A,0,preempt,\n",
        );
        let c = h.checks.iter().find(|c| c.id == "long_data_gap").unwrap();
        assert_eq!(c.severity, CheckSeverity::Info);
        assert_eq!(c.affected_range, Some((110, 900)));
    }
}
