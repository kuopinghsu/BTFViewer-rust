//! Investigation JSON, text and HTML (TODO §18, §21). The model and every
//! rule live in `btf_analysis::investigation`; this module maps it to and
//! from V1's `btf-viewer-investigation/2` files and renders exports.
//!
//! Reading follows V1's `load_investigation`: a document that is not a JSON
//! object (or not JSON at all) becomes a blank investigation, unknown
//! top-level keys are preserved, and every value is coerced the way Python's
//! `str(x or "")` / `int(...)` would. Writing is `json.dumps(sort_keys=True,
//! indent=2)`, so a file V1 wrote reads and re-writes byte-identically.
//!
//! One deliberate difference: `trace_identity` is a fixed five-field record
//! here (`file`, `hash`, `time_scale`, `event_count`, `span`); V1 stores a
//! free-form dict. A blank identity is written as `{}` like V1; a partial one
//! gains its missing fields on write.

use btf_analysis::investigation::{
    BookmarkType, BrokenReferences, EvidenceCard, Extra, Investigation, Num, RawBookmark, RawCard,
    RawInvestigation, RawLink, RawRef, Ref, RefKind, TraceIdentity, SCHEMA,
};

use crate::json::JsonValue;

fn s(v: &str) -> JsonValue {
    JsonValue::Str(v.to_string())
}

fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        members
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn range_json(r: (i64, i64)) -> JsonValue {
    obj(vec![
        ("start", JsonValue::Int(r.0)),
        ("end", JsonValue::Int(r.1)),
    ])
}

fn ref_json(r: &Ref) -> JsonValue {
    let mut m = vec![("kind", s(r.kind.key())), ("label", s(&r.label))];
    match r.kind {
        RefKind::Finding => m.push(("rule_id", s(r.rule_id.as_deref().unwrap_or("")))),
        RefKind::Metric => m.push(("metric", s(r.metric.as_deref().unwrap_or("")))),
        RefKind::Entity => m.push(("entity", s(r.entity.as_deref().unwrap_or("")))),
        RefKind::Range | RefKind::Evidence => {
            if let Some(range) = r.range {
                m.push(("range", range_json(range)));
            }
            if let Some(t) = r.time {
                m.push(("time", JsonValue::Int(t)));
            }
        }
    }
    obj(m)
}

fn num_json(n: Option<Num>) -> JsonValue {
    match n {
        None => JsonValue::Null,
        Some(Num::Int(i)) => JsonValue::Int(i),
        Some(Num::Float(f)) => JsonValue::Float(f),
    }
}

fn card_json(c: &EvidenceCard) -> JsonValue {
    obj(vec![
        ("source", s(c.source.label())),
        ("kind", s(c.kind.key())),
        ("author", s(c.author.key())),
        ("trace_id", s(&c.trace_id)),
        ("task", s(&c.task)),
        ("core", s(&c.core)),
        ("unit", s(&c.unit)),
        ("hypothesis_id", s(&c.hypothesis_id)),
        ("created_at", s(&c.created_at)),
        ("updated_at", s(&c.updated_at)),
        ("value", num_json(c.value)),
        ("scope", c.scope.map_or(JsonValue::Null, range_json)),
    ])
}

fn identity_json(i: &TraceIdentity) -> JsonValue {
    if *i == TraceIdentity::default() {
        return obj(vec![]);
    }
    obj(vec![
        ("file", s(&i.file)),
        ("hash", s(&i.hash)),
        ("time_scale", s(&i.time_scale)),
        ("event_count", JsonValue::Int(i.event_count)),
        ("span", i.span.map_or(JsonValue::Null, range_json)),
    ])
}

