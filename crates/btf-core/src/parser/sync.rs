//! Sync-object (mutex/semaphore/queue) event tracking — part of V1's own
//! post-processing. Port of `parser.py`'s
//! `_build_sync_object_data`: replays every `create`/`take`/`give`/
//! `delete`/`send`/`recv` STI event against `mutex`/`sem`/`queue` targets,
//! in time order, and reconstructs per-object hold intervals plus a flat,
//! time-sorted list of correctness issues (orphan gives, cross-task
//! gives, a lock bouncing cores while held, deletes/end-of-trace with an
//! unmatched take/give, and a whole-trace "N mutexes still held by M
//! tasks" deadlock-risk warning).

use std::collections::{HashMap, HashSet};

use crate::format::sync::parse_sync_object_note;
use crate::format::task_name::{task_display_name, task_merge_key};

use super::migrations::Migration;
use super::segments::{build_core_lookup, Segment};
use super::{Events, RawEvent, Sym};
use crate::symbols::SymbolTable;

/// `create`/`take`/`give`/`delete`/`send`/`recv` events on any other STI
/// target don't participate in sync-object tracking at all. Port of
/// `_SYNC_OBJECT_TARGETS`.
fn is_sync_object_target(target: &str) -> bool {
    matches!(target, "mutex" | "sem" | "queue")
}

/// Every `(time_ns, source_core)` STI signal that V1 treats as a possible
/// blocking cause for the following off-CPU gap: a `take...` or `recv...`
/// note on a mutex/semaphore/queue channel. Prefix matching is deliberately
/// case-sensitive, matching `_classify_offcpu_gaps`'s `startswith` checks.
pub fn sync_wait_signals(events: &Events) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = events
        .of_type("STI")
        .filter(|ev| {
            is_sync_object_target(ev.target)
                && (ev.note.starts_with("take") || ev.note.starts_with("recv"))
        })
        .map(|ev| (ev.time, ev.source.to_string()))
        .collect();
    out.sort();
    out
}

/// A `give` this soon after `create` is the kernel's own initial-value
/// give (mutexes/semaphores created already-given) — synthetic, not a
/// real release, and dropped rather than opened as a hold. Port of
/// `_POST_CREATE_GIVE_MAX_NS`.
const POST_CREATE_GIVE_MAX_NS: i64 = 1000;

/// `"{kind}:{ptr}"` — port of `_sync_object_key`.
pub fn sync_object_key(kind: &str, ptr: &str) -> String {
    format!("{kind}:{ptr}")
}

/// One reconstructed hold interval: `holder_mk`/`holder_label` and
/// `take_core`/`give_core` are always taken from the *take-side* and
/// *give-side* event respectively (whichever positional role each played
/// in the pairing — see [`record_hold`]'s doc comment for the one case,
/// FIFO queue pairing, where that isn't the intuitive "whoever received
/// the resource" reading). `start_ns`/`stop_ns` reflect actual
/// chronological order, which for a semaphore/queue pairing can have the
/// give-side event *before* the take-side one (`signal: true`).
#[derive(Debug, Clone, PartialEq)]
pub struct Hold {
    pub start_ns: i64,
    pub stop_ns: i64,
    pub duration_ns: i64,
    pub holder_mk: Option<String>,
    pub holder_label: String,
    pub take_core: Sym,
    pub give_core: Sym,
    /// `true` when the give-side event happened *before* the take-side one
    /// chronologically (a semaphore/queue signal waiting to be consumed),
    /// `false` for the normal take-then-give order.
    pub signal: bool,
}

/// One correctness issue found while replaying a sync object's events.
/// `obj_key`/`ptr`/`kind_label` are only filled in once an issue is
/// flattened into the function's returned list (see
/// [`build_sync_object_data`]) — while still attached to its
/// [`SyncObject`], they're `None`/empty, matching V1's dict shape before
/// `**iss` merges those three keys in. `objects` is only non-empty for the
/// one global `deadlock_risk` issue, which also leaves `core`/`task_mk`/
/// `task_label` at their defaults (V1's dict for that issue never has
/// those keys at all).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncIssue {
    pub kind: String,
    pub severity: String,
    pub time_ns: i64,
    pub core: String,
    pub task_mk: Option<String>,
    pub task_label: String,
    pub detail: String,
    pub obj_key: Option<String>,
    pub ptr: String,
    pub kind_label: String,
    pub objects: Vec<String>,
}

