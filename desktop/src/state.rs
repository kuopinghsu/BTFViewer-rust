//! Application state kept outside the immutable `btf_core::Trace`: viewport,
//! cursors, lock highlight, zoom history, tag-chart preferences, and the
//! pointer-gesture state machine. No Slint UI objects: `app.rs` forwards raw
//! input here (in physical pixels) and renders from the result, so every
//! interaction rule is unit-testable headlessly.
//!
//! Pointer rules follow V1's timeline (`view.py` `mousePressEvent` /
//! `mouseReleaseEvent` / `mouseDoubleClickEvent` / `keyPressEvent`):
//! - left press within 8 px of a cursor drags it (Shift snaps); a press
//!   that never moves removes it instead;
//! - Ctrl/Cmd + left drag measures (shown only while dragging);
//! - middle drag draws a time range and zooms to it on release;
//! - a left click on a slice lock-highlights it (again to release); a click
//!   on empty space places a cursor (Shift snaps to the nearest slice edge
//!   within 8 px);
//! - double-click on a slice zooms to it, again on the same slice restores
//!   the previous view; the double-click's own clicks leave no cursor;
//! - any other left drag pans (V1's `ScrollHandDrag`), as does a ruler
//!   drag;
//! - a press within 6 px of a bookmark/annotation (and not on a cursor)
//!   drags the mark.
//!
//! Marks (V1 `mainwindow.py` `_add_bookmark_at_center` & co.): `B`/Ctrl+B
//! adds a bookmark and `A`/Ctrl+Shift+B an annotation at the hover time,
//! else the first cursor, else the view center; pressing again within 8 px
//! removes it. Shift+B / Shift+A clear them. Every cursor and mark change is
//! undoable (Ctrl+Z; Ctrl+Y or Ctrl+Shift+Z redoes), 50 steps deep, as V1's
//! `_push_undo_snapshot`.

use std::sync::Arc;

use btf_analysis::find::{find_hits, FindError, FindMode};
use btf_analysis::findings::{analysis_findings, Finding, Severity};
use btf_analysis::investigation::{
    nav_targets, BookmarkType, FindingInput, Investigation, RawCard, Ref, Section, Source, Status,
    TraceIdentity,
};
use btf_analysis::plots::{PlotKey, PlotMetric};
use btf_analysis::sections::{all_sections, Group, StatsSection, Target};
use btf_analysis::timing::DeadlineBudgetAnalysis;
use btf_core::format::tag::{format_tag_value, TagFormat, TagPrefs, TagScale};
use btf_core::index::{Boundaries, LineStyle, SegmentNav, TagChart, TimelineIndex};
use btf_core::trace::Trace;
use btf_report::json::JsonValue;

use crate::timeline::{
    core_header_row, core_of_row, default_core_expanded, FrameStats, LockedSpan, Overlays,
    Renderer, RowRef, Rows, Theme, ViewMode, Viewport,
};

/// Press/click distance to a cursor that grabs it (V1:
/// `_cursor_drag_threshold`), logical px.
pub const CURSOR_HIT_PX: f64 = 8.0;
/// Pointer travel that turns a press into a drag (V1: `_drag_threshold`,
/// Manhattan), logical px.
pub const DRAG_THRESHOLD_PX: f64 = 6.0;
/// Shift-snap window around the pointer (V1: `_snap_to_boundary`), logical
/// px.
pub const SNAP_PX: f64 = 8.0;
/// Press distance to a mark that grabs it (V1: `_mark_drag_threshold`),
/// logical px.
pub const MARK_HIT_PX: f64 = 6.0;
/// How close (px) a plot click must be to a dot to pick it.
const PLOT_DOT_HIT_PX: f64 = 8.0;

/// Undo depth (V1 keeps 50 snapshots).
pub const UNDO_DEPTH: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Bookmark,
    Annotation,
}

/// A bookmark or annotation (V1's `TraceBookmark` / `TraceAnnotation`).
/// `text` is the annotation note or a bookmark's custom label; an empty
/// bookmark label is shown as "Bookmark @ time".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub id: u32,
    pub kind: MarkKind,
    pub t: i64,
    pub text: String,
}

/// Cursor + mark state as one undo step.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    cursors: Vec<f64>,
    marks: Vec<Mark>,
    next_id: u32,
}

/// A metric plot: what it shows, and its samples.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotView {
    pub key: PlotKey,
    /// The task's color index when the plot's target is a task.
    pub color: Option<u32>,
    /// `(time, value)` samples, sorted by time.
    pub points: Vec<(i64, i64)>,
}

pub struct Document {
    pub name: String,
    pub time_scale: String,
    pub index: Arc<TimelineIndex>,
    pub bounds: Arc<Boundaries>,
    pub nav: Arc<SegmentNav>,
    /// Kept for Find (which reads STI events, migrations and intervals).
    pub trace: Arc<Trace>,
    /// Where the trace was loaded from; `None` for traces opened out of a
    /// workspace (which carries its own bytes).
    pub path: Option<std::path::PathBuf>,
}

/// Which analysis view is open (the approved flow: review Findings →
/// Investigate → inspect evidence in Statistics). Findings and
/// Investigation open as dialogs from the left rail; Statistics, Marks and
/// Find live in the right panel with the AI Assistant (V1 desktop layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dock {
    #[default]
    Closed,
    Findings,
    Statistics,
    Investigation,
    Marks,
    Find,
    Assistant,
}

/// A row of the Investigation tab: a section header or one of its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvRow {
    pub header: bool,
    /// Bookmark id for items that can be removed / navigated.
    pub id: String,
    pub title: String,
    pub note: String,
    /// `Measured`, `supporting`, `contradicted`, … — what kind of item.
    pub badge: String,
    pub stale: bool,
    /// An evidence item (drawn strongest).
    pub evidence: bool,
    /// A kept AI answer (drawn weakest, labelled unverified).
    pub ai: bool,
}

/// The Statistics panel (TODO §15): sections computed once per trace on
/// first open, the selected one, and its sort.
#[derive(Debug, Default)]
pub struct StatsPanel {
    pub visible: bool,
    pub sections: Vec<StatsSection>,
    computed: bool,
    /// The section last interacted with (row clicks and evidence apply to it).
    pub selected: usize,
    /// Per section: `(column, descending)`; `None` keeps the section's own order.
    pub sorts: Vec<Option<(usize, bool)>>,
    /// Per section: whether its card is expanded.
    pub expanded: Vec<bool>,
    /// Pinned sections, most recently pinned first; they lead the card order.
    pub pins: Vec<usize>,
    /// The unpinned cards' order when the user moved one (empty: default).
    pub order: Vec<usize>,
    /// Pins and order by section id (persisted; re-applied whenever the
    /// sections are recomputed, e.g. for a cursor scope).
    pub layout_ids: (Vec<String>, Vec<String>),
    /// Expanded flags by section id to apply when the sections are next
    /// computed (a loaded session, or the cards across a scope change).
    pending_expanded: Vec<(String, bool)>,
    /// The background computation running for these sections (a job id
    /// unique across tabs); a result for any other id is discarded.
    in_flight: Option<u64>,
    /// A finding's `inspect` section to land on once computed.
    pending_inspect: Option<String>,
    /// Groups whose category chip is switched off.
    pub hidden_groups: Vec<Group>,
    /// "Find section…" text; cards whose title doesn't contain it are hidden.
    pub query: String,
    /// The V1 summary lines (span, counts, context switches).
    pub summary: Vec<String>,
}

/// "Where should I start?" shortcuts (V1 `stats_symptom_landing`): a
/// symptom and the section it lands on; `None` opens Analysis Findings.
pub const STATS_SYMPTOMS: &[(&str, Option<&str>)] = &[
    ("Unknown issue", None),
    ("Task is sometimes late", Some("response")),
    ("Execution spike / long slice", Some("exec_slice")),
    ("Dispatch delay", Some("dispatch")),
    ("Blocking / off-CPU wait", Some("blocking")),
    ("Period / jitter", Some("period_jitter")),
    ("Load imbalance", Some("core_utilization")),
    ("Migration / thrash", Some("task_migrations")),
    ("Synchronization", Some("mutex_blocking")),
    ("Deadline miss", Some("response")),
];

impl StatsPanel {
    fn clear(&mut self) {
        self.sections.clear();
        self.computed = false;
        self.selected = 0;
        self.sorts.clear();
        self.expanded.clear();
        self.pins.clear();
        self.order.clear();
        self.pending_expanded.clear();
        self.summary.clear();
        self.in_flight = None;
        self.pending_inspect = None;
    }

    /// Whether a background computation is running for these sections.
    pub fn busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Expanded flags by section id: the cards' when computed, else the
    /// ones waiting to be applied.
    pub fn expanded_ids(&self) -> Vec<(String, bool)> {
        if !self.computed {
            return self.pending_expanded.clone();
        }
        self.sections
            .iter()
            .zip(&self.expanded)
            .map(|(sec, &e)| (sec.id.to_string(), e))
            .collect()
    }

    /// Sets expanded flags by section id (unknown ids are ignored); kept
    /// for later when the sections aren't computed yet.
    pub fn set_expanded_ids(&mut self, ids: Vec<(String, bool)>) {
        if !self.computed {
            self.pending_expanded = ids;
            return;
        }
        for (id, on) in ids {
            if let Some(i) = self.sections.iter().position(|sec| sec.id == id) {
                self.expanded[i] = on;
            }
        }
    }

    /// Fresh per-section state for newly computed sections: everything
    /// collapsed except the first (Core utilization) and the pinned ones,
    /// unsorted, with the saved pins and order applied.
    fn reset_layout(&mut self) {
        let n = self.sections.len();
        self.sorts = vec![None; n];
        let index = |ids: &[String]| -> Vec<usize> {
            ids.iter()
                .filter_map(|id| self.sections.iter().position(|s| s.id == id))
                .collect()
        };
        self.pins = index(&self.layout_ids.0);
        self.order = index(&self.layout_ids.1);
        if !self.order.is_empty() {
            // Sections the saved order doesn't name keep their default slot.
            for i in 0..n {
                if !self.order.contains(&i) {
                    let at = self
                        .order
                        .iter()
                        .position(|&j| j > i)
                        .unwrap_or(self.order.len());
                    self.order.insert(at, i);
                }
            }
        }
        self.expanded = (0..n).map(|i| i == 0 || self.pins.contains(&i)).collect();
        for (id, on) in std::mem::take(&mut self.pending_expanded) {
            if let Some(i) = self.sections.iter().position(|sec| sec.id == id) {
                self.expanded[i] = on;
            }
        }
    }

    /// Records the pins and order by section id, for persisting.
    fn remember_layout(&mut self) {
        let ids = |v: &[usize]| -> Vec<String> {
            v.iter()
                .filter_map(|&i| self.sections.get(i).map(|s| s.id.to_string()))
                .collect()
        };
        let order = if self.is_default_order() {
            Vec::new()
        } else {
            ids(&self.order)
        };
        self.layout_ids = (ids(&self.pins), order);
    }

    fn is_default_order(&self) -> bool {
        self.order.iter().enumerate().all(|(k, &i)| k == i)
    }

    /// Whether pins or a moved card change the default card order.
    pub fn has_custom_order(&self) -> bool {
        !self.pins.is_empty() || !self.is_default_order()
    }

    /// Back to the default card order: no pins, nothing moved.
    pub fn reset_order(&mut self) {
        self.pins.clear();
        self.order.clear();
        self.remember_layout();
    }

    /// Moves card `i` one visible place up (`up`) or down, within the
    /// pinned cards if it is pinned, else within the unpinned ones. False
    /// when it is already at that end.
    pub fn move_section(&mut self, i: usize, up: bool) -> bool {
        let n = self.sections.len();
        if i >= n {
            return false;
        }
        let pinned = self.pins.contains(&i);
        if !pinned && self.order.is_empty() {
            self.order = (0..n).filter(|j| !self.pins.contains(j)).collect();
        }
        let visible: Vec<bool> = (0..n).map(|j| self.card_visible(j)).collect();
        let list = if pinned {
            &mut self.pins
        } else {
            &mut self.order
        };
        let Some(at) = list.iter().position(|&j| j == i) else {
            return false;
        };
        let neighbour = if up {
            (0..at).rev().find(|&k| visible[list[k]])
        } else {
            (at + 1..list.len()).find(|&k| visible[list[k]])
        };
        let Some(k) = neighbour else { return false };
        let card = list.remove(at);
        list.insert(k, card);
        self.remember_layout();
        true
    }

    pub fn sort_of(&self, i: usize) -> Option<(usize, bool)> {
        self.sorts.get(i).copied().flatten()
    }

    pub fn set_sort(&mut self, i: usize, col: usize, descending: bool) {
        if let Some(s) = self.sorts.get_mut(i) {
            *s = Some((col, descending));
        }
    }

    /// Section `i`'s rows in its current sort order.
    pub fn order_of(&self, i: usize) -> Vec<usize> {
        let Some(sec) = self.sections.get(i) else {
            return Vec::new();
        };
        match self.sort_of(i) {
            Some((col, desc)) if col < sec.columns.len() => sec.sorted(col, desc),
            _ => (0..sec.rows.len()).collect(),
        }
    }

    /// The selected section's rows in the current sort order.
    pub fn order(&self) -> Vec<usize> {
        self.order_of(self.selected)
    }

    /// Card order: pinned sections first, then the rest in default order.
    pub fn display_order(&self) -> Vec<usize> {
        let mut out = self.pins.clone();
        if self.order.is_empty() {
            out.extend((0..self.sections.len()).filter(|i| !self.pins.contains(i)));
        } else {
            out.extend(self.order.iter().filter(|i| !self.pins.contains(i)));
        }
        out
    }

    /// Whether section `i`'s card passes the category chips and the query.
    pub fn card_visible(&self, i: usize) -> bool {
        let Some(sec) = self.sections.get(i) else {
            return false;
        };
        let q = self.query.trim().to_lowercase();
        !self.hidden_groups.contains(&sec.group)
            && (q.is_empty() || sec.title.to_lowercase().contains(&q))
    }

    /// `(shown, total)` cards when the chips or the query hide some.
    pub fn filtered(&self) -> Option<(usize, usize)> {
        let total = self.sections.len();
        let shown = (0..total).filter(|&i| self.card_visible(i)).count();
        (shown < total).then_some((shown, total))
    }

    /// The keyboard walk over the cards, in display order: each visible
    /// card's header (`None`), then its display rows while it is expanded.
    fn nav_stops(&self) -> Vec<(usize, Option<usize>)> {
        let mut out = Vec::new();
        for i in self.display_order() {
            if !self.card_visible(i) {
                continue;
            }
            out.push((i, None));
            if self.is_expanded(i) {
                out.extend((0..self.sections[i].rows.len()).map(|r| (i, Some(r))));
            }
        }
        out
    }

    /// Switches every category chip back on and clears the query.
    pub fn clear_filter(&mut self) {
        self.hidden_groups.clear();
        self.query.clear();
    }

    pub fn is_expanded(&self, i: usize) -> bool {
        self.expanded.get(i).copied().unwrap_or(false)
    }

    pub fn toggle_expanded(&mut self, i: usize) {
        if let Some(e) = self.expanded.get_mut(i) {
            *e = !*e;
        }
    }

    pub fn set_all_expanded(&mut self, on: bool) {
        self.expanded.iter_mut().for_each(|e| *e = on);
    }

    /// Pins (moves to the top, expanded) or unpins section `i`.
    pub fn toggle_pin(&mut self, i: usize) {
        if i >= self.sections.len() {
            return;
        }
        if let Some(p) = self.pins.iter().position(|&x| x == i) {
            self.pins.remove(p);
        } else {
            self.pins.insert(0, i);
            self.expanded[i] = true;
        }
        self.remember_layout();
    }

    pub fn toggle_group(&mut self, g: Group) {
        if let Some(p) = self.hidden_groups.iter().position(|&x| x == g) {
            self.hidden_groups.remove(p);
        } else {
            self.hidden_groups.push(g);
        }
    }

    /// The symptom shortcuts whose target section this trace has
    /// (Unknown issue always), as `(title, section index)`.
    pub fn symptoms(&self) -> Vec<(&'static str, Option<usize>)> {
        STATS_SYMPTOMS
            .iter()
            .filter_map(|&(title, id)| match id {
                None => Some((title, None)),
                Some(id) => self
                    .sections
                    .iter()
                    .position(|s| s.id == id)
                    .map(|i| (title, Some(i))),
            })
            .collect()
    }

    /// Lands on section `i`: pins it to the top, expanded, and selects it.
    pub fn jump_to(&mut self, i: usize) {
        if i >= self.sections.len() {
            return;
        }
        self.pins.retain(|&x| x != i);
        self.pins.insert(0, i);
        self.expanded[i] = true;
        self.selected = i;
        self.remember_layout();
        if self.hidden_groups.contains(&self.sections[i].group) {
            self.toggle_group(self.sections[i].group);
        }
    }
}

/// V1's dense Statistics summary (`Span | Tasks`, `Segments | STI
/// events`, `Context switches | Core gap avg | max`).
fn stats_summary(trace: &Trace) -> Vec<String> {
    use btf_core::format::time::format_time;
    let scale = trace.meta.time_scale();
    let n = |v: usize| {
        let d = v.to_string();
        let mut out = String::new();
        for (i, c) in d.chars().enumerate() {
            if i > 0 && (d.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(c);
        }
        out
    };
    let mut out = vec![
        format!(
            "Span: {} | Tasks: {}",
            format_time(trace.time_max - trace.time_min, scale),
            n(trace.tasks.len())
        ),
        format!(
            "Segments: {} | STI events: {}",
            n(trace.segments.len()),
            n(trace.sti_event_count)
        ),
    ];
    if trace.context_switches > 0 {
        let mut line = format!("Context switches: {}", n(trace.context_switches));
        let gaps = &trace.core_gaps_ns;
        if !gaps.is_empty() {
            let avg = (gaps.iter().map(|&g| g as f64).sum::<f64>() / gaps.len() as f64).round();
            let max = gaps.iter().copied().max().unwrap_or(0);
            line.push_str(&format!(
                " | Core gap avg: {} | max: {}",
                format_time(avg as i64, scale),
                format_time(max, scale)
            ));
        }
        out.push(line);
    }
    out
}

/// Find bar state (V1 `_find_input` / `_find_mode_combo`, `find_hits`,
/// `find_hit_idx`).
#[derive(Debug, Clone, Default)]
pub struct Find {
    pub query: String,
    pub mode: Option<FindMode>,
    pub hits: Vec<i64>,
    /// The hit last jumped to (drawn as the find marker).
    pub current: Option<usize>,
    pub error: Option<FindError>,
}

impl Find {
    /// V1's inline "N / M" counter and no-match note.
    pub fn status(&self) -> String {
        match (&self.error, self.hits.len()) {
            (Some(FindError::RegexTooLong), _) => "Regex too long".into(),
            (Some(FindError::RegexError), _) => "Regex error".into(),
            (None, 0) if self.query.trim().is_empty() => String::new(),
            (None, 0) => format!(
                "No matches for \u{201c}{}\u{201d}. Try a different Match mode.",
                self.query.trim()
            ),
            (None, n) => format!("{} / {n}", self.current.map_or(1, |i| i + 1)),
        }
    }
}

/// Pointer buttons the timeline distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Other,
}

/// What an ongoing pointer press is doing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Idle,
    /// Left press that is not a drag yet: a click on release, a pan once
    /// it travels [`DRAG_THRESHOLD_PX`].
    Pending {
        x0: f64,
        y0: f64,
    },
    Pan {
        last_x: f64,
        last_y: f64,
    },
    CursorDrag {
        index: usize,
        x0: f64,
        moved: bool,
    },
    MarkDrag {
        id: u32,
        x0: f64,
        moved: bool,
    },
    Measure {
        from: f64,
        to: f64,
    },
    ZoomBand {
        from: f64,
        to: f64,
        x0: f64,
    },
}

/// The lock-highlighted slice (V1's `_locked_segment_key`), by color id
/// (= task) and extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lock {
    pub color: u32,
    pub start: i64,
    pub end: i64,
}

/// A view saved by double-click zoom-to-slice, and the slice it zoomed to.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SavedView {
    t0: f64,
    t1: f64,
    scroll_px: f64,
    slice: Lock,
}

/// What a key press did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyResult {
    Ignored,
    Redraw,
    /// `D`: the caller flips the theme (it lives in the UI too).
    ToggleTheme,
    /// Ctrl+F: the caller focuses the find field.
    FocusFind,
    /// Ctrl+K: the caller opens the command palette.
    OpenPalette,
    /// Ctrl+,: the caller opens Settings.
    OpenSettings,
    /// F6: the caller moves keyboard focus to the right panel.
    FocusPanel,
}

/// What a key pressed in the right panel did ([`State::panel_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKey {
    /// Not a panel key: the timeline handles it.
    Ignored,
    /// Esc / F6: keyboard focus goes back to the timeline.
    Leave,
    /// Statistics: the keyboard row of the selected card after the key
    /// (`None`: its header); `cards` when a card opened or closed, `plot`
    /// when a row's plot opened.
    Stats {
        row: Option<usize>,
        cards: bool,
        plot: bool,
    },
    /// Marks: the selection moved or a mark was deleted.
    Marks,
}

