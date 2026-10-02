//! Timeline Find: which times match a query. Port of V1
//! `mvvm/find_logic.py` (`recompute_find_hits` and its per-mode helpers).
//!
//! Every mode returns the sorted, de-duplicated hit times; the caller
//! steps through them (F3 / Shift+F3) and draws them.
//!
//! Regex mode needs a regex engine, and this crate has no dependencies:
//! the caller compiles the pattern (case-insensitive, like V1's
//! `re.IGNORECASE`) and passes a matcher closure. V1 used Python `re`; a
//! different engine can differ on exotic syntax (backreferences,
//! lookaround), which the caller should report as a regex error.

use btf_core::format::sti::{is_tag_sti_channel, tag_channel_label};
use btf_core::format::sync::parse_sync_object_note;
use btf_core::format::task_name::{task_display_name, task_merge_key};
use btf_core::trace::Trace;

/// V1's `_MAX_FIND_REGEX_LEN`.
pub const MAX_REGEX_LEN: usize = 200;

/// V1's `_FIND_MODES`, in its `FIND_MODE_CHOICES` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindMode {
    Contains,
    Exact,
    Regex,
    Migrations,
    Sti,
    Intervals,
    Lifecycle,
    Pointers,
}

impl FindMode {
    pub const ALL: [FindMode; 8] = [
        FindMode::Contains,
        FindMode::Exact,
        FindMode::Regex,
        FindMode::Migrations,
        FindMode::Sti,
        FindMode::Intervals,
        FindMode::Lifecycle,
        FindMode::Pointers,
    ];

    /// The portable-session key (`contains`, `exact`, …).
    pub fn key(self) -> &'static str {
        match self {
            FindMode::Contains => "contains",
            FindMode::Exact => "exact",
            FindMode::Regex => "regex",
            FindMode::Migrations => "migrations",
            FindMode::Sti => "sti",
            FindMode::Intervals => "intervals",
            FindMode::Lifecycle => "lifecycle",
            FindMode::Pointers => "pointers",
        }
    }

    /// The combo label.
    pub fn label(self) -> &'static str {
        match self {
            FindMode::Contains => "Contains",
            FindMode::Exact => "Exact",
            FindMode::Regex => "Regex",
            FindMode::Migrations => "Migrations",
            FindMode::Sti => "STI",
            FindMode::Intervals => "Intervals",
            FindMode::Lifecycle => "Lifecycle",
            FindMode::Pointers => "Pointers",
        }
    }

    /// V1's one-line help text for the mode.
    pub fn help(self) -> &'static str {
        match self {
            FindMode::Contains => {
                "Substring match on task names (merge key / display name), tag channel names/aliases, and annotation notes."
            }
            FindMode::Exact => "Whole-string match on task names or tag channel names/aliases.",
            FindMode::Regex => {
                "Case-insensitive regular expression on task names, tag channel names/aliases, and annotation notes."
            }
            FindMode::Migrations => {
                "Core-migration boundaries. Match a task name or a core (from / to), e.g. Core_0 or CS[22]."
            }
            FindMode::Sti => {
                "Software-trace items: channel name/alias, event verb, note, and core (tags, TICK, mutex notes, …)."
            }
            FindMode::Intervals => {
                "Paired interval_start / interval_stop spans and interval STI notes (id, task, times)."
            }
            FindMode::Lifecycle => {
                "Task create / delete / suspend / resume STI notes on the task channel."
            }
            FindMode::Pointers => {
                "Mutex, semaphore, and queue object pointers (0x…) and sync-object notes."
            }
        }
    }

    /// Port of `normalize_find_mode`: a key, label, or alias; anything
    /// else is `Contains`.
    pub fn parse(mode: &str) -> FindMode {
        let key = mode.trim().to_lowercase();
        let key = match key.as_str() {
            "sti events" | "sti event" | "tags" | "tag" => "sti",
            k => k,
        };
        FindMode::ALL
            .into_iter()
            .find(|m| m.key() == key)
            .unwrap_or(FindMode::Contains)
    }
}