/// One tracked sync object (a single `mutex`/`sem`/`queue` pointer's
/// lifetime). Port of the `dict` `_build_sync_object_data` builds per
/// object — its `open_takes`/`open_gives` working state is not part of
/// this public type: by the time the function returns, every object's
/// open lists have already been drained into `issues` (unmatched-take/
/// unmatched-give) and cleared, exactly as V1 leaves them (empty, but
/// still present) on its own `dict`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncObject {
    pub key: String,
    pub kind: String,
    pub ptr: String,
    pub create_ns: Option<i64>,
    pub delete_ns: Option<i64>,
    pub holds: Vec<Hold>,
    pub issues: Vec<SyncIssue>,
    /// Merge keys of every task that had to wait for this object while it
    /// was already held by a *different* task.
    pub waiters: HashSet<String>,
    /// The deepest number of simultaneously open takes ever reached.
    pub max_nest: usize,
    /// Position in V1's `objects` dict: the order keys were first seen
    /// while walking the time-sorted sync events (a later `create` for an
    /// existing key replaces the object but, like a Python dict
    /// reassignment, keeps its position). `HashMap` iteration has no
    /// order, so consumers that must reproduce V1's order sort by this.
    pub order: usize,
}

/// A pending (unmatched) take or give, recorded until its counterpart
/// arrives. Port of the small dict V1 builds for each open take/give.
#[derive(Debug, Clone)]
struct PendingRec {
    time_ns: i64,
    task_mk: Option<String>,
    task_label: String,
    core: Sym,
}

struct ObjState {
    key: String,
    kind: String,
    ptr: String,
    create_ns: Option<i64>,
    delete_ns: Option<i64>,
    holds: Vec<Hold>,
    issues: Vec<SyncIssue>,
    waiters: HashSet<String>,
    max_nest: usize,
    open_takes: Vec<PendingRec>,
    open_gives: Vec<PendingRec>,
}

impl ObjState {
    fn empty(kind: &str, ptr: &str) -> Self {
        Self {
            key: sync_object_key(kind, ptr),
            kind: kind.to_string(),
            ptr: ptr.to_string(),
            create_ns: None,
            delete_ns: None,
            holds: Vec::new(),
            issues: Vec::new(),
            waiters: HashSet::new(),
            max_nest: 0,
            open_takes: Vec::new(),
            open_gives: Vec::new(),
        }
    }

    fn into_object(self) -> SyncObject {
        SyncObject {
            key: self.key,
            kind: self.kind,
            ptr: self.ptr,
            create_ns: self.create_ns,
            delete_ns: self.delete_ns,
            holds: self.holds,
            issues: self.issues,
            waiters: self.waiters,
            max_nest: self.max_nest,
            order: 0,
        }
    }

    fn is_post_create_kernel_give(&self, time_ns: i64) -> bool {
        matches!(self.create_ns, Some(create_ns) if time_ns - create_ns <= POST_CREATE_GIVE_MAX_NS)
    }
}

/// `take`/`give` are positional roles, not "who ends up holding it" —
/// `holder_mk`/`holder_label`/`take_core`/`give_core` always come from
/// whichever event was passed as `take`/`give` respectively, regardless of
/// chronological order. For a normal mutex/regular acquire-then-release
/// this reads naturally (the task that *took* it is the holder). For a
/// semaphore/queue signal-then-consume pairing, callers deliberately pass
/// the give-side event as the `take` parameter (see the `"sem"`/`"queue"`
/// branches in [`build_sync_object_data`]) — so `holder_mk` there ends up
/// being the *signaling* task, not the consumer. This is exactly what
/// `_record_hold` does in `parser.py`; ported literally, not "fixed", since
/// downstream consumers already expect this shape.
fn record_hold(obj: &mut ObjState, take: &PendingRec, give: &PendingRec, take_first: bool) {
    let (start, stop) = if take_first {
        (take, give)
    } else {
        (give, take)
    };
    obj.holds.push(Hold {
        start_ns: start.time_ns,
        stop_ns: stop.time_ns,
        duration_ns: stop.time_ns - start.time_ns,
        holder_mk: take.task_mk.clone(),
        holder_label: take.task_label.clone(),
        take_core: take.core.clone(),
        give_core: give.core.clone(),
        signal: !take_first,
    });
}

