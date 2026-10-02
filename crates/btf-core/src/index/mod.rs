//! Trace indexes for the timeline: per-row span arrays with visible-range
//! search (TODO §7). A *row* is one timeline lane — a task (Task View) or a
//! core (Core View) — holding that lane's execution spans sorted by start.
//!
//! Visible-range queries are two binary searches, so a viewport never
//! scans the whole trace. Raw spans and LOD groups (see [`crate::lod`]) have
//! distinct range types ([`RawRange`] vs [`crate::lod::LodRange`]) whose
//! fields are private, so an index from one can't be used on the other.
//!
//! Invariants (checked by [`RowSpans::check_invariants`] and the tests):
//! `starts`, `ends`, `colors` have equal length; `starts` is ascending;
//! `max_end[i] == max(ends[..=i])`.

use std::ops::Range;

mod tag;

pub use tag::{LineStyle, TagChart, TagSeries};

use crate::format::task_name::{task_display_name, task_merge_key};
use crate::lod::RowLod;
use crate::trace::Trace;

/// A range of raw span indices inside one [`RowSpans`]. Only
/// [`RowSpans::visible`] creates one, and only [`RowSpans`] accessors take
/// one — so it can never index a LOD level by mistake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRange(Range<usize>);

impl RawRange {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One row's execution spans, sorted by start. `colors[i]` is the task
/// (color) id of span `i` — the task itself in Task View, the running task
/// in Core View.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowSpans {
    starts: Vec<i64>,
    ends: Vec<i64>,
    colors: Vec<u32>,
    /// Prefix maximum of `ends`: lets [`Self::visible`] binary-search the
    /// first span that can reach the viewport even if spans overlap.
    max_end: Vec<i64>,
}

impl RowSpans {
    /// Builds a row from `(start, end, color)` spans in any order; spans
    /// with `end <= start` are dropped. Sorting is stable, so equal starts
    /// keep their input order.
    pub fn new(mut spans: Vec<(i64, i64, u32)>) -> Self {
        spans.retain(|&(s, e, _)| e > s);
        spans.sort_by_key(|&(s, _, _)| s);
        let mut row = RowSpans {
            starts: Vec::with_capacity(spans.len()),
            ends: Vec::with_capacity(spans.len()),
            colors: Vec::with_capacity(spans.len()),
            max_end: Vec::with_capacity(spans.len()),
        };
        let mut running = i64::MIN;
        for (s, e, c) in spans {
            running = running.max(e);
            row.starts.push(s);
            row.ends.push(e);
            row.colors.push(c);
            row.max_end.push(running);
        }
        row
    }

    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// Spans that may intersect `[lo, hi)`: every span before the range
    /// ends at or before `lo`, every span after it starts at or after `hi`.
    /// (With overlapping spans a few returned spans may still end before
    /// `lo`; callers clip.) O(log n).
    pub fn visible(&self, lo: i64, hi: i64) -> RawRange {
        let first = self.max_end.partition_point(|&e| e <= lo);
        let last = self.starts.partition_point(|&s| s < hi);
        RawRange(first..last.max(first))
    }

    /// `(start, end, color)` for each span in `range`.
    pub fn spans(&self, range: &RawRange) -> impl Iterator<Item = (i64, i64, u32)> + '_ {
        range
            .0
            .clone()
            .map(|i| (self.starts[i], self.ends[i], self.colors[i]))
    }

    /// Every span, in start order.
    pub fn all(&self) -> RawRange {
        RawRange(0..self.len())
    }

    /// `(first start, max end)`, or `None` for an empty row.
    pub fn extent(&self) -> Option<(i64, i64)> {
        Some((*self.starts.first()?, *self.max_end.last()?))
    }

    /// The span covering time `t` (the latest-starting one if several do).
    pub fn span_at(&self, t: i64) -> Option<(i64, i64, u32)> {
        let last = self.starts.partition_point(|&s| s <= t);
        (0..last)
            .rev()
            .take_while(|&i| self.max_end[i] > t)
            .find(|&i| self.ends[i] > t)
            .map(|i| (self.starts[i], self.ends[i], self.colors[i]))
    }

    /// Verifies the documented invariants (used by tests and debug builds).
    pub fn check_invariants(&self) -> Result<(), String> {
        let n = self.starts.len();
        if self.ends.len() != n || self.colors.len() != n || self.max_end.len() != n {
            return Err("column lengths differ".into());
        }
        if self.starts.windows(2).any(|w| w[0] > w[1]) {
            return Err("starts not ascending".into());
        }
        let mut running = i64::MIN;
        for i in 0..n {
            running = running.max(self.ends[i]);
            if self.max_end[i] != running {
                return Err(format!("max_end[{i}] wrong"));
            }
            if self.ends[i] <= self.starts[i] {
                return Err(format!("span {i} is empty"));
            }
        }
        Ok(())
    }
}

