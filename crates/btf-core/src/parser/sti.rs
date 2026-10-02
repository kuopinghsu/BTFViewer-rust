//! STI post-processing — part of V1's own post-processing: single-pass
//! routing of every `STI`-type raw event (excluding `TICK`, which never
//! reaches `sti_events` during V1's own initial scan either) into regular
//! channels, paired intervals, and tag samples. Port of `parser.py`'s
//! `_build_sti_derived`.

use std::collections::{BTreeSet, HashMap};

use crate::format::sti::{
    is_interval_start_channel, is_interval_stop_channel, is_tag_sti_channel, parse_interval_note,
    parse_tag_value,
};
use crate::format::try_parse_btf_int;

use super::{Events, Sym};

/// A paired `interval_start`/`interval_stop` span. Port of `parser.py`'s
/// `IntervalInstance`.
#[derive(Debug, Clone, PartialEq)]
pub struct IntervalInstance {
    pub id: String,
    pub start_ns: i64,
    pub stop_ns: i64,
    pub start_core: String,
    pub stop_core: String,
    pub task_id: Option<String>,
}

/// One numeric sample from a tag channel. Port of `parser.py`'s
/// `TagSample`.
#[derive(Debug, Clone, PartialEq)]
pub struct TagSample {
    pub channel: Sym,
    pub time_ns: i64,
    pub value: f64,
    pub core: Sym,
    pub raw_value: Sym,
    pub raw_uint32: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntervalMarker {
    pub time_ns: i64,
    pub is_start: bool,
}

/// Result of routing every `STI`-type event. Port of the complete 9-tuple
/// returned by V1 `_build_sti_derived`, including its two navigation indexes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StiDerived {
    /// Every non-interval-marker channel name, tag channels included
    /// (V1 adds a channel to this set before checking whether it's *also*
    /// a tag channel — the two lists overlap, this is not a bug), sorted
    /// by [`sti_channel_sort_key`].
    pub sti_channels: Vec<String>,
    /// Raw non-TICK STI events grouped by target in file order.
    pub events_by_target: HashMap<String, Vec<StiEvent>>,
    pub instances: Vec<IntervalInstance>,
    /// Distinct interval ids with at least one paired instance, sorted
    /// numerically first, then alphabetically for the rest.
    pub interval_ids: Vec<String>,
    pub instances_by_id: HashMap<String, Vec<IntervalInstance>>,
    /// `interval_start` markers with no matching `interval_stop` (or vice
    /// versa) left on the pairing stack at end of file.
    pub unmatched: usize,
    /// All start/stop markers grouped by display id and globally time-sorted
    /// within each group (starts precede stops at equal timestamps).
    pub interval_markers_by_id: HashMap<String, Vec<IntervalMarker>>,
    pub tag_channels: Vec<String>,
    pub tag_samples_by_channel: HashMap<String, Vec<TagSample>>,
}

/// Number of `STI`-type events (excluding `TICK` and tag channels) — the
/// exact quantity V1's `_trace_summary_snapshot` reports as `sti_events`
/// for the whole-trace scope. Computable directly from the raw events
/// without running the full [`build_sti_derived`] pass.
pub fn sti_event_count(events: &Events) -> usize {
    events
        .of_type("STI")
        .filter(|e| &**e.target != "TICK" && !is_tag_sti_channel(e.target))
        .count()
}

/// One non-`TICK` STI event as V1 keeps it (`StiEvent` dataclass): the
/// raw file-order list every STI consumer (sync objects, Perfetto export,
/// UI rows) reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StiEvent {
    pub time: i64,
    /// Source core (the `source` column, e.g. `Core_0`).
    pub core: Sym,
    pub target: Sym,
    pub event: Sym,
    pub note: Sym,
}

/// Every `STI` event except `TICK`, in file order — V1's `trace.sti_events`.
pub fn sti_events(events: &Events) -> Vec<StiEvent> {
    events
        .of_type("STI")
        .filter(|e| &**e.target != "TICK")
        .map(|e| StiEvent {
            time: e.time,
            core: e.source.clone(),
            target: e.target.clone(),
            event: e.event.clone(),
            note: e.note.clone(),
        })
        .collect()
}

/// Time of every `STI`-type event excluding `TICK` (which never reaches
/// V1's own `sti_events` list at the source either — see this module's
/// own doc comment), *including* tag channels — unlike [`sti_event_count`],
/// which excludes tags too. Sorted ascending. Port of V1's
/// `trace.sti_event_times` (`sorted(e.time for e in sti_events)`), used by
/// `_migration_sti_near_count` to flag migrations that happen near *any*
/// STI activity, tag samples included.
pub fn sti_event_times(events: &Events) -> Vec<i64> {
    let mut times: Vec<i64> = events
        .of_type("STI")
        .filter(|e| &**e.target != "TICK")
        .map(|e| e.time)
        .collect();
    times.sort_unstable();
    times
}

