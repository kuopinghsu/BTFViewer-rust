//! STI (software trace item) channel classification and note-text parsing.
//! Port of `parser.py`'s `_is_tag_sti_channel`, `_INTERVAL_START_CHANNELS`
//! / `_INTERVAL_STOP_CHANNELS`, `_parse_interval_note`, and
//! `_parse_tag_value` / `_tag_raw_uint32` (behavior, not implementation —
//! hand-written matching, no regex dependency, same as `task_name`).
//!
//! An STI event's `target` column names a channel; that channel is one of:
//! - `interval_start` / `interval_stop` — an interval-pairing marker (see
//!   [`parse_interval_note`]);
//! - `tag_event` or `tag0_event`..`tag7_event` (case-insensitive) — a
//!   numeric tag sample (see [`parse_tag_value`]);
//! - anything else — a regular STI channel (mutex/semaphore/queue/task/…),
//!   read as-is.

use super::task_name::parse_unsigned_int_token;
use super::{format_int_token_display, try_parse_btf_int};

/// `channel == "interval_start"` — port of membership in
/// `_INTERVAL_START_CHANNELS` (`frozenset({"interval_start"})`).
pub fn is_interval_start_channel(channel: &str) -> bool {
    channel == "interval_start"
}

/// `channel == "interval_stop"` — port of membership in
/// `_INTERVAL_STOP_CHANNELS`.
pub fn is_interval_stop_channel(channel: &str) -> bool {
    channel == "interval_stop"
}

/// `^tag([0-7])?_event$`, case-insensitive — port of `_is_tag_sti_channel`.
/// Exactly 9 strings satisfy this grammar, so a direct match is both
/// correct and simpler than hand-rolling the regex.
pub fn is_tag_sti_channel(channel: &str) -> bool {
    matches!(
        channel.to_ascii_lowercase().as_str(),
        "tag_event"
            | "tag0_event"
            | "tag1_event"
            | "tag2_event"
            | "tag3_event"
            | "tag4_event"
            | "tag5_event"
            | "tag6_event"
            | "tag7_event"
    )
}

/// `"Tag"` for `tag_event`, `"Tag N"` for `tagN_event` — port of
/// `_tag_channel_label` *without* its `alias`/`trace` parameter: an
/// alias is a per-channel user preference (`trace.tag_representations`),
/// UI/session state with no default derivable from the trace file
/// itself, so it's out of scope here the same way `sti_by_target`/
/// `marker_by_id` UI-navigation groupings are — this always returns the
/// same plain fallback label V1 uses when no alias is configured.
/// Channels outside the `is_tag_sti_channel` grammar (never actually
/// reached by callers that only iterate real tag channels) fall back to
/// the channel name itself, matching V1's own `if not m: return channel`.
pub fn tag_channel_label(channel: &str) -> String {
    let lower = channel.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("tag") else {
        return channel.to_string();
    };
    let Some(digit) = rest.strip_suffix("_event") else {
        return channel.to_string();
    };
    if digit.is_empty() {
        return "Tag".to_string();
    }
    if digit.len() == 1 && (b'0'..=b'7').contains(&digit.as_bytes()[0]) {
        format!("Tag {digit}")
    } else {
        channel.to_string()
    }
}

