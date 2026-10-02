//! Custom timeline renderer — the Slint decision gate (TODO §13).
//!
//! Rasterizes the visible part of a timeline into an RGBA pixel buffer
//! that the UI shows as a single image, so there is no Slint element per
//! segment. It has no Slint dependency: the CLI `snapshot` command, the
//! GUI, and the benchmarks share it.
//!
//! Per frame, each visible row costs O(pixels + drawn items):
//! - span rows find their raw spans with a binary search
//!   ([`btf_core::index::RowSpans::visible`]); if more than
//!   [`RAW_SPANS_PER_PX`] × width are visible, the row's LOD level whose
//!   groups are about a pixel wide is drawn instead
//!   ([`btf_core::lod::RowLod::pick`]), so a full zoom-out of millions of
//!   segments draws on the order of the pixel width;
//! - span time is accumulated into per-pixel coverage (so sub-pixel slices
//!   stay visible as partial coverage instead of vanishing), and each pixel
//!   takes the color that covered most of it;
//! - instants (STI events, migration markers) are walked linearly when few
//!   are visible, otherwise counted per pixel by binary search —
//!   O(min(visible, width · log n));
//! - expanded tag rows draw a waveform: each pixel column's value envelope
//!   is one O(log n) query on the chart's min/max pyramid
//!   ([`btf_core::index::TagChart::envelope`]);
//! - the CPU-load strip sums the core rows' coverage (O(cores × width));
//! - scratch buffers live in [`Renderer`] and are reused, so steady-state
//!   frames allocate nothing but the grid-position list.

use btf_core::index::{
    InstantRow, Instants, IntervalRow, LineStyle, TagChart, TimelineIndex, TimelineRow,
};

/// Above this many visible raw spans per pixel of width, draw LOD groups.
pub const RAW_SPANS_PER_PX: usize = 3;

/// Height of an expanded tag waveform row, in row heights (V1: 80 px
/// waveform vs 20 px rows).
pub const WAVE_ROW_UNITS: u32 = 4;

/// Which set of rows to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Task,
    Core,
}

impl ViewMode {
    /// The rows to draw, top to bottom: span rows, then STI channel rows
    /// when `show_sti` (V1's `I` toggle). An STI row whose entry in
    /// `charts` (indexed like `index.sti_rows`) is set is drawn as an
    /// expanded tag waveform.
    pub fn rows<'a>(
        &self,
        index: &'a TimelineIndex,
        show_sti: bool,
        charts: &'a [Option<TagChart>],
    ) -> Rows<'a> {
        self.rows_expanded(index, show_sti, charts, &[])
    }

    /// [`Self::rows`] where Core View follows each core's header row with
    /// its task sub-rows when `core_expanded[core]` (V1 `_core_expanded`).
    pub fn rows_expanded<'a>(
        &self,
        index: &'a TimelineIndex,
        show_sti: bool,
        charts: &'a [Option<TagChart>],
        core_expanded: &[bool],
    ) -> Rows<'a> {
        let mut rows: Vec<RowRef> = match self {
            ViewMode::Task => index.task_rows.iter().map(RowRef::Spans).collect(),
            ViewMode::Core => {
                let mut v = Vec::new();
                for (k, core) in index.core_rows.iter().enumerate() {
                    v.push(RowRef::Spans(core));
                    if core_expanded.get(k).copied().unwrap_or(false) {
                        if let Some(subs) = index.core_task_rows.get(k) {
                            v.extend(subs.iter().map(RowRef::Spans));
                        }
                    }
                }
                v
            }
        };
        if show_sti {
            rows.extend(index.sti_rows.iter().enumerate().map(|(i, row)| {
                match charts.get(i).and_then(Option::as_ref) {
                    Some(chart) => RowRef::Wave(row, chart),
                    None => RowRef::Instants(row),
                }
            }));
            // V1 shows interval rows with the STI rows (`I` hides both).
            rows.extend(index.interval_rows.iter().map(RowRef::Interval));
        }
        Rows::new(rows)
    }
}

/// V1 `_AUTO_EXPAND_CORES_MAX`: traces with at most this many cores open
/// with every core expanded in Core View.
pub const AUTO_EXPAND_CORES_MAX: usize = 8;

/// Initial per-core expanded flags for `index`.
pub fn default_core_expanded(index: &TimelineIndex) -> Vec<bool> {
    vec![index.core_rows.len() <= AUTO_EXPAND_CORES_MAX; index.core_rows.len()]
}

/// Core View: the row index of core `k`'s header row.
pub fn core_header_row(index: &TimelineIndex, expanded: &[bool], k: usize) -> usize {
    (0..k.min(index.core_rows.len()))
        .map(|j| 1 + core_sub_rows(index, expanded, j))
        .sum()
}

fn core_sub_rows(index: &TimelineIndex, expanded: &[bool], k: usize) -> usize {
    if expanded.get(k).copied().unwrap_or(false) {
        index.core_task_rows.get(k).map_or(0, Vec::len)
    } else {
        0
    }
}

/// Core View: which core row `row` belongs to, and its task sub-row index
/// (`None` for the core's header row). `None` past the core rows.
pub fn core_of_row(
    index: &TimelineIndex,
    expanded: &[bool],
    row: usize,
) -> Option<(usize, Option<usize>)> {
    let mut top = 0;
    for k in 0..index.core_rows.len() {
        let n = core_sub_rows(index, expanded, k);
        if row == top {
            return Some((k, None));
        }
        if row <= top + n {
            return Some((k, Some(row - top - 1)));
        }
        top += 1 + n;
    }
    None
}

/// The rows of a view with their vertical layout (in row-height units).
#[derive(Debug, Clone, Default)]
pub struct Rows<'a> {
    items: Vec<RowRef<'a>>,
    /// `tops[i]` = units above row `i`; one extra entry holds the total.
    tops: Vec<u32>,
}

impl<'a> Rows<'a> {
    pub fn new(items: Vec<RowRef<'a>>) -> Self {
        let mut tops = Vec::with_capacity(items.len() + 1);
        let mut acc = 0u32;
        tops.push(0);
        for row in &items {
            acc += row.units();
            tops.push(acc);
        }
        Rows { items, tops }
    }

    /// Units above row `i`.
    pub fn top_units(&self, i: usize) -> u32 {
        self.tops[i.min(self.items.len())]
    }

    pub fn total_units(&self) -> u32 {
        *self.tops.last().unwrap_or(&0)
    }

