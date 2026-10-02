//! Segment reconstruction — V1's `_parse_btf` own state machine: replay
//! `T`-type events in chronological order and turn resume/preempt pairs
//! into [`Segment`]s (one contiguous execution slice of a task on a
//! core).
//!
//! Ported behavior, not implementation, from `parser.py`. The state
//! machine tracks one open `(start, core)` interval per entity name in
//! `open_seg`; at each timestamp it runs two passes over that tick's
//! `T`-events:
//! - **Pass A (resume)**: for every `resume` event, work out which core it
//!   happened on, close whatever was open for its `source` (usually a
//!   no-op — sources are almost always core names, which never get their
//!   own open segment), and open a new segment for its `target` (the task
//!   now running).
//! - **Pass B (naked preempt)**: for every `preempt` event whose `target`
//!   did *not* also appear as the `source` of a `resume` at the same tick,
//!   close the target's segment. In this fixture's data every `preempt`'s
//!   source is a core name and every `resume`'s source is also a core
//!   name, so a preempt's *task*-named target is never found among
//!   `resumed_srcs` (a set of core names) — meaning Pass B fires for every
//!   `preempt` line, and is what actually closes the *previous* task's
//!   segment; Pass A's `_open_seg` call is what opens the *next* one. This
//!   was verified by hand-tracing `parser.py`, not assumed from the
//!   "naked preempt" comment alone — see the module tests for the case
//!   that pins this down.

use std::collections::{HashMap, HashSet};

use crate::format::task_name::{
    core_from_task_entity, is_core_entity, parse_task_name, task_merge_key,
};

use super::Events;
use crate::symbols::{CoreId, SymbolTable, TaskId};

/// One contiguous execution slice of a task on a core. Port of
/// `parser.py`'s `TaskSegment`. `task` is still the *raw* entity name at
/// this stage (as an ID into the trace's [`SymbolTable`]) — merge-key
/// collapsing (cross-core task identity) is a later, separate pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub task: TaskId,
    pub start: i64,
    pub end: i64,
    pub core: CoreId,
}

/// Result of reconstructing segments from a file's raw events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SegmentReconstruction {
    pub segments: Vec<Segment>,
    /// The task and core names the segments' IDs refer to.
    pub symbols: SymbolTable,
    /// Earliest/latest timestamp among all non-`"C"` events (any type, not
    /// just `T`) — port of `parser.py`'s preliminary `time_min`/`time_max`,
    /// used only to close any task still open at end-of-file (below).
    ///
    /// **This is not the trace's displayed span.** It includes boot-time
    /// `task_create` bursts and any trailing bookkeeping after the last
    /// real segment, so it typically runs *wider* than what V1 reports —
    /// confirmed on the golden fixture, where this comes out 94 (time)
    /// units wider than `trace_model.json`'s `span_ns`. The tighter,
    /// actually-reported range is [`drawable_time_range`], computed
    /// separately from `segments` (below) plus STI/TICK event times, not
    /// from this raw scan.
    pub time_min: i64,
    pub time_max: i64,
}

