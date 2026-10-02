//! Human-readable time formatting, shared by Findings text, report export,
//! and the CLI. Port of `timeline_util.py`'s `_format_time` (behavior,
//! not implementation): converts a value expressed in the trace's own
//! `time_scale` unit to nanoseconds, then auto-scales to the largest unit
//! (`s`/`ms`/`µs`/`ns`) whose threshold the value clears.

/// `ns=1, us=1_000, ms=1_000_000`; an unrecognized unit falls back to `1`
/// (treated as already-nanoseconds). Port of `_NS_MULTIPLIERS`.
pub fn ns_multiplier(time_scale: &str) -> i64 {
    match time_scale {
        "ns" => 1,
        "us" => 1_000,
        "ms" => 1_000_000,
        _ => 1,
    }
}

/// Ordered largest-to-smallest tiers: `(threshold_ns, divisor, unit_label)`.
/// Port of `_TIME_TIERS`.
const TIME_TIERS: [(i64, i64, &str); 4] = [
    (1_000_000_000, 1_000_000_000, "s"),
    (1_000_000, 1_000_000, "ms"),
    (1_000, 1_000, "\u{b5}s"), // "µs"
    (0, 1, "ns"),
];

/// Formats `value` (expressed in `time_scale`'s unit) as a human-readable
/// string with automatic unit scaling, e.g. `"297.346 ms"`. Port of
/// `_format_time(value, time_scale, decimals=3)` — `decimals` is fixed at
/// `3` here since nothing has needed another value yet (V1's own default);
/// widen to a parameter if a caller needs `decimals=1`'s compact form.
pub fn format_time(value_ns_in_scale: i64, time_scale: &str) -> String {
    let ns = value_ns_in_scale * ns_multiplier(time_scale);
    for &(threshold, divisor, label) in &TIME_TIERS {
        if ns >= threshold {
            return format!("{:.3} {label}", ns as f64 / divisor as f64);
        }
    }
    format!("{:.3} ns", ns as f64) // unreachable: the last tier's threshold is 0.
}

/// Formats `value` (a whole number of `time_scale`'s native units) the way
/// the web app's `formatTime` (`web/src/utils/timeFormat.js`) does — port
/// of V1's own desktop mirror, `_format_time_web`. Used by the "Core
/// Migrations" CSV export for its dwell/gap columns (`_migration_rows`'s
/// own `avg_dwell`/`ga`/`go` fields), which is currently the only consumer
/// in this crate.
///
/// Differs from [`format_time`] in exactly the two ways V1's own doc
/// comment on `_format_time_web` specifies: a value that stays in the
/// trace's own base unit prints with no decimals (`"2 \u{b5}s"`, not
/// `"2.000 \u{b5}s"`), and — when `time_scale` isn't `"ns"` — a value
/// smaller than one base unit is *not* down-shifted to a smaller unit the
/// way [`format_time`] always down-shifts to nanoseconds first (a `0` in a
/// `"us"`-scale trace prints `"0 \u{b5}s"`, never `"0 ns"`). Scaling *up*
/// from the base unit to `ms`/`s` is unchanged from [`format_time`].
///
/// V1's own `_format_time_web` takes a `float` and only omits decimals
/// when the value happens to be a whole number (`float(v).is_integer()`);
/// every caller in V1's own `_migration_rows` already passes a pre-rounded
/// `int(...)`, so this port takes `i64` outright and always uses the
/// integer (no-decimals) form for a base-unit value — there is no
/// fractional-input case to reproduce here.
pub fn format_time_web(value_ns_in_scale: i64, time_scale: &str) -> String {
    fn base(v: i64, unit: &str) -> String {
        format!("{v} {unit}")
    }
    let t = value_ns_in_scale as f64;
    match time_scale {
        "ns" => {
            if t >= 1e9 {
                format!("{:.3} s", t / 1e9)
            } else if t >= 1e6 {
                format!("{:.3} ms", t / 1e6)
            } else if t >= 1e3 {
                format!("{:.3} \u{b5}s", t / 1e3)
            } else {
                base(value_ns_in_scale, "ns")
            }
        }
        "us" => {
            if t >= 1e6 {
                format!("{:.3} s", t / 1e6)
            } else if t >= 1e3 {
                format!("{:.3} ms", t / 1e3)
            } else {
                base(value_ns_in_scale, "\u{b5}s")
            }
        }
        "ms" => {
            if t >= 1e3 {
                format!("{:.3} s", t / 1e3)
            } else {
                base(value_ns_in_scale, "ms")
            }
        }
        other => base(value_ns_in_scale, other),
    }
}

