//! Priority-episode tracking — part of V1's own post-processing.
//! Port of `_build_priority_data`: for every task with a recorded base
//! (creation-time) priority, replays its `set_priority`/
//! `priority_inherit`/`priority_disinherit` events in time order and
//! records each contiguous stretch where its effective priority rose
//! above its own base priority as a [`PriorityEpisode`] — a priority
//! boost or (if a `priority_inherit` ever fired during it) a mutex
//! priority-inheritance episode, optionally flagged as an inversion
//! suspect when some *other* task's own base priority sits strictly
//! between the episode's base and peak (a "medium" task that would still
//! block the boosted task even after the boost).

use std::collections::HashMap;

use crate::format::priority::parse_priority_sti_note;
use crate::format::task_name::{task_display_name, task_merge_key};

use super::lifecycle::TaskCreateSignals;
use super::Events;

/// One contiguous stretch where a task's effective priority exceeded its
/// own base priority. Port of `parser.py`'s `PriorityEpisode` dataclass.
#[derive(Debug, Clone, PartialEq)]
pub struct PriorityEpisode {
    pub mk: String,
    pub task_label: String,
    pub base_pri: i64,
    pub peak_pri: i64,
    pub start_ns: i64,
    pub stop_ns: i64,
    /// `true` if a `priority_inherit` event fired at any point during the
    /// episode (sticky — once set, stays set for the rest of the episode
    /// even if a later change isn't itself an inherit).
    pub inherited: bool,
    /// `inherited || !medium_tasks.is_empty()`.
    pub inversion_suspect: bool,
    /// Other tasks' display names whose own base priority sits strictly
    /// between this episode's `base_pri` and `peak_pri` — sorted
    /// alphabetically.
    pub medium_tasks: Vec<String>,
    pub pattern: String,
}

/// One open episode's accumulated state while scanning a task's changes:
/// `(start_ns, peak_pri, inherited)`.
type OpenEpisode = (i64, i64, bool);

/// `(task_base_priority, episodes, episodes_by_mk, has_data)` — the same
/// 4-tuple `_build_priority_data` returns.
pub type PriorityData = (
    HashMap<String, i64>,
    Vec<PriorityEpisode>,
    HashMap<String, Vec<PriorityEpisode>>,
    bool,
);

