//! CPU Load uses the original desktop viewer's 1024 fixed, trace-wide bins.
//! Zoom and pan change which bins are shown, not the measurement window.
use btf_core::index::TimelineIndex;

use crate::timeline::{Overlays, Theme, Viewport};

const BIN_COUNT: usize = 1024;
pub const TOTAL_COLOR: [u8; 3] = [76, 175, 80];

pub fn core_color(name: &str) -> [u8; 3] {
    const PALETTE: [u32; 16] = [
        0xff9933, 0x33bbff, 0x66ff88, 0xff66aa, 0xffee44, 0xbb77ff, 0x44ffee, 0xff5555, 0xaaddff,
        0xffbb55, 0x88ff44, 0xff88dd, 0x55ddbb, 0xffaa77, 0x99bbff, 0xddff77,
    ];
    let rgb = name
        .strip_prefix("Core_")
        .and_then(|number| number.parse::<usize>().ok())
        .map_or(0xaaaaaa, |number| PALETTE[number % PALETTE.len()]);
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]
}

#[derive(Default)]
pub struct CpuLoad {
    pub collapsed: Vec<bool>,
    overall: Vec<Vec<f32>>,
    total: Vec<f32>,
    selected: Option<u32>,
    per_core_task: Vec<Vec<f32>>,
}

impl CpuLoad {
    pub fn prepare(&mut self, index: &TimelineIndex, selected: Option<u32>) {
        self.collapsed.resize(index.core_rows.len(), false);
        if selected.is_none() && self.total.is_empty() {
            self.overall = (0..index.core_rows.len())
                .map(|core| Self::compute(index, core, None))
                .collect();
            let cores = self.overall.len().max(1) as f32;
            self.total = (0..BIN_COUNT)
                .map(|bin| self.overall.iter().map(|row| row[bin]).sum::<f32>() / cores)
                .collect();
        }
        if selected != self.selected {
            self.per_core_task = selected.map_or_else(Vec::new, |task| {
                (0..index.core_rows.len())
                    .map(|core| Self::compute(index, core, Some(task)))
                    .collect()
            });
            self.selected = selected;
        }
    }

    fn compute(index: &TimelineIndex, core: usize, task: Option<u32>) -> Vec<f32> {
        let core_row = &index.core_rows[core];
        let row = match task {
            // Core timeline sub-rows omit TICK, but an explicitly locked
            // TICK still contributes to the selected task's CPU graph.
            Some(task)
                if !index
                    .task_is_system
                    .get(task as usize)
                    .copied()
                    .unwrap_or(false) =>
            {
                let Some(row) = index.core_task_rows[core]
                    .iter()
                    .find(|row| row.color == Some(task))
                else {
                    return vec![0.0; BIN_COUNT];
                };
                row
            }
            _ => core_row,
        };
        let origin = index.time_min as i128;
        let span = (index.time_max as i128 - origin).max(1) as f64;
        let scale = BIN_COUNT as f64 / span;
        let mut partial = [0.0; BIN_COUNT];
        let mut delta = [0.0; BIN_COUNT + 1];
        for (start, end, color) in row.spans.spans(&row.spans.all()) {
            let include = task.map_or_else(
                || {
                    let id = color as usize;
                    !index.task_is_system.get(id).copied().unwrap_or(false)
                        && !index.task_rows.get(id).is_some_and(|row| {
                            row.key
                                .rsplit('\0')
                                .next()
                                .is_some_and(|name| name.eq_ignore_ascii_case("TICK"))
                        })
                },
                |task| task == color,
            );
            if !include {
                continue;
            }
            let start = ((start as i128 - origin) as f64 * scale).clamp(0.0, BIN_COUNT as f64);
            let end = ((end as i128 - origin) as f64 * scale).clamp(start, BIN_COUNT as f64);
            if end <= start {
                continue;
            }
            let first = start as usize;
            let last = end.ceil() as usize - 1;
            if first == last {
                partial[first] += end - start;
            } else {
                partial[first] += first as f64 + 1.0 - start;
                partial[last] += end - last as f64;
                delta[first + 1] += 1.0;
                delta[last] -= 1.0;
            }
        }
        let mut full = 0.0;
        partial
            .iter()
            .zip(delta)
            .map(|(&edge, change)| {
                full += change;
                (edge + full).clamp(0.0, 1.0) as f32
            })
            .collect()
    }

