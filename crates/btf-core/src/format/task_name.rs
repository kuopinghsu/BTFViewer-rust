//! BTF raw task/entity name parsing. Port of `parser.py`'s
//! `_parse_task_name` + `_is_core_entity` (behavior, not implementation —
//! hand-written matching instead of a regex dependency, since this crate
//! stays dependency-free; each pattern's exact semantics were worked out
//! against the real Python `re` engine, not assumed, and are documented at
//! each match function below).
//!
//! A raw BTF entity name is one of:
//! - a core, e.g. `Core_0` (source/target columns use this for the CPU
//!   itself, not a task);
//! - `[core/task]name`, e.g. `[0/0001]MainCtrl`, `[2/0x9]Worker` — carries
//!   both a core id and a task id;
//! - `name[task]`, e.g. `MainCtrl[1]`, `Worker[0x8]` — task id only;
//! - `name(task)`, e.g. `Worker_0(0x6000d200)`, `trace_test(42)` — task id
//!   only, parenthesized form;
//! - an IDLE variant (`idle`, `idle0`, `idle 0`, `idle(0x1234)`, …,
//!   case-insensitive) — left unparsed, matching V1: no core/task id is
//!   extracted from these.

/// `name.starts_with("Core_")` — port of `_is_core_entity`.
pub fn is_core_entity(name: &str) -> bool {
    name.starts_with("Core_")
}

/// `(core_id, task_id, display_name)` from a raw BTF entity name. Port of
/// `_parse_task_name`. IDLE variants return `(None, None, raw)` — the raw
/// string itself becomes the "name" (V1 leaves them unparsed at this
/// layer; idle-specific normalization is a separate, later concern, not
/// implemented here).
pub fn parse_task_name(raw: &str) -> (Option<i64>, Option<i64>, String) {
    if is_idle_whole(raw) {
        return (None, None, raw.to_string());
    }
    if let Some((core, task, name)) = match_bracket_prefix(raw) {
        return (Some(core), Some(task), name);
    }
    if let Some((name, task)) = match_id_suffix(raw, '[', ']') {
        return (None, Some(task), name);
    }
    if let Some((name, task)) = match_id_suffix(raw, '(', ')') {
        return (None, Some(task), name);
    }
    (None, None, raw.to_string())
}

/// The core a task-entity name encodes, formatted as `Core_<id>` — `None`
/// when the name carries no core id (only the `[core/task]name` form does).
/// Port of `_core_from_task_entity`.
pub fn core_from_task_entity(entity: &str) -> Option<String> {
    let (core_id, _, _) = parse_task_name(entity);
    core_id.map(|id| format!("Core_{id}"))
}

/// Stable key that ignores core id, used to merge cross-core rows for the
/// same logical task (e.g. `[0/1]MyTask` and `[1/1]MyTask` collapse to one
/// key). Port of `_task_merge_key`. Uses embedded NUL bytes as a separator
/// exactly as V1 does (`f"\x00{task_id}\x00{name}"`) — safe in a Rust
/// `String`, which only requires valid UTF-8, not the absence of `\0`.
pub fn task_merge_key(raw: &str) -> String {
    let (_, task_id, name) = parse_task_name(raw);
    match task_id {
        Some(id) => format!("\u{0}{id}\u{0}{name}"),
        None => raw.to_string(), // no [core/id] prefix -> use as-is
    }
}

/// Whether an already-extracted task *name* (i.e. the third element
/// `parse_task_name` returns, brackets/parens already stripped — not a raw
/// entity string that might still carry an `[id]`/`(id)` suffix) is an
/// IDLE variant. Port of `_is_idle_task_name`. This is the same grammar
/// [`parse_task_name`]'s own first check uses, just exposed for callers
/// that already have an extracted name in hand (segment/migration
/// post-processing).
pub fn is_idle_task_name(name: &str) -> bool {
    match_idle_suffix(name).is_some()
}

