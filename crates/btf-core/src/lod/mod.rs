//! Level-of-detail (LOD) storage for timeline rows (TODO §7).
//!
//! Each level greedily merges consecutive spans into *groups* no wider than
//! the level's `width` (trace time units), recording the time actually
//! covered (`busy`) and the color that covered the most of it. Widths grow
//! ×4 per level, and a level is only stored when it has at most ¾ of the
//! previous stored level's groups — so total memory stays under 4× the raw
//! span count even for sparse rows whose gaps defeat merging.
//!
//! Selection is viewport-aware and deterministic: for `units_per_px`, the
//! renderer takes the coarsest level whose groups are at most ~2 px wide,
//! which bounds the groups it draws by the pixel width rather than by
//! segment count (the "no O(total segments) per frame" contract).

use std::ops::Range;

use crate::index::RowSpans;

/// A range of group indices inside one [`LodLevel`] — deliberately a
/// different type from [`crate::index::RawRange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LodRange(Range<usize>);

impl LodRange {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One merged group: covers `[start, end)`, of which `busy` units were
/// actually spanned, mostly by color `color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LodGroup {
    pub start: i64,
    pub end: i64,
    pub busy: i64,
    pub color: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LodLevel {
    width: i64,
    starts: Vec<i64>,
    ends: Vec<i64>,
    busy: Vec<i64>,
    colors: Vec<u32>,
    max_end: Vec<i64>,
}

impl LodLevel {
    /// Maximum group width (trace units).
    pub fn width(&self) -> i64 {
        self.width
    }

    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// Groups that may intersect `[lo, hi)` — same contract as
    /// [`RowSpans::visible`].
    pub fn visible(&self, lo: i64, hi: i64) -> LodRange {
        let first = self.max_end.partition_point(|&e| e <= lo);
        let last = self.starts.partition_point(|&s| s < hi);
        LodRange(first..last.max(first))
    }

    pub fn groups(&self, range: &LodRange) -> impl Iterator<Item = LodGroup> + '_ {
        range.0.clone().map(|i| LodGroup {
            start: self.starts[i],
            end: self.ends[i],
            busy: self.busy[i],
            color: self.colors[i],
        })
    }

    /// Merges `items` (sorted by start) into groups at most `width` wide.
    fn merge(width: i64, items: impl Iterator<Item = LodGroup>) -> LodLevel {
        let mut level = LodLevel {
            width,
            starts: Vec::new(),
            ends: Vec::new(),
            busy: Vec::new(),
            colors: Vec::new(),
            max_end: Vec::new(),
        };
        let mut cur: Option<(LodGroup, i64)> = None; // (group, best color busy)
        let flush = |g: LodGroup, level: &mut LodLevel| {
            let running = level.max_end.last().copied().unwrap_or(i64::MIN).max(g.end);
            level.starts.push(g.start);
            level.ends.push(g.end);
            level.busy.push(g.busy);
            level.colors.push(g.color);
            level.max_end.push(running);
        };
        for item in items {
            cur = Some(match cur {
                Some((mut g, best)) if item.end.max(g.end) - g.start <= width => {
                    g.end = g.end.max(item.end);
                    g.busy += item.busy;
                    // Dominant color: the member contributing the most time
                    // (ties keep the earlier member — deterministic).
                    if item.busy > best {
                        g.color = item.color;
                        (g, item.busy)
                    } else {
                        (g, best)
                    }
                }
                Some((g, _)) => {
                    flush(g, &mut level);
                    (item, item.busy)
                }
                None => (item, item.busy),
            });
        }
        if let Some((g, _)) = cur {
            flush(g, &mut level);
        }
        level
    }

    fn items(&self) -> impl Iterator<Item = LodGroup> + '_ {
        self.groups(&LodRange(0..self.len()))
    }
}

/// The stored LOD levels of one row, finest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowLod {
    levels: Vec<LodLevel>,
}

/// Width growth factor between levels.
const LEVEL_FACTOR: i64 = 4;

