//! Migration detection — part of V1's own post-processing in
//! `_parse_btf`, specifically `_build_migration_index`: group the already-
//! reconstructed [`super::segments::Segment`]s by merge key (cross-core
//! logical-task identity) and record every core change between
//! consecutive segments of the same task.
//!
//! Ported behavior, not implementation. `_build_migration_index` itself
//! (`parser.py`) doesn't sort its `segs_by_mk` argument — but its one call
//! site does, explicitly, immediately before calling it
//! (`_lst.sort(key=_seg_start_key)` over every merge-key's list in
//! `_parse_btf`). [`segments_by_merge_key`] does the same sort (stable, so
//! same-start ties keep `segments`' own order) rather than trusting
//! append order to already coincide with start order — the two happen to
//! agree on this crate's golden fixture (verified: the golden counts
//! below are unchanged with or without the explicit sort), but nothing
//! guarantees that for every trace, and V1 itself doesn't rely on it
//! either.

use std::collections::HashMap;

use crate::format::task_name::{is_idle_task_name, parse_task_name, task_merge_key};

use super::segments::Segment;
use super::Sym;
use crate::symbols::{SymbolTable, TaskId};

/// A core change between two consecutive slices of the same logical task.
/// Port of `parser.py`'s `MigrationEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub ns: i64,
    pub merge_key: Sym,
    pub from_core: Sym,
    pub to_core: Sym,
    pub gap_ns: i64,
}

/// Detects every core migration across `segments`, sorted by `ns`
/// (stable — ties keep the order they were found in, matching Python's
/// stable `list.sort()` over an insertion-ordered dict). Port of
/// `_build_migration_index`; skips IDLE and `TICK` merge-key groups
/// entirely (a core count for those isn't a "migration" in the sense this
/// is meant to report), and any merge key with fewer than 2 segments (no
/// pair to compare).
pub fn detect_migrations(segments: &[Segment], symbols: &SymbolTable) -> Vec<Migration> {
    let by_mk = segments_by_merge_key(segments, symbols);

    let mut migrations = Vec::new();
    for (mk, segs) in &by_mk {
        if segs.len() < 2 {
            continue;
        }
        let (_, _, tname) = parse_task_name(symbols.task(segs[0].task));
        if is_idle_task_name(&tname) || tname == "TICK" {
            continue;
        }
        let mk: Sym = mk.as_str().into();
        for i in 1..segs.len() {
            let prev = segs[i - 1];
            let next = segs[i];
            if prev.core == next.core {
                continue;
            }
            migrations.push(Migration {
                ns: prev.end,
                merge_key: mk.clone(),
                from_core: symbols.core(prev.core).clone(),
                to_core: symbols.core(next.core).clone(),
                gap_ns: (next.start - prev.end).max(0),
            });
        }
    }
    migrations.sort_by_key(|m| m.ns);
    migrations
}

/// Groups an already-detected migration list by `merge_key`, preserving
/// each group's chronological order (since `migrations` itself is sorted
/// by `ns` before this runs, filtering it by key can't reorder anything).
/// Port of the `by_mk` side-table `_build_migration_index` builds in the
/// same pass as `migrations` itself — kept as a separate pass here rather
/// than threaded through [`detect_migrations`], since nothing needs it
/// until [`crate::trace::Trace`] assembly.
pub fn migrations_by_merge_key(migrations: &[Migration]) -> HashMap<String, Vec<Migration>> {
    let mut by_mk: HashMap<String, Vec<Migration>> = HashMap::new();
    for m in migrations {
        by_mk
            .entry(m.merge_key.to_string())
            .or_default()
            .push(m.clone());
    }
    by_mk
}

/// Number of distinct merge keys with at least one detected migration —
/// port of the full-trace-scope branch of `_trace_summary_snapshot`'s
/// `mig_tasks` (`sum(1 for mk in trace.tasks if _is_migrated_task(...))`,
/// which for the whole-trace case reduces to "how many merge keys appear
/// in `migrations_by_mk`" — exactly the distinct `merge_key`s here).
pub fn migrated_task_count(migrations: &[Migration]) -> usize {
    migrations
        .iter()
        .map(|m| &*m.merge_key)
        .collect::<std::collections::HashSet<_>>()
        .len()
}