    /// The row covering unit offset `u` (from the top of the first row).
    pub fn at_unit(&self, u: f64) -> Option<usize> {
        if u < 0.0 {
            return None;
        }
        let i = self.tops.partition_point(|&t| t as f64 <= u);
        (i >= 1 && i <= self.items.len()).then(|| i - 1)
    }
}

impl<'a> std::ops::Deref for Rows<'a> {
    type Target = [RowRef<'a>];
    fn deref(&self) -> &[RowRef<'a>] {
        &self.items
    }
}

/// One drawable row.
#[derive(Debug, Clone, Copy)]
pub enum RowRef<'a> {
    Spans(&'a TimelineRow),
    Instants(&'a InstantRow),
    /// An expanded tag channel.
    Wave(&'a InstantRow, &'a TagChart),
    Interval(&'a IntervalRow),
}

impl RowRef<'_> {
    pub fn label(&self) -> &str {
        match self {
            RowRef::Spans(r) => &r.label,
            RowRef::Instants(r) | RowRef::Wave(r, _) => &r.label,
            RowRef::Interval(r) => &r.row.label,
        }
    }

    /// Height in row units.
    pub fn units(&self) -> u32 {
        match self {
            RowRef::Wave(..) => WAVE_ROW_UNITS,
            _ => 1,
        }
    }
}

/// What part of the timeline is on screen. Times are trace units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub t0: f64,
    pub t1: f64,
    /// Vertical scroll in pixels (row 0 starts at `top_px - scroll_px`).
    pub scroll_px: f64,
    pub row_px: u32,
    /// Height of the pinned CPU-load strip above the rows (0 = none).
    pub top_px: u32,
}

impl Viewport {
    /// The whole `[time_min, time_max]` span.
    pub fn fit(index: &TimelineIndex) -> Viewport {
        let (lo, hi) = (index.time_min as f64, index.time_max as f64);
        let hi = if hi > lo { hi } else { lo + 1.0 };
        Viewport {
            t0: lo,
            t1: hi,
            scroll_px: 0.0,
            row_px: 20,
            top_px: 0,
        }
    }

    pub fn units_per_px(&self, width: u32) -> f64 {
        (self.t1 - self.t0) / width.max(1) as f64
    }

    pub fn time_at(&self, x: f64, width: u32) -> f64 {
        self.t0 + x * self.units_per_px(width)
    }

    pub fn x_of(&self, t: f64, width: u32) -> f64 {
        (t - self.t0) / self.units_per_px(width)
    }

    /// Zooms by `factor` (<1 zooms in) keeping the time under `x` fixed.
    /// The span never shrinks below 8 units or grows past 64× `max_span`.
    pub fn zoom_at(&mut self, x: f64, width: u32, factor: f64, max_span: f64) {
        let anchor = self.time_at(x, width);
        let span = ((self.t1 - self.t0) * factor).clamp(8.0, max_span.max(8.0) * 64.0);
        let frac = x / width.max(1) as f64;
        self.t0 = anchor - span * frac;
        self.t1 = self.t0 + span;
    }

    /// Pans by `dx` pixels (positive moves the content right).
    pub fn pan_px(&mut self, dx: f64, width: u32) {
        let dt = dx * self.units_per_px(width);
        self.t0 -= dt;
        self.t1 -= dt;
    }

    /// The row index under canvas pixel `y`, if any (none over the strip).
    pub fn row_at(&self, y: f64, rows: &Rows) -> Option<usize> {
        if y < self.top_px as f64 {
            return None;
        }
        rows.at_unit((y - self.top_px as f64 + self.scroll_px) / self.row_px as f64)
    }

    /// Canvas y of the top of row `i`.
    pub fn row_y(&self, i: usize, rows: &Rows) -> f64 {
        self.top_px as f64 + rows.top_units(i) as f64 * self.row_px as f64 - self.scroll_px
    }

    /// Height of row `i` in pixels.
    pub fn row_height(&self, i: usize, rows: &Rows) -> u32 {
        rows.get(i).map_or(0, |r| r.units() * self.row_px)
    }

    /// Clamps vertical scroll to the content height.
    pub fn clamp_scroll(&mut self, rows: &Rows, height: u32) {
        let content = rows.total_units() as f64 * self.row_px as f64;
        let visible = height.saturating_sub(self.top_px) as f64;
        let max = (content - visible).max(0.0);
        self.scroll_px = self.scroll_px.clamp(0.0, max);
    }
}

/// Colors as `[r, g, b]`.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub background: [u8; 3],
    pub row_alt: [u8; 3],
    pub grid: [u8; 3],
    pub cursor: [u8; 3],
    pub selection: [u8; 3],
    pub system_task: [u8; 3],
    pub marker: [u8; 3],
    pub strip: [u8; 3],
    pub load: [u8; 3],
    /// Tag waveform line and sample dots.
    pub wave: [u8; 3],
    pub wave_dot: [u8; 3],
    /// Outline of the lock-highlighted slice.
    pub outline: [u8; 3],
    /// Bookmark and annotation lines.
    pub bookmark: [u8; 3],
    pub annotation: [u8; 3],
    /// Find hit ticks and the current-hit line.
    pub find: [u8; 3],
}

impl Theme {
    /// Whether this is the dark palette.
    pub fn is_dark(&self) -> bool {
        self.background == Theme::DARK.background
    }

    pub const DARK: Theme = Theme {
        background: [0x1e, 0x21, 0x27],
        row_alt: [0x23, 0x27, 0x2e],
        grid: [0x33, 0x38, 0x42],
        cursor: [0xff, 0x6b, 0x5b],
        selection: [0x3a, 0x4d, 0x6b],
        system_task: [0x5c, 0x63, 0x70],
        marker: [0xff, 0xb8, 0x4d],
        strip: [0x25, 0x29, 0x30],
        load: [0x4c, 0x8b, 0xf5],
        // V1's waveform colors (#5BC8FF line, #80DFFF dots).
        wave: [0x5b, 0xc8, 0xff],
        wave_dot: [0x80, 0xdf, 0xff],
        outline: [0xf2, 0xf4, 0xf8],
        // V1: bookmark #FFD700, annotation #FF8C00.
        bookmark: [0xff, 0xd7, 0x00],
        annotation: [0xff, 0x8c, 0x00],
        find: [0x56, 0xd3, 0x64],
    };