/// Port of `_trim_time_pad`: drop fixed-decimal padding from an
/// already-formatted `"<number> <unit>"` string — `"945.000 \u{b5}s"` ->
/// `"945 \u{b5}s"`, `"1.500 ms"` -> `"1.5 ms"` — trimming trailing zeros
/// from the fractional part (dropping the decimal point entirely when
/// nothing is left), and returning any other string unchanged. Used by
/// the "Core Migrations" CSV export, which applies it to every cell (a
/// no-op on cells that aren't a formatted time string, exactly like V1's
/// own blanket application).
///
/// No regex crate (this workspace is zero-dependency) — hand-parses the
/// same shape V1's own `_TIME_PAD_RE` (`r"(-?\d+)\.(\d+)( (?:ns|us|µs|μs|ms|s))"`)
/// fully matches: an optional leading `-`, digits, `.`, digits, a space,
/// then one of the known unit labels and nothing else.
pub fn trim_time_pad(s: &str) -> String {
    let Some(space_idx) = s.rfind(' ') else {
        return s.to_string();
    };
    let (num_part, unit_with_space) = s.split_at(space_idx);
    let unit = &unit_with_space[1..];
    if !matches!(unit, "ns" | "us" | "\u{b5}s" | "\u{3bc}s" | "ms" | "s") {
        return s.to_string();
    }
    let Some(dot_idx) = num_part.find('.') else {
        return s.to_string();
    };
    let (int_part, frac_with_dot) = num_part.split_at(dot_idx);
    let frac_part = &frac_with_dot[1..];
    let digits_part = int_part.strip_prefix('-').unwrap_or(int_part);
    let is_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(digits_part) || !is_digits(frac_part) {
        return s.to_string();
    }

    let trimmed = frac_part.trim_end_matches('0');
    if trimmed.is_empty() {
        format!("{int_part} {unit}")
    } else {
        format!("{int_part}.{trimmed} {unit}")
    }
}

