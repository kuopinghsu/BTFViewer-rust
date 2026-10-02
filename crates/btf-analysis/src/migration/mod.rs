//! Core-migration analysis — migration counts, paths, ping-pong detection,
//! core pairs. Consumed by Statistics, the desktop Migration & Corridor
//! Inspector view model, and AI (never recomputed by those consumers).

use btf_core::parser::migrations::Migration;
use btf_core::parser::Sym;
use btf_core::trace::Trace;

use crate::sections::Target;

/// The migrations of one task, or into and out of one core, inside an
/// optional `lo..=hi` window (TODO §14, contextual Migration analysis).
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationProfile<'a> {
    /// In time order.
    pub migrations: Vec<&'a Migration>,
    /// Cores the migrations touch, in order of first appearance.
    pub cores: Vec<Sym>,
    /// For a core: migrations onto it (the rest leave it). For a task: 0.
    pub incoming: usize,
    /// Most frequent merge key, ties to the first seen.
    pub busiest_task: Option<(Sym, usize)>,
    /// Most frequent (from, to) pair, ties to the first seen.
    pub busiest_corridor: Option<((Sym, Sym), usize)>,
    /// Median of the gaps between leaving one core and resuming on the
    /// next (mean of the two middle values for an even count).
    pub median_gap: Option<i64>,
    /// Migrations that follow a cross-core mutex hold.
    pub lock_bounces: usize,
}

fn busiest<T: PartialEq>(keys: impl Iterator<Item = T>) -> Option<(T, usize)> {
    let mut seen: Vec<(T, usize)> = Vec::new();
    for k in keys {
        match seen.iter_mut().find(|(s, _)| *s == k) {
            Some((_, n)) => *n += 1,
            None => seen.push((k, 1)),
        }
    }
    let mut best: Option<(T, usize)> = None;
    for (k, n) in seen {
        if best.as_ref().map_or(true, |(_, b)| n > *b) {
            best = Some((k, n));
        }
    }
    best
}

pub fn migration_profile<'a>(
    trace: &'a Trace,
    target: &Target,
    scope: Option<(i64, i64)>,
) -> MigrationProfile<'a> {
    let migrations: Vec<&Migration> = trace
        .migrations
        .iter()
        .filter(|m| scope.map_or(true, |(lo, hi)| (lo..=hi).contains(&m.ns)))
        .filter(|m| match target {
            Target::Task(mk) => *m.merge_key == **mk,
            Target::Core(c) => *m.from_core == **c || *m.to_core == **c,
        })
        .collect();
    let mut cores: Vec<Sym> = Vec::new();
    for m in &migrations {
        for c in [&m.from_core, &m.to_core] {
            if !cores.contains(c) {
                cores.push(c.clone());
            }
        }
    }
    let incoming = match target {
        Target::Core(c) => migrations.iter().filter(|m| *m.to_core == **c).count(),
        Target::Task(_) => 0,
    };
    let mut gaps: Vec<i64> = migrations.iter().map(|m| m.gap_ns).collect();
    gaps.sort_unstable();
    let n = gaps.len();
    MigrationProfile {
        cores,
        incoming,
        busiest_task: busiest(migrations.iter().map(|m| m.merge_key.clone())),
        busiest_corridor: busiest(
            migrations
                .iter()
                .map(|m| (m.from_core.clone(), m.to_core.clone())),
        ),
        median_gap: (n > 0).then(|| (gaps[(n - 1) / 2] + gaps[n / 2]) / 2),
        lock_bounces: migrations
            .iter()
            .filter(|m| trace.lock_bounce_migration_ns.contains(&m.ns))
            .count(),
        migrations,
    }
}

/// V1 `_core_short_name`: `Core_3` → `c3`; other names unchanged.
pub fn core_short_name(core: &str) -> String {
    match core.strip_prefix("Core_") {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("c{n}"),
        _ => core.to_string(),
    }
}

/// Time bins of the migration heatmap (V1 `time_bins` default).
pub const HEATMAP_BINS: usize = 32;
/// Above this many cores V1 draws a source × destination matrix instead
/// of core-pair rows (`_MIGRATION_HEATMAP_MATRIX_CORE_THRESHOLD`).
pub const HEATMAP_MATRIX_CORE_THRESHOLD: usize = 16;

/// One core path (source → destination) of the heatmap.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatRow {
    pub from: Sym,
    pub to: Sym,
    /// e.g. `c0→c1`.
    pub label: String,
    /// Migrations per time bin.
    pub counts: Vec<u32>,
    pub total: u32,
}

/// Core-path rows × time bins (V1 `_migration_heatmap_data`), only paths
/// with at least one migration, busiest first (ties in core order).
#[derive(Debug, Clone, PartialEq)]
pub struct Heatmap {
    pub t_min: i64,
    pub t_max: i64,
    pub bins: usize,
    pub rows: Vec<HeatRow>,
}