/// `(interval_id, task_id_display, pairing_key)` from an `interval_start` /
/// `interval_stop` event's note text. Port of `_parse_interval_note`.
///
/// Two note forms:
/// - `"IID tid:TASKID"` (e.g. `"5 tid:0x3"`) — `IID` becomes the interval
///   id, `TASKID` becomes the task id (both the returned display string
///   and the value baked into the pairing key), and the pairing key is
///   `"IID\0tid:<parsed TASKID>"` — two intervals only pair with each
///   other if *both* the id and the owning task id match.
/// - anything else — the whole (trimmed, defaulted to `"0"` if empty) note
///   *is* the interval id, there is no task id, and the pairing key is
///   that same string — so two `interval_start`/`interval_stop` events
///   pair by matching note text alone.
pub fn parse_interval_note(note: &str) -> (String, Option<String>, String) {
    let trimmed = note.trim();
    let raw = if trimmed.is_empty() { "0" } else { trimmed };
    if let Some((iid, tid_token)) = match_interval_tid(raw) {
        // The regex's tid capture group has no sign, so this can never
        // actually be `None`; `unwrap_or(0)` mirrors `_parse_int_token`'s
        // own defensive `default=0` parameter rather than asserting.
        let tid_val = parse_unsigned_int_token(tid_token).unwrap_or(0);
        let tid_display = format_int_token_display(tid_token, tid_val);
        return (
            iid.to_string(),
            Some(tid_display),
            format!("{iid}\u{0}tid:{tid_val}"),
        );
    }
    (raw.to_string(), None, raw.to_string())
}

/// `^(\S+)\s+tid:((?:0[xX][0-9a-fA-F]+|\d+))\s*$`, case-insensitive on the
/// literal `tid:`. `\S+` can never itself contain whitespace, so the split
/// point between the id and the rest is unambiguous — no backtracking case
/// to hand-trace here, unlike `task_name`'s bracket-suffix grammar.
fn match_interval_tid(raw: &str) -> Option<(&str, &str)> {
    let ws_at = raw.find(char::is_whitespace)?;
    let (iid, rest) = (&raw[..ws_at], &raw[ws_at..]);
    let rest = rest.trim_start();
    if rest.len() < 4 || !rest.as_bytes()[..4].eq_ignore_ascii_case(b"tid:") {
        return None;
    }
    let token = rest[4..].trim_end();
    parse_unsigned_int_token(token)?;
    Some((iid, token))
}

/// A tag-channel sample's numeric value, or `None` if `note` doesn't parse
/// as one. Port of `_parse_tag_value` (`_tag_raw_uint32(note)` widened to
/// `f64`, matching the Python call chain exactly — real tag values are
/// integers, but the wire representation is a 32-bit-masked bit pattern
/// stored as a float for downstream scaling/representation code).
pub fn parse_tag_value(note: &str) -> Option<f64> {
    tag_raw_uint32(note).map(f64::from)
}