/// Port of `_time_label_sort_key`: a formatted duration label (`"1.406 ms"`)
/// back to nanoseconds, for sorting by the value a table/finding actually
/// shows. `"-"`/empty sort first (`-1.0`); an unparsable number is `0.0`; a
/// bare number is taken as-is; an unknown unit multiplies by `1`.
pub fn time_label_sort_key(text: &str) -> f64 {
    let s = text.trim();
    if s.is_empty() || s == "-" {
        return -1.0;
    }
    let mut parts = s.split_whitespace();
    let Some(Ok(value)) = parts.next().map(str::parse::<f64>) else {
        return 0.0;
    };
    let multiplier = match parts.next() {
        None => return value,
        Some("\u{b5}s") | Some("us") => 1_000.0,
        Some("ms") => 1_000_000.0,
        Some("s") => 1_000_000_000.0,
        Some(_) => 1.0,
    };
    value * multiplier
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_label_sort_key_inverts_format_time() {
        assert_eq!(time_label_sort_key("1.406 ms"), 1_406_000.0);
        assert_eq!(time_label_sort_key("87 \u{b5}s"), 87_000.0);
        assert_eq!(time_label_sort_key("-"), -1.0);
        assert_eq!(time_label_sort_key("12"), 12.0);
        assert_eq!(time_label_sort_key("x ms"), 0.0);
    }

    #[test]
    fn formats_each_tier() {
        assert_eq!(format_time(500, "ns"), "500.000 ns");
        assert_eq!(format_time(1_500, "ns"), "1.500 \u{b5}s");
        assert_eq!(format_time(1_500_000, "ns"), "1.500 ms");
        assert_eq!(format_time(1_500_000_000, "ns"), "1.500 s");
    }

    #[test]
    fn converts_the_native_time_scale_unit_to_nanoseconds_first() {
        // 14 "us" native units == 14_000 ns == 14.000 µs.
        assert_eq!(format_time(14, "us"), "14.000 \u{b5}s");
        assert_eq!(format_time(297_346, "us"), "297.346 ms");
    }

    #[test]
    fn an_unrecognized_time_scale_is_treated_as_already_nanoseconds() {
        assert_eq!(format_time(500, "weird"), "500.000 ns");
    }

    #[test]
    fn zero_formats_as_zero_nanoseconds() {
        assert_eq!(format_time(0, "us"), "0.000 ns");
    }

    #[test]
    fn matches_v1s_golden_fixture_span_exactly() {
        // V1's own `info` CLI reports "Span: 297.346 ms" for
        // tests/traces/smp_basic.btf (span_ns == 297346 in "us" scale).
        assert_eq!(format_time(297_346, "us"), "297.346 ms");
        assert_eq!(format_time(14, "us"), "14.000 \u{b5}s"); // core_gap_avg
        assert_eq!(format_time(17, "us"), "17.000 \u{b5}s"); // core_gap_max
    }

    #[test]
    fn format_time_web_matches_v1s_live_function_at_every_tier_and_scale() {
        // Cross-checked against a live `_format_time_web(v, scale)` call
        // for each case — base-unit values print with no decimals
        // (unlike `format_time`, which always shows 3), and small values
        // in a non-"ns" scale stay in that base unit rather than
        // down-shifting to "ns".
        assert_eq!(format_time_web(0, "ns"), "0 ns");
        assert_eq!(format_time_web(500, "ns"), "500 ns");
        assert_eq!(format_time_web(1_500, "ns"), "1.500 \u{b5}s");
        assert_eq!(format_time_web(1_500_000, "ns"), "1.500 ms");
        assert_eq!(format_time_web(1_500_000_000, "ns"), "1.500 s");

        assert_eq!(format_time_web(0, "us"), "0 \u{b5}s");
        assert_eq!(format_time_web(500, "us"), "500 \u{b5}s");
        assert_eq!(format_time_web(1_500, "us"), "1.500 ms");
        assert_eq!(format_time_web(1_500_000, "us"), "1.500 s");

        assert_eq!(format_time_web(0, "ms"), "0 ms");
        assert_eq!(format_time_web(500, "ms"), "500 ms");
        assert_eq!(format_time_web(1_500, "ms"), "1.500 s");

        assert_eq!(format_time_web(945, "us"), "945 \u{b5}s");
        assert_eq!(format_time_web(17, "us"), "17 \u{b5}s");
        assert_eq!(format_time_web(14, "us"), "14 \u{b5}s");
    }

    #[test]
    fn trim_time_pad_drops_trailing_zeros_and_leaves_everything_else_alone() {
        // Cross-checked against a live `_trim_time_pad(s)` call for each
        // case, including the two shapes that must NOT match: a bare
        // number with no unit, and a unit the regex doesn't recognize.
        assert_eq!(trim_time_pad("945.000 \u{b5}s"), "945 \u{b5}s");
        assert_eq!(trim_time_pad("1.500 ms"), "1.5 ms");
        assert_eq!(trim_time_pad("3.292 ms"), "3.292 ms");
        assert_eq!(trim_time_pad("17.000 \u{b5}s"), "17 \u{b5}s");
        assert_eq!(trim_time_pad("297.346 ms"), "297.346 ms");
        assert_eq!(trim_time_pad("-1.200 ns"), "-1.2 ns");
        assert_eq!(trim_time_pad("50.6"), "50.6");
        assert_eq!(trim_time_pad("-"), "-");
        assert_eq!(trim_time_pad("abc 12.00 xs"), "abc 12.00 xs");
    }
}