impl Heatmap {
    fn bin_width(&self) -> f64 {
        (self.t_max - self.t_min).max(1) as f64 / self.bins as f64
    }

    /// V1 `_heatmap_bin_range`: `[lo, hi)`, the last bin ending at `t_max`.
    pub fn bin_range(&self, bin: usize) -> (i64, i64) {
        let w = self.bin_width();
        let lo = (self.t_min as f64 + bin as f64 * w) as i64;
        let hi = if bin + 1 >= self.bins {
            self.t_max
        } else {
            (self.t_min as f64 + (bin + 1) as f64 * w) as i64
        };
        (lo, hi)
    }

    /// V1 `_migration_ns_in_bin`: half-open, the last bin closed.
    pub fn in_bin(&self, ns: i64, bin: usize) -> bool {
        let (lo, hi) = self.bin_range(bin);
        ns >= lo && (ns < hi || (bin + 1 >= self.bins && ns <= hi))
    }

    /// V1 `_heatmap_bin_index_for_ns` (re-checks the next bin when the
    /// float division lands on a boundary).
    pub fn bin_of(&self, ns: i64) -> usize {
        let raw = ((ns - self.t_min) as f64 / self.bin_width()).max(0.0) as usize;
        let bi = raw.min(self.bins - 1);
        [bi, bi + 1]
            .into_iter()
            .find(|&b| b < self.bins && self.in_bin(ns, b))
            .unwrap_or(bi)
    }

    /// All migrations counted.
    pub fn total(&self) -> u32 {
        self.rows.iter().map(|r| r.total).sum()
    }

    /// The largest cell count (colour scale maximum).
    pub fn max_cell(&self) -> u32 {
        self.rows
            .iter()
            .flat_map(|r| r.counts.iter().copied())
            .max()
            .unwrap_or(0)
    }
}

fn scoped_migrations(
    trace: &Trace,
    scope: Option<(i64, i64)>,
    bounce_only: bool,
) -> impl Iterator<Item = &Migration> {
    trace
        .migrations
        .iter()
        .filter(move |m| scope.map_or(true, |(lo, hi)| (lo..=hi).contains(&m.ns)))
        .filter(move |m| !bounce_only || trace.lock_bounce_migration_ns.contains(&m.ns))
}

/// The core-path × time-bin heatmap over `scope` (whole trace if `None`).
/// `bounce_only` keeps migrations that follow a cross-core mutex hold.
pub fn migration_heatmap(
    trace: &Trace,
    scope: Option<(i64, i64)>,
    bins: usize,
    bounce_only: bool,
) -> Heatmap {
    let (t_min, t_max) = scope.unwrap_or((trace.time_min, trace.time_max));
    let mut map = Heatmap {
        t_min,
        t_max,
        bins: bins.max(1),
        rows: Vec::new(),
    };
    let cores = &trace.core_names;
    let mut rows: Vec<HeatRow> = Vec::new();
    for fc in cores {
        for tc in cores {
            if fc != tc {
                rows.push(HeatRow {
                    from: fc.as_str().into(),
                    to: tc.as_str().into(),
                    label: format!("{}→{}", core_short_name(fc), core_short_name(tc)),
                    counts: vec![0; map.bins],
                    total: 0,
                });
            }
        }
    }
    let n = cores.len();
    let core_idx = |c: &str| cores.iter().position(|x| x == c);
    for m in scoped_migrations(trace, scope, bounce_only) {
        let (Some(f), Some(t)) = (core_idx(&m.from_core), core_idx(&m.to_core)) else {
            continue;
        };
        if f == t {
            continue;
        }
        let row = f * (n - 1) + if t > f { t - 1 } else { t };
        let b = map.bin_of(m.ns);
        rows[row].counts[b] += 1;
        rows[row].total += 1;
    }
    rows.retain(|r| r.total > 0);
    rows.sort_by_key(|r| std::cmp::Reverse(r.total));
    map.rows = rows;
    map
}

/// Source × destination core counts (V1 `_migration_heatmap_matrix`):
/// `(cores, grid[from][to])`.
pub fn migration_matrix(
    trace: &Trace,
    scope: Option<(i64, i64)>,
    bounce_only: bool,
) -> (Vec<String>, Vec<Vec<u32>>) {
    let cores: Vec<String> = trace.core_names.iter().map(|c| c.to_string()).collect();
    let n = cores.len();
    let mut grid = vec![vec![0u32; n]; n];
    for m in scoped_migrations(trace, scope, bounce_only) {
        let f = cores.iter().position(|c| **c == *m.from_core);
        let t = cores.iter().position(|c| **c == *m.to_core);
        if let (Some(f), Some(t)) = (f, t) {
            if f != t {
                grid[f][t] += 1;
            }
        }
    }
    (cores, grid)
}