struct Marker {
    time: i64,
    is_start_ord: u8, // 0 = start, 1 = stop — starts sort first at equal `time`.
    is_start: bool,
    core: String,
    display_id: String,
    task_id: Option<String>,
    pair_key: String,
}

struct OpenStart {
    time: i64,
    core: String,
}

/// Runs the full STI routing pass. `events` is the *whole* raw-event
/// slice (as [`super::parse_lines`] produces) — non-`STI` events and
/// `TICK` are filtered out here, matching V1's own `sti_events` list
/// construction.
/// `map[key].push(value)`, allocating the key only the first time it's seen.
fn push_keyed<T>(map: &mut HashMap<String, Vec<T>>, key: &str, value: T) {
    match map.get_mut(key) {
        Some(list) => list.push(value),
        None => {
            map.insert(key.to_string(), vec![value]);
        }
    }
}

pub fn build_sti_derived(events: &Events) -> StiDerived {
    let mut channel_set: BTreeSet<String> = BTreeSet::new();
    let mut markers: Vec<Marker> = Vec::new();
    let mut tag_samples: HashMap<String, Vec<TagSample>> = HashMap::new();
    let mut events_by_target: HashMap<String, Vec<StiEvent>> = HashMap::new();

    for ev in events.of_type("STI") {
        if &**ev.target == "TICK" {
            continue;
        }
        push_keyed(
            &mut events_by_target,
            ev.target,
            StiEvent {
                time: ev.time,
                core: ev.source.clone(),
                target: ev.target.clone(),
                event: ev.event.clone(),
                note: ev.note.clone(),
            },
        );
        let is_start = is_interval_start_channel(ev.target);
        let is_stop = is_interval_stop_channel(ev.target);
        if is_start || is_stop {
            // `display_id` is always the note's interval-id part: when a
            // "tid:" suffix is present it's parse_interval_note's own
            // first element; when absent, that element already equals the
            // pairing key (both are the whole note) — so there is no
            // actual "iid vs pair_key" choice to make here, unlike a
            // naive reading of `display_id = iid if task_id is not None
            // else pair_key` might suggest.
            let (display_id, task_id, pair_key) = parse_interval_note(ev.note);
            markers.push(Marker {
                time: ev.time,
                is_start_ord: u8::from(!is_start),
                is_start,
                core: ev.source.to_string(),
                display_id,
                task_id,
                pair_key,
            });
            continue;
        }
        if !channel_set.contains(&**ev.target) {
            channel_set.insert(ev.target.to_string());
        }
        if is_tag_sti_channel(ev.target) {
            if let Some(value) = parse_tag_value(ev.note) {
                push_keyed(
                    &mut tag_samples,
                    ev.target,
                    TagSample {
                        channel: ev.target.clone(),
                        time_ns: ev.time,
                        value,
                        core: ev.source.clone(),
                        raw_value: ev.note.clone(),
                        raw_uint32: value as u32, // exact: `value` is a masked u32 widened losslessly.
                    },
                );
            }
        }
    }

    // Stable sort by (time, is_start_ord) — starts before stops at an
    // equal timestamp, matching Python's `markers.sort(key=lambda m: (m[0], m[1]))`.
    markers.sort_by_key(|m| (m.time, m.is_start_ord));

    let mut open_stacks: HashMap<String, Vec<OpenStart>> = HashMap::new();
    let mut instances: Vec<IntervalInstance> = Vec::new();
    let mut interval_markers_by_id: HashMap<String, Vec<IntervalMarker>> = HashMap::new();
    for m in &markers {
        interval_markers_by_id
            .entry(m.display_id.clone())
            .or_default()
            .push(IntervalMarker {
                time_ns: m.time,
                is_start: m.is_start,
            });
        if m.is_start {
            open_stacks
                .entry(m.pair_key.clone())
                .or_default()
                .push(OpenStart {
                    time: m.time,
                    core: m.core.clone(),
                });
            continue;
        }
        let Some(stack) = open_stacks.get_mut(&m.pair_key) else {
            continue;
        };
        let Some(start) = stack.pop() else {
            continue;
        };
        if m.time > start.time {
            instances.push(IntervalInstance {
                id: m.display_id.clone(),
                start_ns: start.time,
                stop_ns: m.time,
                start_core: start.core,
                stop_core: m.core.clone(),
                task_id: m.task_id.clone(),
            });
        }
    }
    let unmatched: usize = open_stacks.values().map(Vec::len).sum();

    let mut instances_by_id: HashMap<String, Vec<IntervalInstance>> = HashMap::new();
    for inst in &instances {
        instances_by_id
            .entry(inst.id.clone())
            .or_default()
            .push(inst.clone());
    }
    for lst in instances_by_id.values_mut() {
        lst.sort_by_key(|i| (i.start_ns, i.stop_ns));
    }
    let mut interval_ids: Vec<String> = instances_by_id.keys().cloned().collect();
    interval_ids.sort_by_key(|s| interval_id_sort_key(s));

    for lst in tag_samples.values_mut() {
        lst.sort_by(|a, b| {
            (a.time_ns, a.value)
                .partial_cmp(&(b.time_ns, b.value))
                .unwrap()
        });
    }
    let mut tag_channels: Vec<String> = tag_samples.keys().cloned().collect();
    tag_channels.sort_by_key(|c| sti_channel_sort_key(c));

    let mut sti_channels: Vec<String> = channel_set.into_iter().collect();
    sti_channels.sort_by_key(|c| sti_channel_sort_key(c));

    StiDerived {
        sti_channels,
        events_by_target,
        instances,
        interval_ids,
        instances_by_id,
        unmatched,
        interval_markers_by_id,
        tag_channels,
        tag_samples_by_channel: tag_samples,
    }
}

