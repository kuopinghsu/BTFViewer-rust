//! Trace Compare output (TODO §17, §21): the machine-readable JSON, the
//! text summary and the standalone HTML, all rendered from one
//! [`TraceComparison`] (the analysis never runs twice).
//!
//! Every value keeps its unit in the JSON (`kind`: `time` in ns, `count`,
//! `percent`, `rate` per second) and is formatted only for display. The
//! delta convention (`Δ = Baseline A − Candidate B`) is stated in the JSON,
//! the text and the HTML, next to the numbers it applies to.

use btf_analysis::compare::{
    Change, CoreRow, Kind, Matched, Metric, Pair, Polarity, Status, TaskRow, TraceComparison,
    DELTA_CONVENTION,
};
use btf_core::format::time::format_time;

use crate::json::JsonValue;

pub const COMPARE_REPORT_SCHEMA: &str = "btf-viewer-compare/1";

fn s(v: impl Into<String>) -> JsonValue {
    JsonValue::Str(v.into())
}

fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        members
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn num(v: Option<f64>) -> JsonValue {
    v.map_or(JsonValue::Null, JsonValue::Float)
}

fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Time => "time",
        Kind::Count => "count",
        Kind::Percent => "percent",
        Kind::Rate => "rate",
    }
}

fn polarity_str(p: Polarity) -> &'static str {
    match p {
        Polarity::LowerIsBetter => "lower_is_better",
        Polarity::HigherIsBetter => "higher_is_better",
        Polarity::Neutral => "neutral",
    }
}

fn matched_str(m: Matched) -> &'static str {
    match m {
        Matched::Exact => "exact",
        Matched::ByName => "by_name",
        Matched::BaselineOnly => "baseline_only",
        Matched::CandidateOnly => "candidate_only",
    }
}

fn metric_json(m: &Metric, task: Option<&str>, status: Status) -> JsonValue {
    obj(vec![
        ("id", s(&m.id)),
        ("section", s(m.section)),
        ("label", s(&m.label)),
        ("task", task.map_or(JsonValue::Null, s)),
        ("kind", s(kind_str(m.kind))),
        ("polarity", s(polarity_str(m.polarity))),
        ("baseline", num(m.baseline)),
        ("candidate", num(m.candidate)),
        ("delta", num(m.delta())),
        ("relative_change", num(m.relative_change())),
        ("significant", JsonValue::Bool(m.is_significant())),
        ("status", s(status.label())),
    ])
}

fn pair_json(p: Pair<f64>) -> JsonValue {
    obj(vec![
        ("baseline", num(p.baseline)),
        ("candidate", num(p.candidate)),
    ])
}

fn task_json(t: &TaskRow) -> JsonValue {
    obj(vec![
        ("name", s(&t.name)),
        (
            "candidate_name",
            t.candidate_name.as_deref().map_or(JsonValue::Null, s),
        ),
        ("matched", s(matched_str(t.matched))),
        ("cpu_pct", pair_json(t.cpu_pct)),
        ("runs", pair_json(t.runs)),
        ("exec_avg_ns", pair_json(t.exec_avg_ns)),
        ("exec_max_ns", pair_json(t.exec_max_ns)),
        ("blocking_gaps", pair_json(t.blocking_gaps)),
        ("blocking_avg_ns", pair_json(t.blocking_avg_ns)),
        ("blocking_max_ns", pair_json(t.blocking_max_ns)),
        ("inter_arrival_avg_ns", pair_json(t.inter_arrival_avg_ns)),
        ("migrations", pair_json(t.migrations)),
        ("preemptions", pair_json(t.preemptions)),
        ("response_p99_ns", pair_json(t.response_p99_ns)),
        ("exec_shape_ks", num(t.exec_shape_ks)),
        ("blocking_shape_ks", num(t.blocking_shape_ks)),
    ])
}