    pub const LIGHT: Theme = Theme {
        background: [0xfb, 0xfb, 0xfc],
        row_alt: [0xf1, 0xf3, 0xf6],
        grid: [0xdc, 0xe0, 0xe6],
        cursor: [0xd9, 0x3a, 0x2b],
        selection: [0xd6, 0xe4, 0xf7],
        system_task: [0xb4, 0xba, 0xc4],
        marker: [0xd9, 0x7a, 0x00],
        strip: [0xf1, 0xf3, 0xf6],
        load: [0x2f, 0x6f, 0xde],
        wave: [0x13, 0x8a, 0xd1],
        wave_dot: [0x0b, 0x6a, 0xa6],
        outline: [0x1f, 0x23, 0x28],
        bookmark: [0xc9, 0xa2, 0x00],
        annotation: [0xe0, 0x6c, 0x00],
        find: [0x1a, 0x8a, 0x2c],
    };
}

/// A distinct, stable color per color id (golden-angle hue walk), muted
/// for IDLE/TICK tasks.
pub fn task_color(id: u32, system: bool, theme: &Theme) -> [u8; 3] {
    if system {
        return theme.system_task;
    }
    let hue = (id as f64 * 137.507_764) % 360.0;
    hsl_to_rgb(hue, 0.62, 0.56)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    ]
}

/// Per-frame counters, for the status bar and the performance gate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub rows_drawn: usize,
    pub raw_spans: usize,
    pub lod_groups: usize,
    pub lod_rows: usize,
}

/// Overlays drawn with the rows.
#[derive(Debug, Clone, Default)]
pub struct Overlays {
    /// Cursor times (trace units).
    pub cursors: Vec<f64>,
    /// A shaded time range (e.g. between two cursors).
    pub selection: Option<(f64, f64)>,
    /// Row to highlight (hover / selection).
    pub highlight_row: Option<usize>,
    /// Vertical grid-line times (trace units) — the caller passes the same
    /// ticks its ruler labels, so the two always line up.
    pub grid: Vec<f64>,
    /// How tag waveforms join samples.
    pub wave_style: LineStyle,
    /// Lock-highlighted task (color id): other tasks' slices are dimmed.
    pub focus_color: Option<u32>,
    /// The lock-highlighted slice, outlined on its row.
    pub locked: Option<LockedSpan>,
    /// Ctrl+drag measurement and middle-drag zoom region (trace units).
    pub measure: Option<(f64, f64)>,
    pub zoom_band: Option<(f64, f64)>,
    /// Bookmarks (solid) and annotations (`true`, dashed), by time.
    pub marks: Vec<(f64, bool)>,
    /// Find hits (sorted; ticks along the top of the canvas) and the hit
    /// last jumped to (a full-height line).
    pub find_hits: Vec<i64>,
    pub find_current: Option<f64>,
    /// Incident markers (finding times and anomalies), dashed purple lines.
    pub incidents: Vec<i64>,
}

/// V1 `_draw_finding_overlays` colour (`#C084FC`, both themes).
const INCIDENT_RGB: [u8; 3] = [0xC0, 0x84, 0xFC];

/// A slice outlined on row `row` (an index into the drawn [`Rows`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockedSpan {
    pub row: usize,
    pub start: i64,
    pub end: i64,
}

impl Overlays {
    /// Grid ticks on round offsets from `origin` (normally the trace start),
    /// at least `min_px` apart.
    pub fn grid_from(origin: f64, vp: &Viewport, width: u32, min_px: f64) -> Vec<f64> {
        nice_ticks(vp.t0 - origin, vp.t1 - origin, width, min_px)
            .into_iter()
            .map(|(t, _)| t + origin)
            .collect()
    }
}

/// Reusable scratch state.
#[derive(Default)]
pub struct Renderer {
    cover: Vec<f32>,
    best: Vec<f32>,
    color: Vec<u32>,
    /// CPU-load accumulation (busy cores per pixel).
    load: Vec<f32>,
    /// Instant counts per pixel.
    counts: Vec<u32>,
    /// Background line (stripe + selection + grid) and composited bar line
    /// for the current row, as RGBA — built once per row, then copied to
    /// each of the row's pixel lines.
    back_line: Vec<u8>,
    bar_line: Vec<u8>,
    /// Colors resolved once per frame (`task_color` is not free).
    palette: Vec<[u8; 3]>,
    /// The last load strip's pixels and the inputs they depend on — hover
    /// and vertical scroll redraw often without changing the time window.
    strip_cache: Vec<u8>,
    strip_key: Option<StripKey>,
}

#[derive(Debug, Clone, PartialEq)]
struct StripKey {
    t0: f64,
    t1: f64,
    width: u32,
    top: usize,
    theme_bg: [u8; 3],
    grid: Vec<i64>,
    index: *const TimelineIndex,
}

