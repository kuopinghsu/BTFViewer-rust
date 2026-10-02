//! A small, dependency-free JSON reader for settings, sessions and
//! workspaces (TODO §20, §26 "input hardening"). It produces the same
//! [`JsonValue`] tree the writers consume, so a document round-trips.
//!
//! Strict RFC 8259: no comments, no trailing commas, no NaN/Infinity, no
//! leading zeros. Hardened for untrusted files: nesting deeper than
//! [`MAX_DEPTH`] and inputs larger than [`MAX_LEN`] are rejected instead of
//! overflowing the stack or exhausting memory. Numbers without a fraction
//! or exponent that fit `i64` become `Int`; everything else `Float`. A lone
//! UTF-16 surrogate escape becomes U+FFFD, as Python's `json` would keep
//! it lossless but Rust strings can't hold it.

use super::JsonValue;

/// Deepest allowed nesting of arrays/objects.
pub const MAX_DEPTH: usize = 128;
/// Largest accepted document, in bytes (64 MiB).
pub const MAX_LEN: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset of the problem.
    pub pos: usize,
    pub message: &'static str,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid JSON at byte {}: {}", self.pos, self.message)
    }
}

impl std::error::Error for ParseError {}

impl JsonValue {
    /// Parses a complete JSON document.
    pub fn parse(text: &str) -> Result<JsonValue, ParseError> {
        if text.len() > MAX_LEN {
            return Err(ParseError {
                pos: 0,
                message: "document too large",
            });
        }
        let mut p = Parser {
            s: text.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let v = p.value(0)?;
        p.skip_ws();
        if p.pos != p.s.len() {
            return Err(p.err("trailing characters after the document"));
        }
        Ok(v)
    }
}

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn err(&self, message: &'static str) -> ParseError {
        ParseError {
            pos: self.pos,
            message,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, lit: &[u8], what: &'static str) -> Result<(), ParseError> {
        if self.s[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(self.err(what))
        }
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        match self.peek() {
            None => Err(self.err("unexpected end of input")),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(JsonValue::Str(self.string()?)),
            Some(b't') => self
                .eat(b"true", "expected `true`")
                .map(|_| JsonValue::Bool(true)),
            Some(b'f') => self
                .eat(b"false", "expected `false`")
                .map(|_| JsonValue::Bool(false)),
            Some(b'n') => self
                .eat(b"null", "expected `null`")
                .map(|_| JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
        }
    }

    fn object(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        if depth >= MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        self.pos += 1; // {
        let mut members = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(members));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected a string key"));
            }
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected `:` after key"));
            }
            self.pos += 1;
            self.skip_ws();
            let v = self.value(depth + 1)?;
            members.push((key, v));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(members));
                }
                _ => return Err(self.err("expected `,` or `}`")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        if depth >= MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        self.pos += 1; // [
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.err("expected `,` or `]`")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, ParseError> {
        let digits = self
            .s
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| self.err("truncated \\u escape"))?;
        let mut v = 0u32;
        for &d in digits {
            v = v * 16
                + (d as char)
                    .to_digit(16)
                    .ok_or_else(|| self.err("bad \\u escape"))?;
        }
        self.pos += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            // Copy a run of ordinary bytes at once (UTF-8 passes through).
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(
                std::str::from_utf8(&self.s[start..self.pos])
                    .map_err(|_| self.err("invalid UTF-8"))?,
            );
            match self.peek() {
                None => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| self.err("unterminated string"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let ch = if (0xD800..0xDC00).contains(&hi) {
                                // A high surrogate needs a following low one.
                                if self.s[self.pos..].starts_with(b"\\u") {
                                    let save = self.pos;
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&lo) {
                                        char::from_u32(
                                            0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00),
                                        )
                                    } else {
                                        self.pos = save;
                                        None
                                    }
                                } else {
                                    None
                                }
                            } else {
                                char::from_u32(hi)
                            };
                            out.push(ch.unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(self.err("bad escape")),
                    }
                }
                Some(_) => return Err(self.err("control character in string")),
            }
        }
    }

    fn number(&mut self) -> Result<JsonValue, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(self.err("leading zero"));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("expected a digit")),
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected digits after `.`"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected exponent digits"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.pos]).expect("ASCII digits");
        if !float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(JsonValue::Int(i));
            }
        }
        text.parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(JsonValue::Float)
            .ok_or_else(|| self.err("number out of range"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> JsonValue {
        JsonValue::parse(s).unwrap()
    }

    #[test]
    fn scalars_and_containers() {
        assert_eq!(p(" null "), JsonValue::Null);
        assert_eq!(p("true"), JsonValue::Bool(true));
        assert_eq!(p("-12"), JsonValue::Int(-12));
        assert_eq!(p("1.5e2"), JsonValue::Float(150.0));
        assert_eq!(
            p("9223372036854775808"),
            JsonValue::Float(9223372036854775808.0)
        );
        assert_eq!(
            p(r#"{"a":[1,2,{"b":null}],"c":"x"}"#),
            JsonValue::Object(vec![
                (
                    "a".into(),
                    JsonValue::Array(vec![
                        JsonValue::Int(1),
                        JsonValue::Int(2),
                        JsonValue::Object(vec![("b".into(), JsonValue::Null)])
                    ])
                ),
                ("c".into(), JsonValue::Str("x".into())),
            ])
        );
        assert_eq!(p("[]"), JsonValue::Array(vec![]));
        assert_eq!(p("{}"), JsonValue::Object(vec![]));
    }

    #[test]
    fn strings_decode_escapes_and_utf8() {
        assert_eq!(p(r#""a\n\t\"\\\/""#), JsonValue::Str("a\n\t\"\\/".into()));
        assert_eq!(p(r#""\u00e9\u4e2d""#), JsonValue::Str("é中".into()));
        assert_eq!(
            p(r#""\ud83d\ude00""#),
            JsonValue::Str("😀".into()),
            "surrogate pair"
        );
        assert_eq!(
            p(r#""\ud83dx""#),
            JsonValue::Str("\u{FFFD}x".into()),
            "lone surrogate"
        );
        assert_eq!(p("\"µs — ok\""), JsonValue::Str("µs — ok".into()));
    }

    #[test]
    fn strict_syntax_is_enforced() {
        for bad in [
            "",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "NaN",
            "[1 2]",
            "{'a':1}",
            "\"a\nb\"",
            "\"\\x\"",
            "[1] x",
            "tru",
            "{\"a\" 1}",
            "1e",
            "\"abc",
        ] {
            assert!(JsonValue::parse(bad).is_err(), "{bad:?} should be rejected");
        }
        let e = JsonValue::parse("[1, ?]").unwrap_err();
        assert_eq!(e.pos, 4);
    }

    #[test]
    fn hostile_inputs_are_bounded() {
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(
            JsonValue::parse(&deep).unwrap_err().message,
            "nesting too deep"
        );
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(JsonValue::parse(&ok).is_ok());
        // Enormous exponents are rejected rather than becoming infinity.
        assert!(JsonValue::parse("1e999").is_err());
    }

    #[test]
    fn written_documents_read_back_identically() {
        let v = p(r#"{"k":[1,2.5,"é",true,null,{"z":-3}]}"#);
        let compact = v.to_compact_string();
        assert_eq!(JsonValue::parse(&compact).unwrap(), v);
        // Pretty output (ensure_ascii escapes) round-trips too.
        assert_eq!(JsonValue::parse(&v.to_pretty_string()).unwrap(), v);
    }
}
