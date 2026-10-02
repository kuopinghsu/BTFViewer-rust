//! Standalone HTML report (TODO §21). Behavioral reference:
//! `btf_viewer_pkg/html_report.py` / `stats.py`'s
//! `write_statistics_html_report`.
//!
//! The report is rendered from the same `btf-viewer-stats/2` payload the
//! JSON report writes ([`crate::json::report::stats_report_json`]), so the
//! two exports can never disagree, and every number in the HTML is one
//! that is golden-checked against V1 in the JSON form. It is one file with
//! inline CSS and no script, font, image or network reference — it opens
//! offline and prints. Light and dark follow the reader's system setting.
//!
//! Contents (TODO §21): BTFViewer version, trace metadata, schema version,
//! scope, findings, statistics, investigation findings with their
//! measured values, and limitations. It is *not* a byte-for-byte copy of
//! V1's HTML (the TODO asks for those contents, not for V1's layout).

use crate::json::JsonValue;

/// V1's sentence shown above every metric table (`STATISTICS.md`).
pub const LIMITATIONS: &str = "Some values are measured directly from recorded events. Others are marked as estimated or heuristic, meaning they are inferred from observable events because the trace does not contain an explicit kernel event. An estimate is useful evidence, but it is not a guarantee.";

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Any scalar as display text (numbers without a trailing `.0`).
fn text(v: Option<&JsonValue>) -> String {
    match v {
        Some(JsonValue::Str(s)) => s.clone(),
        Some(JsonValue::Int(i)) => group(&i.to_string()),
        Some(JsonValue::Float(f)) => {
            let s = format!("{f:.2}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        }
        Some(JsonValue::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// `1234567` → `1,234,567`.
fn group(digits: &str) -> String {
    let (sign, rest) = digits.strip_prefix('-').map_or(("", digits), |r| ("-", r));
    let mut out = String::from(sign);
    for (i, c) in rest.chars().enumerate() {
        if i > 0 && (rest.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn kpi(label: &str, value: &str) -> String {
    format!(
        "<article class=\"kpi\"><div class=\"k\">{}</div><div class=\"v\">{}</div></article>",
        esc(label),
        esc(value)
    )
}

/// A table over `rows` with `(header, key, numeric)` columns.
fn table(rows: &[JsonValue], cols: &[(&str, &str, bool)]) -> String {
    if rows.is_empty() {
        return "<p class=\"empty\">No data</p>".into();
    }
    let mut out = String::from("<table><thead><tr>");
    for (head, _, num) in cols {
        out.push_str(&format!(
            "<th{}>{}</th>",
            if *num { " class=\"n\"" } else { "" },
            esc(head)
        ));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for (_, key, num) in cols {
            out.push_str(&format!(
                "<td{}>{}</td>",
                if *num { " class=\"n\"" } else { "" },
                esc(&text(row.get(key)))
            ));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

/// Horizontal percentage bars (`label_key` / `pct_key`), 0–100 scale.
fn bars(rows: &[JsonValue], label_key: &str, pct_key: &str) -> String {
    if rows.is_empty() {
        return "<p class=\"empty\">No data</p>".into();
    }
    let mut out = String::from("<div class=\"bars\">");
    for row in rows {
        let pct = row.get(pct_key).and_then(JsonValue::as_f64).unwrap_or(0.0);
        out.push_str(&format!(
            "<div class=\"bar\"><span class=\"bl\">{}</span><span class=\"bt\"><i style=\"width:{:.1}%\"></i></span><span class=\"bv\">{}%</span></div>",
            esc(&text(row.get(label_key))),
            pct.clamp(0.0, 100.0),
            esc(&text(row.get(pct_key)))
        ));
    }
    out.push_str("</div>");
    out
}

fn section(title: &str, body: &str) -> String {
    format!(
        "<section class=\"card\"><h2>{}</h2>{body}</section>",
        esc(title)
    )
}

fn severity_class(sev: &str) -> &'static str {
    match sev {
        "critical" | "error" => "sev-crit",
        "warning" | "warn" => "sev-warn",
        _ => "sev-info",
    }
}

fn findings(list: &[JsonValue]) -> String {
    if list.is_empty() {
        return "<p class=\"empty\">No findings</p>".into();
    }
    let mut out = String::from("<ul class=\"findings\">");
    for f in list {
        let sev = text(f.get("severity"));
        out.push_str(&format!(
            "<li class=\"{}\"><span class=\"badge\">{}</span><div><strong>{}</strong><p>{}</p></div></li>",
            severity_class(&sev),
            esc(&sev),
            esc(&text(f.get("title"))),
            esc(&text(f.get("text")))
        ));
    }
    out.push_str("</ul>");
    out
}

fn investigation(list: &[JsonValue]) -> String {
    if list.is_empty() {
        return "<p class=\"empty\">No investigation findings</p>".into();
    }
    let mut out = String::new();
    for f in list {
        out.push_str(&format!(
            "<details class=\"inv\"><summary><span class=\"badge\">{}</span> <strong>{}</strong> <span class=\"muted\">{}</span></summary>",
            esc(&text(f.get("category"))),
            esc(&text(f.get("id"))),
            esc(&text(f.get("comparison_basis")))
        ));
        out.push_str(&format!("<p>{}</p>", esc(&text(f.get("observation")))));
        let measured = f
            .get("measured_values")
            .map_or(&[][..], JsonValue::as_array);
        if !measured.is_empty() {
            let items: Vec<String> = measured
                .iter()
                .map(|m| {
                    format!(
                        "{} = {}{}",
                        text(m.get("name")),
                        text(m.get("value")),
                        match text(m.get("unit")) {
                            u if u.is_empty() => String::new(),
                            u => format!(" {u}"),
                        }
                    )
                })
                .collect();
            out.push_str(&format!(
                "<p class=\"muted\">Measured: {}</p>",
                esc(&items.join(" · "))
            ));
        }
        let limits = f.get("limitations").map_or(&[][..], JsonValue::as_array);
        if !limits.is_empty() {
            out.push_str("<ul class=\"limits\">");
            for l in limits {
                out.push_str(&format!("<li>{}</li>", esc(&text(Some(l)))));
            }
            out.push_str("</ul>");
        }
        out.push_str("</details>");
    }
    out
}

const CSS: &str = "\
:root{--bg:#fbfbfc;--panel:#fff;--text:#1f2328;--muted:#5c6370;--line:#d8dde4;--accent:#2f6fde;--info:#2f6fde;--warn:#b26a00;--crit:#c2362b}\
@media (prefers-color-scheme:dark){:root{--bg:#1e2127;--panel:#252930;--text:#d7dae0;--muted:#8b93a1;--line:#343944;--accent:#4c8bf5;--info:#4c8bf5;--warn:#e0a13a;--crit:#ef6b5f}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}\
main{max-width:1100px;margin:0 auto;padding:24px 16px 48px}\
h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:0 0 12px}.muted{color:var(--muted)}\
.meta{display:flex;flex-wrap:wrap;gap:4px 18px;color:var(--muted);font-size:13px;margin-bottom:16px}\
.kpis{display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));gap:10px;margin-bottom:16px}\
.kpi{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:10px 12px}\
.kpi .k{color:var(--muted);font-size:12px}.kpi .v{font-size:20px;font-weight:600}\
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:14px 16px;margin-bottom:14px;overflow-x:auto}\
table{border-collapse:collapse;width:100%}th,td{text-align:left;padding:5px 10px;border-bottom:1px solid var(--line);white-space:nowrap}\
th{color:var(--muted);font-weight:500;font-size:12px}.n{text-align:right;font-variant-numeric:tabular-nums}\
.empty{color:var(--muted);font-style:italic;margin:0}\
.bars{display:grid;gap:6px}.bar{display:grid;grid-template-columns:minmax(90px,200px) 1fr 64px;gap:10px;align-items:center}\
.bt{background:var(--line);border-radius:4px;height:10px;overflow:hidden}.bt i{display:block;height:100%;background:var(--accent)}\
.bv{text-align:right;font-variant-numeric:tabular-nums}\
.findings{list-style:none;padding:0;margin:0;display:grid;gap:10px}.findings li{display:flex;gap:10px;align-items:flex-start}\
.findings p,.inv p{margin:2px 0 0}.badge{display:inline-block;min-width:72px;text-align:center;flex:none;padding:1px 8px;border-radius:10px;font-size:11px;font-weight:600;border:1px solid currentColor;text-transform:uppercase;letter-spacing:.03em}\
.sev-info .badge{color:var(--info)}.sev-warn .badge{color:var(--warn)}.sev-crit .badge{color:var(--crit)}\
.inv{border-top:1px solid var(--line);padding:8px 0}.inv:first-of-type{border-top:0}.inv summary{cursor:pointer}\
.limits{margin:4px 0 0;padding-left:18px;color:var(--muted)}\
footer{color:var(--muted);font-size:12px;margin-top:20px}\
@media print{body{background:#fff;color:#000}.card,.kpi{break-inside:avoid}}";

/// Renders the report for a `btf-viewer-stats/2` `payload`.
pub fn stats_report_html(payload: &JsonValue) -> String {
    let get = |k: &str| payload.get(k);
    let list = |k: &str| payload.get(k).map_or(&[][..], JsonValue::as_array);
    let summary = get("summary");
    let field = |k: &str| summary.and_then(|s| s.get(k));
    let trace_file = text(get("trace_file"));
    let scope = get("scope");
    let scope_text = match scope
        .and_then(|s| s.get("type"))
        .and_then(JsonValue::as_str)
    {
        Some("full") | None => "Full trace".to_string(),
        Some(other) => format!(
            "{other} ({} … {})",
            text(scope.and_then(|s| s.get("lo"))),
            text(scope.and_then(|s| s.get("hi")))
        ),
    };
    let tick = get("tick_health");
    let tick_field = |k: &str| tick.and_then(|t| t.get(k));

    let mut kpis = String::new();
    kpis.push_str(&kpi("Tasks", &text(field("tasks"))));
    kpis.push_str(&kpi("Segments", &text(field("segments"))));
    kpis.push_str(&kpi("STI events", &text(field("sti_events"))));
    kpis.push_str(&kpi("Context switches", &text(field("context_switches"))));
    kpis.push_str(&kpi("Migrations", &text(field("migrations"))));
    kpis.push_str(&kpi("Migrated tasks", &text(field("migrated_tasks"))));
    kpis.push_str(&kpi(
        "Load balance",
        &format!("{}%", text(field("load_balance_score"))),
    ));
    kpis.push_str(&kpi(
        "TICK health",
        &format!(
            "{} ({})",
            text(tick_field("status")),
            text(tick_field("mode"))
        ),
    ));

    let mut body = String::new();
    body.push_str(&format!(
        "<div class=\"kpis\">{kpis}</div>\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        section("Findings", &findings(list("findings"))),
        section(
            "Core utilisation",
            &bars(list("core_utilisation"), "core", "pct")
        ),
        section(
            "Top tasks by CPU",
            &bars(list("top_tasks_cpu"), "task", "pct")
        ),
        section(
            "Longest execution slices",
            &table(
                list("exec_slice_max"),
                &[
                    ("Task", "task", false),
                    ("Runs", "runs", true),
                    ("Max", "max", true)
                ]
            )
        ),
        section(
            "Longest off-CPU gaps",
            &table(
                list("blocking_max"),
                &[
                    ("Task", "task", false),
                    ("Gaps", "gaps", true),
                    ("Max", "max", true)
                ]
            )
        ),
        section(
            "Most migrated tasks",
            &table(
                list("migrations_top"),
                &[
                    ("Task", "task", false),
                    ("Migrations", "migrations", true),
                    ("Cores", "dwell", false)
                ]
            )
        ),
        section(
            "Mutex / semaphore / queue objects",
            &table(
                list("sync_objects"),
                &[
                    ("Object", "object", false),
                    ("Status", "status", false),
                    ("Holds", "holds", true),
                    ("p95 hold", "p95_hold", true),
                    ("p99 hold", "p99_hold", true),
                    ("Max nest", "max_nest", true),
                    ("Waiters", "waiters", true),
                    ("Bounces", "bounces", true),
                    ("Bounce %", "bounce_pct", true),
                    ("Issues", "issues", true)
                ]
            )
        ),
        section(
            "Investigation findings",
            &investigation(list("investigation_findings"))
        ),
    ));

    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>BTF statistics — {title}</title><style>{CSS}</style></head><body><main>\
<h1>BTF statistics</h1>\
<div class=\"meta\"><span>Trace: <strong>{title}</strong></span><span>Scope: {scope}</span>\
<span>Span: {span}</span><span>Time scale: {ts}</span><span>Schema: {schema}</span>\
<span>{generator}</span><span>Generated: {generated}</span></div>\n\
{body}<footer><strong>Limitations.</strong> {limits}</footer></main></body></html>\n",
        title = esc(&trace_file),
        scope = esc(&scope_text),
        span = esc(&format!(
            "{} {}",
            text(field("span_ns")),
            text(get("time_scale"))
        )),
        ts = esc(&text(get("time_scale"))),
        schema = esc(&text(get("schema"))),
        generator = esc(&text(get("generator"))),
        generated = esc(&text(get("generated"))),
        limits = esc(LIMITATIONS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
        JsonValue::Object(members.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    #[test]
    fn text_is_escaped_and_numbers_grouped() {
        assert_eq!(
            esc("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#x27;"
        );
        assert_eq!(group("1234567"), "1,234,567");
        assert_eq!(group("-1234"), "-1,234");
        assert_eq!(group("12"), "12");
        assert_eq!(text(Some(&JsonValue::Float(85.0))), "85");
        assert_eq!(text(Some(&JsonValue::Float(15.237))), "15.24");
    }

    #[test]
    fn a_report_is_standalone_and_escapes_untrusted_names() {
        let payload = obj(vec![
            ("schema", JsonValue::Str("btf-viewer-stats/2".into())),
            (
                "trace_file",
                JsonValue::Str("<script>x</script>.btf".into()),
            ),
            ("time_scale", JsonValue::Str("us".into())),
            (
                "top_tasks_cpu",
                JsonValue::Array(vec![obj(vec![
                    ("task", JsonValue::Str("A&B".into())),
                    ("pct", JsonValue::Float(42.5)),
                ])]),
            ),
        ]);
        let html = stats_report_html(&payload);
        assert!(html.starts_with("<!doctype html>"));
        assert!(
            !html.contains("<script"),
            "no script, and names are escaped"
        );
        assert!(html.contains("&lt;script&gt;x&lt;/script&gt;.btf"));
        assert!(html.contains("A&amp;B") && html.contains("width:42.5%"));
        for banned in ["http://", "https://", "src=", "@import", "url("] {
            assert!(
                !html.contains(banned),
                "{banned} would make it non-standalone"
            );
        }
        assert!(html.contains("not a guarantee"), "limitations text");
    }
}