impl Renderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops cached pixels; call when a different trace is loaded (the
    /// cache is keyed by the index's address, which a new index may reuse).
    pub fn invalidate(&mut self) {
        self.strip_key = None;
    }

    /// Draws `rows` (and the load strip when `vp.top_px > 0`) into `buf`
    /// (`width * height * 4` RGBA bytes).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        index: &TimelineIndex,
        rows: &Rows,
        vp: &Viewport,
        overlays: &Overlays,
        theme: &Theme,
        width: u32,
        height: u32,
        buf: &mut [u8],
    ) -> FrameStats {
        let (w, h) = (width as usize, height as usize);
        assert_eq!(buf.len(), w * h * 4, "pixel buffer size");
        let mut stats = FrameStats::default();
        fill(buf, theme.background);
        if w == 0 || h == 0 {
            return stats;
        }
        self.cover.resize(w, 0.0);
        self.best.resize(w, 0.0);
        self.color.resize(w, 0);
        self.load.resize(w, 0.0);
        self.counts.resize(w, 0);
        self.back_line.resize(w * 4, 0);
        self.bar_line.resize(w * 4, 0);
        self.palette.clear();
        self.palette.extend(
            index
                .task_is_system
                .iter()
                .enumerate()
                .map(|(id, &system)| task_color(id as u32, system, theme)),
        );
        for r in &index.interval_rows {
            if let Some(slot) = r.row.color.and_then(|c| self.palette.get_mut(c as usize)) {
                *slot = r.rgb;
            }
        }

        let upx = vp.units_per_px(width);
        let (lo, hi) = (vp.t0.floor() as i64, vp.t1.ceil() as i64);
        let row_px = vp.row_px.max(4) as usize;
        let top = (vp.top_px as usize).min(h);
        let grid_x: Vec<i64> = overlays
            .grid
            .iter()
            .map(|&t| vp.x_of(t, width).round() as i64)
            .filter(|x| (0..w as i64).contains(x))
            .collect();
        let selection = overlays.selection.map(|(a, b)| {
            let (a, b) = (a.min(b), a.max(b));
            (vp.x_of(a, width).max(0.0), vp.x_of(b, width).min(w as f64))
        });

        let first_row = rows
            .at_unit(vp.scroll_px.max(0.0) / row_px as f64)
            .unwrap_or(rows.len());
        for (r, row) in rows.iter().enumerate().skip(first_row) {
            let y0f = vp.row_y(r, rows);
            if y0f >= h as f64 {
                break;
            }
            let y0 = y0f.round() as i64;
            let row_h = (row.units() as usize * row_px) as i64;
            let bg = if overlays.highlight_row == Some(r) {
                theme.selection
            } else if r % 2 == 1 {
                theme.row_alt
            } else {
                theme.background
            };
            self.build_back_line(bg, theme, selection, &grid_x);
            if let RowRef::Wave(_, chart) = row {
                for y in y0.max(top as i64)..(y0 + row_h).min(h as i64) {
                    buf[y as usize * w * 4..(y as usize + 1) * w * 4]
                        .copy_from_slice(&self.back_line);
                }
                let band = WaveBand {
                    y0,
                    height: row_h,
                    clip: (top as i64, h as i64),
                };
                draw_wave(chart, vp, width, band, overlays.wave_style, theme, buf);
                stats.rows_drawn += 1;
                continue;
            }
            self.bar_line.copy_from_slice(&self.back_line);
            match row {
                RowRef::Spans(row) => {
                    self.accumulate_spans(row, vp, width, lo, hi, upx, &mut stats);
                    self.composite_coverage(theme, overlays.focus_color);
                    self.draw_instants(&row.markers, vp, width, lo, hi, theme.marker);
                }
                RowRef::Instants(row) => {
                    let color = self
                        .palette
                        .get(row.color as usize)
                        .copied()
                        .unwrap_or(theme.marker);
                    self.draw_instants(&row.events, vp, width, lo, hi, color);
                }
                RowRef::Interval(r) => {
                    self.accumulate_spans(&r.row, vp, width, lo, hi, upx, &mut stats);
                    self.composite_coverage(theme, None);
                    // V1 `_interval_stripe_colors`: darker(155) starts,
                    // lighter(118) stops.
                    let dark = r.rgb.map(|c| (c as u32 * 100 / 155) as u8);
                    let light = r.rgb.map(|c| (c as f32 * 1.18).min(255.0) as u8);
                    self.draw_instants(&r.starts, vp, width, lo, hi, dark);
                    self.draw_instants(&r.stops, vp, width, lo, hi, light);
                }
                RowRef::Wave(..) => unreachable!("drawn above"),
            }
            let inset = if row_px >= 12 { 3 } else { 1 };
            let (bar0, bar1) = (y0 + inset, y0 + row_px as i64 - inset);
            for y in y0.max(top as i64)..(y0 + row_px as i64).min(h as i64) {
                let src = if (bar0..bar1).contains(&y) {
                    &self.bar_line
                } else {
                    &self.back_line
                };
                buf[y as usize * w * 4..(y as usize + 1) * w * 4].copy_from_slice(src);
            }
            if let Some(lock) = overlays.locked.filter(|l| l.row == r) {
                let x0 = vp.x_of(lock.start as f64, width).floor() as i64;
                let x1 = (vp.x_of(lock.end as f64, width).ceil() as i64 - 1).max(x0);
                let (ya, yb) = (bar0 - 1, bar1);
                let mut dot = |x: i64, y: i64| {
                    if (0..w as i64).contains(&x) && (top as i64..h as i64).contains(&y) {
                        put(
                            &mut buf[y as usize * w * 4..(y as usize + 1) * w * 4],
                            x as usize,
                            theme.outline,
                        );
                    }
                };
                for x in x0.max(-1)..=x1.min(w as i64) {
                    dot(x, ya);
                    dot(x, yb);
                }
                for y in ya..=yb {
                    dot(x0, y);
                    dot(x1, y);
                }
            }
            stats.rows_drawn += 1;
        }

        if top > 0 {
            let key = StripKey {
                t0: vp.t0,
                t1: vp.t1,
                width,
                top,
                theme_bg: theme.background,
                grid: grid_x.clone(),
                index: index as *const _,
            };
            let strip_bytes = top * w * 4;
            if self.strip_key.as_ref() != Some(&key) {
                self.draw_load_strip(index, vp, width, top, lo, hi, upx, theme, &grid_x, buf);
                self.strip_cache.clear();
                self.strip_cache.extend_from_slice(&buf[..strip_bytes]);
                self.strip_key = Some(key);
            } else {
                buf[..strip_bytes].copy_from_slice(&self.strip_cache);
            }
        }

        // Gesture bands (measure, zoom region), then cursors on top.
        for (band, rgb) in [
            (overlays.measure, theme.marker),
            (overlays.zoom_band, theme.load),
        ] {
            let Some((a, b)) = band else { continue };
            let (xa, xb) = (vp.x_of(a.min(b), width), vp.x_of(a.max(b), width));
            let (x0, x1) = (
                xa.round().max(0.0) as usize,
                (xb.round().max(0.0) as usize).min(w),
            );
            for y in 0..h {
                let line = &mut buf[y * w * 4..(y + 1) * w * 4];
                for x in x0..x1 {
                    let under = pixel(line, x);
                    put(line, x, blend(under, rgb, 0.22));
                }
                for x in [xa.round() as i64, xb.round() as i64] {
                    if (0..w as i64).contains(&x) {
                        put(line, x as usize, rgb);
                    }
                }
            }
        }
        // Marks under the cursors (V1: z 28 vs 30).
        for &(t, annotation) in &overlays.marks {
            let x = vp.x_of(t, width).round() as i64;
            if !(0..w as i64).contains(&x) {
                continue;
            }
            let rgb = if annotation {
                theme.annotation
            } else {
                theme.bookmark
            };
            for y in 0..h {
                // Annotations are dashed (4 on, 3 off).
                if !annotation || y % 7 < 4 {
                    put(&mut buf[y * w * 4..(y + 1) * w * 4], x as usize, rgb);
                }
            }
        }
        for &t in &overlays.incidents {
            let x = vp.x_of(t as f64, width).round() as i64;
            if !(0..w as i64).contains(&x) {
                continue;
            }
            for y in (0..h).filter(|y| y % 8 < 4) {
                put(
                    &mut buf[y * w * 4..(y + 1) * w * 4],
                    x as usize,
                    INCIDENT_RGB,
                );
            }
        }
        // Find hits: a short tick per pixel column that has one (found by
        // binary search per column when dense) and the current hit's line.
        if !overlays.find_hits.is_empty() {
            let hits = &overlays.find_hits;
            let mut last_x = -1i64;
            let first = hits.partition_point(|&t| (t as f64) < vp.t0);
            for &t in hits[first..].iter().take_while(|&&t| (t as f64) <= vp.t1) {
                let x = vp.x_of(t as f64, width).floor() as i64;
                if x == last_x || !(0..w as i64).contains(&x) {
                    continue;
                }
                last_x = x;
                for y in 0..(5usize).min(h) {
                    put(&mut buf[y * w * 4..(y + 1) * w * 4], x as usize, theme.find);
                }
            }
        }
        if let Some(t) = overlays.find_current {
            let x = vp.x_of(t, width).round() as i64;
            if (0..w as i64).contains(&x) {
                for y in 0..h {
                    put(&mut buf[y * w * 4..(y + 1) * w * 4], x as usize, theme.find);
                }
            }
        }
        for &t in &overlays.cursors {
            let x = vp.x_of(t, width).round() as i64;
            if (0..w as i64).contains(&x) {
                for y in 0..h {
                    put(
                        &mut buf[y * w * 4..(y + 1) * w * 4],
                        x as usize,
                        theme.cursor,
                    );
                }
            }
        }
        stats
    }

    fn build_back_line(
        &mut self,
        bg: [u8; 3],
        theme: &Theme,
        selection: Option<(f64, f64)>,
        grid_x: &[i64],
    ) {
        let w = self.back_line.len() / 4;
        fill(&mut self.back_line, bg);
        if let Some((a, b)) = selection {
            let (a, b) = (a.floor() as usize, (b.ceil() as usize).min(w));
            if b > a {
                fill(
                    &mut self.back_line[a * 4..b * 4],
                    blend(bg, theme.selection, 0.55),
                );
            }
        }
        for &x in grid_x {
            put(&mut self.back_line, x as usize, theme.grid);
        }
    }

    /// Fills `cover`/`best`/`color` from a span row (raw or LOD).
    #[allow(clippy::too_many_arguments)]
    fn accumulate_spans(
        &mut self,
        row: &TimelineRow,
        vp: &Viewport,
        width: u32,
        lo: i64,
        hi: i64,
        upx: f64,
        stats: &mut FrameStats,
    ) {
        self.cover.fill(0.0);
        self.best.fill(0.0);
        let raw = row.spans.visible(lo, hi);
        let lod = if raw.len() > RAW_SPANS_PER_PX * width as usize {
            row.lod.pick(upx)
        } else {
            None
        };
        match lod {
            Some(level) => {
                stats.lod_rows += 1;
                let range = level.visible(lo, hi);
                stats.lod_groups += range.len();
                for g in level.groups(&range) {
                    let frac = g.busy as f32 / (g.end - g.start).max(1) as f32;
                    self.add(vp, width, g.start, g.end, frac, g.color);
                }
            }
            None => {
                stats.raw_spans += raw.len();
                for (s, e, c) in row.spans.spans(&raw) {
                    self.add(vp, width, s, e, 1.0, c);
                }
            }
        }
    }

    /// Paints `cover` onto `bar_line`; with `focus` set, other color ids
    /// are dimmed (V1's lock highlight: alpha 45/255).
    fn composite_coverage(&mut self, theme: &Theme, focus: Option<u32>) {
        for x in 0..self.cover.len() {
            let cov = self.cover[x];
            if cov <= 0.0 {
                continue;
            }
            // Keep slivers visible: at least 35% opacity.
            let mut alpha = cov.clamp(0.35, 1.0);
            if focus.is_some_and(|f| f != self.color[x]) {
                alpha *= 45.0 / 255.0;
            }
            let fg = self
                .palette
                .get(self.color[x] as usize)
                .copied()
                .unwrap_or(theme.system_task);
            let under = pixel(&self.back_line, x);
            put(&mut self.bar_line, x, blend(under, fg, alpha));
        }
    }

    /// Counts `events` per pixel and paints each non-empty pixel column of
    /// `bar_line` as a tick (opaque where two or more events share it).
    #[allow(clippy::too_many_arguments)]
    fn draw_instants(
        &mut self,
        events: &Instants,
        vp: &Viewport,
        width: u32,
        lo: i64,
        hi: i64,
        color: [u8; 3],
    ) {
        if events.is_empty() || events.count_in(lo, hi) == 0 {
            return;
        }
        let w = width as usize;
        self.counts.fill(0);
        let visible = events.count_in(lo, hi);
        if visible <= w {
            // Few events: walk them.
            let mut t = events.next_at_or_after(lo);
            while let Some(ti) = t.filter(|&ti| ti < hi) {
                let x = vp.x_of(ti as f64, width).floor();
                if (0.0..w as f64).contains(&x) {
                    self.counts[x as usize] += 1;
                }
                t = events.next_at_or_after(ti + 1);
            }
        } else {
            // Dense: one binary-search count per pixel.
            for (p, c) in self.counts.iter_mut().enumerate() {
                let a = vp.time_at(p as f64, width).ceil() as i64;
                let b = vp.time_at(p as f64 + 1.0, width).ceil() as i64;
                *c = events.count_in(a, b) as u32;
            }
        }
        for x in 0..w {
            let n = self.counts[x];
            if n == 0 {
                continue;
            }
            let alpha = if n > 1 { 1.0 } else { 0.8 };
            let under = pixel(&self.bar_line, x);
            put(&mut self.bar_line, x, blend(under, color, alpha));
        }
    }

    /// The pinned CPU-load strip: busy cores per pixel ÷ core count, as an
    /// area chart over `top` pixel lines.
    #[allow(clippy::too_many_arguments)]
    fn draw_load_strip(
        &mut self,
        index: &TimelineIndex,
        vp: &Viewport,
        width: u32,
        top: usize,
        lo: i64,
        hi: i64,
        upx: f64,
        theme: &Theme,
        grid_x: &[i64],
        buf: &mut [u8],
    ) {
        let w = width as usize;
        self.load.fill(0.0);
        let mut stats = FrameStats::default();
        let cores = index.core_rows.len().max(1) as f32;
        for row in &index.core_rows {
            self.accumulate_spans(row, vp, width, lo, hi, upx, &mut stats);
            // Only non-system time counts as load.
            for x in 0..w {
                let system = index
                    .task_is_system
                    .get(self.color[x] as usize)
                    .copied()
                    .unwrap_or(false);
                if !system {
                    self.load[x] += self.cover[x].min(1.0);
                }
            }
        }
        let plot = top.saturating_sub(4).max(1) as f32;
        for y in 0..top {
            let line = &mut buf[y * w * 4..(y + 1) * w * 4];
            fill(line, theme.strip);
            for &x in grid_x {
                put(line, x as usize, theme.grid);
            }
            if y + 1 == top {
                fill(line, theme.grid);
                continue;
            }
            let level = (top - 2 - y) as f32; // pixels above the baseline
            for x in 0..w {
                let bar = self.load[x] / cores * plot;
                if bar >= level {
                    let under = pixel(line, x);
                    put(line, x, blend(under, theme.load, 0.75));
                }
            }
        }
    }

    /// Adds `[s, e)` with weight `frac` into per-pixel coverage.
    fn add(&mut self, vp: &Viewport, width: u32, s: i64, e: i64, frac: f32, color: u32) {
        let w = width as f64;
        let x0 = vp.x_of(s as f64, width).max(0.0);
        let x1 = vp.x_of(e as f64, width).min(w);
        if x1 <= x0 {
            return;
        }
        let p0 = x0.floor() as usize;
        let p1 = (x1.ceil() as usize).min(width as usize);
        for p in p0..p1 {
            let pf = p as f64;
            let ov = ((x1.min(pf + 1.0) - x0.max(pf)) as f32) * frac;
            if ov <= 0.0 {
                continue;
            }
            self.cover[p] += ov;
            if ov > self.best[p] {
                self.best[p] = ov;
                self.color[p] = color;
            }
        }
    }
}

