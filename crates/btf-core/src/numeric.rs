//! Small numeric helpers shared across `parser::*` and (via `btf-core`
//! being a dependency of `btf-analysis`) the analysis crate.

/// Round-half-to-even, matching Python's `round()` — not Rust's default
/// round-half-away-from-zero (`f64::round`). Needed anywhere this port
/// reproduces a V1 value built with `int(round(...))` on an averaged or
/// summed float, since an exact `.5` tie is the one case where the two
/// rounding rules disagree.
pub fn round_half_to_even(x: f64) -> i64 {
    let floor = x.floor();
    let diff = x - floor;
    let floor_i = floor as i64;
    if diff < 0.5 {
        floor_i
    } else if diff > 0.5 {
        floor_i + 1
    } else if floor_i % 2 == 0 {
        floor_i
    } else {
        floor_i + 1
    }
}

/// Python's builtin `sum()` over floats. Since CPython 3.12 (and V1's
/// single-file build needs >= 3.12) that is *not* a plain left fold: it is
/// Neumaier's compensated summation (`builtin_sum_impl`), so a Rust
/// `.sum::<f64>()` can differ from V1 in the last bits. Use this for every
/// port of a V1 `sum(<floats>)`.
pub fn py_sum<I: IntoIterator<Item = f64>>(values: I) -> f64 {
    let mut total = 0.0f64;
    let mut c = 0.0f64;
    for x in values {
        let t = total + x;
        if total.abs() >= x.abs() {
            c += (total - t) + x;
        } else {
            c += (x - t) + total;
        }
        total = t;
    }
    if c != 0.0 && c.is_finite() {
        total += c;
    }
    total
}

/// `.py_sum()` on any iterator of `f64`/`&f64` — [`py_sum`] as a drop-in
/// for `.sum::<f64>()`.
pub trait PySum {
    fn py_sum(self) -> f64;
}

impl<I, T> PySum for I
where
    I: Iterator<Item = T>,
    T: std::borrow::Borrow<f64>,
{
    fn py_sum(self) -> f64 {
        py_sum(self.map(|v| *v.borrow()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_sum_compensates_like_cpython_312() {
        // Python 3.12+: sum([0.1] * 10) == 1.0; a naive fold gives
        // 0.9999999999999999.
        assert_eq!(py_sum(std::iter::repeat(0.1).take(10)), 1.0);
        assert_eq!(py_sum([1e100, 1.0, -1e100]), 1.0);
        assert_eq!(py_sum(Vec::<f64>::new()), 0.0);
    }

    #[test]
    fn rounds_ordinary_values_like_round_half_away_from_zero_would() {
        assert_eq!(round_half_to_even(1.4), 1);
        assert_eq!(round_half_to_even(1.6), 2);
        assert_eq!(round_half_to_even(0.0), 0);
    }

    #[test]
    fn rounds_an_exact_half_tie_to_the_nearest_even_integer() {
        assert_eq!(round_half_to_even(0.5), 0);
        assert_eq!(round_half_to_even(1.5), 2);
        assert_eq!(round_half_to_even(2.5), 2);
        assert_eq!(round_half_to_even(3.5), 4);
    }
}