/// Runs V1's own segment reconstruction over every raw event
/// (regardless of type — the time-bounds calculation looks at all of
/// them; only `event_type == "T"` events participate in the resume/preempt
/// state machine itself).
pub fn reconstruct_segments(events: &Events) -> SegmentReconstruction {
    let (time_min, time_max) = time_bounds(events);
    let order = t_events_in_time_order(events);

    let mut open_seg = OpenSegs::default();
    let mut last_core: HashMap<String, String> = HashMap::new();
    let mut segments: Vec<Segment> = Vec::new();

    let mut evs: Vec<TEvent<'_>> = Vec::new();
    let mut next = 0;
    while next < order.len() {
        let ts = events.time(order[next]);
        evs.clear();
        while let Some(ev) = order
            .get(next)
            .map(|&i| events.get(i))
            .filter(|e| e.time == ts)
        {
            evs.push(TEvent {
                source: ev.source,
                target: ev.target,
                event: ev.event,
            });
            next += 1;
        }
        let evs = &evs;
        let core_preempts = same_tick_core_preempts(evs);
        let resumed_srcs: HashSet<&str> = evs
            .iter()
            .filter(|e| e.event == "resume")
            .map(|e| e.source)
            .collect();

        // Pass A — resume.
        for e in evs.iter().filter(|e| e.event == "resume") {
            let core = resume_core(e.source, e.target, &core_preempts, &last_core);
            close_seg(&mut open_seg, &mut segments, e.source, ts);
            open_seg_at(
                &mut open_seg,
                &mut last_core,
                &mut segments,
                e.target,
                ts,
                &core,
            );
        }

        // Pass B — naked preempt (no matching resume at this tick).
        for e in evs.iter().filter(|e| e.event == "preempt") {
            if resumed_srcs.contains(e.target) {
                continue;
            }
            close_seg(&mut open_seg, &mut segments, e.target, ts);
            if is_core_entity(e.source) {
                last_core.insert(e.target.to_string(), e.source.to_string());
            } else if let Some(c) = core_from_task_entity(e.source) {
                last_core.insert(e.target.to_string(), c);
            }
        }
    }

    // V1 flushes its `open_seg` dict in insertion order (a re-opened task
    // was popped and re-inserted, so it sits at the end).
    let mut still_open: Vec<(u64, String)> = open_seg
        .map
        .iter()
        .map(|(task, &(_, _, seq))| (seq, task.clone()))
        .collect();
    still_open.sort_unstable();
    for (_, task) in still_open {
        close_seg(&mut open_seg, &mut segments, &task, time_max);
    }

    SegmentReconstruction {
        segments,
        symbols: open_seg.symbols,
        time_min,
        time_max,
    }
}

/// Per-core segment lists (TICK-named segments excluded, sorted by start —
/// ties broken by original `segments` order, matching Python's stable
/// sort) plus the first-seen raw task name for each merge key. V1 builds
/// both of these in a single pass over `segments` (`_core_segs_build` /
/// `_mk_repr` in `_parse_btf`'s own post-processing) and reuses
/// them across several later post-processing steps — sync-object tracking
/// ([`crate::parser::sync`]) and (eventually) priority-episode tracking
/// both need exactly this pair of tables, so it lives here rather than
/// being rebuilt by each caller.
pub struct CoreLookup {
    pub core_segs: HashMap<String, Vec<Segment>>,
    pub task_repr: HashMap<String, String>,
}

/// Builds [`CoreLookup`] from a trace's reconstructed segments. Port of
/// the `for seg in segments:` loop that builds `_mk_cache`/`_mk_repr`/
/// `_core_segs_build` in `_parse_btf`.
pub fn build_core_lookup(segments: &[Segment], symbols: &SymbolTable) -> CoreLookup {
    let mut mk_cache: HashMap<String, String> = HashMap::new();
    let mut task_repr: HashMap<String, String> = HashMap::new();
    let mut core_segs: HashMap<String, Vec<Segment>> = HashMap::new();

    for seg in segments {
        let task = symbols.task(seg.task);
        if is_core_entity(task) || task.is_empty() {
            continue;
        }
        let mk = mk_cache
            .entry(task.to_string())
            .or_insert_with(|| task_merge_key(task))
            .clone();
        task_repr.entry(mk).or_insert_with(|| task.to_string());

        // TICK is rendered on the time-scale ruler, not as a core-row
        // segment — excluded here, same as V1's `_core_segs_build`.
        let (_, _, name) = parse_task_name(task);
        if name != "TICK" {
            core_segs
                .entry(symbols.core(seg.core).to_string())
                .or_default()
                .push(*seg);
        }
    }
    for segs in core_segs.values_mut() {
        segs.sort_by_key(|s| s.start); // stable: ties keep `segments` order.
    }
    CoreLookup {
        core_segs,
        task_repr,
    }
}

/// Span covering painted activity (run segments, STI events, tick marks) —
/// port of `_drawable_time_range`. This is the range V1 actually
/// reports/displays (e.g. `trace_model.json`'s `span`), tighter than
/// [`SegmentReconstruction::time_min`]/`time_max`: boot-time `task_create` /
/// `set_frequency` events are excluded so fit-to-window doesn't leave a
/// blank left margin. `sti_and_tick_times` covers both `STI` event times
/// and `TICK` mark times together — V1 keeps those in two separate lists
/// (`sti_events`, `tick_sti_times`) for other reasons (channel rendering
/// vs. ruler marks), but this particular calculation treats every
/// timestamp in either list identically, so callers may pass one combined
/// iterator.
pub fn drawable_time_range(
    segments: &[Segment],
    sti_and_tick_times: impl IntoIterator<Item = i64>,
) -> Option<(i64, i64)> {
    let mut bounds: Option<(i64, i64)> = None;
    let touch = |bounds: &mut Option<(i64, i64)>, t: i64| {
        *bounds = Some(match *bounds {
            None => (t, t),
            Some((lo, hi)) => (lo.min(t), hi.max(t)),
        });
    };
    for seg in segments {
        touch(&mut bounds, seg.start);
        touch(&mut bounds, seg.end);
    }
    for t in sti_and_tick_times {
        touch(&mut bounds, t);
    }
    bounds.filter(|&(lo, hi)| hi > lo)
}

