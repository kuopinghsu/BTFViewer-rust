//! Core Migration Heatmap (V1 Migration & Corridor Inspector, heatmap
//! view): core paths × time bins, or a source × destination matrix on
//! many-core traces. The counts come from `btf_analysis::migration`; this
//! module only orders, filters and colours them.

use btf_analysis::migration::{
    core_short_name, HeatRow, Heatmap, HEATMAP_BINS, HEATMAP_MATRIX_CORE_THRESHOLD,
};
use btf_core::format::time::{format_time, ns_multiplier};
use btf_core::trace::Trace;
use std::collections::{BTreeMap, BTreeSet};

/// "Show" choices: top N paths, 0 = all (V1 `_top_combo`).
pub const TOP_CHOICES: [usize; 4] = [5, 10, 25, 0];

/// Colour levels of a cell: 0 is empty, 1–5 scale with the count.
pub const LEVELS: u32 = 5;

/// V1 `_default_corridor_top_n`: busy many-core traces start at Top 10.
pub fn default_top(cores: usize) -> usize {
    if cores > 8 {
        10
    } else {
        0
    }
}

/// The level of `count` against the largest cell `max`.
pub fn level(count: u32, max: u32) -> u32 {
    if count == 0 || max == 0 {
        0
    } else {
        ((count as u64 * LEVELS as u64).div_ceil(max as u64) as u32).clamp(1, LEVELS)
    }
}

pub const HEADERS: [&str; 8] = [
    "Core path",
    "Rate",
    "Count",
    "Ping",
    "Dwell",
    "Handoff",
    "Net",
    "Share",
];
const HANDOFF_THRESHOLD: f64 = 15.0;

type Pair = (String, String);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PathMetrics {
    events: Vec<usize>,
    pub handoffs: Vec<u32>,
    ping: usize,
    dwells: Vec<i64>,
    reverse: u32,
    tasks: BTreeMap<String, u32>,
}

fn percent(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * part as f64 / total as f64
    }
}

impl PathMetrics {
    fn primary_share(&self) -> f64 {
        percent(
            self.tasks.values().copied().max().unwrap_or(0) as usize,
            self.events.len(),
        )
    }

    fn median(&self) -> Option<i64> {
        self.dwells.get(self.dwells.len() / 2).copied()
    }

    fn short_share(&self, scale: &str) -> f64 {
        let threshold = (1_000_000 / ns_multiplier(scale)).max(1);
        percent(
            self.dwells.partition_point(|&d| d < threshold),
            self.dwells.len(),
        )
    }

    fn handoff_share(&self) -> f64 {
        percent(
            self.handoffs.iter().sum::<u32>() as usize,
            self.events.len(),
        )
    }

