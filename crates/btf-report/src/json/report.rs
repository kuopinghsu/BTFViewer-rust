//! `report --format json` — the machine-readable Statistics snapshot. Port
//! of `StatsPanel.write_statistics_json_report` (schema
//! `btf-viewer-stats/2`), whole-trace scope, no anonymizer, no attached
//! investigation.

use btf_analysis::findings::investigation::build_investigation_findings;
use btf_analysis::findings::{analysis_findings, load_balance_metrics};
use btf_analysis::scheduling::{core_utilization, task_cpu, task_migration_rows};
use btf_analysis::synchronization::{sync_object_stats_rows, SyncObjectStatus};
use btf_analysis::timing::{
    blocking_rows, exec_slice_rows, tick_health_report, DeadlineBudgetAnalysis, TickHealth,
};
use btf_analysis::{sections, EvidenceQuality};
use btf_core::format::task_name::task_display_name;
use btf_core::format::time::{format_time, time_label_sort_key};
use btf_core::trace::Trace;

use super::{finding_to_json_v1, investigation_finding_to_json, py_round, JsonValue};

/// V1's report schema tag — kept identical so existing CI diffing keeps
/// working against V2 output.
pub const STATS_REPORT_SCHEMA: &str = "btf-viewer-stats/2";
/// Native V2 full-section schema used by `stats --json`.
pub const STATS_SECTIONS_SCHEMA: &str = "btfviewer-stats-sections/1";

/// How many rows each "top N" section keeps (V1 slices `[:10]`).
const TOP_N: usize = 10;

fn obj(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn s(v: impl Into<String>) -> JsonValue {
    JsonValue::Str(v.into())
}

/// Lowercase wire name of a [`TickHealth`] (V1's `health` strings).
pub fn tick_health_lower(h: TickHealth) -> &'static str {
    match h {
        TickHealth::Unknown => "unknown",
        TickHealth::Good => "good",
        TickHealth::Warning => "warning",
        TickHealth::Critical => "critical",
    }
}

/// The `scope` object of `report --format json` (`btf-viewer-stats/2`): V1's
/// `{"type": "full", "lo": null, "hi": null}` for a whole trace, and
/// `{"type": "C1-C2", "lo": …, "hi": …}` for a window (V1's label for both a
/// cursor range and an explicit `--lo/--hi`).
pub fn scope_json(scope: btf_core::trace::Scope) -> JsonValue {
    match scope {
        btf_core::trace::Scope::Full => obj(vec![
            ("type", s("full")),
            ("lo", JsonValue::Null),
            ("hi", JsonValue::Null),
        ]),
        btf_core::trace::Scope::Range { lo, hi } => obj(vec![
            ("type", s("C1-C2")),
            ("lo", JsonValue::Int(lo)),
            ("hi", JsonValue::Int(hi)),
        ]),
    }
}

/// Port of `_trace_summary_snapshot(trace)` (unscoped).
pub fn trace_summary_json(trace: &Trace) -> JsonValue {
    let (gap_avg, gap_max) = btf_core::parser::scheduling::gap_avg_max_ns(&trace.core_gaps_ns);
    let pcts: Vec<f64> = core_utilization(trace).iter().map(|r| r.pct).collect();
    let lb = load_balance_metrics(&pcts);
    let tick = tick_health_report(trace);
    let tick_mode = match (tick.tick_count, tick.is_tickless) {
        (0, _) => "\u{2014}",
        (_, true) => "TICKLESS",
        (_, false) => "TICK",
    };
    obj(vec![
        ("span_ns", JsonValue::Int(trace.time_max - trace.time_min)),
        ("tasks", JsonValue::Int(trace.tasks.len() as i64)),
        ("segments", JsonValue::Int(trace.segments.len() as i64)),
        ("sti_events", JsonValue::Int(trace.sti_event_count as i64)),
        (
            "context_switches",
            JsonValue::Int(trace.context_switches as i64),
        ),
        ("gap_avg_ns", JsonValue::Int(gap_avg)),
        ("gap_max_ns", JsonValue::Int(gap_max)),
        ("migrations", JsonValue::Int(trace.migrations.len() as i64)),
        (
            "migrated_tasks",
            JsonValue::Int(trace.migrated_task_keys().len() as i64),
        ),
        ("time_scale", s(trace.meta.time_scale())),
        (
            "load_balance_score",
            lb.map_or(JsonValue::Null, |m| JsonValue::Float(m.score)),
        ),
        (
            "load_balance_sigma",
            lb.map_or(JsonValue::Null, |m| JsonValue::Float(m.stddev)),
        ),
        ("tick_health", s(tick_health_lower(tick.health))),
        ("tick_mode", s(tick_mode)),
        ("tick_count", JsonValue::Int(tick.tick_count as i64)),
        ("missed_ticks", JsonValue::Int(tick.missed_estimate)),
    ])
}