/// `time_min`/`time_max` over every event whose `event_type != "C"`, in
/// file order (matching V1's single initial-scan pass exactly, rather
/// than filtering-then-min/max, so the "first non-C event seeds both
/// bounds" edge case can't silently differ).
fn time_bounds(events: &Events) -> (i64, i64) {
    let mut bounds: Option<(i64, i64)> = None;
    for ev in events {
        if &**ev.event_type == "C" {
            continue;
        }
        bounds = Some(match bounds {
            None => (ev.time, ev.time),
            Some((lo, hi)) => (lo.min(ev.time), hi.max(ev.time)),
        });
    }
    bounds.unwrap_or((0, 0))
}

struct TEvent<'a> {
    source: &'a str,
    target: &'a str,
    event: &'a str,
}

/// Indices of the `T`-events by ascending timestamp. The sort is stable,
/// so each tick keeps its original file order, matching Python's
/// insertion-ordered `Dict[int, List[Tuple]]` without a map of per-tick
/// lists.
fn t_events_in_time_order(events: &Events) -> Vec<usize> {
    let mut order: Vec<usize> = events.indices_of_type("T").collect();
    order.sort_by_key(|&i| events.time(i));
    order
}

/// For every `preempt` event *this tick* whose source names (or resolves
/// to) a core, records `target -> that core`. Used by [`resume_core`] to
/// find the core a same-tick `resume` happened on when the `resume`'s own
/// source doesn't say so directly.
fn same_tick_core_preempts(evs: &[TEvent<'_>]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for e in evs.iter().filter(|e| e.event == "preempt") {
        let core = if is_core_entity(e.source) {
            Some(e.source.to_string())
        } else {
            core_from_task_entity(e.source)
        };
        if let Some(core) = core {
            map.insert(e.target.to_string(), core);
        }
    }
    map
}

/// Which core a `resume` event happened on, in V1's exact fallback order.
fn resume_core(
    src: &str,
    tgt: &str,
    core_preempts: &HashMap<String, String>,
    last_core: &HashMap<String, String>,
) -> String {
    core_preempts
        .get(src)
        .cloned()
        .or_else(|| is_core_entity(src).then(|| src.to_string()))
        .or_else(|| last_core.get(src).cloned())
        .or_else(|| core_from_task_entity(src))
        .or_else(|| core_from_task_entity(tgt))
        .unwrap_or_else(|| "Core_0".to_string())
}

/// Open `(start, core, insertion seq)` interval per task — V1's
/// insertion-ordered `open_seg` dict. The sequence number stands in for
/// dict order, which only matters for the end-of-trace flush.
#[derive(Default)]
struct OpenSegs {
    map: HashMap<String, (i64, String, u64)>,
    next_seq: u64,
    /// Task and core IDs, in first-seen order.
    symbols: SymbolTable,
}

/// Seals `task`'s open interval (if any) into a [`Segment`] ending at
/// `end_time`. A zero- or negative-length interval (`end_time <= start`)
/// is dropped, matching V1's `if end_time > start:` guard.
fn close_seg(open_seg: &mut OpenSegs, segments: &mut Vec<Segment>, task: &str, end_time: i64) {
    if let Some((start, core, _)) = open_seg.map.remove(task) {
        if end_time > start {
            segments.push(Segment {
                task: open_seg.symbols.intern_task(task),
                start,
                end: end_time,
                core: open_seg.symbols.intern_core(&core),
            });
        }
    }
}