    fn concern(&self, row: &HeatRow, scale: &str) -> &'static str {
        let candidates = [
            ("Ping-pong", percent(self.ping, self.events.len()), 40.0),
            ("Short dwell", self.short_share(scale), 50.0),
            (
                "Burst",
                percent(
                    row.counts.iter().copied().max().unwrap_or(0) as usize,
                    self.events.len(),
                ),
                40.0,
            ),
            ("Handoff suspect", self.handoff_share(), HANDOFF_THRESHOLD),
        ];
        candidates
            .into_iter()
            .filter(|&(_, score, min)| score >= min)
            .reduce(|best, item| if item.1 > best.1 { item } else { best })
            .map_or("None", |(name, _, _)| name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeatmapView {
    /// Source × destination matrix instead of paths × time.
    pub matrix: bool,
    pub top: usize,
    pub bounce_only: bool,
    /// The trace has lock-bounce migrations (else the filter is hidden).
    pub has_bounces: bool,
    pub scope: Option<(i64, i64)>,
    pub scope_mode: usize,
    pub scope_label: String,
    pub query: String,
    pub direction: usize,
    pub direction_pair: Option<Pair>,
    pub path_filter: Option<Pair>,
    pub sort: usize,
    pub descending: bool,
    pub selected_task: Option<String>,
    pub expanded: BTreeSet<Pair>,
    pub circle: bool,
    paths: BTreeMap<Pair, PathMetrics>,
    pub balance: String,
    pub map: Heatmap,
    pub cores: Vec<String>,
    pub grid: Vec<Vec<u32>>,
    /// Row and (time mode) bin, or (matrix) source and destination index.
    pub selected: Option<(usize, usize)>,
}

/// One displayed row: label, total, and per-cell (count, level).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    pub total: u32,
    pub cells: Vec<(u32, u32)>,
    pub hatched: Vec<bool>,
}

impl HeatmapView {
    pub fn new(trace: &Trace, scope: Option<(i64, i64)>) -> Self {
        let cores = trace.core_names.len();
        let mut v = HeatmapView {
            matrix: cores > HEATMAP_MATRIX_CORE_THRESHOLD,
            top: default_top(cores),
            bounce_only: false,
            has_bounces: !trace.lock_bounce_migration_ns.is_empty(),
            scope,
            scope_mode: 0,
            scope_label: "Full Trace".into(),
            query: String::new(),
            direction: 0,
            direction_pair: None,
            path_filter: None,
            sort: 1,
            descending: true,
            selected_task: None,
            expanded: BTreeSet::new(),
            circle: cores <= HEATMAP_MATRIX_CORE_THRESHOLD,
            paths: BTreeMap::new(),
            balance: String::new(),
            map: Heatmap {
                t_min: trace.time_min,
                t_max: trace.time_max,
                bins: HEATMAP_BINS,
                rows: Vec::new(),
            },
            cores: Vec::new(),
            grid: Vec::new(),
            selected: None,
        };
        v.refresh(trace);
        v
    }