/// The merge key of whatever task was running on `core` at `time_ns`,
/// advancing a per-core cursor into `core_segs` monotonically (valid only
/// because callers always invoke this with non-decreasing `time_ns` per
/// core — true here since events are processed in one global
/// `(time, action)`-sorted pass). Port of `_task_mk_at`.
fn task_mk_at(
    core_segs: &HashMap<String, Vec<Segment>>,
    symbols: &SymbolTable,
    core_cursor: &mut HashMap<String, usize>,
    mk_cache: &mut HashMap<String, String>,
    core: &str,
    time_ns: i64,
) -> Option<String> {
    let segs = core_segs.get(core)?;
    if segs.is_empty() {
        return None;
    }
    let mut i = *core_cursor.get(core).unwrap_or(&0);
    let n = segs.len();
    while i < n && segs[i].end < time_ns {
        i += 1;
    }
    core_cursor.insert(core.to_string(), i);
    if i >= n {
        return None;
    }
    let s = &segs[i];
    if s.start > time_ns || s.end < time_ns {
        return None;
    }
    let task = symbols.task(s.task);
    Some(
        mk_cache
            .entry(task.to_string())
            .or_insert_with(|| task_merge_key(task))
            .clone(),
    )
}

/// Replays every sync-object STI event in `events` against `segments`'
/// per-core timelines and returns `(objects, flat_issues, has_sync)`.
/// `has_sync` is `false` (with both collections empty) when no event in
/// `events` is a parseable sync-object action at all — port of
/// `_build_sync_object_data`'s early `return {}, [], False`.
pub fn build_sync_object_data(
    events: &Events,
    segments: &[Segment],
    symbols: &SymbolTable,
    time_max: i64,
) -> (HashMap<String, SyncObject>, Vec<SyncIssue>, bool) {
    let lookup = build_core_lookup(segments, symbols);

    // (event, action, ptr), time-sorted with ties broken by action text —
    // stable, so remaining ties keep the original (file) order, matching
    // Python's stable `list.sort`.
    let mut candidates: Vec<(RawEvent<'_>, String, String)> = Vec::new();
    for ev in events.of_type("STI") {
        if !is_sync_object_target(ev.target) {
            continue;
        }
        if let Some((action, ptr)) = parse_sync_object_note(ev.note) {
            candidates.push((ev, action, ptr));
        }
    }
    candidates.sort_by(|a, b| (a.0.time, &a.1).cmp(&(b.0.time, &b.1)));

    if candidates.is_empty() {
        return (HashMap::new(), Vec::new(), false);
    }

    let mut objects: HashMap<String, ObjState> = HashMap::new();
    let mut core_cursor: HashMap<String, usize> = HashMap::new();
    let mut mk_cache: HashMap<String, String> = HashMap::new();

    let mut first_seen: HashMap<String, usize> = HashMap::new();
    for (ev, action, ptr) in &candidates {
        let key = sync_object_key(ev.target, ptr);
        let next = first_seen.len();
        first_seen.entry(key.clone()).or_insert(next);

        if action == "create" {
            let mut obj = ObjState::empty(ev.target, ptr);
            obj.create_ns = Some(ev.time);
            objects.insert(key, obj);
            continue;
        }

        let task_mk = task_mk_at(
            &lookup.core_segs,
            symbols,
            &mut core_cursor,
            &mut mk_cache,
            ev.source,
            ev.time,
        );
        let task_label = match &task_mk {
            Some(mk) => {
                let raw = lookup
                    .task_repr
                    .get(mk)
                    .cloned()
                    .unwrap_or_else(|| mk.clone());
                task_display_name(&raw)
            }
            None => "?".to_string(),
        };

        let obj = objects
            .entry(key)
            .or_insert_with(|| ObjState::empty(ev.target, ptr));

        match action.as_str() {
            "take" | "recv" => {
                let rec = PendingRec {
                    time_ns: ev.time,
                    task_mk: task_mk.clone(),
                    task_label: task_label.clone(),
                    core: ev.source.clone(),
                };
                if obj.kind == "sem" && !obj.open_gives.is_empty() {
                    let give = obj.open_gives.remove(0);
                    record_hold(obj, &rec, &give, false);
                } else if obj.kind == "queue" && !obj.open_gives.is_empty() {
                    let send = obj.open_gives.remove(0);
                    record_hold(obj, &send, &rec, true);
                } else {
                    if let (Some(mk), Some(last)) = (&task_mk, obj.open_takes.last()) {
                        if last.task_mk.as_deref() != Some(mk.as_str()) {
                            obj.waiters.insert(mk.clone());
                        }
                    }
                    obj.open_takes.push(rec);
                    if obj.open_takes.len() > obj.max_nest {
                        obj.max_nest = obj.open_takes.len();
                    }
                }
            }
            "give" | "send" => {
                if action == "give" && obj.is_post_create_kernel_give(ev.time) {
                    continue;
                }
                let give_rec = PendingRec {
                    time_ns: ev.time,
                    task_mk: task_mk.clone(),
                    task_label: task_label.clone(),
                    core: ev.source.clone(),
                };
                if obj.kind == "mutex" {
                    if obj.open_takes.is_empty() {
                        obj.issues.push(SyncIssue {
                            kind: "orphan_give".into(),
                            severity: "error".into(),
                            time_ns: ev.time,
                            core: ev.source.to_string(),
                            task_mk: task_mk.clone(),
                            task_label: task_label.clone(),
                            detail: "give without matching take".into(),
                            ..Default::default()
                        });
                    } else {
                        let take = obj.open_takes.pop().unwrap();
                        if let (Some(take_mk), Some(mk)) = (&take.task_mk, &task_mk) {
                            if take_mk != mk {
                                obj.issues.push(SyncIssue {
                                    kind: "cross_task_give".into(),
                                    severity: "warning".into(),
                                    time_ns: ev.time,
                                    core: ev.source.to_string(),
                                    task_mk: task_mk.clone(),
                                    task_label: task_label.clone(),
                                    detail: format!(
                                        "give by {task_label}, held by {}",
                                        take.task_label
                                    ),
                                    ..Default::default()
                                });
                            }
                        }
                        let (take_core, give_core) = (take.core.clone(), give_rec.core.clone());
                        record_hold(obj, &take, &give_rec, true);
                        if !take_core.is_empty() && !give_core.is_empty() && take_core != give_core
                        {
                            obj.issues.push(SyncIssue {
                                kind: "CORE_MIGRATION_WHILE_HELD".into(),
                                severity: "warning".into(),
                                time_ns: ev.time,
                                core: ev.source.to_string(),
                                task_mk: task_mk.clone(),
                                task_label: task_label.clone(),
                                detail: format!("Lock bounced from {take_core} to {give_core}"),
                                ..Default::default()
                            });
                        }
                    }
                } else if obj.kind == "queue" {
                    obj.open_gives.push(give_rec);
                } else if !obj.open_takes.is_empty() {
                    let take = obj.open_takes.remove(0);
                    record_hold(obj, &take, &give_rec, true);
                } else {
                    obj.open_gives.push(give_rec);
                }
            }
            "delete" => {
                obj.delete_ns = Some(ev.time);
                if !obj.open_takes.is_empty() {
                    obj.issues.push(SyncIssue {
                        kind: "delete_while_held".into(),
                        severity: "warning".into(),
                        time_ns: ev.time,
                        core: ev.source.to_string(),
                        task_mk: task_mk.clone(),
                        task_label: task_label.clone(),
                        detail: format!("delete while {} take(s) unmatched", obj.open_takes.len()),
                        ..Default::default()
                    });
                }
                obj.open_takes.clear();
                obj.open_gives.clear();
            }
            _ => unreachable!(
                "parse_sync_object_note only ever returns one of the six known actions"
            ),
        }
    }

    // End-of-trace cleanup: anything still open becomes an "unmatched"
    // issue instead of a hold.
    let mut end_mutex_holds: Vec<(String, Option<String>, String)> = Vec::new();
    for obj in objects.values_mut() {
        let open_takes = std::mem::take(&mut obj.open_takes);
        for take in &open_takes {
            obj.issues.push(SyncIssue {
                kind: "unmatched_take".into(),
                severity: "warning".into(),
                time_ns: take.time_ns,
                core: take.core.to_string(),
                task_mk: take.task_mk.clone(),
                task_label: take.task_label.clone(),
                detail: "take without matching give before trace end".into(),
                ..Default::default()
            });
            if obj.kind == "mutex" {
                end_mutex_holds.push((
                    obj.key.clone(),
                    take.task_mk.clone(),
                    take.task_label.clone(),
                ));
            }
        }
        let open_gives = std::mem::take(&mut obj.open_gives);
        for give in &open_gives {
            let (kind, detail): (&str, &str) = if obj.kind == "queue" {
                (
                    "unmatched_send",
                    "send without matching recv before trace end",
                )
            } else {
                (
                    "unmatched_give",
                    "give without matching take before trace end",
                )
            };
            obj.issues.push(SyncIssue {
                kind: kind.to_string(),
                severity: "warning".into(),
                time_ns: give.time_ns,
                core: give.core.to_string(),
                task_mk: give.task_mk.clone(),
                task_label: give.task_label.clone(),
                detail: detail.to_string(),
                ..Default::default()
            });
        }
    }

    let mut global_issues: Vec<SyncIssue> = Vec::new();
    let holders: HashSet<&String> = end_mutex_holds
        .iter()
        .filter_map(|(_, mk, _)| mk.as_ref())
        .collect();
    if end_mutex_holds.len() >= 2 && holders.len() >= 2 {
        global_issues.push(SyncIssue {
            kind: "deadlock_risk".into(),
            severity: "warning".into(),
            time_ns: time_max,
            kind_label: "mutex".into(),
            detail: format!(
                "{} mutex(es) still held by {} tasks at trace end",
                end_mutex_holds.len(),
                holders.len()
            ),
            objects: end_mutex_holds.iter().map(|(k, _, _)| k.clone()).collect(),
            ..Default::default()
        });
    }

    let mut sync_issues: Vec<SyncIssue> = Vec::new();
    for obj in objects.values() {
        for iss in &obj.issues {
            let mut flat = iss.clone();
            flat.obj_key = Some(obj.key.clone());
            flat.ptr = obj.ptr.clone();
            flat.kind_label = obj.kind.clone();
            sync_issues.push(flat);
        }
    }
    sync_issues.extend(global_issues);
    sync_issues.sort_by(|a, b| {
        let a_key = a.obj_key.as_deref().unwrap_or("");
        let b_key = b.obj_key.as_deref().unwrap_or("");
        (a.time_ns, a_key).cmp(&(b.time_ns, b_key))
    });

    let result: HashMap<String, SyncObject> = objects
        .into_iter()
        .map(|(k, v)| {
            let order = first_seen.get(&k).copied().unwrap_or(usize::MAX);
            (
                k,
                SyncObject {
                    order,
                    ..v.into_object()
                },
            )
        })
        .collect();
    (result, sync_issues, true)
}

/// Timestamps (ns) of every migration that happened while a *mutex* was
/// held across two different cores — a cache-line "bounce" migration
/// (the same underlying event `CORE_MIGRATION_WHILE_HELD` flags on the
/// object's own issue list, but expressed here as a portable timestamp
/// set other analyses can check membership against, matching V1's own
/// `BtfTrace.lock_bounce_migration_ns`). Port of
/// `_build_lock_bounce_migration_set`: for every mutex hold whose
/// `take_core`/`give_core` differ and whose `holder_mk` is known, every
/// migration of that same task within `[start_ns, stop_ns]` counts as a
/// bounce.
pub fn build_lock_bounce_migration_set(
    migrations_by_mk: &HashMap<String, Vec<Migration>>,
    sync_objects: &HashMap<String, SyncObject>,
) -> HashSet<i64> {
    let mut bounce_ns = HashSet::new();
    for obj in sync_objects.values() {
        if obj.kind != "mutex" {
            continue;
        }
        for hold in &obj.holds {
            if hold.take_core.is_empty()
                || hold.give_core.is_empty()
                || hold.take_core == hold.give_core
            {
                continue;
            }
            let Some(holder_mk) = &hold.holder_mk else {
                continue;
            };
            let Some(migrations) = migrations_by_mk.get(holder_mk) else {
                continue;
            };
            for mig in migrations {
                if hold.start_ns <= mig.ns && mig.ns <= hold.stop_ns {
                    bounce_ns.insert(mig.ns);
                }
            }
        }
    }
    bounce_ns
}

/// `(time_ns, delta)` events for every `queue`/`sem` STI event, keyed by
/// sync-object key (see [`sync_object_key`]), time-sorted (ties broken by
/// `delta` ascending — a direct tuple sort, same as V1's own
/// `evts.sort()`). `delta` is `+1` for a `give`/`send` action, `-1` for
/// `take`/`recv`, and `0` for `create` (a level-*reset* signal, not a
/// no-op — matches `_sync_level_rows`'s own `if d == 0: lvl = 0`);
/// `delete` events are excluded entirely, not even as a zero-delta entry.
/// `mutex` is deliberately excluded too — V1 only tracks a "fill level"
/// for queues/semaphores, not mutexes. Port of the `for tgt in ("queue",
/// "sem")` loop in `_sync_level_rows`.
pub fn queue_sem_level_signals(events: &Events) -> HashMap<String, Vec<(i64, i32)>> {
    let mut out: HashMap<String, Vec<(i64, i32)>> = HashMap::new();
    for ev in events.of_type("STI") {
        if &**ev.target != "queue" && &**ev.target != "sem" {
            continue;
        }
        let Some((action, ptr)) = parse_sync_object_note(ev.note) else {
            continue;
        };
        if action == "delete" {
            continue;
        }
        let delta = match action.as_str() {
            "give" | "send" => 1,
            "take" | "recv" => -1,
            _ => 0,
        };
        out.entry(sync_object_key(ev.target, &ptr))
            .or_default()
            .push((ev.time, delta));
    }
    for v in out.values_mut() {
        v.sort();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_lines, segments::reconstruct_segments};
    use crate::trace::Trace;

    fn build(text: &str) -> (HashMap<String, SyncObject>, Vec<SyncIssue>, bool) {
        let parsed = parse_lines(text);
        let r = reconstruct_segments(&parsed.events);
        build_sync_object_data(&parsed.events, &r.segments, &r.symbols, r.time_max)
    }

    #[test]
    fn no_sync_events_at_all_returns_has_sync_false() {
        let (objects, issues, has_sync) = build("1000,Core_0,0,T,A,0,resume,\n");
        assert!(!has_sync);
        assert!(objects.is_empty());
        assert!(issues.is_empty());
    }

    #[test]
    fn a_simple_mutex_take_then_give_produces_one_hold_no_issues() {
        // create-to-give gap is kept well over POST_CREATE_GIVE_MAX_NS
        // (1000) throughout these fixtures, so a real `give` is never
        // mistaken for the kernel's synthetic post-create initial give.
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
6000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
7000,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let (objects, issues, has_sync) = build(text);
        assert!(has_sync);
        let obj = &objects["mutex:0x1000"];
        assert_eq!(obj.kind, "mutex");
        assert_eq!(obj.create_ns, Some(1050));
        assert_eq!(obj.holds.len(), 1);
        let hold = &obj.holds[0];
        assert_eq!((hold.start_ns, hold.stop_ns), (5000, 6000));
        assert_eq!(hold.holder_label, "Worker[1]");
        assert!(!hold.signal);
        assert!(issues.is_empty());
    }

    #[test]
    fn a_give_with_no_open_take_is_an_orphan_give_error() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
6000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
";
        let (_, issues, _) = build(text);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, "orphan_give");
        assert_eq!(issues[0].severity, "error");
    }

    #[test]
    fn a_give_by_a_different_task_than_the_holder_is_a_cross_task_give_warning() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
