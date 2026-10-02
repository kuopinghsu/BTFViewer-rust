//! The immutable `Trace` model — assembles every `parser::*` post-processing
//! pass into one owned structure, mirroring `parser.py`'s `BtfTrace`
//! dataclass and the single `_parse_btf` function that populates it.
//!
//! Only fields backed by an already-ported `parser::*` pass are included.
//! `BtfTrace` itself carries a great deal more: LOD pyramids
//! (`seg_lod_by_merge_key`/`core_seg_lod`/…), viewport bisect caches
//! (`*_starts`), `core_task_order`/`core_task_segs`, most of the
//! full-trace statistics harvest (`task_cpu_ns`/`migration_rows_full`/…),
//! `tick_sti_times`/`tick_sti_counts`, `lock_bounce_migration_ns`, and
//! `task_affinity_mask` — none of that is stubbed here with placeholder
//! values; it's simply absent until the pass that builds it exists. See
//! `PROGRESS.md` for what's covered and what's next.
//!
//! Eventual target shape (typed IDs / symbol table instead of repeated
//! strings, LOD store, etc.) is still the right direction long-term:
//!
//! ```text
//! pub struct TaskId(u32);
//! pub struct CoreId(u16);
//! pub struct Trace {
//!     metadata: Metadata,
//!     symbols: SymbolTable,
//!     segments: Vec<Segment>,   // typed IDs instead of raw task/core strings
//!     indexes: TraceIndexes,
//!     lod: LodStore,
//!     ...
//! }
//! ```
//!
//! but isn't worth doing before `btf-analysis`/`btf-report` exist to prove
//! the shape actually fits real callers — see `PROGRESS.md`'s note on
//! this. For now, [`Trace`] stores raw `String` task/core names directly
//! (same representation `parser::*` already produces), not because the
//! typed-ID design was rejected, but because premature typed-ID plumbing
//! with only one real caller (this crate's own tests) can't validate
//! itself against anything.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::format::task_name::{task_merge_key, task_sort_key};
use crate::parser::lifecycle::{
    build_task_create_index, scan_task_create_signals, task_affinity_signals, task_lifecycle_rows,
    task_resume_ready_signals, task_suspend_signals, TaskLifecycleRow,
};
use crate::parser::migrations::{detect_migrations, migrations_by_merge_key, Migration};
use crate::parser::priority::{build_priority_data, PriorityEpisode};
use crate::parser::scheduling::scheduling_stats;
use crate::parser::segments::{
    build_core_lookup, drawable_time_range, reconstruct_segments, Segment,
};
use crate::parser::sti::{
    build_sti_derived, sti_event_count, sti_event_times, sti_events, tick_sti_signals, StiDerived,
    StiEvent,
};
use crate::parser::sync::{
    build_lock_bounce_migration_set, build_sync_object_data, queue_sem_level_signals,
    sync_wait_signals, SyncIssue, SyncObject,
};
use crate::parser::{parse_lines, Events, ParseDiagnostic, ParsedLines, Sym};
use crate::symbols::{CoreId, SymbolTable, TaskId};

/// Header fields from a BTF file's `#key value` comment lines (before the
/// first event line), plus the `timeScale` unit every timestamp in the file
/// is expressed in. Port of `parser.py`'s `meta: Dict[str, str]` +
/// `time_scale` local variables — kept together here since V1 always reads
/// and writes them as one unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Every recorded `#key value` pair, keyed exactly as written in the
    /// file except for `timeScale`, which is normalized to that exact
    /// casing regardless of how the file spelled it (`#timescale` per the
    /// BTF spec table vs. `#timeScale` as FreeRTOS/Vector emitters and this
    /// app's own exports write it — `parser.py` accepts either case on
    /// read and stores the canonical `timeScale` key).
    pub fields: BTreeMap<String, String>,
    /// Keys in the order the file first set them — V1's `meta` dict order
    /// (a repeated key updates its value but keeps its first position).
    /// Needed wherever V1 serialises `meta` without sorting (Perfetto's
    /// `btf_meta`, a reconstructed slice header).
    pub order: Vec<String>,
}

impl Metadata {
    /// Set `key` (first occurrence fixes its position in [`Self::order`]).
    pub fn insert(&mut self, key: &str, value: String) {
        if self.fields.insert(key.to_string(), value).is_none() {
            self.order.push(key.to_string());
        }
    }

    /// `(key, value)` pairs in file order.
    pub fn ordered(&self) -> impl Iterator<Item = (&str, &str)> {
        self.order
            .iter()
            .map(|k| (k.as_str(), self.fields[k].as_str()))
    }

    /// The unit every timestamp in the file is expressed in (`ns`, `us`,
    /// `ms`, …). Defaults to `"ns"` when the file never set `#timeScale` —
    /// matches `parser.py`'s `time_scale = "ns"` initial value.
    pub fn time_scale(&self) -> &str {
        self.fields
            .get("timeScale")
            .map(String::as_str)
            .unwrap_or("ns")
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }
}

