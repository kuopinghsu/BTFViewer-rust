//! Tag-channel waveform data (V1's expanded STI waveform row,
//! `_BatchStiWaveformItem`).
//!
//! [`TagSeries`] is the channel's raw 32-bit words, built once with the
//! index. A [`TagChart`] is that series read with one [`TagPrefs`] (format +
//! scale), built when the user expands the row or changes its format.
//! Changing format re-reads every word, so the chart is rebuilt then:
//! O(n) per change, not per frame.
//!
//! The chart keeps a min/max pyramid over its axis values, so a pixel
//! column's value envelope costs O(log n) however many samples it covers.
//! The drawn envelope is exact for both of V1's line styles.

use crate::format::tag::{interpret_tag_bits, tag_axis_bounds, tag_transform, TagPrefs};

/// One tag channel's samples in time order: `(time, 32-bit word)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagSeries {
    times: Vec<i64>,
    bits: Vec<u32>,
}

impl TagSeries {
    /// From `(time, word)` pairs in any order (stable by time).
    pub fn new(mut samples: Vec<(i64, u32)>) -> Self {
        samples.sort_by_key(|&(t, _)| t);
        let (times, bits) = samples.into_iter().unzip();
        TagSeries { times, bits }
    }

    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// The first sample's 32-bit word (V1's format preview).
    pub fn first_bits(&self) -> Option<u32> {
        self.bits.first().copied()
    }

    /// The series read with `prefs`. Samples that are not finite in that
    /// format (float32 NaN/∞) are dropped, as in V1.
    pub fn chart(&self, prefs: TagPrefs) -> TagChart {
        let mut times = Vec::with_capacity(self.len());
        let mut values = Vec::with_capacity(self.len());
        for (&t, &b) in self.times.iter().zip(&self.bits) {
            if let Some(v) = interpret_tag_bits(b, prefs.format) {
                times.push(t);
                values.push(v);
            }
        }
        let (lo, hi) = tag_axis_bounds(values.iter().copied(), &prefs);
        let axis: Vec<f64> = values.iter().map(|&v| tag_transform(v, &prefs)).collect();
        TagChart {
            prefs,
            pyramid: MinMax::new(&axis),
            axis_lo: tag_transform(lo, &prefs),
            axis_hi: tag_transform(hi, &prefs),
            lo,
            hi,
            times,
            values,
            axis,
        }
    }
}

/// How the waveform joins samples (V1's `STI_LINE_STYLE`; V1 defaults to
/// `Linear`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LineStyle {
    /// Hold each value until the next sample.
    Step,
    /// Straight lines from sample to sample.
    #[default]
    Linear,
}

/// A tag series read with one [`TagPrefs`], ready to draw.
#[derive(Debug, Clone)]
pub struct TagChart {
    pub prefs: TagPrefs,
    /// Value bounds (untransformed), V1's `_tag_axis_bounds`.
    pub lo: f64,
    pub hi: f64,
    /// The same bounds on the (possibly log2) axis.
    pub axis_lo: f64,
    pub axis_hi: f64,
    times: Vec<i64>,
    values: Vec<f64>,
    axis: Vec<f64>,
    pyramid: MinMax,
}

impl TagChart {
    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// Where `v` (an axis value) sits between the bounds: 0 at `axis_lo`,
    /// 1 at `axis_hi`.
    pub fn frac(&self, axis_value: f64) -> f64 {
        let span = self.axis_hi - self.axis_lo;
        if span > 0.0 {
            (axis_value - self.axis_lo) / span
        } else {
            0.5
        }
    }

    /// How many samples fall in `[lo, hi)`. O(log n).
    pub fn count_in(&self, lo: i64, hi: i64) -> usize {
        self.first_at_or_after(hi) - self.first_at_or_after(lo)
    }

    /// `(time, axis value)` of each sample in `[lo, hi)`.
    pub fn samples_in(&self, lo: i64, hi: i64) -> impl Iterator<Item = (i64, f64)> + '_ {
        let (a, b) = (self.first_at_or_after(lo), self.first_at_or_after(hi));
        (a..b).map(|i| (self.times[i], self.axis[i]))
    }

    /// The `(min, max)` axis value the line reaches over times `[lo, hi)`
    /// in `style`, or `None` where no line is drawn (before the first or
    /// after the last sample). O(log n).
    pub fn envelope(&self, lo: i64, hi: i64, style: LineStyle) -> Option<(f64, f64)> {
        let n = self.times.len();
        let (a, b) = (self.first_at_or_after(lo), self.first_at_or_after(hi));
        let mut acc = (f64::INFINITY, f64::NEG_INFINITY);
        let mut add = |v: f64| {
            acc.0 = acc.0.min(v);
            acc.1 = acc.1.max(v);
        };
        if a < b {
            let (mn, mx) = self.pyramid.query(a, b);
            add(mn);
            add(mx);
        }
        // The line segment entering the window (from sample a-1 to a) and
        // the one leaving it (from b-1 to b).
        if a > 0 && a < n {
            match style {
                LineStyle::Step => add(self.axis[a - 1]),
                LineStyle::Linear => add(self.lerp(a - 1, lo as f64)),
            }
        }
        if b > 0 && b < n && style == LineStyle::Linear {
            add(self.lerp(b - 1, hi as f64));
        }
        (acc.0 <= acc.1).then_some(acc)
    }

    /// The sample nearest `t` within `slack`: `(time, value)` with the
    /// untransformed value.
    pub fn nearest(&self, t: i64, slack: i64) -> Option<(i64, f64)> {
        let i = self.first_at_or_after(t);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter(|&j| j < self.times.len())
            .min_by_key(|&j| (self.times[j] - t).abs())
            .filter(|&j| (self.times[j] - t).abs() <= slack)
            .map(|j| (self.times[j], self.values[j]))
    }

    fn first_at_or_after(&self, t: i64) -> usize {
        self.times.partition_point(|&x| x < t)
    }

    /// The linear line's axis value at time `t` on the segment from sample
    /// `i` to `i + 1`, clamped to that segment.
    fn lerp(&self, i: usize, t: f64) -> f64 {
        let (t0, t1) = (self.times[i] as f64, self.times[i + 1] as f64);
        let (v0, v1) = (self.axis[i], self.axis[i + 1]);
        if t1 <= t0 {
            return v1;
        }
        let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
        v0 + (v1 - v0) * f
    }
}