/// Port of `_sti_channel_sort_key`: tag channels first (`tag_event`, then
/// `tag0_event`..`tag7_event` in digit order), then everything else
/// alphabetically (case-insensitive — V1 lowercases before comparing).
fn sti_channel_sort_key(channel: &str) -> (u8, i32, String) {
    let lower = channel.to_ascii_lowercase();
    if is_tag_sti_channel(channel) {
        let digit = lower
            .strip_prefix("tag")
            .and_then(|rest| rest.strip_suffix("_event"))
            .filter(|d| !d.is_empty())
            .and_then(|d| d.parse::<i32>().ok());
        (0, digit.unwrap_or(-1), lower)
    } else {
        (1, 0, lower)
    }
}

/// Port of `_id_sort_key`: numeric ids sort numerically before any
/// non-numeric id, which sorts alphabetically. Known divergence: Python's
/// `int(s)` also accepts `_`-separated digit groups (e.g. `"1_000"`) and
/// surrounding whitespace; `str::parse::<i64>` accepts neither. Revisit
/// only if a real interval id ever uses either form.
fn interval_id_sort_key(s: &str) -> (u8, i64, String) {
    match s.trim().parse::<i64>() {
        Ok(n) => (0, n, String::new()),
        Err(_) => (1, 0, s.to_string()),
    }
}