/// A fully post-processed BTF trace. Port of the subset of `BtfTrace`
/// backed by an already-implemented `parser::*` pass — see the module
/// docs for exactly what's excluded and why.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    pub meta: Metadata,
    /// The window this trace was restricted to ([`Scope::Full`] for an
    /// ordinary parse). Outputs derived from the trace label themselves
    /// with it.
    pub scope: Scope,
    /// `(task, core)` of the slices the window cut at its low / high edge.
    /// Empty for a whole trace. See [`Self::without_cut_slices`].
    pub cut_at_lo: HashSet<(TaskId, CoreId)>,
    pub cut_at_hi: HashSet<(TaskId, CoreId)>,
    /// Lines with ≥7 CSV fields but an unparseable timestamp — counted,
    /// not fatal. Port of `_skipped_lines`.
    pub skipped_lines: usize,
    pub malformed_lines: usize,
    /// Non-fatal tokenizer failures with physical source line and reason.
    pub parse_diagnostics: Vec<ParseDiagnostic>,
    pub segments: Vec<Segment>,
    /// The task and core names [`Self::segments`] refer to by ID.
    pub symbols: SymbolTable,
    /// The *drawable* span (port of `BtfTrace.time_min`/`time_max`, which
    /// `_parse_btf` overwrites with `_drawable_time_range`'s result before
    /// storing them — the wider raw initial-scan bounds are a transient
    /// local in V1, never actually kept on the trace). Falls back to
    /// those raw initial-scan bounds when the trace has no drawable
    /// activity at all (e.g. zero segments and zero STI/TICK events).
    pub time_min: i64,
    pub time_max: i64,
    pub migrations: Vec<Migration>,
    pub migrations_by_mk: HashMap<String, Vec<Migration>>,
    /// Merge key -> first-seen raw representative name, from
    /// context-switch segments only (a task created but never scheduled
    /// won't appear here — see `task_create_repr` for that fallback).
    pub task_repr: HashMap<String, String>,
    /// Every merge key with at least one context-switch segment (i.e. a
    /// key in `task_repr`), sorted by [`task_sort_key`] applied to its
    /// representative raw name — user tasks first, then IDLE, then TICK —
    /// with TICK's own merge key excluded entirely (rendered on the
    /// time-scale ruler, not as a task). Port of `BtfTrace.tasks`.
    pub tasks: Vec<String>,
    /// Per-core segment lists, TICK-named segments excluded, sorted by
    /// start. Port of `BtfTrace.core_segs` (this crate doesn't yet build
    /// the further-derived `core_task_order`/`core_task_segs` V1 also
    /// caches alongside it).
    pub core_segs: HashMap<String, Vec<Segment>>,
    /// `core_segs`' keys, sorted numerically by the trailing `Core_<N>`
    /// digits (non-`Core_*` names sort last, alphabetically). Port of
    /// `BtfTrace.core_names`.
    pub core_names: Vec<String>,
    /// Number of context switches (consecutive-segment transitions on the
    /// same core) across the whole trace. Port of
    /// `BtfTrace.sched_ctx_switches`.
    pub context_switches: usize,
    /// Inter-slice idle gap (ns) for each of those transitions, one entry
    /// per `context_switches` — order is whatever `scheduling_stats`
    /// produced, not meaningful on its own (only sum/max are). Port of
    /// `BtfTrace.sched_core_gaps`.
    pub core_gaps_ns: Vec<i64>,
    /// Number of `STI`-type events, excluding `TICK` and tag channels —
    /// port of `_trace_summary_snapshot`'s `sti_events` (whole-trace
    /// scope). Kept as its own field rather than derived from `sti`
    /// (which doesn't retain a raw count) or from a stored raw event
    /// list — see `parser::sti::sti_event_count`. `Trace` deliberately
    /// doesn't retain the full raw event list itself (V1's `BtfTrace`
    /// does, as `sti_events`); where something genuinely needs a specific
    /// STI-derived signal this crate hasn't already produced elsewhere
    /// (like `task_resume_ready_signals` below), it gets its own small,
    /// purpose-built field instead — not a general "raw events" bag.
    pub sti_event_count: usize,
    /// Time of every `STI`-type event excluding `TICK` (tag channels
    /// included, unlike [`sti_event_count`]), sorted ascending. Port of
    /// V1's `trace.sti_event_times` — its only current consumer is the
    /// "Core Migrations" CSV export's STI-proximity column
    /// (`_migration_sti_near_count`), which needs the raw sorted times
    /// for a bisect-window search, not a count.
    pub sti_event_times: Vec<i64>,
    /// Every non-`TICK` STI event in file order — V1's `trace.sti_events`.
    pub sti_events: Vec<StiEvent>,
    pub sti: StiDerived,
    /// `(time, tick_count)` for every literal `STI` `TICK` event,
    /// time-sorted, split into parallel vectors (matching V1's own
    /// `tick_sti_times`/`tick_sti_counts` field pair). `TICK` is excluded
    /// from `sti` above entirely — this is the only place it's kept, and
    /// only because `timing::tick_health_report` genuinely needs it.
    pub tick_sti_times: Vec<i64>,
    pub tick_sti_counts: Vec<Option<i64>>,
    /// Merge key -> earliest task-creation time seen (from either a bare
    /// `"task_create"` note or a `"create pri:N"` note on a `T` event).
    pub task_create_times: HashMap<String, i64>,
    /// Merge key -> first-seen raw name at creation time — the fallback
    /// label source for a task that's created but never scheduled (so it
    /// never appears in `task_repr`).
    pub task_create_repr: HashMap<String, String>,
    /// Every `(merge_key, ready_ns)` pair from a `task`-channel STI
    /// `resume Name` note — the "task became ready to run again" signal
    /// `btf-analysis`'s dispatch-latency metric pairs against the next
    /// segment start for that task. Port of the STI-scanning half of
    /// `_dispatch_latency_by_mk`; see
    /// `parser::lifecycle::task_resume_ready_signals`'s own doc comment
    /// for how this differs from `task_lifecycle_rows`'s resume-note
    /// handling (an unnamed resume is dropped here, not attributed to a
    /// fallback identity).
    pub task_resume_ready_signals: Vec<(String, i64)>,
    /// Narrow task-channel `suspend Name` signal set used by ready-gap /
    /// switch-reason classification. Kept purpose-built rather than
    /// retaining every raw STI event on the immutable trace.
    pub task_suspend_signals: Vec<(String, i64)>,
    /// `(time_ns, source_core)` for mutex/semaphore/queue `take`/`recv`
    /// signals, used as possible blocking causes for off-CPU gaps.
    pub sync_wait_signals: Vec<(i64, String)>,
    /// Every `(merge_key, time_ns, mask)` affinity-set signal, in file
    /// order (unsorted, ungrouped — `btf-analysis::scheduling::task_core_affinity`
    /// sorts and groups by task itself, mirroring
    /// `_task_core_affinity_rows`'s own per-task history construction).
    /// Port of the STI-scanning half of `_task_core_affinity_rows`; see
    /// `parser::lifecycle::task_affinity_signals`'s own doc comment.
    pub task_affinity_signals: Vec<(String, i64, i64)>,
    pub task_base_priority: HashMap<String, i64>,
    pub priority_episodes: Vec<PriorityEpisode>,
    pub priority_episodes_by_mk: HashMap<String, Vec<PriorityEpisode>>,
    pub has_priority_instrumentation: bool,
    pub sync_objects: HashMap<String, SyncObject>,
    pub sync_issues: Vec<SyncIssue>,
    pub has_sync_object_instrumentation: bool,
    /// Timestamps (ns) of migrations that happened while a mutex was
    /// held across two different cores. Port of
    /// `BtfTrace.lock_bounce_migration_ns`; see
    /// `parser::sync::build_lock_bounce_migration_set`'s own doc comment.
    pub lock_bounce_migration_ns: std::collections::HashSet<i64>,
    /// `(time_ns, delta)` give/send/take/recv/create signals for every
    /// queue/semaphore, keyed by sync-object key — the raw material
    /// `synchronization::queue_sem_level_rows` replays into a running
    /// fill-level history. See
    /// `parser::sync::queue_sem_level_signals`'s own doc comment for why
    /// this is a purpose-built signal, not a general raw-event bag.
    pub sync_level_signals: HashMap<String, Vec<(i64, i32)>>,
    /// Per-task lifecycle summary. Port of `_task_lifecycle_rows`'s
    /// result, precomputed here (rather than left as a `btf-analysis`
    /// function over `&Trace`, unlike almost every other metric in this
    /// project) because [`task_lifecycle_rows`] needs the raw event
    /// stream, which `Trace` deliberately doesn't retain — the same
    /// reason `build_priority_data`/`build_sync_object_data`'s *results*
    /// are cached fields here too, not just their raw inputs.
    pub task_lifecycle: Vec<TaskLifecycleRow>,
}

