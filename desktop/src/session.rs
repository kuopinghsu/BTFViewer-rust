//! Portable session state, schema v3 — the file V1 (Desktop and Web) writes
//! for "Export session" and V2 reads and writes the same way (TODO §28:
//! compatibility; `docs/v1-reference/03-portable-session-workspace-schema.md`).
//!
//! It holds one trace's *view*: cursors, bookmarks/annotations, the visible
//! time window, timeline options, the Find query and mode, and the pinned
//! task. It is not a setting (see `settings.rs`) and not the whole analysis
//! (the `.btfw` workspace embeds this same object as `state/view.json`;
//! V1 keeps a single field list for both, and so does this module).
//!
//! Import never trusts the file: every field is type-checked, out-of-range
//! values are ignored (and reported), and unknown versions are refused
//! rather than guessed at. V1 versions 1, 2 and 3 are accepted.
//!
//! `statsSectionCollapsed` is keyed by V1's section ids
//! (`sections::V1_SECTION_IDS`); V1 ids without a V2 section are ignored.
//!
//! Fields V1 has that V2 has no counterpart for yet (`tabFilters`,
//! `openPlot`, vertical orientation, grid/CPU-load toggles) are written as
//! V1's neutral defaults and ignored on import, so a V2-written session
//! still opens in V1.

use btf_analysis::find::FindMode;
use btf_analysis::sections::V1_SECTION_IDS;
use btf_report::json::JsonValue;

use crate::state::{Mark, MarkKind, State};
use crate::timeline::ViewMode;

/// V1's `SESSION_PORTABLE_VERSION`.
pub const SESSION_VERSION: i64 = 3;

/// What applying a session did besides the obvious.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The session asked for dark (`Some(true)`) or light mode.
    pub dark: Option<bool>,
    /// Things worth telling the user (name mismatch, ignored values).
    pub notes: Vec<String>,
}

fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(members.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn s(text: &str) -> JsonValue {
    JsonValue::Str(text.to_string())
}

/// The session for the open trace (`exported_at` is passed in so tests are
/// deterministic). `None` when nothing is open.
pub fn build(state: &State, exported_at: &str) -> Option<JsonValue> {
    let doc = state.doc.as_ref()?;
    let scale = state.scale.max(0.01) as f64;
    let marks: Vec<JsonValue> = state
        .marks
        .iter()
        .map(|m| {
            obj(vec![
                ("id", JsonValue::Int(m.id as i64)),
                ("ns", JsonValue::Int(m.t)),
                ("label", s(&m.text)),
                (
                    "type",
                    s(match m.kind {
                        MarkKind::Bookmark => "bookmark",
                        MarkKind::Annotation => "annotation",
                    }),
                ),
            ])
        })
        .collect();
    let pinned = state
        .task_focus
        .or(state.lock.map(|l| l.color))
        .and_then(|c| doc.trace.tasks.get(c as usize))
        .map_or(JsonValue::Null, |mk| s(mk));
    let collapsed = state
        .stats_panel
        .expanded_ids()
        .into_iter()
        .filter_map(|(id, on)| {
            let &(_, v1) = V1_SECTION_IDS.iter().find(|(v2, _)| *v2 == id)?;
            Some((v1.to_string(), JsonValue::Bool(!on)))
        })
        .collect();
    Some(obj(vec![
        ("version", JsonValue::Int(SESSION_VERSION)),
        ("traceName", s(&doc.name)),
        ("exportedAt", s(exported_at)),
        (
            "cursors",
            JsonValue::Array(
                state
                    .cursors
                    .iter()
                    .map(|&c| JsonValue::Int(c as i64))
                    .collect(),
            ),
        ),
        ("marks", JsonValue::Array(marks)),
        ("markNextId", JsonValue::Int(state.next_mark_id() as i64)),
        (
            "timelineViewport",
            obj(vec![
                ("timeStart", JsonValue::Int(state.vp.t0.round() as i64)),
                ("timeEnd", JsonValue::Int(state.vp.t1.round() as i64)),
                (
                    "scrollY",
                    JsonValue::Int((state.vp.scroll_px / scale).round() as i64),
                ),
                ("scrollX", JsonValue::Int(0)),
                (
                    "canvasW",
                    JsonValue::Int((state.px.0 as f64 / scale).round() as i64),
                ),
                (
                    "canvasH",
                    JsonValue::Int((state.px.1 as f64 / scale).round() as i64),
                ),
            ]),
        ),
        (
            "timelineOptions",
            obj(vec![
                (
                    "viewMode",
                    s(match state.mode {
                        ViewMode::Task => "task",
                        ViewMode::Core => "core",
                    }),
                ),
                ("orientation", s("h")),
                ("showGrid", JsonValue::Bool(true)),
                ("showSti", JsonValue::Bool(state.show_sti)),
                ("showCpuLoad", JsonValue::Bool(true)),
                ("darkMode", JsonValue::Bool(state.theme.is_dark())),
            ]),
        ),
        ("tabFilters", obj(vec![])),
        ("findQuery", s(state.find.query.trim())),
        (
            "findMode",
            s(state.find.mode.unwrap_or(FindMode::Contains).key()),
        ),
        ("pinnedHighlightKey", pinned),
        ("scopeToCursors", JsonValue::Bool(true)),
        ("openPlot", JsonValue::Null),
        ("statsSectionCollapsed", JsonValue::Object(collapsed)),
    ]))
}

fn int(v: Option<&JsonValue>) -> Option<i64> {
    match v? {
        JsonValue::Int(i) => Some(*i),
        JsonValue::Float(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 => {
            Some(*f as i64)
        }
        _ => None,
    }
}

/// Applies a session to `state` (a trace must be open). Refuses an unknown
/// version; otherwise applies every valid field and reports the rest.
pub fn apply(state: &mut State, data: &JsonValue) -> Result<Applied, String> {
    let JsonValue::Object(_) = data else {
        return Err("Invalid session file".into());
    };
    let version = int(data.get("version"));
    if !matches!(version, Some(1..=SESSION_VERSION)) {
        return Err(format!(
            "Unsupported session version: {}",
            version.map_or("missing".to_string(), |v| v.to_string())
        ));
    }
    let Some(doc) = state.doc.as_ref() else {
        return Err("Open a trace before loading a session".into());
    };
    let mut out = Applied::default();
    let (lo, hi) = (doc.index.time_min, doc.index.time_max);
    let name = data
        .get("traceName")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if !name.is_empty() && name != doc.name {
        out.notes
            .push(format!("Session is for \"{name}\" (current: {})", doc.name));
    }
    let known_tasks = doc.trace.tasks.clone();

    state.begin_session_restore();

    // Cursors (V1 pads with nulls up to its cursor limit).
    let mut dropped = 0usize;
    let mut cursors: Vec<f64> = Vec::new();
    for c in data.get("cursors").map_or(&[][..], JsonValue::as_array) {
        match (c, int(Some(c))) {
            (JsonValue::Null, _) => {}
            (_, Some(t)) => cursors.push(t as f64),
            _ => dropped += 1,
        }
    }
    cursors.sort_by(|a, b| a.total_cmp(b));
    state.cursors = cursors;

    // Marks.
    let mut marks = Vec::new();
    let mut max_id = 0u32;
    for m in data.get("marks").map_or(&[][..], JsonValue::as_array) {
        let kind = match m.get("type").and_then(JsonValue::as_str) {
            Some("bookmark") => MarkKind::Bookmark,
            Some("annotation") => MarkKind::Annotation,
            _ => {
                dropped += 1;
                continue;
            }
        };
        let (Some(t), Some(id)) = (int(m.get("ns")), int(m.get("id"))) else {
            dropped += 1;
            continue;
        };
        let id = id.clamp(0, u32::MAX as i64) as u32;
        max_id = max_id.max(id);
        marks.push(Mark {
            id,
            kind,
            t: t.clamp(lo, hi.max(lo)),
            text: m
                .get("label")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .chars()
                .take(4096)
                .collect(),
        });
    }
    marks.sort_by_key(|m| (m.t, m.id));
    state.marks = marks;
    let next = int(data.get("markNextId"))
        .unwrap_or(0)
        .clamp(0, u32::MAX as i64) as u32;
    state.set_next_mark_id(next.max(max_id.saturating_add(1)).max(1));

    // Timeline options.
    if let Some(opts) = data.get("timelineOptions") {
        match opts.get("viewMode").and_then(JsonValue::as_str) {
            Some("core") => state.mode = ViewMode::Core,
            Some("task") => state.mode = ViewMode::Task,
            _ => {}
        }
        if let Some(JsonValue::Bool(b)) = opts.get("showSti") {
            state.show_sti = *b;
        }
        if let Some(JsonValue::Bool(b)) = opts.get("darkMode") {
            out.dark = Some(*b);
        }
    }

    // Viewport.
    if let Some(vp) = data.get("timelineViewport") {
        match (int(vp.get("timeStart")), int(vp.get("timeEnd"))) {
            (Some(a), Some(b)) if b > a => {
                state.vp.t0 = a as f64;
                state.vp.t1 = b as f64;
            }
            (None, None) => {}
            _ => out.notes.push("Ignored an invalid viewport range".into()),
        }
        if let Some(y) = int(vp.get("scrollY")) {
            state.vp.scroll_px = (y.max(0) as f64) * state.scale as f64;
        }
    }

    // Find and the pinned task.
    let query = data
        .get("findQuery")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let mode = FindMode::parse(
        data.get("findMode")
            .and_then(JsonValue::as_str)
            .unwrap_or(""),
    );
    state.set_find(query, mode);
    state.task_focus = data
        .get("pinnedHighlightKey")
        .and_then(JsonValue::as_str)
        .and_then(|k| known_tasks.iter().position(|t| t == k))
        .map(|i| i as u32);

    if let Some(JsonValue::Object(members)) = data.get("statsSectionCollapsed") {
        let ids = members
            .iter()
            .filter_map(|(k, v)| {
                let JsonValue::Bool(collapsed) = v else {
                    return None;
                };
                let &(v2, _) = V1_SECTION_IDS.iter().find(|(_, v1)| v1 == k)?;
                Some((v2.to_string(), !collapsed))
            })
            .collect();
        state.stats_panel.set_expanded_ids(ids);
    }

    if dropped > 0 {
        out.notes
            .push(format!("Ignored {dropped} invalid session entries"));
    }
    state.clamp_scroll();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::state as open_state;

    #[test]
    fn a_session_round_trips_through_json() {
        let mut a = open_state();
        a.cursors = vec![150.0, 550.0];
        a.key("b", false, false); // a bookmark at the view center
        a.mode = ViewMode::Core;
        a.show_sti = false;
        a.vp.t0 = 200.0;
        a.vp.t1 = 640.0;
        a.set_find("a", FindMode::Contains);
        a.task_focus = Some(1);
        a.toggle_dock(crate::state::Dock::Statistics);
        let cpu = a
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "task_cpu")
            .unwrap();
        a.stats_panel.toggle_expanded(cpu);
        let json = build(&a, "2026-01-01T00:00:00Z").unwrap();
        let collapsed = json.get("statsSectionCollapsed").unwrap();
        assert_eq!(collapsed.get("tasks"), Some(&JsonValue::Bool(false)));
        assert_eq!(collapsed.get("cores"), Some(&JsonValue::Bool(false)));
        assert_eq!(collapsed.get("exec"), Some(&JsonValue::Bool(true)));
        let text = json.to_pretty_string();
        // The file V1 would read: version 3 and V1's key set.
        for key in [
            "version",
            "traceName",
            "cursors",
            "marks",
            "markNextId",
            "timelineViewport",
            "timelineOptions",
            "tabFilters",
            "findQuery",
            "findMode",
            "pinnedHighlightKey",
            "scopeToCursors",
            "openPlot",
            "statsSectionCollapsed",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        let mut b = open_state();
        let applied = apply(&mut b, &JsonValue::parse(&text).unwrap()).unwrap();
        assert_eq!(applied.dark, Some(true));
        assert!(applied.notes.is_empty(), "{:?}", applied.notes);
        assert_eq!(b.cursors, a.cursors);
        assert_eq!(b.marks, a.marks);
        assert_eq!((b.vp.t0, b.vp.t1), (200.0, 640.0));
        assert_eq!((b.mode, b.show_sti), (ViewMode::Core, false));
        assert_eq!(b.find.query, "a");
        assert_eq!(b.task_focus, Some(1));
        // Applied when Statistics is first computed.
        b.toggle_dock(crate::state::Dock::Statistics);
        assert!(b.stats_panel.is_expanded(cpu));
        assert_eq!(b.stats_panel.expanded_ids(), a.stats_panel.expanded_ids());
    }

    #[test]
    fn hostile_or_foreign_sessions_are_validated() {
        let mut s = open_state();
        for (bad, why) in [
            ("[]", "not an object"),
            (r#"{"version":9}"#, "future version"),
            (r#"{}"#, "no version"),
            (r#"{"version":"3"}"#, "wrong type"),
        ] {
            assert!(
                apply(&mut s, &JsonValue::parse(bad).unwrap()).is_err(),
                "{why}"
            );
        }
        let data = JsonValue::parse(
            r#"{"version":2,"traceName":"other.btf",
                "cursors":[null,300,"x",1e30,500],
                "marks":[{"id":7,"ns":99999,"label":"far","type":"bookmark"},
                         {"id":"z","ns":1,"type":"bookmark"},
                         {"id":1,"ns":300,"type":"weird"}],
                "markNextId":2,
                "timelineViewport":{"timeStart":500,"timeEnd":100},
                "pinnedHighlightKey":"NoSuchTask"}"#,
        )
        .unwrap();
        let applied = apply(&mut s, &data).unwrap();
        assert_eq!(
            s.cursors,
            [300.0, 500.0],
            "nulls are padding; bad entries dropped"
        );
        assert_eq!(s.marks.len(), 1);
        assert_eq!(s.marks[0].t, 700, "clamped into the trace");
        assert_eq!(s.next_mark_id(), 8, "never reuses an existing id");
        assert_eq!(
            (s.vp.t0, s.vp.t1),
            (0.0, 1000.0),
            "an inverted range is ignored"
        );
        assert_eq!(s.task_focus, None);
        assert!(applied.notes.iter().any(|n| n.contains("other.btf")));
        assert!(applied.notes.iter().any(|n| n.contains("viewport")));
        assert!(applied.notes.iter().any(|n| n.contains("Ignored")));
    }

    #[test]
    fn loading_a_session_is_one_undo_step() {
        let mut s = open_state();
        s.cursors = vec![400.0];
        let data = JsonValue::parse(r#"{"version":3,"cursors":[100,200]}"#).unwrap();
        apply(&mut s, &data).unwrap();
        assert_eq!(s.cursors, [100.0, 200.0]);
        s.undo();
        assert_eq!(s.cursors, [400.0]);
    }
}