impl RowLod {
    /// Builds the pyramid for `spans`. The first width is 4× the row's mean
    /// span-plus-gap length (below that, raw spans are already ~1 group
    /// each); rows with fewer than 64 spans get no levels (raw is cheap).
    pub fn build(spans: &RowSpans) -> RowLod {
        let n = spans.len();
        let Some((lo, hi)) = spans.extent() else {
            return RowLod::default();
        };
        if n < 64 {
            return RowLod::default();
        }
        let extent = (hi - lo).max(1);
        let mut width = (extent / n as i64).max(1) * LEVEL_FACTOR;
        let raw = spans.spans(&spans.all()).map(|(s, e, c)| LodGroup {
            start: s,
            end: e,
            busy: e - s,
            color: c,
        });
        let mut levels: Vec<LodLevel> = Vec::new();
        let mut current = LodLevel::merge(width, raw);
        let mut prev_len = n;
        loop {
            let len = current.len();
            if len * 4 <= prev_len * 3 {
                prev_len = len;
                levels.push(current.clone());
            }
            if len <= 1 || width >= extent {
                break;
            }
            width = width.saturating_mul(LEVEL_FACTOR);
            current = LodLevel::merge(width, current.items());
        }
        RowLod { levels }
    }

    pub fn levels(&self) -> &[LodLevel] {
        &self.levels
    }

    /// The coarsest level whose groups are at most `2 × units_per_px` wide,
    /// or `None` when even the finest level is coarser than that (then raw
    /// spans are the right choice).
    pub fn pick(&self, units_per_px: f64) -> Option<&LodLevel> {
        let limit = 2.0 * units_per_px;
        self.levels
            .iter()
            .rev()
            .find(|level| level.width as f64 <= limit)
    }

    /// Total groups stored across all levels (memory accounting).
    pub fn stored_groups(&self) -> usize {
        self.levels.iter().map(LodLevel::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dense_row(n: i64) -> RowSpans {
        // Alternating 7-unit busy / 3-unit idle, two colors.
        RowSpans::new(
            (0..n)
                .map(|i| (i * 10, i * 10 + 7, (i % 2) as u32))
                .collect(),
        )
    }

    #[test]
    fn levels_conserve_busy_time_and_shrink() {
        let row = dense_row(10_000);
        let lod = RowLod::build(&row);
        assert!(lod.levels().len() >= 3);
        let total: i64 = 10_000 * 7;
        let mut prev = row.len();
        for level in lod.levels() {
            let busy: i64 = level
                .groups(&level.visible(i64::MIN, i64::MAX))
                .map(|g| g.busy)
                .sum();
            assert_eq!(
                busy,
                total,
                "busy time conserved at width {}",
                level.width()
            );
            assert!(level.len() * 4 <= prev * 3);
            assert!(level
                .groups(&level.visible(i64::MIN, i64::MAX))
                .all(|g| g.end - g.start <= level.width()));
            prev = level.len();
        }
        assert!(lod.stored_groups() <= 4 * row.len());
    }

    #[test]
    fn pick_bounds_groups_by_pixels_not_segments() {
        let row = dense_row(1_000_000); // 10M units
        let lod = RowLod::build(&row);
        let width_px = 1000.0;
        let upx = 10_000_000.0 / width_px;
        let level = lod.pick(upx).expect("a level fits a full zoom-out");
        let visible = level.visible(0, 10_000_000);
        assert!(
            visible.len() <= 8 * width_px as usize,
            "{} groups",
            visible.len()
        );
        // Zoomed far in, raw spans are the right choice.
        assert!(lod.pick(1.0).is_none());
    }

    #[test]
    fn sparse_rows_do_not_blow_up_memory() {
        // Short spans separated by huge, growing gaps: merging rarely helps.
        let row = RowSpans::new(
            (0..5_000i64)
                .map(|i| (i * i * 1000, i * i * 1000 + 1, 0))
                .collect(),
        );
        let lod = RowLod::build(&row);
        assert!(lod.stored_groups() <= 4 * row.len());
    }

    #[test]
    fn small_rows_have_no_levels() {
        assert!(RowLod::build(&dense_row(10)).levels().is_empty());
    }
}