/// Sort `(label, …)` rows by a formatted time label, descending, stable —
/// V1's `_top_by`: `sorted(rows, key=_t2ns(label), reverse=True)[:10]`.
fn top_by_label<T>(rows: Vec<T>, label: impl Fn(&T) -> String) -> Vec<T> {
    let mut keyed: Vec<(f64, T)> = rows
        .into_iter()
        .map(|r| (time_label_sort_key(&label(&r)).max(0.0), r))
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    keyed.into_iter().take(TOP_N).map(|(_, r)| r).collect()
}

/// The whole `btf-viewer-stats/2` payload. `trace_file` is the name V1
/// prints (the trace's basename), `generator` the producing build, and
/// `generated` a caller-supplied timestamp (so tests stay deterministic).
pub fn stats_report_json(
    trace: &Trace,
    trace_file: &str,
    generator: &str,
    generated: &str,
) -> JsonValue {
    let scale = trace.meta.time_scale();
    let findings = analysis_findings(trace, &DeadlineBudgetAnalysis::default());
    let investigation = build_investigation_findings(&findings);
    let tick = tick_health_report(trace);

    let exec_top = top_by_label(exec_slice_rows(trace), |r| format_time(r.max_ns, scale));
    let block_top = top_by_label(blocking_rows(trace), |r| format_time(r.max_ns, scale));

    obj(vec![
        ("schema", s(STATS_REPORT_SCHEMA)),
        ("generator", s(generator)),
        ("generated", s(generated)),
        ("trace_file", s(trace_file)),
        ("time_scale", s(scale)),
        ("scope", scope_json(trace.scope)),
        ("summary", trace_summary_json(trace)),
        (
            "tick_health",
            obj(vec![
                ("status", s(tick_health_lower(tick.health))),
                (
                    "mode",
                    s(if tick.is_tickless { "tickless" } else { "tick" }),
                ),
                ("cv", JsonValue::Float(tick.tick_cv)),
                ("avg_period_ns", JsonValue::Int(tick.avg_period_tu)),
                ("max_gap_ns", JsonValue::Int(tick.max_gap_tu)),
                ("missed_estimate", JsonValue::Int(tick.missed_estimate)),
                ("tick_count", JsonValue::Int(tick.tick_count as i64)),
            ]),
        ),
        (
            "findings",
            JsonValue::Array(findings.iter().map(finding_to_json_v1).collect()),
        ),
        (
            "investigation_findings",
            JsonValue::Array(
                investigation
                    .iter()
                    .map(investigation_finding_to_json)
                    .collect(),
            ),
        ),
        (
            "core_utilisation",
            JsonValue::Array(
                core_utilization(trace)
                    .iter()
                    .map(|r| {
                        obj(vec![
                            ("core", s(r.core.clone())),
                            ("pct", JsonValue::Float(py_round(r.pct, 2))),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "top_tasks_cpu",
            JsonValue::Array(
                task_cpu(trace)
                    .iter()
                    .take(TOP_N)
                    .map(|r| {
                        let raw = trace
                            .task_repr
                            .get(&r.task_mk)
                            .map(String::as_str)
                            .unwrap_or(&r.task_mk);
                        obj(vec![
                            ("task", s(task_display_name(raw))),
                            ("pct", JsonValue::Float(py_round(r.pct, 2))),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "exec_slice_max",
            JsonValue::Array(
                exec_top
                    .iter()
                    .map(|r| {
                        obj(vec![
                            ("task", s(r.label.clone())),
                            ("runs", JsonValue::Int(r.count as i64)),
                            ("max", s(format_time(r.max_ns, scale))),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "blocking_max",
            JsonValue::Array(
                block_top
                    .iter()
                    .map(|r| {
                        obj(vec![
                            ("task", s(r.label.clone())),
                            ("gaps", JsonValue::Int(r.count as i64)),
                            ("max", s(format_time(r.max_ns, scale))),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "migrations_top",
            JsonValue::Array(
                task_migration_rows(trace)
                    .iter()
                    .take(TOP_N)
                    .map(|r| {
                        // A V1 quirk kept for schema compatibility: this
                        // "dwell" key carries tuple index 4, the joined core
                        // list, not the dwell time.
                        obj(vec![
                            ("task", s(r.label.clone())),
                            ("migrations", JsonValue::Int(r.migration_count as i64)),
                            ("dwell", s(r.cores_str.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "sync_objects",
            JsonValue::Array(
                sync_object_stats_rows(trace)
                    .iter()
                    .map(|r| {
                        let hold = |ns: i64| {
                            if r.hold_count > 0 {
                                format_time(ns, scale)
                            } else {
                                "\u{2014}".to_string()
                            }
                        };
                        obj(vec![
                            ("object", s(r.label.clone())),
                            ("kind", s(r.kind.clone())),
                            ("holds", JsonValue::Int(r.hold_count as i64)),
                            ("issues", JsonValue::Int(r.issue_count as i64)),
                            ("bounces", JsonValue::Int(r.bounces as i64)),
                            ("bounce_pct", JsonValue::Float(r.bounce_pct)),
                            ("p95_hold", s(hold(r.p95_hold_ns))),
                            ("p99_hold", s(hold(r.p99_hold_ns))),
                            ("waiters", JsonValue::Int(r.waiters as i64)),
                            ("max_nest", JsonValue::Int(r.max_nest as i64)),
                            (
                                "status",
                                s(match r.status {
                                    SyncObjectStatus::Ok => "ok",
                                    SyncObjectStatus::Warning => "warning",
                                    SyncObjectStatus::Error => "error",
                                }),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// Every common Statistics section, including full rows and typed numeric
/// sort values. This is the machine-readable counterpart of the native UI
/// and CSV export; metrics are reshaped from [`sections::all_sections`] and
/// never recalculated here.
pub fn stats_sections_json(trace: &Trace, trace_file: &str) -> JsonValue {
    let quality = |q| match q {
        EvidenceQuality::Measured => "measured",
        EvidenceQuality::Derived => "derived",
        EvidenceQuality::Heuristic => "heuristic",
        EvidenceQuality::Configured => "configured",
    };
    let target = |t: &Option<sections::Target>| match t {
        None => JsonValue::Null,
        Some(sections::Target::Task(name)) => {
            obj(vec![("type", s("task")), ("id", s(name.clone()))])
        }
        Some(sections::Target::Core(name)) => {
            obj(vec![("type", s("core")), ("id", s(name.clone()))])
        }
    };
    obj(vec![
        ("schema", s(STATS_SECTIONS_SCHEMA)),
        ("trace_file", s(trace_file)),
        ("time_scale", s(trace.meta.time_scale())),
        ("scope", scope_json(trace.scope)),
        (
            "sections",
            JsonValue::Array(
                sections::all_sections(trace)
                    .into_iter()
                    .map(|section| {
                        obj(vec![
                            ("id", s(section.id)),
                            ("group", s(section.group.label())),
                            ("title", s(section.title)),
                            ("help", s(section.help)),
                            ("quality", s(quality(section.quality))),
                            (
                                "columns",
                                JsonValue::Array(
                                    section
                                        .columns
                                        .iter()
                                        .map(|c| {
                                            obj(vec![
                                                ("title", s(c.title.clone())),
                                                ("numeric", JsonValue::Bool(c.numeric)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "rows",
                                JsonValue::Array(
                                    section
                                        .rows
                                        .iter()
                                        .map(|row| {
                                            obj(vec![
                                                ("target", target(&row.target)),
                                                (
                                                    "cells",
                                                    JsonValue::Array(
                                                        row.cells
                                                            .iter()
                                                            .map(|c| {
                                                                obj(vec![
                                                                    ("text", s(c.text.clone())),
                                                                    (
                                                                        "value",
                                                                        c.sort.map_or(
                                                                            JsonValue::Null,
                                                                            JsonValue::Float,
                                                                        ),
                                                                    ),
                                                                ])
                                                            })
                                                            .collect(),
                                                    ),
                                                ),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// `datetime.now(timezone.utc).isoformat(timespec="seconds")` —
/// `YYYY-MM-DDTHH:MM:SS+00:00`, from the system clock with no date crate.
pub fn utc_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    utc_iso_from_unix(secs)
}

/// Unix seconds → ISO-8601 UTC (Howard Hinnant's `civil_from_days`).
pub fn utc_iso_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    )
}

/// V1's `TraceHealthResult` dict (`trace_health.build_trace_health_result`):
/// `status`, `checks[{id, severity, summary, affected_range, affected_entities,
/// evidence_refs, metric_limitations}]`, `issue_count`, `metric_limitations`,
/// `scoped`. Whole-trace scope, so `scoped` is always `false`.
pub fn trace_health_json(health: &btf_analysis::health::TraceHealth) -> JsonValue {
    let strings = |v: &[String]| JsonValue::Array(v.iter().map(|x| s(x.as_str())).collect());
    obj(vec![
        ("status", s(health.status.token())),
        (
            "checks",
            JsonValue::Array(
                health
                    .checks
                    .iter()
                    .map(|c| {
                        obj(vec![
                            ("id", s(c.id)),
                            ("severity", s(c.severity.token())),
                            ("summary", s(&c.summary)),
                            (
                                "affected_range",
                                c.affected_range.map_or(JsonValue::Null, |(a, b)| {
                                    obj(vec![
                                        ("start", JsonValue::Int(a)),
                                        ("end", JsonValue::Int(b)),
                                    ])
                                }),
                            ),
                            ("affected_entities", strings(&c.affected_entities)),
                            ("evidence_refs", strings(&c.evidence_refs)),
                            ("metric_limitations", strings(&c.metric_limitations)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("issue_count", JsonValue::Int(health.issue_count as i64)),
        ("metric_limitations", strings(&health.metric_limitations)),
        ("scoped", JsonValue::Bool(false)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_iso_from_unix_handles_epoch_and_leap_days() {
        assert_eq!(utc_iso_from_unix(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(utc_iso_from_unix(951_782_400), "2000-02-29T00:00:00+00:00");
        assert_eq!(
            utc_iso_from_unix(1_790_000_000),
            "2026-09-21T14:13:20+00:00"
        );
    }

    #[test]
    fn section_schema_keeps_display_text_numeric_values_and_targets() {
        let trace = Trace::from_text("100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,A,0,preempt,\n");
        let value = stats_sections_json(&trace, "tiny.btf");
        assert_eq!(
            value.get("schema").and_then(JsonValue::as_str),
            Some(STATS_SECTIONS_SCHEMA)
        );
        let sections = value.get("sections").unwrap().as_array();
        let cpu = sections
            .iter()
            .find(|s| s.get("id").and_then(JsonValue::as_str) == Some("task_cpu"))
            .unwrap();
        let row = &cpu.get("rows").unwrap().as_array()[0];
        assert_eq!(
            row.get("target")
                .and_then(|t| t.get("type"))
                .and_then(JsonValue::as_str),
            Some("task")
        );
        assert!(row.get("cells").unwrap().as_array()[1]
            .get("value")
            .and_then(JsonValue::as_f64)
            .is_some());
    }
}
