//! Sync-object (mutex/semaphore/queue) note-text grammar. Port of
//! `parser.py`'s `_SYNC_OBJECT_NOTE_RE` / `_parse_sync_object_note` /
//! `_normalize_sync_ptr` (behavior, not implementation — hand-written
//! matching, no regex dependency, same as `task_name`/`sti`).
//!
//! An STI event whose `target` is `mutex`/`sem`/`queue` carries one of six
//! actions in its note text, optionally followed by a pointer token:
//! `create`, `take`, `give`, `delete`, `send`, `recv` (case-insensitive),
//! e.g. `"create 0x80019ed0"`, `"take"`, `"give 12345"`.

use super::task_name::parse_unsigned_int_token;
use super::try_parse_btf_int;

const SYNC_OBJECT_ACTIONS: [&str; 6] = ["create", "take", "give", "delete", "send", "recv"];

/// `(action, normalized_ptr)` from a sync-object STI event's note text, or
/// `None` if it doesn't match `_SYNC_OBJECT_NOTE_RE`. `action` is always
/// lowercase; `ptr` is always a canonical `"0x…"` string (never absent —
/// a note with no pointer token normalizes to `"0x0"`, same as V1 passing
/// `None` into `_normalize_sync_ptr`).
pub fn parse_sync_object_note(note: &str) -> Option<(String, String)> {
    let trimmed = note.trim();
    let (action, ptr_token) = match_action(trimmed)?;
    Some((action.to_ascii_lowercase(), normalize_sync_ptr(ptr_token)))
}

/// `^(create|take|give|delete|send|recv)(?:\s+(0[xX][0-9a-fA-F]+|\d+))?$`,
/// case-insensitive. The six action keywords each start with a different
/// letter, so at most one can ever prefix-match `s` — no backtracking
/// between alternatives is possible here, unlike `task_name`'s
/// bracket-suffix grammar.
fn match_action(s: &str) -> Option<(&'static str, Option<&str>)> {
    for &kw in &SYNC_OBJECT_ACTIONS {
        if s.len() < kw.len() || !s.as_bytes()[..kw.len()].eq_ignore_ascii_case(kw.as_bytes()) {
            continue;
        }
        let rest = &s[kw.len()..];
        if rest.is_empty() {
            return Some((kw, None));
        }
        if !rest.starts_with(char::is_whitespace) {
            // `kw` prefixes `s` but the rest isn't `\s+<token>$` — and since
            // every keyword starts with a distinct letter, no other keyword
            // could match instead. The whole regex fails.
            return None;
        }
        let token = rest.trim_start();
        parse_unsigned_int_token(token)?;
        return Some((kw, Some(token)));
    }
    None
}

/// Canonical sync-object pointer key (`"0x…"`, lowercase hex) from a raw
/// decimal-or-hex token, or `"0x0"` for `None`/empty. Port of
/// `_normalize_sync_ptr`.
pub fn normalize_sync_ptr(raw: Option<&str>) -> String {
    let token = raw.filter(|s| !s.is_empty()).unwrap_or("0");
    match try_parse_btf_int(token) {
        Some(value) => format!("0x{:x}", value & 0xFFFF_FFFF),
        None => "0x0".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_action_with_no_pointer() {
        for action in ["create", "take", "give", "delete", "send", "recv"] {
            assert_eq!(
                parse_sync_object_note(action),
                Some((action.to_string(), "0x0".to_string()))
            );
        }
    }

    #[test]
    fn action_matching_is_case_insensitive_but_normalizes_to_lowercase() {
        assert_eq!(
            parse_sync_object_note("CREATE"),
            Some(("create".to_string(), "0x0".to_string()))
        );
        assert_eq!(
            parse_sync_object_note("Take 0x10"),
            Some(("take".to_string(), "0x10".to_string()))
        );
    }

    #[test]
    fn parses_a_hex_pointer() {
        assert_eq!(
            parse_sync_object_note("create 0x80019ed0"),
            Some(("create".to_string(), "0x80019ed0".to_string()))
        );
    }

    #[test]
    fn parses_a_decimal_pointer_and_normalizes_it_to_hex() {
        assert_eq!(
            parse_sync_object_note("give 305419896"),
            Some(("give".to_string(), "0x12345678".to_string()))
        );
    }

    #[test]
    fn rejects_an_invalid_pointer_token() {
        assert_eq!(parse_sync_object_note("take not-a-number"), None);
    }

    #[test]
    fn rejects_an_unknown_action_or_empty_note() {
        // "create" is a prefix of "created", but the trailing "d" is not
        // `\s+<token>$` — and no other keyword can match instead (see
        // match_action's doc comment).
        assert_eq!(parse_sync_object_note("created"), None);
        assert_eq!(parse_sync_object_note("wait"), None);
        assert_eq!(parse_sync_object_note(""), None);
    }

    #[test]
    fn whitespace_around_the_whole_note_is_trimmed_but_not_required_internally() {
        assert_eq!(
            parse_sync_object_note("  take  0x5  "),
            Some(("take".to_string(), "0x5".to_string()))
        );
    }

    #[test]
    fn normalize_sync_ptr_defaults_to_0x0() {
        assert_eq!(normalize_sync_ptr(None), "0x0");
        assert_eq!(normalize_sync_ptr(Some("")), "0x0");
        assert_eq!(normalize_sync_ptr(Some("not-a-number")), "0x0");
    }

    #[test]
    fn normalize_sync_ptr_masks_to_32_bits() {
        assert_eq!(normalize_sync_ptr(Some("0x100000001")), "0x1");
    }
}