/// The whole comparison as JSON (`btf-viewer-compare/1`).
pub fn compare_json(c: &TraceComparison, generator: &str, generated: &str) -> JsonValue {
    let regressions = c.regressions().count();
    let improvements = c.improvements().count();
    obj(vec![
        ("schema", s(COMPARE_REPORT_SCHEMA)),
        ("generator", s(generator)),
        ("generated", s(generated)),
        ("baseline", obj(vec![("name", s(&c.baseline_name))])),
        ("candidate", obj(vec![("name", s(&c.candidate_name))])),
        ("delta_convention", s(DELTA_CONVENTION)),
        ("verdict", s(c.verdict.label())),
        (
            "counts",
            obj(vec![
                ("regressions", JsonValue::Int(regressions as i64)),
                ("improvements", JsonValue::Int(improvements as i64)),
                ("significant", JsonValue::Int(c.changes.len() as i64)),
                ("small_omitted", JsonValue::Int(c.small_omitted as i64)),
            ]),
        ),
        (
            "warnings",
            JsonValue::Array(c.warnings.iter().map(|w| s(&w.0)).collect()),
        ),
        (
            "changes",
            JsonValue::Array(
                c.changes
                    .iter()
                    .map(|x| metric_json(&x.metric, x.task.as_deref(), x.status))
                    .collect(),
            ),
        ),
        (
            "summary",
            JsonValue::Array(
                c.summary
                    .iter()
                    .map(|m| metric_json(m, None, m.status()))
                    .collect(),
            ),
        ),
        (
            "tasks",
            JsonValue::Array(c.tasks.iter().map(task_json).collect()),
        ),
        (
            "cores",
            JsonValue::Array(
                c.cores
                    .iter()
                    .map(|r: &CoreRow| {
                        obj(vec![
                            ("core", s(&r.core)),
                            ("utilization_pct", pair_json(r.utilization_pct)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// `1234567` → `1,234,567`.
fn group(n: i64) -> String {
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

/// A value for display, in its natural unit.
pub fn format_value(kind: Kind, v: f64) -> String {
    match kind {
        Kind::Time => format_time(v.round() as i64, "ns"),
        Kind::Count => group(v.round() as i64),
        Kind::Percent => format!("{v:.1}%"),
        Kind::Rate => format!("{}/s", trim_num(v, 2)),
    }
}

fn trim_num(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A signed delta for display (`+`/`−` explicit; percentage points for
/// percents).
pub fn format_delta(kind: Kind, d: f64) -> String {
    if d == 0.0 {
        return "0".into();
    }
    let sign = if d < 0.0 { '−' } else { '+' };
    let body = match kind {
        Kind::Percent => format!("{:.1} pp", d.abs()),
        other => format_value(other, d.abs()),
    };
    format!("{sign}{body}")
}

/// A side's value for display (`—` when that side has none).
pub fn format_cell(kind: Kind, v: Option<f64>) -> String {
    v.map_or("—".to_string(), |x| format_value(kind, x))
}

/// `Δ = A − B` for display, with the candidate's relative change.
pub fn format_change(kind: Kind, m: &Metric) -> String {
    let delta = m.delta().map_or("—".to_string(), |d| format_delta(kind, d));
    match m.relative_change() {
        Some(r) => format!("{delta} ({:+.1}%)", r * 100.0),
        None => delta,
    }
}

/// The plain-text report `btfviewer compare` prints.
pub fn compare_text(c: &TraceComparison) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Compare: Baseline A = {}   Candidate B = {}\n{DELTA_CONVENTION}\n",
        c.baseline_name, c.candidate_name
    ));
    let (regs, imps) = (c.regressions().count(), c.improvements().count());
    out.push_str(&format!(
        "Overall: {} — {regs} regression(s), {imps} improvement(s) above threshold ({} small change(s) omitted)\n",
        c.verdict.label(),
        c.small_omitted
    ));
    for w in &c.warnings {
        out.push_str(&format!("! {}\n", w.0));
    }
    let block = |out: &mut String, title: &str, status: Status| {
        let rows: Vec<&Change> = c.changes.iter().filter(|x| x.status == status).collect();
        if rows.is_empty() {
            return;
        }
        out.push_str(&format!("\n{title} ({})\n", rows.len()));
        for x in rows {
            let m = &x.metric;
            let subject = match &x.task {
                Some(t) => format!("{t} — {}", m.label),
                None => m.label.clone(),
            };
            out.push_str(&format!(
                "  {subject}: {} → {}   Δ {}\n",
                format_cell(m.kind, m.baseline),
                format_cell(m.kind, m.candidate),
                format_change(m.kind, m)
            ));
        }
    };
    block(&mut out, "Regressed", Status::Regressed);
    block(&mut out, "Improved", Status::Improved);
    block(&mut out, "Changed", Status::Changed);
    out
}

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn status_class(st: Status) -> &'static str {
    match st {
        Status::Regressed => "reg",
        Status::Improved => "imp",
        _ => "chg",
    }
}

fn metric_rows(rows: &[(&Metric, Option<&str>, Status)]) -> String {
    let mut out = String::from(
        "<table><thead><tr><th>Metric</th><th class=\"n\">Baseline A</th><th class=\"n\">Candidate B</th><th class=\"n\">Δ = A − B</th><th>Status</th></tr></thead><tbody>",
    );
    for (m, task, st) in rows {
        let label = match task {
            Some(t) => format!("{t} — {}", m.label),
            None => m.label.clone(),
        };
        out.push_str(&format!(
            "<tr><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td><span class=\"badge {}\">{}</span></td></tr>",
            esc(&label),
            esc(&format_cell(m.kind, m.baseline)),
            esc(&format_cell(m.kind, m.candidate)),
            esc(&m.delta().map_or("—".to_string(), |d| format_delta(m.kind, d))),
            status_class(*st),
            st.label()
        ));
    }
    out.push_str("</tbody></table>");
    out
}

const CSS: &str = "\
:root{--bg:#fbfbfc;--panel:#fff;--text:#1f2328;--muted:#5c6370;--line:#d8dde4;--reg:#c2362b;--imp:#1a7f37;--chg:#2f6fde}\
@media (prefers-color-scheme:dark){:root{--bg:#1e2127;--panel:#252930;--text:#d7dae0;--muted:#8b93a1;--line:#343944;--reg:#ef6b5f;--imp:#56d364;--chg:#4c8bf5}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}\
main{max-width:1100px;margin:0 auto;padding:24px 16px 48px}h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:0 0 12px}\
.muted{color:var(--muted)}.meta{display:flex;flex-wrap:wrap;gap:4px 18px;color:var(--muted);font-size:13px;margin-bottom:16px}\
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:14px 16px;margin-bottom:14px;overflow-x:auto}\
.verdict{font-size:18px;font-weight:600}table{border-collapse:collapse;width:100%}th,td{text-align:left;padding:5px 10px;border-bottom:1px solid var(--line);white-space:nowrap}\
th{color:var(--muted);font-weight:500;font-size:12px}.n{text-align:right;font-variant-numeric:tabular-nums}\
.badge{display:inline-block;min-width:78px;text-align:center;padding:1px 8px;border-radius:10px;font-size:11px;font-weight:600;border:1px solid currentColor;text-transform:uppercase;letter-spacing:.03em}\
.reg{color:var(--reg)}.imp{color:var(--imp)}.chg{color:var(--chg)}.warn{border-left:3px solid var(--reg);padding-left:10px;margin:4px 0}\
.empty{color:var(--muted);font-style:italic;margin:0}footer{color:var(--muted);font-size:12px;margin-top:20px}\
@media print{body{background:#fff;color:#000}.card{break-inside:avoid}}";

/// Standalone HTML for a comparison (no script, font or network reference).
pub fn compare_html(c: &TraceComparison, generator: &str, generated: &str) -> String {
    let (regs, imps) = (c.regressions().count(), c.improvements().count());
    let changes: Vec<(&Metric, Option<&str>, Status)> = c
        .changes
        .iter()
        .map(|x| (&x.metric, x.task.as_deref(), x.status))
        .collect();
    let summary: Vec<(&Metric, Option<&str>, Status)> =
        c.summary.iter().map(|m| (m, None, m.status())).collect();
    let mut body = String::new();
    body.push_str(&format!(
        "<section class=\"card\"><div class=\"verdict\">Overall: {}</div><p class=\"muted\">{regs} regression(s) and {imps} improvement(s) above the significance threshold; {} small change(s) omitted. <strong>{}</strong>. Status is for the candidate relative to the baseline.</p>",
        esc(c.verdict.label()),
        c.small_omitted,
        esc(DELTA_CONVENTION)
    ));
    for w in &c.warnings {
        body.push_str(&format!("<p class=\"warn\">{}</p>", esc(&w.0)));
    }
    body.push_str("</section>");
    body.push_str(&format!(
        "<section class=\"card\"><h2>Significant changes</h2>{}</section>",
        if changes.is_empty() {
            "<p class=\"empty\">No significant changes</p>".to_string()
        } else {
            metric_rows(&changes)
        }
    ));
    body.push_str(&format!(
        "<section class=\"card\"><h2>All summary metrics</h2>{}</section>",
        metric_rows(&summary)
    ));
    // Tasks: CPU share and execution maxima side by side.
    let mut t = String::from(
        "<table><thead><tr><th>Task</th><th>Match</th><th class=\"n\">CPU A</th><th class=\"n\">CPU B</th><th class=\"n\">Exec max A</th><th class=\"n\">Exec max B</th><th class=\"n\">Shape KS</th></tr></thead><tbody>",
    );
    for r in &c.tasks {
        let name = match &r.candidate_name {
            Some(n) => format!("{} ↔ {n}", r.name),
            None => r.name.clone(),
        };
        let m = match r.matched {
            Matched::Exact => "both",
            Matched::ByName => "by name",
            Matched::BaselineOnly => "A only",
            Matched::CandidateOnly => "B only",
        };
        t.push_str(&format!(
            "<tr><td>{}</td><td>{m}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
            esc(&name),
            esc(&format_cell(Kind::Percent, r.cpu_pct.baseline)),
            esc(&format_cell(Kind::Percent, r.cpu_pct.candidate)),
            esc(&format_cell(Kind::Time, r.exec_max_ns.baseline)),
            esc(&format_cell(Kind::Time, r.exec_max_ns.candidate)),
            r.exec_shape_ks.map_or("—".to_string(), |k| format!("{k:.2}")),
        ));
    }
    t.push_str("</tbody></table>");
    body.push_str(&format!(
        "<section class=\"card\"><h2>Tasks</h2>{t}</section>"
    ));
    let mut cores = String::from(
        "<table><thead><tr><th>Core</th><th class=\"n\">A</th><th class=\"n\">B</th><th class=\"n\">Δ = A − B</th></tr></thead><tbody>",
    );
    for r in &c.cores {
        let d = match (r.utilization_pct.baseline, r.utilization_pct.candidate) {
            (Some(a), Some(b)) => format_delta(Kind::Percent, a - b),
            _ => "—".to_string(),
        };
        cores.push_str(&format!(
            "<tr><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
            esc(&r.core),
            esc(&format_cell(Kind::Percent, r.utilization_pct.baseline)),
            esc(&format_cell(Kind::Percent, r.utilization_pct.candidate)),
            esc(&d)
        ));
    }
    cores.push_str("</tbody></table>");
    body.push_str(&format!(
        "<section class=\"card\"><h2>Core utilization</h2>{cores}</section>"
    ));
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>BTF compare — {a} vs {b}</title><style>{CSS}</style></head><body><main><h1>BTF trace compare</h1><div class=\"meta\"><span>Baseline A: <strong>{a}</strong></span><span>Candidate B: <strong>{b}</strong></span><span>Schema: {schema}</span><span>{gen}</span><span>Generated: {when}</span></div>{body}<footer><strong>Limitations.</strong> {lim}</footer></main></body></html>\n",
        a = esc(&c.baseline_name),
        b = esc(&c.candidate_name),
        schema = COMPARE_REPORT_SCHEMA,
        gen = esc(generator),
        when = esc(generated),
        lim = esc(crate::html::LIMITATIONS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_analysis::compare::compare_traces;
    use btf_core::trace::Trace;

    fn cmp() -> TraceComparison {
        let a = Trace::from_text(include_str!("../../../tests/traces/smp_basic.btf"));
        let b = Trace::from_text(include_str!("../../../tests/traces/basic_single_core.btf"));
        compare_traces(&a, &b, "smp_basic.btf", "<b>basic</b>.btf")
    }

    #[test]
    fn values_and_deltas_format_with_explicit_signs() {
        assert_eq!(format_value(Kind::Time, 1_500_000.0), "1.500 ms");
        assert_eq!(format_value(Kind::Count, 1234567.0), "1,234,567");
        assert_eq!(format_value(Kind::Percent, 85.99), "86.0%");
        assert_eq!(format_value(Kind::Rate, 2051.4821), "2051.48/s");
        assert_eq!(format_delta(Kind::Time, -200_000.0), "−200.000 µs");
        assert_eq!(format_delta(Kind::Percent, 1.25), "+1.2 pp");
        assert_eq!(format_delta(Kind::Count, 0.0), "0");
    }

    #[test]
    fn json_states_the_delta_convention_and_round_trips() {
        let c = cmp();
        let j = compare_json(&c, "BTFViewer test", "<now>");
        assert_eq!(
            j.get("schema").and_then(JsonValue::as_str),
            Some("btf-viewer-compare/1")
        );
        assert_eq!(
            j.get("delta_convention").and_then(JsonValue::as_str),
            Some("Δ = Baseline A − Candidate B")
        );
        let counts = j.get("counts").unwrap();
        assert_eq!(
            counts.get("significant").and_then(JsonValue::as_f64),
            Some(c.changes.len() as f64)
        );
        // Written and read back identically.
        let text = j.to_pretty_string();
        assert_eq!(
            JsonValue::parse(&text).unwrap().get("verdict"),
            j.get("verdict")
        );
        // A change carries its delta as baseline − candidate.
        let first = &j.get("changes").unwrap().as_array()[0];
        let (a, b, d) = (
            first.get("baseline").and_then(JsonValue::as_f64),
            first.get("candidate").and_then(JsonValue::as_f64),
            first.get("delta").and_then(JsonValue::as_f64),
        );
        if let (Some(a), Some(b), Some(d)) = (a, b, d) {
            assert!((d - (a - b)).abs() < 1e-6);
        }
    }

    #[test]
    fn text_and_html_are_readable_and_safe() {
        let c = cmp();
        let text = compare_text(&c);
        assert!(text.starts_with("Compare: Baseline A = smp_basic.btf"));
        assert!(text.contains("Δ = Baseline A − Candidate B"));
        assert!(text.contains("Overall: "));
        let html = compare_html(&c, "BTFViewer test", "<now>");
        assert!(
            html.contains("&lt;b&gt;basic&lt;/b&gt;.btf"),
            "names are escaped"
        );
        assert!(!html.contains("<b>basic"));
        for banned in ["<script", "http://", "https://", "@import", "url("] {
            assert!(!html.contains(banned), "{banned}");
        }
        assert!(html.contains("Δ = A − B"));
    }
}