/// The tasks behind one heatmap cell (V1 `_merge_keys_for_heatmap_cell`):
/// `(merge key, migrations)`, most first; `bin = None` covers the scope.
pub fn heatmap_cell_tasks(
    trace: &Trace,
    map: &Heatmap,
    from: &str,
    to: &str,
    bin: Option<usize>,
    bounce_only: bool,
) -> Vec<(Sym, u32)> {
    let mut out: Vec<(Sym, u32)> = Vec::new();
    for m in scoped_migrations(trace, Some((map.t_min, map.t_max)), bounce_only) {
        if *m.from_core != *from || *m.to_core != *to {
            continue;
        }
        if bin.is_some_and(|b| !map.in_bin(m.ns, b)) {
            continue;
        }
        match out.iter_mut().find(|(k, _)| *k == m.merge_key) {
            Some((_, n)) => *n += 1,
            None => out.push((m.merge_key.clone(), 1)),
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_heatmap_bins_core_paths_like_v1() {
        let t = Trace::from_text(TRACE);
        assert_eq!(core_short_name("Core_12"), "c12");
        assert_eq!(core_short_name("CPU0"), "CPU0");
        let map = migration_heatmap(&t, None, 4, false);
        assert_eq!((map.t_min, map.t_max, map.bins), (0, 300, 4));
        let labels: Vec<&str> = map.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            ["c1→c0", "c0→c1"],
            "busiest first, empty paths dropped"
        );
        assert_eq!(map.rows[0].total, 2);
        assert_eq!(map.rows[1].total, 1);
        assert_eq!(map.total(), 3);
        // A c0→c1 at 100, B c1→c0 at 120, A c1→c0 at 200; 75-unit bins.
        assert_eq!(map.rows[0].counts, [0, 1, 1, 0], "{:?}", map.rows);
        assert_eq!(map.rows[1].counts, [0, 1, 0, 0]);
        assert_eq!(map.bin_range(0), (0, 75));
        assert_eq!(map.bin_range(3), (225, 300));
        assert_eq!(map.bin_of(300), 3, "the last bin is closed");
        assert_eq!(map.bin_of(75), 1);
        assert_eq!(map.max_cell(), 1);

        let back = heatmap_cell_tasks(&t, &map, "Core_1", "Core_0", None, false);
        assert_eq!(back.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [1, 1]);
        let in_bin = heatmap_cell_tasks(&t, &map, "Core_1", "Core_0", Some(2), false);
        assert_eq!(in_bin.len(), 1, "only A's 200");
        assert!(heatmap_cell_tasks(&t, &map, "Core_0", "Core_1", Some(0), false).is_empty());

        let (cores, grid) = migration_matrix(&t, None, false);
        assert_eq!(cores, ["Core_0", "Core_1"]);
        assert_eq!(grid, [[0, 1], [2, 0]]);
        let scoped = migration_heatmap(&t, Some((150, 300)), 4, false);
        assert_eq!(scoped.total(), 1);
        assert!(
            migration_heatmap(&t, None, 4, true).rows.is_empty(),
            "no bounces"
        );
    }

    const TRACE: &str = "#timeScale ns\n\
        0,Core_0,0,T,A,0,resume,\n0,Core_1,0,T,B,0,resume,\n\
        100,Core_0,0,T,A,0,preempt,\n120,Core_1,0,T,B,0,preempt,\n\
        125,Core_0,0,T,B,0,resume,\n140,Core_0,0,T,B,0,preempt,\n\
        150,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n\
        260,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n";

    #[test]
    fn a_task_or_core_profile_counts_its_migrations_in_scope() {
        let t = Trace::from_text(TRACE);
        assert_eq!(t.migrations.len(), 3, "{:?}", t.migrations);
        let a = t.migrations[0].merge_key.clone();

        let p = migration_profile(&t, &Target::Task(a.to_string()), None);
        assert_eq!(
            p.migrations.iter().map(|m| m.ns).collect::<Vec<_>>(),
            [100, 200]
        );
        assert_eq!(p.cores, [Sym::from("Core_0"), Sym::from("Core_1")]);
        assert_eq!(p.incoming, 0);
        assert_eq!(
            p.busiest_corridor,
            Some((("Core_0".into(), "Core_1".into()), 1))
        );
        assert_eq!(p.median_gap, Some(55), "gaps 50 and 60");

        let core = migration_profile(&t, &Target::Core("Core_0".into()), None);
        assert_eq!(core.migrations.len(), 3);
        assert_eq!(core.incoming, 2);
        assert_eq!(core.busiest_task, Some((a.clone(), 2)));
        assert_eq!(core.median_gap, Some(50), "gaps 5, 50, 60");

        let scoped = migration_profile(&t, &Target::Task(a.to_string()), Some((150, 400)));
        assert_eq!(scoped.migrations.len(), 1);
        let none = migration_profile(&t, &Target::Task(a.to_string()), Some((400, 500)));
        assert!(none.migrations.is_empty());
        assert_eq!((none.median_gap, none.busiest_corridor), (None, None));
    }
}