/// Port of `_tag_raw_uint32`: hex (`0x`/`+0x`/`-0x`-prefixed, case
/// insensitive on the prefix) parses as a signed hex literal; anything
/// else parses as a float and truncates toward zero — either way, the
/// result is masked to the low 32 bits. Returns `None` on anything that
/// doesn't parse, or on a non-finite float (`inf`/`nan`), where Python's
/// `int(float('inf'))` raises `OverflowError` (also caught into `None`).
pub(crate) fn tag_raw_uint32(note: &str) -> Option<u32> {
    let raw = note.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let value: i64 =
        if lower.starts_with("0x") || lower.starts_with("+0x") || lower.starts_with("-0x") {
            try_parse_btf_int(raw)?
        } else {
            let f: f64 = raw.parse().ok()?;
            if !f.is_finite() {
                return None;
            }
            f.trunc() as i64
        };
    Some((value & 0xFFFF_FFFF) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_channel_membership_is_exact_case_sensitive() {
        assert!(is_interval_start_channel("interval_start"));
        assert!(is_interval_stop_channel("interval_stop"));
        assert!(!is_interval_start_channel("Interval_Start")); // case matters here
        assert!(!is_interval_start_channel("interval_stop"));
    }

    #[test]
    fn tag_channel_membership_is_case_insensitive() {
        for ch in ["tag_event", "tag0_event", "TAG0_EVENT", "Tag7_Event"] {
            assert!(is_tag_sti_channel(ch), "{ch:?} should be a tag channel");
        }
        for ch in [
            "tag8_event",
            "tag_events",
            "mutex",
            "queue",
            "interval_start",
        ] {
            assert!(
                !is_tag_sti_channel(ch),
                "{ch:?} should not be a tag channel"
            );
        }
    }

    #[test]
    fn tag_channel_label_names_the_bare_and_numbered_channels() {
        assert_eq!(tag_channel_label("tag_event"), "Tag");
        assert_eq!(tag_channel_label("tag0_event"), "Tag 0");
        assert_eq!(tag_channel_label("tag7_event"), "Tag 7");
        assert_eq!(tag_channel_label("TAG3_EVENT"), "Tag 3"); // case-insensitive
    }

    #[test]
    fn tag_channel_label_falls_back_to_the_channel_name_when_not_tag_shaped() {
        assert_eq!(tag_channel_label("mutex"), "mutex");
        assert_eq!(tag_channel_label("tag8_event"), "tag8_event");
    }

    #[test]
    fn interval_note_without_tid_is_the_whole_note() {
        assert_eq!(
            parse_interval_note("5"),
            ("5".to_string(), None, "5".to_string())
        );
        assert_eq!(
            parse_interval_note(""),
            ("0".to_string(), None, "0".to_string())
        ); // empty note defaults to "0"
        assert_eq!(
            parse_interval_note("my_span"),
            ("my_span".to_string(), None, "my_span".to_string())
        );
    }

    #[test]
    fn interval_note_with_tid_splits_id_and_task_and_builds_a_pairing_key() {
        assert_eq!(
            parse_interval_note("5 tid:3"),
            (
                "5".to_string(),
                Some("3".to_string()),
                "5\u{0}tid:3".to_string()
            )
        );
        assert_eq!(
            parse_interval_note("span tid:0x1F"),
            (
                "span".to_string(),
                Some("0x1F".to_string()),
                "span\u{0}tid:31".to_string() // the pairing key bakes in the *parsed* value, not the hex text
            )
        );
    }

    #[test]
    fn two_intervals_pair_only_when_id_and_task_id_both_match() {
        let (_, _, key_a) = parse_interval_note("5 tid:3");
        let (_, _, key_b) = parse_interval_note("5 tid:0x3"); // same id, same task (different token spelling)
        let (_, _, key_c) = parse_interval_note("5 tid:4"); // same id, different task
        assert_eq!(key_a, key_b);
        assert_ne!(key_a, key_c);
    }

    #[test]
    fn interval_tid_form_requires_real_whitespace_and_a_valid_token() {
        assert_eq!(parse_interval_note("5tid:3").1, None); // no whitespace before "tid:"
        assert_eq!(parse_interval_note("5 tid:x").1, None); // invalid token -> whole-note fallback
        assert_eq!(parse_interval_note("5 tidX:3").1, None); // not literally "tid:"
    }

    #[test]
    fn tag_value_parses_plain_integers() {
        assert_eq!(parse_tag_value("12192"), Some(12192.0));
        assert_eq!(parse_tag_value("0"), Some(0.0));
    }

    #[test]
    fn tag_value_parses_signed_hex() {
        assert_eq!(parse_tag_value("0x10"), Some(16.0));
        assert_eq!(parse_tag_value("-0x1"), Some(4_294_967_295.0)); // masked to u32
    }

    #[test]
    fn tag_value_truncates_a_float_string_toward_zero() {
        assert_eq!(parse_tag_value("3.9"), Some(3.0));
        assert_eq!(parse_tag_value("-3.9"), Some(4_294_967_293.0)); // -3i64 & 0xFFFFFFFF
    }

    #[test]
    fn tag_value_rejects_empty_and_non_numeric_and_non_finite() {
        assert_eq!(parse_tag_value(""), None);
        assert_eq!(parse_tag_value("not-a-number"), None);
        assert_eq!(parse_tag_value("inf"), None);
        assert_eq!(parse_tag_value("nan"), None);
    }
}