impl Trace {
    /// Parses and fully post-processes a BTF file's text in one call —
    /// the moral equivalent of `_parse_btf`, calling each already-ported
    /// pass in the same order V1 does and assembling the results.
    ///
    /// One ordering detail carried over deliberately: V1 calls
    /// `_build_priority_data`/`_build_sync_object_data` with the *raw*
    /// initial-scan `time_max` (used to force-close anything still open
    /// at end-of-trace), and only computes the tighter drawable span
    /// afterward for the trace's own `time_min`/`time_max` fields — so
    /// this function passes `recon.time_max` (not the drawable one) into
    /// both of those, matching that order exactly rather than the more
    /// "obviously correct at a glance" choice of reusing this trace's own
    /// displayed span for both purposes.
    pub fn from_text(text: &str) -> Trace {
        Self::from_parsed(parse_lines(text))
    }

    /// The trace restricted to `scope` (TODO §10 — one scope model for
    /// Statistics, Findings, Compare, reports and the CLI). A [`Scope::Full`]
    /// is exactly [`Self::from_text`].
    pub fn from_text_scoped(text: &str, scope: Scope) -> Trace {
        match scope {
            Scope::Full => Self::from_text(text),
            Scope::Range { lo, hi } => Self::from_parsed(scope_events(parse_lines(text), lo, hi)),
        }
    }