/// The investigation as a JSON value (V1's dict).
pub fn investigation_to_json(inv: &Investigation) -> JsonValue {
    let mut m: Vec<(String, JsonValue)> = inv
        .extra
        .iter()
        .filter_map(|(k, v)| JsonValue::parse(v).ok().map(|v| (k.clone(), v)))
        .collect();
    let mut set = |k: &str, v: JsonValue| {
        m.retain(|(key, _)| key != k);
        m.push((k.to_string(), v));
    };
    set("schema", s(SCHEMA));
    set("title", s(&inv.title));
    set("trace_identity", identity_json(&inv.trace_identity));
    set(
        "analysis_range",
        inv.analysis_range.map_or(JsonValue::Null, range_json),
    );
    set(
        "bookmarks",
        JsonValue::Array(
            inv.bookmarks
                .iter()
                .map(|b| {
                    let mut row = vec![
                        ("id", s(&b.id)),
                        ("type", s(b.btype.key())),
                        ("title", s(&b.title)),
                        ("note", s(&b.note)),
                        (
                            "refs",
                            JsonValue::Array(b.refs.iter().map(ref_json).collect()),
                        ),
                        ("seq", JsonValue::Int(b.seq)),
                    ];
                    if let Some(card) = &b.evidence {
                        row.push(("evidence", card_json(card)));
                    }
                    obj(row)
                })
                .collect(),
        ),
    );
    set(
        "links",
        JsonValue::Array(
            inv.links
                .iter()
                .map(|l| {
                    obj(vec![
                        ("from", s(&l.from)),
                        ("to", s(&l.to)),
                        ("relation", s(l.relation.key())),
                    ])
                })
                .collect(),
        ),
    );
    set("conclusion", s(&inv.conclusion));
    set(
        "unresolved_questions",
        JsonValue::Array(inv.unresolved_questions.iter().map(|q| s(q)).collect()),
    );
    set("status", s(inv.status.key()));
    set("updated_at", s(&inv.updated_at));
    set("next_seq", JsonValue::Int(inv.next_seq));
    JsonValue::Object(m)
}

/// V1 `dump_investigation`: sorted keys, 2-space indent, no trailing newline.
pub fn dump_investigation(inv: &Investigation) -> String {
    investigation_to_json(inv).to_pretty_string()
}

// -------------------------------------------------------------------- read

/// Python truthiness of a JSON value.
fn truthy(v: &JsonValue) -> bool {
    match v {
        JsonValue::Null => false,
        JsonValue::Bool(b) => *b,
        JsonValue::Int(i) => *i != 0,
        JsonValue::Float(f) => *f != 0.0,
        JsonValue::Str(x) => !x.is_empty(),
        JsonValue::Array(a) => !a.is_empty(),
        JsonValue::Object(o) => !o.is_empty(),
    }
}

/// `str(x)` for a JSON value (Python spellings for booleans and None).
fn py_str(v: &JsonValue) -> String {
    match v {
        JsonValue::Str(x) => x.clone(),
        JsonValue::Bool(true) => "True".into(),
        JsonValue::Bool(false) => "False".into(),
        JsonValue::Null => "None".into(),
        other => other.to_compact_string(),
    }
}

/// `str(v.get(key) or "")`.
fn text(v: &JsonValue, key: &str) -> String {
    v.get(key)
        .filter(|x| truthy(x))
        .map_or(String::new(), py_str)
}

