//! Metric plots (TODO §16, V1 `_MetricsPlotDialog`): a time-vs-value
//! scatter and a histogram with the CDF overlaid, of one metric's samples,
//! painted into RGBA buffers like the timeline. Data comes from `btf_analysis::plots`; this
//! module only draws. Axis labels are Slint text around the images.

use crate::timeline::Theme;

/// Histogram buckets (V1 `_HistogramWidget` uses 30).
pub const HIST_BINS: usize = 30;

/// An RGBA canvas.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize, bg: [u8; 3]) -> Self {
        let mut px = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            px.extend_from_slice(&[bg[0], bg[1], bg[2], 255]);
        }
        Canvas { w, h, px }
    }

    fn put(&mut self, x: i64, y: i64, rgb: [u8; 3]) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        self.px[i..i + 3].copy_from_slice(&rgb);
    }

    fn rect(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, rgb: [u8; 3]) {
        for y in y0.max(0)..y1.min(self.h as i64) {
            for x in x0.max(0)..x1.min(self.w as i64) {
                self.put(x, y, rgb);
            }
        }
    }

    fn line(&mut self, (x0, y0): (i64, i64), (x1, y1): (i64, i64), rgb: [u8; 3]) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for i in 0..=steps {
            let x = x0 + (x1 - x0) * i / steps;
            let y = y0 + (y1 - y0) * i / steps;
            self.put(x, y, rgb);
        }
    }

    /// A 2 px line, so an overlay stays visible over bars.
    fn thick_line(&mut self, a: (i64, i64), b: (i64, i64), rgb: [u8; 3]) {
        self.line(a, b, rgb);
        self.line((a.0, a.1 - 1), (b.0, b.1 - 1), rgb);
        self.line((a.0 + 1, a.1), (b.0 + 1, b.1), rgb);
    }

    fn dashed_vline(&mut self, x: i64, rgb: [u8; 3]) {
        for y in (0..self.h as i64).filter(|y| y % 6 < 3) {
            self.put(x, y, rgb);
        }
    }

    /// Horizontal guide lines at quarters, so values can be read off.
    fn guides(&mut self, theme: &Theme) {
        for q in 1..4 {
            let y = (self.h * q / 4) as i64;
            for x in (0..self.w as i64).step_by(4) {
                self.put(x, y, theme.grid);
            }
        }
    }
}

fn scale(v: f64, lo: f64, hi: f64, len: usize) -> i64 {
    if hi <= lo {
        return (len / 2) as i64;
    }
    (((v - lo) / (hi - lo)) * (len.saturating_sub(1)) as f64).round() as i64
}

/// Value axis range: from 0 (durations) to the max, so heights compare.
pub fn value_range(points: &[(i64, i64)]) -> (i64, i64) {
    let hi = points.iter().map(|&(_, v)| v).max().unwrap_or(1);
    (0, hi.max(1))
}

/// Time axis range of the samples.
pub fn time_range(points: &[(i64, i64)]) -> (i64, i64) {
    let lo = points.iter().map(|&(t, _)| t).min().unwrap_or(0);
    let hi = points.iter().map(|&(t, _)| t).max().unwrap_or(lo + 1);
    (lo, hi.max(lo + 1))
}

/// Samples over time; `dot` px squares in `color`.
pub fn scatter(points: &[(i64, i64)], w: usize, h: usize, color: [u8; 3], theme: &Theme) -> Canvas {
    let mut c = Canvas::new(w, h, theme.background);
    c.guides(theme);
    let (t0, t1) = time_range(points);
    let (v0, v1) = value_range(points);
    let dot = if points.len() > 2000 { 1 } else { 2 };
    for &(t, v) in points {
        let x = scale(t as f64, t0 as f64, t1 as f64, w);
        let y = h as i64 - 1 - scale(v as f64, v0 as f64, v1 as f64, h);
        c.rect(x - dot + 1, y - dot + 1, x + dot, y + dot, color);
    }
    c
}

/// `rgb` mixed `a` (0–1) of the way towards `bg`.
fn mix(rgb: [u8; 3], bg: [u8; 3], a: f64) -> [u8; 3] {
    let m = |c: u8, b: u8| (c as f64 + (b as f64 - c as f64) * a).round() as u8;
    [m(rgb[0], bg[0]), m(rgb[1], bg[1]), m(rgb[2], bg[2])]
}

