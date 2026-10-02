//! Application-event analysis.
//!
//! All 3 Application Events metrics are covered: intervals, tags,
//! lifecycle.

use btf_core::numeric::PySum;
use std::collections::{HashMap, HashSet};

use btf_core::format::sti::tag_channel_label;
use btf_core::format::task_name::parse_task_name;
use btf_core::numeric::round_half_to_even;
use btf_core::trace::Trace;

use crate::{percentile_index, EvidenceQuality};

/// One interval id's duration-variability summary across every instance
/// recorded for it. Port of `_interval_stats_rows`'s tuple, whole-trace
/// scope only (V1's own `lo`/`hi` scoping is a UI cursor-range concern —
/// `_interval_overlaps_range` always returns `true` when both are
/// `None`, so nothing is lost by skipping the clipping itself). Kept as
/// raw native-time-unit fields rather than V1's pre-formatted
/// `_format_time` strings, same "stable schema, not formatted strings"
/// rule as every other row in this crate. `EvidenceQuality::Derived` —
/// every field is arithmetic over already-measured
/// `interval_start`/`interval_stop` pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct IntervalStatsRow {
    pub id: String,
    /// `"Interval {id}"`, suffixed with `" · {owner}"` when every instance
    /// in scope names the same owning task, `" · (mixed)"` when they name
    /// different tasks, or left bare when no instance carries a task id
    /// at all.
    pub label: String,
    pub count: usize,
    pub min_ns: i64,
    pub avg_ns: i64,
    pub max_ns: i64,
    pub jitter_ns: i64,
    pub sigma_ns: i64,
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub p99_ns: i64,
    pub quality: EvidenceQuality,
}

/// One row per interval id with at least one paired instance, in
/// `Trace.sti.interval_ids`' own order (numeric ids first ascending, then
/// the rest alphabetically) — V1 itself never re-sorts these rows, so
/// this port doesn't either. Port of `_interval_stats_rows`.
pub fn interval_stats_rows(trace: &Trace) -> Vec<IntervalStatsRow> {
    // Task id (as `_parse_task_name` returns it, always plain decimal) ->
    // first-seen display name. Port of `_interval_stats_rows`'s own
    // `_tid_to_name` build. Note a real V1 quirk ported faithfully, not
    // fixed: an interval's own `task_id` is whatever token form the STI
    // note used (e.g. `"0x1F"` for a hex `tid:` token), so the lookup
    // below only succeeds when that token happened to be plain decimal —
    // a hex-token owner falls through to the `"task {t}"` fallback
    // instead of resolving to the real task name, exactly as V1 does.
    let mut tid_to_name: HashMap<String, String> = HashMap::new();
    for raw in trace.task_repr.values() {
        let (_, tid, name) = parse_task_name(raw);
        if let Some(tid) = tid {
            tid_to_name.entry(tid.to_string()).or_insert(name);
        }
    }

    let mut rows = Vec::new();
    for iid in &trace.sti.interval_ids {
        let Some(insts) = trace.sti.instances_by_id.get(iid) else {
            continue;
        };
        let mut samples: Vec<i64> = insts.iter().map(|i| i.stop_ns - i.start_ns).collect();
        if samples.is_empty() {
            continue;
        }

        let tids: HashSet<&String> = insts.iter().filter_map(|i| i.task_id.as_ref()).collect();
        let owner = if tids.len() == 1 {
            let t = *tids.iter().next().expect("len checked above");
            tid_to_name
                .get(t)
                .cloned()
                .unwrap_or_else(|| format!("task {t}"))
        } else if tids.len() > 1 {
            "(mixed)".to_string()
        } else {
            String::new()
        };
        let label = if owner.is_empty() {
            format!("Interval {iid}")
        } else {
            format!("Interval {iid} · {owner}")
        };

        samples.sort_unstable();
        let count = samples.len();
        let total: i64 = samples.iter().sum();
        let mean = total as f64 / count as f64;
        let min_ns = samples[0];
        let max_ns = samples[count - 1];
        let avg_ns = round_half_to_even(mean);
        let jitter_ns = max_ns - min_ns;
        let variance = samples.iter().map(|&v| (v as f64 - mean).powi(2)).py_sum() / count as f64;
        let sigma_ns = round_half_to_even(variance.sqrt());
        let p50_ns = samples[percentile_index(count, 0.50)];
        let p95_ns = samples[percentile_index(count, 0.95)];
        let p99_ns = samples[percentile_index(count, 0.99)];

        rows.push(IntervalStatsRow {
            id: iid.clone(),
            label,
            count,
            min_ns,
            avg_ns,
            max_ns,
            jitter_ns,
            sigma_ns,
            p50_ns,
            p95_ns,
            p99_ns,
            quality: EvidenceQuality::Derived,
        });
    }
    rows
}