pub struct State {
    pub doc: Option<Document>,
    pub vp: Viewport,
    pub mode: ViewMode,
    pub theme: Theme,
    pub renderer: Renderer,
    /// Canvas size in physical pixels and the window scale factor.
    pub px: (u32, u32),
    pub scale: f32,
    /// Cursor times; kept sorted except while one is being dragged.
    pub cursors: Vec<f64>,
    /// Bookmarks and annotations, sorted by time.
    pub marks: Vec<Mark>,
    pub find: Find,
    pub stats_panel: StatsPanel,
    pub dock: Dock,
    /// The current analysis findings, computed on first use.
    findings: Option<Vec<Finding>>,
    /// The mark selected in the Marks tab (by id).
    pub marks_selected: Option<u32>,
    last_text_edit: Option<u32>,
    /// When Statistics and Findings are restricted to a window (the cursors),
    /// the re-parsed, scoped trace. The timeline itself always shows the
    /// whole trace; `None` means the analysis covers everything.
    analysis: Option<(btf_core::trace::Scope, Arc<Trace>)>,
    /// The Current Investigation (created on first use).
    pub investigation: Option<Investigation>,
    pub investigation_path: Option<std::path::PathBuf>,
    /// The Migrations dialog's content, while it is open.
    pub migrations: Option<crate::view_models::migrations::MigrationView>,
    /// The open Core Migration Heatmap.
    pub heatmap: Option<crate::view_models::heatmap::HeatmapView>,
    /// The AI Assistant conversation about this trace.
    pub assistant: crate::ai::Assistant,
    /// A task (color id) picked from a table: its slices stay at full color
    /// and the rest dim, like V1's task lock (Esc clears).
    pub task_focus: Option<u32>,
    pub corridor_timeline_filter: std::collections::BTreeSet<u32>,
    /// The timeline row a table click scrolled to (kept highlighted).
    pub focus_row: Option<usize>,
    next_mark_id: u32,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    pub hover: Option<(f64, f64)>,
    /// STI channel rows shown (V1's `I` toggle).
    pub show_sti: bool,
    /// Timeline incident markers (V1 `show_incident_overlay`, off by
    /// default): finding times plus migration anomalies.
    pub incident_overlay: bool,
    /// V1 vertical layout: time runs top → bottom. `State` keeps working in
    /// horizontal coordinates; the caller swaps x/y on input and transposes
    /// the rendered frame, so `px` is (time axis, row axis) either way.
    pub vertical: bool,
    /// Timeline row height in logical px (Settings → Layout).
    pub row_logical_px: f32,
    /// Statistics are computed by the app on a worker thread
    /// ([`Self::stats_job`]) instead of synchronously on first show.
    pub background_stats: bool,
    /// The open metric plot, if any (V1 `_MetricsPlotDialog`).
    pub plot: Option<PlotView>,
    /// Per STI row (as `index.sti_rows`): the chart of an expanded tag
    /// channel, and each channel's chart preferences (kept while collapsed,
    /// like V1's per-channel `tag_representations`).
    pub charts: Vec<Option<TagChart>>,
    pub tag_prefs: Vec<TagPrefs>,
    /// Per STI row: the tag channel's display name ("" = its own name;
    /// V1's `alias` preference).
    pub tag_alias: Vec<String>,
    /// How tag waveforms join samples (Settings, V1 `sti_line_style`).
    pub wave_style: LineStyle,
    /// Core View: per core, whether its task sub-rows are shown.
    pub core_expanded: Vec<bool>,
    pub cpu_load: crate::cpu_load::CpuLoad,
    pub cpu_load_height: f32,
    /// Portion of the row axis covered by the CPU pane in horizontal layout.
    pub cpu_load_inset: u32,
    /// Per core (`core_rows` order): whole-trace utilisation %, IDLE and
    /// TICK excluded (V1 `_core_util_pct_for`), shown on the core label.
    pub core_util: Vec<f64>,
    pub gesture: Gesture,
    pub lock: Option<Lock>,
    /// The core row of the lock (Core View clicks and Tab), so Core View
    /// Tab keeps cycling on that core (V1 `_locked_core`).
    lock_core: Option<usize>,
    zoom_history: Vec<SavedView>,
    /// The cursor the latest click placed, so a double-click can take it
    /// back (V1: `_dbl_click_undo_ns`).
    last_click_cursor: Option<f64>,
    /// The release after a double-click is not a click.
    swallow_release: bool,
    pub stats: FrameStats,
    pub frame_ms: f64,
}

impl State {
    pub fn new() -> Self {
        State {
            doc: None,
            vp: Viewport {
                t0: 0.0,
                t1: 1.0,
                scroll_px: 0.0,
                row_px: 20,
            },
            mode: ViewMode::Task,
            theme: Theme::DARK,
            renderer: Renderer::new(),
            px: (1, 1),
            scale: 1.0,
            cursors: Vec::new(),
            marks: Vec::new(),
            find: Find::default(),
            stats_panel: StatsPanel::default(),
            dock: Dock::Closed,
            findings: None,
            marks_selected: None,
            last_text_edit: None,
            analysis: None,
            investigation: None,
            investigation_path: None,
            migrations: None,
            heatmap: None,
            assistant: crate::ai::Assistant::default(),
            task_focus: None,
            corridor_timeline_filter: Default::default(),
            focus_row: None,
            next_mark_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            hover: None,
            show_sti: true,
            incident_overlay: false,
            vertical: false,
            row_logical_px: 20.0,
            background_stats: false,
            plot: None,
            charts: Vec::new(),
            tag_prefs: Vec::new(),
            tag_alias: Vec::new(),
            wave_style: LineStyle::Linear,
            core_expanded: Vec::new(),
            cpu_load: crate::cpu_load::CpuLoad::default(),
            cpu_load_height: 0.0,
            cpu_load_inset: 0,
            core_util: Vec::new(),
            gesture: Gesture::Idle,
            lock: None,
            lock_core: None,
            zoom_history: Vec::new(),
            last_click_cursor: None,
            swallow_release: false,
            stats: FrameStats::default(),
            frame_ms: 0.0,
        }
    }

    /// An empty state for a new trace tab, keeping this one's display
    /// settings (theme, canvas size, view mode, STI rows, incident markers).
    pub fn new_tab_like(&self) -> State {
        let mut s = State::new();
        s.theme = self.theme;
        s.px = self.px;
        s.scale = self.scale;
        s.mode = self.mode;
        s.show_sti = self.show_sti;
        s.incident_overlay = self.incident_overlay;
        s.vertical = self.vertical;
        s.stats_panel.layout_ids = self.stats_panel.layout_ids.clone();
        s.row_logical_px = self.row_logical_px;
        s.background_stats = self.background_stats;
        s.wave_style = self.wave_style;
        s
    }

    /// Shows `doc`, resetting everything tied to the previous trace.
    pub fn open(&mut self, doc: Document) {
        let sti_rows = doc.index.sti_rows.len();
        self.charts = vec![None; sti_rows];
        self.tag_prefs = vec![TagPrefs::default(); sti_rows];
        self.tag_alias = vec![String::new(); sti_rows];
        self.core_expanded = default_core_expanded(&doc.index);
        self.cpu_load = crate::cpu_load::CpuLoad::default();
        self.cpu_load_height = 0.0;
        let util = btf_analysis::scheduling::core_utilization(&doc.trace);
        self.core_util = doc
            .index
            .core_rows
            .iter()
            .map(|r| util.iter().find(|u| u.core == r.key).map_or(0.0, |u| u.pct))
            .collect();
        self.doc = Some(doc);
        self.cursors.clear();
        self.marks.clear();
        self.find = Find::default();
        self.findings = None;
        self.analysis = None;
        self.marks_selected = None;
        self.investigation = None;
        self.investigation_path = None;
        self.plot = None;
        self.heatmap = None;
        self.assistant = crate::ai::Assistant::default();
        self.dock = Dock::Closed;
        self.stats_panel.visible = false;
        self.stats_panel.clear();
        self.task_focus = None;
        self.corridor_timeline_filter.clear();
        self.focus_row = None;
        self.next_mark_id = 1;
        self.undo.clear();
        self.redo.clear();
        self.lock = None;
        self.lock_core = None;
        self.zoom_history.clear();
        self.gesture = Gesture::Idle;
        self.fit();
        self.vp.scroll_px = 0.0;
    }