/// A caller-compiled regex (see the module docs).
pub type Matcher<'a> = &'a dyn Fn(&str) -> bool;

/// Why a query produced no hits (V1's status text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindError {
    RegexTooLong,
    RegexError,
}

/// Sorted unique hit times for `query` in `mode`. `annotations` are
/// `(time, note)`. `regex` must be `Some` for [`FindMode::Regex`] (else
/// `Err(RegexError)`); other modes use it when given, as V1 does only for
/// its regex mode — so callers pass it only then.
pub fn find_hits(
    trace: &Trace,
    query: &str,
    mode: FindMode,
    annotations: &[(i64, &str)],
    regex: Option<Matcher>,
) -> Result<Vec<i64>, FindError> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let regex = if mode == FindMode::Regex {
        if q.chars().count() > MAX_REGEX_LEN {
            return Err(FindError::RegexTooLong);
        }
        Some(regex.ok_or(FindError::RegexError)?)
    } else {
        None
    };
    let mut hits = match mode {
        FindMode::Migrations => migration_hits(trace, q),
        FindMode::Sti => sti_hits(trace, q, regex),
        FindMode::Intervals => interval_hits(trace, q, regex),
        FindMode::Lifecycle => lifecycle_hits(trace, q, regex),
        FindMode::Pointers => pointer_hits(trace, q, regex),
        FindMode::Contains | FindMode::Exact | FindMode::Regex => {
            name_hits(trace, q, mode, annotations, regex)
        }
    };
    hits.sort_unstable();
    hits.dedup();
    Ok(hits)
}

fn lower_contains(hay: &str, q: &str) -> bool {
    hay.to_lowercase().contains(&q.to_lowercase())
}

/// Port of `_haystack_matches`.
fn haystack_matches(q: &str, mode: FindMode, hay: &str, regex: Option<Matcher>) -> bool {
    match mode {
        FindMode::Contains => lower_contains(hay, q),
        FindMode::Exact => q.to_lowercase() == hay.to_lowercase(),
        _ => regex.is_some_and(|r| r(hay)),
    }
}

/// Contains / Exact / Regex: task names (every segment start of a matching
/// task), tag channels (every event on a matching channel), annotations.
fn name_hits(
    trace: &Trace,
    q: &str,
    mode: FindMode,
    annotations: &[(i64, &str)],
    regex: Option<Matcher>,
) -> Vec<i64> {
    // `_matching_tag_channels`: channel name or its "Tag N" label (V1 also
    // checks a user alias, which is session state not modelled here).
    let channel_matches = |name: &str| match mode {
        FindMode::Regex => regex.is_some_and(|r| r(name)),
        FindMode::Exact => name.to_lowercase() == q.to_lowercase(),
        _ => lower_contains(name, q),
    };
    let channels: Vec<&str> = trace
        .sti
        .tag_channels
        .iter()
        .map(String::as_str)
        .filter(|ch| channel_matches(ch) || channel_matches(&tag_channel_label(ch)))
        .collect();
    let mut hits: Vec<i64> = trace
        .sti_events
        .iter()
        .filter(|ev| channels.contains(&&*ev.target))
        .map(|ev| ev.time)
        .collect();

    // Decide once per task (merge key), then collect its segment starts.
    let mut verdict: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for seg in &trace.segments {
        let mk = task_merge_key(trace.seg_task(seg));
        let matched = *verdict.entry(mk.clone()).or_insert_with(|| {
            let raw = trace
                .task_repr
                .get(&mk)
                .cloned()
                .unwrap_or_else(|| mk.clone());
            let disp = task_display_name(&raw);
            if mode == FindMode::Exact {
                let ql = q.to_lowercase();
                [mk.as_str(), raw.as_str(), disp.as_str()]
                    .iter()
                    .any(|s| s.to_lowercase() == ql)
            } else {
                haystack_matches(q, mode, &format!("{mk} {raw} {disp}"), regex)
            }
        });
        if matched {
            hits.push(seg.start);
        }
    }
    hits.extend(
        annotations
            .iter()
            .filter(|(_, note)| haystack_matches(q, mode, note, regex))
            .map(|&(t, _)| t),
    );
    hits
}

