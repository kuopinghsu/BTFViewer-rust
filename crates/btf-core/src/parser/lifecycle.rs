//! Task-creation signal collection and per-task lifecycle summary rows —
//! part of V1's own post-processing. Port of the `_task_create_raw`
//! / `_task_create_pri_raw` collection in `_parse_btf`'s own initial scan
//! (raw-name level), the `_task_create_times` / `_task_create_repr`
//! merge-key index built from it during post-processing, and
//! `_task_lifecycle_rows` (a report/query function read from already-built
//! trace state, not
//! itself a "build" step — unlike [`super::sync`]/[`super::priority`]'s
//! `build_*` functions, this crate's counterpart is a plain function over
//! already-reconstructed data, ported here under the same module since
//! nothing else needs [`TaskCreateSignals`]/[`TaskCreateIndex`]).

use std::collections::HashMap;

use crate::format::priority::parse_create_priority;
use crate::format::task_name::{task_display_name, task_merge_key};

use super::migrations::segments_by_merge_key;
use super::segments::Segment;
use super::Events;
use crate::symbols::SymbolTable;

/// Raw-entity-name-level task-creation signals, collected from every `T`
/// event's note text in one pass — port of `_task_create_raw` /
/// `_task_create_pri_raw`. A raw name is recorded the first time either
/// signal fires for it (a bare `"task_create"` note, or a `"create
/// pri:N"` note); `pri_order`/`base_pri` only ever gets entries from the
/// latter. Both `*_order` lists preserve first-seen order (needed
/// downstream wherever multiple raw names collapsing to the same merge
/// key must pick a deterministic "first one wins" representative/value —
/// matching Python's insertion-ordered `dict`, without pulling in an
/// ordered-map dependency for it).
#[derive(Debug, Clone, Default)]
pub struct TaskCreateSignals {
    pub time_order: Vec<String>,
    pub times: HashMap<String, i64>,
    pub pri_order: Vec<String>,
    pub base_pri: HashMap<String, i64>,
}

/// Scans every `T`-type event's note text for a task-creation signal.
/// Port of the `if ev_type == "T": ...` block in `_parse_btf`'s own
/// initial scan that populates `_task_create_raw`/`_task_create_pri_raw`.
pub fn scan_task_create_signals(events: &Events) -> TaskCreateSignals {
    let mut out = TaskCreateSignals::default();
    for ev in events.of_type("T") {
        let is_bare_create = &**ev.note == "task_create";
        let create_pri = parse_create_priority(ev.note);

        if is_bare_create && !out.times.contains_key(&**ev.target) {
            out.times.insert(ev.target.to_string(), ev.time);
            out.time_order.push(ev.target.to_string());
        }
        if let Some(pri) = create_pri {
            if !out.times.contains_key(&**ev.target) {
                out.times.insert(ev.target.to_string(), ev.time);
                out.time_order.push(ev.target.to_string());
            }
            if !out.base_pri.contains_key(&**ev.target) {
                out.base_pri.insert(ev.target.to_string(), pri);
                out.pri_order.push(ev.target.to_string());
            }
        }
    }
    out
}

/// Merge-key-level task-creation index: earliest creation time per merge
/// key (across every raw name that collapses to it) and a first-seen raw
/// representative name. Port of the `_task_create_times`/
/// `_task_create_repr` construction loop in `_parse_btf`.
#[derive(Debug, Clone, Default)]
pub struct TaskCreateIndex {
    pub times: HashMap<String, i64>,
    pub repr: HashMap<String, String>,
}

pub fn build_task_create_index(signals: &TaskCreateSignals) -> TaskCreateIndex {
    let mut out = TaskCreateIndex::default();
    for raw in &signals.time_order {
        let time = signals.times[raw];
        let mk = task_merge_key(raw);
        out.times
            .entry(mk.clone())
            .and_modify(|t| {
                if time < *t {
                    *t = time;
                }
            })
            .or_insert(time);
        out.repr.entry(mk).or_insert_with(|| raw.clone());
    }
    out
}