    /// The rows of the current view.
    pub fn rows(&self) -> Rows<'_> {
        match &self.doc {
            Some(doc) => self.mode.rows_expanded(
                &doc.index,
                self.show_sti,
                &self.charts,
                &self.core_expanded,
            ),
            None => Rows::default(),
        }
    }

    /// Core View: the core a row belongs to and its task sub-row, if any.
    pub fn core_of_row(&self, row: usize) -> Option<(usize, Option<usize>)> {
        let doc = self.doc.as_ref()?;
        (self.mode == ViewMode::Core)
            .then(|| core_of_row(&doc.index, &self.core_expanded, row))
            .flatten()
    }

    /// The task or core of the timeline row at physical `y`: a task row or
    /// core sub-row names its task, a core header its core.
    pub fn target_at(&self, y: f64) -> Option<Target> {
        let doc = self.doc.as_ref()?;
        let rows = self.rows();
        let RowRef::Spans(row) = rows.get(self.vp.row_at(y, &rows)?)? else {
            return None;
        };
        if row.color.is_some() && doc.trace.tasks.contains(&row.key) {
            Some(Target::Task(row.key.clone()))
        } else if doc.trace.core_names.contains(&row.key) {
            Some(Target::Core(row.key.clone()))
        } else {
            None
        }
    }

    /// The display name of `target`.
    pub fn target_name(&self, target: &Target) -> String {
        match (target, &self.doc) {
            (Target::Task(mk), Some(doc)) => {
                crate::view_models::migrations::task_name(&doc.trace, mk)
            }
            (Target::Task(mk), None) => mk.clone(),
            (Target::Core(c), _) => c.clone(),
        }
    }

    /// Expands or collapses core `k`'s task sub-rows (V1 `toggle_core`).
    pub fn toggle_core(&mut self, k: usize) {
        if let Some(e) = self.core_expanded.get_mut(k) {
            *e = !*e;
            self.focus_row = None;
            self.clamp_scroll();
        }
    }

    /// Core View: the row showing task `color` on core `k` — its sub-row
    /// when the core is expanded, else the core's header row.
    fn core_task_row(&self, k: usize, color: u32) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        let header = core_header_row(&doc.index, &self.core_expanded, k);
        let sub = self
            .core_expanded
            .get(k)
            .copied()
            .unwrap_or(false)
            .then(|| {
                doc.index
                    .core_task_rows
                    .get(k)?
                    .iter()
                    .position(|r| r.color == Some(color))
            })
            .flatten();
        Some(sub.map_or(header, |i| header + 1 + i))
    }

    fn px_of(&self, logical: f64) -> f64 {
        logical * self.scale as f64
    }

    pub fn clamp_scroll(&mut self) {
        let Some(doc) = &self.doc else {
            self.vp.scroll_px = 0.0;
            return;
        };
        let rows =
            self.mode
                .rows_expanded(&doc.index, self.show_sti, &self.charts, &self.core_expanded);
        self.vp.clamp_scroll(&rows, self.visible_row_px());
    }

    fn visible_row_px(&self) -> u32 {
        self.px.1.saturating_sub(self.cpu_load_inset).max(1)
    }

    // ---------------------------------------------------------------- view

    /// An explicit view switch starts with that view's full set of rows.
    pub fn switch_view(&mut self, mode: ViewMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.vp.scroll_px = 0.0;
        self.lock = None;
        self.lock_core = None;
        self.task_focus = None;
        self.focus_row = None;
        self.cancel();
    }

    pub fn fit(&mut self) {
        if let Some(doc) = &self.doc {
            let fitted = Viewport::fit(&doc.index);
            self.vp.t0 = fitted.t0;
            self.vp.t1 = fitted.t1;
        }
    }

    /// The existing 1:1 scale is two nanoseconds per logical pixel.
    fn one_to_one_span(&self, time_scale: &str) -> f64 {
        let logical_width = self.px.0.max(1) as f64 / self.scale.max(0.01) as f64;
        logical_width * 2.0 / btf_core::format::time::ns_multiplier(time_scale) as f64
    }

    /// Opens 1:1 at the trace start from Fit, otherwise around the current center.
    pub fn zoom_1to1(&mut self) {
        let Some(doc) = &self.doc else { return };
        let fit = Viewport::fit(&doc.index);
        let span = self.one_to_one_span(&doc.time_scale);
        if self.vp.t0 == fit.t0 && self.vp.t1 == fit.t1 {
            self.set_time_window(fit.t0, 0.0, span);
        } else {
            self.set_time_window(self.vp.t0.midpoint(self.vp.t1), 0.5, span);
        }
    }

    /// Zooms around physical `x`. The anchor stays under the pointer
    /// until the requested range reaches a trace edge.
    pub fn zoom(&mut self, x: f64, factor: f64) {
        if !x.is_finite() || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let width = self.px.0.max(1);
        let x = x.clamp(0.0, width as f64);
        let span = (self.vp.t1 - self.vp.t0) * factor;
        self.set_time_window(self.vp.time_at(x, width), x / width as f64, span);
    }

    /// Pans along the time axis in physical pixels.
    pub fn pan_time(&mut self, dx: f64) {
        let start = self.vp.t0 - dx * self.vp.units_per_px(self.px.0);
        self.set_time_window(start, 0.0, self.vp.t1 - self.vp.t0);
    }

    /// Fits a requested range, widening it around its center at the 1:1 limit.
    pub(crate) fn show_range(&mut self, t0: f64, t1: f64) {
        self.set_time_window(t0.midpoint(t1), 0.5, (t1 - t0).abs());
    }

    /// Reapplies the 1:1 limit when the logical viewport size changes.
    pub fn clamp_time_window(&mut self) {
        self.show_range(self.vp.t0, self.vp.t1);
    }

    /// Centers time `t` while respecting the trace edges and zoom limits.
    pub(crate) fn center_on(&mut self, t: f64) {
        self.set_time_window(t, 0.5, self.vp.t1 - self.vp.t0);
    }

    fn set_time_window(&mut self, anchor: f64, fraction: f64, span: f64) {
        let Some(doc) = &self.doc else { return };
        if !anchor.is_finite() || span.is_nan() {
            return;
        }
        let fit = Viewport::fit(&doc.index);
        let full_span = fit.t1 - fit.t0;
        // Keep adjacent endpoints representable even for large absolute timestamps.
        let precision = (fit.t0.next_up() - fit.t0).max(fit.t1 - fit.t1.next_down());
        let min_span = self
            .one_to_one_span(&doc.time_scale)
            .max(precision)
            .min(full_span);
        let span = span.clamp(min_span, full_span);
        let last_start = (fit.t1 - span).max(fit.t0);
        self.vp.t0 = (anchor - fraction * span).clamp(fit.t0, last_start);
        self.vp.t1 = if self.vp.t0 == last_start {
            fit.t1
        } else {
            (self.vp.t0 + span).min(fit.t1)
        };
    }

    /// Centers the view on `frac` (0–1) of the whole trace: the minimap's
    /// click / drag.
    pub fn minimap_jump(&mut self, frac: f64) {
        let Some(doc) = &self.doc else { return };
        let (lo, hi) = (doc.index.time_min as f64, doc.index.time_max as f64);
        self.center_on(lo + frac.clamp(0.0, 1.0) * (hi - lo));
    }

    /// The minimap's picture: the visible window and the cursors, each as a
    /// fraction (0–1) of the whole trace. `None` with no trace.
    pub fn minimap(&self) -> Option<(f32, f32, Vec<f32>)> {
        let doc = self.doc.as_ref()?;
        let (lo, hi) = (doc.index.time_min as f64, doc.index.time_max as f64);
        let span = (hi - lo).max(1.0);
        let f = |t: f64| ((t - lo) / span).clamp(0.0, 1.0) as f32;
        Some((
            f(self.vp.t0),
            f(self.vp.t1),
            self.cursors.iter().map(|&c| f(c)).collect(),
        ))
    }

    // ------------------------------------------------------------ hit tests

    /// `(start, end, color)` of the span under physical `(x, y)`.
    pub fn span_under(&self, x: f64, y: f64) -> Option<(i64, i64, u32)> {
        let rows = self.rows();
        let r = self.vp.row_at(y, &rows)?;
        let row = match rows[r] {
            RowRef::Spans(row) => row,
            RowRef::Interval(r) => &r.row,
            _ => return None,
        };
        let t = self.vp.time_at(x, self.px.0).round() as i64;
        // Accept a hit within one pixel either side, so thin slices are
        // hoverable.
        let slack = self.vp.units_per_px(self.px.0).ceil() as i64;
        row.spans
            .span_at(t)
            .or_else(|| row.spans.span_at(t - slack))
            .or_else(|| row.spans.span_at(t + slack))
            .filter(|(_, _, color)| {
                !matches!(rows[r], RowRef::Spans(_))
                    || self.corridor_timeline_filter.is_empty()
                    || self.corridor_timeline_filter.contains(color)
            })
    }

    /// The STI event, migration marker, or tag sample (with its value)
    /// within 3 px of physical `(x, y)`.
    pub fn instant_under(&self, x: f64, y: f64) -> Option<(i64, String)> {
        let rows = self.rows();
        let r = self.vp.row_at(y, &rows)?;
        let t = self.vp.time_at(x, self.px.0).round() as i64;
        let slack = (self.px_of(3.0) * self.vp.units_per_px(self.px.0)).ceil() as i64;
        let events = match rows[r] {
            RowRef::Spans(row) => &row.markers,
            RowRef::Instants(row) => &row.events,
            RowRef::Interval(r) => {
                let pick = |ev: &btf_core::index::Instants| {
                    ev.nearest(t, slack)
                        .map(|(ti, text)| (ti, text.to_string()))
                };
                return match (pick(&r.starts), pick(&r.stops)) {
                    (Some(a), Some(b)) => Some(if (a.0 - t).abs() <= (b.0 - t).abs() {
                        a
                    } else {
                        b
                    }),
                    (a, b) => a.or(b),
                };
            }
            RowRef::Wave(_, chart) => {
                return chart.nearest(t, slack).map(|(ti, v)| {
                    let text =
                        format!("= {} ({})", format_tag_value(v), chart.prefs.format.label());
                    (ti, text)
                });
            }
        };
        events
            .nearest(t, slack)
            .map(|(ti, text)| (ti, text.to_string()))
    }

    /// The cursor within [`CURSOR_HIT_PX`] of physical `x`.
    fn cursor_near(&self, x: f64) -> Option<usize> {
        let (w, hit) = (self.px.0, self.px_of(CURSOR_HIT_PX));
        self.cursors
            .iter()
            .enumerate()
            .map(|(i, &t)| (i, (self.vp.x_of(t, w) - x).abs()))
            .filter(|&(_, d)| d <= hit)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// The time at physical `x`, snapped to a slice edge within
    /// [`SNAP_PX`] when `snap`.
    fn time_for(&self, x: f64, snap: bool) -> f64 {
        let w = self.px.0;
        let t = self.vp.time_at(x, w).round();
        if !snap {
            return t;
        }
        let window = (self.px_of(SNAP_PX) * self.vp.units_per_px(w)) as i64;
        self.doc
            .as_ref()
            .and_then(|d| d.bounds.snap(t as i64, window))
            .map_or(t, |e| e as f64)
    }

    fn sort_cursors(&mut self) {
        self.cursors.sort_by(|a, b| a.total_cmp(b));
    }

    /// Places a cursor at physical `x`, or removes the one there. Returns
    /// the placed time.
    pub fn toggle_cursor(&mut self, x: f64, snap: bool) -> Option<f64> {
        self.doc.as_ref()?;
        self.push_undo();
        if let Some(i) = self.cursor_near(x) {
            self.cursors.remove(i);
            return None;
        }
        let t = self.time_for(x, snap);
        self.cursors.push(t);
        self.sort_cursors();
        Some(t)
    }

    /// Adds a cursor at physical `x`, even when another cursor is nearby.
    /// This is the right-click menu's "Place cursor here" action.
    pub fn place_cursor(&mut self, x: f64, snap: bool) -> Option<f64> {
        self.doc.as_ref()?;
        self.push_undo();
        let t = self.time_for(x, snap);
        self.cursors.push(t);
        self.sort_cursors();
        Some(t)
    }

    /// Removes the cursor nearest the time at physical `x`.
    pub fn remove_nearest_cursor(&mut self, x: f64) {
        if self.cursors.is_empty() {
            return;
        }
        let t = self.vp.time_at(x, self.px.0);
        let i = self
            .cursors
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| (*a - t).abs().total_cmp(&(*b - t).abs()))
            .map(|(i, _)| i)
            .expect("non-empty cursor list");
        self.push_undo();
        self.cursors.remove(i);
    }

    /// Clears cursors without disturbing bookmarks or annotations.
    pub fn clear_cursors(&mut self) {
        if !self.cursors.is_empty() {
            self.push_undo();
            self.cursors.clear();
        }
    }

    /// Clears cursors, bookmarks, and annotations in one undo step.
    pub fn clear_all_marks(&mut self) {
        if !self.cursors.is_empty() || !self.marks.is_empty() {
            self.push_undo();
            self.cursors.clear();
            self.marks.clear();
            self.marks_selected = None;
        }
    }

    // -------------------------------------------------------------- pointer

    /// A button went down at physical `(x, y)` on the canvas.
    pub fn press(&mut self, x: f64, y: f64, button: Button, ctrl: bool) {
        if self.doc.is_none() {
            return;
        }
        let t = self.vp.time_at(x, self.px.0);
        self.gesture = match button {
            Button::Left if ctrl => Gesture::Measure { from: t, to: t },
            Button::Left => {
                if let Some(index) = self.cursor_near(x) {
                    self.push_undo(); // V1 `pre_change` on grab
                    Gesture::CursorDrag {
                        index,
                        x0: x,
                        moved: false,
                    }
                } else if let Some(id) = self.mark_near(x, None).map(|m| m.id) {
                    self.push_undo();
                    Gesture::MarkDrag {
                        id,
                        x0: x,
                        moved: false,
                    }
                } else {
                    Gesture::Pending { x0: x, y0: y }
                }
            }
            Button::Middle => Gesture::ZoomBand {
                from: t,
                to: t,
                x0: x,
            },
            Button::Other => Gesture::Idle,
        };
    }

    /// The pointer moved to physical `(x, y)` (pressed or not).
    pub fn pointer_move(&mut self, x: f64, y: f64, shift: bool) {
        self.hover = Some((x, y));
        let w = self.px.0;
        let t = self.vp.time_at(x, w);
        let threshold = self.px_of(DRAG_THRESHOLD_PX);
        match self.gesture {
            Gesture::Idle => {}
            Gesture::Pending { x0, y0 } => {
                if (x - x0).abs() + (y - y0).abs() > threshold {
                    self.gesture = Gesture::Pan {
                        last_x: x0,
                        last_y: y0,
                    };
                    self.pointer_move(x, y, shift);
                }
            }
            Gesture::Pan { last_x, last_y } => {
                self.pan_time(x - last_x);
                self.vp.scroll_px -= y - last_y;
                self.clamp_scroll();
                self.gesture = Gesture::Pan {
                    last_x: x,
                    last_y: y,
                };
            }
            Gesture::CursorDrag { index, x0, moved } => {
                let moved = moved || (x - x0).abs() > threshold / 2.0;
                if moved {
                    let t = self.time_for(x, shift);
                    if let Some(c) = self.cursors.get_mut(index) {
                        *c = t;
                    }
                }
                self.gesture = Gesture::CursorDrag { index, x0, moved };
            }
            Gesture::MarkDrag { id, x0, moved } => {
                let moved = moved || (x - x0).abs() > threshold / 2.0;
                if moved {
                    let t = t.round() as i64;
                    if let Some(m) = self.marks.iter_mut().find(|m| m.id == id) {
                        m.t = t;
                    }
                }
                self.gesture = Gesture::MarkDrag { id, x0, moved };
            }
            Gesture::Measure { from, .. } => self.gesture = Gesture::Measure { from, to: t },
            Gesture::ZoomBand { from, x0, .. } => {
                self.gesture = Gesture::ZoomBand { from, to: t, x0 }
            }
        }
    }

    /// A button went up at physical `(x, y)`.
    pub fn release(&mut self, x: f64, y: f64, button: Button, shift: bool) {
        let gesture = std::mem::replace(&mut self.gesture, Gesture::Idle);
        if std::mem::take(&mut self.swallow_release) && button == Button::Left {
            return;
        }
        match (gesture, button) {
            (Gesture::Pending { .. }, Button::Left) => self.click(x, y, shift),
            (Gesture::CursorDrag { index, moved, .. }, Button::Left) => {
                if moved {
                    self.sort_cursors();
                } else if index < self.cursors.len() {
                    // A click on a cursor removes it (as in V1 and the web
                    // viewer).
                    self.cursors.remove(index);
                }
                self.last_click_cursor = None;
            }
            (Gesture::MarkDrag { moved, .. }, Button::Left) => {
                if moved {
                    self.sort_marks();
                } else {
                    // Nothing changed: drop the snapshot taken on grab.
                    self.undo.pop();
                }
            }
            (Gesture::ZoomBand { from, x0, .. }, Button::Middle) => {
                let to = self.vp.time_at(x, self.px.0);
                if (x - x0).abs() >= self.px_of(3.0) {
                    self.show_range(from, to);
                }
            }
            _ => {}
        }
    }

    /// The pointer left the canvas, or the press was cancelled.
    pub fn cancel(&mut self) {
        self.hover = None;
        if matches!(
            self.gesture,
            Gesture::Measure { .. } | Gesture::ZoomBand { .. } | Gesture::Pending { .. }
        ) {
            self.gesture = Gesture::Idle;
        }
    }

    /// A left click (press + release without travel) on the canvas.
    fn click(&mut self, x: f64, y: f64, shift: bool) {
        self.last_click_cursor = None;
        let tasks = self.doc.as_ref().map_or(0, |d| d.index.task_rows.len());
        if let Some((start, end, color)) = self.span_under(x, y).filter(|h| (h.2 as usize) < tasks)
        {
            // Interval bars are not task slices: they don't lock.
            let hit = Lock { color, start, end };
            self.lock_core = match self.mode {
                ViewMode::Core => self
                    .vp
                    .row_at(y, &self.rows())
                    .and_then(|r| self.core_of_row(r))
                    .map(|(k, _)| k),
                ViewMode::Task => None,
            };
            self.lock = if self.lock == Some(hit) {
                None
            } else {
                Some(hit)
            };
            return;
        }
        self.last_click_cursor = self.toggle_cursor(x, shift);
    }

    /// A click on the ruler: place or remove a cursor.
    pub fn ruler_click(&mut self, x: f64, shift: bool) {
        self.last_click_cursor = self.toggle_cursor(x, shift);
    }

    /// Double-click at physical `(x, y)` on the canvas. Arrives before the
    /// second click's release, which is then swallowed.
    pub fn double_click(&mut self, x: f64, y: f64) {
        self.swallow_release = true;
        // The second press may have grabbed the cursor the first click just
        // placed: drop that grab and its undo snapshot first.
        if let Gesture::CursorDrag { moved: false, .. } | Gesture::MarkDrag { moved: false, .. } =
            self.gesture
        {
            self.undo.pop();
            self.gesture = Gesture::Idle;
        }
        if self.last_click_cursor.take().is_some() {
            // Undo the first click's cursor, leaving no undo step behind.
            if let Some(snap) = self.undo.pop() {
                self.restore(snap);
            }
        }
        self.zoom_to_slice(x, y);
    }

    /// Zooms to the slice at physical `(x, y)`, or restores the view when
    /// that same slice was the previous zoom target.
    pub fn zoom_to_slice(&mut self, x: f64, y: f64) {
        let Some((start, end, color)) = self.span_under(x, y) else {
            return;
        };
        let slice = Lock { color, start, end };
        if let Some(v) = self.zoom_history.pop_if(|v| v.slice == slice) {
            self.show_range(v.t0, v.t1);
            self.vp.scroll_px = v.scroll_px;
            self.clamp_scroll();
            return;
        }
        self.zoom_history.push(SavedView {
            t0: self.vp.t0,
            t1: self.vp.t1,
            scroll_px: self.vp.scroll_px,
            slice,
        });
        // V1 `_zoom_to_segment`: a 10% margin (at least one unit) each side.
        let margin = ((end - start) / 10).max(1);
        self.show_range((start - margin) as f64, (end + margin) as f64);
    }

    // ------------------------------------------------------------- keyboard

    /// V1's keyboard table (the implemented subset). `text` is Slint's key
    /// text (special keys as their private-use characters).
    pub fn key(&mut self, text: &str, shift: bool, ctrl: bool) -> KeyResult {
        use slint::platform::Key;
        let is = |k: Key| text.chars().eq(std::iter::once(char::from(k)));
        let (w, h) = (self.px.0 as f64, self.px.1 as f64);
        let (time_back, time_fwd, row_back, row_fwd) = if self.vertical {
            (
                Key::UpArrow,
                Key::DownArrow,
                Key::LeftArrow,
                Key::RightArrow,
            )
        } else {
            (
                Key::LeftArrow,
                Key::RightArrow,
                Key::UpArrow,
                Key::DownArrow,
            )
        };
        // Some platforms report Ctrl+letter as its control character.
        let lower = match text.chars().next() {
            Some(c @ '\u{1}'..='\u{1a}') if ctrl && text.len() == 1 => {
                char::from(c as u8 + b'a' - 1).to_string()
            }
            _ => text.to_ascii_lowercase(),
        };
        match lower.as_str() {
            _ if is(Key::F3) => self.find_step(!shift),
            "f" if ctrl => return KeyResult::FocusFind,
            "k" if ctrl => return KeyResult::OpenPalette,
            "," if ctrl => return KeyResult::OpenSettings,
            _ if is(Key::F6) && self.doc.is_some() => return KeyResult::FocusPanel,
            "z" if ctrl && shift => self.redo(),
            "z" if ctrl => self.undo(),
            "y" if ctrl => self.redo(),
            "b" if ctrl && shift => self.toggle_mark_at_focus(MarkKind::Annotation),
            "b" if shift => self.clear_marks(MarkKind::Bookmark),
            "b" => self.toggle_mark_at_focus(MarkKind::Bookmark),
            "a" if shift && !ctrl => self.clear_marks(MarkKind::Annotation),
            "a" if !ctrl => self.toggle_mark_at_focus(MarkKind::Annotation),
            "0" if ctrl => self.fit(),
            "f" if !shift && !ctrl => self.fit(),
            "r" if ctrl => {
                // Ctrl+R: fit cursors (C1–Cn).
                if self.cursors.len() >= 2 {
                    self.show_range(self.cursors[0], *self.cursors.last().unwrap());
                }
            }
            "+" | "=" => self.zoom(w / 2.0, 0.5),
            "-" | "_" => self.zoom(w / 2.0, 2.0),
            "c" if shift && !ctrl => {
                if !self.cursors.is_empty() {
                    self.push_undo();
                    self.cursors.clear();
                }
            }
            "c" if !ctrl => {
                let x = self.hover.map_or(w / 2.0, |(x, _)| x);
                self.last_click_cursor = self.toggle_cursor(x, false);
            }
            "i" if !ctrl => {
                self.show_sti = !self.show_sti;
                self.clamp_scroll();
            }
            "d" if !ctrl => return KeyResult::ToggleTheme,
            "h" if !ctrl && !shift => self.vertical = false,
            "v" if !ctrl && !shift => self.vertical = true,
            "\u{1b}" => {
                // Esc: drop the lock highlight and any gesture in progress.
                self.lock = None;
                self.lock_core = None;
                self.task_focus = None;
                self.focus_row = None;
                self.gesture = Gesture::Idle;
            }
            _ if is(Key::Backtab) => self.cycle_task(false),
            _ if is(Key::Tab) && !ctrl => self.cycle_task(!shift),
            _ if ctrl && is(Key::Home) => self.center_on(self.time_min()),
            _ if ctrl && is(Key::End) => self.center_on(self.time_max()),
            // Vertical layout: Up/Down move along time, Left/Right across rows.
            _ if is(time_back) || is(time_fwd) => {
                let forward = is(time_fwd);
                if shift {
                    self.jump_boundary(forward);
                } else {
                    // V1: 20% of the viewport per press.
                    let step = (w * 0.2).max(1.0);
                    self.pan_time(if forward { -step } else { step });
                }
            }
            _ if is(row_back) || is(row_fwd) => {
                let step = (h * 0.2).max(1.0);
                self.vp.scroll_px += if is(row_fwd) { step } else { -step };
                self.clamp_scroll();
            }
            _ => return KeyResult::Ignored,
        }
        KeyResult::Redraw
    }

    /// A key pressed while the right panel has keyboard focus. Statistics:
    /// Up/Down/Home/End walk the card headers and the rows of open cards
    /// (a row highlights its task like a click), Right/Left open/close a
    /// card (Left on a row goes to its header), Enter/Space toggle a card
    /// or plot a row. Marks: Up/Down/Home/End select and centre a mark,
    /// Delete removes it. `stats_row` is the selected card's keyboard row.
    pub fn panel_key(&mut self, text: &str, stats_row: Option<usize>) -> PanelKey {
        use slint::platform::Key;
        let is = |k: Key| text.chars().eq(std::iter::once(char::from(k)));
        if is(Key::Escape) || is(Key::F6) {
            return PanelKey::Leave;
        }
        let (up, down, home, end) = (
            is(Key::UpArrow),
            is(Key::DownArrow),
            is(Key::Home),
            is(Key::End),
        );
        let activate = is(Key::Return) || text == " ";
        match self.dock {
            Dock::Statistics => {
                let stops = self.stats_panel.nav_stops();
                let (Some(&first), Some(&last)) = (stops.first(), stops.last()) else {
                    return PanelKey::Ignored;
                };
                let here = (self.stats_panel.selected, stats_row);
                let at = stops.iter().position(|&x| x == here);
                let (mut cards, mut plot) = (false, false);
                let next = if up || down {
                    match at {
                        None if up => last,
                        None => first,
                        Some(k) if up => stops[k.saturating_sub(1)],
                        Some(k) => stops[(k + 1).min(stops.len() - 1)],
                    }
                } else if home {
                    first
                } else if end {
                    last
                } else if is(Key::RightArrow) || is(Key::LeftArrow) {
                    let open = is(Key::RightArrow);
                    match here {
                        (i, None) if at.is_some() && self.stats_panel.is_expanded(i) != open => {
                            self.stats_panel.toggle_expanded(i);
                            cards = true;
                            here
                        }
                        (i, Some(_)) if !open => (i, None),
                        _ => here,
                    }
                } else if activate && at.is_some() {
                    match here {
                        (i, None) => {
                            self.stats_panel.toggle_expanded(i);
                            cards = true;
                        }
                        (_, Some(r)) => plot = self.stats_row_plot(r),
                    }
                    here
                } else {
                    return PanelKey::Ignored;
                };
                self.stats_panel.selected = next.0;
                if let (Some(r), true) = (next.1, next != here) {
                    self.stats_row_clicked(r);
                }
                PanelKey::Stats {
                    row: next.1,
                    cards,
                    plot,
                }
            }
            Dock::Marks => {
                let n = self.marks.len();
                if n == 0 {
                    return PanelKey::Ignored;
                }
                let at = self
                    .marks_selected
                    .and_then(|id| self.marks.iter().position(|m| m.id == id));
                if is(Key::Delete) {
                    let Some(i) = at else {
                        return PanelKey::Ignored;
                    };
                    self.mark_delete(i);
                    if !self.marks.is_empty() {
                        self.mark_go(i.min(self.marks.len() - 1));
                    }
                    return PanelKey::Marks;
                }
                let i = match at {
                    _ if home => 0,
                    _ if end => n - 1,
                    Some(i) if up => i.saturating_sub(1),
                    Some(i) if down => (i + 1).min(n - 1),
                    Some(i) if activate => i,
                    None if up => n - 1,
                    None if down || activate => 0,
                    _ => return PanelKey::Ignored,
                };
                self.mark_go(i);
                PanelKey::Marks
            }
            _ => PanelKey::Ignored,
        }
    }

    // ------------------------------------------------------------ Statistics

    /// Opens `tab`, or closes the dock when it is already showing.
    pub fn toggle_dock(&mut self, tab: Dock) {
        self.dock = if self.dock == tab { Dock::Closed } else { tab };
        self.stats_panel.visible = self.dock == Dock::Statistics;
        self.ensure_dock_data();
    }

    /// Switches to `tab` without toggling.
    pub fn show_dock(&mut self, tab: Dock) {
        self.dock = tab;
        self.stats_panel.visible = tab == Dock::Statistics;
        self.ensure_dock_data();
    }

    /// The trace Statistics and Findings are computed from: the scoped one
    /// when a window is set, else the whole trace.
    pub fn analysis_trace(&self) -> Option<Arc<Trace>> {
        match &self.analysis {
            Some((_, t)) => Some(t.clone()),
            None => self.doc.as_ref().map(|d| d.trace.clone()),
        }
    }

    /// The Statistics HTML report over the analysis trace (scoped when a
    /// window is set) as a renderer to run off the UI thread, with the
    /// trace's file stem for the default name.
    #[allow(clippy::type_complexity)]
    pub fn stats_report_job(&self) -> Option<(Box<dyn FnOnce() -> String + Send>, String)> {
        use btf_report::json::report::{stats_report_json, utc_now_iso};
        let name = self.doc.as_ref()?.name.clone();
        let trace = self.analysis_trace()?;
        let stem = std::path::Path::new(&name)
            .file_stem()
            .map_or("trace".to_string(), |s| s.to_string_lossy().into_owned());
        let render = move || {
            let payload = stats_report_json(
                &trace,
                &name,
                &format!("BTFViewer {}", env!("CARGO_PKG_VERSION")),
                &utc_now_iso(),
            );
            btf_report::html::stats_report_html(&payload)
        };
        Some((Box::new(render), stem))
    }

    /// The window the analysis is restricted to, if any.
    pub fn analysis_scope(&self) -> Option<btf_core::trace::Scope> {
        self.analysis.as_ref().map(|(s, _)| *s)
    }

    /// The Statistics scope banner (V1 `_plot_scope_banner`): whether the
    /// analysis is scoped, the badge and the detail line.
    pub fn scope_banner(&self) -> (bool, &'static str, String) {
        use btf_core::format::time::format_time;
        let Some(doc) = &self.doc else {
            return (false, "Full trace", String::new());
        };
        match self.analysis_scope() {
            Some(btf_core::trace::Scope::Range { lo, hi }) => {
                let scale = doc.trace.meta.time_scale();
                let name = if self.cursor_range() == Some((lo, hi)) {
                    format!("C1–C{}", self.cursors.len())
                } else {
                    "Window".to_string()
                };
                (
                    true,
                    "Cursor range",
                    format!(
                        "{name}: {} … {} ({})",
                        format_time(lo, scale),
                        format_time(hi, scale),
                        format_time(hi - lo, scale)
                    ),
                )
            }
            _ if self.cursor_range().is_none() => (
                false,
                "Full trace",
                "All slices in the loaded trace · place 2+ cursors to limit".to_string(),
            ),
            _ => (
                false,
                "Full trace",
                "Not limited to cursors — all slices in the loaded trace".to_string(),
            ),
        }
    }

    /// The analysis context every analysis view shows (V1's Analysis
    /// Context strip): the trace (with `with_trace`), the scope with its
    /// span, and a note when two or more cursors are placed but do not
    /// limit the analysis.
    pub fn analysis_context(&self, with_trace: bool) -> String {
        use btf_core::format::time::format_time;
        let Some(doc) = &self.doc else {
            return String::new();
        };
        let mut parts = Vec::new();
        if with_trace {
            parts.push(doc.name.clone());
        }
        match self.analysis_scope() {
            Some(btf_core::trace::Scope::Range { lo, hi }) => {
                let name = if self.cursor_range() == Some((lo, hi)) {
                    format!("C1–C{}", self.cursors.len())
                } else {
                    "Window".to_string()
                };
                let span = format_time(hi - lo, doc.trace.meta.time_scale());
                parts.push(format!("Scope: {name} · {span}"));
            }
            _ => {
                parts.push("Scope: Full Trace".to_string());
                if self.cursor_range().is_some() {
                    parts.push("Not limited to cursors".to_string());
                }
            }
        }
        parts.join(" · ")
    }

    /// Restricts (or, with `None`, un-restricts) Statistics and Findings.
    /// Recomputed lazily the next time the dock needs them.
    pub fn set_analysis(&mut self, analysis: Option<(btf_core::trace::Scope, Arc<Trace>)>) {
        self.analysis = analysis;
        self.findings = None;
        let expanded = self.stats_panel.expanded_ids();
        self.stats_panel.clear();
        self.stats_panel.pending_expanded = expanded;
        self.ensure_dock_data();
        if let Some(p) = self.plot.clone() {
            self.open_plot(p.key);
        }
    }

    /// Statistics sections and summary lines for `trace` (callable from a
    /// worker thread).
    pub fn compute_stats(trace: &Trace) -> (Vec<StatsSection>, Vec<String>) {
        (all_sections(trace), stats_summary(trace))
    }

    /// With `background_stats`, the Statistics computation to start: the
    /// job id to hand back to [`Self::install_stats`] and the trace.
    pub fn stats_job(&mut self) -> Option<(u64, Arc<Trace>)> {
        static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let p = &self.stats_panel;
        if !self.background_stats || self.dock != Dock::Statistics || p.computed || p.busy() {
            return None;
        }
        let trace = self.analysis_trace()?;
        let job = NEXT_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.stats_panel.in_flight = Some(job);
        Some((job, trace))
    }

    /// Forgets a running computation (its result will be discarded), so
    /// the next redraw starts a fresh one — for a tab that was inactive
    /// when its result arrived.
    pub fn restart_stats_job(&mut self) {
        self.stats_panel.in_flight = None;
    }

    /// Installs a computation's result; false (dropped) when the sections
    /// were reset since it started.
    pub fn install_stats(
        &mut self,
        job: u64,
        (sections, summary): (Vec<StatsSection>, Vec<String>),
    ) -> bool {
        let p = &mut self.stats_panel;
        if p.in_flight != Some(job) || p.computed {
            return false;
        }
        p.in_flight = None;
        p.sections = sections;
        p.summary = summary;
        p.computed = true;
        p.reset_layout();
        if let Some(inspect) = p.pending_inspect.take() {
            self.inspect_section(&inspect);
        }
        true
    }

    /// Lands Statistics on the section a finding names (`inspect`), now or
    /// once the sections are computed.
    pub fn inspect_section(&mut self, inspect: &str) {
        if !self.stats_panel.computed {
            self.stats_panel.pending_inspect = Some(inspect.to_string());
            return;
        }
        if let Some(sec) = self.stats_section_for(inspect) {
            self.stats_panel.jump_to(sec);
        }
    }

    fn ensure_dock_data(&mut self) {
        let Some(trace) = self.analysis_trace() else {
            return;
        };
        match self.dock {
            Dock::Statistics if !self.stats_panel.computed && !self.background_stats => {
                let computed = Self::compute_stats(&trace);
                self.stats_panel.computed = true;
                (self.stats_panel.sections, self.stats_panel.summary) = computed;
                self.stats_panel.reset_layout();
            }
            Dock::Findings | Dock::Investigation | Dock::Assistant => self.ensure_findings(),
            _ => {}
        }
    }

    /// Computes the findings for the analysis scope if they are not yet.
    pub fn ensure_findings(&mut self) {
        if self.findings.is_some() {
            return;
        }
        if let Some(trace) = self.analysis_trace() {
            self.findings = Some(analysis_findings(
                &trace,
                &DeadlineBudgetAnalysis::default(),
            ));
        }
    }

    // ---------------------------------------------------------- Findings

    /// The current findings, most severe first (stable within a severity).
    pub fn findings(&self) -> Vec<&Finding> {
        let mut v: Vec<&Finding> = self.findings.iter().flatten().collect();
        let rank = |s: Severity| match s {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Info => 2,
        };
        v.sort_by_key(|f| rank(f.severity));
        v
    }

    fn finding_input(f: &Finding) -> FindingInput {
        FindingInput {
            id: f.rule_id.to_string(),
            rule_id: f.rule_id.to_string(),
            title: f.title.clone(),
            observation: f.observation.clone(),
            text: f.observation.clone(),
            severity: match f.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            }
            .to_string(),
            entities: Vec::new(),
            affected_range: f.affected_range,
            inspect: f.inspect.clone(),
        }
    }

    // ----------------------------------------------------- Investigation

    /// The current investigation, created (titled, fingerprinted to this
    /// trace) on first use.
    pub fn investigation_mut(&mut self) -> Option<&mut Investigation> {
        let doc = self.doc.as_ref()?;
        if self.investigation.is_none() {
            let identity = TraceIdentity::of(&doc.trace, &doc.name);
            self.investigation = Some(Investigation::new("Investigation", identity, None));
        }
        self.investigation.as_mut()
    }

    /// Findings → Investigate: adds finding `i` (an index into
    /// [`Self::findings`]) as an observation with stable references, and
    /// shows the Investigation tab. Adding the same finding twice is a
    /// no-op (V1's scaffold skips referenced findings).
    pub fn investigate_finding(&mut self, i: usize) {
        let Some(input) = self.findings().get(i).map(|f| Self::finding_input(f)) else {
            return;
        };
        let cursor = self.cursor_range();
        if let Some(inv) = self.investigation_mut() {
            inv.scaffold_from_findings(&[input], cursor, 1, true);
            inv.status = inv.derive_status();
        }
        self.attach_finding_cards();
        self.show_dock(Dock::Investigation);
    }

    /// "Start from current Findings": every actionable finding.
    pub fn investigate_all_findings(&mut self) {
        let inputs: Vec<FindingInput> = self
            .findings()
            .into_iter()
            .map(Self::finding_input)
            .collect();
        let cursor = self.cursor_range();
        if let Some(inv) = self.investigation_mut() {
            inv.scaffold_from_findings(&inputs, cursor, 8, false);
            inv.status = inv.derive_status();
        }
        self.attach_finding_cards();
        self.show_dock(Dock::Investigation);
    }

    /// Gives every finding-derived observation an evidence card whose kind
    /// follows the finding's own [`EvidenceQuality`] (measured / derived /
    /// heuristic — never stronger), authored by BTFViewer and fingerprinted
    /// to this trace. Observations that already have a card are left alone.
    fn attach_finding_cards(&mut self) {
        use btf_analysis::investigation::{normalize_evidence_card, RefKind};
        let Some(doc) = &self.doc else { return };
        let trace_id = TraceIdentity::of(&doc.trace, &doc.name).hash;
        let quality: std::collections::HashMap<String, btf_analysis::EvidenceQuality> = self
            .findings
            .iter()
            .flatten()
            .map(|f| (f.rule_id.to_string(), f.quality))
            .collect();
        let Some(inv) = self.investigation.as_mut() else {
            return;
        };
        for b in &mut inv.bookmarks {
            if b.evidence.is_some() || !b.btype.is_evidence() {
                continue;
            }
            let Some(rule) = b
                .refs
                .iter()
                .find(|r| r.kind == RefKind::Finding)
                .and_then(|r| r.rule_id.clone())
            else {
                continue;
            };
            let kind = match quality.get(&rule) {
                Some(btf_analysis::EvidenceQuality::Measured) => "measured",
                Some(btf_analysis::EvidenceQuality::Derived) => "derived",
                Some(btf_analysis::EvidenceQuality::Heuristic) => "heuristic",
                _ => "",
            };
            b.evidence = Some(normalize_evidence_card(
                &RawCard {
                    source: Source::Findings.label().into(),
                    kind: kind.into(),
                    author: "btfviewer".into(),
                    trace_id: trace_id.clone(),
                    ..RawCard::default()
                },
                &b.refs,
            ));
        }
    }

    /// C1–Cn as a time range, when at least two cursors are placed.
    pub fn cursor_range(&self) -> Option<(i64, i64)> {
        let lo = self.cursors.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = self
            .cursors
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        (self.cursors.len() >= 2).then(|| (lo.round() as i64, hi.round() as i64))
    }

    /// Adds the cursor window as a Timeline evidence card (the user's own
    /// observation: a note-quality claim about a range, not a measurement).
    pub fn add_range_evidence(&mut self, title: &str, note: &str) -> Option<String> {
        let (a, b) = self.cursor_range()?;
        let trace_id = self
            .doc
            .as_ref()
            .map(|d| TraceIdentity::of(&d.trace, &d.name).hash)?;
        let id = self.investigation_mut()?.add_evidence(
            title,
            note,
            BookmarkType::Supporting,
            RawCard {
                source: Source::Timeline.label().into(),
                author: "user".into(),
                trace_id,
                scope: Some((a, b)),
                ..RawCard::default()
            },
            vec![Ref::range(a, b, "cursor window")],
            "",
        );
        self.show_dock(Dock::Investigation);
        Some(id)
    }

    /// Adds Statistics row `display_row` of the selected section as a
    /// Statistics evidence card: a metric reference (the section), the task
    /// or core it is about, and a `kind` that follows the section's evidence
    /// quality (measured / derived / heuristic) — never stronger.
    pub fn add_stats_evidence(&mut self, display_row: usize) -> Option<String> {
        let order = self.stats_panel.order();
        let row_idx = *order.get(display_row)?;
        let sec = self.stats_panel.sections.get(self.stats_panel.selected)?;
        let row = sec.rows.get(row_idx)?;
        let subject = row
            .cells
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        let (title, quality) = (format!("{} — {}", sec.title, subject), sec.quality);
        let summary: Vec<String> = sec
            .columns
            .iter()
            .zip(&row.cells)
            .skip(1)
            .map(|(c, v)| format!("{}: {}", c.title, v.text))
            .collect();
        let metric = sec.title.to_string();
        let (task, core) = match &row.target {
            Some(Target::Task(mk)) => (
                self.doc
                    .as_ref()
                    .map(|d| {
                        btf_core::format::task_name::task_display_name(
                            d.trace
                                .task_repr
                                .get(mk)
                                .map_or(mk.as_str(), String::as_str),
                        )
                    })
                    .unwrap_or_default(),
                String::new(),
            ),
            Some(Target::Core(c)) => (String::new(), c.clone()),
            None => (String::new(), String::new()),
        };
        let kind = match quality {
            btf_analysis::EvidenceQuality::Measured => "measured",
            btf_analysis::EvidenceQuality::Derived => "derived",
            btf_analysis::EvidenceQuality::Heuristic => "heuristic",
            btf_analysis::EvidenceQuality::Configured => "",
        };
        let trace_id = self
            .doc
            .as_ref()
            .map(|d| TraceIdentity::of(&d.trace, &d.name).hash)?;
        let mut refs = vec![Ref::metric(&metric, &metric)];
        if !task.is_empty() {
            refs.push(Ref::entity(&task, &task));
        } else if !core.is_empty() {
            refs.push(Ref::entity(&core, &core));
        }
        let id = self.investigation_mut()?.add_evidence(
            &title,
            &summary.join(" · "),
            BookmarkType::Supporting,
            RawCard {
                source: Source::Statistics.label().into(),
                kind: kind.into(),
                author: "btfviewer".into(),
                trace_id,
                task,
                core,
                ..RawCard::default()
            },
            refs,
            "",
        );
        self.show_dock(Dock::Investigation);
        Some(id)
    }

    /// This tab's side of a Trace Compare: the trace Statistics use
    /// (cursor-scoped when "Limit to C1–Cn" is on), its name, and that
    /// scope in words.
    pub fn compare_side(&self) -> Option<(Arc<Trace>, String, String)> {
        let name = self.doc.as_ref()?.name.clone();
        let (scoped, _, detail) = self.scope_banner();
        let scope = if scoped {
            detail
        } else {
            "Full trace".to_string()
        };
        Some((self.analysis_trace()?, name, scope))
    }

    /// Adds a significant Trace Compare change to this tab's investigation
    /// (without leaving the Compare dialog).
    pub fn add_compare_evidence(
        &mut self,
        change: &btf_analysis::compare::Change,
        baseline: &str,
        candidate: &str,
    ) -> Option<String> {
        use btf_report::compare::{format_cell, format_change};
        let m = &change.metric;
        let subject = match &change.task {
            Some(t) => format!("{t} — {}", m.label),
            None => m.label.clone(),
        };
        let summary = format!(
            "{} · A ({baseline}): {} · B ({candidate}): {} · Δ = A − B: {}",
            change.status.label(),
            format_cell(m.kind, m.baseline),
            format_cell(m.kind, m.candidate),
            format_change(m.kind, m),
        );
        let trace_id = self
            .doc
            .as_ref()
            .map(|d| TraceIdentity::of(&d.trace, &d.name).hash)?;
        let mut refs = vec![Ref::metric(&m.id, &m.label)];
        let task = change.task.clone().unwrap_or_default();
        if !task.is_empty() {
            refs.push(Ref::entity(&task, &task));
        }
        let bookmark = match change.status {
            btf_analysis::compare::Status::Regressed => BookmarkType::Supporting,
            _ => BookmarkType::Observation,
        };
        let id = self.investigation_mut()?.add_evidence(
            &format!("Trace Compare — {subject}"),
            &summary,
            bookmark,
            RawCard {
                source: Source::Compare.label().into(),
                kind: "measured".into(),
                author: "btfviewer".into(),
                trace_id,
                task,
                ..RawCard::default()
            },
            refs,
            "",
        );
        Some(id)
    }

    pub fn open_heatmap(&mut self) -> bool {
        let Some(doc) = &self.doc else { return false };
        if self.heatmap.is_none() {
            self.heatmap = Some(crate::view_models::heatmap::HeatmapView::new(
                &doc.trace, None,
            ));
        }
        self.refresh_inspector_scope();
        true
    }

    pub fn refresh_inspector_scope(&mut self) -> bool {
        let (Some(doc), Some(v)) = (&self.doc, &self.heatmap) else {
            return false;
        };
        let viewport = (self.vp.t0.floor() as i64, self.vp.t1.ceil() as i64);
        let span = (doc.index.time_max - doc.index.time_min).max(1) as f64;
        let cursor = self.cursor_range();
        let zoomed = ((self.vp.t1 - self.vp.t0) / span) < 0.92;
        let mode = if v.scope_mode == 3 && cursor.is_none() {
            0
        } else {
            v.scope_mode
        };
        let (scope, label) = match mode {
            3 => (cursor, format!("Cursor C1–C{}", self.cursors.len())),
            2 => (Some(viewport), "Viewport".into()),
            0 if zoomed => (Some(viewport), "Viewport".into()),
            _ => (None, "Full Trace".into()),
        };
        let v = self.heatmap.as_mut().unwrap();
        let changed = v.scope_mode != mode || v.scope != scope || v.scope_label != label;
        v.scope_mode = mode;
        v.scope_label = label;
        if v.scope != scope {
            v.scope = scope;
            v.refresh(&doc.trace);
        }
        changed
    }

    pub fn filter_timeline_to_corridor(&mut self) {
        let (Some(doc), Some(v)) = (&self.doc, &self.heatmap) else {
            return;
        };
        let keys: std::collections::BTreeSet<_> = v
            .selected_events(&doc.trace)
            .into_iter()
            .map(|m| m.merge_key.as_ref())
            .collect();
        if keys.is_empty() {
            return;
        }
        self.corridor_timeline_filter = doc
            .index
            .task_rows
            .iter()
            .filter_map(|row| {
                keys.contains(row.key.as_str())
                    .then_some(row.color)
                    .flatten()
            })
            .collect();
        self.lock = None;
        self.lock_core = None;
        self.task_focus = None;
    }

    /// Heatmap → "Focus this window": C1–C2 on the selected cell's window,
    /// zoomed to it, and its task highlighted when only one task moved.
    pub fn heatmap_focus(&mut self) -> bool {
        let Some(doc) = &self.doc else { return false };
        let Some(v) = &self.heatmap else { return false };
        let Some((lo, hi)) = v.focus_window(&doc.trace) else {
            return false;
        };
        let tasks: std::collections::BTreeSet<_> = v
            .selected_events(&doc.trace)
            .into_iter()
            .map(|m| m.merge_key.to_string())
            .collect();
        let hi = hi.max(lo + 1);
        self.push_undo();
        self.cursors = vec![lo as f64, hi as f64];
        let pad = (hi - lo) as f64 * 0.05;
        self.show_range(lo as f64 - pad, hi as f64 + pad);
        if tasks.len() == 1 {
            self.focus_target(&Target::Task(tasks.into_iter().next().unwrap()));
        }
        true
    }

    pub fn open_corridor_events(&mut self) -> bool {
        let (Some(doc), Some(v)) = (&self.doc, &self.heatmap) else {
            return false;
        };
        let Some((from, to, _)) = v.selection() else {
            return false;
        };
        let events = v.selected_events(&doc.trace);
        if events.is_empty() {
            return false;
        }
        self.migrations = Some(crate::view_models::migrations::corridor_events(
            &doc.trace,
            from,
            to,
            events,
            v.focus_window(&doc.trace),
            v.scope_label.clone(),
        ));
        true
    }

    /// Opens the Migrations dialog for `target`, over the analysis scope.
    pub fn open_migrations(&mut self, target: &Target) -> bool {
        let Some(doc) = &self.doc else { return false };
        let scope = match self.analysis_scope() {
            Some(btf_core::trace::Scope::Range { lo, hi }) => Some((lo, hi)),
            _ => None,
        };
        self.migrations = Some(crate::view_models::migrations::migrations(
            &doc.trace,
            target,
            scope,
            doc.index.time_min,
        ));
        true
    }

    /// Shows migration row `i` on the timeline: its task highlighted, and
    /// the move (leaving one core, the gap, resuming on the next) in view,
    /// zooming in when the view is much wider than that.
    pub fn migration_go(&mut self, i: usize) {
        let Some((t, gap, mk)) = self.migrations.as_ref().and_then(|v| v.at.get(i).cloned()) else {
            return;
        };
        self.focus_target(&Target::Task(mk));
        let span = self.time_max() - self.time_min();
        let pad = (gap as f64 * 2.0).max(span / 2000.0).max(4.0);
        let (lo, hi) = (t as f64 - pad, (t + gap) as f64 + pad);
        if self.vp.t1 - self.vp.t0 > 1.5 * (hi - lo) {
            self.show_range(lo, hi);
        } else {
            self.center_on((lo + hi) / 2.0);
        }
    }

    /// Adds the open Migrations summary to the investigation as measured
    /// evidence about its task or core.
    pub fn add_migration_evidence(&mut self) -> Option<String> {
        let view = self.migrations.clone()?;
        let scope = match self.analysis_scope() {
            Some(btf_core::trace::Scope::Range { lo, hi }) => Some((lo, hi)),
            _ => None,
        };
        let trace_id = self
            .doc
            .as_ref()
            .map(|d| TraceIdentity::of(&d.trace, &d.name).hash)?;
        let (task, core) = match &view.target {
            Target::Task(_) => (view.subject.clone(), String::new()),
            Target::Core(c) => (String::new(), c.clone()),
        };
        let mut refs = vec![
            Ref::metric("task_migrations", "Migrations"),
            Ref::entity(&view.subject, &view.subject),
        ];
        if let Some((lo, hi)) = scope {
            refs.push(Ref::range(lo, hi, "analysis scope"));
        }
        let summary = format!("{} · {}", view.summary, self.analysis_context(false));
        let id = self.investigation_mut()?.add_evidence(
            &format!("Migrations — {}", view.subject),
            &summary,
            BookmarkType::Observation,
            RawCard {
                source: Source::Timeline.label().into(),
                kind: "measured".into(),
                author: "btfviewer".into(),
                trace_id,
                task,
                core,
                scope,
                ..RawCard::default()
            },
            refs,
            "",
        );
        Some(id)
    }

    pub fn set_investigation_title(&mut self, title: &str) {
        if let Some(inv) = self.investigation_mut() {
            inv.title = title.trim().to_string();
        }
    }

    pub fn set_investigation_conclusion(&mut self, text: &str) {
        if let Some(inv) = self.investigation_mut() {
            inv.set_conclusion(text);
            if inv.status != Status::Closed {
                inv.status = inv.derive_status();
            }
        }
    }

    pub fn remove_investigation_item(&mut self, id: &str) {
        if let Some(inv) = self.investigation.as_mut() {
            inv.remove_bookmark(id);
        }
    }

    /// The Investigation tab's rows: each of the six sections with its
    /// items. Empty sections still show their header so the structure
    /// (Issue → Evidence → Reasoning → Conclusion) is always visible.
    pub fn investigation_rows(&self) -> Vec<InvRow> {
        let Some(inv) = &self.investigation else {
            return Vec::new();
        };
        let broken = self.doc.as_ref().map(|d| {
            let rules: Vec<&str> = self.findings.iter().flatten().map(|f| f.rule_id).collect();
            inv.broken_references(&btf_analysis::investigation::ResolveContext::from_trace(
                &d.trace, &d.name, &rules,
            ))
        });
        let mut rows = Vec::new();
        for Section { id, title, items } in inv.sections(broken.as_ref()) {
            // Scope is context, not content: one line ("file · range · unit").
            let items = if id == "scope" && items.len() > 1 {
                let joined = items
                    .iter()
                    .map(|i| i.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" · ");
                vec![btf_analysis::investigation::SectionItem {
                    kind: "scope".into(),
                    text: joined,
                    ..Default::default()
                }]
            } else {
                items
            };
            rows.push(InvRow {
                header: true,
                id: String::new(),
                title: title.to_string(),
                note: String::new(),
                badge: String::new(),
                stale: false,
                evidence: false,
                ai: false,
            });
            for it in items {
                let ai = it.kind == "hypothesis"
                    && btf_analysis::investigation::is_ai_suggestion(&it.text);
                let badge = if ai {
                    "AI · unverified".to_string()
                } else {
                    it.card
                        .as_ref()
                        .map(|c| c.kind.label().to_string())
                        .or(it.status.clone())
                        .or(it.role.clone())
                        .unwrap_or_default()
                };
                rows.push(InvRow {
                    header: false,
                    id: it.bookmark_id.clone().unwrap_or_default(),
                    evidence: it.kind == "evidence",
                    title: it.text,
                    note: it.note,
                    badge,
                    stale: it.stale,
                    ai,
                });
            }
        }
        rows
    }

    /// Clicking an investigation item: jumps to its evidence — a range or
    /// timestamp on the timeline, and the task it names.
    pub fn navigate_to_item(&mut self, id: &str) {
        let Some(inv) = &self.investigation else {
            return;
        };
        let Some(b) = inv.bookmark(id) else { return };
        let nav = nav_targets(b);
        let task = b
            .refs
            .iter()
            .find(|r| r.kind == btf_analysis::investigation::RefKind::Entity)
            .and_then(|r| r.entity.clone());
        if let Some((a, z)) = nav.range {
            self.show_range(a as f64, z as f64);
        } else if let Some(t) = nav.jump {
            self.center_on(t as f64);
        }
        if let (Some(name), Some(doc)) = (task, &self.doc) {
            let bare = btf_analysis::investigation::entity_bare(&name);
            let found = doc.trace.tasks.iter().find(|mk| {
                let display = btf_core::format::task_name::task_display_name(
                    doc.trace
                        .task_repr
                        .get(*mk)
                        .map_or(mk.as_str(), String::as_str),
                );
                display == name || btf_analysis::investigation::entity_bare(&display) == bare
            });
            if let Some(mk) = found.cloned() {
                self.focus_target(&Target::Task(mk));
            }
        }
    }

    /// Replaces the current investigation with `inv` (Open…).
    pub fn set_investigation(&mut self, inv: Investigation, path: Option<std::path::PathBuf>) {
        self.investigation = Some(inv);
        self.investigation_path = path;
        self.show_dock(Dock::Investigation);
    }

    /// Statistics section index whose title matches a finding's `inspect`
    /// name (best effort: a substring either way, case-insensitive).
    pub fn stats_section_for(&self, inspect: &str) -> Option<usize> {
        let want = inspect.trim().to_lowercase();
        if want.is_empty() {
            return None;
        }
        self.stats_panel.sections.iter().position(|s| {
            let t = s.title.to_lowercase();
            t.contains(&want) || want.contains(&t)
        })
    }

    pub fn select_section(&mut self, i: usize) {
        if i < self.stats_panel.sections.len() {
            self.stats_panel.selected = i;
        }
    }

    /// A click on display row `display_row` of the selected section:
    /// highlights its task (or core) on the timeline and scrolls to it.
    /// Double-click on a Statistics row: plot the samples behind it (V1
    /// opens a plot from the row). False when the row has no plot.
    pub fn stats_row_plot(&mut self, display_row: usize) -> bool {
        let order = self.stats_panel.order();
        let Some(&row) = order.get(display_row) else {
            return false;
        };
        let key = self
            .stats_panel
            .sections
            .get(self.stats_panel.selected)
            .and_then(|s| s.rows.get(row))
            .and_then(|r| r.plot.clone());
        key.is_some_and(|k| self.open_plot(k))
    }

    /// A click on a percentile cell (p50/p95/p99): centres the timeline on
    /// the sample that value names and highlights the row's task. Returns
    /// the row's plot key, the column title and the sample `(time, value)`.
    pub fn stats_cell_clicked(
        &mut self,
        display_row: usize,
        col: usize,
    ) -> Option<(PlotKey, String, i64, i64)> {
        let row = *self.stats_panel.order().get(display_row)?;
        let section = self.stats_panel.sections.get(self.stats_panel.selected)?;
        let column = section.columns.get(col)?;
        let p = column.percentile?;
        let title = column.title.to_string();
        let key = section.rows.get(row)?.plot.clone()?;
        let target = section.rows.get(row)?.target.clone();
        let points = btf_analysis::plots::points(&*self.analysis_trace()?, &key);
        let (t, v) = btf_analysis::plots::sample_at_percentile(&points, p)?;
        if let Some(target) = target {
            self.focus_target(&target);
        }
        self.center_on(t as f64);
        Some((key, title, t, v))
    }

    pub fn stats_row_clicked(&mut self, display_row: usize) {
        let order = self.stats_panel.order();
        let Some(&row) = order.get(display_row) else {
            return;
        };
        let Some(target) = self
            .stats_panel
            .sections
            .get(self.stats_panel.selected)
            .and_then(|s| s.rows.get(row))
            .and_then(|r| r.target.clone())
        else {
            return;
        };
        self.focus_target(&target);
    }

    /// Highlights `target` on the timeline (a task dims the others; a core
    /// switches to Core View) and scrolls its row into view.
    pub fn focus_target(&mut self, target: &Target) {
        let Some(doc) = &self.doc else { return };
        let row = match target {
            Target::Task(mk) => {
                let Some(color) = doc.trace.tasks.iter().position(|t| t == mk) else {
                    return;
                };
                self.task_focus = Some(color as u32);
                if self.mode == ViewMode::Task {
                    Some(color)
                } else {
                    None
                }
            }
            Target::Core(name) => {
                let Some(core) = doc.trace.core_names.iter().position(|c| c == name) else {
                    return;
                };
                let header = core_header_row(&doc.index, &self.core_expanded, core);
                self.mode = ViewMode::Core;
                self.task_focus = None;
                Some(header)
            }
        };
        self.focus_row = row;
        if let Some(row) = row {
            let rows = self.rows();
            let y = self.vp.row_y(row, &rows);
            let h = self.visible_row_px() as f64;
            let row_h = self.vp.row_height(row, &rows) as f64;
            if y < 0.0 || y + row_h > h {
                self.vp.scroll_px += y + row_h / 2.0 - h / 2.0;
                self.clamp_scroll();
            }
        }
    }

    // ----------------------------------------------------------------- Find

    /// Recomputes the hits for `query` in `mode` (V1 `_recompute_find_hits`;
    /// annotation notes are searched too).
    pub fn set_find(&mut self, query: &str, mode: FindMode) {
        self.find.query = query.to_string();
        self.find.mode = Some(mode);
        self.find.current = None;
        self.find.hits.clear();
        self.find.error = None;
        let Some(doc) = &self.doc else { return };
        let notes: Vec<(i64, &str)> = self
            .marks
            .iter()
            .filter(|m| m.kind == MarkKind::Annotation)
            .map(|m| (m.t, m.text.as_str()))
            .collect();
        let regex = (mode == FindMode::Regex && query.trim().chars().count() <= 200)
            .then(|| {
                regex::RegexBuilder::new(query.trim())
                    .case_insensitive(true)
                    .build()
                    .ok()
            })
            .flatten();
        let matcher = regex.as_ref().map(|r| move |h: &str| r.is_match(h));
        let result = find_hits(
            &doc.trace,
            query,
            mode,
            &notes,
            matcher.as_ref().map(|m| m as &dyn Fn(&str) -> bool),
        );
        match result {
            Ok(hits) => self.find.hits = hits,
            Err(e) => self.find.error = Some(e),
        }
    }

    /// F3 / Shift+F3 (V1 `_step_find_hit`): the first jump seeds from the
    /// view center, later ones step and wrap; the hit is centered and
    /// becomes the find marker.
    pub fn find_step(&mut self, forward: bool) {
        let n = self.find.hits.len() as i64;
        if n == 0 {
            return;
        }
        let idx = match self.find.current {
            Some(i) => (i as i64 + if forward { 1 } else { -1 }).rem_euclid(n),
            None => {
                let now = ((self.vp.t0 + self.vp.t1) / 2.0).round() as i64;
                if forward {
                    self.find.hits.partition_point(|&h| h <= now) as i64 % n
                } else {
                    (self.find.hits.partition_point(|&h| h < now) as i64 - 1).rem_euclid(n)
                }
            }
        } as usize;
        self.find.current = Some(idx);
        self.center_on(self.find.hits[idx] as f64);
    }

    // ------------------------------------------------------ Tab navigation

    /// Tab / Shift+Tab: lock-highlight the next/previous *other* task's
    /// slice in time order (V1 `_cycle_highlighted_task`). The first stop
    /// (nothing locked) is the first slice at or after the earliest cursor
    /// or mark in view, else the view's start, whichever key was pressed.
    /// Core View cycles within one core: the lock's, else the core running
    /// the current task, else the core at the view's vertical center.
    pub fn cycle_task(&mut self, forward: bool) {
        let Some(doc) = &self.doc else { return };
        let (nav, cores) = (doc.nav.clone(), doc.index.core_rows.len());
        let current = self.lock.map(|l| l.color);
        let first_stop = current.is_none();
        let (reference, fwd) = match self.lock {
            Some(l) => (l.start, forward),
            None => {
                let anchor = self
                    .earliest_marker_in_view()
                    .unwrap_or(self.vp.t0.ceil() as i64);
                (anchor - 1, true)
            }
        };
        let core = match self.mode {
            ViewMode::Task => None,
            ViewMode::Core => {
                if cores == 0 {
                    return;
                }
                let running =
                    |c: u32| (0..cores).find(|&k| nav.slices(Some(k)).iter().any(|n| n.2 == c));
                Some(
                    self.lock_core
                        .filter(|&k| k < cores)
                        .or_else(|| current.and_then(running))
                        .or_else(|| {
                            let rows = self.rows();
                            let mid = self.visible_row_px() as f64 / 2.0;
                            self.vp
                                .row_at(mid, &rows)
                                .and_then(|r| self.core_of_row(r))
                                .map(|(k, _)| k)
                        })
                        .unwrap_or(if forward { 0 } else { cores - 1 }),
                )
            }
        };
        let Some((start, end, color, on_core)) = nav.pick(core, reference, current, fwd, |_| true)
        else {
            return;
        };
        self.lock = Some(Lock { color, start, end });
        self.lock_core = Some(on_core);
        // Bring it into view: time first (V1 centers the slice start when it
        // isn't fully visible; a first stop only needs its start visible),
        // then the row.
        let (t0, t1) = (self.vp.t0, self.vp.t1);
        let (s, e) = (start as f64, end as f64);
        let in_view = (t0 <= s && e <= t1) || (first_stop && t0 <= s && s <= t1);
        if !in_view {
            self.center_on(s);
        }
        let row = match self.mode {
            ViewMode::Task => color as usize,
            ViewMode::Core => self.core_task_row(on_core, color).unwrap_or(on_core),
        };
        let rows = self.rows();
        let y = self.vp.row_y(row, &rows);
        let row_h = self.vp.row_height(row, &rows) as f64;
        let h = self.visible_row_px() as f64;
        if y + row_h <= 0.0 || y >= h {
            self.vp.scroll_px += y + row_h / 2.0 - h / 2.0;
            self.clamp_scroll();
        }
    }

    /// The earliest cursor, bookmark or annotation inside the view.
    fn earliest_marker_in_view(&self) -> Option<i64> {
        let (lo, hi) = (self.vp.t0, self.vp.t1);
        self.cursors
            .iter()
            .copied()
            .chain(self.marks.iter().map(|m| m.t as f64))
            .filter(|&t| lo <= t && t <= hi)
            .min_by(f64::total_cmp)
            .map(|t| t.round() as i64)
    }

    // ---------------------------------------------------------- marks, undo

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            cursors: self.cursors.clone(),
            marks: self.marks.clone(),
            next_id: self.next_mark_id,
        }
    }

    fn restore(&mut self, snap: Snapshot) {
        self.cursors = snap.cursors;
        self.marks = snap.marks;
        self.next_mark_id = snap.next_id;
    }

    /// Records the current cursors and marks before a change.
    pub(crate) fn push_undo(&mut self) {
        self.last_text_edit = None;
        if self.undo.len() >= UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
        self.redo.clear();
    }

    pub fn next_mark_id(&self) -> u32 {
        self.next_mark_id
    }

    pub fn set_next_mark_id(&mut self, id: u32) {
        self.next_mark_id = id;
    }

    /// Records one undo step before a session replaces cursors and marks.
    pub fn begin_session_restore(&mut self) {
        self.push_undo();
    }

    pub fn undo(&mut self) {
        if let Some(snap) = self.undo.pop() {
            self.redo.push(self.snapshot());
            self.restore(snap);
        }
    }

    pub fn redo(&mut self) {
        if let Some(snap) = self.redo.pop() {
            self.undo.push(self.snapshot());
            self.restore(snap);
        }
    }

    fn sort_marks(&mut self) {
        self.marks.sort_by_key(|m| (m.t, m.id));
    }

    /// The mark (of `kind`, or any) within [`MARK_HIT_PX`] of physical
    /// `x`, nearest first.
    pub fn mark_near(&self, x: f64, kind: Option<MarkKind>) -> Option<&Mark> {
        let (w, hit) = (self.px.0, self.px_of(MARK_HIT_PX));
        self.marks
            .iter()
            .filter(|m| kind.is_none_or(|k| m.kind == k))
            .map(|m| (m, (self.vp.x_of(m.t as f64, w) - x).abs()))
            .filter(|&(_, d)| d <= hit)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(m, _)| m)
    }

    /// Where `B`/`A` put a mark: the hover time, else the first cursor,
    /// else the view center (V1's priority).
    fn focus_time(&self) -> f64 {
        let w = self.px.0;
        match (self.hover, self.cursors.first()) {
            (Some((x, _)), _) => self.vp.time_at(x, w),
            (None, Some(&c)) => c,
            (None, None) => (self.vp.t0 + self.vp.t1) / 2.0,
        }
    }

    /// Adds a `kind` mark at the focus time, or removes the one within 8 px
    /// of it (V1's `_toggle_mark_near_ns`). Marks stay inside the trace.
    pub fn toggle_mark_at_focus(&mut self, kind: MarkKind) {
        if self.doc.is_none() {
            return;
        }
        let t = self.focus_time();
        let x = self.vp.x_of(t, self.px.0);
        let (w, hit) = (self.px.0, self.px_of(CURSOR_HIT_PX));
        let near = self
            .marks
            .iter()
            .position(|m| m.kind == kind && (self.vp.x_of(m.t as f64, w) - x).abs() <= hit);
        self.push_undo();
        if let Some(i) = near {
            self.marks.remove(i);
            return;
        }
        let t = (t.round() as i64).clamp(self.time_min() as i64, self.time_max() as i64);
        self.marks.push(Mark {
            id: self.next_mark_id,
            kind,
            t,
            text: String::new(),
        });
        self.next_mark_id += 1;
        self.sort_marks();
    }

    /// Adds a bookmark or annotation at physical `x`. Unlike the keyboard
    /// toggle, the explicit context-menu action always creates a new mark.
    pub fn add_mark_at(&mut self, x: f64, kind: MarkKind) {
        if self.doc.is_none() {
            return;
        }
        let t = self.time_for(x, false).round() as i64;
        self.push_undo();
        self.marks.push(Mark {
            id: self.next_mark_id,
            kind,
            t,
            text: String::new(),
        });
        self.next_mark_id += 1;
        self.sort_marks();
    }

    /// Adds a `kind` mark at time `t` with `text` (the caller records the
    /// undo step).
    pub(crate) fn add_mark(&mut self, t: i64, kind: MarkKind, text: &str) {
        self.marks.push(Mark {
            id: self.next_mark_id,
            kind,
            t,
            text: text.to_string(),
        });
        self.next_mark_id += 1;
        self.sort_marks();
    }

    /// Selects mark `i` (in time order) and centers the view on it.
    pub fn mark_go(&mut self, i: usize) {
        let Some(m) = self.marks.get(i) else { return };
        let (id, t) = (m.id, m.t as f64);
        self.marks_selected = Some(id);
        self.center_on(t);
    }

    /// Sets the selected mark's label / note (one undo step per edit
    /// session is V1's own granularity; here every change is one step, but
    /// consecutive edits of the same mark coalesce).
    pub fn mark_set_text(&mut self, text: &str) {
        let Some(id) = self.marks_selected else {
            return;
        };
        let Some(i) = self.marks.iter().position(|m| m.id == id) else {
            return;
        };
        if self.marks[i].text == text {
            return;
        }
        if self.last_text_edit != Some(id) {
            self.push_undo();
            self.last_text_edit = Some(id);
        }
        self.marks[i].text = text.to_string();
    }

    /// Deletes mark `i` (in time order).
    pub fn mark_delete(&mut self, i: usize) {
        if i >= self.marks.len() {
            return;
        }
        self.push_undo();
        let m = self.marks.remove(i);
        if self.marks_selected == Some(m.id) {
            self.marks_selected = None;
        }
    }

    /// The marks as CSV: `id,kind,time,relative,label` (time in trace units).
    pub fn marks_csv(&self) -> String {
        let origin = self.time_min() as i64;
        let mut out = String::from("id,kind,time,relative,label\n");
        for m in &self.marks {
            let label = m.text.replace('"', "\"\"");
            out.push_str(&format!(
                "{},{},{},{},\"{}\"\n",
                m.id,
                match m.kind {
                    MarkKind::Bookmark => "bookmark",
                    MarkKind::Annotation => "annotation",
                },
                m.t,
                m.t - origin,
                label
            ));
        }
        out
    }

    /// Removes every `kind` mark (one undo step).
    pub fn clear_marks(&mut self, kind: MarkKind) {
        if self.marks.iter().any(|m| m.kind == kind) {
            self.push_undo();
            self.marks.retain(|m| m.kind != kind);
        }
    }

    pub(crate) fn time_min(&self) -> f64 {
        self.doc.as_ref().map_or(0.0, |d| d.index.time_min as f64)
    }

    pub(crate) fn time_max(&self) -> f64 {
        self.doc.as_ref().map_or(0.0, |d| d.index.time_max as f64)
    }

    /// Shift+←/→: center the previous slice start before the left edge or
    /// the next one after the right edge (V1's `bisect` over all starts).
    fn jump_boundary(&mut self, forward: bool) {
        let Some(doc) = &self.doc else { return };
        let target = if forward {
            doc.bounds.next_start(self.vp.t1.floor() as i64)
        } else {
            doc.bounds.prev_start(self.vp.t0.ceil() as i64)
        };
        if let Some(t) = target {
            self.center_on(t as f64);
        }
    }

    // ------------------------------------------------------------- overlays

    /// Overlays for the current frame over `rows`.
    pub fn overlays(&self, rows: &Rows, grid: Vec<f64>) -> Overlays {
        let range = |c: &[f64]| {
            let lo = c.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = c.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (lo, hi)
        };
        Overlays {
            cursors: self.cursors.clone(),
            selection: (self.cursors.len() >= 2).then(|| range(&self.cursors)),
            highlight_row: self
                .hover
                .and_then(|(_, y)| self.vp.row_at(y, rows))
                .or(self.focus_row),
            grid,
            focus_color: self.lock.map(|l| l.color).or(self.task_focus),
            task_filter: self.corridor_timeline_filter.clone(),
            locked: self.lock.and_then(|l| {
                let row = rows.iter().position(|r| match r {
                    RowRef::Spans(row) => {
                        row.spans.span_at(l.start) == Some((l.start, l.end, l.color))
                    }
                    _ => false,
                })?;
                Some(LockedSpan {
                    row,
                    start: l.start,
                    end: l.end,
                })
            }),
            measure: match self.gesture {
                Gesture::Measure { from, to } => Some((from, to)),
                _ => None,
            },
            zoom_band: match self.gesture {
                Gesture::ZoomBand { from, to, .. } => Some((from, to)),
                _ => None,
            },
            marks: self
                .marks
                .iter()
                .map(|m| (m.t as f64, m.kind == MarkKind::Annotation))
                .collect(),
            find_hits: self.find.hits.clone(),
            find_current: self.find.current.map(|i| self.find.hits[i] as f64),
            incidents: if self.incident_overlay {
                self.incident_times()
            } else {
                Vec::new()
            },
            wave_style: self.wave_style,
        }
    }

    /// V1 `merge_incident_overlay_times`: finding evidence times and
    /// `jump:<t>` references in finding text (at most 80), then anomaly
    /// starts (task migrations), deduplicated, at most 120 in all.
    pub fn incident_times(&self) -> Vec<i64> {
        const FINDINGS_MAX: usize = 80;
        const TOTAL_MAX: usize = 120;
        let Some(doc) = &self.doc else {
            return Vec::new();
        };
        let mut out: Vec<i64> = Vec::new();
        let push = |out: &mut Vec<i64>, t: i64| {
            if !out.contains(&t) {
                out.push(t);
            }
        };
        for f in self.findings() {
            for e in &f.evidence_refs {
                push(&mut out, e.time_ns);
            }
            let blob = format!("{} {}", f.title, f.observation).to_lowercase();
            for part in blob.split("jump:").skip(1) {
                let num: String = part
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if let Ok(t) = num.parse::<f64>() {
                    push(&mut out, t as i64);
                }
            }
            if out.len() >= FINDINGS_MAX {
                break;
            }
        }
        out.truncate(FINDINGS_MAX);
        for m in &doc.trace.migrations {
            if out.len() >= TOTAL_MAX {
                break;
            }
            push(&mut out, m.ns);
        }
        out
    }

    // ------------------------------------------------------------- plots

    /// Opens (or retargets) the plot `key`, over the analysis trace (the
    /// cursor window when scoped, like Statistics). False when its task is
    /// unknown.
    pub fn open_plot(&mut self, key: PlotKey) -> bool {
        let Some(trace) = self.analysis_trace() else {
            return false;
        };
        let Some(doc) = &self.doc else { return false };
        let color = if key.metric.targets_task() {
            match doc.trace.tasks.iter().position(|t| *t == key.target) {
                Some(c) => Some(c as u32),
                None => return false,
            }
        } else {
            None
        };
        let points = btf_analysis::plots::points(&trace, &key);
        self.plot = Some(PlotView { key, color, points });
        true
    }

    /// Plots `metric` of task `merge_key`.
    pub fn open_task_plot(&mut self, merge_key: &str, metric: PlotMetric) -> bool {
        let Some(doc) = &self.doc else { return false };
        let key = PlotKey::task(&doc.trace, merge_key, metric);
        self.open_plot(key)
    }

    /// The lock-highlighted (or Tab-focused) task's merge key.
    pub fn highlighted_task(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let color = self.lock.map(|l| l.color).or(self.task_focus)?;
        doc.trace.tasks.get(color as usize).cloned()
    }

    /// Switches the open plot to another metric of the same task.
    pub fn set_plot_metric(&mut self, metric: PlotMetric) {
        if let Some(key) = self.plot.as_ref().map(|p| p.key.with_metric(metric)) {
            self.open_plot(key);
        }
    }

    /// A scatter click at `frac` across the time axis: centres the timeline
    /// on the nearest sample and highlights its task (V1 plot point click).
    pub fn plot_jump(&mut self, frac: f64) -> Option<(i64, i64)> {
        let plot = self.plot.as_ref()?;
        let hit = crate::plot::nearest_point(&plot.points, frac)?;
        self.focus_plot_sample(hit.0);
        Some(hit)
    }

    /// A click on the plot's scatter at (`fx`, `fy`) — fractions of its
    /// `w`×`h` px, `fy` from the top. On a dot it annotates the timeline at
    /// that sample (once per sample) and centers it; elsewhere it jumps to
    /// the sample nearest in time. Returns the sample and whether an
    /// annotation was added.
    pub fn plot_click(&mut self, fx: f64, fy: f64, w: f64, h: f64) -> Option<(i64, i64, bool)> {
        let plot = self.plot.as_ref()?;
        let Some((t, v)) = crate::plot::dot_at(&plot.points, (fx, fy), (w, h), PLOT_DOT_HIT_PX)
        else {
            return self.plot_jump(fx).map(|(t, v)| (t, v, false));
        };
        let scale = self.doc.as_ref().map_or("ns", |d| d.time_scale.as_str());
        let text = format!(
            "{} · {} {}",
            plot.key.name,
            plot.key.metric.label(),
            plot.key.metric.format_value(v, scale)
        );
        self.focus_plot_sample(t);
        let exists = self
            .marks
            .iter()
            .any(|m| m.kind == MarkKind::Annotation && m.t == t && m.text == text);
        if !exists {
            self.push_undo();
            self.marks.push(Mark {
                id: self.next_mark_id,
                kind: MarkKind::Annotation,
                t,
                text,
            });
            self.marks_selected = Some(self.next_mark_id);
            self.next_mark_id += 1;
            self.sort_marks();
        }
        Some((t, v, !exists))
    }

    /// Focuses the plotted task (if any) and centers the view on `t`.
    fn focus_plot_sample(&mut self, t: i64) {
        if let Some(c) = self.plot.as_ref().and_then(|p| p.color) {
            self.task_focus = Some(c);
        }
        self.center_on(t as f64);
    }

    pub fn toggle_incident_overlay(&mut self) {
        self.incident_overlay = !self.incident_overlay;
    }

    // ------------------------------------------------------------- tag rows

    /// Expands or collapses STI row `sti` if it is a tag channel.
    pub fn toggle_wave(&mut self, sti: usize) {
        let Some(doc) = &self.doc else { return };
        let Some(series) = doc.index.sti_rows.get(sti).and_then(|r| r.tag.as_ref()) else {
            return;
        };
        let slot = &mut self.charts[sti];
        *slot = match slot {
            Some(_) => None,
            None => Some(series.chart(self.tag_prefs[sti])),
        };
    }

    /// Applies `change` to STI row `sti`'s preferences and rebuilds its
    /// chart if expanded.
    pub fn change_prefs(&mut self, sti: usize, change: impl FnOnce(&mut TagPrefs)) {
        let Some(doc) = &self.doc else { return };
        let Some(series) = doc.index.sti_rows.get(sti).and_then(|r| r.tag.as_ref()) else {
            return;
        };
        change(&mut self.tag_prefs[sti]);
        if self.charts[sti].is_some() {
            self.charts[sti] = Some(series.chart(self.tag_prefs[sti]));
        }
    }

    /// The tag settings menu (V1 `_update_tag_preferences`): reset keeps
    /// the alias, "all channels" copies everything but the alias.
    pub fn tag_command(&mut self, sti: usize, command: TagCommand) {
        if !self.is_tag_row(sti) {
            return;
        }
        match command {
            TagCommand::Format(f) => self.change_prefs(sti, |p| p.format = f),
            TagCommand::Scale(s) => self.change_prefs(sti, |p| p.scale = s),
            TagCommand::ToggleZero => self.change_prefs(sti, |p| p.include_zero = !p.include_zero),
            TagCommand::Reset => self.change_prefs(sti, |p| *p = TagPrefs::default()),
            TagCommand::Rename(name) => self.tag_alias[sti] = normalize_tag_alias(&name),
            TagCommand::AllChannels => {
                let prefs = self.tag_prefs[sti];
                for i in 0..self.tag_prefs.len() {
                    if self.is_tag_row(i) {
                        self.change_prefs(i, |p| *p = prefs);
                    }
                }
            }
        }
    }

    fn is_tag_row(&self, sti: usize) -> bool {
        self.doc
            .as_ref()
            .and_then(|d| d.index.sti_rows.get(sti))
            .is_some_and(|r| r.tag.is_some())
    }

    /// STI row `sti`'s display name: its alias, else its channel name.
    pub fn sti_name(&self, sti: usize) -> &str {
        match self.tag_alias.get(sti).filter(|a| !a.is_empty()) {
            Some(alias) => alias,
            None => self
                .doc
                .as_ref()
                .and_then(|d| d.index.sti_rows.get(sti))
                .map_or("", |r| r.label.as_str()),
        }
    }

    /// Whether tag channel `sti` differs from the defaults (V1's "Saved
    /// for this trace").
    pub fn tag_customized(&self, sti: usize) -> bool {
        self.tag_prefs
            .get(sti)
            .is_some_and(|p| *p != TagPrefs::default())
            || self.tag_alias.get(sti).is_some_and(|a| !a.is_empty())
    }

    /// The customised tag channels as V1's `tag_representations` object
    /// (channel → `{format, scale, includeZero[, alias]}`).
    pub fn tag_prefs_json(&self) -> JsonValue {
        let Some(doc) = &self.doc else {
            return JsonValue::Object(Vec::new());
        };
        let s = |t: &str| JsonValue::Str(t.to_string());
        let members = doc
            .index
            .sti_rows
            .iter()
            .enumerate()
            .filter(|&(i, r)| r.tag.is_some() && self.tag_customized(i))
            .map(|(i, r)| {
                let p = self.tag_prefs[i];
                let mut m = vec![
                    (
                        "format".to_string(),
                        s(match p.format {
                            TagFormat::Uint32 => "uint32",
                            TagFormat::Int32 => "int32",
                            TagFormat::Float32 => "float32",
                        }),
                    ),
                    (
                        "scale".to_string(),
                        s(match p.scale {
                            TagScale::Linear => "linear",
                            TagScale::Log2 => "log2",
                        }),
                    ),
                    ("includeZero".to_string(), JsonValue::Bool(p.include_zero)),
                ];
                if !self.tag_alias[i].is_empty() {
                    m.push(("alias".to_string(), s(&self.tag_alias[i])));
                }
                (r.label.clone(), JsonValue::Object(m))
            })
            .collect();
        JsonValue::Object(members)
    }

    /// Applies saved `tag_representations` (V1 `_tag_preferences`: legacy
    /// string values, unknown fields fall back to the defaults; channels
    /// this trace lacks are ignored).
    pub fn apply_tag_prefs_json(&mut self, saved: &JsonValue) {
        let JsonValue::Object(members) = saved else {
            return;
        };
        for (channel, value) in members {
            let Some(sti) = self.doc.as_ref().and_then(|d| {
                d.index
                    .sti_rows
                    .iter()
                    .position(|r| r.tag.is_some() && r.label == *channel)
            }) else {
                continue;
            };
            let field = |k: &str| value.get(k).and_then(JsonValue::as_str);
            let (format, scale, zero, alias) = match value {
                JsonValue::Str(legacy) => (
                    Some(legacy.as_str()),
                    (legacy == "log2-uint32").then_some("log2"),
                    false,
                    "",
                ),
                JsonValue::Object(_) => (
                    field("format"),
                    field("scale"),
                    matches!(value.get("includeZero"), Some(JsonValue::Bool(true))),
                    field("alias").unwrap_or(""),
                ),
                _ => continue,
            };
            let prefs = TagPrefs {
                format: match format {
                    Some("int32") => TagFormat::Int32,
                    Some("float32") => TagFormat::Float32,
                    _ => TagFormat::Uint32,
                },
                scale: if scale == Some("log2") {
                    TagScale::Log2
                } else {
                    TagScale::Linear
                },
                include_zero: zero,
            };
            self.change_prefs(sti, |p| *p = prefs);
            self.tag_alias[sti] = normalize_tag_alias(alias);
        }
    }

    /// The STI row index of visible row `row`, if it is one.
    pub fn sti_of_row(&self, row: usize) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        let spans = match self.mode {
            ViewMode::Task => doc.index.task_rows.len(),
            ViewMode::Core => {
                core_header_row(&doc.index, &self.core_expanded, doc.index.core_rows.len())
            }
        };
        (self.show_sti && row >= spans && row - spans < doc.index.sti_rows.len())
            .then(|| row - spans)
    }
}