/// Where a waveform row sits in the frame: top `y0`, `height` px, drawn
/// only inside canvas lines `clip.0..clip.1`.
#[derive(Debug, Clone, Copy)]
struct WaveBand {
    y0: i64,
    height: i64,
    clip: (i64, i64),
}

/// Draws an expanded tag row: dashed bounds lines, the line's per-column
/// value envelope (so a column shows every value the line passes through,
/// however many samples it covers), and sample dots once they are sparse.
fn draw_wave(
    chart: &TagChart,
    vp: &Viewport,
    width: u32,
    band: WaveBand,
    style: LineStyle,
    theme: &Theme,
    buf: &mut [u8],
) {
    let w = width as usize;
    let pad = (band.height / 20).max(2); // V1: 4 px of 80
    let (top, bot) = (band.y0 + pad, band.y0 + band.height - 1 - pad);
    if bot <= top {
        return;
    }
    let mut paint = |x: i64, y: i64, rgb: [u8; 3], alpha: f32| {
        if (0..w as i64).contains(&x) && (band.clip.0..band.clip.1).contains(&y) {
            let line = &mut buf[y as usize * w * 4..(y as usize + 1) * w * 4];
            let under = pixel(line, x as usize);
            put(line, x as usize, blend(under, rgb, alpha));
        }
    };
    // Dashed bounds lines (V1: top and bottom of the chart area).
    for x in (0..w as i64).filter(|x| x % 6 < 3) {
        paint(x, top, theme.grid, 1.0);
        paint(x, bot, theme.grid, 1.0);
    }
    let span = (bot - top) as f64;
    let y_of = |v: f64| bot as f64 - chart.frac(v).clamp(0.0, 1.0) * span;
    for p in 0..w {
        let a = vp.time_at(p as f64, width).ceil() as i64;
        let b = vp.time_at(p as f64 + 1.0, width).ceil() as i64;
        let Some((mn, mx)) = chart.envelope(a, b, style) else {
            continue;
        };
        let (y_hi, y_lo) = (y_of(mx).round() as i64, y_of(mn).round() as i64);
        // At least 2 px thick (V1's pen is 1.5 px).
        let y_lo = y_lo.max(y_hi + 1);
        for y in y_hi..=y_lo {
            paint(p as i64, y, theme.wave, 1.0);
        }
    }
    // Sample dots once there is room for them (V1 draws one per sample).
    let (lo, hi) = (vp.t0.floor() as i64, vp.t1.ceil() as i64);
    if chart.count_in(lo, hi) <= w / 8 {
        let r = (band.height as f64 / 32.0).max(2.0); // V1: 2.5 px of 80
        let ri = r.ceil() as i64;
        for (t, v) in chart.samples_in(lo, hi) {
            let (cx, cy) = (vp.x_of(t as f64, width), y_of(v));
            for dy in -ri..=ri {
                for dx in -ri..=ri {
                    let (x, y) = (cx.round() as i64 + dx, cy.round() as i64 + dy);
                    let d = ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)).sqrt();
                    let alpha = (r + 0.5 - d).clamp(0.0, 1.0) as f32;
                    if alpha > 0.0 {
                        paint(x, y, theme.wave_dot, alpha);
                    }
                }
            }
        }
    }
}