    /// [`Self::from_text_scoped`] over a trace file, streaming a plain-text
    /// file instead of reading it whole first
    /// ([`crate::format::source::parse_source_cancellable`]).
    pub fn from_path_scoped(
        path: &std::path::Path,
        scope: Scope,
    ) -> Result<Trace, crate::format::source::LoadSourceError> {
        let parsed = crate::format::source::parse_source_cancellable(path, |_| true)?
            .expect("never cancelled");
        Ok(match scope {
            Scope::Full => Self::from_parsed(parsed),
            Scope::Range { lo, hi } => Self::from_parsed(scope_events(parsed, lo, hi)),
        })
    }

    /// Builds a trace from already-tokenized lines.
    pub fn from_parsed(parsed: ParsedLines) -> Trace {
        let scoped_range = parsed.scope;
        let (cut_at_lo, cut_at_hi) = (parsed.cut_at_lo, parsed.cut_at_hi);
        let parse_diagnostics = parsed.diagnostics;
        let recon = reconstruct_segments(&parsed.events);

        let sti_and_tick_times: Vec<i64> = parsed.events.of_type("STI").map(|e| e.time).collect();
        let (time_min, time_max) = drawable_time_range(&recon.segments, sti_and_tick_times)
            .unwrap_or((recon.time_min, recon.time_max));

        let migrations = match parsed.scoped_migrations {
            Some(migrations) => migrations,
            None => detect_migrations(&recon.segments, &recon.symbols),
        };
        let migrations_by_mk = migrations_by_merge_key(&migrations);
        let lookup = build_core_lookup(&recon.segments, &recon.symbols);
        let sti = build_sti_derived(&parsed.events);
        let sti_events_total = sti_event_count(&parsed.events);
        let sti_times = sti_event_times(&parsed.events);
        let sti_event_list = sti_events(&parsed.events);
        let (tick_sti_times, tick_sti_counts) = tick_sti_signals(&parsed.events);

        let signals = scan_task_create_signals(&parsed.events);
        let create_index = build_task_create_index(&signals);
        let resume_ready_signals = task_resume_ready_signals(&parsed.events);
        let suspend_signals = task_suspend_signals(&parsed.events);
        let wait_signals = sync_wait_signals(&parsed.events);
        let affinity_signals = task_affinity_signals(&parsed.events);

        let (
            task_base_priority,
            priority_episodes,
            priority_episodes_by_mk,
            has_priority_instrumentation,
        ) = build_priority_data(&parsed.events, &signals, recon.time_max, &lookup.task_repr);

        let (sync_objects, sync_issues, has_sync_object_instrumentation) = build_sync_object_data(
            &parsed.events,
            &recon.segments,
            &recon.symbols,
            recon.time_max,
        );
        let lock_bounce_migration_ns =
            build_lock_bounce_migration_set(&migrations_by_mk, &sync_objects);
        let sync_level_signals = queue_sem_level_signals(&parsed.events);

        let task_lifecycle = task_lifecycle_rows(
            &parsed.events,
            &recon.segments,
            &recon.symbols,
            &create_index,
            &lookup.task_repr,
        );
        let tasks = sorted_tasks(&lookup.task_repr);
        let core_names = sorted_core_names(&lookup.core_segs);
        let (context_switches, core_gaps_ns) = scheduling_stats(&lookup.core_segs);
        // A scoped trace's span is the window itself (V1: `span = hi - lo`), not
        // the extent of what happened inside it: idle edges still count as
        // time, so utilization is a share of the *window*.
        let (time_min, time_max) = scoped_range.unwrap_or((time_min, time_max));
        let mut meta = parsed.meta;
        // V1 records dropped bad-timestamp lines in `meta`, so every
        // export of it (info, Perfetto `btf_meta`) carries the count.
        if parsed.skipped_lines > 0 {
            meta.insert("_skipped_lines", parsed.skipped_lines.to_string());
        }
        let ids = |cuts: Vec<(Sym, Sym)>| -> HashSet<(TaskId, CoreId)> {
            cuts.iter()
                .filter_map(|(t, c)| Some((recon.symbols.task_id(t)?, recon.symbols.core_id(c)?)))
                .collect()
        };
        let (cut_at_lo, cut_at_hi) = (ids(cut_at_lo), ids(cut_at_hi));
        Trace {
            scope: scoped_range.map_or(Scope::Full, |(lo, hi)| Scope::Range { lo, hi }),
            cut_at_lo,
            cut_at_hi,
            meta,
            skipped_lines: parsed.skipped_lines,
            malformed_lines: parsed.malformed_lines,
            parse_diagnostics,
            segments: recon.segments,
            symbols: recon.symbols,
            time_min,
            time_max,
            migrations,
            migrations_by_mk,
            task_repr: lookup.task_repr,
            tasks,
            core_segs: lookup.core_segs,
            core_names,
            context_switches,
            core_gaps_ns,
            sti_event_count: sti_events_total,
            sti_event_times: sti_times,
            sti_events: sti_event_list,
            sti,
            tick_sti_times,
            tick_sti_counts,
            task_create_times: create_index.times,
            task_create_repr: create_index.repr,
            task_resume_ready_signals: resume_ready_signals,
            task_suspend_signals: suspend_signals,
            sync_wait_signals: wait_signals,
            task_affinity_signals: affinity_signals,
            task_base_priority,
            priority_episodes,
            priority_episodes_by_mk,
            has_priority_instrumentation,
            sync_objects,
            sync_issues,
            has_sync_object_instrumentation,
            lock_bounce_migration_ns,
            sync_level_signals,
            task_lifecycle,
        }
    }
}