/// One entry of the tag settings menu.
#[derive(Debug, Clone, PartialEq)]
pub enum TagCommand {
    Format(TagFormat),
    Scale(TagScale),
    ToggleZero,
    /// "" restores the channel's own name.
    Rename(String),
    AllChannels,
    Reset,
}

/// Tag alias length cap (V1 `_normalize_tag_alias`).
pub const TAG_ALIAS_MAX: usize = 80;

/// V1 `_normalize_tag_alias`: control whitespace → spaces, trimmed, at
/// most [`TAG_ALIAS_MAX`] characters.
pub fn normalize_tag_alias(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect();
    flat.trim().chars().take(TAG_ALIAS_MAX).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use btf_analysis::investigation::EvidenceKind;
    use btf_core::trace::Trace;
    use slint::platform::Key;

    /// Task A runs 100–400 and task B 600–700; the view is 0–1000 over
    /// 1000 px (1 unit per px), rows 20 px (A: y 0–20, B: y 20–40).
    pub(crate) fn state() -> State {
        state_of(
            "100,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n\
             600,Core_0,0,T,B,0,resume,\n700,Core_0,0,T,B,0,preempt,\n",
        )
    }

    fn state_of(text: &str) -> State {
        let trace = Trace::from_text(text);
        let index = TimelineIndex::from_trace(&trace);
        let bounds = Boundaries::from_rows(&index.task_rows);
        let nav = SegmentNav::from_index(&index);
        let trace = Arc::new(trace);
        let mut s = State::new();
        s.px = (1000, 400);
        s.open(Document {
            name: "t".into(),
            // Keep the fixture's short task spans zoomable at this viewport size.
            time_scale: "us".into(),
            index: Arc::new(index),
            bounds: Arc::new(bounds),
            nav: Arc::new(nav),
            trace,
            path: None,
        });
        s.vp.t0 = 0.0;
        s.vp.t1 = 1000.0;
        s
    }

    #[test]
    fn heatmap_focus_places_cursors_on_the_cell_and_highlights_a_lone_task() {
        let mut s = state_of(
            "0,Core_0,0,T,A,0,resume,\n100,Core_0,0,T,A,0,preempt,\n\
             150,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n\
             300,Core_0,0,T,B,0,resume,\n320,Core_0,0,T,B,0,preempt,\n",
        );
        assert!(!s.heatmap_focus(), "nothing open");
        assert!(s.open_heatmap());
        assert!(!s.heatmap_focus(), "nothing selected");
        let v = s.heatmap.as_mut().unwrap();
        assert_eq!(v.map.rows.len(), 1);
        let bin = v.map.bin_of(100);
        v.selected = Some((0, bin));
        let (lo, hi) = v.map.bin_range(bin);
        assert!(s.heatmap_focus());
        assert_eq!(s.cursors, [lo as f64, hi as f64]);
        assert!(s.vp.t0 < lo as f64 && s.vp.t1 > hi as f64);
        assert!(s.task_focus.is_some(), "only A moved");
        s.undo();
        assert!(s.cursors.is_empty(), "one undo step");
    }

    #[test]
    fn tag_settings_follow_v1_and_round_trip_as_tag_representations() {
        let mut s = state_of(
            "100,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n\
             150,Core_0,0,STI,tag0_event,0,sample,0x5\n\
             250,Core_0,0,STI,tag0_event,0,sample,0xFFFFFFFF\n\
             300,Core_0,0,STI,tag1_event,0,sample,7\n",
        );
        let sti = |s: &State, name: &str| {
            let doc = s.doc.as_ref().unwrap();
            doc.index
                .sti_rows
                .iter()
                .position(|r| r.label == name)
                .unwrap()
        };
        let (t0, t1) = (sti(&s, "tag0_event"), sti(&s, "tag1_event"));
        assert!(!s.tag_customized(t0));
        assert_eq!(s.tag_prefs_json(), JsonValue::Object(vec![]));

        s.toggle_wave(t0);
        s.tag_command(t0, TagCommand::Format(TagFormat::Int32));
        s.tag_command(t0, TagCommand::ToggleZero);
        assert_eq!(
            s.charts[t0].as_ref().unwrap().lo,
            -1.0,
            "expanded chart rebuilt"
        );
        s.tag_command(t0, TagCommand::Rename("  heap\tfree\n".into()));
        assert_eq!(s.sti_name(t0), "heap free");
        s.tag_command(t1, TagCommand::Rename("x".repeat(200)));
        assert_eq!(s.tag_alias[t1].chars().count(), TAG_ALIAS_MAX);

        // "All channels" copies the format/scale/zero, not the alias.
        s.tag_command(t0, TagCommand::AllChannels);
        assert_eq!(s.tag_prefs[t1], s.tag_prefs[t0]);
        assert_eq!(s.sti_name(t1), "x".repeat(TAG_ALIAS_MAX));
        // Reset keeps the alias; renaming to "" restores the channel name.
        s.tag_command(t1, TagCommand::Reset);
        assert_eq!(s.tag_prefs[t1], TagPrefs::default());
        assert!(s.tag_customized(t1), "alias kept");
        s.tag_command(t1, TagCommand::Rename(String::new()));
        assert_eq!(s.sti_name(t1), "tag1_event");
        assert!(!s.tag_customized(t1));

        let saved = s.tag_prefs_json();
        assert_eq!(
            saved.to_compact_string(),
            r#"{"tag0_event":{"format":"int32","scale":"linear","includeZero":true,"alias":"heap free"}}"#
        );
        let mut fresh = state_of(
            "100,Core_0,0,T,A,0,resume,\n150,Core_0,0,STI,tag0_event,0,sample,1\n\
             300,Core_0,0,STI,tag1_event,0,sample,7\n",
        );
        let legacy = JsonValue::parse(
            r#"{"tag1_event":"log2-uint32","gone":{"format":"float32"},"tag0_event":5}"#,
        )
        .unwrap();
        fresh.apply_tag_prefs_json(&saved);
        fresh.apply_tag_prefs_json(&legacy);
        let f0 = sti(&fresh, "tag0_event");
        let f1 = sti(&fresh, "tag1_event");
        assert_eq!(fresh.tag_prefs[f0], s.tag_prefs[t0]);
        assert_eq!(fresh.sti_name(f0), "heap free");
        assert_eq!(fresh.tag_prefs[f1].scale, TagScale::Log2);
        assert_eq!(fresh.tag_prefs[f1].format, TagFormat::Uint32);
        // Step/linear comes from the settings.
        fresh.wave_style = LineStyle::Step;
        let rows = fresh.rows();
        assert_eq!(
            fresh.overlays(&rows, Vec::new()).wave_style,
            LineStyle::Step
        );
    }

    fn click(s: &mut State, x: f64, y: f64, shift: bool) {
        s.press(x, y, Button::Left, false);
        s.release(x, y, Button::Left, shift);
    }

    fn key(k: Key) -> String {
        char::from(k).to_string()
    }

    #[test]
    fn clicks_place_remove_and_snap_cursors() {
        let mut s = state();
        click(&mut s, 850.0, 30.0, false);
        assert_eq!(s.cursors, [850.0]);
        click(&mut s, 855.0, 30.0, false); // within 8 px: removes it
        assert!(s.cursors.is_empty());
        click(&mut s, 406.0, 30.0, true); // Shift: snap to A's end (6 px away)
        assert_eq!(s.cursors, [400.0]);
        click(&mut s, 500.0, 30.0, true); // nothing within 8 px: no snap
        assert_eq!(s.cursors, [400.0, 500.0]);
    }

    #[test]
    fn a_click_on_a_slice_toggles_its_lock_highlight() {
        let mut s = state();
        click(&mut s, 650.0, 30.0, false);
        let lock = Lock {
            color: 1,
            start: 600,
            end: 700,
        };
        assert_eq!(s.lock, Some(lock));
        assert!(s.cursors.is_empty(), "a slice click places no cursor");
        let rows = s.rows();
        let o = s.overlays(&rows, Vec::new());
        assert_eq!(o.focus_color, Some(1));
        assert_eq!(
            o.locked,
            Some(LockedSpan {
                row: 1,
                start: 600,
                end: 700
            })
        );
        click(&mut s, 650.0, 30.0, false);
        assert_eq!(s.lock, None);
    }

    #[test]
    fn dragging_a_cursor_moves_it_and_snaps_with_shift() {
        let mut s = state();
        s.cursors = vec![300.0, 850.0];
        s.press(853.0, 30.0, Button::Left, false);
        s.pointer_move(120.0, 30.0, false);
        assert_eq!(s.cursors, [300.0, 120.0], "order kept while dragging");
        s.pointer_move(598.0, 30.0, true);
        assert_eq!(s.cursors[1], 600.0, "Shift snaps to B's start");
        s.release(598.0, 30.0, Button::Left, true);
        assert_eq!(s.cursors, [300.0, 600.0]);
        // A press on a cursor that never moves removes it.
        click(&mut s, 301.0, 30.0, false);
        assert_eq!(s.cursors, [600.0]);
    }

    #[test]
    fn double_click_zooms_to_a_slice_and_again_restores() {
        let mut s = state();
        s.fit();
        // Slint order: press, release, press, double-click, release.
        let x = s.vp.x_of(650.0, 1000);
        click(&mut s, x, 30.0, false);
        s.press(x, 30.0, Button::Left, false);
        s.double_click(x, 30.0);
        s.release(x, 30.0, Button::Left, false);
        assert_eq!(
            (s.vp.t0, s.vp.t1),
            (580.0, 700.0),
            "padded span stays in the trace"
        );
        assert!(s.lock.is_some(), "the second click was swallowed");
        let x = s.vp.x_of(650.0, 1000);
        click(&mut s, x, 30.0, false);
        s.press(x, 30.0, Button::Left, false);
        s.double_click(x, 30.0);
        s.release(x, 30.0, Button::Left, false);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 700.0));
    }

    #[test]
    fn a_double_click_on_empty_space_leaves_no_cursor() {
        let mut s = state();
        click(&mut s, 950.0, 30.0, false);
        s.press(950.0, 30.0, Button::Left, false);
        s.double_click(950.0, 30.0);
        s.release(950.0, 30.0, Button::Left, false);
        assert!(s.cursors.is_empty());
        assert_eq!((s.vp.t0, s.vp.t1), (0.0, 1000.0));
    }

    #[test]
    fn drags_pan_measure_and_zoom_to_a_band() {
        let mut s = state();
        s.show_range(200.0, 450.0);
        // Left drag past the threshold pans (no cursor on release).
        s.press(500.0, 5.0, Button::Left, false);
        s.pointer_move(503.0, 5.0, false);
        assert_eq!(s.vp.t0, 200.0, "under the drag threshold");
        s.pointer_move(520.0, 5.0, false);
        s.release(520.0, 5.0, Button::Left, false);
        assert_eq!((s.vp.t0, s.vp.t1), (195.0, 445.0));
        assert!(s.cursors.is_empty());
        // Ctrl + drag measures only while held.
        s.press(100.0, 5.0, Button::Left, true);
        s.pointer_move(300.0, 5.0, false);
        let rows = s.rows();
        assert_eq!(s.overlays(&rows, Vec::new()).measure, Some((220.0, 270.0)));
        s.release(300.0, 5.0, Button::Left, false);
        let rows = s.rows();
        assert_eq!(s.overlays(&rows, Vec::new()).measure, None);
        assert!(s.cursors.is_empty() && s.lock.is_none());
        // Middle drag zooms to the band.
        s.press(100.0, 5.0, Button::Middle, false);
        s.pointer_move(300.0, 5.0, false);
        let rows = s.rows();
        assert!(s.overlays(&rows, Vec::new()).zoom_band.is_some());
        s.release(300.0, 5.0, Button::Middle, false);
        assert_eq!((s.vp.t0, s.vp.t1), (220.0, 270.0));
    }

    #[test]
    fn marks_toggle_at_the_focus_time_and_clear_by_kind() {
        let mut s = state();
        // No hover, no cursor: the view center.
        s.key("b", false, false);
        assert_eq!(s.marks.len(), 1);
        assert_eq!((s.marks[0].kind, s.marks[0].t), (MarkKind::Bookmark, 500));
        // Hover wins over cursors; annotations are separate from bookmarks.
        s.cursors = vec![300.0];
        s.hover = Some((504.0, 30.0));
        s.key("a", false, false);
        assert_eq!(s.marks.len(), 2, "an annotation next to a bookmark");
        s.key("b", false, true); // Ctrl+B within 8 px: removes the bookmark
        assert_eq!(s.marks.len(), 1);
        assert_eq!(s.marks[0].kind, MarkKind::Annotation);
        s.hover = None;
        s.key("b", true, true); // Ctrl+Shift+B: annotation at the first cursor
        assert_eq!(s.marks[0].t, 300);
        s.key("a", true, false); // Shift+A clears annotations only
        assert!(s.marks.is_empty());
        // Marks stay inside the trace (100–700).
        s.hover = Some((50.0, 30.0));
        s.key("b", false, false);
        assert_eq!(s.marks[0].t, 100);
    }

    #[test]
    fn context_menu_actions_use_the_clicked_time_and_share_undo() {
        let mut s = state();
        assert_eq!(s.place_cursor(250.0, false), Some(250.0));
        assert_eq!(s.place_cursor(750.0, false), Some(750.0));
        s.remove_nearest_cursor(700.0);
        assert_eq!(s.cursors, [250.0]);

        s.add_mark_at(600.0, MarkKind::Bookmark);
        s.add_mark_at(600.0, MarkKind::Annotation);
        assert_eq!(s.marks.len(), 2, "explicit actions do not toggle");
        assert!(s.marks.iter().all(|m| m.t == 600));

        s.clear_all_marks();
        assert!(s.cursors.is_empty() && s.marks.is_empty());
        s.undo();
        assert_eq!(s.cursors, [250.0]);
        assert_eq!(s.marks.len(), 2, "clear-all is one undo step");

        s.clear_cursors();
        assert!(s.cursors.is_empty());
        assert_eq!(s.marks.len(), 2);
    }

    #[test]
    fn dragging_a_mark_moves_it_and_a_still_press_changes_nothing() {
        let mut s = state();
        s.key("b", false, false); // bookmark at 500
        s.press(503.0, 30.0, Button::Left, false);
        s.pointer_move(620.0, 30.0, false);
        s.release(620.0, 30.0, Button::Left, false);
        assert_eq!(s.marks[0].t, 620);
        assert!(s.cursors.is_empty() && s.lock.is_none());
        let undo_depth = s.undo.len();
        click(&mut s, 620.0, 30.0, false);
        assert_eq!(s.marks[0].t, 620);
        assert_eq!(s.undo.len(), undo_depth, "no empty undo step");
        s.undo();
        assert_eq!(s.marks[0].t, 500, "the drag is one undo step");
    }

    #[test]
    fn undo_and_redo_cover_cursors_and_marks() {
        let mut s = state();
        click(&mut s, 850.0, 30.0, false); // cursor
        s.key("b", false, false); // bookmark (first cursor: 850)
        s.key("c", true, false); // Shift+C clears cursors
        assert!(s.cursors.is_empty() && s.marks.len() == 1);
        s.key("z", false, true);
        assert_eq!(s.cursors, [850.0]);
        s.key("\u{1a}", false, true); // Ctrl+Z as a control character
        assert!(s.marks.is_empty() && s.cursors == [850.0]);
        s.key("y", false, true);
        assert_eq!(s.marks.len(), 1);
        s.key("z", true, true); // Ctrl+Shift+Z redoes too
        assert!(s.cursors.is_empty());
        // A new change drops the redo history.
        s.undo();
        click(&mut s, 900.0, 30.0, false);
        s.redo();
        assert_eq!(s.cursors, [850.0, 900.0]);
        // A double-click's rolled-back cursor leaves no undo step.
        let depth = s.undo.len();
        click(&mut s, 950.0, 30.0, false);
        s.press(950.0, 30.0, Button::Left, false);
        s.double_click(950.0, 30.0);
        s.release(950.0, 30.0, Button::Left, false);
        assert_eq!(s.undo.len(), depth);
        assert_eq!(s.cursors, [850.0, 900.0]);
    }

    #[test]
    fn undo_history_is_capped() {
        let mut s = state();
        for _ in 0..(UNDO_DEPTH + 10) {
            s.key("b", false, false);
        }
        assert_eq!(s.undo.len(), UNDO_DEPTH);
    }

    #[test]
    fn tab_cycles_tasks_in_time_order_and_scrolls_them_into_view() {
        let mut s = state();
        let tab = key(Key::Tab);
        s.key(&tab, false, false);
        assert_eq!(
            s.lock.map(|l| (l.color, l.start)),
            Some((0, 100)),
            "first stop: A"
        );
        s.key(&tab, false, false);
        assert_eq!(s.lock.map(|l| (l.color, l.start)), Some((1, 600)), "then B");
        s.key(&tab, false, false);
        assert_eq!(s.lock.map(|l| l.color), Some(0), "wraps to A");
        s.key(&key(Key::Backtab), false, false);
        assert_eq!(s.lock.map(|l| l.color), Some(1));
        // A first stop anchors on a cursor in view.
        s.lock = None;
        s.cursors = vec![500.0];
        s.key(&tab, false, false);
        assert_eq!(s.lock.map(|l| l.start), Some(600));
        // An off-screen slice is centered.
        s.lock = None;
        s.cursors.clear();
        s.vp.t0 = 200.0;
        s.vp.t1 = 300.0;
        s.key(&tab, false, false);
        assert_eq!(s.lock.map(|l| l.start), Some(600));
        assert_eq!((s.vp.t0, s.vp.t1), (550.0, 650.0));
    }

    #[test]
    fn centering_never_scrolls_past_the_trace_ends() {
        let mut s = state();
        s.vp.t0 = 100.0;
        s.vp.t1 = 700.0; // the whole trace
        s.center_on(150.0);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 700.0));
    }

    #[test]
    fn the_dock_switches_tabs_and_computes_data_lazily() {
        let mut s = state();
        assert_eq!(s.dock, Dock::Closed);
        s.toggle_dock(Dock::Findings);
        assert_eq!(s.dock, Dock::Findings);
        assert!(
            !s.findings().is_empty(),
            "findings are computed on first show"
        );
        assert!(s.stats_panel.sections.is_empty(), "statistics are not");
        s.toggle_dock(Dock::Statistics);
        assert!(s.stats_panel.visible && !s.stats_panel.sections.is_empty());
        s.toggle_dock(Dock::Statistics);
        assert_eq!((s.dock, s.stats_panel.visible), (Dock::Closed, false));
    }

    #[test]
    fn marks_can_be_selected_edited_exported_and_deleted() {
        let mut s = state();
        s.cursors = vec![150.0];
        s.toggle_mark_at_focus(MarkKind::Bookmark);
        s.cursors = vec![650.0];
        s.toggle_mark_at_focus(MarkKind::Annotation);
        assert_eq!(s.marks.len(), 2);
        s.mark_go(1);
        assert_eq!(s.marks_selected, Some(s.marks[1].id));
        s.mark_set_text("why \"here\"");
        s.mark_set_text("why \"here\"?");
        assert_eq!(s.marks[1].text, "why \"here\"?");
        // Consecutive edits of one mark are a single undo step.
        s.undo();
        assert_eq!(s.marks[1].text, "");
        s.mark_set_text("note");
        let csv = s.marks_csv();
        assert!(csv.starts_with("id,kind,time,relative,label\n"));
        assert!(csv.contains("annotation,650,550,\"note\""), "{csv}");
        s.mark_delete(1);
        assert_eq!((s.marks.len(), s.marks_selected), (1, None));
    }

    #[test]
    fn the_minimap_shows_the_window_and_jumps_by_fraction() {
        let mut s = state();
        s.fit();
        let (lo, hi, cursors) = s.minimap().unwrap();
        assert!(lo <= 0.001 && hi >= 0.999 && cursors.is_empty());
        s.vp.t0 = 100.0;
        s.vp.t1 = 200.0;
        s.minimap_jump(0.5);
        let (lo, hi, _) = s.minimap().unwrap();
        assert!(((lo + hi) / 2.0 - 0.5).abs() < 0.01, "centered: {lo}..{hi}");
        assert!((hi - lo - 100.0 / 600.0).abs() < 0.01, "zoom is kept");
        s.minimap_jump(5.0); // clamped to the trace
        assert!(s.minimap().unwrap().1 <= 1.0);
    }

    #[test]
    fn scoping_the_analysis_recomputes_statistics_and_reopening_resets_it() {
        use btf_core::trace::Scope;
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        let whole = s.stats_panel.sections.len();
        assert!(whole > 0 && s.analysis_scope().is_none());
        let scope = Scope::Range { lo: 100, hi: 400 };
        let scoped = Arc::new(Trace::from_text_scoped(
            "100,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n\
             600,Core_0,0,T,B,0,resume,\n700,Core_0,0,T,B,0,preempt,\n",
            scope,
        ));
        assert_eq!(scoped.segments.len(), 1, "B is outside the window");
        assert_eq!(s.scope_banner().1, "Full trace");
        assert!(s.scope_banner().2.contains("place 2+ cursors"));
        assert_eq!(s.analysis_context(false), "Scope: Full Trace");
        s.cursors = vec![400.0, 100.0];
        assert_eq!(
            s.analysis_context(false),
            "Scope: Full Trace · Not limited to cursors"
        );
        s.stats_panel.toggle_expanded(1);
        let scoped_sections = all_sections(&scoped).len();
        s.set_analysis(Some((scope, scoped)));
        assert_eq!(s.analysis_scope(), Some(scope));
        let context = s.analysis_context(true);
        let name = s.doc.as_ref().unwrap().name.clone();
        assert!(
            context.starts_with(&format!("{name} · Scope: C1–C2 · ")),
            "{context}"
        );
        assert!(s.stats_panel.is_expanded(1), "cards keep their state");
        let (scoped, badge, detail) = s.scope_banner();
        assert!(scoped && badge == "Cursor range", "{badge}");
        assert!(detail.starts_with("C1–C2: "), "{detail}");
        // Moving a cursor afterwards leaves a plain window.
        s.cursors[0] = 500.0;
        assert!(s.scope_banner().2.starts_with("Window: "));
        assert!(whole > 0 && scoped_sections > 0);
        assert_eq!(
            s.stats_panel.sections.len(),
            scoped_sections,
            "recomputed, not emptied"
        );
        s.set_analysis(None);
        assert!(s.analysis_scope().is_none() && s.stats_panel.computed);
        // A new document drops the window.
        s.set_analysis(Some((scope, s.doc.as_ref().unwrap().trace.clone())));
        let doc = s.doc.take().unwrap();
        s.open(doc);
        assert!(s.analysis_scope().is_none());
    }

    #[test]
    fn a_finding_becomes_an_investigation_observation_with_stable_refs() {
        let mut s = state();
        s.toggle_dock(Dock::Findings);
        let rule = s.findings()[0].rule_id.to_string();
        s.investigate_finding(0);
        assert_eq!(s.dock, Dock::Investigation);
        let inv = s.investigation.as_ref().unwrap();
        assert!(
            inv.trace_identity.hash.len() == 16,
            "fingerprinted to this trace"
        );
        let b = &inv.bookmarks[0];
        assert_eq!(b.btype, BookmarkType::Observation);
        assert_eq!(b.refs[0].rule_id.as_deref(), Some(rule.as_str()));
        // The card follows the finding's own quality and is BTFViewer-authored.
        let card = b
            .evidence
            .as_ref()
            .expect("a finding observation carries a card");
        assert_eq!(card.source, Source::Findings);
        assert_eq!(card.author, btf_analysis::investigation::Author::Btfviewer);
        let want = match s.findings()[0].quality {
            btf_analysis::EvidenceQuality::Measured => EvidenceKind::Measured,
            btf_analysis::EvidenceQuality::Derived => EvidenceKind::Derived,
            btf_analysis::EvidenceQuality::Heuristic => EvidenceKind::Heuristic,
            btf_analysis::EvidenceQuality::Configured => EvidenceKind::Unclassified,
        };
        assert_eq!(
            card.kind, want,
            "the card is never stronger than the finding's own quality"
        );
        // A first finding seeds the hypothesis and verification stubs.
        assert!(inv
            .bookmarks
            .iter()
            .any(|x| x.btype == BookmarkType::Hypothesis));
        // Investigating the same finding again adds nothing.
        let n = s.investigation.as_ref().unwrap().bookmarks.len();
        s.investigate_finding(0);
        assert_eq!(s.investigation.as_ref().unwrap().bookmarks.len(), n);
        // The tab shows all six sections, headers first.
        let rows = s.investigation_rows();
        let headers: Vec<_> = rows
            .iter()
            .filter(|r| r.header)
            .map(|r| r.title.as_str())
            .collect();
        assert_eq!(
            headers,
            [
                "Question",
                "Scope",
                "Hypotheses",
                "Evidence",
                "Open checks",
                "Conclusion"
            ]
        );
    }

    #[test]
    fn evidence_added_from_the_ui_carries_honest_provenance() {
        let mut s = state();
        // The cursor window: needs two cursors; a user's note, not a measurement.
        assert!(s.add_range_evidence("window", "").is_none());
        s.cursors = vec![120.0, 380.0];
        let id = s
            .add_range_evidence("Task A ran here", "looks steady")
            .unwrap();
        let b = s.investigation.as_ref().unwrap().bookmark(&id).unwrap();
        let card = b.evidence.as_ref().unwrap();
        assert_eq!(
            (card.source, card.scope),
            (Source::Timeline, Some((120, 380)))
        );
        assert_eq!(
            (card.kind, card.author),
            (
                EvidenceKind::Unclassified,
                btf_analysis::investigation::Author::User
            ),
            "a user's note about a window is not labelled as a measurement"
        );
        assert_eq!(b.refs[0].range, Some((120, 380)));
        // A Statistics row: the card's kind never exceeds the section's quality.
        s.toggle_dock(Dock::Statistics);
        let cpu = s
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "task_cpu")
            .unwrap();
        s.select_section(cpu);
        let id = s.add_stats_evidence(0).unwrap();
        let b = s.investigation.as_ref().unwrap().bookmark(&id).unwrap();
        let card = b.evidence.as_ref().unwrap();
        assert_eq!(
            (card.source, card.kind, &*card.task),
            (Source::Statistics, EvidenceKind::Derived, "A")
        );
        assert!(b.note.contains("CPU:"), "{}", b.note);
        assert!(b
            .refs
            .iter()
            .any(|r| r.metric.as_deref() == Some("CPU by task")));
        // Removing an item drops it from the rows.
        let before = s.investigation_rows().len();
        s.remove_investigation_item(&id);
        assert_eq!(s.investigation_rows().len(), before - 1);

        // A Trace Compare change: measured, about its task, both sides named.
        use btf_analysis::compare::{Change, Kind, Metric, Polarity, Status as Cmp};
        let change = Change {
            metric: Metric {
                id: "task/A/exec_max".into(),
                section: "tasks",
                label: "Execution max".into(),
                kind: Kind::Time,
                polarity: Polarity::LowerIsBetter,
                baseline: Some(100.0),
                candidate: Some(300.0),
            },
            task: Some("A".into()),
            status: Cmp::Regressed,
        };
        s.show_dock(Dock::Statistics);
        let id = s
            .add_compare_evidence(&change, "old.btf", "new.btf")
            .unwrap();
        let b = s.investigation.as_ref().unwrap().bookmark(&id).unwrap();
        let card = b.evidence.as_ref().unwrap();
        assert_eq!(
            (card.source, card.kind, &*card.task),
            (Source::Compare, EvidenceKind::Measured, "A")
        );
        assert!(
            b.note.contains("old.btf") && b.note.contains("Regressed"),
            "{}",
            b.note
        );
        assert!(b
            .refs
            .iter()
            .any(|r| r.metric.as_deref() == Some("task/A/exec_max")));
        assert_eq!(
            s.dock,
            Dock::Statistics,
            "the Compare dialog stays in front"
        );
    }

    #[test]
    fn clicking_evidence_navigates_to_its_range_and_task() {
        let mut s = state();
        s.cursors = vec![600.0, 700.0];
        s.toggle_dock(Dock::Statistics);
        let cpu = s
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "task_cpu")
            .unwrap();
        s.select_section(cpu);
        let id = s.add_range_evidence("B window", "").unwrap();
        s.vp.t0 = 0.0;
        s.vp.t1 = 1000.0;
        s.task_focus = None;
        s.navigate_to_item(&id);
        assert_eq!(
            (s.vp.t0, s.vp.t1),
            (600.0, 700.0),
            "shows exactly the cursor window"
        );
        // An entity reference focuses that task on the timeline.
        let stats_id = s.add_stats_evidence(0).unwrap();
        s.navigate_to_item(&stats_id);
        assert!(s.task_focus.is_some());
    }

    #[test]
    fn conclusion_and_title_edits_update_the_status() {
        let mut s = state();
        s.set_investigation_title("  Why? ");
        assert_eq!(s.investigation.as_ref().unwrap().title, "Why?");
        s.set_investigation_conclusion("Because of B");
        assert_eq!(
            s.investigation.as_ref().unwrap().status,
            Status::ReadyToConclude
        );
        s.set_investigation_conclusion("");
        assert_eq!(s.investigation.as_ref().unwrap().status, Status::Open);
    }

    #[test]
    fn zoom_stops_at_one_to_one_and_fit_with_an_anchored_pointer() {
        let mut s = state();
        s.doc.as_mut().unwrap().time_scale = "ns".into();
        s.px.0 = 400;
        s.scale = 2.0; // 200 logical pixels, so 1:1 spans 400 ns.
        s.fit();

        let width = s.px.0;
        let x = width as f64 / 4.0;
        let anchor = s.vp.time_at(x, width);
        s.zoom(x, 0.01);
        assert_eq!((s.vp.t0, s.vp.t1), (150.0, 550.0));
        assert_eq!(s.vp.time_at(x, width), anchor);
        s.zoom(x, 0.01);
        assert_eq!((s.vp.t0, s.vp.t1), (150.0, 550.0));

        s.pan_time(10_000.0);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 500.0));
        s.pan_time(-10_000.0);
        assert_eq!((s.vp.t0, s.vp.t1), (300.0, 700.0));
        s.zoom(x, 100.0);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 700.0));
        s.zoom_1to1();
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 500.0));

        // A wider viewport can fit the whole trace before reaching 1:1.
        s.px.0 = 1000;
        s.clamp_time_window();
        s.zoom(x, 0.01);
        s.zoom_1to1();
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 700.0));
    }

    #[test]
    fn a_plot_follows_its_task_switches_metric_and_jumps_the_timeline() {
        let mut s = state();
        let mk = s.doc.as_ref().unwrap().trace.tasks[0].clone();
        assert!(!s.open_task_plot("no such task", PlotMetric::Execution));
        assert!(s.open_task_plot(&mk, PlotMetric::Execution));
        let p = s.plot.clone().unwrap();
        assert_eq!((p.color, p.points.as_slice()), (Some(0), &[(100, 300)][..]));
        // Scoping the analysis re-plots over the window: the slice is cut
        // there, so it is no longer an execution sample.
        let scope = btf_core::trace::Scope::Range { lo: 100, hi: 250 };
        let text = "100,Core_0,0,T,A,0,resume,\n400,Core_0,0,T,A,0,preempt,\n";
        s.set_analysis(Some((
            scope,
            Arc::new(Trace::from_text_scoped(text, scope)),
        )));
        assert!(s.plot.as_ref().unwrap().points.is_empty());
        s.set_analysis(None);
        assert_eq!(s.plot.as_ref().unwrap().points, p.points);
        s.set_plot_metric(PlotMetric::InterArrival);
        assert_eq!(
            s.plot.as_ref().unwrap().key.metric,
            PlotMetric::InterArrival
        );
        s.set_plot_metric(PlotMetric::Execution);
        s.vp.t0 = 0.0;
        s.vp.t1 = 1000.0;
        assert_eq!(s.plot_jump(0.5), Some((100, 300)));
        assert_eq!((s.vp.t0, s.vp.t1, s.task_focus), (100.0, 700.0, Some(0)));
        // Away from the only dot: a plain jump, no annotation.
        assert_eq!(
            s.plot_click(0.5, 0.9, 200.0, 100.0),
            Some((100, 300, false))
        );
        assert!(s.marks.is_empty());
        // On it (a lone sample sits top-left): an annotation naming the
        // task and value, added once.
        assert_eq!(
            s.plot_click(0.01, 0.02, 200.0, 100.0),
            Some((100, 300, true))
        );
        assert_eq!(s.marks.len(), 1);
        let m = &s.marks[0];
        assert_eq!((m.kind, m.t), (MarkKind::Annotation, 100));
        assert!(m.text.contains("Execution"), "{}", m.text);
        assert_eq!(
            s.plot_click(0.5, 0.0, 200.0, 100.0),
            Some((100, 300, false))
        );
        assert_eq!(s.marks.len(), 1);
        s.undo();
        assert!(s.marks.is_empty());
        // A new trace in this tab closes the plot.
        let doc = s.doc.take().unwrap();
        s.open(doc);
        assert!(s.plot.is_none());
    }

    #[test]
    fn ctrl_k_and_ctrl_comma_open_the_palette_and_settings() {
        let mut s = state();
        assert!(matches!(s.key("k", false, true), KeyResult::OpenPalette));
        assert!(matches!(s.key(",", false, true), KeyResult::OpenSettings));
        assert!(!matches!(s.key(",", false, false), KeyResult::OpenSettings));
    }

    #[test]
    fn v_and_h_switch_the_layout_and_arrows_follow_the_time_axis() {
        let mut s = state();
        assert!(!s.vertical);
        s.key("v", false, false);
        assert!(s.vertical && s.new_tab_like().vertical);
        let t0 = s.vp.t0;
        s.key(
            &char::from(slint::platform::Key::RightArrow).to_string(),
            false,
            false,
        );
        assert_eq!(s.vp.t0, t0, "Right moves across columns, not time");
        s.key(
            &char::from(slint::platform::Key::DownArrow).to_string(),
            false,
            false,
        );
        assert!(s.vp.t0 > t0, "Down moves later in time");
        s.key("h", false, false);
        assert!(!s.vertical);
    }

    #[test]
    fn incident_markers_are_off_by_default_and_capped_when_on() {
        let mut s = state_of(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             300,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n",
        );
        let off = s.overlays(&s.rows(), Vec::new()).incidents;
        assert!(off.is_empty(), "off by default");
        s.toggle_incident_overlay();
        let times = s.incident_times();
        let migrations: Vec<i64> = s
            .doc
            .as_ref()
            .unwrap()
            .trace
            .migrations
            .iter()
            .map(|m| m.ns)
            .collect();
        assert!(!migrations.is_empty());
        assert!(
            migrations.iter().all(|t| times.contains(t)),
            "migrations are anomalies"
        );
        assert_eq!(s.overlays(&s.rows(), Vec::new()).incidents, times);
        assert!(times.len() <= 120);
    }

    #[test]
    fn a_task_or_core_row_opens_its_migrations_in_scope() {
        let mut s = state_of(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n\
             300,Core_1,0,T,A,0,resume,\n400,Core_1,0,T,A,0,preempt,\n\
             500,Core_0,0,T,A,0,resume,\n600,Core_0,0,T,A,0,preempt,\n",
        );
        let row_y = |s: &State, key: &str| {
            let rows = s.rows();
            let i = rows
                .iter()
                .position(|r| matches!(r, RowRef::Spans(t) if t.key == key))
                .unwrap();
            s.vp.row_y(i, &rows) + 2.0
        };
        let mk = s.doc.as_ref().unwrap().trace.migrations[0]
            .merge_key
            .clone();
        let target = s.target_at(row_y(&s, &mk)).unwrap();
        assert_eq!(target, Target::Task(mk.to_string()));
        assert_eq!(s.target_name(&target), "A");
        assert!(s.open_migrations(&target));
        let v = s.migrations.clone().unwrap();
        assert_eq!(v.rows.len(), 2);
        assert!(
            v.summary.starts_with("2 migrations · 2 cores"),
            "{}",
            v.summary
        );

        s.migration_go(1);
        assert_eq!(s.task_focus, Some(0));
        // Leaves Core_1 at 400, resumes on Core_0 at 500: both in view.
        assert!(
            s.vp.t0 < 400.0 && 500.0 < s.vp.t1,
            "{:?}",
            (s.vp.t0, s.vp.t1)
        );

        let id = s.add_migration_evidence().unwrap();
        let b = s.investigation.as_ref().unwrap().bookmark(&id).unwrap();
        assert_eq!(b.title, "Migrations — A");
        let card = b.evidence.as_ref().unwrap();
        assert_eq!(
            (card.source, card.kind, card.scope),
            (Source::Timeline, EvidenceKind::Measured, None)
        );

        // A core header, and the analysis scope limits what is listed.
        s.mode = ViewMode::Core;
        let core = s.target_at(row_y(&s, "Core_1")).unwrap();
        assert_eq!(core, Target::Core("Core_1".into()));
        let scope = btf_core::trace::Scope::Range { lo: 300, hi: 700 };
        s.set_analysis(Some((scope, s.doc.as_ref().unwrap().trace.clone())));
        s.open_migrations(&core);
        let v = s.migrations.clone().unwrap();
        assert_eq!(v.rows.len(), 1, "the 200 migration is outside the scope");
        assert!(
            v.summary.starts_with("1 migration · 0 in · 1 out"),
            "{}",
            v.summary
        );
    }

    #[test]
    fn core_view_expands_each_core_into_its_task_rows() {
        let mut s = state();
        s.mode = ViewMode::Core;
        // A small trace opens with every core expanded (V1 auto-expand).
        assert_eq!(s.core_expanded, vec![true]);
        // Core_0 runs 400 of the 600-unit span (A 300 + B 100).
        assert_eq!(s.core_util.len(), 1);
        assert!(
            (s.core_util[0] - 400.0 / 6.0).abs() < 1e-6,
            "{:?}",
            s.core_util
        );
        let labels: Vec<String> = s.rows().iter().map(|r| r.label().to_string()).collect();
        assert_eq!(&labels[..3], ["Core_0", "A", "B"]);
        assert_eq!(s.core_of_row(0), Some((0, None)));
        assert_eq!(s.core_of_row(2), Some((0, Some(1))));
        // The sub-row carries only its own task's slices.
        let rows = s.rows();
        let RowRef::Spans(b) = rows[2] else { panic!() };
        assert_eq!(
            (b.spans.len(), b.spans.span_at(650)),
            (1, Some((600, 700, 1)))
        );
        // STI rows start after the sub-rows.
        let first_sti = rows.iter().position(|r| !matches!(r, RowRef::Spans(_)));
        if let Some(i) = first_sti {
            assert_eq!(s.sti_of_row(i), Some(0));
        }
        drop(rows);
        // Tab in Core View brings the task's sub-row into focus/lock.
        assert_eq!(s.core_task_row(0, 1), Some(2));

        s.toggle_core(0);
        let labels: Vec<String> = s.rows().iter().map(|r| r.label().to_string()).collect();
        assert_eq!(labels[0], "Core_0");
        assert_ne!(labels.get(1).map(String::as_str), Some("A"));
        assert_eq!(s.core_of_row(1), None);
        assert_eq!(s.core_task_row(0, 1), Some(0));
    }

    #[test]
    fn stats_cards_move_within_pins_or_the_rest_and_the_layout_is_reapplied() {
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        let p = &mut s.stats_panel;
        let n = p.sections.len();
        assert!(n >= 3 && !p.has_custom_order());
        assert!(!p.move_section(0, true), "already first");
        assert!(p.move_section(0, false));
        let mut want: Vec<usize> = (0..n).collect();
        want.swap(0, 1);
        assert_eq!(p.display_order(), want);
        let (first, second) = (p.sections[1].id, p.sections[0].id);
        assert_eq!(p.layout_ids.1[..2], [first.to_string(), second.to_string()]);
        // A pinned card leads and moves only among the pins.
        p.toggle_pin(2);
        assert_eq!(p.display_order()[0], 2);
        assert!(!p.move_section(2, false), "the only pin");
        // Hidden cards are skipped.
        p.query = p.sections[0].title.to_string();
        assert!(!p.move_section(0, true), "no visible card above");
        p.query.clear();
        // Recomputing (a new scope) re-applies pins and order by id.
        let sections = p.sections.clone();
        p.clear();
        p.sections = sections;
        p.reset_layout();
        assert_eq!(p.display_order()[..3], [2, 1, 0]);
        assert!(p.is_expanded(2), "pinned cards open expanded");
        p.reset_order();
        assert!(!p.has_custom_order());
        assert_eq!(p.layout_ids, (Vec::new(), Vec::new()));
        assert_eq!(p.display_order(), (0..n).collect::<Vec<_>>());
    }

    #[test]
    fn stats_cards_expand_pin_filter_and_jump_like_v1() {
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        let p = &s.stats_panel;
        let n = p.sections.len();
        assert!(p.is_expanded(0) && (1..n).all(|i| !p.is_expanded(i)));
        assert_eq!(p.display_order(), (0..n).collect::<Vec<_>>());
        assert!(p.summary[0].starts_with("Span: ") && p.summary[0].contains("| Tasks: "));
        assert!(p.summary[1].starts_with("Segments: ") && p.summary[1].contains("STI events"));

        let p = &mut s.stats_panel;
        p.set_all_expanded(true);
        assert!((0..n).all(|i| p.is_expanded(i)));
        p.set_all_expanded(false);
        p.toggle_pin(n - 1);
        assert_eq!(p.display_order()[0], n - 1);
        assert!(p.is_expanded(n - 1));
        p.pins.clear();

        p.toggle_group(Group::Overview);
        assert!(!p.card_visible(0));
        p.toggle_group(Group::Overview);
        p.query = "CPU BY".into();
        let shown: Vec<_> = (0..n).filter(|&i| p.card_visible(i)).collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(p.sections[shown[0]].id, "task_cpu");
        assert_eq!(p.filtered(), Some((1, n)));
        p.toggle_group(p.sections[0].group);
        p.clear_filter();
        assert_eq!((p.filtered(), p.query.as_str()), (None, ""));

        let symptoms = p.symptoms();
        assert_eq!(symptoms[0], ("Unknown issue", None));
        let b = symptoms
            .iter()
            .rev()
            .find_map(|&(_, sec)| sec)
            .expect("a symptom with a section");
        p.toggle_group(p.sections[b].group);
        p.jump_to(b);
        assert_eq!((p.display_order()[0], p.selected), (b, b));
        assert!(p.is_expanded(b) && p.card_visible(b));
    }

    #[test]
    fn the_panel_walks_cards_rows_and_marks_from_the_keyboard() {
        use slint::platform::Key;
        let k = |k: Key| char::from(k).to_string();
        let mut s = state();
        assert_eq!(s.key(&k(Key::F6), false, false), KeyResult::FocusPanel);
        s.toggle_dock(Dock::Statistics);
        let n = s.stats_panel.sections.len();
        s.stats_panel.set_all_expanded(false);
        let first = s.stats_panel.display_order()[0];
        s.stats_panel.selected = first;

        // Collapsed cards: Down steps header to header.
        let second = s.stats_panel.display_order()[1];
        let out = s.panel_key(&k(Key::DownArrow), None);
        assert_eq!(
            out,
            PanelKey::Stats {
                row: None,
                cards: false,
                plot: false
            }
        );
        assert_eq!(s.stats_panel.selected, second);
        assert_eq!(
            s.panel_key(&k(Key::UpArrow), None),
            PanelKey::Stats {
                row: None,
                cards: false,
                plot: false
            }
        );
        assert_eq!(s.stats_panel.selected, first);

        // Right opens the card, Down enters its rows and highlights the
        // row's target, Left goes back to the header, Left again closes it.
        let out = s.panel_key(&k(Key::RightArrow), None);
        assert_eq!(
            out,
            PanelKey::Stats {
                row: None,
                cards: true,
                plot: false
            }
        );
        assert!(s.stats_panel.is_expanded(first));
        assert!(!s.stats_panel.sections[first].rows.is_empty());
        let out = s.panel_key(&k(Key::DownArrow), None);
        assert_eq!(
            out,
            PanelKey::Stats {
                row: Some(0),
                cards: false,
                plot: false
            }
        );
        assert_eq!(s.stats_panel.selected, first);
        let out = s.panel_key(&k(Key::LeftArrow), Some(0));
        assert_eq!(
            out,
            PanelKey::Stats {
                row: None,
                cards: false,
                plot: false
            }
        );
        s.panel_key(&k(Key::LeftArrow), None);
        assert!(!s.stats_panel.is_expanded(first));

        // Enter toggles a header; End lands on the last visible card.
        s.panel_key(&k(Key::Return), None);
        assert!(s.stats_panel.is_expanded(first));
        s.panel_key(&k(Key::Return), None);
        s.panel_key(&k(Key::End), None);
        assert_eq!(
            s.stats_panel.selected,
            *s.stats_panel.display_order().last().unwrap()
        );
        assert_eq!(s.stats_panel.display_order().len(), n);

        // Enter on a row with samples opens its plot.
        let sec = (0..n)
            .find(|&i| {
                s.stats_panel.sections[i]
                    .rows
                    .iter()
                    .any(|r| r.plot.is_some())
            })
            .expect("a plottable section");
        s.stats_panel.selected = sec;
        let r = s
            .stats_panel
            .order()
            .iter()
            .position(|&r| s.stats_panel.sections[sec].rows[r].plot.is_some())
            .unwrap();
        s.stats_panel.toggle_expanded(sec);
        let out = s.panel_key(&k(Key::Return), Some(r));
        assert_eq!(
            out,
            PanelKey::Stats {
                row: Some(r),
                cards: false,
                plot: true
            }
        );
        assert!(s.plot.is_some());

        assert_eq!(s.panel_key("\u{1b}", None), PanelKey::Leave);
        assert_eq!(s.panel_key("x", None), PanelKey::Ignored);

        // Marks: Down selects the first, Delete removes it and selects the next.
        s.show_dock(Dock::Marks);
        for x in [100.0, 200.0, 300.0] {
            s.add_mark_at(x, MarkKind::Bookmark);
        }
        assert_eq!(s.panel_key(&k(Key::DownArrow), None), PanelKey::Marks);
        let id0 = s.marks[0].id;
        assert_eq!(s.marks_selected, Some(id0));
        s.panel_key(&k(Key::End), None);
        assert_eq!(s.marks_selected, Some(s.marks[2].id));
        s.panel_key(&k(Key::Delete), None);
        assert_eq!(s.marks.len(), 2);
        assert_eq!(s.marks_selected, Some(s.marks[1].id));
    }

    #[test]
    fn background_statistics_drop_stale_results_and_land_pending_inspects() {
        let mut s = state();
        s.background_stats = true;
        assert!(s.stats_job().is_none(), "nothing to compute while hidden");
        s.toggle_dock(Dock::Statistics);
        assert!(!s.stats_panel.computed, "not computed on the UI thread");
        let (job, trace) = s.stats_job().expect("a job");
        assert!(
            s.stats_panel.busy() && s.stats_job().is_none(),
            "one at a time"
        );

        // A rescope while running discards the old result.
        let scope = btf_core::trace::Scope::Range { lo: 100, hi: 250 };
        let full = s.doc.as_ref().unwrap().trace.clone();
        s.set_analysis(Some((scope, full)));
        assert!(!s.install_stats(job, State::compute_stats(&trace)));
        assert!(!s.stats_panel.computed);

        let (job, trace) = s.stats_job().expect("a fresh job");
        s.inspect_section("exec_slice");
        assert!(s.install_stats(job, State::compute_stats(&trace)));
        assert!(s.stats_panel.computed && !s.stats_panel.busy());
        assert!(s.stats_panel.pending_inspect.is_none());
        assert!(s.stats_job().is_none(), "already computed");
    }

    #[test]
    fn percentile_cells_jump_to_the_sample_they_name() {
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        let (sec, col) = s
            .stats_panel
            .sections
            .iter()
            .enumerate()
            .find_map(|(i, x)| {
                let c = x.columns.iter().position(|c| c.percentile == Some(0.95))?;
                x.rows.iter().any(|r| r.plot.is_some()).then_some((i, c))
            })
            .expect("a section with a p95 column");
        s.select_section(sec);
        let cell = s.stats_panel.sections[sec].rows[s.stats_panel.order()[0]].cells[col].sort;
        s.show_range(250.0, 350.0);
        let (key, title, t, v) = s.stats_cell_clicked(0, col).expect("jump");
        assert_eq!((title.as_str(), Some(v as f64)), ("p95", cell));
        let mid = (s.vp.t0 + s.vp.t1) / 2.0;
        let expected = (t as f64).clamp(s.time_min() + 50.0, s.time_max() - 50.0);
        assert_eq!(mid, expected);
        if key.metric.targets_task() {
            assert!(s.task_focus.is_some());
        }
        // The name column is not a link.
        assert!(s.stats_cell_clicked(0, 0).is_none());
    }

    #[test]
    fn stats_rows_focus_the_timeline_and_sort_by_raw_values() {
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        assert!(s.stats_panel.visible && !s.stats_panel.sections.is_empty());
        assert_eq!(s.stats_panel.sections[0].group, Group::Overview);
        let cpu = s
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "task_cpu")
            .unwrap();
        s.select_section(cpu);
        // Default order = the section's own (CPU descending): A (300) first.
        s.stats_row_clicked(0);
        assert_eq!(s.task_focus, Some(0), "task A");
        assert_eq!(s.focus_row, Some(0));
        let rows = s.rows();
        let o = s.overlays(&rows, Vec::new());
        assert_eq!((o.focus_color, o.highlight_row), (Some(0), Some(0)));
        // Sorting the Active column ascending puts B (100) first.
        s.stats_panel.set_sort(cpu, 1, false);
        s.stats_row_clicked(0);
        assert_eq!((s.task_focus, s.focus_row), (Some(1), Some(1)));
        // Sorts are per section and survive reselection.
        s.select_section(0);
        s.select_section(cpu);
        assert_eq!(s.stats_panel.sort_of(cpu), Some((1, false)));
        // A core row switches to Core View.
        let cores = s
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "core_utilization")
            .unwrap();
        s.select_section(cores);
        s.stats_row_clicked(0);
        assert_eq!(
            (s.mode, s.focus_row, s.task_focus),
            (ViewMode::Core, Some(0), None)
        );
        s.key("\u{1b}", false, false);
        assert_eq!((s.focus_row, s.task_focus), (None, None));
    }

    #[test]
    fn find_steps_through_hits_and_wraps() {
        let mut s = state();
        s.set_find("b", FindMode::Contains); // task B: segment start 600
        assert_eq!(s.find.hits, [600]);
        assert_eq!(s.find.status(), "1 / 1");
        s.set_find("zzz", FindMode::Contains);
        assert!(s.find.status().starts_with("No matches for"));
        s.set_find("[", FindMode::Regex);
        assert_eq!(s.find.status(), "Regex error");
        s.set_find("^[ab] ", FindMode::Regex); // searched over "key raw display"
        assert_eq!(s.find.hits, [100, 600]);
        // First F3 seeds from the view center (500): the next hit is 600.
        s.show_range(450.0, 550.0);
        s.key(&key(Key::F3), false, false);
        assert_eq!(s.find.current, Some(1));
        assert_eq!((s.vp.t0 + s.vp.t1) / 2.0, 600.0);
        s.key(&key(Key::F3), false, false);
        assert_eq!(s.find.current, Some(0), "wraps");
        s.key(&key(Key::F3), true, false);
        assert_eq!(s.find.current, Some(1), "Shift+F3 steps back");
    }

    #[test]
    fn keys_step_time_and_jump_between_slice_starts() {
        let mut s = state();
        s.show_range(100.0, 300.0);
        assert_eq!(
            s.key(&key(Key::RightArrow), false, false),
            KeyResult::Redraw
        );
        assert_eq!((s.vp.t0, s.vp.t1), (140.0, 340.0), "20% of the view");
        s.key(&key(Key::RightArrow), true, false);
        assert_eq!(
            (s.vp.t0, s.vp.t1),
            (500.0, 700.0),
            "B's start, kept inside the trace"
        );
        s.key(&key(Key::LeftArrow), true, false);
        assert_eq!(
            (s.vp.t0, s.vp.t1),
            (100.0, 300.0),
            "A's start, clamped at trace start"
        );
        s.key(&key(Key::End), false, true);
        assert_eq!((s.vp.t0, s.vp.t1), (500.0, 700.0));
        s.key(&key(Key::Home), false, true);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 300.0));
        s.key("0", false, true);
        assert_eq!((s.vp.t0, s.vp.t1), (100.0, 700.0), "Ctrl+0 fits");
        assert_eq!(s.key("d", false, false), KeyResult::ToggleTheme);
        assert_eq!(s.key("q", false, false), KeyResult::Ignored);
        s.lock = Some(Lock {
            color: 0,
            start: 100,
            end: 400,
        });
        s.key("\u{1b}", false, false);
        assert_eq!(s.lock, None, "Esc clears the lock highlight");
    }
}