/// Groups `segments` by [`task_merge_key`] (cross-core logical-task
/// identity), each group sorted by start time (stable — same-start ties
/// keep `segments`' own order), and the groups themselves ordered by
/// which merge key was *first* encountered — a plain `HashMap` alone
/// would iterate groups in an arbitrary order, which would only matter
/// for tie-breaking when two migrations share the exact same `ns` (rare,
/// but real on a trace with simultaneous multi-core context switches):
/// Python's insertion-ordered dict combined with a stable sort is
/// deterministic there. No dependency is pulled in for this — it's a
/// handful of lines. Port of the `segs_by_mk` table `_parse_btf` builds
/// and exposes as `BtfTrace.seg_map_by_merge_key` — shared by migration
/// detection here, by [`super::lifecycle`]'s per-task run counts, and (as
/// `pub`, not `pub(crate)`) by `btf-analysis`'s per-task timing metrics,
/// which need the exact same grouping over `Trace.segments`.
pub fn segments_by_merge_key<'a>(
    segments: &'a [Segment],
    symbols: &SymbolTable,
) -> Vec<(String, Vec<&'a Segment>)> {
    let mut groups: Vec<(String, Vec<&Segment>)> = Vec::new();
    let mut by_mk: HashMap<String, usize> = HashMap::new();
    let mut by_task: HashMap<TaskId, usize> = HashMap::new();
    for seg in segments {
        let group = match by_task.get(&seg.task) {
            Some(&group) => group,
            None => {
                let mk = task_merge_key(symbols.task(seg.task));
                let group = *by_mk.entry(mk.clone()).or_insert_with(|| {
                    groups.push((mk, Vec::new()));
                    groups.len() - 1
                });
                by_task.insert(seg.task, group);
                group
            }
        };
        groups[group].1.push(seg);
    }
    for (_, segs) in &mut groups {
        segs.sort_by_key(|s| s.start);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_lines, segments::reconstruct_segments};

    fn migrations_for(text: &str) -> Vec<Migration> {
        let parsed = parse_lines(text);
        let r = reconstruct_segments(&parsed.events);
        detect_migrations(&r.segments, &r.symbols)
    }

    #[test]
    fn a_task_moving_between_two_cores_is_one_migration() {
        // Runner[1] runs on Core_0, then gets resumed on Core_1 — one
        // migration, gap = the time between the two slices.
        let migs = migrations_for(
            "\
1000,Core_0,0,T,Runner[1],0,resume,\n\
1100,Core_0,0,T,Runner[1],0,preempt,\n\
1150,Core_1,0,T,Runner[1],0,resume,\n\
1300,Core_1,0,T,Runner[1],0,preempt,\n\
",
        );
        assert_eq!(
            migs,
            vec![Migration {
                ns: 1100,
                // "Runner[1]" has a task id, so it's merge-keyed (see
                // format::task_name::task_merge_key), not left as the raw
                // string — this is what lets a differently-cored raw name
                // for the same task id (e.g. "[1/1]Runner") collapse into
                // the same migration series.
                merge_key: "\u{0}1\u{0}Runner".into(),
                from_core: "Core_0".into(),
                to_core: "Core_1".into(),
                gap_ns: 50,
            }]
        );
    }

    #[test]
    fn staying_on_the_same_core_is_not_a_migration() {
        let migs = migrations_for(
            "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1100,Core_0,0,T,B,0,resume,\n\
1200,Core_0,0,T,B,0,preempt,\n\
1200,Core_0,0,T,A,0,resume,\n\
1300,Core_0,0,T,A,0,preempt,\n\
",
        );
        assert!(migs.is_empty());
    }

    #[test]
    fn idle_and_tick_are_excluded_even_when_they_do_migrate() {
        let migs = migrations_for(
            "\
1000,Core_0,0,T,idle,0,resume,\n\
1100,Core_0,0,T,idle,0,preempt,\n\
1150,Core_1,0,T,idle,0,resume,\n\
1300,Core_1,0,T,idle,0,preempt,\n\
1300,Core_1,0,T,TICK,0,resume,\n\
1310,Core_1,0,T,TICK,0,preempt,\n\
1310,Core_0,0,T,TICK,0,resume,\n\
1320,Core_0,0,T,TICK,0,preempt,\n\
",
        );
        assert!(migs.is_empty());
    }

    #[test]
    fn a_single_segment_task_never_migrates() {
        let migs = migrations_for("1000,Core_0,0,T,A,0,resume,\n");
        assert!(migs.is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_migration_counts_exactly() {
        // tests/expected/smp_basic/trace_model.json's summary.migrations
        // == 610, summary.migrated_tasks == 43.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let migs = migrations_for(&text);
        assert_eq!(migs.len(), 610);
        assert_eq!(migrated_task_count(&migs), 43);
    }

    #[test]
    fn migrations_by_merge_key_groups_and_preserves_chronological_order() {
        // Each preempt/resume pair sits on its own tick (not sharing a
        // timestamp with the same task's own resume elsewhere) — matching
        // `a_task_moving_between_two_cores_is_one_migration`'s shape,
        // repeated twice. A same-tick preempt+resume of the *same* task
        // (e.g. both logged at ns=1100) is a real but different case: the
        // naked-preempt pass would immediately re-close the segment
        // Pass A just opened for that same tick, since it can't tell "this
        // was reopened moments ago by this exact task's own resume" from
        // "this is unrelated" — degenerate for this test's purpose, not a
        // bug, so it's avoided here rather than exercised by accident.
        let migs = migrations_for(
            "\
1000,Core_0,0,T,Runner[1],0,resume,\n\
1100,Core_0,0,T,Runner[1],0,preempt,\n\
1150,Core_1,0,T,Runner[1],0,resume,\n\
1300,Core_1,0,T,Runner[1],0,preempt,\n\
1350,Core_0,0,T,Runner[1],0,resume,\n\
1500,Core_0,0,T,Runner[1],0,preempt,\n\
",
        );
        assert_eq!(migs.len(), 2); // Core_0 -> Core_1 -> Core_0
        let by_mk = migrations_by_merge_key(&migs);
        let mk = task_merge_key("Runner[1]");
        let group = &by_mk[&mk];
        assert_eq!(group.len(), 2);
        assert!(group[0].ns < group[1].ns);
    }
}