/// Port of `_find_migrations`.
fn migration_hits(trace: &Trace, q: &str) -> Vec<i64> {
    let ql = q.to_lowercase();
    trace
        .migrations
        .iter()
        .filter(|m| {
            let raw = trace
                .task_repr
                .get(&*m.merge_key)
                .map_or(&*m.merge_key, String::as_str);
            let hay = format!(
                "{} {raw} {} {} {}",
                m.merge_key,
                task_display_name(raw),
                m.from_core,
                m.to_core
            );
            hay.to_lowercase().contains(&ql)
        })
        .map(|m| m.ns)
        .collect()
}

/// Port of `_find_sti_hits` (the channel alias is not modelled).
fn sti_hits(trace: &Trace, q: &str, regex: Option<Matcher>) -> Vec<i64> {
    trace
        .sti_events
        .iter()
        .filter(|ev| {
            let label = if is_tag_sti_channel(&ev.target) {
                tag_channel_label(&ev.target)
            } else {
                ev.target.to_string()
            };
            let hay = format!("{} {label} {} {} {}", ev.target, ev.event, ev.note, ev.core);
            match regex {
                Some(r) => r(&hay),
                // V1 then also tries whole-string equality, which
                // "contains" already implies.
                None => lower_contains(&hay, q),
            }
        })
        .map(|ev| ev.time)
        .collect()
}

/// Port of `_find_interval_hits`.
fn interval_hits(trace: &Trace, q: &str, regex: Option<Matcher>) -> Vec<i64> {
    let matches = |hay: &str| match regex {
        Some(r) => r(hay),
        None => lower_contains(hay, q),
    };
    let mut hits = Vec::new();
    for inst in &trace.sti.instances {
        let hay = format!(
            "{} {} {} {}",
            inst.id,
            inst.task_id.as_deref().unwrap_or(""),
            inst.start_ns,
            inst.stop_ns
        );
        if matches(&hay) {
            hits.push(inst.start_ns);
            hits.push(inst.stop_ns);
        }
    }
    for ev in trace
        .sti_events
        .iter()
        .filter(|e| e.target.starts_with("interval_"))
    {
        if matches(&format!("{} {}", ev.target, ev.note)) {
            hits.push(ev.time);
        }
    }
    hits
}

/// Port of `_parse_task_lifecycle_note`: `^(create|delete|suspend|resume)\b`
/// (case-insensitive) → `(action, rest or whole note)`.
fn parse_lifecycle_note(note: &str) -> Option<(String, String)> {
    let raw = note.trim();
    for action in ["create", "delete", "suspend", "resume"] {
        let n = action.len();
        if raw.len() < n || !raw.as_bytes()[..n].eq_ignore_ascii_case(action.as_bytes()) {
            continue;
        }
        // `\b`: the next char must not be a word character.
        if raw[n..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            return None;
        }
        let rest = raw[n..].trim();
        let label = if rest.is_empty() { raw } else { rest };
        return Some((action.to_string(), label.to_string()));
    }
    None
}

/// Port of `_find_lifecycle_hits`.
fn lifecycle_hits(trace: &Trace, q: &str, regex: Option<Matcher>) -> Vec<i64> {
    trace
        .sti_events
        .iter()
        .filter(|ev| &*ev.target == "task")
        .filter_map(|ev| {
            let (action, label) = parse_lifecycle_note(&ev.note)?;
            let hay = format!("{action} {label} {}", ev.note);
            let hit = match regex {
                Some(r) => r(&hay),
                None => lower_contains(&hay, q),
            };
            hit.then_some(ev.time)
        })
        .collect()
}