/// Whole-string IDLE match (used only by [`parse_task_name`]'s first
/// check). `_IDLE_RE`: `^idle(?:\s*(\d+))?\s*(?:\((?:0[xX][0-9a-fA-F]+|\d+)\))?$`,
/// case-insensitive. Matches "idle", "idle0", "idle 0", "idle(0x1234)",
/// "idle 0(0x1234)", "idle0(0x1234)" — but *not* "idle0[2]" (a trailing
/// `[...]` is not part of this grammar at all; a raw name like `IDLE0[2]`
/// instead falls through to the `name[task]` suffix form, whose extracted
/// `name` — "IDLE0" — is only then recognized as an idle name by a later
/// pass, not by this function).
fn is_idle_whole(s: &str) -> bool {
    match_idle_suffix(s).is_some()
}

/// Returns `Some(digits)` when `s` matches `_IDLE_RE` in full (`digits` is
/// the raw captured text of the pattern's own digit group, kept
/// unparsed — `None` when that group didn't match at all, e.g. plain
/// "idle"), or `None` when `s` doesn't match the pattern at all. Exposed at
/// crate-internal visibility for the idle-normalization helpers below and
/// for [`crate::parser::sync`]'s task-label formatting — not part of V1's
/// `_parse_task_name` itself, but the same underlying regex those callers
/// apply to an already-extracted name.
///
/// Kept as raw text rather than a parsed `i64` deliberately:
/// [`normalize_idle_name`] must reproduce Python's `f"idle{idx}"`, which
/// uses the *captured string* `m.group(1)` verbatim (so e.g. "idle007"
/// normalizes to "idle007", not "idle7") — only [`idle_task_index`] wants
/// the numeric value.
pub(crate) fn match_idle_suffix(s: &str) -> Option<Option<&str>> {
    if s.len() < 4 || !s.as_bytes()[..4].eq_ignore_ascii_case(b"idle") {
        return None;
    }
    let rest = &s[4..];

    // (?:\s*(\d+))? as ONE unit: if no digit run follows the whitespace,
    // the whole optional group backs off to zero repetitions — including
    // its own leading \s*, which the *next*, unconditional \s* then gets
    // to consume instead. (Verified against Python's actual backtracking,
    // not assumed — see format/mod.rs's tests module for the case this
    // distinction actually changes the parse: "idle   (0x5)".)
    let after_ws = rest.trim_start();
    let digit_len = after_ws.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, tail) = if digit_len > 0 {
        (Some(&after_ws[..digit_len]), &after_ws[digit_len..])
    } else {
        (None, rest)
    };

    // \s* (unconditional)
    let tail = tail.trim_start();

    // (?:\(HEXDEC\))? — the whole parenthesized group is atomic: if a '('
    // is present but its contents don't fully validate before a ')', the
    // entire group matches zero times (the '(' is *not* otherwise
    // consumed), which then fails the final end-of-string check below.
    let tail = match tail.strip_prefix('(') {
        Some(inner) => {
            let close = inner.find(')')?;
            parse_unsigned_int_token(&inner[..close])?;
            &inner[close + 1..]
        }
        None => tail,
    };

    tail.is_empty().then_some(digits)
}

/// The idle-worker index from an already-extracted idle name (e.g. `2` for
/// `"idle2"` or `"idle 2(0x1234)"`; `0` for plain `"idle"` or when the name
/// isn't an idle variant at all). Port of `_idle_task_index`.
pub fn idle_task_index(name: &str) -> i64 {
    match_idle_suffix(name)
        .flatten()
        .and_then(|digits| digits.parse::<i64>().ok())
        .unwrap_or(0)
}

/// Normalizes any idle variant (e.g. `"idle 0(0x1234)"`) to `"idle"` (no
/// digit group matched) or `"idle<digits>"` (digit group matched, text
/// preserved verbatim — see [`match_idle_suffix`]'s doc comment). Port of
/// `_normalize_idle_name`. Returns `name` unchanged if it isn't an idle
/// variant at all.
pub fn normalize_idle_name(name: &str) -> String {
    match match_idle_suffix(name) {
        Some(Some(digits)) => format!("idle{digits}"),
        Some(None) => "idle".to_string(),
        None => name.to_string(),
    }
}