/// `^(create|delete|suspend|resume)\b`, case-insensitive. Port of
/// `_LIFECYCLE_NOTE_RE`. The four keywords start with distinct letters,
/// so — same reasoning as `sync`'s six actions — at most one can ever
/// prefix-match. Returns the matched keyword and its byte length (to
/// slice off the rest of the note), or `None`.
fn match_lifecycle_action(note: &str) -> Option<(&'static str, usize)> {
    const KEYWORDS: [&str; 4] = ["create", "delete", "suspend", "resume"];
    for &kw in &KEYWORDS {
        if note.len() < kw.len() || !note.as_bytes()[..kw.len()].eq_ignore_ascii_case(kw.as_bytes())
        {
            continue;
        }
        let boundary_ok = match note.as_bytes().get(kw.len()) {
            None => true,
            Some(&b) => !(b.is_ascii_alphanumeric() || b == b'_'),
        };
        return boundary_ok.then_some((kw, kw.len()));
    }
    None
}

/// Every `(merge_key, ready_ns)` pair from a `task`-channel STI event
/// whose note is a `resume Name` lifecycle signal (vTaskResume() with a
/// task name) — port of the STI-scanning half of `_dispatch_latency_by_mk`.
/// Unlike [`task_lifecycle_rows`]'s own lifecycle-note scan, a `resume`
/// note with *no* task name after it (an ISR resume with nothing to
/// attribute) is silently dropped here rather than falling back to using
/// the whole note as an identity — matching `_dispatch_latency_by_mk`'s
/// own `if not task_label: continue`, which `_task_lifecycle_rows` simply
/// doesn't have (lifecycle rows need *some* row identity for every event;
/// dispatch latency has nothing useful to attribute an unnamed resume to,
/// so it drops it instead).
pub fn task_resume_ready_signals(events: &Events) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for ev in events.of_type("STI") {
        if &**ev.target != "task" {
            continue;
        }
        let note = ev.note.trim();
        let Some((action, end)) = match_lifecycle_action(note) else {
            continue;
        };
        if action != "resume" {
            continue;
        }
        let task_label = note[end..].trim();
        if task_label.is_empty() {
            continue;
        }
        out.push((task_merge_key(task_label), ev.time));
    }
    out
}

/// Every `(merge_key, suspend_ns)` pair from a `task`-channel STI
/// `suspend Name` note. This is the narrow signal set V1's
/// `_classify_offcpu_gaps` uses to distinguish voluntary suspension from
/// an arguably-ready off-CPU gap; unnamed suspend notes are ignored.
pub fn task_suspend_signals(events: &Events) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for ev in events.of_type("STI") {
        if &**ev.target != "task" {
            continue;
        }
        let Some(rest) = ev.note.strip_prefix("suspend") else {
            continue;
        };
        if rest.is_empty() || !rest.chars().next().is_some_and(char::is_whitespace) {
            continue;
        }
        let task_label = rest.trim();
        if !task_label.is_empty() {
            out.push((task_merge_key(task_label), ev.time));
        }
    }
    out
}

/// Every `(merge_key, time_ns, mask)` triple from a `task`-channel STI
/// `affinity_set Name MASK` note, in file order (callers that need
/// per-task history — `btf-analysis::scheduling::task_core_affinity` —
/// sort and group it themselves, the same way `_task_core_affinity_rows`
/// sorts each task's own history after collecting it unsorted). Port of
/// the STI-scanning half of `_task_core_affinity_rows`.
pub fn task_affinity_signals(events: &Events) -> Vec<(String, i64, i64)> {
    let mut out = Vec::new();
    for ev in events.of_type("STI") {
        if &**ev.target != "task" {
            continue;
        }
        if let Some((task_label, mask)) = crate::format::affinity::parse_affinity_set_note(ev.note)
        {
            out.push((task_merge_key(&task_label), ev.time, mask));
        }
    }
    out
}