/// Sorted instants (event times) with per-instant text. Drawn by stepping
/// per pixel with binary search (O(width · log n) per frame whatever the
/// count), so instants need no LOD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instants {
    times: Vec<i64>,
    texts: Vec<String>,
}

impl Instants {
    /// From `(time, text)` pairs in any order (stable by time).
    pub fn new(mut items: Vec<(i64, String)>) -> Self {
        items.sort_by_key(|(t, _)| *t);
        let (times, texts) = items.into_iter().unzip();
        Instants { times, texts }
    }

    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// How many instants fall in `[lo, hi)`. O(log n).
    pub fn count_in(&self, lo: i64, hi: i64) -> usize {
        let a = self.times.partition_point(|&t| t < lo);
        let b = self.times.partition_point(|&t| t < hi);
        b.saturating_sub(a)
    }

    /// The instant nearest `t` within `slack` units, as `(time, text)`.
    pub fn nearest(&self, t: i64, slack: i64) -> Option<(i64, &str)> {
        let i = self.times.partition_point(|&x| x < t);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter(|&j| j < self.times.len())
            .min_by_key(|&j| (self.times[j] - t).abs())
            .filter(|&j| (self.times[j] - t).abs() <= slack)
            .map(|j| (self.times[j], self.texts[j].as_str()))
    }

    /// The first instant at or after `t`.
    pub fn next_at_or_after(&self, t: i64) -> Option<i64> {
        self.times
            .get(self.times.partition_point(|&x| x < t))
            .copied()
    }
}

/// Every segment boundary of a view, for keyboard navigation and cursor
/// snapping: V1's `seg_start_by_merge_key` merged into one sorted list
/// (Shift+arrows step through starts) plus starts ∪ ends (Shift snaps a
/// cursor to either edge, `_snap_to_boundary`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Boundaries {
    starts: Vec<i64>,
    edges: Vec<i64>,
}

impl Boundaries {
    /// From the spans of `rows` (sorted, duplicates removed).
    pub fn from_rows(rows: &[TimelineRow]) -> Self {
        let mut starts = Vec::new();
        let mut edges = Vec::new();
        for row in rows {
            for (s, e, _) in row.spans.spans(&row.spans.all()) {
                starts.push(s);
                edges.push(s);
                edges.push(e);
            }
        }
        starts.sort_unstable();
        starts.dedup();
        edges.sort_unstable();
        edges.dedup();
        Boundaries { starts, edges }
    }

    /// The first segment start after `t` (V1: `bisect_right`), or the last
    /// start if none is later.
    pub fn next_start(&self, t: i64) -> Option<i64> {
        let i = self.starts.partition_point(|&s| s <= t);
        self.starts
            .get(i.min(self.starts.len().checked_sub(1)?))
            .copied()
    }

    /// The last segment start before `t` (V1: `bisect_left - 1`), or the
    /// first start if none is earlier.
    pub fn prev_start(&self, t: i64) -> Option<i64> {
        let i = self.starts.partition_point(|&s| s < t);
        self.starts.get(i.saturating_sub(1)).copied()
    }