/// Recovers the display form of a raw entity name's task-id suffix (hex
/// stays hex, decimal stays plain) for [`task_display_name`]. Port of
/// `_task_id_display_string`: re-derives which of the three task-name
/// grammars `raw` matches (independently of any earlier
/// [`parse_task_name`] call — mirroring V1, which re-matches its three
/// regexes here rather than threading the first match through) and
/// formats `task_id` using that grammar's own id-token text. Falls back to
/// the plain decimal string if none of the three grammars match (shouldn't
/// happen for a `raw` that produced a `Some` task id in the first place,
/// but V1 has the same fallback).
pub(crate) fn task_id_display_string(raw: &str, task_id: i64) -> String {
    if let Some((core_tok, task_tok, _)) = bracket_prefix_tokens(raw) {
        if parse_unsigned_int_token(core_tok).is_some()
            && parse_unsigned_int_token(task_tok).is_some()
        {
            return super::format_int_token_display(task_tok, task_id);
        }
    }
    for (open, close) in [('[', ']'), ('(', ')')] {
        if let Some((_, tok)) = suffix_tokens(raw, open, close) {
            if parse_unsigned_int_token(tok).is_some() {
                return super::format_int_token_display(tok, task_id);
            }
        }
    }
    task_id.to_string()
}

/// Short display name for a raw BTF entity name: `"Name[id]"` for regular
/// tasks, the bare (normalized) name for IDLE/TICK, or — for a merge-key
/// string passed in place of a real raw name (`raw.starts_with('\0')`,
/// which happens when no trace repr was ever recorded for a task; see
/// [`task_merge_key`]) — a name decoded directly from that key. Port of
/// `_task_display_name`.
pub fn task_display_name(raw: &str) -> String {
    if let Some(stripped) = raw.strip_prefix('\u{0}') {
        if let Some(sep) = stripped.find('\u{0}') {
            let task_id_str = &stripped[..sep];
            let name = &stripped[sep + 1..];
            if name == "TICK" {
                return name.to_string();
            }
            if is_idle_task_name(name) {
                return normalize_idle_name(name);
            }
            return format!("{name}[{task_id_str}]");
        }
    }
    if is_idle_whole(raw) {
        return normalize_idle_name(raw);
    }
    let (_, task_id, name) = parse_task_name(raw);
    if is_idle_task_name(&name) {
        return normalize_idle_name(&name);
    }
    if let Some(id) = task_id {
        if name != "TICK" {
            return format!("{name}[{}]", task_id_display_string(raw, id));
        }
    }
    name
}

/// Sort key for a raw BTF entity name: user tasks first (group 0), then
/// IDLE (group 1), then TICK (group 2) — within a group, by task id, then
/// by name. Port of `_task_sort_key` (V1's own group numbers are 1/2/3;
/// renumbered from 0 here only because Rust's derived tuple `Ord` doesn't
/// care which integers are used, and 0-based reads more naturally as "the
/// first sort group").
pub fn task_sort_key(raw: &str) -> (u8, i64, String) {
    let (_, task_id, name) = parse_task_name(raw);
    let group = if is_idle_task_name(&name) {
        1
    } else if name == "TICK" {
        2
    } else {
        0
    };
    (group, task_id.unwrap_or(0), name)
}