/// One task's lifecycle summary. Port of the 9-tuple `_task_lifecycle_rows`
/// returns. Only the whole-trace scope is implemented (V1's `lo`/`hi`
/// scope-filtering — which changes which task-channel events count and
/// how `run_count` is computed — isn't ported; nothing else in this crate
/// threads a viewport/scope concept through yet either).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskLifecycleRow {
    pub mk: String,
    pub label: String,
    pub create_ns: Option<i64>,
    pub delete_ns: Option<i64>,
    pub suspend_count: usize,
    pub resume_count: usize,
    pub alive_ns: Option<i64>,
    pub event_count: usize,
    pub run_count: usize,
}

struct RowBuild {
    label: String,
    create_ns: Option<i64>,
    delete_ns: Option<i64>,
    suspend_count: usize,
    resume_count: usize,
    event_count: usize,
}

fn ensure_row<'a>(
    by_mk: &'a mut HashMap<String, RowBuild>,
    mk: &str,
    label_hint: &str,
    task_repr: &HashMap<String, String>,
    create_index: &TaskCreateIndex,
) -> &'a mut RowBuild {
    by_mk.entry(mk.to_string()).or_insert_with(|| {
        let raw_repr = task_repr
            .get(mk)
            .or_else(|| create_index.repr.get(mk))
            .map(String::as_str)
            .unwrap_or(label_hint);
        RowBuild {
            label: task_display_name(raw_repr),
            create_ns: None,
            delete_ns: None,
            suspend_count: 0,
            resume_count: 0,
            event_count: 0,
        }
    })
}

/// Builds one row per task that was either created in scope or has at
/// least one `task`-channel STI lifecycle event. Port of
/// `_task_lifecycle_rows` (whole-trace scope).
pub fn task_lifecycle_rows(
    events: &Events,
    segments: &[Segment],
    symbols: &SymbolTable,
    create_index: &TaskCreateIndex,
    task_repr: &HashMap<String, String>,
) -> Vec<TaskLifecycleRow> {
    let mut by_mk: HashMap<String, RowBuild> = HashMap::new();

    for (mk, &create_ns) in &create_index.times {
        let row = ensure_row(&mut by_mk, mk, mk, task_repr, create_index);
        row.create_ns = Some(create_ns);
        row.event_count += 1;
    }

    for ev in events.of_type("STI") {
        if &**ev.target != "task" {
            continue;
        }
        let note = ev.note.trim();
        let Some((action, end)) = match_lifecycle_action(note) else {
            continue;
        };
        let after = note[end..].trim();
        let task_label_text = if after.is_empty() { note } else { after };
        let mk = task_merge_key(task_label_text);
        let row = ensure_row(&mut by_mk, &mk, task_label_text, task_repr, create_index);
        row.event_count += 1;
        match action {
            "create" => {
                if row.create_ns.is_none() {
                    row.create_ns = Some(ev.time);
                }
            }
            "delete" => row.delete_ns = Some(ev.time),
            "suspend" => row.suspend_count += 1,
            "resume" => row.resume_count += 1,
            _ => unreachable!("match_lifecycle_action only returns one of the four known keywords"),
        }
    }

    let run_counts: HashMap<String, usize> = segments_by_merge_key(segments, symbols)
        .into_iter()
        .map(|(mk, segs)| (mk, segs.len()))
        .collect();

    let mut rows: Vec<TaskLifecycleRow> = by_mk
        .into_iter()
        .map(|(mk, d)| {
            let alive_ns = match (d.create_ns, d.delete_ns) {
                (Some(c), Some(del)) => Some(del - c),
                _ => None,
            };
            let run_count = run_counts.get(&mk).copied().unwrap_or(0);
            TaskLifecycleRow {
                mk,
                label: d.label,
                create_ns: d.create_ns,
                delete_ns: d.delete_ns,
                suspend_count: d.suspend_count,
                resume_count: d.resume_count,
                alive_ns,
                event_count: d.event_count,
                run_count,
            }
        })
        .collect();
    // Sorted by label, same as V1 — with `mk` as a secondary key for
    // determinism on a label tie (HashMap iteration order is otherwise
    // unspecified, and Rust's default hasher is randomized per process;
    // V1's own tie-break, dict-insertion order, isn't reproduced exactly,
    // but nothing here depends on which of two identically-labeled tasks
    // sorts first).
    rows.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.mk.cmp(&b.mk)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_lines, segments::build_core_lookup, segments::reconstruct_segments};

    fn build(text: &str) -> Vec<TaskLifecycleRow> {
        let parsed = parse_lines(text);
        let r = reconstruct_segments(&parsed.events);
        let signals = scan_task_create_signals(&parsed.events);
        let create_index = build_task_create_index(&signals);
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        task_lifecycle_rows(
            &parsed.events,
            &r.segments,
            &r.symbols,
            &create_index,
            &lookup.task_repr,
        )
    }

    #[test]
    fn a_bare_task_create_note_records_creation_time() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,task_create\n\