/// Closes whatever was open for `task` (if anything), then opens a new
/// interval for it starting at `start_time` on `core`.
fn open_seg_at(
    open_seg: &mut OpenSegs,
    last_core: &mut HashMap<String, String>,
    segments: &mut Vec<Segment>,
    task: &str,
    start_time: i64,
    core: &str,
) {
    close_seg(open_seg, segments, task, start_time);
    let seq = open_seg.next_seq;
    open_seg.next_seq += 1;
    open_seg
        .map
        .insert(task.to_string(), (start_time, core.to_string(), seq));
    last_core.insert(task.to_string(), core.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_still_open_at_end_flush_in_v1_dict_order() {
        // Z opens first, then Y, A, M; Z is re-opened last, which moves it
        // to the end of V1's insertion-ordered `open_seg`.
        let text = "\
100,Core_0,0,T,Z,0,resume,\n110,Core_1,0,T,Y,0,resume,\n\
120,Core_2,0,T,A,0,resume,\n130,Core_3,0,T,M,0,resume,\n\
140,Core_0,0,T,Z,0,preempt,\n150,Core_0,0,T,Z,0,resume,\n\
200,Core_1,0,STI,x,0,trigger,\n";
        let r = reconstruct_segments(&crate::parser::parse_lines(text).events);
        let order: Vec<&str> = r
            .segments
            .iter()
            .map(|s| &**r.symbols.task(s.task))
            .collect();
        assert_eq!(order, ["Z", "Y", "A", "M", "Z"]);
    }
    use crate::parser::parse_lines;

    fn named(r: &SegmentReconstruction) -> Vec<(&str, i64, i64, &str)> {
        r.segments
            .iter()
            .map(|s| {
                (
                    &**r.symbols.task(s.task),
                    s.start,
                    s.end,
                    &**r.symbols.core(s.core),
                )
            })
            .collect()
    }

    fn segments_for(text: &str) -> SegmentReconstruction {
        reconstruct_segments(&parse_lines(text).events)
    }

    #[test]
    fn a_minimal_context_switch_produces_two_segments() {
        // Core_0 preempts A (naked — no matching resume src="A"), then
        // resumes B. Matches the shape every real preempt/resume pair in
        // tests/traces/smp_basic.btf takes.
        let r = segments_for(
            "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1100,Core_0,0,T,B,0,resume,\n\
1300,Core_0,0,T,B,0,preempt,\n\
",
        );
        assert_eq!(r.time_min, 1000);
        assert_eq!(r.time_max, 1300);
        // A: opened at 1000 (resume), closed at 1100 (preempt, naked).
        // B: opened at 1100 (resume), closed at time_max (1300) since its
        // own preempt has no following resume in this snippet.
        assert_eq!(
            named(&r),
            vec![("A", 1000, 1100, "Core_0"), ("B", 1100, 1300, "Core_0"),]
        );
    }

    #[test]
    fn c_events_never_move_time_bounds_but_t_events_do() {
        let r = segments_for(
            "\
1,Core_0,0,C,Core_0,0,set_frequency,1\n\
1013196,Core_0,0,C,Core_0,0,set_frequency,20000000\n\
2000,Core_0,0,T,A,0,resume,\n\
",
        );
        assert_eq!(r.time_min, 2000);
        assert_eq!(r.time_max, 2000);
    }

    #[test]
    fn sti_events_extend_time_bounds_but_never_produce_segments() {
        // STI events count toward time_min/time_max (V1 checks
        // event_type != "C", not event_type == "T") but never enter the
        // T-events-by-time map, so they can't open/close a segment.
        let r = segments_for(
            "\
1000,Core_0,0,T,A,0,resume,\n\
5000,Core_0,0,STI,mutex_event,0,trigger,take_mutex\n\
1200,Core_0,0,T,A,0,preempt,\n\
",
        );
        assert_eq!(r.time_max, 5000);
        assert_eq!(named(&r), vec![("A", 1000, 1200, "Core_0")]);
    }

    #[test]
    fn an_unclosed_task_with_no_later_event_produces_no_segment() {
        // A single resume with nothing after it: time_max equals its own
        // start, so closing it at end-of-file gives end == start, which
        // `close_seg`'s `end_time > start` guard drops — not a segment of
        // length zero.
        let r = segments_for("1000,Core_0,0,T,A,0,resume,\n");
        assert!(r.segments.is_empty());
    }

    #[test]
    fn an_unclosed_task_closes_at_time_max_when_a_later_event_exists() {
        // A's resume is never explicitly preempted, but a later STI event
        // (which doesn't touch the state machine, only time_max) proves
        // the trailing "close everything still open" pass fires.
        let r = segments_for(
            "\
1000,Core_0,0,T,A,0,resume,\n\
9000,Core_0,0,STI,mutex_event,0,trigger,take_mutex\n\
",
        );
        assert_eq!(named(&r), vec![("A", 1000, 9000, "Core_0")]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_segment_count_exactly() {
        // tests/expected/smp_basic/trace_model.json's summary.segments == 2899.
        let r = segments_for(&fixture_text());
        assert_eq!(r.segments.len(), 2899);
    }

    #[test]
    fn real_fixture_raw_time_bounds_are_wider_than_the_drawable_span() {
        // The raw initial scan includes the boot-time task_create burst at
        // the very start (all logged at the file's first timestamp) and
        // whatever trails after the last real segment — wider than what
        // V1 actually reports. Pins down the exact gap so a future change
        // to either bound doesn't silently drift without a test noticing.
        let r = segments_for(&fixture_text());
        assert_eq!(r.time_min, 1_013_196);
        assert_eq!(r.time_max, 1_310_636);
        assert_eq!(r.time_max - r.time_min, 297_440); // vs. golden span_ns 297346 — 94 wider.
    }

    #[test]
    fn drawable_time_range_matches_v1s_golden_span_exactly() {
        // tests/expected/smp_basic/trace_model.json's span_ns == 297346
        // (time_max - time_min in this trace's own unit, "us" — the field
        // is misnamed in V1's JSON, not actually nanoseconds; see
        // docs/v1-reference/00-overview.md's note on trusting the source
        // over a summary when the two disagree).
        let text = fixture_text();
        let parsed = parse_lines(&text);
        let r = reconstruct_segments(&parsed.events);
        let sti_and_tick_times = parsed.events.of_type("STI").map(|e| e.time);
        let (lo, hi) =
            drawable_time_range(&r.segments, sti_and_tick_times).expect("non-empty trace");
        // V1's own `info` CLI reports this exact pair: "Span: 297.346 ms
        // (1013290 … 1310636 us)" — cross-checked against the live app,
        // not just trace_model.json's derived span_ns.
        assert_eq!(lo, 1_013_290); // != r.time_min (1_013_196) — the task_create burst is excluded.
        assert_eq!(hi, 1_310_636);
        assert_eq!(hi - lo, 297_346);
    }

    fn fixture_text() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"))
    }

    #[test]
    fn core_lookup_excludes_tick_from_core_segs_but_not_from_task_repr() {
        let r = segments_for(
            "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1100,Core_0,0,T,Worker[1],0,preempt,\n\
1100,Core_0,0,T,TICK,0,resume,\n\
1200,Core_0,0,T,TICK,0,preempt,\n\
",
        );
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        // TICK ran on Core_0 too, but its segment is excluded from the
        // core-row table.
        let core0 = &lookup.core_segs["Core_0"];
        assert_eq!(core0.len(), 1);
        assert_eq!(&**r.symbols.task(core0[0].task), "Worker[1]");
        // ...while task_repr (used for label lookups, not core rows) does
        // still record TICK's own merge key.
        assert!(lookup.task_repr.values().any(|raw| raw == "TICK"));
    }

    #[test]
    fn core_lookup_picks_the_first_seen_raw_name_per_merge_key() {
        // "[0/1]Worker" and "[1/1]Worker" collapse to the same merge key;
        // the first one encountered (in `segments` order) becomes the repr.
        let r = segments_for(
            "\
1000,Core_0,0,T,[0/1]Worker,0,resume,\n\
1100,Core_0,0,T,[0/1]Worker,0,preempt,\n\
1100,Core_1,0,T,[1/1]Worker,0,resume,\n\
1200,Core_1,0,T,[1/1]Worker,0,preempt,\n\
",
        );
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        let mk = task_merge_key("[0/1]Worker");
        assert_eq!(lookup.task_repr.get(&mk), Some(&"[0/1]Worker".to_string()));
    }

    #[test]
    fn core_lookup_sorts_each_cores_segments_by_start() {
        let r = segments_for(&fixture_text());
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        for segs in lookup.core_segs.values() {
            for pair in segs.windows(2) {
                assert!(pair[0].start <= pair[1].start);
            }
        }
    }
}