/// `^\[((?:0[xX][0-9a-fA-F]+|\d+))/((?:0[xX][0-9a-fA-F]+|\d+))\](.+)$` —
/// `_TASK_BRACKET_RE`'s three capture groups, as unparsed substrings
/// `(core_token, task_token, name)`. Both id tokens are unsigned only (the
/// alternation has no `[-+]?`, unlike the general numeric-token grammar in
/// `format::try_parse_btf_int`); this function itself doesn't validate
/// them (callers that need "does this fully match" do that via
/// [`parse_unsigned_int_token`] themselves) — split out from
/// [`match_bracket_prefix`] so [`task_id_display_string`] can recover the
/// raw task-id token text (needed for hex-vs-decimal display formatting)
/// without re-deriving the substring bounds a second time.
fn bracket_prefix_tokens(raw: &str) -> Option<(&str, &str, &str)> {
    let rest = raw.strip_prefix('[')?;
    let close = rest.find(']')?;
    let inner = &rest[..close];
    let slash = inner.find('/')?; // `\d+`/hex is contiguous, so the first
                                  // '/' is the only place group 1 can end.
    let name = &rest[close + 1..];
    if name.is_empty() {
        return None; // `.+` requires at least one character.
    }
    Some((&inner[..slash], &inner[slash + 1..], name))
}

fn match_bracket_prefix(raw: &str) -> Option<(i64, i64, String)> {
    let (core_tok, task_tok, name) = bracket_prefix_tokens(raw)?;
    Some((
        parse_unsigned_int_token(core_tok)?,
        parse_unsigned_int_token(task_tok)?,
        name.to_string(),
    ))
}

/// `^(.+?)\[((?:0[xX][0-9a-fA-F]+|\d+))\]$` (or the `(...)` variant) —
/// `_TASK_SUFFIX_BRACKET_RE` / `_TASK_SUFFIX_PAREN_RE`'s two capture groups
/// as unparsed substrings `(name, id_token)`.
///
/// The lazy `(.+?)` anchored against `$` is equivalent to "the *last*
/// `open`...`close` pair in the string, provided the text between them is
/// a valid id token and at least one character precedes `open`" — verified
/// by hand-tracing Python's backtracking (see `format/mod.rs`'s
/// `a_second_bracket_pair_is_absorbed_into_the_name` test for the case
/// that makes this equivalence non-obvious), not assumed. Split out from
/// [`match_id_suffix`] for the same reason as [`bracket_prefix_tokens`]
/// above.
fn suffix_tokens(raw: &str, open: char, close: char) -> Option<(&str, &str)> {
    let without_close = raw.strip_suffix(close)?;
    let open_pos = without_close.rfind(open)?;
    if open_pos == 0 {
        return None; // name part must be non-empty.
    }
    Some((
        &raw[..open_pos],
        &without_close[open_pos + open.len_utf8()..],
    ))
}

fn match_id_suffix(raw: &str, open: char, close: char) -> Option<(String, i64)> {
    let (name, tok) = suffix_tokens(raw, open, close)?;
    Some((name.to_string(), parse_unsigned_int_token(tok)?))
}

