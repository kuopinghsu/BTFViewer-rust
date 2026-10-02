//! Core Migration Heatmap (V1 Migration & Corridor Inspector, heatmap
//! view): core paths × time bins, or a source × destination matrix on
//! many-core traces. The counts come from `btf_analysis::migration`; this
//! module only orders, filters and colours them.

use btf_analysis::migration::{
    core_short_name, heatmap_cell_tasks, migration_heatmap, migration_matrix, Heatmap,
    HEATMAP_BINS, HEATMAP_MATRIX_CORE_THRESHOLD,
};
use btf_core::format::time::format_time;
use btf_core::trace::Trace;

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

#[derive(Debug, Clone, PartialEq)]
pub struct HeatmapView {
    /// Source × destination matrix instead of paths × time.
    pub matrix: bool,
    pub top: usize,
    pub bounce_only: bool,
    /// The trace has lock-bounce migrations (else the filter is hidden).
    pub has_bounces: bool,
    pub scope: Option<(i64, i64)>,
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
            map: migration_heatmap(trace, scope, HEATMAP_BINS, false),
            cores: Vec::new(),
            grid: Vec::new(),
            selected: None,
        };
        v.refresh(trace);
        v
    }

    /// Recomputes the counts after an option change (drops the selection).
    pub fn refresh(&mut self, trace: &Trace) {
        self.map = migration_heatmap(trace, self.scope, HEATMAP_BINS, self.bounce_only);
        (self.cores, self.grid) = migration_matrix(trace, self.scope, self.bounce_only);
        self.selected = None;
    }

    /// The paths shown in time mode (busiest first, top N).
    pub fn shown_paths(&self) -> usize {
        match self.top {
            0 => self.map.rows.len(),
            n => n.min(self.map.rows.len()),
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
                })
                .collect()
        }
    }

    /// Column labels: destination cores (matrix) or none (time bins).
    pub fn columns(&self) -> Vec<String> {
        if self.matrix {
            self.cores.iter().map(|c| core_short_name(c)).collect()
        } else {
            Vec::new()
        }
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
            (c < self.map.bins).then(|| (row.from.to_string(), row.to.to_string(), Some(c)))
        }
    }

    /// The time window "Focus this window" shows for the selection: the
    /// bin, or (matrix) the span of that path's migrations.
    pub fn focus_window(&self, trace: &Trace) -> Option<(i64, i64)> {
        let (from, to, bin) = self.selection()?;
        if let Some(b) = bin {
            return Some(self.map.bin_range(b));
        }
        let times: Vec<i64> = trace
            .migrations
            .iter()
            .filter(|m| {
                *m.from_core == *from
                    && *m.to_core == *to
                    && self.scope.is_none_or(|(lo, hi)| (lo..=hi).contains(&m.ns))
                    && (!self.bounce_only || trace.lock_bounce_migration_ns.contains(&m.ns))
            })
            .map(|m| m.ns)
            .collect();
        Some((*times.first()?, *times.last()?))
    }

    /// The selected cell's tasks: `(display name, migrations)`.
    pub fn selection_tasks(&self, trace: &Trace) -> Vec<(String, u32)> {
        let Some((from, to, bin)) = self.selection() else {
            return Vec::new();
        };
        heatmap_cell_tasks(trace, &self.map, &from, &to, bin, self.bounce_only)
            .into_iter()
            .map(|(mk, n)| (super::migrations::task_name(trace, &mk), n))
            .collect()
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
        let busiest = &self.map.rows[0];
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
            format!("Trace: {context}"),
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
        }
        e.join("\n")
    }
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
