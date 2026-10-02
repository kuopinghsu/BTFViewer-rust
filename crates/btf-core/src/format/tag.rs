//! Tag-channel value representation for waveform charts. Port of
//! `parser.py`'s `_TAG_REPRESENTATIONS`, `_tag_preferences`,
//! `_interpret_tag_value`, `_tag_transform`, `_tag_axis_bounds`, and
//! `_format_tag_value`.
//!
//! A tag sample's note is a 32-bit word (see
//! [`super::sti::parse_tag_value`]). The chosen [`TagFormat`] reinterprets
//! that word (unsigned, two's-complement signed, or IEEE-754 float32), and
//! the chosen [`TagScale`] maps values onto the chart axis. V1's per-channel
//! `alias` preference is UI/session state and is not modelled here.

use super::sti::tag_raw_uint32;

/// How a tag's 32-bit word is read (V1's `format` preference).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TagFormat {
    #[default]
    Uint32,
    Int32,
    Float32,
}

impl TagFormat {
    /// V1's `_TAG_REPRESENTATION_LABELS` text.
    pub fn label(self) -> &'static str {
        match self {
            TagFormat::Uint32 => "UInt32",
            TagFormat::Int32 => "Int32",
            TagFormat::Float32 => "Float32",
        }
    }
}

/// Chart axis scale (V1's `scale` preference).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TagScale {
    #[default]
    Linear,
    Log2,
}

/// One channel's chart preferences; the default matches V1's
/// `_tag_preferences()` (uint32, linear, zero not forced into the axis).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TagPrefs {
    pub format: TagFormat,
    pub scale: TagScale,
    pub include_zero: bool,
}

/// Smallest positive subnormal float32 (2⁻¹⁴⁹), V1's `_FLOAT32_LOG_FLOOR`.
const FLOAT32_LOG_FLOOR: f64 = 1.401_298_464_324_817e-45;

/// The value of `bits` in `format`, or `None` for a non-finite float32
/// (V1 drops those samples). Port of `_interpret_tag_value` after
/// `_tag_raw_uint32`.
pub fn interpret_tag_bits(bits: u32, format: TagFormat) -> Option<f64> {
    match format {
        TagFormat::Uint32 => Some(f64::from(bits)),
        TagFormat::Int32 => Some(f64::from(bits as i32)),
        TagFormat::Float32 => {
            let v = f32::from_bits(bits);
            v.is_finite().then_some(f64::from(v))
        }
    }
}

/// [`interpret_tag_bits`] over a note's text; `None` if it doesn't parse.
pub fn interpret_tag_value(note: &str, format: TagFormat) -> Option<f64> {
    interpret_tag_bits(tag_raw_uint32(note)?, format)
}

/// Axis transform — port of `_tag_transform`. Log2 is
/// `sign · log₂(1 + |v|)` for integers; float32 divides by its subnormal
/// floor first so tiny magnitudes still compress (see V1's docstring).
pub fn tag_transform(value: f64, prefs: &TagPrefs) -> f64 {
    if prefs.scale != TagScale::Log2 {
        return value;
    }
    if prefs.format == TagFormat::Float32 {
        if value == 0.0 {
            return 0.0;
        }
        return (1.0 + value.abs() / FLOAT32_LOG_FLOOR)
            .log2()
            .copysign(value);
    }
    (value.abs().ln_1p() / std::f64::consts::LN_2).copysign(value)
}

/// `(lo, hi)` axis bounds over the finite `values` — port of
/// `_tag_axis_bounds`: `(0, 1)` when empty, zero included on request, and a
/// flat series padded by 5% of its value (or ±0.5 at zero).
pub fn tag_axis_bounds(values: impl IntoIterator<Item = f64>, prefs: &TagPrefs) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for v in values.into_iter().filter(|v| v.is_finite()) {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if lo > hi {
        return (0.0, 1.0);
    }
    if prefs.include_zero {
        lo = lo.min(0.0);
        hi = hi.max(0.0);
    }
    if lo == hi {
        let pad = if lo == 0.0 { 0.5 } else { lo.abs() * 0.05 };
        return (lo - pad, hi + pad);
    }
    (lo, hi)
}