    /// The segment start or end nearest `t` within `window` units, if any
    /// (ties go to the earlier edge).
    pub fn snap(&self, t: i64, window: i64) -> Option<i64> {
        let i = self.edges.partition_point(|&e| e < t);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter_map(|j| self.edges.get(j).copied())
            .filter(|e| (e - t).abs() <= window)
            .min_by_key(|e| (e - t).abs())
    }
}

/// One navigable slice: `(start, end, color id, core row index)`.
pub type NavSlice = (i64, i64, u32, usize);

/// Task slices in time order for Tab / Shift+Tab (V1 `view.py`
/// `_ensure_seg_nav_cache`): every task slice except TICK's, all cores
/// together and per core.
#[derive(Debug, Clone, Default)]
pub struct SegmentNav {
    all: Vec<NavSlice>,
    by_core: Vec<Vec<NavSlice>>,
}

impl SegmentNav {
    /// From `index`'s core rows; TICK is recognized by its display label.
    pub fn from_index(index: &TimelineIndex) -> Self {
        let tick: Vec<bool> = index.task_labels.iter().map(|l| l == "TICK").collect();
        let by_core: Vec<Vec<NavSlice>> = index
            .core_rows
            .iter()
            .enumerate()
            .map(|(core, row)| {
                row.spans
                    .spans(&row.spans.all())
                    .filter(|&(_, _, c)| !tick.get(c as usize).copied().unwrap_or(false))
                    .map(|(s, e, c)| (s, e, c, core))
                    .collect()
            })
            .collect();
        let mut all: Vec<NavSlice> = by_core.iter().flatten().copied().collect();
        all.sort_by_key(|n| n.0);
        SegmentNav { all, by_core }
    }

    /// The slices of core row `core`, or of all cores.
    pub fn slices(&self, core: Option<usize>) -> &[NavSlice] {
        match core {
            Some(c) => self.by_core.get(c).map_or(&[], Vec::as_slice),
            None => &self.all,
        }
    }

    /// Port of `_pick_next_task_by_time`: the first slice after (`forward`)
    /// or before `reference` whose task passes `ok` and differs from
    /// `current`, wrapping around once.
    pub fn pick(
        &self,
        core: Option<usize>,
        reference: i64,
        current: Option<u32>,
        forward: bool,
        ok: impl Fn(u32) -> bool,
    ) -> Option<NavSlice> {
        let events = self.slices(core);
        let fits = |n: &&NavSlice| ok(n.2) && current != Some(n.2);
        if forward {
            let i = events.partition_point(|n| n.0 <= reference);
            events[i..]
                .iter()
                .find(fits)
                .or_else(|| events.iter().find(fits))
                .copied()
        } else {
            let i = events.partition_point(|n| n.0 < reference);
            events[..i]
                .iter()
                .rev()
                .find(fits)
                .or_else(|| events.iter().rev().find(fits))
                .copied()
        }
    }
}

/// One timeline lane: label, raw spans, and their LOD pyramid.
#[derive(Debug, Clone)]
pub struct TimelineRow {
    pub label: String,
    /// Merge key (Task View) or core name (Core View).
    pub key: String,
    /// The row's own color id in Task View; `None` for a core row.
    pub color: Option<u32>,
    pub spans: RowSpans,
    pub lod: RowLod,
    /// Point markers drawn on the row (migrations, for task rows).
    pub markers: Instants,
}

impl TimelineRow {
    pub fn new(label: String, key: String, color: Option<u32>, spans: RowSpans) -> Self {
        let lod = RowLod::build(&spans);
        TimelineRow {
            label,
            key,
            color,
            spans,
            lod,
            markers: Instants::default(),
        }
    }
}

/// An STI channel lane: instant events on one channel.
#[derive(Debug, Clone)]
pub struct InstantRow {
    pub label: String,
    /// Color id (see [`TimelineIndex::task_labels`]).
    pub color: u32,
    pub events: Instants,
    /// A tag channel's values; such a row can expand into a waveform.
    pub tag: Option<TagSeries>,
}