1100,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let rows = build(text);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Worker[1]");
        assert_eq!(rows[0].create_ns, Some(1000));
        assert_eq!(rows[0].run_count, 1);
    }

    #[test]
    fn a_create_pri_note_also_counts_as_a_creation_signal() {
        let text = "1000,Core_0,0,T,Worker[1],0,resume,create pri:5\n";
        let rows = build(text);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].create_ns, Some(1000));
    }

    #[test]
    fn delete_suspend_resume_come_from_task_channel_sti_events() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,task_create\n\
2000,Core_0,0,STI,task,0,trigger,suspend Worker[1]\n\
3000,Core_0,0,STI,task,0,trigger,resume Worker[1]\n\
4000,Core_0,0,STI,task,0,trigger,delete Worker[1]\n\
";
        let rows = build(text);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.create_ns, Some(1000));
        assert_eq!(row.delete_ns, Some(4000));
        assert_eq!(row.suspend_count, 1);
        assert_eq!(row.resume_count, 1);
        assert_eq!(row.alive_ns, Some(3000));
        // create_ns event (1) + 3 STI lifecycle events = 4.
        assert_eq!(row.event_count, 4);
    }

    #[test]
    fn a_second_create_note_after_the_first_does_not_overwrite_create_ns() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,task_create\n\