/// The time window an analysis covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// The whole trace.
    #[default]
    Full,
    /// `[lo, hi]` in trace time units. Built from a cursor range (C1–Cn) or
    /// an explicit `--lo/--hi`; both mean the same thing here.
    Range { lo: i64, hi: i64 },
}

impl Scope {
    /// A range from two times in either order; equal times mean no range
    /// (`None`).
    pub fn range(a: i64, b: i64) -> Option<Scope> {
        (a != b).then(|| Scope::Range {
            lo: a.min(b),
            hi: a.max(b),
        })
    }
}

/// Restricts tokenized events to `[lo, hi]`, clamped to the trace's own
/// extent.
///
/// * Events whose time is inside the window are kept (`C` set_frequency
///   lines always are).
/// * A task running *across* a boundary is not lost: a synthetic `resume` at
///   `lo` (or `preempt` at `hi`) is added, so the clipped slice counts —
///   dropping the events outside would silently discard the part inside.
/// * State established before `lo` that has no event inside the window (a
///   mutex taken earlier, a priority boost already active) is unknown to the
///   scoped analysis; the trace-health checks report the resulting pairing
///   issues rather than hiding them.
/// * The scoped trace's `time_min`/`time_max` are the window itself.
pub fn scope_events(mut parsed: ParsedLines, lo: i64, hi: i64) -> ParsedLines {
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let recon = reconstruct_segments(&parsed.events);
    let sti_times: Vec<i64> = parsed.events.of_type("STI").map(|e| e.time).collect();
    let (full_lo, full_hi) =
        drawable_time_range(&recon.segments, sti_times).unwrap_or((recon.time_min, recon.time_max));
    let (lo, hi) = (lo.max(full_lo), hi.min(full_hi));
    let names = &recon.symbols;
    let synth = |events: &mut Events, time: i64, seg: &Segment, event: &str| {
        let (core, task) = (names.core(seg.core), names.task(seg.task));
        events.push(time, [core, "0", "T", task, "0", event, ""]);
    };
    let mut events = Events::default();
    for s in recon.segments.iter().filter(|s| s.start < lo && s.end > lo) {
        synth(&mut events, lo, s, "resume");
    }
    parsed
        .events
        .retain(|e| &**e.event_type == "C" || (lo <= e.time && e.time <= hi));
    events.append(&parsed.events);
    for s in recon.segments.iter().filter(|s| s.start < hi && s.end > hi) {
        synth(&mut events, hi, s, "preempt");
    }
    parsed.events = events;
    let cuts = |edge: fn(&Segment, i64) -> bool, at: i64| -> Vec<(Sym, Sym)> {
        recon
            .segments
            .iter()
            .filter(|s| edge(s, at))
            .map(|s| (names.task(s.task).clone(), names.core(s.core).clone()))
            .collect()
    };
    parsed.cut_at_lo = cuts(|s, t| s.start < t && s.end > t, lo);
    parsed.cut_at_hi = cuts(|s, t| s.start < t && s.end > t, hi);
    parsed.scoped_migrations = Some(
        detect_migrations(&recon.segments, &recon.symbols)
            .into_iter()
            .filter(|m| lo <= m.ns && m.ns <= hi)
            .collect(),
    );
    parsed.scope = (hi > lo).then_some((lo, hi));
    parsed
}