    /// Rebuilds all displays from the same scoped and filtered events.
    pub fn refresh(&mut self, trace: &Trace) {
        let old = self.selection().map(|(from, to, bin)| ((from, to), bin));
        let (lo, hi) = self.scope.unwrap_or((trace.time_min, trace.time_max));
        self.map.t_min = lo;
        self.map.t_max = hi;
        self.paths.clear();
        let mut rows = BTreeMap::<Pair, HeatRow>::new();
        let mut previous = BTreeMap::<String, (Pair, i64)>::new();
        let query = self.query.trim().to_lowercase();
        let id = |s: &str| {
            s.strip_prefix("0x")
                .map_or_else(|| s.parse::<i64>(), |h| i64::from_str_radix(h, 16))
                .ok()
        };
        let allowed_tasks = if query.is_empty() {
            None
        } else {
            Some(
                trace
                    .tasks
                    .iter()
                    .filter(|mk| {
                        let raw = trace.task_repr.get(*mk).map_or(mk.as_str(), String::as_str);
                        let (_, task_id, _) = btf_core::format::task_name::parse_task_name(raw);
                        super::migrations::task_name(trace, mk)
                            .to_lowercase()
                            .contains(&query)
                            || id(&query).is_some_and(|want| task_id == Some(want))
                    })
                    .map(|mk| mk.as_str())
                    .collect::<BTreeSet<_>>(),
            )
        };
        let first = trace.migrations.partition_point(|m| m.ns < lo);
        for (index, m) in trace
            .migrations
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, m)| m.ns <= hi)
        {
            let handoff = trace.lock_bounce_migration_ns.contains(&m.ns);
            if !(lo..=hi).contains(&m.ns)
                || self.bounce_only && !handoff
                || m.from_core == m.to_core
                || allowed_tasks
                    .as_ref()
                    .is_some_and(|tasks| !tasks.contains(&m.merge_key.as_ref()))
            {
                continue;
            }
            let pair = (m.from_core.to_string(), m.to_core.to_string());
            // Dwell belongs to the migration starting the interval; a reverse
            // move within 1000 trace units is attributed to its outbound path.
            if let Some((prior, time)) =
                previous.insert(m.merge_key.to_string(), (pair.clone(), m.ns))
            {
                let dwell = m.ns.saturating_sub(time).max(0);
                if let Some(metrics) = self.paths.get_mut(&prior) {
                    metrics.dwells.push(dwell);
                    if dwell <= 1000 && prior.0 == pair.1 && prior.1 == pair.0 {
                        metrics.ping += 1;
                    }
                }
            }
            let row = rows.entry(pair.clone()).or_insert_with(|| HeatRow {
                from: m.from_core.clone(),
                to: m.to_core.clone(),
                label: format!("{}→{}", core_short_name(&pair.0), core_short_name(&pair.1)),
                counts: vec![0; HEATMAP_BINS],
                total: 0,
            });
            let bin = self.map.bin_of(m.ns);
            row.total += 1;
            row.counts[bin] += 1;
            let metrics = self.paths.entry(pair).or_default();
            if metrics.handoffs.is_empty() {
                metrics.handoffs.resize(HEATMAP_BINS, 0);
            }
            metrics.handoffs[bin] += u32::from(handoff);
            metrics.events.push(index);
            *metrics.tasks.entry(m.merge_key.to_string()).or_default() += 1;
        }
        for (pair, metrics) in &mut self.paths {
            metrics.dwells.sort_unstable();
            metrics.reverse = rows
                .get(&(pair.1.clone(), pair.0.clone()))
                .map_or(0, |r| r.total);
        }
        rows.retain(|pair, _| {
            self.path_filter
                .as_ref()
                .is_none_or(|filter| filter == pair)
                && self
                    .direction_pair
                    .as_ref()
                    .is_none_or(|p| match self.direction {
                        1 => p.0 == pair.0,
                        2 => p.1 == pair.1,
                        _ => true,
                    })
        });
        self.map.rows = rows.into_values().collect();
        self.cores = trace.core_names.iter().map(ToString::to_string).collect();
        self.grid = vec![vec![0; self.cores.len()]; self.cores.len()];
        self.sort_rows(trace.meta.time_scale());
        self.selected = old.and_then(|(pair, bin)| self.cell_for(&pair, bin));
        self.balance = load_balance(trace, lo, hi);
    }

    pub fn cell_for(&self, pair: &Pair, bin: Option<usize>) -> Option<(usize, usize)> {
        if self.matrix {
            Some((
                self.cores.iter().position(|c| c == &pair.0)?,
                self.cores.iter().position(|c| c == &pair.1)?,
            ))
        } else {
            self.map.rows[..self.shown_paths()]
                .iter()
                .position(|r| *r.from == pair.0 && *r.to == pair.1)
                .map(|row| (row, bin.unwrap_or(self.map.bins)))
        }
    }

    fn sort_rows(&mut self, scale: &str) {
        // Top N is chosen by migration volume before applying the display sort.
        self.map
            .rows
            .sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.label.cmp(&b.label)));
        let shown = self.shown_paths();
        self.map.rows[..shown].sort_by(|a, b| {
            let value = |r: &HeatRow| {
                let m = &self.paths[&(r.from.to_string(), r.to.to_string())];
                match self.sort {
                    3 => percent(m.ping, m.events.len()),
                    4 => m.short_share(scale),
                    5 => m.handoff_share(),
                    6 => m.reverse as f64 - r.total as f64,
                    7 => m.primary_share(),
                    _ => r.total as f64,
                }
            };
            let order = if self.sort == 0 {
                a.label.to_lowercase().cmp(&b.label.to_lowercase())
            } else {
                value(a).total_cmp(&value(b))
            };
            (if self.descending {
                order.reverse()
            } else {
                order
            })
            .then_with(|| b.total.cmp(&a.total))
            .then_with(|| a.label.cmp(&b.label))
        });
        for counts in &mut self.grid {
            counts.fill(0);
        }
        for row in &self.map.rows[..shown] {
            if let (Some(i), Some(j)) = (
                self.cores.iter().position(|c| c == &*row.from),
                self.cores.iter().position(|c| c == &*row.to),
            ) {
                self.grid[i][j] = row.total;
            }
        }
    }

    pub fn select_top(&mut self, top: usize, scale: &str) {
        let old = self.selection();
        self.top = top;
        self.sort_rows(scale);
        self.selected = old.and_then(|(from, to, bin)| self.cell_for(&(from, to), bin));
    }

    pub fn select_sort(&mut self, column: usize, scale: &str) {
        let old = self.selection();
        self.descending = if self.sort == column {
            !self.descending
        } else {
            column != 0
        };
        self.sort = column;
        self.sort_rows(scale);
        self.selected = old.and_then(|(from, to, bin)| self.cell_for(&(from, to), bin));
    }

    pub fn task_detail(&self, row: &HeatRow, trace: &Trace) -> String {
        let key = (row.from.to_string(), row.to.to_string());
        if !self.expanded.contains(&key) {
            return String::new();
        }
        let mut tasks: Vec<_> = self.paths[&key].tasks.iter().collect();
        tasks.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        tasks
            .iter()
            .map(|(mk, count)| {
                format!(
                    "{} ({count}, {:.0}%)",
                    super::migrations::task_name(trace, mk),
                    percent(**count as usize, row.total as usize)
                )
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    pub fn rate(&self, row: &HeatRow, scale: &str) -> f64 {
        row.total as f64 * 1e9
            / ((self.map.t_max - self.map.t_min).max(1) as f64 * ns_multiplier(scale) as f64)
    }

    pub fn metrics_row(&self, row: &HeatRow, scale: &str) -> Vec<String> {
        let m = &self.paths[&(row.from.to_string(), row.to.to_string())];
        vec![
            row.label.clone(),
            format!("{:.1}/s", self.rate(row, scale)),
            row.total.to_string(),
            format!("{:.0}%", percent(m.ping, m.events.len())),
            format!("{:.0}%", m.short_share(scale)),
            format!("{:.0}%", m.handoff_share()),
            (m.reverse as i64 - row.total as i64).to_string(),
            format!("{:.0}%", m.primary_share()),
        ]
    }

    pub fn selected_path(&self) -> Option<&HeatRow> {
        let (from, to, _) = self.selection()?;
        self.map
            .rows
            .iter()
            .find(|r| *r.from == from && *r.to == to)
    }

    pub fn selected_events<'a>(
        &self,
        trace: &'a Trace,
    ) -> Vec<&'a btf_core::parser::migrations::Migration> {
        self.events_for(trace, self.selected_task.as_deref())
    }

    fn events_for<'a>(
        &self,
        trace: &'a Trace,
        task: Option<&str>,
    ) -> Vec<&'a btf_core::parser::migrations::Migration> {
        let Some((from, to, bin)) = self.selection() else {
            return Vec::new();
        };
        self.paths
            .get(&(from, to))
            .into_iter()
            .flat_map(|row| &row.events)
            .map(|&i| &trace.migrations[i])
            .filter(|m| bin.is_none_or(|b| self.map.in_bin(m.ns, b)))
            .filter(|m| task.is_none_or(|task| m.merge_key.as_ref() == task))
            .collect()
    }

    pub fn task_rows(&self, trace: &Trace) -> Vec<(String, u32)> {
        let mut rows = BTreeMap::<String, u32>::new();
        for event in self.events_for(trace, None) {
            *rows.entry(event.merge_key.to_string()).or_default() += 1;
        }
        let mut rows: Vec<_> = rows.into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows
    }

    /// The paths shown in time mode (busiest first, top N).
    pub fn shown_paths(&self) -> usize {
        if self.top == 0 || !self.query.trim().is_empty() {
            self.map.rows.len()
        } else {
            self.top.min(self.map.rows.len())
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        if self.matrix {
            let max = self.grid.iter().flatten().copied().max().unwrap_or(0);
            self.cores
                .iter()
                .zip(&self.grid)
                .map(|(c, counts)| Row {
                    label: core_short_name(c),
                    total: counts.iter().sum(),
                    cells: counts.iter().map(|&n| (n, level(n, max))).collect(),
                    hatched: vec![false; counts.len()],
                })
                .collect()
        } else {
            let max = self.map.max_cell();
            self.map.rows[..self.shown_paths()]
                .iter()
                .map(|r| Row {
                    label: r.label.clone(),
                    total: r.total,
                    cells: r.counts.iter().map(|&n| (n, level(n, max))).collect(),
                    hatched: r
                        .counts
                        .iter()
                        .zip(&self.paths[&(r.from.to_string(), r.to.to_string())].handoffs)
                        .map(|(&n, &h)| percent(h as usize, n as usize) >= HANDOFF_THRESHOLD)
                        .collect(),
                })
                .collect()
        }
    }

    /// Column labels for the matrix.
    pub fn columns(&self) -> Vec<String> {
        self.cores.iter().map(|c| core_short_name(c)).collect()
    }

    /// The selected cell's (from core, to core, time window), if it is a
    /// real path. A matrix cell covers the whole scope.
    pub fn selection(&self) -> Option<(String, String, Option<usize>)> {
        let (r, c) = self.selected?;
        if self.matrix {
            if r == c {
                return None;
            }
            Some((self.cores.get(r)?.clone(), self.cores.get(c)?.clone(), None))
        } else {
            let row = self.map.rows[..self.shown_paths()].get(r)?;
            Some((
                row.from.to_string(),
                row.to.to_string(),
                (c < self.map.bins).then_some(c),
            ))
        }
    }

    /// The time window "Focus this window" shows for the selection: the
    /// bin, or (matrix) the span of that path's migrations.
    pub fn focus_window(&self, trace: &Trace) -> Option<(i64, i64)> {
        let (_, _, bin) = self.selection()?;
        if let Some(b) = bin {
            return Some(self.map.bin_range(b));
        }
        let events = self.selected_events(trace);
        Some((events.first()?.ns, events.last()?.ns))
    }

    pub fn selection_tasks(&self, trace: &Trace) -> Vec<(String, u32)> {
        self.task_rows(trace)
            .into_iter()
            .map(|(mk, n)| (super::migrations::task_name(trace, &mk), n))
            .collect()
    }

    pub fn overview(&self, trace: &Trace) -> String {
        let mut tasks = BTreeMap::<&str, u32>::new();
        for row in &self.map.rows {
            for (task, count) in &self.paths[&(row.from.to_string(), row.to.to_string())].tasks {
                *tasks.entry(task).or_default() += count;
            }
        }
        let total = self.map.total();
        let hottest = self.map.rows.iter().max_by_key(|r| r.total);
        let task =
            tasks
                .into_iter()
                .max_by_key(|&(_, count)| count)
                .map_or("—".into(), |(mk, n)| {
                    format!(
                        "{} ({:.0}%)",
                        super::migrations::task_name(trace, mk),
                        percent(n as usize, total as usize)
                    )
                });
        let scale = trace.meta.time_scale();
        let rate: f64 = self.map.rows.iter().map(|r| self.rate(r, scale)).sum();
        let concern = hottest.map_or("None", |r| {
            self.paths[&(r.from.to_string(), r.to.to_string())].concern(r, scale)
        });
        format!("Load balance {} · {total} migrations ({rate:.1}/s) · Most affected {task} · Hottest {} · Concern {concern}",
            self.balance, hottest.map_or("—", |r| r.label.as_str()))
    }

    pub fn path_info(&self, trace: &Trace) -> String {
        let Some(row) = self.selected_path() else {
            return "Select a path or a time bin to inspect its evidence.".into();
        };
        let m = &self.paths[&(row.from.to_string(), row.to.to_string())];
        let scale = trace.meta.time_scale();
        let top = m
            .tasks
            .iter()
            .max_by_key(|&(_, n)| n)
            .map_or("—".into(), |(mk, &n)| {
                format!(
                    "{} ({:.0}%)",
                    super::migrations::task_name(trace, mk),
                    percent(n as usize, m.events.len())
                )
            });
        format!(
            "{} → {}
Rate {:.1}/s · {} migrations
Ping-pong {:.0}% · Median dwell {}
Short dwell {:.0}% · Handoff suspects {} ({:.0}%)
Net {:+} · Top migrating task {top}
Assessment {}
Handoff is inferred from synchronization events.",
            row.from,
            row.to,
            self.rate(row, scale),
            row.total,
            percent(m.ping, m.events.len()),
            m.median().map_or("—".into(), |d| format_time(d, scale)),
            m.short_share(scale),
            m.handoffs.iter().sum::<u32>(),
            m.handoff_share(),
            m.reverse as i64 - row.total as i64,
            m.concern(row, scale)
        )
    }

    /// The headline: totals over the scope.
    pub fn summary(&self) -> String {
        let total = self.map.total();
        let what = if self.bounce_only {
            "lock-bounce migrations"
        } else {
            "migrations"
        };
        if total == 0 {
            return format!("No {what} in scope.");
        }
        let paths = self.map.rows.len();
        let busiest = self
            .map
            .rows
            .iter()
            .max_by_key(|r| r.total)
            .expect("nonempty");
        let mut s = format!(
            "{total} {what} on {paths} core path{} · busiest {} ({})",
            if paths == 1 { "" } else { "s" },
            busiest.label,
            busiest.total
        );
        if !self.matrix && self.shown_paths() < paths {
            s.push_str(&format!(" · showing the top {}", self.shown_paths()));
        }
        s
    }

    /// The selected cell in words, with its tasks.
    pub fn detail(&self, trace: &Trace) -> String {
        let Some((from, to, bin)) = self.selection() else {
            return if self.matrix {
                "Click a cell to see which tasks moved from that source core to that destination."
                    .into()
            } else {
                "Click a cell to see which tasks moved on that core path in that time window."
                    .into()
            };
        };
        let scale = trace.meta.time_scale();
        let path = format!("{}→{}", core_short_name(&from), core_short_name(&to));
        let window = match bin {
            Some(b) => {
                let (lo, hi) = self.map.bin_range(b);
                let o = trace.time_min;
                format!(
                    " · +{} … +{}",
                    format_time(lo - o, scale),
                    format_time(hi - o, scale)
                )
            }
            None => String::new(),
        };
        let tasks = self.selection_tasks(trace);
        let count: u32 = tasks.iter().map(|(_, n)| n).sum();
        if count == 0 {
            return format!("{path}{window} · no migrations");
        }
        let list: Vec<String> = tasks
            .iter()
            .take(8)
            .map(|(name, n)| format!("{name} ({n})"))
            .collect();
        let more = tasks.len().saturating_sub(8);
        format!(
            "{path}{window} · {count} migration{} · {}{}",
            if count == 1 { "" } else { "s" },
            list.join(", "),
            if more > 0 {
                format!(", +{more} more")
            } else {
                String::new()
            }
        )
    }

    /// The AI evidence: the scope, the busiest paths with their bins, and
    /// the selected cell.
    pub fn evidence(&self, trace: &Trace, context: &str) -> String {
        let scale = trace.meta.time_scale();
        let mut e = vec![
            format!(
                "Trace: {context} · Inspector scope: {} [{}–{} {}]",
                self.scope_label, self.map.t_min, self.map.t_max, scale
            ),
            format!(
                "Filters: task {:?}, direction {}, path {:?}, lock-bounce only {}",
                self.query,
                ["All", "Egress", "Ingress"][self.direction.min(2)],
                self.path_filter,
                self.bounce_only
            ),
            self.overview(trace),
            "Evidence quality: Measured".into(),
            format!("Core migration heatmap: {}", self.summary()),
            format!(
                "Time bins: {} of {} each, from +0 to +{}",
                self.map.bins,
                format_time(
                    (self.map.t_max - self.map.t_min) / self.map.bins.max(1) as i64,
                    scale
                ),
                format_time(self.map.t_max - self.map.t_min, scale)
            ),
            "Busiest core paths (path: total; per-bin counts):".into(),
        ];
        for r in self.map.rows.iter().take(15) {
            let bins: Vec<String> = r.counts.iter().map(u32::to_string).collect();
            e.push(format!("- {}: {}; {}", r.label, r.total, bins.join(" ")));
        }
        if self.selection().is_some() {
            e.push(format!("Selected cell: {}", self.detail(trace)));
            e.push(self.path_info(trace));
            if let Some(task) = &self.selected_task {
                e.push(format!(
                    "Selected task: {}",
                    super::migrations::task_name(trace, task)
                ));
            }
        }
        e.join("\n")
    }
}