5100,Core_0,0,T,Worker[1],0,preempt,\n\
5100,Core_0,0,T,Worker[2],0,resume,\n\
6000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
";
        let (_, issues, _) = build(text);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, "cross_task_give");
        assert_eq!(issues[0].severity, "warning");
    }

    #[test]
    fn a_mutex_release_on_a_different_core_is_a_core_migration_issue() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
5100,Core_0,0,T,Worker[1],0,preempt,\n\
5100,Core_1,0,T,Worker[1],0,resume,\n\
6000,Core_1,0,STI,mutex,0,trigger,give 0x1000\n\
";
        let (objects, issues, _) = build(text);
        let obj = &objects["mutex:0x1000"];
        assert_eq!(obj.holds.len(), 1);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, "CORE_MIGRATION_WHILE_HELD");
    }

    #[test]
    fn a_give_within_the_post_create_window_is_the_kernel_initial_give_and_dropped() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
1050,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
1100,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
";
        let (objects, issues, _) = build(text);
        let obj = &objects["mutex:0x1000"];
        assert!(obj.holds.is_empty()); // the synthetic give was dropped, not paired
                                       // The still-open take becomes an unmatched_take at trace end.
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, "unmatched_take");
    }

    #[test]
    fn a_semaphore_signal_before_the_take_pairs_with_signal_true() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,sem,0,trigger,create 0x2000\n\