5000,Core_0,0,STI,task,0,trigger,create Worker[1]\n\
";
        let rows = build(text);
        assert_eq!(rows[0].create_ns, Some(1000));
    }

    #[test]
    fn a_task_only_ever_mentioned_via_sti_events_still_gets_a_row() {
        // No T-event task_create at all — the task is only known through
        // its STI lifecycle note, so task_repr/task_create_repr both miss
        // and the label falls back to the note-derived ref text itself.
        let text = "1000,Core_0,0,STI,task,0,trigger,delete Worker[1]\n";
        let rows = build(text);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Worker[1]");
        assert_eq!(rows[0].create_ns, None);
        assert_eq!(rows[0].delete_ns, Some(1000));
        assert_eq!(rows[0].run_count, 0);
    }

    #[test]
    fn a_task_channel_event_on_an_unrecognized_action_is_ignored() {
        let text = "1000,Core_0,0,STI,task,0,trigger,set_priority Worker[1] pri:5\n";
        let rows = build(text);
        assert!(rows.is_empty());
    }

    #[test]
    fn a_non_task_channel_sti_event_is_ignored() {
        let text = "1000,Core_0,0,STI,mutex,0,trigger,create 0x1\n";
        let rows = build(text);
        assert!(rows.is_empty());
    }

    #[test]
    fn rows_are_sorted_by_label() {
        let text = "\
1000,Core_0,0,T,Zeta[1],0,resume,task_create\n\
1100,Core_0,0,T,Alpha[2],0,resume,task_create\n\
";
        let rows = build(text);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["Alpha[2]", "Zeta[1]"]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_lifecycle_counts_exactly() {
        // Cross-checked directly against the real V1 parser's
        // `_task_lifecycle_rows(trace)` on this fixture: 59 rows total
        // (one per created task), 54 with a delete_ns, and exactly 2 with
        // a nonzero suspend_count (both == 4) and 2 with a nonzero
        // resume_count (both == 4) — the same two tasks, per a live dump.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let rows = build(&text);
        assert_eq!(rows.len(), 59);
        assert_eq!(rows.iter().filter(|r| r.delete_ns.is_some()).count(), 54);
        let with_suspend: Vec<&TaskLifecycleRow> =
            rows.iter().filter(|r| r.suspend_count > 0).collect();
        assert_eq!(with_suspend.len(), 2);
        assert!(with_suspend.iter().all(|r| r.suspend_count == 4));
        let with_resume: Vec<&TaskLifecycleRow> =
            rows.iter().filter(|r| r.resume_count > 0).collect();
        assert_eq!(with_resume.len(), 2);
        assert!(with_resume.iter().all(|r| r.resume_count == 4));

        // Spot-check one specific row against the live-parser dump.
        let sr0 = rows
            .iter()
            .find(|r| r.label == "SR0[97]")
            .expect("SR0[97] should have a row");
        assert_eq!(sr0.create_ns, Some(1_241_982));
        assert_eq!(sr0.delete_ns, Some(1_247_075));
        assert_eq!(sr0.suspend_count, 4);
        assert_eq!(sr0.resume_count, 4);
        assert_eq!(sr0.alive_ns, Some(5_093));
        assert_eq!(sr0.event_count, 10);
        assert_eq!(sr0.run_count, 18);
    }

    #[test]
    fn task_resume_ready_signals_ignores_unnamed_resumes() {
        let text = "\
1000,Core_0,0,STI,task,0,trigger,resume Worker[1]\n\
2000,Core_0,0,STI,task,0,trigger,resume\n\
3000,Core_0,0,STI,task,0,trigger,suspend Worker[1]\n\
4000,Core_0,0,STI,mutex,0,trigger,resume Worker[1]\n\
";
        let parsed = parse_lines(text);
        let signals = task_resume_ready_signals(&parsed.events);
        // Only the first line matches: bare "resume" (line 2) has no task
        // name to attribute, "suspend" (line 3) isn't a resume action, and
        // the mutex-channel event (line 4) isn't a task-channel event.
        assert_eq!(signals, vec![(task_merge_key("Worker[1]"), 1000)]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_resume_ready_signal_count_exactly() {
        // tests/traces/smp_basic.btf has exactly 8 "resume Name" STI
        // task-channel notes total (SR0[97] and SR1[98] each with
        // resume_count == 4, per the lifecycle rows test above — no other
        // task in this fixture has any).
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let parsed = parse_lines(&text);
        let signals = task_resume_ready_signals(&parsed.events);
        assert_eq!(signals.len(), 8);
    }

    #[test]
    fn task_affinity_signals_ignores_non_task_channel_and_malformed_notes() {
        let text = "\
1000,Core_0,0,STI,task,0,trigger,affinity_set Worker[1] 0x3\n\
2000,Core_0,0,STI,mutex,0,trigger,affinity_set Worker[1] 0x3\n\
3000,Core_0,0,STI,task,0,trigger,resume Worker[1]\n\
";
        let signals = task_affinity_signals(&parse_lines(text).events);
        assert_eq!(signals, vec![(task_merge_key("Worker[1]"), 1000, 3)]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_affinity_signal_count_exactly() {
        // tests/traces/smp_basic.btf has exactly 4 "affinity_set" STI
        // task-channel notes total (Aff[103]/Aff[104] once each,
        // AffM[105] twice — matching `_task_core_affinity_rows`'s own
        // "0x1 → 0x2" mask-change history for that task).
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let signals = task_affinity_signals(&parse_lines(&text).events);
        assert_eq!(signals.len(), 4);
    }
}