/// Replays every priority-change event against every task with a known
/// base priority. `has_data` is `false` (with `episodes`/`episodes_by_mk`
/// both empty) when there's no base priority recorded at all, or no
/// priority-change event matches any tracked task — port of
/// `_build_priority_data`'s early `return task_base_priority, [], {}, False`.
pub fn build_priority_data(
    events: &Events,
    signals: &TaskCreateSignals,
    time_max: i64,
    task_repr: &HashMap<String, String>,
) -> PriorityData {
    let mut task_base_priority: HashMap<String, i64> = HashMap::new();
    for raw in &signals.pri_order {
        let mk = task_merge_key(raw);
        task_base_priority
            .entry(mk)
            .or_insert(signals.base_pri[raw]);
    }

    let mut changes_by_mk: HashMap<String, Vec<(i64, i64, String)>> = HashMap::new();
    for ev in events.of_type("STI") {
        if &**ev.target != "task" {
            continue;
        }
        if let Some((kind, task_ref, new_pri)) = parse_priority_sti_note(ev.note) {
            let mk = task_merge_key(&task_ref);
            changes_by_mk
                .entry(mk)
                .or_default()
                .push((ev.time, new_pri, kind));
        }
    }

    let has_data = !task_base_priority.is_empty() && changes_by_mk.values().any(|v| !v.is_empty());
    if !has_data {
        return (task_base_priority, Vec::new(), HashMap::new(), false);
    }

    let mut episodes: Vec<PriorityEpisode> = Vec::new();
    let mut episodes_by_mk: HashMap<String, Vec<PriorityEpisode>> = HashMap::new();

    // Iterating `task_base_priority` in arbitrary HashMap order is safe
    // here: `episodes` is globally re-sorted by (start_ns, stop_ns) below,
    // and each mk's own episodes never depend on another mk's — unlike
    // `task_base_priority`'s own construction above, which cares about
    // first-seen order to break ties on duplicate raw names.
    for (mk, &base_pri) in &task_base_priority {
        let mut changes = match changes_by_mk.get(mk) {
            Some(c) if !c.is_empty() => c.clone(),
            _ => continue,
        };
        changes.sort();

        let mut effective = base_pri;
        let mut open_ep: Option<OpenEpisode> = None;

        for (t_ns, new_pri, kind) in &changes {
            let prev = effective;
            effective = *new_pri;
            let is_inherit = kind == "priority_inherit";
            let is_disinherit = kind == "priority_disinherit";

            if effective > base_pri && prev <= base_pri {
                open_ep = Some((*t_ns, effective, is_inherit));
            } else if let Some((start, mut peak, mut inherited)) = open_ep {
                if effective > peak {
                    peak = effective;
                }
                if is_inherit {
                    inherited = true;
                }
                open_ep = Some((start, peak, inherited));
                if effective <= base_pri || is_disinherit {
                    close_episode(
                        &mut open_ep,
                        *t_ns,
                        mk,
                        base_pri,
                        &task_base_priority,
                        task_repr,
                        &mut episodes,
                        &mut episodes_by_mk,
                    );
                }
            }
        }
        if open_ep.is_some() {
            close_episode(
                &mut open_ep,
                time_max,
                mk,
                base_pri,
                &task_base_priority,
                task_repr,
                &mut episodes,
                &mut episodes_by_mk,
            );
        }
    }

    episodes.sort_by_key(|e| (e.start_ns, e.stop_ns));
    (task_base_priority, episodes, episodes_by_mk, true)
}

/// Seals `open_ep` (if any) into a [`PriorityEpisode`] ending at
/// `stop_ns`. A zero-or-negative-length episode (`stop_ns <= start`) is
/// dropped, matching V1's `_close`'s own `if not open_ep or stop_ns <=
/// open_ep[0]:` guard.
#[allow(clippy::too_many_arguments)]
fn close_episode(
    open_ep: &mut Option<OpenEpisode>,
    stop_ns: i64,
    mk: &str,
    base_pri: i64,
    task_base_priority: &HashMap<String, i64>,
    task_repr: &HashMap<String, String>,
    episodes: &mut Vec<PriorityEpisode>,
    episodes_by_mk: &mut HashMap<String, Vec<PriorityEpisode>>,
) {
    let Some((start, peak, inherited)) = open_ep.take() else {
        return;
    };
    if stop_ns <= start {
        return;
    }
    let medium = priority_medium_blockers(base_pri, peak, task_base_priority, mk, task_repr);
    let pattern = pattern_label(peak, base_pri, inherited, &medium);
    let raw = task_repr.get(mk).cloned().unwrap_or_else(|| mk.to_string());
    let ep = PriorityEpisode {
        mk: mk.to_string(),
        task_label: task_display_name(&raw),
        base_pri,
        peak_pri: peak,
        start_ns: start,
        stop_ns,
        inherited,
        inversion_suspect: inherited || !medium.is_empty(),
        medium_tasks: medium,
        pattern,
    };
    episodes.push(ep.clone());
    episodes_by_mk.entry(mk.to_string()).or_default().push(ep);
}