/// An interval lane (V1 `_add_interval_horizontal_rows`): paired
/// `interval_start`/`interval_stop` spans of one id, with nested instances
/// culled (V1 `_interval_instances_cull_nested` — done once in time space,
/// which equals V1's per-viewport culling since a visible child implies a
/// visible parent), plus the raw start/stop marker ticks.
#[derive(Debug, Clone)]
pub struct IntervalRow {
    pub id: String,
    /// Spans; `row.color` is this lane's color id.
    pub row: TimelineRow,
    /// V1's `_interval_color(id)`.
    pub rgb: [u8; 3],
    pub starts: Instants,
    pub stops: Instants,
}

/// V1's `_INTERVAL_COLORS`.
pub const INTERVAL_COLORS: [[u8; 3]; 10] = [
    [0xE7, 0x4C, 0x3C],
    [0x2E, 0xCC, 0x71],
    [0xF3, 0x9C, 0x12],
    [0x34, 0x98, 0xDB],
    [0x9B, 0x59, 0xB6],
    [0x1A, 0xBC, 0x9C],
    [0xE9, 0x1E, 0x63],
    [0xF1, 0xC4, 0x0F],
    [0x00, 0xBC, 0xD4],
    [0xFF, 0x57, 0x22],
];

/// Port of `_interval_color`: `abs(int(id)) % 10`, 0 for a non-numeric id.
pub fn interval_color(id: &str) -> [u8; 3] {
    let n = crate::format::try_parse_btf_int(id).unwrap_or(0);
    INTERVAL_COLORS[(n.unsigned_abs() % INTERVAL_COLORS.len() as u64) as usize]
}

/// Drops instances fully inside another (port of
/// `_interval_instances_cull_nested`); input and output sorted by start.
pub fn cull_nested(spans: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut ordered = spans.to_vec();
    ordered.sort_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut kept: Vec<(i64, i64)> = Vec::new();
    for (s, e) in ordered {
        while kept.last().is_some_and(|&(ks, ke)| ks >= s && ke <= e) {
            kept.pop();
        }
        if kept.last().is_some_and(|&(ks, ke)| s >= ks && e <= ke) {
            continue;
        }
        kept.push((s, e));
    }
    kept
}

/// Every timeline view of a trace, plus the color-id → label table they
/// share.
#[derive(Debug, Clone, Default)]
pub struct TimelineIndex {
    pub task_rows: Vec<TimelineRow>,
    pub core_rows: Vec<TimelineRow>,
    /// Per core (parallel to `core_rows`): one row per task that ran on it,
    /// TICK excluded, in `trace.tasks` order — V1's expandable core
    /// sub-rows (`core_task_order`).
    pub core_task_rows: Vec<Vec<TimelineRow>>,
    /// STI channels in V1's channel order (`trace.sti.sti_channels`); tag
    /// channels carry a [`TagSeries`] too.
    pub sti_rows: Vec<InstantRow>,
    /// Interval lanes in V1's `interval_ids` order (shown with STI rows).
    pub interval_rows: Vec<IntervalRow>,
    /// Display label for each color id: tasks first (id = position in
    /// `trace.tasks`), then one id per STI channel, then per interval.
    pub task_labels: Vec<String>,
    /// Whether each color id is an IDLE or TICK task (drawn muted).
    pub task_is_system: Vec<bool>,
    pub time_min: i64,
    pub time_max: i64,
}

