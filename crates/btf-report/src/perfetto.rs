//! Perfetto / Chrome Trace Event JSON export. Port of V1's
//! `perfetto_export.py` (`build_perfetto_chrome_events`,
//! `build_perfetto_chrome_trace`, `export_perfetto`): opens in
//! <https://ui.perfetto.dev> and `chrome://tracing`. Timestamps are
//! microseconds (Chrome Trace convention); keys keep V1's insertion order
//! and the file is written compact, exactly like V1's
//! `json.dump(..., separators=(",", ":"), ensure_ascii=False)`.

use std::collections::HashMap;

use btf_core::format::sti::{
    is_interval_start_channel, is_interval_stop_channel, is_tag_sti_channel, tag_channel_label,
};
use btf_core::format::task_name::{task_display_name, task_merge_key};
use btf_core::format::time::ns_multiplier;
use btf_core::trace::Trace;

use crate::json::JsonValue;

const PID_CORES: i64 = 1;
const PID_TASKS: i64 = 2;
const PID_STI: i64 = 3;
const PID_INTERVALS: i64 = 4;
const PID_TAGS: i64 = 5;
const PID_SYNC: i64 = 6;

/// `_SYNC_OBJECT_TARGETS`.
const SYNC_OBJECT_TARGETS: [&str; 3] = ["mutex", "sem", "queue"];

fn obj(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn s(v: impl Into<String>) -> JsonValue {
    JsonValue::Str(v.into())
}

fn meta_process(pid: i64, name: &str) -> JsonValue {
    obj(vec![
        ("name", s("process_name")),
        ("ph", s("M")),
        ("pid", JsonValue::Int(pid)),
        ("args", obj(vec![("name", s(name))])),
    ])
}

fn meta_thread(pid: i64, tid: i64, name: &str) -> JsonValue {
    obj(vec![
        ("name", s("thread_name")),
        ("ph", s("M")),
        ("pid", JsonValue::Int(pid)),
        ("tid", JsonValue::Int(tid)),
        ("args", obj(vec![("name", s(name))])),
    ])
}

/// Optional export window: native timestamps, half-open `[lo, hi)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub lo: i64,
    pub hi: i64,
}

fn in_range(t: i64, w: Option<Window>) -> bool {
    w.map_or(true, |w| w.lo <= t && t < w.hi)
}

/// `_clip_span`: `[start, end)` clipped to the window, `None` if empty.
fn clip_span(start: i64, end: i64, w: Option<Window>) -> Option<(i64, i64)> {
    match w {
        None => (end > start).then_some((start, end)),
        Some(w) => {
            if end <= w.lo || start >= w.hi {
                return None;
            }
            let (cs, ce) = (start.max(w.lo), end.min(w.hi));
            (ce > cs).then_some((cs, ce))
        }
    }
}

fn skip_sti_channel(channel: &str, skip_sync: bool) -> bool {
    is_interval_start_channel(channel)
        || is_interval_stop_channel(channel)
        || is_tag_sti_channel(channel)
        || (skip_sync && SYNC_OBJECT_TARGETS.contains(&channel))
}