/// Port of `_find_pointer_hits`.
fn pointer_hits(trace: &Trace, q: &str, regex: Option<Matcher>) -> Vec<i64> {
    let ql = q.to_lowercase();
    trace
        .sti_events
        .iter()
        .filter(|ev| {
            let ptr = parse_sync_object_note(&ev.note).map_or(String::new(), |(_, p)| p);
            let hay = format!("{} {} {ptr}", ev.target, ev.note);
            match regex {
                Some(r) => r(&hay),
                None => {
                    ql == ptr.to_lowercase()
                        || ql == ev.note.to_lowercase()
                        || hay.to_lowercase().contains(&ql)
                }
            }
        })
        .map(|ev| ev.time)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> Trace {
        Trace::from_text(
            "100,Core_0,0,T,Alpha,0,resume,\n150,Core_0,0,T,Alpha,0,preempt,\n\
             150,Core_1,0,T,Beta,0,resume,\n160,Core_0,0,STI,mutex,0,trigger,take 0x10\n\
             170,Core_0,0,STI,tag0_event,0,trigger,5\n\
             180,Core_0,0,STI,task,0,trigger,create Gamma\n\
             190,Core_0,0,STI,interval_start,0,trigger,7\n\
             195,Core_0,0,STI,interval_stop,0,trigger,7\n\
             200,Core_1,0,T,Beta,0,preempt,\n210,Core_0,0,T,Beta,0,resume,\n\
             260,Core_0,0,T,Beta,0,preempt,\n",
        )
    }

    fn hits(q: &str, mode: FindMode) -> Vec<i64> {
        find_hits(&trace(), q, mode, &[(175, "look here")], None).unwrap()
    }

    #[test]
    fn modes_parse_like_v1() {
        assert_eq!(FindMode::parse("Tags"), FindMode::Sti);
        assert_eq!(FindMode::parse("  POINTERS "), FindMode::Pointers);
        assert_eq!(FindMode::parse("bogus"), FindMode::Contains);
    }

    #[test]
    fn name_modes_match_tasks_tags_and_annotations() {
        assert_eq!(hits("alp", FindMode::Contains), [100]);
        assert_eq!(hits("beta", FindMode::Contains), [150, 210]);
        assert!(hits("bet", FindMode::Exact).is_empty());
        assert_eq!(hits("Beta", FindMode::Exact), [150, 210]);
        // "Tag 0" label → every event on tag0_event.
        assert_eq!(hits("tag 0", FindMode::Contains), [170]);
        assert_eq!(hits("here", FindMode::Contains), [175]);
        assert!(hits("", FindMode::Contains).is_empty());
    }

    #[test]
    fn regex_mode_uses_the_callers_matcher() {
        let t = trace();
        let re = |h: &str| h.to_lowercase().contains("alpha");
        assert_eq!(
            find_hits(&t, "^al", FindMode::Regex, &[], Some(&re)).unwrap(),
            [100]
        );
        assert_eq!(
            find_hits(&t, "x", FindMode::Regex, &[], None),
            Err(FindError::RegexError)
        );
        let long = "a".repeat(MAX_REGEX_LEN + 1);
        assert_eq!(
            find_hits(&t, &long, FindMode::Regex, &[], Some(&re)),
            Err(FindError::RegexTooLong)
        );
    }

    #[test]
    fn event_modes_match_their_sources() {
        // A migration is stamped with the previous slice's end (V1 `prev.end`).
        assert_eq!(hits("core_1", FindMode::Migrations), [200]);
        assert_eq!(hits("take", FindMode::Sti), [160]);
        assert_eq!(hits("7", FindMode::Intervals), [190, 195]);
        assert_eq!(hits("gamma", FindMode::Lifecycle), [180]);
        assert_eq!(hits("0x10", FindMode::Pointers), [160]);
        assert_eq!(
            parse_lifecycle_note("creates x"),
            None,
            "\\b after the verb"
        );
        assert_eq!(
            parse_lifecycle_note("Resume"),
            Some(("resume".into(), "Resume".into()))
        );
    }
}