6000,Core_0,0,STI,sem,0,trigger,give 0x2000\n\
7000,Core_0,0,STI,sem,0,trigger,take 0x2000\n\
";
        let (objects, issues, _) = build(text);
        let obj = &objects["sem:0x2000"];
        assert_eq!(obj.holds.len(), 1);
        let hold = &obj.holds[0];
        assert_eq!((hold.start_ns, hold.stop_ns), (6000, 7000));
        assert!(hold.signal);
        assert!(issues.is_empty());
    }

    #[test]
    fn a_queue_send_before_recv_pairs_fifo_and_holder_is_the_sender() {
        // Two sends followed by two recvs must pair FIFO (1st send with 1st
        // recv), not LIFO.
        let text = "\
1000,Core_0,0,T,Producer[1],0,resume,\n\
1050,Core_0,0,STI,queue,0,trigger,create 0x3000\n\
1100,Core_0,0,STI,queue,0,trigger,send 0x3000\n\
1110,Core_0,0,STI,queue,0,trigger,send 0x3000\n\
1200,Core_0,0,STI,queue,0,trigger,recv 0x3000\n\
1210,Core_0,0,STI,queue,0,trigger,recv 0x3000\n\
";
        let (objects, _, _) = build(text);
        let obj = &objects["queue:0x3000"];
        assert_eq!(obj.holds.len(), 2);
        assert_eq!((obj.holds[0].start_ns, obj.holds[0].stop_ns), (1100, 1200));
        assert_eq!((obj.holds[1].start_ns, obj.holds[1].stop_ns), (1110, 1210));
        // holder_label comes from the "take" positional arg, which for a
        // queue pairing is the *sender* — ported literally from V1.
        assert_eq!(obj.holds[0].holder_label, "Producer[1]");
    }

    #[test]
    fn a_delete_while_a_take_is_still_open_is_a_delete_while_held_warning() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,sem,0,trigger,create 0x4000\n\