/// `int(x)` as V1 does for ids and times: ints, integral or fractional
/// floats (truncated) and numeric strings; anything else is `None`.
fn to_int(v: Option<&JsonValue>) -> Option<i64> {
    match v? {
        JsonValue::Int(i) => Some(*i),
        JsonValue::Float(f) if f.is_finite() && f.abs() < 9.0e18 => Some(f.trunc() as i64),
        JsonValue::Str(x) => x.trim().parse::<i64>().ok().or_else(|| {
            x.trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite() && f.abs() < 9.0e18)
                .map(|f| f.trunc() as i64)
        }),
        JsonValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// `{"start": a, "end": b}` with both present.
fn range_of(v: Option<&JsonValue>) -> Option<(i64, i64)> {
    let v = v?;
    let (a, b) = (v.get("start")?, v.get("end")?);
    if matches!(a, JsonValue::Null) || matches!(b, JsonValue::Null) {
        return None;
    }
    Some((to_int(Some(a))?, to_int(Some(b))?))
}

fn raw_ref(v: &JsonValue) -> RawRef {
    let opt = |k: &str| v.get(k).filter(|x| truthy(x)).map(py_str);
    RawRef {
        kind: text(v, "kind"),
        label: text(v, "label"),
        rule_id: opt("rule_id"),
        id: opt("id"),
        metric: opt("metric"),
        entity: opt("entity"),
        range: range_of(v.get("range")),
        time: v
            .get("time")
            .filter(|t| !matches!(t, JsonValue::Null))
            .and_then(|t| to_int(Some(t))),
    }
}

fn raw_card(v: &JsonValue) -> RawCard {
    let value = match v.get("value") {
        Some(JsonValue::Int(i)) => Some(Num::Int(*i)),
        Some(JsonValue::Float(f)) => Some(Num::Float(*f)),
        Some(JsonValue::Str(x)) if !x.trim().is_empty() => x
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(Num::Float),
        _ => None,
    };
    RawCard {
        source: text(v, "source").trim().to_string(),
        kind: text(v, "kind").trim().to_string(),
        author: text(v, "author").trim().to_string(),
        trace_id: text(v, "trace_id"),
        task: text(v, "task"),
        core: text(v, "core"),
        unit: text(v, "unit"),
        hypothesis_id: text(v, "hypothesis_id"),
        created_at: text(v, "created_at"),
        updated_at: text(v, "updated_at"),
        value,
        scope: range_of(v.get("scope")),
    }
}

fn raw_identity(v: Option<&JsonValue>) -> TraceIdentity {
    let Some(v @ JsonValue::Object(_)) = v else {
        return TraceIdentity::default();
    };
    TraceIdentity {
        file: text(v, "file"),
        hash: text(v, "hash"),
        time_scale: text(v, "time_scale"),
        event_count: to_int(v.get("event_count")).unwrap_or(0),
        span: range_of(v.get("span")),
    }
}

const KNOWN_KEYS: [&str; 11] = [
    "schema",
    "title",
    "trace_identity",
    "analysis_range",
    "bookmarks",
    "links",
    "conclusion",
    "unresolved_questions",
    "status",
    "updated_at",
    "next_seq",
];

/// V1 `load_investigation` over a JSON value.
pub fn investigation_from_json(v: &JsonValue) -> Investigation {
    if !matches!(v, JsonValue::Object(_)) {
        return Investigation::from_raw(RawInvestigation::default());
    }
    let bookmarks = v
        .get("bookmarks")
        .map_or(&[][..], JsonValue::as_array)
        .iter()
        .filter(|b| matches!(b, JsonValue::Object(_)))
        .map(|b| RawBookmark {
            id: text(b, "id").trim().to_string(),
            btype: text(b, "type").trim().to_lowercase(),
            title: text(b, "title"),
            note: text(b, "note"),
            refs: b
                .get("refs")
                .map_or(&[][..], JsonValue::as_array)
                .iter()
                .map(raw_ref)
                .collect(),
            seq: b
                .get("seq")
                .filter(|x| truthy(x))
                .and_then(|x| to_int(Some(x)))
                .unwrap_or(0),
            evidence: match b.get("evidence") {
                Some(e @ JsonValue::Object(_)) => Some(raw_card(e)),
                _ => None,
            },
        })
        .collect();
    let links = v
        .get("links")
        .map_or(&[][..], JsonValue::as_array)
        .iter()
        .filter(|l| matches!(l, JsonValue::Object(_)))
        .map(|l| RawLink {
            from: text(l, "from"),
            to: text(l, "to"),
            relation: text(l, "relation"),
        })
        .collect();
    let extra: Extra = match v {
        JsonValue::Object(m) => m
            .iter()
            .filter(|(k, _)| !KNOWN_KEYS.contains(&k.as_str()))
            .map(|(k, val)| (k.clone(), val.to_compact_string()))
            .collect(),
        _ => Vec::new(),
    };
    Investigation::from_raw(RawInvestigation {
        title: text(v, "title"),
        trace_identity: raw_identity(v.get("trace_identity")),
        analysis_range: range_of(v.get("analysis_range")),
        bookmarks,
        links,
        conclusion: text(v, "conclusion"),
        unresolved_questions: v
            .get("unresolved_questions")
            .map_or(&[][..], JsonValue::as_array)
            .iter()
            .map(py_str)
            .collect(),
        status: text(v, "status"),
        updated_at: text(v, "updated_at"),
        extra,
    })
}

/// V1 `load_investigation(str)`: text that is not JSON becomes a blank
/// investigation rather than an error.
pub fn load_investigation_text(text: &str) -> Investigation {
    JsonValue::parse(text)
        .map(|v| investigation_from_json(&v))
        .unwrap_or_else(|_| Investigation::from_raw(RawInvestigation::default()))
}

// ------------------------------------------------------------------ export

fn esc(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

const CSS: &str = "\
:root{--bg:#fbfbfc;--panel:#fff;--text:#1f2328;--muted:#5c6370;--line:#d8dde4;--accent:#2f6fde;--warn:#b26a00;--crit:#c2362b;--ok:#1a7f37}\
@media (prefers-color-scheme:dark){:root{--bg:#1e2127;--panel:#252930;--text:#d7dae0;--muted:#8b93a1;--line:#343944;--accent:#4c8bf5;--warn:#e0a13a;--crit:#ef6b5f;--ok:#56d364}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}\
main{max-width:900px;margin:0 auto;padding:24px 16px 48px}h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:0 0 10px}\
.muted{color:var(--muted)}.meta{color:var(--muted);font-size:13px;margin-bottom:16px}.card{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:14px 16px;margin-bottom:14px}\
.item{border-top:1px solid var(--line);padding:8px 0}.item:first-of-type{border-top:0}.item p{margin:2px 0 0}\
.badge{display:inline-block;padding:1px 8px;border-radius:10px;font-size:11px;font-weight:600;border:1px solid currentColor;text-transform:uppercase;letter-spacing:.03em;margin-right:6px}\
.measured{color:var(--ok)}.derived,.heuristic,.estimate{color:var(--accent)}.note,.stale{color:var(--warn)}.contradicted{color:var(--crit)}\
.empty{color:var(--muted);font-style:italic;margin:0}footer{color:var(--muted);font-size:12px;margin-top:20px}@media print{body{background:#fff;color:#000}.card{break-inside:avoid}}";

/// Standalone HTML export: the four-part story (Issue, Evidence, Reasoning,
/// Conclusion), facts kept apart from interpretation, measured cards marked
/// as such, stale references flagged (never hidden).
pub fn investigation_html(
    inv: &Investigation,
    generator: &str,
    generated: &str,
    broken: Option<&BrokenReferences>,
) -> String {
    let mut body = String::new();
    if let Some(b) = broken.filter(|b| b.stale_trace || !b.issues.is_empty()) {
        body.push_str("<section class=\"card\"><h2>Stale references</h2>");
        if b.stale_trace {
            body.push_str("<p class=\"stale\">The trace differs from the one this investigation was made on; timestamps, ranges and findings may not line up.</p>");
        }
        for i in &b.issues {
            body.push_str(&format!(
                "<p class=\"stale\">{} — {} ({})</p>",
                esc(&i.bookmark_id),
                esc(&i.reason),
                i.kind.key()
            ));
        }
        body.push_str("</section>");
    }
    for sec in inv.sections(broken) {
        body.push_str(&format!(
            "<section class=\"card\"><h2>{}</h2>",
            esc(sec.title)
        ));
        if sec.items.is_empty() {
            body.push_str("<p class=\"empty\">Nothing recorded</p>");
        }
        for it in &sec.items {
            body.push_str("<div class=\"item\">");
            if let Some(role) = &it.role {
                body.push_str(&format!("<span class=\"badge\">{}</span>", esc(role)));
            }
            if let Some(card) = &it.card {
                let cls = match card.kind.key() {
                    "" => "note",
                    k => k,
                };
                body.push_str(&format!(
                    "<span class=\"badge {cls}\">{}</span>",
                    esc(card.kind.label())
                ));
            }
            if let Some(st) = &it.status {
                let cls = if st == "contradicted" {
                    "contradicted"
                } else {
                    ""
                };
                body.push_str(&format!("<span class=\"badge {cls}\">{}</span>", esc(st)));
            }
            if it.stale {
                body.push_str("<span class=\"badge stale\">stale</span>");
            }
            body.push_str(&format!("<strong>{}</strong>", esc(&it.text)));
            if !it.note.is_empty() {
                body.push_str(&format!("<p>{}</p>", esc(&it.note)));
            }
            body.push_str("</div>");
        }
        body.push_str("</section>");
    }
    let chains = inv.conclusion_chains();
    if !chains.is_empty() {
        body.push_str("<section class=\"card\"><h2>Conclusion → evidence</h2>");
        for c in &chains {
            body.push_str(&format!(
                "<div class=\"item\"><strong>{}</strong>",
                esc(&c.title)
            ));
            if c.grounded {
                let list: Vec<String> = c
                    .evidence
                    .iter()
                    .map(|e| format!("{} ({})", esc(&e.title), e.btype.key()))
                    .collect();
                body.push_str(&format!("<p>{}</p>", list.join("; ")));
            } else {
                body.push_str(
                    "<p class=\"stale\">Not grounded: no linked or shared-reference evidence.</p>",
                );
            }
            body.push_str("</div>");
        }
        body.push_str("</section>");
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Investigation — {t}</title><style>{CSS}</style></head><body><main><h1>{t}</h1><div class=\"meta\">Status: {st} · Schema: {schema} · {gen} · Generated: {when}</div>{body}<footer><strong>Limitations.</strong> {lim} Notes, hypotheses and conclusions are authored text, not measured data.</footer></main></body></html>\n",
        t = esc(if inv.title.is_empty() { "Investigation" } else { &inv.title }),
        st = esc(inv.status.label()),
        schema = SCHEMA,
        gen = esc(generator),
        when = esc(generated),
        lim = esc(crate::html::LIMITATIONS),
    )
}

/// A short plain-text summary (the CLI's default view).
pub fn investigation_text(inv: &Investigation, broken: Option<&BrokenReferences>) -> String {
    let mut out = format!(
        "Investigation: {}\nStatus: {}\n",
        if inv.title.is_empty() {
            "(untitled)"
        } else {
            &inv.title
        },
        inv.status.label()
    );
    for sec in inv.sections(broken) {
        out.push_str(&format!("\n{}\n", sec.title));
        if sec.items.is_empty() {
            out.push_str("  —\n");
        }
        for it in sec.items {
            let mut tags = Vec::new();
            if let Some(r) = &it.role {
                tags.push(r.clone());
            }
            if let Some(c) = &it.card {
                tags.push(c.kind.label().to_string());
            }
            if let Some(st) = &it.status {
                tags.push(st.clone());
            }
            if it.stale {
                tags.push("STALE".into());
            }
            let tag = if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join(", "))
            };
            out.push_str(&format!("  - {}{tag}\n", it.text));
            if !it.note.is_empty() {
                out.push_str(&format!("      {}\n", it.note));
            }
        }
    }
    let _ = BookmarkType::ALL;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_analysis::investigation::{BookmarkType, LinkRelation};

    #[test]
    fn a_document_round_trips_byte_for_byte() {
        let mut inv = Investigation::new(
            "Why is Med late?",
            TraceIdentity {
                file: "t.btf".into(),
                hash: "0123456789abcdef".into(),
                time_scale: "us".into(),
                event_count: 42,
                span: Some((100, 900)),
            },
            Some((200, 400)),
        );
        let a = inv.add_bookmark(
            BookmarkType::Supporting,
            "Med blocked",
            "long gap",
            vec![
                Ref::finding("blocking", "Blocking"),
                Ref::range(250, 300, "w"),
            ],
            "",
            Some(RawCard {
                kind: "measured".into(),
                value: Some(Num::Int(5)),
                scope: Some((250, 300)),
                ..RawCard::default()
            }),
        );
        let h = inv.add_bookmark(BookmarkType::Hypothesis, "Inversion", "", vec![], "", None);
        inv.link(&a, &h, LinkRelation::Supports);
        inv.add_question("Repeat?");
        let text = dump_investigation(&inv);
        let back = load_investigation_text(&text);
        assert_eq!(dump_investigation(&back), text);
        assert_eq!(back, inv, "the model survives a round trip unchanged");
        assert!(
            text.contains("\"value\": 5\n"),
            "an int value stays an int: {text}"
        );
        assert!(text.contains("\"schema\": \"btf-viewer-investigation/2\""));
        assert!(!text.ends_with('\n'), "json.dumps has no trailing newline");
    }

    #[test]
    fn blank_and_hostile_input_becomes_a_valid_investigation() {
        for bad in [
            "",
            "nope",
            "[]",
            "5",
            "\"x\"",
            "{\"bookmarks\": 7, \"links\": {\"a\":1}}",
        ] {
            let inv = load_investigation_text(bad);
            assert!(inv.bookmarks.is_empty(), "{bad:?}");
            assert_eq!(inv.next_seq, 1);
        }
        // A blank identity is `{}` exactly like V1.
        assert!(
            dump_investigation(&load_investigation_text("{}")).contains("\"trace_identity\": {}")
        );
    }

    /// Every file in `tests/investigation/inputs` loads and re-dumps to
    /// exactly what live V1 wrote (`expected/`).
    #[test]
    fn v1_files_load_and_dump_byte_for_byte() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/investigation");
        let mut checked = 0;
        for entry in std::fs::read_dir(root.join("inputs")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_owned();
            let input = std::fs::read_to_string(&path).unwrap();
            let expected = std::fs::read_to_string(root.join("expected").join(&name)).unwrap();
            assert_eq!(
                dump_investigation(&load_investigation_text(&input)),
                expected,
                "{}",
                name.to_string_lossy()
            );
            // Not asserted: reloading the normalized output is stable. It is
            // not in V1 either — `next_seq` is derived from the *raw* `seq`
            // values, and repaired bookmarks get position-based ones, so a
            // second load can raise it by a step (checked against live V1).
            checked += 1;
        }
        assert!(checked >= 13, "corpus shrank: {checked}");
    }

    #[test]
    fn a_v1_file_with_a_forged_measured_card_is_downgraded_on_load() {
        // `api.json` contains an AI-authored card claiming `measured` and a
        // measured card with no measured reference; V1 repaired both.
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/investigation");
        let inv = load_investigation_text(
            &std::fs::read_to_string(root.join("inputs/api.json")).unwrap(),
        );
        let kind_of = |title: &str| {
            inv.bookmarks
                .iter()
                .find(|b| b.title == title)
                .and_then(|b| b.evidence.as_ref())
                .map(|c| (c.kind, c.author))
                .unwrap()
        };
        use btf_analysis::investigation::{Author, EvidenceKind};
        assert_eq!(
            kind_of("AI claims measured"),
            (EvidenceKind::Unclassified, Author::Ai)
        );
        assert_eq!(
            kind_of("no refs measured"),
            (EvidenceKind::Derived, Author::User)
        );
        assert_eq!(kind_of("Low held mutex 8 ms").0, EvidenceKind::Measured);
    }

    #[test]
    fn python_style_coercions_and_unknown_keys() {
        let inv = load_investigation_text(
            r#"{"title": 123, "conclusion": null, "future_field": {"a": [1, 2]},
                "unresolved_questions": ["a", 5, "", null],
                "bookmarks": [{"id": 9, "type": "Hypothesis", "seq": "3", "note": false,
                               "refs": [{"kind": "range", "range": {"start": "5", "end": 9.9}, "time": "7.5"}]}]}"#,
        );
        assert_eq!(inv.title, "123");
        assert_eq!(inv.conclusion, "");
        // V1: `str(q).strip()`, keeping the non-empty ones — `None` → "None".
        assert_eq!(inv.unresolved_questions, ["a", "5", "None"]);
        let b = &inv.bookmarks[0];
        assert_eq!(
            (b.id.as_str(), b.btype, b.seq),
            ("9", BookmarkType::Hypothesis, 3)
        );
        assert_eq!(b.note, "", "a falsy note is empty");
        assert_eq!(
            b.refs[0].range,
            Some((5, 9)),
            "\"5\" and 9.9 truncate like int()"
        );
        assert_eq!(b.refs[0].time, Some(7));
        // Unknown top-level keys survive a write.
        let out = dump_investigation(&inv);
        assert!(
            out.contains("\"future_field\"") && out.contains("\"a\": [\n"),
            "{out}"
        );
    }
}