/// `(time, tick_count)` for every literal `STI` `TICK` event, sorted by
/// time — V1 re-sorts these explicitly (`sorted(tick_sti_notes, key=lambda
/// p: p[0])`) rather than assuming the raw event stream is already time
/// order, so this does too. `tick_count` is `None` when the note isn't a
/// parseable integer token. Deliberately split out from
/// [`build_sti_derived`], which excludes `TICK` from every other STI
/// channel — port of the `STI`/`TICK` branch in `_parse_btf`'s own
/// initial scan (`tick_sti_notes`).
pub fn tick_sti_signals(events: &Events) -> (Vec<i64>, Vec<Option<i64>>) {
    let mut pairs: Vec<(i64, Option<i64>)> = events
        .of_type("STI")
        .filter(|ev| &**ev.target == "TICK")
        .map(|ev| (ev.time, try_parse_btf_int(ev.note.trim())))
        .collect();
    pairs.sort_by_key(|p| p.0);
    pairs.into_iter().unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_lines;

    fn derive(text: &str) -> StiDerived {
        build_sti_derived(&parse_lines(text).events)
    }

    #[test]
    fn a_matched_interval_produces_one_instance() {
        let d = derive(
            "\
1000,Core_0,0,STI,interval_start,0,trigger,5\n\
1200,Core_1,0,STI,interval_stop,0,trigger,5\n\
",
        );
        assert_eq!(
            d.instances,
            vec![IntervalInstance {
                id: "5".to_string(),
                start_ns: 1000,
                stop_ns: 1200,
                start_core: "Core_0".to_string(),
                stop_core: "Core_1".to_string(),
                task_id: None,
            }]
        );
        assert_eq!(d.unmatched, 0);
        assert_eq!(d.interval_ids, vec!["5".to_string()]);
    }

    #[test]
    fn a_zero_length_interval_is_dropped() {
        // stop at the exact same time as start — `m.time > start.time` is
        // false, so it never becomes an instance, but it *is* still
        // consumed off the stack (not left "unmatched").
        let d = derive(
            "\
1000,Core_0,0,STI,interval_start,0,trigger,5\n\
1000,Core_0,0,STI,interval_stop,0,trigger,5\n\
",
        );
        assert!(d.instances.is_empty());
        assert_eq!(d.unmatched, 0);
    }

    #[test]
    fn an_unmatched_start_is_counted_but_produces_no_instance() {
        let d = derive("1000,Core_0,0,STI,interval_start,0,trigger,5\n");
        assert!(d.instances.is_empty());
        assert_eq!(d.unmatched, 1);
    }

    #[test]
    fn a_stop_with_no_open_start_is_silently_ignored() {
        let d = derive("1000,Core_0,0,STI,interval_stop,0,trigger,5\n");
        assert!(d.instances.is_empty());
        assert_eq!(d.unmatched, 0); // never pushed to a stack in the first place
    }

    #[test]
    fn intervals_only_pair_within_the_same_task_id() {
        // Two interval id "5" spans for different tasks (tid:1 vs tid:2)
        // must not cross-pair even though they share the same note id.
        let d = derive(
            "\
1000,Core_0,0,STI,interval_start,0,trigger,5 tid:1\n\
1100,Core_0,0,STI,interval_start,0,trigger,5 tid:2\n\
1200,Core_0,0,STI,interval_stop,0,trigger,5 tid:1\n\
1300,Core_0,0,STI,interval_stop,0,trigger,5 tid:2\n\
",
        );
        assert_eq!(d.instances.len(), 2);
        assert_eq!(d.unmatched, 0);
        assert!(d
            .instances
            .iter()
            .any(|i| i.start_ns == 1000 && i.stop_ns == 1200));
        assert!(d
            .instances
            .iter()
            .any(|i| i.start_ns == 1100 && i.stop_ns == 1300));
    }

    #[test]
    fn nested_same_id_intervals_pair_lifo() {
        // Two starts then two stops of the *same* plain id ("5", no tid)
        // — pairing is LIFO (a stack), so the stops pair with the most
        // recently opened start first (innermost-first), not FIFO.
        let d = derive(
            "\
1000,Core_0,0,STI,interval_start,0,trigger,5\n\
1050,Core_0,0,STI,interval_start,0,trigger,5\n\
1100,Core_0,0,STI,interval_stop,0,trigger,5\n\
1200,Core_0,0,STI,interval_stop,0,trigger,5\n\
",
        );
        assert_eq!(d.unmatched, 0);
        assert_eq!(d.instances.len(), 2);
        assert!(d
            .instances
            .iter()
            .any(|i| i.start_ns == 1050 && i.stop_ns == 1100));
        assert!(d
            .instances
            .iter()
            .any(|i| i.start_ns == 1000 && i.stop_ns == 1200));
    }

    #[test]
    fn sti_events_and_tag_samples_share_their_names() {
        let d = derive(
            "\
1000,Core_0,0,STI,mutex,0,trigger,take_mutex\n\
1100,Core_0,0,STI,mutex,0,trigger,take_mutex\n\
1200,Core_0,0,STI,tag0_event,0,sample,42\n\
1300,Core_0,0,STI,tag0_event,0,sample,42\n\
",
        );
        let [a, b] = &d.events_by_target["mutex"][..] else {
            panic!("two mutex events")
        };
        assert!(Sym::ptr_eq(&a.core, &b.core));
        assert!(Sym::ptr_eq(&a.target, &b.target));
        assert!(Sym::ptr_eq(&a.note, &b.note));
        let [x, y] = &d.tag_samples_by_channel["tag0_event"][..] else {
            panic!("two tag samples")
        };
        assert!(Sym::ptr_eq(&x.channel, &y.channel));
        assert!(Sym::ptr_eq(&x.core, &a.core));
    }

    #[test]
    fn regular_and_tag_channels_both_land_in_sti_channels() {
        let d = derive(
            "\
1000,Core_0,0,STI,mutex,0,trigger,take_mutex\n\
1000,Core_0,0,STI,tag0_event,0,sample,42\n\
",
        );
        // Tag channels are *not* excluded from sti_channels — V1 adds a
        // channel to that set unconditionally, then separately checks
        // whether it's also a tag channel.
        assert_eq!(
            d.sti_channels,
            vec!["tag0_event".to_string(), "mutex".to_string()]
        );
        assert_eq!(d.tag_channels, vec!["tag0_event".to_string()]);
        assert_eq!(d.tag_samples_by_channel["tag0_event"][0].value, 42.0);
        assert_eq!(&*d.events_by_target["mutex"][0].note, "take_mutex");
        assert_eq!(d.events_by_target["tag0_event"][0].time, 1000);
    }

    #[test]
    fn interval_marker_index_keeps_unmatched_and_equal_time_order() {
        let d = derive(
            "\
900,Core_0,0,STI,interval_stop,0,trigger,7\n\
1000,Core_0,0,STI,interval_stop,0,trigger,7\n\
1000,Core_0,0,STI,interval_start,0,trigger,7\n\
1100,Core_0,0,STI,interval_start,0,trigger,8\n",
        );
        let seven = &d.interval_markers_by_id["7"];
        assert_eq!(seven.len(), 3);
        assert_eq!(
            seven
                .iter()
                .map(|marker| (marker.time_ns, marker.is_start))
                .collect::<Vec<_>>(),
            [(900, false), (1000, true), (1000, false)]
        );
        assert_eq!(d.interval_markers_by_id["8"][0].time_ns, 1100);
    }

    #[test]
    fn sti_channel_sort_puts_tags_first_by_digit_then_alphabetical() {
        let d = derive(
            "\
1,Core_0,0,STI,zzz,0,e,\n\
1,Core_0,0,STI,aaa,0,e,\n\
1,Core_0,0,STI,tag1_event,0,e,1\n\
1,Core_0,0,STI,tag_event,0,e,1\n\
",
        );
        assert_eq!(
            d.sti_channels,
            vec![
                "tag_event".to_string(),
                "tag1_event".to_string(),
                "aaa".to_string(),
                "zzz".to_string(),
            ]
        );
    }

    #[test]
    fn tick_events_never_reach_sti_derivation() {
        let d = derive("1000,Core_0,0,STI,TICK,0,trigger,\n");
        assert!(d.sti_channels.is_empty());
        assert!(d.instances.is_empty());
    }

    #[test]
    fn sti_event_count_excludes_tick_and_tags_but_keeps_interval_markers() {
        let text = "\
1000,Core_0,0,STI,TICK,0,trigger,\n\
1000,Core_0,0,STI,tag0_event,0,sample,1\n\
1000,Core_0,0,STI,mutex,0,trigger,take_mutex\n\
1000,Core_0,0,STI,interval_start,0,trigger,5\n\
1100,Core_0,0,STI,interval_stop,0,trigger,5\n\
";
        assert_eq!(sti_event_count(&parse_lines(text).events), 3); // mutex + start + stop
    }

    #[test]
    fn real_fixture_matches_v1s_golden_sti_event_count_exactly() {
        // tests/expected/smp_basic/trace_model.json's summary.sti_events == 3134.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        let parsed = parse_lines(&text);
        assert_eq!(sti_event_count(&parsed.events), 3134);

        // Every interval_start/interval_stop line in this fixture pairs up
        // cleanly (736 of each, confirmed by direct inspection) — a real,
        // if not officially "golden", cross-check that the pairing logic
        // isn't silently dropping or double-counting anything.
        let d = build_sti_derived(&parsed.events);
        assert_eq!(d.instances.len(), 736);
        assert_eq!(d.unmatched, 0);
        assert_eq!(
            d.tag_samples_by_channel.get("tag0_event").map(Vec::len),
            Some(297)
        );

        let (times, counts) = tick_sti_signals(&parsed.events);
        assert_eq!(times.len(), 321);
        assert_eq!(counts.len(), 321);
        assert_eq!(times[0], 1_014_353);
        assert_eq!(counts[0], Some(0));

        // Live V1: len(trace.sti_event_times) == 3431 (3134 non-tag STI
        // events + 297 tag0_event samples, TICK excluded) — confirms tag
        // channels stay *in* this list, unlike `sti_event_count`.
        let sti_times = sti_event_times(&parsed.events);
        assert_eq!(sti_times.len(), 3431);
        assert_eq!(sti_times[0], 1_013_290);
        assert_eq!(*sti_times.last().unwrap(), 1_310_534);
        assert!(sti_times.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn tick_sti_signals_sorts_by_time_and_ignores_non_tick_sti_events() {
        let text = "\
2000,Core_0,0,STI,TICK,0,trigger,1\n\
1000,Core_0,0,STI,TICK,0,trigger,0\n\
1500,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
3000,Core_0,0,STI,TICK,0,trigger,not-a-number\n\
";
        let parsed = parse_lines(text);
        let (times, counts) = tick_sti_signals(&parsed.events);
        assert_eq!(times, vec![1000, 2000, 3000]);
        assert_eq!(counts, vec![Some(0), Some(1), None]);
    }
}