/// `(?:0[xX][0-9a-fA-F]+|\d+)` exactly (the whole token, no sign) — the id
/// grammar every task-name pattern above uses. Distinct from
/// `format::try_parse_btf_int`, which additionally allows a leading
/// `-`/`+`; none of these patterns do. `pub(crate)`: `format::sti`'s
/// interval-note parsing (`IID tid:TASKID`) uses the exact same grammar for
/// its `tid:` token.
pub(crate) fn parse_unsigned_int_token(tok: &str) -> Option<i64> {
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return i64::from_str_radix(hex, 16).ok();
        }
        return None;
    }
    if !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit()) {
        return tok.parse::<i64>().ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_entities() {
        assert!(is_core_entity("Core_0"));
        assert!(is_core_entity("Core_31"));
        assert!(!is_core_entity("CoreX"));
        assert!(!is_core_entity("Runner[1]"));
    }

    #[test]
    fn docstring_examples() {
        assert_eq!(
            parse_task_name("[0/1]MainCtrl"),
            (Some(0), Some(1), "MainCtrl".to_string())
        );
        assert_eq!(
            parse_task_name("[2/0x9]Worker"),
            (Some(2), Some(9), "Worker".to_string())
        );
        assert_eq!(
            parse_task_name("MainCtrl[1]"),
            (None, Some(1), "MainCtrl".to_string())
        );
        assert_eq!(
            parse_task_name("Worker[0x8]"),
            (None, Some(8), "Worker".to_string())
        );
        assert_eq!(
            parse_task_name("Worker_0(0x6000d200)"),
            (None, Some(0x6000_d200), "Worker_0".to_string())
        );
        assert_eq!(
            parse_task_name("trace_test(42)"),
            (None, Some(42), "trace_test".to_string())
        );
    }

    #[test]
    fn a_real_fixture_task_name() {
        // From tests/traces/smp_basic.btf.
        assert_eq!(
            parse_task_name("IDLE0[2]"),
            (None, Some(2), "IDLE0".to_string())
        );
        assert_eq!(
            parse_task_name("Runner[1]"),
            (None, Some(1), "Runner".to_string())
        );
    }

    #[test]
    fn idle_variants_are_left_unparsed() {
        for raw in [
            "idle",
            "IDLE",
            "idle0",
            "idle 0",
            "idle(0x1234)",
            "idle 0(0x1234)",
            "idle0(0x1234)",
        ] {
            assert_eq!(
                parse_task_name(raw),
                (None, None, raw.to_string()),
                "expected {raw:?} to be left unparsed"
            );
        }
    }

    #[test]
    fn a_second_bracket_pair_is_absorbed_into_the_name() {
        // "A[1][2]" — the *last* '[' anchors the id; "A[1]" (including the
        // first bracket pair, which does not itself satisfy `\[id\]$`
        // anchored at the string's end) becomes the name.
        assert_eq!(
            parse_task_name("A[1][2]"),
            (None, Some(2), "A[1]".to_string())
        );
    }

    #[test]
    fn invalid_suffix_id_falls_through_to_unparsed() {
        // "A[x]" — content between the brackets isn't a valid id token, so
        // none of the three suffix/prefix forms match at all.
        assert_eq!(parse_task_name("A[x]"), (None, None, "A[x]".to_string()));
    }

    #[test]
    fn empty_name_before_bracket_does_not_match() {
        // "[1]" alone has nothing before the bracket — `.+?` requires >=1
        // char, so this is left unparsed (not `(None, Some(1), "")`).
        assert_eq!(parse_task_name("[1]"), (None, None, "[1]".to_string()));
    }

    #[test]
    fn idle_whitespace_without_digits_is_reclaimed_by_the_unconditional_ws() {
        // Regression for the exact backtracking case the doc comment on
        // match_idle_suffix calls out: whitespace with no digits after it
        // must still be consumed (by the *second* \s*), not rejected.
        assert!(is_idle_whole("idle   (0x5)"));
        assert_eq!(match_idle_suffix("idle   (0x5)"), Some(None));
    }

    #[test]
    fn core_from_task_entity_reads_only_the_bracket_prefix_form() {
        assert_eq!(
            core_from_task_entity("[3/7]Worker"),
            Some("Core_3".to_string())
        );
        // Suffix-only forms carry no core id.
        assert_eq!(core_from_task_entity("Worker[7]"), None);
        assert_eq!(core_from_task_entity("Core_0"), None); // not a [core/task] form
        assert_eq!(core_from_task_entity("idle"), None);
    }

    #[test]
    fn merge_key_collapses_cross_core_bracket_prefixed_names() {
        assert_eq!(task_merge_key("[0/1]MyTask"), task_merge_key("[1/1]MyTask"));
        assert_eq!(task_merge_key("[0/1]MyTask"), "\u{0}1\u{0}MyTask");
    }

    #[test]
    fn merge_key_is_the_raw_string_when_there_is_no_task_id() {
        assert_eq!(task_merge_key("Core_0"), "Core_0");
        assert_eq!(task_merge_key("idle"), "idle");
    }

    #[test]
    fn merge_key_distinguishes_different_task_ids_with_the_same_name() {
        assert_ne!(task_merge_key("Worker[1]"), task_merge_key("Worker[2]"));
    }

    #[test]
    fn is_idle_task_name_matches_the_extracted_name_not_a_bracketed_raw_string() {
        assert!(is_idle_task_name("idle0"));
        assert!(is_idle_task_name("IDLE"));
        assert!(!is_idle_task_name("IDLE0[2]")); // still has its [id] suffix attached
        let (_, _, name) = parse_task_name("IDLE0[2]");
        assert!(is_idle_task_name(&name)); // "IDLE0" — the extracted name — does match
    }

    #[test]
    fn idle_task_index_reads_the_digit_group_numerically() {
        assert_eq!(idle_task_index("idle"), 0);
        assert_eq!(idle_task_index("idle2"), 2);
        assert_eq!(idle_task_index("idle 2(0x1234)"), 2);
        assert_eq!(idle_task_index("not-idle-at-all"), 0);
    }

    #[test]
    fn normalize_idle_name_preserves_the_captured_digit_text_verbatim() {
        assert_eq!(normalize_idle_name("idle"), "idle");
        assert_eq!(normalize_idle_name("IDLE"), "idle");
        assert_eq!(normalize_idle_name("idle2"), "idle2");
        assert_eq!(normalize_idle_name("idle 2(0x1234)"), "idle2");
        // Leading zeros in the captured text are kept as-is — this is the
        // exact reason match_idle_suffix returns raw text, not a parsed
        // i64: Python's f"idle{m.group(1)}" uses the capture verbatim.
        assert_eq!(normalize_idle_name("idle007"), "idle007");
        assert_eq!(normalize_idle_name("not-idle-at-all"), "not-idle-at-all");
    }

    #[test]
    fn task_id_display_string_recovers_hex_vs_decimal_from_each_grammar() {
        assert_eq!(task_id_display_string("[0/0x9]Worker", 9), "0x9");
        assert_eq!(task_id_display_string("Worker[0x8]", 8), "0x8");
        assert_eq!(
            task_id_display_string("Worker_0(0x6000d200)", 0x6000_d200),
            "0x6000D200"
        );
        assert_eq!(task_id_display_string("MainCtrl[1]", 1), "1");
        assert_eq!(task_id_display_string("trace_test(42)", 42), "42");
    }

    #[test]
    fn task_display_name_regular_task_is_name_bracket_id() {
        assert_eq!(task_display_name("MainCtrl[1]"), "MainCtrl[1]");
        assert_eq!(task_display_name("Worker[0x8]"), "Worker[0x8]");
        assert_eq!(task_display_name("[0/0x9]Worker"), "Worker[0x9]");
    }

    #[test]
    fn task_display_name_idle_and_tick_are_special_cased() {
        assert_eq!(task_display_name("idle"), "idle");
        assert_eq!(task_display_name("idle 2(0x1234)"), "idle2");
        assert_eq!(task_display_name("IDLE0[2]"), "idle0"); // extracted name "IDLE0" is an idle variant
        assert_eq!(task_display_name("TICK"), "TICK");
    }

    #[test]
    fn task_display_name_decodes_a_merge_key_string_directly() {
        // A merge-key string (e.g. produced by task_merge_key) can itself
        // be passed in when no raw trace repr was ever recorded for a task.
        assert_eq!(task_display_name("\u{0}1\u{0}MyTask"), "MyTask[1]");
        assert_eq!(task_display_name("\u{0}1\u{0}TICK"), "TICK");
        assert_eq!(task_display_name("\u{0}1\u{0}idle0"), "idle0");
        // No second NUL found -> falls through to the ordinary parsers,
        // which don't recognize this either -> returned unparsed.
        assert_eq!(task_display_name("\u{0}nosecondnul"), "\u{0}nosecondnul");
    }

    #[test]
    fn task_sort_key_orders_regular_before_idle_before_tick() {
        let regular = task_sort_key("Worker[1]");
        let idle = task_sort_key("idle0");
        let tick = task_sort_key("TICK");
        assert!(regular < idle);
        assert!(idle < tick);
    }

    #[test]
    fn task_sort_key_breaks_ties_by_task_id_then_name() {
        assert!(task_sort_key("A[1]") < task_sort_key("A[2]"));
        assert!(task_sort_key("A[1]") < task_sort_key("B[1]"));
    }
}