/// Other tasks' display names whose own base priority is strictly between
/// `base_pri` and `peak_pri` (exclusive both ends), excluding `holder_mk`
/// itself — sorted alphabetically. Port of `_priority_medium_blockers`.
fn priority_medium_blockers(
    base_pri: i64,
    peak_pri: i64,
    task_base_priority: &HashMap<String, i64>,
    holder_mk: &str,
    task_repr: &HashMap<String, String>,
) -> Vec<String> {
    if peak_pri <= base_pri {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for (mk, &pri) in task_base_priority {
        if mk == holder_mk {
            continue;
        }
        if base_pri < pri && pri < peak_pri {
            let raw = task_repr.get(mk).cloned().unwrap_or_else(|| mk.clone());
            out.push(task_display_name(&raw));
        }
    }
    out.sort();
    out
}

/// Port of `_pattern_label`.
fn pattern_label(peak: i64, base_pri: i64, inherited: bool, medium: &[String]) -> String {
    let names_extra = |medium: &[String]| -> String {
        let names = medium
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let extra = if medium.len() > 2 {
            format!(" +{}", medium.len() - 2)
        } else {
            String::new()
        };
        format!("{names}{extra}")
    };
    if inherited {
        return if medium.is_empty() {
            "Mutex inherit".to_string()
        } else {
            format!("Mutex inherit L/M/H ({})", names_extra(medium))
        };
    }
    if !medium.is_empty() {
        return format!("L/M/H ({})", names_extra(medium));
    }
    if peak > base_pri {
        "Boost".to_string()
    } else {
        "—".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{
        lifecycle::scan_task_create_signals, parse_lines, segments::build_core_lookup,
        segments::reconstruct_segments,
    };

    fn build(text: &str) -> PriorityData {
        let parsed = parse_lines(text);
        let r = reconstruct_segments(&parsed.events);
        let signals = scan_task_create_signals(&parsed.events);
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        build_priority_data(&parsed.events, &signals, r.time_max, &lookup.task_repr)
    }

    #[test]
    fn no_base_priorities_at_all_returns_has_data_false() {
        let (base, episodes, by_mk, has_data) = build("1000,Core_0,0,T,A,0,resume,\n");
        assert!(!has_data);
        assert!(base.is_empty());
        assert!(episodes.is_empty());
        assert!(by_mk.is_empty());
    }

    #[test]
    fn a_boost_above_base_then_back_down_produces_one_episode() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,create pri:2\n\
5000,Core_0,0,STI,task,0,trigger,set_priority Worker[1] pri:5\n\
6000,Core_0,0,STI,task,0,trigger,set_priority Worker[1] pri:2\n\
";
        let (base, episodes, by_mk, has_data) = build(text);
        assert!(has_data);
        let mk = task_merge_key("Worker[1]");
        assert_eq!(base.get(&mk), Some(&2));
        assert_eq!(episodes.len(), 1);
        let ep = &episodes[0];
        assert_eq!((ep.start_ns, ep.stop_ns), (5000, 6000));
        assert_eq!(ep.base_pri, 2);
        assert_eq!(ep.peak_pri, 5);
        assert!(!ep.inherited);
        assert_eq!(ep.pattern, "Boost");
        assert_eq!(by_mk[&mk].len(), 1);
    }

    #[test]
    fn a_priority_inherit_event_marks_the_episode_inherited_and_labels_it() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,create pri:2\n\
5000,Core_0,0,STI,task,0,trigger,priority_inherit Worker[1] pri:5\n\
6000,Core_0,0,STI,task,0,trigger,priority_disinherit Worker[1] pri:2\n\
";
        let (_, episodes, _, _) = build(text);
        assert_eq!(episodes.len(), 1);
        assert!(episodes[0].inherited);
        assert!(episodes[0].inversion_suspect);
        assert_eq!(episodes[0].pattern, "Mutex inherit");
    }

    #[test]
    fn a_disinherit_closes_the_episode_even_above_base_priority() {
        // effective stays > base_pri after the disinherit (4 > 2), but
        // `is_disinherit` alone still forces a close.
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,create pri:2\n\
5000,Core_0,0,STI,task,0,trigger,priority_inherit Worker[1] pri:5\n\
6000,Core_0,0,STI,task,0,trigger,priority_disinherit Worker[1] pri:4\n\
";
        let (_, episodes, _, _) = build(text);
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].stop_ns, 6000);
        assert_eq!(episodes[0].peak_pri, 5);
    }

    #[test]
    fn a_still_open_episode_at_trace_end_closes_at_time_max() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,create pri:2\n\