fn load_balance(trace: &Trace, lo: i64, hi: i64) -> String {
    let span = (hi - lo).max(1) as f64;
    let pcts: Vec<_> = trace
        .core_names
        .iter()
        .map(|core| {
            let busy: i64 = trace
                .core_segs
                .get(core)
                .into_iter()
                .flatten()
                .filter(|s| {
                    let (_, _, name) =
                        btf_core::format::task_name::parse_task_name(trace.seg_task(s));
                    !name.eq_ignore_ascii_case("tick")
                        && !btf_core::format::task_name::is_idle_task_name(&name)
                })
                .map(|s| s.end.min(hi).saturating_sub(s.start.max(lo)).max(0))
                .sum();
            busy as f64 * 100.0 / span
        })
        .collect();
    btf_analysis::findings::load_balance_metrics(&pcts).map_or("Not evaluated".into(), |m| {
        let status = if m.score < 70.0 {
            "Uneven"
        } else if m.stddev > 30.0 {
            "Check imbalance"
        } else {
            "Balanced"
        };
        format!("{status} ({:.0}%, σ {:.0}%)", m.score, m.stddev)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = "#timeScale ns\n\
        0,Core_0,0,T,A,0,resume,\n0,Core_1,0,T,B,0,resume,\n\
        100,Core_0,0,T,A,0,preempt,\n120,Core_1,0,T,B,0,preempt,\n\
        125,Core_0,0,T,B,0,resume,\n140,Core_0,0,T,B,0,preempt,\n\
        150,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n\
        260,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n";

    #[test]
    fn levels_scale_with_the_busiest_cell() {
        assert_eq!(level(0, 10), 0);
        assert_eq!(level(1, 10), 1);
        assert_eq!(level(10, 10), LEVELS);
        assert_eq!(level(6, 10), 3);
        assert_eq!(default_top(4), 0);
        assert_eq!(default_top(16), 10);
    }

    #[test]
    fn cells_select_paths_and_windows_and_name_their_tasks() {
        let t = Trace::from_text(TRACE);
        let mut v = HeatmapView::new(&t, None);
        assert!(!v.matrix && !v.has_bounces);
        let rows = v.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].label.as_str(), rows[0].total), ("c1→c0", 2));
        assert_eq!(rows[0].cells.len(), HEATMAP_BINS);
        assert!(v
            .summary()
            .starts_with("3 migrations on 2 core paths · busiest c1→c0 (2)"));
        assert!(v.detail(&t).starts_with("Click a cell"));

        // A's 200 migration lands in bin 21 of 32 (300 / 32 per bin).
        let bin = v.map.bin_of(200);
        v.selected = Some((0, bin));
        let (lo, hi) = v.focus_window(&t).unwrap();
        assert!(lo <= 200 && 200 < hi);
        assert_eq!(v.selection_tasks(&t).len(), 1);
        assert!(v.detail(&t).contains("c1→c0 · +"), "{}", v.detail(&t));
        assert!(v.detail(&t).contains("1 migration · "));
        assert!(v.evidence(&t, "t").contains("- c1→c0: 2;"));

        v.top = 5;
        assert_eq!(v.shown_paths(), 2, "fewer paths than the limit");

        v.matrix = true;
        v.selected = Some((1, 0));
        assert_eq!(v.rows()[1].cells[0].0, 2, "Core_1 → Core_0");
        assert_eq!(v.columns(), ["c0", "c1"]);
        assert_eq!(v.focus_window(&t), Some((120, 200)), "the path's span");
        v.selected = Some((0, 0));
        assert_eq!(v.selection(), None, "the diagonal is not a path");

        v.bounce_only = true;
        v.refresh(&t);
        assert_eq!(v.summary(), "No lock-bounce migrations in scope.");
        assert!(v.selected.is_none());
    }
}