/// Every merge key in `task_repr` except TICK's own (`"TICK"` — it has no
/// `[id]` suffix form, so its merge key is the raw string itself), sorted
/// by [`task_sort_key`] applied to each key's representative raw name.
/// Port of the `tasks = sorted(...)` construction in `_parse_btf`.
fn sorted_tasks(task_repr: &HashMap<String, String>) -> Vec<String> {
    let mut tasks: Vec<String> = task_repr
        .keys()
        .filter(|mk| mk.as_str() != "TICK")
        .cloned()
        .collect();
    tasks.sort_by(|a, b| task_sort_key(&task_repr[a]).cmp(&task_sort_key(&task_repr[b])));
    tasks
}

/// `core_segs`' keys sorted numerically by the trailing `Core_<N>` digits
/// (a non-numeric or missing suffix sorts as if `N` were infinite; a name
/// not starting with `"Core_"` at all sorts after every `Core_*` name,
/// alphabetically). Port of `_core_sort_key`.
fn sorted_core_names(core_segs: &HashMap<String, Vec<Segment>>) -> Vec<String> {
    let mut names: Vec<String> = core_segs.keys().cloned().collect();
    names.sort_by_key(|c| core_sort_key(c));
    names
}

impl Trace {
    /// The raw task name a segment ran.
    pub fn seg_task(&self, seg: &Segment) -> &str {
        self.symbols.task(seg.task)
    }

    /// The core a segment ran on.
    pub fn seg_core(&self, seg: &Segment) -> &str {
        self.symbols.core(seg.core)
    }

    /// `segs` minus the slices a scope window cut at its edges. V1 measures
    /// execution time only over slices lying fully inside the window (a
    /// slice cut to a sliver would bias min/avg/jitter), while CPU share and
    /// utilisation still use the clipped part. Identity for a whole trace.
    pub fn without_cut_slices(&self, segs: &[Segment]) -> Vec<Segment> {
        segs.iter()
            .filter(|s| !self.is_cut_slice(s))
            .copied()
            .collect()
    }

    /// Whether the scope window cut `seg` at one of its edges. Always
    /// `false` for a whole trace.
    pub fn is_cut_slice(&self, seg: &Segment) -> bool {
        let Scope::Range { lo, hi } = self.scope else {
            return false;
        };
        let key = (seg.task, seg.core);
        (seg.start == lo && self.cut_at_lo.contains(&key))
            || (seg.end == hi && self.cut_at_hi.contains(&key))
    }

    /// Merge keys V1 treats as "migrated" (`_is_migrated_task` over
    /// `trace.tasks`, in task order): every task with a recorded migration —
    /// or, when the trace has **no** migrations at all (e.g. only IDLE tasks
    /// move, and IDLE groups never produce `Migration`s), every task that
    /// ran on two or more cores.
    pub fn migrated_task_keys(&self) -> Vec<&str> {
        if !self.migrations_by_mk.is_empty() {
            return self
                .tasks
                .iter()
                .filter(|mk| self.migrations_by_mk.contains_key(*mk))
                .map(String::as_str)
                .collect();
        }
        let mut cores: HashMap<String, HashSet<&str>> = HashMap::new();
        for seg in &self.segments {
            cores
                .entry(task_merge_key(self.symbols.task(seg.task)))
                .or_default()
                .insert(self.symbols.core(seg.core));
        }
        self.tasks
            .iter()
            .filter(|mk| cores.get(*mk).is_some_and(|c| c.len() >= 2))
            .map(String::as_str)
            .collect()
    }
}