impl TimelineIndex {
    /// Task rows in `trace.tasks` order (with migration markers), core rows
    /// in `trace.core_names` order, STI rows in channel order.
    pub fn from_trace(trace: &Trace) -> Self {
        use std::collections::HashMap;
        let color_of: HashMap<&str, u32> = trace
            .tasks
            .iter()
            .enumerate()
            .map(|(i, mk)| (mk.as_str(), i as u32))
            .collect();
        let mut by_task: Vec<Vec<(i64, i64, u32)>> = vec![Vec::new(); trace.tasks.len()];
        let mut by_core: HashMap<&str, Vec<(i64, i64, u32)>> = HashMap::new();
        let color_by_id: Vec<Option<u32>> = trace
            .symbols
            .tasks()
            .iter()
            .map(|t| color_of.get(task_merge_key(t).as_str()).copied())
            .collect();
        for seg in &trace.segments {
            let Some(color) = color_by_id[seg.task.0 as usize] else {
                continue;
            };
            by_task[color as usize].push((seg.start, seg.end, color));
            by_core
                .entry(&**trace.symbols.core(seg.core))
                .or_default()
                .push((seg.start, seg.end, color));
        }
        let mut labels: Vec<String> = trace
            .tasks
            .iter()
            .map(|mk| {
                task_display_name(trace.task_repr.get(mk).map_or(mk.as_str(), String::as_str))
            })
            .collect();
        let mut task_is_system: Vec<bool> = trace
            .tasks
            .iter()
            .map(|mk| {
                let raw = trace.task_repr.get(mk).map_or(mk.as_str(), String::as_str);
                let (_, _, name) = crate::format::task_name::parse_task_name(raw);
                name == "TICK" || crate::format::task_name::is_idle_task_name(&name)
            })
            .collect();
        let task_rows = trace
            .tasks
            .iter()
            .zip(by_task)
            .enumerate()
            .map(|(i, (mk, spans))| {
                let mut row = TimelineRow::new(
                    labels[i].clone(),
                    mk.clone(),
                    Some(i as u32),
                    RowSpans::new(spans),
                );
                if let Some(migs) = trace.migrations_by_mk.get(mk) {
                    row.markers = Instants::new(
                        migs.iter()
                            .map(|m| (m.ns, format!("migration {} → {}", m.from_core, m.to_core)))
                            .collect(),
                    );
                }
                row
            })
            .collect();
        let is_tick: Vec<bool> = trace
            .tasks
            .iter()
            .map(|mk| {
                let raw = trace.task_repr.get(mk).map_or(mk.as_str(), String::as_str);
                crate::format::task_name::parse_task_name(raw).2 == "TICK"
            })
            .collect();
        let mut core_rows = Vec::with_capacity(trace.core_names.len());
        let mut core_task_rows = Vec::with_capacity(trace.core_names.len());
        for core in &trace.core_names {
            let spans = by_core.remove(core.as_str()).unwrap_or_default();
            let mut per_task: std::collections::BTreeMap<u32, Vec<(i64, i64, u32)>> =
                std::collections::BTreeMap::new();
            for &(s, e, c) in &spans {
                if !is_tick[c as usize] {
                    per_task.entry(c).or_default().push((s, e, c));
                }
            }
            core_task_rows.push(
                per_task
                    .into_iter()
                    .map(|(c, v)| {
                        TimelineRow::new(
                            labels[c as usize].clone(),
                            trace.tasks[c as usize].clone(),
                            Some(c),
                            RowSpans::new(v),
                        )
                    })
                    .collect(),
            );
            core_rows.push(TimelineRow::new(
                core.clone(),
                core.clone(),
                None,
                RowSpans::new(spans),
            ));
        }

        let mut by_channel: HashMap<&str, Vec<(i64, String)>> = HashMap::new();
        let mut tag_words: HashMap<&str, Vec<(i64, u32)>> = HashMap::new();
        for ev in &trace.sti_events {
            let text = [&*ev.event, &*ev.note]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            by_channel
                .entry(&*ev.target)
                .or_default()
                .push((ev.time, text));
            if crate::format::sti::is_tag_sti_channel(&ev.target) {
                // V1's waveform reads `ev.note or ev.event`.
                let raw = if ev.note.is_empty() {
                    &ev.event
                } else {
                    &ev.note
                };
                if let Some(bits) = crate::format::sti::tag_raw_uint32(raw) {
                    tag_words
                        .entry(&*ev.target)
                        .or_default()
                        .push((ev.time, bits));
                }
            }
        }
        let sti_rows = trace
            .sti
            .sti_channels
            .iter()
            .filter_map(|ch| {
                let events = by_channel.remove(ch.as_str())?;
                let color = labels.len() as u32;
                labels.push(ch.clone());
                task_is_system.push(false);
                let tag = crate::format::sti::is_tag_sti_channel(ch)
                    .then(|| TagSeries::new(tag_words.remove(ch.as_str()).unwrap_or_default()));
                Some(InstantRow {
                    label: ch.clone(),
                    color,
                    events: Instants::new(events),
                    tag,
                })
            })
            .collect();

        type Ticks = Vec<(i64, String)>;
        let mut ticks: HashMap<String, (Ticks, Ticks)> = HashMap::new();
        for ev in &trace.sti_events {
            let start = crate::format::sti::is_interval_start_channel(&ev.target);
            if !start && !crate::format::sti::is_interval_stop_channel(&ev.target) {
                continue;
            }
            // V1 `_interval_display_id`.
            let (iid, tid, key) = crate::format::sti::parse_interval_note(&ev.note);
            let id = if tid.is_some() { iid } else { key };
            let entry = ticks.entry(id).or_default();
            let list = if start { &mut entry.0 } else { &mut entry.1 };
            list.push((
                ev.time,
                if start {
                    "interval start"
                } else {
                    "interval stop"
                }
                .into(),
            ));
        }
        let interval_rows = trace
            .sti
            .interval_ids
            .iter()
            .map(|id| {
                let spans: Vec<(i64, i64)> = trace
                    .sti
                    .instances_by_id
                    .get(id)
                    .map(|v| v.iter().map(|i| (i.start_ns, i.stop_ns)).collect())
                    .unwrap_or_default();
                let color = labels.len() as u32;
                let label = format!("Interval {id}");
                labels.push(label.clone());
                task_is_system.push(false);
                let row = TimelineRow::new(
                    label,
                    id.clone(),
                    Some(color),
                    RowSpans::new(
                        cull_nested(&spans)
                            .into_iter()
                            .map(|(s, e)| (s, e, color))
                            .collect(),
                    ),
                );
                let (starts, stops) = ticks.remove(id).unwrap_or_default();
                IntervalRow {
                    id: id.clone(),
                    row,
                    rgb: interval_color(id),
                    starts: Instants::new(starts),
                    stops: Instants::new(stops),
                }
            })
            .collect();

        TimelineIndex {
            task_rows,
            core_rows,
            core_task_rows,
            sti_rows,
            interval_rows,
            task_labels: labels,
            task_is_system,
            time_min: trace.time_min,
            time_max: trace.time_max,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_range_is_exactly_the_intersecting_spans() {
        let row = RowSpans::new(vec![(30, 40, 3), (0, 10, 1), (10, 20, 2), (50, 60, 4)]);
        row.check_invariants().unwrap();
        let got: Vec<u32> = row.spans(&row.visible(15, 35)).map(|s| s.2).collect();
        assert_eq!(got, [2, 3]);
        assert!(row.visible(40, 50).is_empty()); // touching ends/starts only
        assert_eq!(row.visible(-5, 100).len(), 4);
        assert_eq!(row.span_at(55), Some((50, 60, 4)));
        assert_eq!(row.span_at(45), None);
    }

    #[test]
    fn overlapping_spans_are_still_found() {
        // A long span followed by short ones inside it.
        let row = RowSpans::new(vec![(0, 100, 1), (10, 20, 2), (30, 40, 3)]);
        row.check_invariants().unwrap();
        let got: Vec<u32> = row.spans(&row.visible(50, 60)).map(|s| s.2).collect();
        assert!(
            got.contains(&1),
            "the long span covering [50,60) must be returned"
        );
        assert_eq!(row.span_at(35), Some((30, 40, 3)));
        assert_eq!(row.span_at(50), Some((0, 100, 1)));
    }

    #[test]
    fn empty_spans_are_dropped_and_rows_can_be_empty() {
        let row = RowSpans::new(vec![(5, 5, 1)]);
        assert!(row.is_empty());
        assert!(row.visible(0, 10).is_empty());
        assert_eq!(row.extent(), None);
    }

    #[test]
    fn boundaries_step_like_v1_bisect_and_snap_to_either_edge() {
        let row =
            |spans| TimelineRow::new(String::new(), String::new(), None, RowSpans::new(spans));
        let b =
            Boundaries::from_rows(&[row(vec![(10, 20, 0), (40, 45, 0)]), row(vec![(10, 30, 1)])]);
        assert_eq!(b.next_start(10), Some(40));
        assert_eq!(b.next_start(9), Some(10));
        assert_eq!(
            b.next_start(99),
            Some(40),
            "past the last start: stay on it"
        );
        assert_eq!(b.prev_start(40), Some(10));
        assert_eq!(
            b.prev_start(5),
            Some(10),
            "before the first start: stay on it"
        );
        assert_eq!(b.snap(28, 3), Some(30));
        assert_eq!(b.snap(25, 3), None);
        assert_eq!(b.snap(25, 5), Some(20), "tie goes to the earlier edge");
        assert_eq!(Boundaries::default().next_start(0), None);
    }

    #[test]
    fn nested_intervals_are_culled_like_v1() {
        // (0,100) contains (10,20); (50,150) overlaps but isn't contained.
        assert_eq!(
            cull_nested(&[(10, 20), (0, 100), (50, 150), (200, 210)]),
            [(0, 100), (50, 150), (200, 210)]
        );
        // An equal-start longer span replaces the shorter one.
        assert_eq!(cull_nested(&[(0, 10), (0, 30)]), [(0, 30)]);
        assert_eq!(interval_color("3"), INTERVAL_COLORS[3]);
        assert_eq!(interval_color("0x0C"), INTERVAL_COLORS[2]);
        assert_eq!(interval_color("span"), INTERVAL_COLORS[0]);
    }

    #[test]
    fn from_trace_builds_interval_rows_with_ticks() {
        let text = "\
100,Core_0,0,T,A,0,resume,\n110,Core_0,0,STI,interval_start,0,trigger,5\n\
120,Core_0,0,STI,interval_start,0,trigger,5\n130,Core_0,0,STI,interval_stop,0,trigger,5\n\
150,Core_0,0,STI,interval_stop,0,trigger,5\n200,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        let idx = TimelineIndex::from_trace(&trace);
        assert_eq!(idx.interval_rows.len(), 1);
        let r = &idx.interval_rows[0];
        assert_eq!(r.row.label, "Interval 5");
        assert_eq!(
            r.row.spans.len(),
            1,
            "the nested 120–130 instance is culled"
        );
        assert_eq!((r.starts.len(), r.stops.len()), (2, 2));
        assert_eq!(idx.task_labels[r.row.color.unwrap() as usize], "Interval 5");
    }

    #[test]
    fn segment_nav_steps_by_time_skipping_the_current_task_and_tick() {
        let text = "\
100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,A,0,preempt,\n\
150,Core_0,0,T,TICK,0,resume,\n160,Core_0,0,T,TICK,0,preempt,\n\
160,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
120,Core_1,0,T,B,0,resume,\n300,Core_1,0,T,B,0,preempt,\n";
        let idx = TimelineIndex::from_trace(&Trace::from_text(text));
        let nav = SegmentNav::from_index(&idx);
        assert_eq!(nav.slices(None).len(), 3, "TICK excluded");
        let a = idx.task_labels.iter().position(|l| l == "A").unwrap() as u32;
        let b = idx.task_labels.iter().position(|l| l == "B").unwrap() as u32;
        // First stop from before the trace: A at 100.
        assert_eq!(
            nav.pick(None, 99, None, true, |_| true).map(|n| n.2),
            Some(a)
        );
        // From A (ref = its start), next other task: B at 120.
        assert_eq!(
            nav.pick(None, 100, Some(a), true, |_| true)
                .map(|n| (n.0, n.2)),
            Some((120, b))
        );
        // From B going forward: no later non-B slice after 120 except A@160.
        assert_eq!(
            nav.pick(None, 120, Some(b), true, |_| true).map(|n| n.0),
            Some(160)
        );
        // Backward from A@100 wraps to the last non-A slice: B@120.
        assert_eq!(
            nav.pick(None, 100, Some(a), false, |_| true).map(|n| n.0),
            Some(120)
        );
        // Per core.
        assert_eq!(
            nav.pick(Some(1), 0, None, true, |_| true).map(|n| n.2),
            Some(b)
        );
    }

    #[test]
    fn instants_count_and_find_nearest() {
        let ev = Instants::new(vec![(30, "c".into()), (10, "a".into()), (20, "b".into())]);
        assert_eq!(ev.count_in(10, 30), 2);
        assert_eq!(ev.count_in(31, 100), 0);
        assert_eq!(ev.nearest(18, 5), Some((20, "b")));
        assert_eq!(ev.nearest(15, 4), None);
        assert_eq!(ev.next_at_or_after(21), Some(30));
    }

    #[test]
    fn from_trace_builds_sti_rows_and_migration_markers() {
        let text = "\
100,Core_0,0,T,A,0,resume,\n150,Core_0,0,STI,chan,0,trigger,hello\n\
160,Core_0,0,T,A,0,preempt,\n170,Core_1,0,T,A,0,resume,\n\
180,Core_1,0,STI,tag0_event,0,trigger,0x5\n200,Core_1,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        let idx = TimelineIndex::from_trace(&trace);
        // V1's channel order puts tag channels first.
        assert_eq!(idx.sti_rows.len(), 2);
        assert_eq!(idx.sti_rows[1].label, "chan");
        assert!(idx.sti_rows[1].tag.is_none());
        let tag = idx.sti_rows[0]
            .tag
            .as_ref()
            .expect("tag channel has a series");
        assert_eq!(
            tag.chart(Default::default()).nearest(180, 0),
            Some((180, 5.0))
        );
        assert_eq!(
            idx.sti_rows[1].events.nearest(150, 0),
            Some((150, "trigger hello"))
        );
        assert_eq!(idx.task_labels[idx.sti_rows[1].color as usize], "chan");
        assert_eq!(idx.task_rows[0].markers.len(), 1);
    }

    #[test]
    fn from_trace_builds_both_views_over_the_same_segments() {
        let text = "\
100,Core_0,0,T,A,0,resume,\n150,Core_0,0,T,B,0,resume,\n\
160,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n200,Core_0,0,T,B,0,preempt,\n";
        let trace = Trace::from_text(text);
        let idx = TimelineIndex::from_trace(&trace);
        let task_total: usize = idx.task_rows.iter().map(|r| r.spans.len()).sum();
        let core_total: usize = idx.core_rows.iter().map(|r| r.spans.len()).sum();
        assert_eq!(task_total, trace.segments.len());
        assert_eq!(core_total, trace.segments.len());
        assert_eq!(idx.core_rows.len(), 2);
        for row in idx.task_rows.iter().chain(&idx.core_rows) {
            row.spans.check_invariants().unwrap();
        }
        // Each core expands into the tasks that ran on it, with exactly
        // that core's slices.
        assert_eq!(idx.core_task_rows.len(), 2);
        for (core, subs) in idx.core_rows.iter().zip(&idx.core_task_rows) {
            let sub_total: usize = subs.iter().map(|r| r.spans.len()).sum();
            assert_eq!(sub_total, core.spans.len(), "{}", core.label);
            for r in subs {
                let c = r.color.unwrap();
                assert!(r.spans.spans(&r.spans.all()).all(|s| s.2 == c));
                assert_eq!(r.key, trace.tasks[c as usize]);
            }
        }
        let labels: Vec<Vec<&str>> = idx
            .core_task_rows
            .iter()
            .map(|v| v.iter().map(|r| r.label.as_str()).collect())
            .collect();
        assert_eq!(labels, vec![vec!["A", "B"], vec!["A"]]);
    }
}
