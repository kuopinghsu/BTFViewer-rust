//! Priority-event note grammar: task-creation base priority
//! (`"create pri:N"`) and priority-change events (`set_priority` /
//! `priority_inherit` / `priority_disinherit`). Port of `parser.py`'s
//! `_CREATE_PRI_RE` / `_parse_create_priority` and `_PRIORITY_STI_RE` /
//! `_parse_priority_sti_note` (behavior, not implementation — hand-written
//! matching, no regex dependency, same as `task_name`/`sti`/`sync`).

use super::{strip_ci_prefix, try_parse_btf_int};

/// `^create\s+pri:(TOKEN)\s*$`, case-insensitive — no lazy/ambiguous
/// grouping here (unlike [`parse_priority_sti_note`]'s middle group): the
/// only variable-length pieces are the two `\s` runs, and there's nothing
/// else in the pattern they could be traded against. Port of
/// `_parse_create_priority` (`_CREATE_PRI_RE`).
pub fn parse_create_priority(note: &str) -> Option<i64> {
    let trimmed = note.trim();
    let rest = strip_ci_prefix(trimmed, "create")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = strip_ci_prefix(rest.trim_start(), "pri:")?;
    try_parse_btf_int(rest.trim_end())
}

const PRIORITY_KEYWORDS: [&str; 3] = ["set_priority", "priority_inherit", "priority_disinherit"];

/// `(kind, task_ref, new_pri)` from a `task`-channel STI event's note
/// text, or `None` if it doesn't match `_PRIORITY_STI_RE`:
/// `^(set_priority|priority_inherit|priority_disinherit)\s+(.+?)\s+pri:(TOKEN)\s*$`,
/// case-insensitive. `kind` is always lowercase; `task_ref` is
/// whitespace-trimmed (mirroring `m.group(2).strip()` at V1's own call
/// site) — it still needs [`crate::format::task_name::task_merge_key`]
/// applied by the caller, this function only recovers the raw ref text.
///
/// The three keywords each start with a different letter, so — as with
/// [`crate::format::sync::parse_sync_object_note`] — at most one can ever
/// prefix-match. The middle `(.+?)` *is* genuinely ambiguous against the
/// literal `pri:` that follows it (a `task_ref` containing the substring
/// `"pri:"` could in principle make the lazy group swallow more than
/// expected); [`match_priority_suffix`] resolves that the same way the
/// real regex engine would — trying the shortest possible group first.
pub fn parse_priority_sti_note(note: &str) -> Option<(String, String, i64)> {
    let trimmed = note.trim();
    for &kw in &PRIORITY_KEYWORDS {
        let Some(rest) = strip_ci_prefix(trimmed, kw) else {
            continue;
        };
        let (task_ref, pri) = match_priority_suffix(rest)?;
        return Some((kw.to_ascii_lowercase(), task_ref.trim().to_string(), pri));
    }
    None
}

/// `rest` is whatever follows the matched keyword: `\s+(.+?)\s+pri:(TOKEN)\s*$`.
/// Tries every split point for the lazy `(.+?)` group, shortest first —
/// the direct simulation of how the regex engine would backtrack, rather
/// than assuming the common case (a `task_ref` with no `"pri:"` substring
/// of its own, where only one split point can ever work anyway).
fn match_priority_suffix(rest: &str) -> Option<(&str, i64)> {
    let after_leading_ws = rest.trim_start();
    if after_leading_ws.len() == rest.len() || after_leading_ws.is_empty() {
        return None; // the mandatory leading `\s+` didn't match, or group(2) has nothing to capture.
    }
    let n = after_leading_ws.len();
    for idx in 1..=n {
        if !after_leading_ws.is_char_boundary(idx) {
            continue;
        }
        let (group2, remainder) = after_leading_ws.split_at(idx);
        let after_ws = remainder.trim_start();
        if after_ws.len() == remainder.len() {
            continue; // remainder must start with >=1 whitespace char (`\s+`).
        }
        let Some(after_pri) = strip_ci_prefix(after_ws, "pri:") else {
            continue;
        };
        if let Some(pri) = try_parse_btf_int(after_pri.trim_end()) {
            return Some((group2, pri));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_create_priority_note() {
        assert_eq!(parse_create_priority("create pri:5"), Some(5));
        assert_eq!(parse_create_priority("CREATE PRI:0x10"), Some(16));
        assert_eq!(parse_create_priority("  create   pri:3  "), Some(3));
    }

    #[test]
    fn rejects_malformed_create_priority_notes() {
        assert_eq!(parse_create_priority("create"), None);
        assert_eq!(parse_create_priority("create pri: 5"), None); // space after colon not allowed
        assert_eq!(parse_create_priority("created pri:5"), None);
        assert_eq!(parse_create_priority("task_create"), None);
    }

    #[test]
    fn parses_a_priority_change_note() {
        assert_eq!(
            parse_priority_sti_note("set_priority Worker[1] pri:5"),
            Some(("set_priority".to_string(), "Worker[1]".to_string(), 5))
        );
        assert_eq!(
            parse_priority_sti_note("PRIORITY_INHERIT Worker[1] pri:0x10"),
            Some(("priority_inherit".to_string(), "Worker[1]".to_string(), 16))
        );
        assert_eq!(
            parse_priority_sti_note("priority_disinherit Worker[1] pri:2"),
            Some((
                "priority_disinherit".to_string(),
                "Worker[1]".to_string(),
                2
            ))
        );
    }

    #[test]
    fn a_task_ref_containing_pri_colon_still_resolves_to_the_real_trailing_token() {
        // The lazy group absorbs everything up to the *first* split point
        // whose remainder fully satisfies `\s+pri:(TOKEN)\s*$` to the end
        // of the string — here that's only true once group(2) has
        // swallowed the ref's own embedded "pri:5" text too.
        assert_eq!(
            parse_priority_sti_note("set_priority Weird pri:5 name pri:10"),
            Some((
                "set_priority".to_string(),
                "Weird pri:5 name".to_string(),
                10
            ))
        );
    }

    #[test]
    fn rejects_an_unknown_keyword_or_missing_pri_suffix() {
        assert_eq!(parse_priority_sti_note("resume Worker[1]"), None);
        assert_eq!(parse_priority_sti_note("set_priority Worker[1]"), None);
        assert_eq!(
            parse_priority_sti_note("set_prioritys Worker[1] pri:5"),
            None
        );
    }
}