    pub fn bins(&self, core: Option<usize>) -> &[f32] {
        match (core, self.selected) {
            (None, _) => &self.total,
            (Some(core), None) => &self.overall[core],
            (Some(core), Some(_)) => &self.per_core_task[core],
        }
    }
}

pub fn bin_at(index: &TimelineIndex, time: f64) -> usize {
    let span = (index.time_max as i128 - index.time_min as i128).max(1) as f64;
    (((time - index.time_min as f64) * (BIN_COUNT as f64 / span)) as usize).min(BIN_COUNT - 1)
}

pub fn average(index: &TimelineIndex, bins: &[f32], lo: f64, hi: f64) -> f32 {
    let bins = &bins[bin_at(index, lo)..=bin_at(index, hi)];
    bins.iter().sum::<f32>() / bins.len() as f32
}

#[allow(clippy::too_many_arguments)]
pub fn draw_row(
    index: &TimelineIndex,
    bins: &[f32],
    color: [u8; 3],
    vp: &Viewport,
    overlays: &Overlays,
    theme: &Theme,
    width: u32,
    height: u32,
    buf: &mut [u8],
) {
    for x in 0..width {
        let time = vp.time_at(x as f64, width);
        let load = bins[bin_at(index, time)];
        let bar = if load > 0.001 {
            ((height as f32 * load) as u32).max(1)
        } else {
            0
        };
        let selected = overlays
            .selection
            .is_some_and(|(lo, hi)| (lo..hi).contains(&time));
        for y in 0..height {
            let mut rgb = if y >= height - bar {
                color
            } else if y % (height / 4).max(1) == 0 && x % 3 == 0 {
                theme.grid
            } else {
                theme.strip
            };
            if selected {
                rgb =
                    std::array::from_fn(|i| ((rgb[i] as u16 * 3 + theme.load[i] as u16) / 4) as u8);
            }
            put(buf, width, x, y, rgb);
        }
    }
    for (time, color, dashed) in overlays
        .marks
        .iter()
        .map(|&(t, a)| (t, if a { theme.annotation } else { theme.bookmark }, a))
        .chain(overlays.cursors.iter().map(|&t| (t, theme.cursor, false)))
    {
        let x = vp.x_of(time, width).round() as i64;
        if (0..width as i64).contains(&x) {
            for y in 0..height {
                if !dashed || y % 7 < 4 {
                    put(buf, width, x as u32, y, color);
                }
            }
        }
    }
}

fn put(buf: &mut [u8], width: u32, x: u32, y: u32, rgb: [u8; 3]) {
    let pixel = (y as usize * width as usize + x as usize) * 4;
    buf[pixel..pixel + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_core::index::{RowSpans, TimelineRow};

    #[test]
    fn aggregate_excludes_idle_and_tick_but_explicit_task_load_does_not() {
        let mut index = TimelineIndex::from_trace(&btf_core::trace::Trace::from_text(
            include_str!("../../tests/traces/smp_basic.btf"),
        ));
        index.time_min = 10;
        index.time_max = 1034;
        index.task_is_system = vec![false, true, true];
        index.core_rows = vec![
            TimelineRow::new(
                "Core_0".into(),
                "Core_0".into(),
                None,
                RowSpans::new(vec![(10, 266, 0), (266, 522, 1), (522, 1034, 2)]),
            ),
            TimelineRow::new(
                "Core_1".into(),
                "Core_1".into(),
                None,
                RowSpans::new(vec![(266, 522, 0)]),
            ),
        ];
        let mut load = CpuLoad::default();
        load.prepare(&index, None);
        assert_eq!(average(&index, load.bins(None), 10.0, 1034.0), 0.25);
        assert_eq!(average(&index, load.bins(Some(0)), 10.0, 1034.0), 0.25);
        assert_eq!(load.bins(None)[0], 0.5);
        assert_eq!(load.bins(None)[256], 0.5);
        assert_eq!(load.bins(None)[512], 0.0);
        load.prepare(&index, Some(2));
        assert_eq!(load.bins(Some(0))[512], 1.0);
        assert_eq!(average(&index, load.bins(Some(1)), 10.0, 1034.0), 0.0);
        load.prepare(&index, None);
        assert_eq!(load.bins(None)[512], 0.0);
    }
}