/// One tag channel's value-variability summary across every sample
/// recorded for it. Port of `_tag_stats_rows`'s tuple, whole-trace scope
/// only (same as [`interval_stats_rows`]). Values are kept as raw `f64`,
/// unrounded — unlike [`IntervalStatsRow`]'s native-time-unit fields,
/// V1's own `avg`/`sigma` here stay floats too (`avg = total / count`,
/// no `int(round(...))`), so there's no rounding convention to match.
/// Computed from each sample's already-interpreted `value` (the default
/// "uint32" representation) — deliberately **not** porting V1's
/// per-channel representation override (`trace.tag_representations`,
/// letting a user reinterpret the same raw bits as int32/float32/
/// log2-uint32): that's a user-configured session preference with no
/// default derivable from the trace file itself, the same category of
/// UI/session state `sti_by_target`/`marker_by_id` are deferred for.
/// Confirmed on the golden fixture that the default representation's
/// output matches `_tag_stats_rows`'s own live output exactly, so this
/// scope limitation changes nothing for any trace that hasn't had a
/// representation override configured (i.e. every trace so far).
/// `EvidenceQuality::Derived` — arithmetic over already-measured samples.
#[derive(Debug, Clone, PartialEq)]
pub struct TagStatsRow {
    pub channel: String,
    pub label: String,
    pub count: usize,
    pub min: f64,
    pub avg: f64,
    pub max: f64,
    pub jitter: f64,
    pub sigma: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub quality: EvidenceQuality,
}

/// One row per tag channel with at least one sample, in
/// `Trace.sti.tag_channels`'s own order (tag channels are already sorted
/// numerically by [`btf_core::parser::sti::build_sti_derived`]) — V1
/// itself never re-sorts these rows either. Port of `_tag_stats_rows`.
pub fn tag_stats_rows(trace: &Trace) -> Vec<TagStatsRow> {
    let mut rows = Vec::new();
    for channel in &trace.sti.tag_channels {
        let Some(raw_samples) = trace.sti.tag_samples_by_channel.get(channel) else {
            continue;
        };
        let mut samples: Vec<f64> = raw_samples.iter().map(|s| s.value).collect();
        if samples.is_empty() {
            continue;
        }

        samples.sort_by(|a, b| {
            a.partial_cmp(b)
                .expect("tag sample values are always finite")
        });
        let count = samples.len();
        let total: f64 = samples.iter().py_sum();
        let avg = total / count as f64;
        let min = samples[0];
        let max = samples[count - 1];
        let jitter = max - min;
        let variance = samples.iter().map(|&v| (v - avg).powi(2)).py_sum() / count as f64;
        let sigma = variance.sqrt();
        let p50 = samples[percentile_index(count, 0.50)];
        let p95 = samples[percentile_index(count, 0.95)];
        let p99 = samples[percentile_index(count, 0.99)];

        rows.push(TagStatsRow {
            channel: channel.clone(),
            label: tag_channel_label(channel),
            count,
            min,
            avg,
            max,
            jitter,
            sigma,
            p50,
            p95,
            p99,
            quality: EvidenceQuality::Derived,
        });
    }
    rows
}