fn fill(buf: &mut [u8], rgb: [u8; 3]) {
    for px in buf.as_chunks_mut::<4>().0 {
        *px = [rgb[0], rgb[1], rgb[2], 255];
    }
}

fn put(line: &mut [u8], x: usize, rgb: [u8; 3]) {
    line[x * 4..x * 4 + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
}

fn pixel(line: &[u8], x: usize) -> [u8; 3] {
    [line[x * 4], line[x * 4 + 1], line[x * 4 + 2]]
}

fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2])]
}

/// "Nice" tick times (1/2/5 × 10^k trace units) at least `min_px` apart:
/// `(time, x)` pairs inside the viewport.
pub fn nice_ticks(t0: f64, t1: f64, width: u32, min_px: f64) -> Vec<(f64, f64)> {
    let span = t1 - t0;
    if span <= 0.0 || width == 0 {
        return Vec::new();
    }
    let raw_step = span * min_px / width as f64;
    let mag = 10f64.powf(raw_step.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|&s| s >= raw_step)
        .unwrap_or(10.0 * mag)
        .max(1.0);
    let mut t = (t0 / step).ceil() * step;
    let mut out = Vec::new();
    while t <= t1 && out.len() < 200 {
        out.push((t, (t - t0) / span * width as f64));
        t += step;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_core::index::{RowSpans, TimelineRow};

    fn index_with(rows: Vec<Vec<(i64, i64, u32)>>, t_max: i64) -> TimelineIndex {
        let n = rows.len();
        TimelineIndex {
            task_rows: rows
                .into_iter()
                .enumerate()
                .map(|(i, spans)| {
                    TimelineRow::new(
                        format!("T{i}"),
                        format!("T{i}"),
                        Some(i as u32),
                        RowSpans::new(spans),
                    )
                })
                .collect(),
            core_rows: Vec::new(),
            core_task_rows: Vec::new(),
            sti_rows: Vec::new(),
            interval_rows: Vec::new(),
            task_labels: (0..n).map(|i| format!("T{i}")).collect(),
            task_is_system: vec![false; n],
            time_min: 0,
            time_max: t_max,
        }
    }

    fn render(index: &TimelineIndex, vp: &Viewport, w: u32, h: u32) -> (Vec<u8>, FrameStats) {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let rows = ViewMode::Task.rows(index, true, &[]);
        let stats = Renderer::new().render(
            index,
            &rows,
            vp,
            &Overlays::default(),
            &Theme::DARK,
            w,
            h,
            &mut buf,
        );
        (buf, stats)
    }

    fn vp(t0: f64, t1: f64) -> Viewport {
        Viewport {
            t0,
            t1,
            scroll_px: 0.0,
            row_px: 20,
            top_px: 0,
        }
    }

    #[test]
    fn a_span_paints_exactly_its_pixels() {
        let idx = index_with(vec![vec![(25, 75, 0)]], 100);
        let (buf, stats) = render(&idx, &vp(0.0, 100.0), 100, 20);
        assert_eq!(stats.raw_spans, 1);
        let bar_y = 10;
        let px = |x: usize| pixel(&buf[bar_y * 400..(bar_y + 1) * 400], x);
        let fg = task_color(0, false, &Theme::DARK);
        assert_eq!(px(30), fg);
        assert_eq!(px(74), fg);
        assert_eq!(px(24), Theme::DARK.background);
        assert_eq!(px(75), Theme::DARK.background);
    }

    #[test]
    fn a_sub_pixel_span_stays_visible() {
        let idx = index_with(vec![vec![(500, 501, 0)]], 100_000);
        let (buf, _) = render(&idx, &vp(0.0, 100_000.0), 100, 20);
        let line = &buf[10 * 400..11 * 400];
        assert_ne!(pixel(line, 0), Theme::DARK.background);
    }

    #[test]
    fn zoomed_out_dense_rows_draw_lod_groups_bounded_by_width() {
        let spans: Vec<_> = (0..200_000i64)
            .map(|i| (i * 10, i * 10 + 6, (i % 3) as u32))
            .collect();
        let idx = index_with(vec![spans], 2_000_000);
        let (_, stats) = render(&idx, &Viewport::fit(&idx), 1000, 40);
        assert_eq!(stats.lod_rows, 1);
        assert_eq!(stats.raw_spans, 0);
        assert!(stats.lod_groups <= 8 * 1000, "{stats:?}");
    }

    #[test]
    fn switching_from_raw_spans_to_lod_keeps_the_painted_density() {
        // Busy fraction changes every 3000 units, so blocks differ.
        let spans: Vec<_> = (0..20_000i64)
            .map(|i| (i * 10, i * 10 + 4 + (i / 300) % 6, 0))
            .collect();
        let busy_in = |lo: i64, hi: i64| -> f64 {
            spans
                .iter()
                .map(|&(s, e, _)| (e.min(hi) - s.max(lo)).max(0) as f64)
                .sum()
        };
        let idx = index_with(vec![spans.clone()], 200_000);
        let fg = task_color(0, false, &Theme::DARK);
        let bg = Theme::DARK.background;
        let ch = (0..3)
            .max_by_key(|&c| (fg[c] as i32 - bg[c] as i32).abs())
            .unwrap();
        // Busy time each 1000-unit block appears to have, read back from
        // the painted pixels of a 1000 px wide frame over [0, span).
        let painted = |span: f64| -> (Vec<f64>, FrameStats) {
            let (buf, stats) = render(&idx, &vp(0.0, span), 1000, 20);
            let line = &buf[10 * 4000..11 * 4000];
            let upx = span / 1000.0;
            let mut blocks = vec![0.0; 29];
            for x in 0..1000 {
                let block = ((x as f64 + 0.5) * upx / 1000.0) as usize;
                if let Some(b) = blocks.get_mut(block) {
                    let t = (pixel(line, x)[ch] as f64 - bg[ch] as f64)
                        / (fg[ch] as f64 - bg[ch] as f64);
                    *b += t.clamp(0.0, 1.0) * upx;
                }
            }
            (blocks, stats)
        };
        // Just under and just over the raw-span budget (3 spans per px).
        let (raw, raw_stats) = painted(29_000.0);
        let (lod, lod_stats) = painted(31_000.0);
        assert_eq!((raw_stats.lod_rows, lod_stats.lod_rows), (0, 1));
        for k in 0..29 {
            let truth = busy_in(k as i64 * 1000, (k as i64 + 1) * 1000);
            for (name, got) in [("raw", raw[k]), ("lod", lod[k])] {
                assert!(
                    (got - truth).abs() <= truth * 0.05,
                    "{name} block {k}: painted {got:.0} vs busy {truth:.0}"
                );
            }
            assert!(
                (raw[k] - lod[k]).abs() <= truth * 0.05,
                "block {k}: raw {:.0} vs lod {:.0}",
                raw[k],
                lod[k]
            );
        }
    }

    #[test]
    fn only_visible_rows_are_drawn() {
        let rows: Vec<_> = (0..500).map(|i| vec![(0, 10, i as u32)]).collect();
        let idx = index_with(rows, 10);
        let v = Viewport {
            scroll_px: 2000.0,
            ..vp(0.0, 10.0)
        };
        let (_, stats) = render(&idx, &v, 50, 200);
        assert_eq!(stats.rows_drawn, 10);
    }

    #[test]
    fn instants_and_markers_paint_their_pixels_dense_or_sparse() {
        let mut idx = index_with(vec![vec![]], 1_000);
        idx.task_rows[0].markers = Instants::new(vec![(500, "m".into())]);
        idx.task_labels.push("chan".into());
        idx.task_is_system.push(false);
        idx.sti_rows.push(InstantRow {
            label: "chan".into(),
            color: 1,
            events: Instants::new((0..1000).map(|t| (t, String::new())).collect()),
            tag: None,
        });
        let (buf, _) = render(&idx, &vp(0.0, 1000.0), 100, 40);
        let marker_line = &buf[10 * 400..11 * 400];
        assert_ne!(
            pixel(marker_line, 50),
            Theme::DARK.background,
            "migration marker"
        );
        assert_eq!(pixel(marker_line, 10), Theme::DARK.background);
        // Dense STI row (10 events per pixel): every pixel painted.
        let sti_line = &buf[30 * 400..31 * 400];
        assert!((0..100).all(|x| pixel(sti_line, x) != Theme::DARK.row_alt));
    }

    #[test]
    fn the_load_strip_is_full_when_every_core_is_busy() {
        let mut idx = index_with(vec![vec![(0, 100, 0)]], 100);
        idx.core_rows = vec![TimelineRow::new(
            "Core_0".into(),
            "Core_0".into(),
            None,
            RowSpans::new(vec![(0, 50, 0)]),
        )];
        let v = Viewport {
            top_px: 20,
            ..vp(0.0, 100.0)
        };
        let (buf, _) = render(&idx, &v, 100, 60);
        let near_top = &buf[3 * 400..4 * 400];
        assert_ne!(
            pixel(near_top, 10),
            Theme::DARK.strip,
            "busy half is filled"
        );
        assert_eq!(pixel(near_top, 80), Theme::DARK.strip, "idle half is empty");
        // Rows start below the strip.
        let rows = ViewMode::Task.rows(&idx, false, &[]);
        assert_eq!(v.row_at(10.0, &rows), None);
        assert_eq!(v.row_at(25.0, &rows), Some(0));
    }

    fn with_tag_row(words: Vec<(i64, u32)>) -> (TimelineIndex, Vec<Option<TagChart>>) {
        let mut idx = index_with(vec![vec![(0, 10, 0)]], 1_000);
        idx.task_labels.push("tag0_event".into());
        idx.task_is_system.push(false);
        let series = btf_core::index::TagSeries::new(words.clone());
        let chart = series.chart(Default::default());
        idx.sti_rows.push(InstantRow {
            label: "tag0_event".into(),
            color: 1,
            events: Instants::new(words.iter().map(|&(t, _)| (t, String::new())).collect()),
            tag: Some(series),
        });
        (idx, vec![Some(chart)])
    }

    #[test]
    fn an_expanded_tag_row_is_taller_and_rows_below_move_down() {
        let (idx, charts) = with_tag_row(vec![(0, 0), (1000, 10)]);
        let collapsed = ViewMode::Task.rows(&idx, true, &[]);
        let expanded = ViewMode::Task.rows(&idx, true, &charts);
        assert!(matches!(collapsed[1], RowRef::Instants(_)));
        assert!(matches!(expanded[1], RowRef::Wave(..)));
        assert_eq!(collapsed.total_units(), 2);
        assert_eq!(expanded.total_units(), 1 + WAVE_ROW_UNITS);
        let v = vp(0.0, 1000.0);
        assert_eq!(v.row_height(1, &expanded), 20 * WAVE_ROW_UNITS);
        assert_eq!(v.row_at(20.0 + 79.0, &expanded), Some(1));
        assert_eq!(v.row_at(20.0 + 80.0, &expanded), None);
        let scrolled = Viewport {
            scroll_px: 30.0,
            ..v
        };
        assert_eq!(scrolled.row_y(1, &expanded), -10.0);
        assert_eq!(scrolled.row_at(0.0, &expanded), Some(1));
    }

    #[test]
    fn a_rising_waveform_is_low_on_the_left_and_high_on_the_right() {
        // 0 → 10 over the whole view: a diagonal from bottom-left to top-right.
        let (idx, charts) = with_tag_row(vec![(0, 0), (1000, 10)]);
        let rows = ViewMode::Task.rows(&idx, true, &charts);
        let mut buf = vec![0u8; 100 * 100 * 4];
        let o = Overlays::default();
        Renderer::new().render(
            &idx,
            &rows,
            &vp(0.0, 1000.0),
            &o,
            &Theme::DARK,
            100,
            100,
            &mut buf,
        );
        let wave_rows = |buf: &[u8], x: usize| -> Vec<usize> {
            (20..100)
                .filter(|&y| pixel(&buf[y * 400..(y + 1) * 400], x) == Theme::DARK.wave)
                .collect()
        };
        let (left, right) = (wave_rows(&buf, 5), wave_rows(&buf, 95));
        assert!(!left.is_empty() && !right.is_empty());
        assert!(left[0] > right[0] + 40, "left {left:?} right {right:?}");
        // Step style holds 0 until the last sample, so the middle stays low.
        let step = Overlays {
            wave_style: LineStyle::Step,
            ..Overlays::default()
        };
        Renderer::new().render(
            &idx,
            &rows,
            &vp(0.0, 1000.0),
            &step,
            &Theme::DARK,
            100,
            100,
            &mut buf,
        );
        assert_eq!(wave_rows(&buf, 50), wave_rows(&buf, 5));
    }

    #[test]
    fn a_lock_highlight_dims_other_tasks_and_outlines_the_slice() {
        let idx = index_with(vec![vec![(10, 40, 0)], vec![(50, 90, 1)]], 100);
        let rows = ViewMode::Task.rows(&idx, false, &[]);
        let o = Overlays {
            focus_color: Some(0),
            locked: Some(LockedSpan {
                row: 0,
                start: 10,
                end: 40,
            }),
            ..Overlays::default()
        };
        let mut buf = vec![0u8; 100 * 40 * 4];
        Renderer::new().render(
            &idx,
            &rows,
            &vp(0.0, 100.0),
            &o,
            &Theme::DARK,
            100,
            40,
            &mut buf,
        );
        let at = |x: usize, y: usize| pixel(&buf[y * 400..(y + 1) * 400], x);
        assert_eq!(
            at(20, 10),
            task_color(0, false, &Theme::DARK),
            "focused task at full color"
        );
        assert_eq!(
            at(10, 10),
            Theme::DARK.outline,
            "outline on the slice's left edge"
        );
        assert_eq!(at(20, 2), Theme::DARK.outline, "outline above the bar");
        let dimmed = at(70, 30);
        let full = task_color(1, false, &Theme::DARK);
        assert_ne!(dimmed, full);
        assert_eq!(dimmed, blend(Theme::DARK.row_alt, full, 45.0 / 255.0));
    }

    #[test]
    fn zoom_keeps_the_anchor_time_under_the_pointer() {
        let mut v = vp(0.0, 1000.0);
        let before = v.time_at(250.0, 1000);
        v.zoom_at(250.0, 1000, 0.5, 1000.0);
        assert!((v.time_at(250.0, 1000) - before).abs() < 1e-9);
        assert!((v.t1 - v.t0 - 500.0).abs() < 1e-9);
    }

    #[test]
    fn nice_ticks_are_round_and_spaced() {
        let ticks = nice_ticks(1_013_290.0, 1_310_636.0, 1000, 90.0);
        assert!(ticks.len() >= 5 && ticks.len() <= 12, "{}", ticks.len());
        let step = ticks[1].0 - ticks[0].0;
        assert!([1.0, 2.0, 5.0]
            .iter()
            .any(|m| (step / 10f64.powf(step.log10().floor()) - m).abs() < 1e-9));
    }
}