/// Port of `_core_sort_key` / `_core_sort_key_tuple` (identical in V1):
/// `Core_<n>` numerically first, other `Core_*` next, then any other name,
/// ties broken alphabetically.
pub fn core_sort_key(c: &str) -> (u8, i64, String) {
    match c.strip_prefix("Core_") {
        Some(tail) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
            (0, tail.parse::<i64>().unwrap_or(i64::MAX), c.to_string())
        }
        Some(_) => (0, i64::MAX, c.to_string()),
        None => (1, i64::MAX, c.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_and_core_names_are_stored_once() {
        let t = Trace::from_text(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             300,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n\
             500,Core_0,0,T,A,0,resume,\n600,Core_0,0,T,A,0,preempt,\n",
        );
        let [a, b, c] = &t.segments[..] else {
            panic!("{:?}", t.segments)
        };
        assert!(a.task == b.task && b.task == c.task);
        assert!(a.core == c.core && a.core != b.core);
        assert_eq!((t.symbols.tasks().len(), t.symbols.cores().len()), (1, 2));
        let copy = &t.core_segs["Core_0"][0];
        assert_eq!(copy.task, a.task, "per-core lists share IDs");
        let [m1, m2] = &t.migrations[..] else {
            panic!("{:?}", t.migrations)
        };
        assert!(Sym::ptr_eq(&m1.merge_key, &m2.merge_key));
        let core0 = t.symbols.core(a.core);
        assert!(Sym::ptr_eq(&m1.from_core, core0) && Sym::ptr_eq(&m2.to_core, core0));
    }

    #[test]
    fn task_and_core_ids_are_assigned_in_first_seen_order() {
        let text = "100,Core_1,0,T,B,0,resume,\n200,Core_1,0,T,B,0,preempt,\n\
                    200,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n\
                    300,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n";
        let t = Trace::from_text(text);
        let names = |v: &[Sym]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(names(t.symbols.tasks()), ["B", "A"]);
        assert_eq!(names(t.symbols.cores()), ["Core_1", "Core_0"]);
        let again = Trace::from_text(text);
        assert_eq!(again.symbols, t.symbols);
        assert_eq!(again.segments, t.segments);
    }

    #[test]
    fn an_empty_trace_has_no_activity_and_falls_back_to_raw_bounds() {
        let trace = Trace::from_text("");
        assert!(trace.segments.is_empty());
        assert!(!trace.has_sync_object_instrumentation);
        assert!(!trace.has_priority_instrumentation);
        assert_eq!(trace.time_min, 0);
        assert_eq!(trace.time_max, 0);
        assert!(trace.tasks.is_empty());
        assert!(trace.core_names.is_empty());
        assert_eq!(trace.context_switches, 0);
        assert!(trace.core_gaps_ns.is_empty());
    }

    #[test]
    fn core_names_sort_numerically_and_tasks_exclude_tick() {
        // Core_2 also carries a TICK segment — excluded from `core_segs`
        // (so it can't be the *only* thing keeping Core_2 present here),
        // but Other[2]'s segment on the same core keeps it in `core_names`
        // regardless.
        let text = "\
1000,Core_10,0,T,Worker[1],0,resume,\n\
1050,Core_10,0,T,Worker[1],0,preempt,\n\
1050,Core_2,0,T,Other[2],0,resume,\n\
1060,Core_2,0,T,Other[2],0,preempt,\n\
1060,Core_2,0,T,TICK,0,resume,\n\
1070,Core_2,0,T,TICK,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        // Numeric order (Core_2 before Core_10), not lexicographic.
        assert_eq!(
            trace.core_names,
            vec!["Core_2".to_string(), "Core_10".to_string()]
        );
        let mut tasks = trace.tasks.clone();
        tasks.sort();
        let mut expected = vec![
            crate::format::task_name::task_merge_key("Worker[1]"),
            crate::format::task_name::task_merge_key("Other[2]"),
        ];
        expected.sort();
        assert_eq!(tasks, expected); // TICK's own merge key is not among them.
    }

    #[test]
    fn real_fixture_matches_every_previously_established_golden_number_at_once() {
        // Each of these numbers was already independently verified against
        // the real V1 parser in the module that owns it — this test's job
        // is only to confirm that assembling everything into one `Trace`
        // doesn't lose or corrupt any of them (wrong field wired to the
        // wrong pass, wrong `time_max` variable passed to a builder, …).
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let trace = Trace::from_text(&text);

        assert_eq!(trace.segments.len(), 2899);
        assert_eq!(trace.time_min, 1_013_290);
        assert_eq!(trace.time_max, 1_310_636);
        assert_eq!(trace.migrations.len(), 610);
        assert_eq!(
            trace
                .migrations
                .iter()
                .map(|m| &*m.merge_key)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            43
        );
        assert!(!trace.sti.sti_channels.is_empty());
        assert_eq!(trace.sti_event_count, 3134);
        assert_eq!(trace.sti_event_times.len(), 3431);
        assert_eq!(trace.task_resume_ready_signals.len(), 8);
        assert_eq!(trace.task_affinity_signals.len(), 4);
        assert_eq!(trace.sync_objects.len(), 22);
        assert!(trace.has_sync_object_instrumentation);
        assert!(trace.lock_bounce_migration_ns.is_empty());
        assert_eq!(trace.sync_level_signals.len(), 20);
        assert_eq!(
            trace
                .sync_level_signals
                .values()
                .map(Vec::len)
                .sum::<usize>(),
            785
        );
        assert_eq!(trace.task_base_priority.len(), 59);
        assert_eq!(trace.priority_episodes.len(), 7);
        assert!(trace.has_priority_instrumentation);
        assert_eq!(trace.task_lifecycle.len(), 59);
        assert_eq!(trace.tick_sti_times.len(), 321);
        assert_eq!(trace.tick_sti_counts.len(), 321);
        assert_eq!(trace.tick_sti_times[0], 1_014_353);
        assert_eq!(trace.tick_sti_counts[0], Some(0));
        assert_eq!(trace.meta.time_scale(), "us");

        // tests/expected/smp_basic/trace_model.json's summary.tasks == 59,
        // summary.context_switches == 2897; core_names and gap_avg/max
        // cross-checked directly against the live V1 parser's own
        // `trace.core_names` / `_trace_summary_snapshot`.
        assert_eq!(trace.tasks.len(), 59);
        assert_eq!(
            trace.core_names,
            vec!["Core_0".to_string(), "Core_1".to_string()]
        );
        assert_eq!(trace.context_switches, 2897);
        assert_eq!(trace.core_gaps_ns.len(), 2897);
        assert_eq!(
            crate::parser::scheduling::gap_avg_max_ns(&trace.core_gaps_ns),
            (14, 17)
        );
    }

    const SCOPE_TEXT: &str = "#timeScale us\n\
        0,Core_0,0,C,Core_0,0,set_frequency,1\n\
        100,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n\
        300,Core_0,0,T,B,0,resume,\n500,Core_0,0,T,B,0,preempt,\n\
        500,Core_1,0,T,A,0,resume,\n900,Core_1,0,T,A,0,preempt,\n\
        250,Core_0,0,STI,chan,0,trigger,x\n700,Core_0,0,STI,chan,0,trigger,y\n";

    #[test]
    fn a_scope_clips_slices_at_the_window_edges_instead_of_dropping_them() {
        let full = Trace::from_text(SCOPE_TEXT);
        assert_eq!(full.scope, Scope::Full);
        assert_eq!((full.time_min, full.time_max), (100, 900));
        // Window 200–600: A runs 100–300 (cut at 200), B 300–500, A again 500–900 (cut at 600).
        let t = Trace::from_text_scoped(SCOPE_TEXT, Scope::Range { lo: 200, hi: 600 });
        assert_eq!(t.scope, Scope::Range { lo: 200, hi: 600 });
        assert_eq!(
            (t.time_min, t.time_max),
            (200, 600),
            "the span is the window"
        );
        let mut segs: Vec<_> = t
            .segments
            .iter()
            .map(|s| (t.seg_task(s), t.seg_core(s), s.start, s.end))
            .collect();
        segs.sort_by_key(|s| s.2);
        assert_eq!(
            segs,
            [
                ("A", "Core_0", 200, 300),
                ("B", "Core_0", 300, 500),
                ("A", "Core_1", 500, 600)
            ]
        );
        // STI events outside the window are gone; the one inside stays.
        assert_eq!(t.sti_event_count, 1);
        // Tasks are those active in the window; the migration A: Core_0 → Core_1 is inside.
        assert_eq!(t.migrations.len(), 1);
    }

    #[test]
    fn slices_cut_by_the_window_are_remembered_and_can_be_left_out() {
        let t = Trace::from_text_scoped(SCOPE_TEXT, Scope::Range { lo: 200, hi: 600 });
        let kept = t.without_cut_slices(&t.segments);
        // A 200–300 and A 500–600 were cut; only B 300–500 is a whole slice.
        assert_eq!(kept.len(), 1);
        assert_eq!(
            (t.seg_task(&kept[0]), kept[0].start, kept[0].end),
            ("B", 300, 500)
        );
        // A slice that genuinely starts at the edge is not a cut one.
        let edge = Trace::from_text_scoped(SCOPE_TEXT, Scope::Range { lo: 300, hi: 500 });
        assert_eq!(edge.without_cut_slices(&edge.segments).len(), 1);
        // A whole trace keeps everything.
        let full = Trace::from_text(SCOPE_TEXT);
        assert_eq!(
            full.without_cut_slices(&full.segments).len(),
            full.segments.len()
        );
    }

    #[test]
    fn scopes_are_clamped_and_degenerate_ones_are_the_full_trace() {
        // A window wider than the trace is the whole trace's extent.
        let wide = Trace::from_text_scoped(
            SCOPE_TEXT,
            Scope::Range {
                lo: -1000,
                hi: 99999,
            },
        );
        assert_eq!((wide.time_min, wide.time_max), (100, 900));
        assert_eq!(
            wide.segments.len(),
            Trace::from_text(SCOPE_TEXT).segments.len()
        );
        // Reversed bounds are normalized; an empty range has no scope.
        assert_eq!(
            Scope::range(600, 200),
            Some(Scope::Range { lo: 200, hi: 600 })
        );
        assert_eq!(Scope::range(5, 5), None);
        assert_eq!(
            Trace::from_text_scoped(SCOPE_TEXT, Scope::Full)
                .segments
                .len(),
            3
        );
    }
}