/// Port of `_format_tag_value`: integers with thousands separators
/// (`1,234`), anything else as Python's `{:g}`.
pub fn format_tag_value(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        // Exact for every finite f64 up to float32's max (< u128::MAX).
        let mag = value.abs() as u128;
        let digits = mag.to_string();
        let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
        if value < 0.0 && mag != 0 {
            out.push('-');
        }
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        return out;
    }
    format_g(value)
}

/// Python's `format(value, "g")`: 6 significant digits, trailing zeros
/// dropped, exponent form when the exponent is < -4 or ≥ 6.
fn format_g(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "nan".into()
        } else if value > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    // Round to 6 significant digits first; the exponent is the rounded one.
    let sci = format!("{value:.5e}");
    let (mantissa, exp) = sci.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    if (-4..6).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        trim_zeros(format!("{value:.decimals$}"))
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!(
            "{}e{sign}{:02}",
            trim_zeros(mantissa.to_string()),
            exp.abs()
        )
    }
}

fn trim_zeros(s: String) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_reinterpret_the_same_word() {
        assert_eq!(
            interpret_tag_value("0xffffffff", TagFormat::Uint32),
            Some(4294967295.0)
        );
        assert_eq!(
            interpret_tag_value("0xffffffff", TagFormat::Int32),
            Some(-1.0)
        );
        assert_eq!(
            interpret_tag_value("0x3f800000", TagFormat::Float32),
            Some(1.0)
        );
        // Float32 infinity / NaN are dropped, as in V1.
        assert_eq!(interpret_tag_value("0x7f800000", TagFormat::Float32), None);
        assert_eq!(
            interpret_tag_value("1", TagFormat::Float32),
            Some(FLOAT32_LOG_FLOOR)
        );
        assert_eq!(interpret_tag_value("x", TagFormat::Uint32), None);
    }

    #[test]
    fn log2_transform_matches_v1() {
        let int = TagPrefs {
            scale: TagScale::Log2,
            ..TagPrefs::default()
        };
        assert_eq!(tag_transform(7.0, &TagPrefs::default()), 7.0);
        assert!((tag_transform(7.0, &int) - 3.0).abs() < 1e-12);
        assert!((tag_transform(-7.0, &int) + 3.0).abs() < 1e-12);
        let float = TagPrefs {
            format: TagFormat::Float32,
            ..int
        };
        assert_eq!(tag_transform(0.0, &float), 0.0);
        // One subnormal step: log2(1 + 1) = 1.
        assert!((tag_transform(FLOAT32_LOG_FLOOR, &float) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn axis_bounds_pad_flat_series_and_can_include_zero() {
        let p = TagPrefs::default();
        assert_eq!(tag_axis_bounds([], &p), (0.0, 1.0));
        assert_eq!(tag_axis_bounds([3.0, 9.0, f64::NAN], &p), (3.0, 9.0));
        assert_eq!(tag_axis_bounds([100.0], &p), (95.0, 105.0));
        assert_eq!(tag_axis_bounds([0.0], &p), (-0.5, 0.5));
        let z = TagPrefs {
            include_zero: true,
            ..p
        };
        assert_eq!(tag_axis_bounds([3.0, 9.0], &z), (0.0, 9.0));
    }

    #[test]
    fn values_format_like_python() {
        // Expected strings from CPython 3.13 (`_format_tag_value`).
        assert_eq!(format_tag_value(123456789.0), "123,456,789");
        assert_eq!(format_tag_value(-0.0), "0");
        assert_eq!(format_tag_value(-1234.0), "-1,234");
        assert_eq!(format_tag_value(1e16), "10,000,000,000,000,000");
        assert_eq!(
            format_tag_value(3.4028234663852886e38),
            "340,282,346,638,528,859,811,704,183,484,516,925,440"
        );
        assert_eq!(format_tag_value(0.5), "0.5");
        assert_eq!(format_tag_value(-2.5), "-2.5");
        assert_eq!(format_tag_value(1234567.5), "1.23457e+06");
        assert_eq!(format_tag_value(0.0001), "0.0001");
        assert_eq!(format_tag_value(0.00001), "1e-05");
        assert_eq!(format_tag_value(1e-40), "1e-40");
    }
}