/// Bottom-up min/max pyramid: level 0 is the values, each level above
/// pairs up the one below. Range queries are O(log n).
#[derive(Debug, Clone, Default)]
struct MinMax {
    levels: Vec<Vec<(f64, f64)>>,
}

impl MinMax {
    fn new(values: &[f64]) -> Self {
        let mut levels = vec![values.iter().map(|&v| (v, v)).collect::<Vec<_>>()];
        while levels.last().is_some_and(|l| l.len() > 1) {
            let below = levels.last().unwrap();
            let up = below
                .chunks(2)
                .map(|c| {
                    c.iter()
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |a, &(mn, mx)| {
                            (a.0.min(mn), a.1.max(mx))
                        })
                })
                .collect();
            levels.push(up);
        }
        MinMax { levels }
    }

    /// `(min, max)` over indices `[a, b)`; `a < b` required.
    fn query(&self, mut a: usize, mut b: usize) -> (f64, f64) {
        let mut acc = (f64::INFINITY, f64::NEG_INFINITY);
        let mut take = |(mn, mx): (f64, f64)| {
            acc.0 = acc.0.min(mn);
            acc.1 = acc.1.max(mx);
        };
        for level in &self.levels {
            if a >= b {
                break;
            }
            if a & 1 == 1 {
                take(level[a]);
                a += 1;
            }
            if b & 1 == 1 {
                b -= 1;
                take(level[b]);
            }
            a >>= 1;
            b >>= 1;
        }
        acc
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::tag::{TagFormat, TagScale};

    fn brute(values: &[f64], a: usize, b: usize) -> (f64, f64) {
        values[a..b]
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |acc, &v| {
                (acc.0.min(v), acc.1.max(v))
            })
    }

    #[test]
    fn pyramid_matches_brute_force_on_every_range() {
        for n in [1usize, 2, 3, 7, 16, 33] {
            let values: Vec<f64> = (0..n).map(|i| ((i * 37 + 11) % 23) as f64).collect();
            let p = MinMax::new(&values);
            for a in 0..n {
                for b in a + 1..=n {
                    assert_eq!(p.query(a, b), brute(&values, a, b), "n={n} [{a},{b})");
                }
            }
        }
    }

    fn chart() -> TagChart {
        // 0 at t=0, 10 at t=100, 4 at t=200.
        TagSeries::new(vec![(200, 4), (0, 0), (100, 10)]).chart(TagPrefs::default())
    }

    #[test]
    fn envelope_follows_each_line_style() {
        let c = chart();
        assert_eq!((c.lo, c.hi), (0.0, 10.0));
        // Between samples: step holds 0, linear passes 4..6.
        assert_eq!(c.envelope(40, 60, LineStyle::Step), Some((0.0, 0.0)));
        assert_eq!(c.envelope(40, 60, LineStyle::Linear), Some((4.0, 6.0)));
        // A window holding the t=100 sample reaches its peak either way.
        assert_eq!(c.envelope(90, 110, LineStyle::Step), Some((0.0, 10.0)));
        let (mn, mx) = c.envelope(90, 110, LineStyle::Linear).unwrap();
        assert_eq!(mx, 10.0);
        assert!((mn - 9.0).abs() < 1e-9, "{mn}");
        // No line before the first or after the last sample.
        assert_eq!(c.envelope(-50, -10, LineStyle::Linear), None);
        assert_eq!(c.envelope(300, 400, LineStyle::Step), None);
    }

    #[test]
    fn charts_reread_the_words_per_format_and_scale() {
        let s = TagSeries::new(vec![(0, 0xffff_ffff), (1, 0x7f80_0000), (2, 7)]);
        let u = s.chart(TagPrefs::default());
        assert_eq!((u.lo, u.hi), (7.0, 4294967295.0));
        let i = s.chart(TagPrefs {
            format: TagFormat::Int32,
            ..TagPrefs::default()
        });
        assert_eq!((i.lo, i.hi), (-1.0, 2139095040.0));
        let f = s.chart(TagPrefs {
            format: TagFormat::Float32,
            ..TagPrefs::default()
        });
        assert_eq!(
            f.len(),
            1,
            "float32 NaN (0xffffffff) and infinity are dropped"
        );
        let log = s.chart(TagPrefs {
            scale: TagScale::Log2,
            ..TagPrefs::default()
        });
        assert!((log.axis_lo - 3.0).abs() < 1e-12);
        assert_eq!(log.nearest(2, 0), Some((2, 7.0)), "hover shows raw values");
    }
}
