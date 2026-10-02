//! `affinity_set` task-channel STI note grammar. Port of `parser.py`'s
//! `_AFFINITY_NOTE_RE` (behavior, not implementation — hand-written
//! matching, no regex dependency, same as `priority`/`sync`/`sti`).

use super::strip_ci_prefix;
use super::task_name::parse_unsigned_int_token;

/// `(task_ref, mask)` from a `task`-channel STI event's note text, or
/// `None` if it doesn't match `_AFFINITY_NOTE_RE`:
/// `^affinity_set\s+(.+?)\s+(0x[0-9a-fA-F]+|\d+)\s*$`, case-insensitive.
/// `task_ref` is whitespace-trimmed (mirroring `m.group(1).strip()` at
/// V1's own call site) — it still needs
/// [`crate::format::task_name::task_merge_key`] applied by the caller.
///
/// The middle `(.+?)` is genuinely ambiguous against the mandatory `\s+`
/// that follows it — same shape as [`super::priority::parse_priority_sti_note`]'s
/// own middle group, just without a literal keyword (like `pri:`) after
/// the whitespace to anchor against; resolved the same way, by trying
/// every split point shortest-first rather than assuming a task ref never
/// contains what looks like a mask token.
pub fn parse_affinity_set_note(note: &str) -> Option<(String, i64)> {
    let trimmed = note.trim();
    let rest = strip_ci_prefix(trimmed, "affinity_set")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let after_leading_ws = rest.trim_start();
    if after_leading_ws.is_empty() {
        return None;
    }
    let n = after_leading_ws.len();
    for idx in 1..=n {
        if !after_leading_ws.is_char_boundary(idx) {
            continue;
        }
        let (task_ref, remainder) = after_leading_ws.split_at(idx);
        let after_ws = remainder.trim_start();
        if after_ws.len() == remainder.len() {
            continue; // remainder must start with >=1 whitespace char (`\s+`).
        }
        let token = after_ws.trim_end();
        if let Some(mask) = parse_unsigned_int_token(token) {
            return Some((task_ref.trim().to_string(), mask));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_simple_affinity_set_note() {
        assert_eq!(
            parse_affinity_set_note("affinity_set Worker[1] 0x3"),
            Some(("Worker[1]".to_string(), 3))
        );
        assert_eq!(
            parse_affinity_set_note("AFFINITY_SET Worker[1] 5"),
            Some(("Worker[1]".to_string(), 5))
        );
    }

    #[test]
    fn a_task_ref_that_looks_like_a_mask_still_resolves_to_the_real_trailing_token() {
        // Same shape as priority's own ambiguity test: the lazy group
        // absorbs everything up to the *first* split point whose
        // remainder fully satisfies `\s+(TOKEN)\s*$` to the end of the
        // string.
        assert_eq!(
            parse_affinity_set_note("affinity_set Weird 0x1 name 0x2"),
            Some(("Weird 0x1 name".to_string(), 2))
        );
    }

    #[test]
    fn rejects_malformed_notes() {
        assert_eq!(parse_affinity_set_note("affinity_set Worker[1]"), None);
        assert_eq!(parse_affinity_set_note("affinity_seti Worker[1] 0x3"), None);
        assert_eq!(parse_affinity_set_note("suspend Worker[1]"), None);
        assert_eq!(parse_affinity_set_note(""), None);
    }
}