/// Port of `build_perfetto_chrome_events`.
pub fn perfetto_events(trace: &Trace, window: Option<Window>) -> Vec<JsonValue> {
    let mult = ns_multiplier(trace.meta.time_scale());
    let us = |v: i64| JsonValue::Float((v * mult) as f64 / 1000.0);
    let dur_us = |v: i64| JsonValue::Float(((v * mult) as f64 / 1000.0).max(0.0));
    let skip_sync = trace.has_sync_object_instrumentation;
    let mut events = Vec::new();

    // Cores / Tasks metadata.
    events.push(meta_process(PID_CORES, "Cores"));
    let mut core_tid: HashMap<String, i64> = HashMap::new();
    for (i, core) in trace.core_names.iter().enumerate() {
        core_tid.insert(core.clone(), i as i64 + 1);
        events.push(meta_thread(PID_CORES, i as i64 + 1, core));
    }
    events.push(meta_process(PID_TASKS, "Tasks"));
    let mut task_tid: HashMap<String, i64> = HashMap::new();
    for (i, mk) in trace.tasks.iter().enumerate() {
        let raw = trace.task_repr.get(mk).map_or(mk.as_str(), String::as_str);
        task_tid.insert(mk.clone(), i as i64 + 1);
        events.push(meta_thread(
            PID_TASKS,
            i as i64 + 1,
            &task_display_name(raw),
        ));
    }

    // Segments: discover missing tracks and emit run slices in one pass.
    for seg in &trace.segments {
        let Some((c_start, c_end)) = clip_span(seg.start, seg.end, window) else {
            continue;
        };
        let (seg_task, seg_core) = (trace.seg_task(seg), trace.seg_core(seg));
        if !seg_core.is_empty() && !core_tid.contains_key(seg_core) {
            let tid = core_tid.len() as i64 + 1;
            core_tid.insert(seg_core.to_string(), tid);
            events.push(meta_thread(PID_CORES, tid, seg_core));
        }
        let mk = task_merge_key(seg_task);
        let raw = trace.task_repr.get(&mk).map_or(seg_task, String::as_str);
        let label = task_display_name(raw);
        if !task_tid.contains_key(&mk) {
            let tid = task_tid.len() as i64 + 1;
            task_tid.insert(mk.clone(), tid);
            events.push(meta_thread(PID_TASKS, tid, &label));
        }
        let args = || {
            obj(vec![
                ("core", s(seg_core.to_string())),
                ("task", s(label.clone())),
            ])
        };
        if let Some(&ctid) = core_tid.get(seg_core) {
            events.push(obj(vec![
                ("name", s(label.clone())),
                ("cat", s("sched")),
                ("ph", s("X")),
                ("ts", us(c_start)),
                ("dur", dur_us(c_end - c_start)),
                ("pid", JsonValue::Int(PID_CORES)),
                ("tid", JsonValue::Int(ctid)),
                ("args", args()),
            ]));
        }
        events.push(obj(vec![
            ("name", s("run")),
            ("cat", s("sched")),
            ("ph", s("X")),
            ("ts", us(c_start)),
            ("dur", dur_us(c_end - c_start)),
            ("pid", JsonValue::Int(PID_TASKS)),
            ("tid", JsonValue::Int(task_tid[&mk])),
            ("args", args()),
        ]));
    }

    // Migrations as instant markers on the task track.
    for mig in &trace.migrations {
        if !in_range(mig.ns, window) {
            continue;
        }
        let Some(&tid) = task_tid.get(&*mig.merge_key) else {
            continue;
        };
        events.push(obj(vec![
            ("name", s("migrate")),
            ("cat", s("sched")),
            ("ph", s("i")),
            ("s", s("t")),
            ("ts", us(mig.ns)),
            ("pid", JsonValue::Int(PID_TASKS)),
            ("tid", JsonValue::Int(tid)),
            (
                "args",
                obj(vec![
                    ("from_core", s(mig.from_core.to_string())),
                    ("to_core", s(mig.to_core.to_string())),
                    ("gap_ns", JsonValue::Int(mig.gap_ns)),
                ]),
            ),
        ]));
    }

    // STI channels (interval markers, tags, and paired sync objects skipped).
    let sti_channels: Vec<&String> = trace
        .sti
        .sti_channels
        .iter()
        .filter(|ch| !skip_sti_channel(ch, skip_sync))
        .collect();
    let tick_times: Vec<i64> = trace
        .tick_sti_times
        .iter()
        .copied()
        .filter(|&t| in_range(t, window))
        .collect();
    let sti_events: Vec<_> = trace
        .sti_events
        .iter()
        .filter(|ev| !skip_sti_channel(&ev.target, skip_sync) && in_range(ev.time, window))
        .collect();
    if !sti_channels.is_empty() || !tick_times.is_empty() || !sti_events.is_empty() {
        events.push(meta_process(PID_STI, "STI"));
    }
    let mut sti_tid: HashMap<String, i64> = HashMap::new();
    for (i, ch) in sti_channels.iter().enumerate() {
        sti_tid.insert((*ch).clone(), i as i64 + 1);
        events.push(meta_thread(PID_STI, i as i64 + 1, ch));
    }
    for ev in &sti_events {
        let tid = match sti_tid.get(&*ev.target) {
            Some(&tid) => tid,
            None => {
                let tid = sti_tid.len() as i64 + 1;
                sti_tid.insert(ev.target.to_string(), tid);
                events.push(meta_thread(PID_STI, tid, &ev.target));
                tid
            }
        };
        let name = [&ev.note, &ev.event, &ev.target]
            .into_iter()
            .find(|v| !v.is_empty())
            .map_or(String::new(), |v| v.to_string());
        events.push(obj(vec![
            ("name", s(name)),
            ("cat", s("sti")),
            ("ph", s("i")),
            ("s", s("t")),
            ("ts", us(ev.time)),
            ("pid", JsonValue::Int(PID_STI)),
            ("tid", JsonValue::Int(tid)),
            (
                "args",
                obj(vec![
                    ("channel", s(ev.target.to_string())),
                    ("event", s(ev.event.to_string())),
                    ("note", s(ev.note.to_string())),
                    ("core", s(ev.core.to_string())),
                ]),
            ),
        ]));
    }
    if !tick_times.is_empty() {
        let tick_tid = sti_tid.len() as i64 + 1;
        events.push(meta_thread(PID_STI, tick_tid, "TICK"));
        for &t in &tick_times {
            events.push(obj(vec![
                ("name", s("TICK")),
                ("cat", s("sti")),
                ("ph", s("i")),
                ("s", s("t")),
                ("ts", us(t)),
                ("pid", JsonValue::Int(PID_STI)),
                ("tid", JsonValue::Int(tick_tid)),
            ]));
        }
    }

    // Paired intervals.
    let mut id_tid: Vec<(String, i64)> = trace
        .sti
        .interval_ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i as i64 + 1))
        .collect();
    let mut interval_events = Vec::new();
    for inst in &trace.sti.instances {
        let Some((c_start, c_end)) = clip_span(inst.start_ns, inst.stop_ns, window) else {
            continue;
        };
        let tid = match id_tid.iter().find(|(id, _)| *id == inst.id) {
            Some(&(_, tid)) => tid,
            None => {
                let tid = id_tid.len() as i64 + 1;
                id_tid.push((inst.id.clone(), tid));
                tid
            }
        };
        interval_events.push(obj(vec![
            ("name", s(inst.id.clone())),
            ("cat", s("interval")),
            ("ph", s("X")),
            ("ts", us(c_start)),
            ("dur", dur_us(c_end - c_start)),
            ("pid", JsonValue::Int(PID_INTERVALS)),
            ("tid", JsonValue::Int(tid)),
            (
                "args",
                obj(vec![
                    ("start_core", s(inst.start_core.clone())),
                    ("stop_core", s(inst.stop_core.clone())),
                    ("task_id", s(inst.task_id.clone().unwrap_or_default())),
                ]),
            ),
        ]));
    }
    if !interval_events.is_empty() {
        events.push(meta_process(PID_INTERVALS, "Intervals"));
        id_tid.sort_by_key(|&(_, tid)| tid);
        for (id, tid) in &id_tid {
            events.push(meta_thread(PID_INTERVALS, *tid, id));
        }
        events.extend(interval_events);
    }

    // Tag counter tracks.
    let mut tag_events = Vec::new();
    for (i, ch) in trace.sti.tag_channels.iter().enumerate() {
        let label = tag_channel_label(ch);
        for sample in trace
            .sti
            .tag_samples_by_channel
            .get(ch)
            .into_iter()
            .flatten()
        {
            if !in_range(sample.time_ns, window) {
                continue;
            }
            tag_events.push(obj(vec![
                ("name", s(label.clone())),
                ("cat", s("tag")),
                ("ph", s("C")),
                ("ts", us(sample.time_ns)),
                ("pid", JsonValue::Int(PID_TAGS)),
                ("tid", JsonValue::Int(i as i64 + 1)),
                (
                    "args",
                    obj(vec![
                        ("value", JsonValue::Float(sample.value)),
                        ("channel", s(ch.clone())),
                        ("core", s(sample.core.to_string())),
                    ]),
                ),
            ]));
        }
    }
    if !tag_events.is_empty() {
        events.push(meta_process(PID_TAGS, "Tags"));
        for (i, ch) in trace.sti.tag_channels.iter().enumerate() {
            events.push(meta_thread(PID_TAGS, i as i64 + 1, &tag_channel_label(ch)));
        }
        events.extend(tag_events);
    }

    // Sync object hold slices (only when sync STI is paired into objects).
    if skip_sync {
        let mut objects: Vec<_> = trace.sync_objects.values().collect();
        objects.sort_by_key(|o| o.order);
        let mut sync_events = Vec::new();
        let mut names: Vec<(i64, String)> = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            let tid = i as i64 + 1;
            let kind = if o.kind.is_empty() {
                "sync"
            } else {
                o.kind.as_str()
            };
            let thread_name = format!("{kind} {}", o.ptr).trim().to_string();
            names.push((tid, thread_name.clone()));
            let ident = || {
                vec![
                    ("kind", s(kind)),
                    ("ptr", s(o.ptr.clone())),
                    ("object", s(thread_name.clone())),
                ]
            };
            for (label, t) in [("create", o.create_ns), ("delete", o.delete_ns)] {
                let Some(t) = t.filter(|&t| in_range(t, window)) else {
                    continue;
                };
                sync_events.push(obj(vec![
                    ("name", s(label)),
                    ("cat", s("sync")),
                    ("ph", s("i")),
                    ("s", s("t")),
                    ("ts", us(t)),
                    ("pid", JsonValue::Int(PID_SYNC)),
                    ("tid", JsonValue::Int(tid)),
                    ("args", obj(ident())),
                ]));
            }
            for hold in &o.holds {
                let Some((c_start, c_end)) = clip_span(hold.start_ns, hold.stop_ns, window) else {
                    continue;
                };
                let holder = if hold.holder_label.is_empty() {
                    "hold".to_string()
                } else {
                    hold.holder_label.clone()
                };
                let mut args = ident();
                args.push(("take_core", s(hold.take_core.to_string())));
                args.push(("give_core", s(hold.give_core.to_string())));
                args.push(("signal", JsonValue::Bool(hold.signal)));
                sync_events.push(obj(vec![
                    ("name", s(holder)),
                    ("cat", s("sync")),
                    ("ph", s("X")),
                    ("ts", us(c_start)),
                    ("dur", dur_us(c_end - c_start)),
                    ("pid", JsonValue::Int(PID_SYNC)),
                    ("tid", JsonValue::Int(tid)),
                    ("args", obj(args)),
                ]));
            }
        }
        if !sync_events.is_empty() {
            events.push(meta_process(PID_SYNC, "Sync"));
            for (tid, name) in &names {
                events.push(meta_thread(PID_SYNC, *tid, name));
            }
            events.extend(sync_events);
        }
    }

    events
}

/// Port of `build_perfetto_chrome_trace`: the full JSON document.
pub fn perfetto_trace(trace: &Trace, window: Option<Window>) -> JsonValue {
    let mut other = vec![
        ("source", s("BTFViewer")),
        ("timeScale", s(trace.meta.time_scale())),
        ("time_min", JsonValue::Int(trace.time_min)),
        ("time_max", JsonValue::Int(trace.time_max)),
        (
            "btf_meta",
            JsonValue::Object(
                trace
                    .meta
                    .ordered()
                    .map(|(k, v)| (k.to_string(), s(v)))
                    .collect(),
            ),
        ),
    ];
    if let Some(w) = window {
        other.push(("export_lo", JsonValue::Int(w.lo)));
        other.push(("export_hi", JsonValue::Int(w.hi)));
    }
    obj(vec![
        (
            "traceEvents",
            JsonValue::Array(perfetto_events(trace, window)),
        ),
        ("displayTimeUnit", s("ns")),
        ("otherData", obj(other)),
    ])
}
