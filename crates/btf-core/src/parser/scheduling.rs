//! Scheduling statistics: context-switch count and inter-slice core gaps.
//! Port of `_scheduling_stats` (whole-trace scope only — V1's `lo`/`hi`
//! scope-filtering isn't ported, matching every other query so far).

use std::collections::HashMap;

use crate::numeric::round_half_to_even;

use super::segments::Segment;

/// `(context_switches, gaps_ns)` from every core's segment list. A
/// context switch is any transition between two consecutive segments on
/// the *same* core (regardless of whether it's the same task resuming or
/// a different one); `gaps_ns[i]` is the idle time between that pair,
/// clamped to `0` for a negative/zero gap (adjacent or overlapping
/// segments). Iterating `core_segs` in arbitrary `HashMap` order doesn't
/// affect the result: `context_switches` is a plain count, and `gaps_ns`'
/// own order doesn't matter to any of its consumers (sum/max only).
pub fn scheduling_stats(core_segs: &HashMap<String, Vec<Segment>>) -> (usize, Vec<i64>) {
    let mut context_switches = 0usize;
    let mut gaps_ns: Vec<i64> = Vec::new();
    for segs in core_segs.values() {
        for i in 1..segs.len() {
            let prev = &segs[i - 1];
            let curr = &segs[i];
            context_switches += 1;
            let gap = curr.start - prev.end;
            gaps_ns.push(gap.max(0));
        }
    }
    (context_switches, gaps_ns)
}

/// `(avg_ns, max_ns)` from a list of gaps, `(0, 0)` for an empty list.
/// The average matches Python's `int(round(sum(gaps) / len(gaps)))` —
/// including `round()`'s round-half-to-even tie-breaking on an exact
/// `.5`, not Rust's default round-half-away-from-zero.
pub fn gap_avg_max_ns(gaps_ns: &[i64]) -> (i64, i64) {
    if gaps_ns.is_empty() {
        return (0, 0);
    }
    let sum: i64 = gaps_ns.iter().sum();
    let avg = round_half_to_even(sum as f64 / gaps_ns.len() as f64);
    let max = *gaps_ns.iter().max().unwrap();
    (avg, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_lines, segments::build_core_lookup, segments::reconstruct_segments};

    fn stats_for(text: &str) -> (usize, Vec<i64>) {
        let parsed = parse_lines(text);
        let r = reconstruct_segments(&parsed.events);
        let lookup = build_core_lookup(&r.segments, &r.symbols);
        scheduling_stats(&lookup.core_segs)
    }

    #[test]
    fn no_segments_means_no_switches_and_no_gaps() {
        let (ctx, gaps) = stats_for("");
        assert_eq!(ctx, 0);
        assert!(gaps.is_empty());
    }

    #[test]
    fn a_single_segment_on_a_core_is_not_a_context_switch() {
        let (ctx, gaps) = stats_for("1000,Core_0,0,T,A,0,resume,\n9000,Core_0,0,STI,x,0,y,\n");
        assert_eq!(ctx, 0);
        assert!(gaps.is_empty());
    }

    #[test]
    fn two_consecutive_segments_on_one_core_is_one_switch_with_a_gap() {
        let text = "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1150,Core_0,0,T,B,0,resume,\n\
1200,Core_0,0,T,B,0,preempt,\n\
";
        let (ctx, gaps) = stats_for(text);
        assert_eq!(ctx, 1);
        assert_eq!(gaps, vec![50]); // 1150 - 1100
    }

    #[test]
    fn back_to_back_segments_with_no_gap_clamp_to_zero() {
        let text = "\
1000,Core_0,0,T,A,0,resume,\n\
1100,Core_0,0,T,A,0,preempt,\n\
1100,Core_0,0,T,B,0,resume,\n\
1200,Core_0,0,T,B,0,preempt,\n\
";
        let (ctx, gaps) = stats_for(text);
        assert_eq!(ctx, 1);
        assert_eq!(gaps, vec![0]);
    }

    #[test]
    fn gap_avg_max_of_empty_is_zero() {
        assert_eq!(gap_avg_max_ns(&[]), (0, 0));
    }

    #[test]
    fn gap_avg_max_rounds_and_finds_the_maximum() {
        assert_eq!(gap_avg_max_ns(&[10, 20, 30]), (20, 30));
        assert_eq!(gap_avg_max_ns(&[1, 2]), (2, 2)); // 1.5 -> round-half-to-even -> 2
        assert_eq!(gap_avg_max_ns(&[2, 3]), (2, 3)); // 2.5 -> round-half-to-even -> 2
    }

    #[test]
    fn real_fixture_matches_v1s_golden_scheduling_stats_exactly() {
        // tests/expected/smp_basic/trace_model.json's summary.context_switches
        // == 2897; the live V1 parser's own `_trace_summary_snapshot` gives
        // gap_avg_ns == 14, gap_max_ns == 17 (both already confirmed against
        // its formatted "14.000 µs" / "17.000 µs" display strings too).
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let (ctx, gaps) = stats_for(&text);
        assert_eq!(ctx, 2897);
        assert_eq!(gap_avg_max_ns(&gaps), (14, 17));
    }
}
