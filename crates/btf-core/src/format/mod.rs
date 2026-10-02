//! Container / file-format support shared by the parser and by portable
//! session & workspace I/O.
//!
//! Input types to preserve (see `../../docs/v1-reference/01-input-formats.md`):
//! `.btf`, `.btf.gz`, `.btf.bz2`, ZIP-archived `.btf` (`archive.zip::member.btf`),
//! `.btfw` portable workspace, `.xml` demo script.
//!
//! This module also holds the low-level numeric-token, metadata-key, and
//! task/entity-name rules the BTF text format itself uses, ported
//! byte-for-byte from `btf_viewer_pkg/parser.py` (`_try_parse_btf_int`,
//! `_META_KEY_RE`, `_parse_task_name`, …) so the parser's tokenizer/segment
//! reconstruction and any future re-implementation agree on the exact same
//! grammar.

pub mod affinity;
pub mod bzip2;
pub mod gzip;
pub mod inflate;
pub mod priority;
pub mod sha256;
pub mod slice;
pub mod source;
pub mod sti;
pub mod sync;
pub mod tag;
pub mod task_name;
pub mod time;
pub mod zip;

/// A BTF numeric token is at most this many characters — headroom for a
/// `0x`-prefixed hex token (timestamps, pointers, ids). Mirrors
/// `_MAX_SAFE_INT_DIGITS = 24` in `parser.py`.
pub const MAX_SAFE_INT_DIGITS: usize = 24;

/// Parses a BTF numeric token that may be decimal or `0x`/`+0x`/`-0x` hex.
///
/// Returns `None` when the token is empty, too long, or not a plain integer
/// form — never panics and never silently truncates. Port of
/// `_try_parse_btf_int` (`parser.py`): the two accepted grammars are
/// `^[-+]?0[xX][0-9a-fA-F]+$` (hex) and `^[-+]?\d+$` (decimal); nothing else
/// parses, including e.g. leading/trailing whitespace inside the token
/// (the caller is expected to have already trimmed the field, matching V1's
/// call sites).
pub fn try_parse_btf_int(raw: &str) -> Option<i64> {
    if raw.is_empty() || raw.len() > MAX_SAFE_INT_DIGITS {
        return None;
    }
    if let Some(hex) = strip_hex_prefix(raw) {
        return hex.parse();
    }
    if is_plain_decimal(raw) {
        return raw.parse::<i64>().ok();
    }
    None
}

struct HexToken<'a> {
    sign: i64,
    digits: &'a str,
}

impl HexToken<'_> {
    fn parse(&self) -> Option<i64> {
        i64::from_str_radix(self.digits, 16)
            .ok()
            .map(|v| v * self.sign)
    }
}

/// `^[-+]?0[xX][0-9a-fA-F]+$` — returns the hex digit substring (after the
/// `0x`/`0X`) and the token's sign, or `None` if `raw` does not match.
fn strip_hex_prefix(raw: &str) -> Option<HexToken<'_>> {
    let (sign, rest) = match raw.as_bytes().first()? {
        b'-' => (-1i64, &raw[1..]),
        b'+' => (1i64, &raw[1..]),
        _ => (1i64, raw),
    };
    let rest = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))?;
    if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(HexToken { sign, digits: rest })
    } else {
        None
    }
}

/// `^[-+]?\d+$`.
///
/// Known divergence from V1: Python's `re` module matches `\d` against any
/// Unicode decimal digit by default (no `re.ASCII` flag on this pattern in
/// `parser.py`), while this accepts ASCII digits only. Real BTF timestamps
/// are ASCII; revisit only if a fixture ever proves otherwise.
fn is_plain_decimal(raw: &str) -> bool {
    let rest = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Recover the display form of a parsed id/pointer token: hex stays hex
/// (uppercased, matching Python's `:X` format spec), decimal stays plain.
/// Port of `_format_int_token_display`, shared by `task_name` (task-id
/// suffixes) and `sti` (interval `tid:` values) — V1 itself uses one
/// function for both.
pub(crate) fn format_int_token_display(token: &str, value: i64) -> String {
    if token.starts_with("0x") || token.starts_with("0X") {
        format!("0x{value:X}")
    } else {
        value.to_string()
    }
}

/// Case-insensitive literal-prefix strip, shared by every STI note-format
/// module (`priority`, `affinity`, …) that starts with a fixed keyword —
/// e.g. `strip_ci_prefix("Affinity_Set Worker[1] 0x3", "affinity_set")`
/// returns `Some(" Worker[1] 0x3")`.
pub(crate) fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// A `#key value` metadata-line key must match `^[\w.-]+$` (`_META_KEY_RE`
/// in both `parser.py` and `config.py`) to be recorded. `\w` in Python's
/// default (Unicode) `re` mode includes any Unicode "word" character, not
/// just ASCII — matched here via `char::is_alphanumeric` + `_` to stay
/// equivalent rather than silently narrowing to ASCII-only keys.
pub fn is_meta_key(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_decimal() {
        assert_eq!(try_parse_btf_int("1013196"), Some(1_013_196));
        assert_eq!(try_parse_btf_int("-5"), Some(-5));
        assert_eq!(try_parse_btf_int("+5"), Some(5));
    }

    #[test]
    fn parses_hex() {
        assert_eq!(try_parse_btf_int("0x1F"), Some(0x1F));
        assert_eq!(try_parse_btf_int("0X1f"), Some(0x1F));
        assert_eq!(try_parse_btf_int("-0x10"), Some(-16));
        assert_eq!(try_parse_btf_int("+0x10"), Some(16));
    }

    #[test]
    fn rejects_non_integer_tokens() {
        assert_eq!(try_parse_btf_int(""), None);
        assert_eq!(try_parse_btf_int("abc"), None);
        assert_eq!(try_parse_btf_int("1.5"), None);
        assert_eq!(try_parse_btf_int("0x"), None); // no digits after prefix
        assert_eq!(try_parse_btf_int("--5"), None);
        assert_eq!(try_parse_btf_int(&"1".repeat(25)), None); // over MAX_SAFE_INT_DIGITS
    }

    #[test]
    fn meta_key_grammar() {
        assert!(is_meta_key("timeScale"));
        assert!(is_meta_key("creation.Date"));
        assert!(is_meta_key("a-b_c"));
        assert!(!is_meta_key(""));
        assert!(!is_meta_key("has space"));
        assert!(!is_meta_key("has,comma"));
    }
}