/// One task's lifecycle summary. Port of `_task_lifecycle_rows`'s tuple,
/// wrapping `btf-core`'s own [`btf_core::parser::lifecycle::
/// TaskLifecycleRow`] (already fully computed once during
/// `Trace::from_text` and cached on `Trace.task_lifecycle`, since the raw
/// events it needs aren't otherwise retained) with the
/// `quality: EvidenceQuality` field this crate's stable schema requires —
/// `btf-core` itself can't carry that field without a wrong-direction
/// dependency on `btf-analysis`. `EvidenceQuality::Measured` — every
/// field is a directly recorded timestamp or count, not a statistical
/// inference.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskLifecycleRow {
    pub mk: String,
    pub label: String,
    pub create_ns: Option<i64>,
    pub delete_ns: Option<i64>,
    pub suspend_count: usize,
    pub resume_count: usize,
    pub alive_ns: Option<i64>,
    pub event_count: usize,
    pub run_count: usize,
    pub quality: EvidenceQuality,
}

/// One row per task created in the trace or with at least one
/// `task`-channel STI lifecycle event, already sorted by label (then
/// merge key) by `Trace.task_lifecycle` itself. Port of
/// `_task_lifecycle_rows` (whole-trace scope).
pub fn task_lifecycle_rows(trace: &Trace) -> Vec<TaskLifecycleRow> {
    trace
        .task_lifecycle
        .iter()
        .map(|row| TaskLifecycleRow {
            mk: row.mk.clone(),
            label: row.label.clone(),
            create_ns: row.create_ns,
            delete_ns: row.delete_ns,
            suspend_count: row.suspend_count,
            resume_count: row.resume_count,
            alive_ns: row.alive_ns,
            event_count: row.event_count,
            run_count: row.run_count,
            quality: EvidenceQuality::Measured,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_trace() -> Trace {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        Trace::from_text(&text)
    }

    #[test]
    fn a_trace_with_no_intervals_has_no_interval_stats_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(interval_stats_rows(&trace).is_empty());
    }

    #[test]
    fn a_single_instance_has_zero_jitter_and_sigma() {
        let text = "\
1000,Core_0,0,STI,interval_start,0,trigger,5\n\
1300,Core_0,0,STI,interval_stop,0,trigger,5\n\
";
        let trace = Trace::from_text(text);
        let rows = interval_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "5");
        assert_eq!(rows[0].label, "Interval 5");
        assert_eq!(rows[0].count, 1);
        assert_eq!(rows[0].min_ns, 300);
        assert_eq!(rows[0].avg_ns, 300);
        assert_eq!(rows[0].max_ns, 300);
        assert_eq!(rows[0].jitter_ns, 0);
        assert_eq!(rows[0].sigma_ns, 0);
        assert_eq!(rows[0].p50_ns, 300);
        assert_eq!(rows[0].p95_ns, 300);
        assert_eq!(rows[0].p99_ns, 300);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn owner_resolves_to_the_single_task_name_and_falls_back_when_mixed() {
        // Two instances of interval "9": one on Worker[3] (tid 3), one on
        // Worker[4] (tid 4) — different owning tasks, so the label must
        // fall back to "(mixed)" rather than naming either one.
        let text = "\
0,Core_0,0,T,Worker[3],0,resume,\n\
100,Core_0,0,T,Worker[3],0,preempt,\n\
1000,Core_0,0,STI,interval_start,0,trigger,9 tid:3\n\
1200,Core_0,0,STI,interval_stop,0,trigger,9 tid:3\n\
2000,Core_0,0,STI,interval_start,0,trigger,9 tid:4\n\
2500,Core_0,0,STI,interval_stop,0,trigger,9 tid:4\n\
";
        let trace = Trace::from_text(text);
        let rows = interval_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Interval 9 · (mixed)");
        assert_eq!(rows[0].count, 2);
    }

    #[test]
    fn owner_resolves_to_the_single_owning_task_name() {
        let text = "\
0,Core_0,0,T,Worker[3],0,resume,\n\
100,Core_0,0,T,Worker[3],0,preempt,\n\
1000,Core_0,0,STI,interval_start,0,trigger,9 tid:3\n\
1200,Core_0,0,STI,interval_stop,0,trigger,9 tid:3\n\
2000,Core_0,0,STI,interval_start,0,trigger,9 tid:3\n\
2400,Core_0,0,STI,interval_stop,0,trigger,9 tid:3\n\
";
        let trace = Trace::from_text(text);
        let rows = interval_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Interval 9 · Worker");
        assert_eq!(rows[0].count, 2);
        assert_eq!(rows[0].min_ns, 200);
        assert_eq!(rows[0].max_ns, 400);
        assert_eq!(rows[0].avg_ns, 300);
        assert_eq!(rows[0].jitter_ns, 200);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_interval_stats_rows_exactly() {
        // Live V1 `_interval_stats_rows(trace)`: 12 rows, one per
        // interval id 0..11, in that exact (already-numeric-sorted)
        // order. Id 0 pins the full field set; the rest are checked on
        // count/min/max/avg to cover every row without repeating the
        // whole assertion block 12 times.
        let trace = fixture_trace();
        let rows = interval_stats_rows(&trace);
        assert_eq!(rows.len(), 12);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"]
        );

        assert_eq!(rows[0].label, "Interval 0 · Runner");
        assert_eq!(rows[0].count, 11);
        assert_eq!(rows[0].min_ns, 1_733);
        assert_eq!(rows[0].avg_ns, 26_755);
        assert_eq!(rows[0].max_ns, 95_236);
        assert_eq!(rows[0].jitter_ns, 93_503);
        assert_eq!(rows[0].sigma_ns, 28_460);
        assert_eq!(rows[0].p50_ns, 15_321);
        assert_eq!(rows[0].p95_ns, 95_236);
        assert_eq!(rows[0].p99_ns, 95_236);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);

        let expect = [
            ("1", "Interval 1 · (mixed)", 144, 289, 1_928, 10_377),
            ("2", "Interval 2 · (mixed)", 144, 477, 532, 1_337),
            ("3", "Interval 3 · (mixed)", 72, 172, 1_327, 9_955),
            ("4", "Interval 4 · (mixed)", 144, 274, 425, 1_506),
            ("5", "Interval 5 · (mixed)", 144, 213, 251, 281),
            ("6", "Interval 6 · (mixed)", 72, 56, 455, 6_621),
            ("7", "Interval 7 · Runner", 1, 2_555, 2_555, 2_555),
            ("8", "Interval 8 · Runner", 1, 93_647, 93_647, 93_647),
            ("9", "Interval 9 · Runner", 1, 4_538, 4_538, 4_538),
            ("10", "Interval 10 · Runner", 1, 1_631, 1_631, 1_631),
            ("11", "Interval 11 · Runner", 1, 60_642, 60_642, 60_642),
        ];
        for (row, (id, label, count, min_ns, avg_ns, max_ns)) in rows[1..].iter().zip(expect.iter())
        {
            assert_eq!(row.id, *id);
            assert_eq!(row.label, *label);
            assert_eq!(row.count, *count);
            assert_eq!(row.min_ns, *min_ns);
            assert_eq!(row.avg_ns, *avg_ns);
            assert_eq!(row.max_ns, *max_ns);
        }
    }

    #[test]
    fn a_trace_with_no_tag_samples_has_no_tag_stats_rows() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(tag_stats_rows(&trace).is_empty());
    }

    #[test]
    fn tag_stats_rows_computes_variability_over_three_samples() {
        let text = "\
1000,Core_0,0,STI,tag0_event,0,trigger,10\n\
2000,Core_0,0,STI,tag0_event,0,trigger,20\n\
3000,Core_0,0,STI,tag0_event,0,trigger,30\n\
";
        let trace = Trace::from_text(text);
        let rows = tag_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].channel, "tag0_event");
        assert_eq!(rows[0].label, "Tag 0");
        assert_eq!(rows[0].count, 3);
        assert_eq!(rows[0].min, 10.0);
        assert_eq!(rows[0].avg, 20.0);
        assert_eq!(rows[0].max, 30.0);
        assert_eq!(rows[0].jitter, 20.0);
        assert!((rows[0].sigma - 8.164_965_809_277_26).abs() < 1e-9);
        assert_eq!(rows[0].p50, 20.0);
        assert_eq!(rows[0].p95, 30.0);
        assert_eq!(rows[0].p99, 30.0);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_tag_stats_rows_exactly() {
        // Live V1 `_tag_stats_rows(trace)`: exactly one tag channel
        // (`tag0_event`) with 297 samples.
        let trace = fixture_trace();
        let rows = tag_stats_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].channel, "tag0_event");
        assert_eq!(rows[0].label, "Tag 0");
        assert_eq!(rows[0].count, 297);
        assert_eq!(rows[0].min, 8_320.0);
        assert!((rows[0].avg - 17_101.090_909_090_908).abs() < 1e-9);
        assert_eq!(rows[0].max, 38_656.0);
        assert_eq!(rows[0].jitter, 30_336.0);
        assert!((rows[0].sigma - 7_578.001_132_674_744).abs() < 1e-9);
        assert_eq!(rows[0].p50, 13_600.0);
        assert_eq!(rows[0].p95, 31_584.0);
        assert_eq!(rows[0].p99, 38_656.0);
        assert_eq!(rows[0].quality, EvidenceQuality::Derived);
    }

    #[test]
    fn an_empty_trace_has_no_lifecycle_rows() {
        assert!(task_lifecycle_rows(&Trace::from_text("")).is_empty());
    }

    #[test]
    fn task_lifecycle_row_combines_create_suspend_resume_delete_and_a_run() {
        let text = "\
0,Core_0,0,T,Worker[1],0,resume,create pri:2\n\
100,Core_0,0,T,Worker[1],0,preempt,\n\
1000,Core_0,0,STI,task,0,trigger,suspend Worker[1]\n\
1100,Core_0,0,STI,task,0,trigger,resume Worker[1]\n\
2000,Core_0,0,STI,task,0,trigger,delete Worker[1]\n\
";
        let trace = Trace::from_text(text);
        let rows = task_lifecycle_rows(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Worker[1]");
        assert_eq!(rows[0].create_ns, Some(0));
        assert_eq!(rows[0].delete_ns, Some(2_000));
        assert_eq!(rows[0].suspend_count, 1);
        assert_eq!(rows[0].resume_count, 1);
        assert_eq!(rows[0].alive_ns, Some(2_000));
        assert_eq!(rows[0].event_count, 4);
        assert_eq!(rows[0].run_count, 1);
        assert_eq!(rows[0].quality, EvidenceQuality::Measured);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_lifecycle_rows_exactly() {
        // Live V1 `_task_lifecycle_rows(trace)` (already cross-checked at
        // the `btf-core` level in `parser::lifecycle`'s own golden test):
        // 59 rows, 54 with a `delete_ns`, exactly 2 with a nonzero
        // `suspend_count` (both 4) and 2 with a nonzero `resume_count`
        // (both 4). This test only adds what's new at this layer: every
        // row carries `EvidenceQuality::Measured`.
        let trace = fixture_trace();
        let rows = task_lifecycle_rows(&trace);
        assert_eq!(rows.len(), 59);
        assert_eq!(rows.iter().filter(|r| r.delete_ns.is_some()).count(), 54);
        assert_eq!(rows.iter().filter(|r| r.suspend_count > 0).count(), 2);
        assert_eq!(rows.iter().filter(|r| r.resume_count > 0).count(), 2);
        assert!(rows.iter().all(|r| r.quality == EvidenceQuality::Measured));
    }
}