1100,Core_0,0,STI,sem,0,trigger,take 0x4000\n\
1200,Core_0,0,STI,sem,0,trigger,delete 0x4000\n\
";
        let (objects, issues, _) = build(text);
        let obj = &objects["sem:0x4000"];
        assert_eq!(obj.delete_ns, Some(1200));
        assert!(obj.holds.is_empty());
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, "delete_while_held");
        assert_eq!(issues[0].detail, "delete while 1 take(s) unmatched");
    }

    #[test]
    fn contended_reacquire_by_a_different_task_records_a_waiter_and_max_nest() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x5000\n\
1100,Core_0,0,STI,mutex,0,trigger,take 0x5000\n\
1150,Core_0,0,T,Worker[1],0,preempt,\n\
1150,Core_0,0,T,Worker[2],0,resume,\n\
1200,Core_0,0,STI,mutex,0,trigger,take 0x5000\n\
";
        let (objects, _, _) = build(text);
        let obj = &objects["mutex:0x5000"];
        assert_eq!(obj.max_nest, 2);
        assert_eq!(obj.waiters.len(), 1);
    }

    #[test]
    fn a_non_sync_target_sti_event_is_ignored_even_with_a_sync_shaped_note() {
        let (objects, _, has_sync) =
            build("1000,Core_0,0,STI,not_a_sync_target,0,trigger,create 0x1\n");
        assert!(!has_sync);
        assert!(objects.is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_sync_object_counts_exactly() {
        // Cross-checked directly against the real V1 parser's
        // `trace.sync_objects` / `trace.sync_issues` on this fixture (not
        // just the report's derived stats table): 22 objects, 132 holds
        // in total, and exactly 3 issues, all "delete_while_held".
        let text = fixture_text();
        let (objects, issues, has_sync) = build(&text);
        assert!(has_sync);
        assert_eq!(objects.len(), 22);
        let total_holds: usize = objects.values().map(|o| o.holds.len()).sum();
        assert_eq!(total_holds, 132);
        assert_eq!(issues.len(), 3);
        assert!(issues.iter().all(|i| i.kind == "delete_while_held"));

        // Spot-check a handful of individual objects against the same
        // live-parser dump (kind, ptr, create/delete times, hold/issue/
        // waiter/max_nest counts) rather than only the aggregate totals.
        let mutex_a = &objects["mutex:0x80019ed0"];
        assert_eq!(mutex_a.create_ns, Some(1_146_292));
        assert_eq!(mutex_a.delete_ns, Some(1_241_073));
        assert_eq!(mutex_a.holds.len(), 6);
        assert_eq!(mutex_a.max_nest, 1);
        assert!(mutex_a.issues.is_empty());

        let queue_busy = &objects["queue:0x8001cf60"];
        assert_eq!(queue_busy.holds.len(), 72);
        assert_eq!(queue_busy.waiters.len(), 0);

        let sem_with_issue = &objects["sem:0x8001a600"];
        assert_eq!(sem_with_issue.create_ns, Some(1_142_565));
        assert_eq!(sem_with_issue.delete_ns, Some(1_145_902));
        assert_eq!(sem_with_issue.holds.len(), 0);
        assert_eq!(sem_with_issue.issues.len(), 1);
        assert_eq!(sem_with_issue.issues[0].kind, "delete_while_held");
        assert_eq!(sem_with_issue.max_nest, 1);
    }

    fn fixture_text() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"))
    }

    #[test]
    fn lock_bounce_detects_a_migration_during_a_cross_core_mutex_hold() {
        // Worker[1] takes a mutex on Core_0, migrates to Core_1 while
        // still holding it, then gives it back on Core_1 — the migration
        // (logged at the preempt time, ns=5100, per `detect_migrations`'
        // own `ns: prev.end`) falls inside the hold's [5000, 6000] window,
        // so it counts as a bounce. The preempt (5100) and the other
        // core's resume (5150) are deliberately on *different* ticks —
        // the same same-tick-preempt-and-resume-of-the-same-task trap
        // `parser::migrations`' own tests already ran into: at the exact
        // same tick, the naked-preempt pass can't tell "this segment was
        // reopened moments ago by this exact task's own resume" from
        // "unrelated," and immediately re-closes what Pass A just opened.
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
5100,Core_0,0,T,Worker[1],0,preempt,\n\
5150,Core_1,0,T,Worker[1],0,resume,\n\
6000,Core_1,0,STI,mutex,0,trigger,give 0x1000\n\
6100,Core_1,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let bounces = build_lock_bounce_migration_set(&trace.migrations_by_mk, &trace.sync_objects);
        assert_eq!(bounces, [5100].into_iter().collect());
    }

    #[test]
    fn lock_bounce_ignores_a_hold_that_never_crosses_cores() {
        let text = "\
1000,Core_0,0,T,Worker[1],0,resume,\n\
1050,Core_0,0,STI,mutex,0,trigger,create 0x1000\n\
5000,Core_0,0,STI,mutex,0,trigger,take 0x1000\n\
6000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n\
7000,Core_0,0,T,Worker[1],0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let bounces = build_lock_bounce_migration_set(&trace.migrations_by_mk, &trace.sync_objects);
        assert!(bounces.is_empty());
    }

    #[test]
    fn real_fixture_matches_v1s_golden_lock_bounce_set_exactly() {
        // Cross-checked against the real V1 parser's actual
        // `trace.lock_bounce_migration_ns`: empty for this fixture (its
        // mutex holds never cross cores — already established when
        // `CORE_MIGRATION_WHILE_HELD` was ported: 0 such issues here).
        // Real, positive-case coverage comes from the hand-built test
        // above instead.
        let text = fixture_text();
        let parsed = crate::parser::parse_lines(&text);
        let r = reconstruct_segments(&parsed.events);
        let migrations = crate::parser::migrations::detect_migrations(&r.segments, &r.symbols);
        let migrations_by_mk = crate::parser::migrations::migrations_by_merge_key(&migrations);
        let (sync_objects, _, _) =
            build_sync_object_data(&parsed.events, &r.segments, &r.symbols, r.time_max);
        let bounces = build_lock_bounce_migration_set(&migrations_by_mk, &sync_objects);
        assert!(bounces.is_empty());
    }

    #[test]
    fn queue_sem_level_signals_ignores_mutex_and_delete_and_resets_on_create() {
        let text = "\
1000,Core_0,0,STI,mutex,0,trigger,create 0x9000\n\
1000,Core_0,0,STI,mutex,0,trigger,take 0x9000\n\
1000,Core_0,0,STI,sem,0,trigger,create 0x1000\n\
1010,Core_0,0,STI,sem,0,trigger,give 0x1000\n\
1020,Core_0,0,STI,sem,0,trigger,take 0x1000\n\
1030,Core_0,0,STI,sem,0,trigger,delete 0x1000\n\
1040,Core_0,0,STI,queue,0,trigger,send 0x2000\n\
1050,Core_0,0,STI,queue,0,trigger,recv 0x2000\n\
";
        let parsed = crate::parser::parse_lines(text);
        let signals = queue_sem_level_signals(&parsed.events);
        assert_eq!(signals.len(), 2);
        assert_eq!(
            signals["sem:0x1000"],
            vec![(1000, 0), (1010, 1), (1020, -1)]
        );
        assert_eq!(signals["queue:0x2000"], vec![(1040, 1), (1050, -1)]);
    }

    #[test]
    fn real_fixture_matches_v1s_golden_queue_sem_level_signal_counts_exactly() {
        // Live V1's own `for tgt in ("queue", "sem")` replay in
        // `_sync_level_rows`: 20 distinct queue/sem objects, 785 total
        // (time, delta) signals across all of them.
        let text = fixture_text();
        let parsed = crate::parser::parse_lines(&text);
        let signals = queue_sem_level_signals(&parsed.events);
        assert_eq!(signals.len(), 20);
        assert_eq!(signals.values().map(Vec::len).sum::<usize>(), 785);
        assert_eq!(signals["sem:0x80019ed0"].len(), 466);
        assert_eq!(signals["queue:0x8001cf60"].len(), 145);
    }
}