/// Histogram bars of `counts` over `[lo, hi]` with the empirical `cdf`
/// overlaid as a step line (0 at the bottom, 100% at the top) and a dashed
/// marker at each value in `marks` (the p50 / p95 / p99), all sharing the
/// bars' value axis.
#[allow(clippy::too_many_arguments)]
pub fn distribution(
    counts: &[usize],
    (lo, hi): (i64, i64),
    cdf: &[(i64, f64)],
    marks: &[i64],
    w: usize,
    h: usize,
    color: [u8; 3],
    theme: &Theme,
) -> Canvas {
    let mut c = Canvas::new(w, h, theme.background);
    c.guides(theme);
    let max = counts.iter().copied().max().unwrap_or(0).max(1);
    let n = counts.len().max(1);
    let bar_rgb = mix(color, theme.background, 0.35);
    for (i, &k) in counts.iter().enumerate() {
        if k == 0 {
            continue;
        }
        let x0 = (i * w / n) as i64;
        let x1 = ((i + 1) * w / n) as i64;
        let gap = i64::from(x1 - x0 >= 4);
        let bar = ((k as f64 / max as f64) * (h - 1) as f64).round().max(1.0) as i64;
        c.rect(
            x0,
            h as i64 - bar,
            (x1 - gap).max(x0 + 1),
            h as i64,
            bar_rgb,
        );
    }
    let x_of = |v: i64| scale(v as f64, lo as f64, hi as f64, w);
    for &m in marks {
        c.dashed_vline(x_of(m), theme.marker);
    }
    let y_of = |f: f64| h as i64 - 1 - ((f * (h - 2) as f64).round() as i64);
    if !cdf.is_empty() {
        let mut prev = (0i64, y_of(0.0));
        for &(v, f) in cdf {
            let x = x_of(v);
            c.thick_line(prev, (x, prev.1), theme.cursor);
            c.thick_line((x, prev.1), (x, y_of(f)), theme.cursor);
            prev = (x, y_of(f));
        }
        c.thick_line(prev, (w as i64 - 1, prev.1), theme.cursor);
    }
    c
}

/// The sample whose [`scatter`] dot is nearest a click at (`fx`, `fy`) —
/// fractions of a `w`×`h` px plot, `fy` from the top — if it is within
/// `radius` px.
pub fn dot_at(
    points: &[(i64, i64)],
    (fx, fy): (f64, f64),
    (w, h): (f64, f64),
    radius: f64,
) -> Option<(i64, i64)> {
    let (t0, t1) = time_range(points);
    let (v0, v1) = value_range(points);
    let (cx, cy) = (fx * w, fy * h);
    let dist = |&(t, v): &(i64, i64)| {
        let x = (t - t0) as f64 / (t1 - t0) as f64 * w;
        let y = (1.0 - (v - v0) as f64 / (v1 - v0) as f64) * h;
        (x - cx).hypot(y - cy)
    };
    let best = points.iter().min_by(|a, b| dist(a).total_cmp(&dist(b)))?;
    (dist(best) <= radius).then_some(*best)
}

/// The sample nearest to `frac` (0–1 across the scatter's time axis).
pub fn nearest_point(points: &[(i64, i64)], frac: f64) -> Option<(i64, i64)> {
    let (t0, t1) = time_range(points);
    let t = t0 as f64 + frac.clamp(0.0, 1.0) * (t1 - t0) as f64;
    points
        .iter()
        .copied()
        .min_by(|a, b| (a.0 as f64 - t).abs().total_cmp(&(b.0 as f64 - t).abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(c: &Canvas, x: usize, y: usize) -> [u8; 3] {
        let i = (y * c.w + x) * 4;
        [c.px[i], c.px[i + 1], c.px[i + 2]]
    }

    const RED: [u8; 3] = [255, 0, 0];

    #[test]
    fn scatter_puts_the_earliest_left_and_the_largest_on_top() {
        let t = Theme::DARK;
        let c = scatter(&[(0, 10), (100, 5)], 101, 51, RED, &t);
        assert_eq!(at(&c, 0, 0), RED, "first sample: left, value = max → top");
        assert_eq!(at(&c, 100, 25), RED, "half the max → middle");
        assert_eq!(at(&c, 50, 25), t.background);
    }

    #[test]
    fn the_cdf_overlays_the_bars_and_markers_on_one_value_axis() {
        let t = Theme::DARK;
        let cdf = [(0, 0.5), (10, 1.0)];
        let c = distribution(&[1, 0, 1], (0, 10), &cdf, &[5], 31, 21, RED, &t);
        assert_eq!(at(&c, 30, 0), t.cursor, "the CDF reaches 100% at the max");
        assert_eq!(
            at(&c, 5, 15),
            mix(RED, t.background, 0.35),
            "a bar under it"
        );
        assert_eq!(at(&c, 15, 0), t.marker, "the p50 marker at the midpoint");
        assert_eq!(at(&c, 15, 15), t.background, "empty middle bucket");
    }

    #[test]
    fn a_click_hits_a_dot_only_when_close_to_it() {
        let pts = [(0, 10), (100, 5)];
        // (100, 5) is drawn at the right edge, halfway down.
        assert_eq!(
            dot_at(&pts, (0.99, 0.52), (200.0, 100.0), 6.0),
            Some((100, 5))
        );
        assert_eq!(dot_at(&pts, (0.5, 0.5), (200.0, 100.0), 6.0), None);
        assert_eq!(dot_at(&[], (0.5, 0.5), (200.0, 100.0), 6.0), None);
    }

    #[test]
    fn a_click_picks_the_nearest_sample_in_time() {
        let pts = [(0, 1), (100, 2), (1000, 3)];
        assert_eq!(nearest_point(&pts, 0.0), Some((0, 1)));
        assert_eq!(nearest_point(&pts, 0.08), Some((100, 2)));
        assert_eq!(nearest_point(&pts, 2.0), Some((1000, 3)));
        assert_eq!(nearest_point(&[], 0.5), None);
    }
}