5000,Core_0,0,STI,task,0,trigger,set_priority Worker[1] pri:5\n\
9000,Core_0,0,STI,mutex,0,trigger,create 0x1\n\
";
        let (_, episodes, _, _) = build(text);
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].stop_ns, 9000); // time_max, from the trailing unrelated event
    }

    #[test]
    fn a_medium_priority_task_between_base_and_peak_is_flagged_as_a_blocker() {
        let text = "\
1000,Core_0,0,T,Low[1],0,resume,create pri:1\n\
1000,Core_0,0,T,Mid[2],0,resume,create pri:3\n\
1000,Core_0,0,T,High[3],0,resume,create pri:5\n\
5000,Core_0,0,STI,task,0,trigger,set_priority Low[1] pri:5\n\
6000,Core_0,0,STI,task,0,trigger,set_priority Low[1] pri:1\n\
";
        let (_, episodes, _, _) = build(text);
        let ep = episodes
            .iter()
            .find(|e| e.task_label == "Low[1]")
            .expect("Low[1] should have an episode");
        assert_eq!(ep.medium_tasks, vec!["Mid[2]".to_string()]);
        assert!(ep.inversion_suspect);
        assert_eq!(ep.pattern, "L/M/H (Mid[2])");
    }

    #[test]
    fn a_task_with_a_base_priority_but_no_changes_produces_no_episode() {
        let text = "1000,Core_0,0,T,Worker[1],0,resume,create pri:5\n";
        let (base, episodes, _, has_data) = build(text);
        assert!(!base.is_empty());
        assert!(episodes.is_empty());
        assert!(!has_data); // no changes at all anywhere -> has_data is false
    }

    #[test]
    fn real_fixture_matches_v1s_golden_priority_data_exactly() {
        // Cross-checked directly against the real V1 parser's
        // `trace.task_base_priority` / `trace.priority_episodes` on this
        // fixture: 59 base-priority entries, 7 episodes total.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let (base, episodes, by_mk, has_data) = build(&text);
        assert!(has_data);
        assert_eq!(base.len(), 59);
        assert_eq!(episodes.len(), 7);

        // Spot-check the first episode from the live-parser dump exactly:
        // PS[78], base 2, peak 4, 1143343..1143584, not inherited, 47
        // medium-priority blockers (CS[10]/CS[5] are the first two
        // alphabetically, so the pattern label's "+N" is 47-2=45).
        let mk = task_merge_key("PS[78]");
        let ep = episodes
            .iter()
            .find(|e| e.mk == mk && e.start_ns == 1_143_343)
            .expect("PS[78]'s episode should be present");
        assert_eq!(ep.stop_ns, 1_143_584);
        assert_eq!(ep.base_pri, 2);
        assert_eq!(ep.peak_pri, 4);
        assert!(!ep.inherited);
        assert!(ep.inversion_suspect);
        assert_eq!(ep.medium_tasks.len(), 47);
        assert_eq!(ep.medium_tasks[0], "CS[10]");
        assert_eq!(ep.medium_tasks[1], "CS[5]");
        assert_eq!(ep.pattern, "L/M/H (CS[10], CS[5] +45)");
        assert_eq!(by_mk[&mk].len(), 1);

        // Med[93] gets three episodes (1160325..1176569, 1191515..1207730,
        // 1222676..1238891), all "Mutex inherit" with no medium blockers.
        let med_mk = task_merge_key("Med[93]");
        let med_eps: Vec<&PriorityEpisode> = episodes.iter().filter(|e| e.mk == med_mk).collect();
        assert_eq!(med_eps.len(), 3);
        for ep in &med_eps {
            assert!(ep.inherited);
            assert!(ep.medium_tasks.is_empty());
            assert_eq!(ep.pattern, "Mutex inherit");
        }
    }
}
