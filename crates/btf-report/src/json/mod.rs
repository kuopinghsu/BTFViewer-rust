//! Machine-readable JSON report / AI evidence package export. Behavioral
//! reference: `btf_viewer_pkg/cli.py`'s `--ai-package` / `report --format
//! json` output.
//!
//! [`JsonValue`] + [`JsonValue::to_pretty_string`] reproduce Python's own
//! `json.dumps(payload, indent=2, sort_keys=True)` formatting exactly (used
//! throughout V1's CLI for every `--json` flag): 2-space indent, object
//! keys sorted lexicographically by their UTF-8 bytes (`sort_keys=True`
//! uses Python's default string `<` comparison, which orders by code
//! point — identical to Rust's `str`/`String` `Ord` for the ASCII-only
//! keys every V1 JSON payload actually uses), `null`/`true`/`false`
//! lowercase, and non-ASCII characters escaped as `\uXXXX`
//! (`ensure_ascii=True` is `json.dumps`'s default and V1 never overrides
//! it).

pub mod parse;
pub mod report;

use btf_analysis::findings::investigation::InvestigationFinding;
use btf_analysis::findings::{Finding, FindingCategory, MeasuredNumber, MeasuredValue, Severity};
use btf_analysis::EvidenceQuality;

/// A JSON value tree. `Object` keeps insertion order internally — sorting
/// happens only at serialization time in [`JsonValue::to_pretty_string`],
/// so callers can build a payload in whatever order reads best (matching
/// the field order in this crate's own doc comments and V1's own dict
/// literals) without it affecting the sorted output.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// The member `key` of an object (first match), if any.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> &[JsonValue] {
        match self {
            JsonValue::Array(items) => items,
            _ => &[],
        }
    }

    /// Ints and floats as `f64`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Int(i) => Some(*i as f64),
            JsonValue::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// Port of `json.dumps(value, indent=2, sort_keys=True)`.
    pub fn to_pretty_string(&self) -> String {
        let mut out = String::new();
        write_value(self, 0, &mut out);
        out
    }

    /// Port of `json.dumps(value, separators=(",", ":"),
    /// ensure_ascii=False)`: no whitespace, keys in insertion order,
    /// non-ASCII written raw.
    pub fn to_compact_string(&self) -> String {
        let mut out = String::new();
        write_compact(self, &mut out);
        out
    }
}

fn write_compact(value: &JsonValue, out: &mut String) {
    match value {
        JsonValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(item, out);
            }
            out.push(']');
        }
        JsonValue::Object(fields) => {
            out.push('{');
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, false, out);
                out.push(':');
                write_compact(v, out);
            }
            out.push('}');
        }
        JsonValue::Str(s) => write_string(s, false, out),
        scalar => write_value(scalar, 0, out),
    }
}

fn write_value(value: &JsonValue, indent: usize, out: &mut String) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Int(i) => out.push_str(&i.to_string()),
        JsonValue::Float(f) => out.push_str(&format_float(*f)),
        JsonValue::Str(s) => write_json_string(s, out),
        JsonValue::Array(items) => write_array(items, indent, out),
        JsonValue::Object(fields) => write_object(fields, indent, out),
    }
}

fn write_array(items: &[JsonValue], indent: usize, out: &mut String) {
    if items.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push('[');
    out.push('\n');
    let inner = indent + 1;
    for (i, item) in items.iter().enumerate() {
        out.push_str(&"  ".repeat(inner));
        write_value(item, inner, out);
        if i + 1 < items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str(&"  ".repeat(indent));
    out.push(']');
}

fn write_object(fields: &[(String, JsonValue)], indent: usize, out: &mut String) {
    if fields.is_empty() {
        out.push_str("{}");
        return;
    }
    let mut sorted: Vec<&(String, JsonValue)> = fields.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));

    out.push('{');
    out.push('\n');
    let inner = indent + 1;
    for (i, (key, val)) in sorted.iter().enumerate() {
        out.push_str(&"  ".repeat(inner));
        write_json_string(key, out);
        out.push_str(": ");
        write_value(val, inner, out);
        if i + 1 < sorted.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str(&"  ".repeat(indent));
    out.push('}');
}

/// Port of Python float `repr` as used by `json.dumps` — always includes a
/// decimal point (`1.0`, never bare `1`, unlike Rust's own `f64` `Display`)
/// so the value round-trips as a float, not an int, through any JSON
/// reader.
fn format_float(v: f64) -> String {
    py_float_repr(v)
}

/// Python's `repr(float)` (what `json.dumps` writes): the shortest
/// round-tripping digits, fixed notation for decimal exponents in
/// `-4..16` (always with a fractional part, `1.0`), otherwise scientific
/// with a signed, at-least-two-digit exponent (`1e-05`, `1.5e+16`).
/// Non-finite values use `json.dumps`' `NaN`/`Infinity` spellings.
pub fn py_float_repr(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    // `{:e}` gives the shortest round-trip digits: "-1.2345e3".
    let sci = format!("{v:e}");
    let (mantissa, exp) = sci.split_once('e').expect("{:e} always has an exponent");
    let exp: i32 = exp.parse().expect("{:e} exponent is an integer");
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            let padded = if digits.len() < int_len {
                format!("{digits}{}", "0".repeat(int_len - digits.len()))
            } else {
                digits
            };
            let (int_part, frac) = padded.split_at(int_len);
            let frac = if frac.is_empty() { "0" } else { frac };
            format!("{sign}{int_part}.{frac}")
        } else {
            format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let frac = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let esign = if exp < 0 { '-' } else { '+' };
        format!("{sign}{first}{frac}e{esign}{:02}", exp.abs())
    }
}

/// Port of `json.dumps`'s default string encoding: standard JSON escapes
/// for `"`/`\`/control characters, and — because `ensure_ascii=True` is
/// the default V1 never overrides — every non-ASCII character escaped as
/// `\uXXXX` (a surrogate pair for characters outside the Basic
/// Multilingual Plane).
fn write_json_string(s: &str, out: &mut String) {
    write_string(s, true, out);
}

fn write_string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if (c as u32) < 0x80 || !ensure_ascii => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    let cp = cp - 0x10000;
                    let high = 0xD800 + (cp >> 10);
                    let low = 0xDC00 + (cp & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Lowercase wire name of a [`Severity`] — V1's own `"info"`/`"warning"`/
/// `"error"` strings.
pub fn severity_str(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
    }
}

/// Snake-case wire name of a [`FindingCategory`] (a V2 field — V1's
/// report JSON has no category on its plain `findings` list).
pub fn finding_category_str(category: FindingCategory) -> &'static str {
    match category {
        FindingCategory::CoreBalance => "core_balance",
        FindingCategory::Priority => "priority",
        FindingCategory::Synchronization => "synchronization",
        FindingCategory::Deadline => "deadline",
        FindingCategory::TickHealth => "tick_health",
        FindingCategory::Migration => "migration",
        FindingCategory::Cpu => "cpu",
        FindingCategory::General => "general",
    }
}

/// Snake-case wire name of an [`EvidenceQuality`].
pub fn evidence_quality_str(quality: EvidenceQuality) -> &'static str {
    match quality {
        EvidenceQuality::Measured => "measured",
        EvidenceQuality::Derived => "derived",
        EvidenceQuality::Heuristic => "heuristic",
        EvidenceQuality::Configured => "configured",
    }
}

/// One finding as a JSON object. The first five keys — `id`, `rule_id`,
/// `severity`, `title`, `text` — are exactly V1's `report --format json`
/// `findings[]` entry (`stats.py`'s `btf-viewer-stats/2` payload, where
/// `id` always equals `rule_id` for workflow findings); `category`,
/// `quality`, and `limitations` are V2 additions (the TODO's §8 rule that
/// every result carries its evidence quality, so consumers never infer it),
/// alongside V1's own `impact`/`inspect`/`confidence`/`comparison_basis`
/// finding-dict fields that its report JSON's plain list drops.
pub fn finding_to_json(finding: &Finding) -> JsonValue {
    JsonValue::Object(vec![
        (
            "id".to_string(),
            JsonValue::Str(finding.rule_id.to_string()),
        ),
        (
            "rule_id".to_string(),
            JsonValue::Str(finding.rule_id.to_string()),
        ),
        (
            "severity".to_string(),
            JsonValue::Str(severity_str(finding.severity).to_string()),
        ),
        ("title".to_string(), JsonValue::Str(finding.title.clone())),
        (
            "text".to_string(),
            JsonValue::Str(finding.observation.clone()),
        ),
        ("impact".to_string(), JsonValue::Str(finding.impact.clone())),
        (
            "inspect".to_string(),
            JsonValue::Str(finding.inspect.clone()),
        ),
        (
            "confidence".to_string(),
            JsonValue::Str(finding.confidence.clone()),
        ),
        (
            "comparison_basis".to_string(),
            JsonValue::Str(finding.comparison_basis.clone()),
        ),
        (
            "category".to_string(),
            JsonValue::Str(finding_category_str(finding.category).to_string()),
        ),
        (
            "quality".to_string(),
            JsonValue::Str(evidence_quality_str(finding.quality).to_string()),
        ),
        (
            "limitations".to_string(),
            JsonValue::Array(
                finding
                    .limitations
                    .iter()
                    .map(|l| JsonValue::Str(l.clone()))
                    .collect(),
            ),
        ),
    ])
}

/// Exactly V1's report-JSON `findings[]` entry: `{id, rule_id, severity,
/// title, text}` — the projection of [`finding_to_json`] that
/// `btf-viewer-stats/2` carries.
pub fn finding_to_json_v1(finding: &Finding) -> JsonValue {
    JsonValue::Object(vec![
        (
            "severity".to_string(),
            JsonValue::Str(severity_str(finding.severity).to_string()),
        ),
        (
            "id".to_string(),
            JsonValue::Str(finding.rule_id.to_string()),
        ),
        (
            "rule_id".to_string(),
            JsonValue::Str(finding.rule_id.to_string()),
        ),
        ("title".to_string(), JsonValue::Str(finding.title.clone())),
        (
            "text".to_string(),
            JsonValue::Str(finding.observation.clone()),
        ),
    ])
}

/// Python's `round(x, ndigits)` (exact decimal formatting, ties-to-even on
/// the binary value, as CPython does).
pub fn py_round(x: f64, ndigits: usize) -> f64 {
    format!("{x:.ndigits$}").parse().unwrap_or(x)
}

fn measured_value_to_json(mv: &MeasuredValue) -> JsonValue {
    let mut fields = vec![
        ("name".to_string(), JsonValue::Str(mv.name.clone())),
        (
            "value".to_string(),
            match mv.value {
                MeasuredNumber::Int(i) => JsonValue::Int(i),
                MeasuredNumber::Float(f) => JsonValue::Float(f),
            },
        ),
        ("unit".to_string(), JsonValue::Str(mv.unit.clone())),
    ];
    if let Some(n) = mv.sample_count {
        fields.push(("sample_count".to_string(), JsonValue::Int(n)));
    }
    if let Some(t) = mv.threshold {
        fields.push(("threshold".to_string(), JsonValue::Float(t)));
    }
    JsonValue::Object(fields)
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::Str(s.clone())).collect())
}

/// Port of `investigation_finding_export` — one entry of the report JSON's
/// `investigation_findings[]`.
pub fn investigation_finding_to_json(f: &InvestigationFinding) -> JsonValue {
    JsonValue::Object(vec![
        ("id".to_string(), JsonValue::Str(f.id.clone())),
        ("rule_id".to_string(), JsonValue::Str(f.rule_id.clone())),
        (
            "severity".to_string(),
            JsonValue::Str(severity_str(f.severity).to_string()),
        ),
        ("status".to_string(), JsonValue::Str(f.status.to_string())),
        (
            "observation".to_string(),
            JsonValue::Str(f.observation.clone()),
        ),
        ("category".to_string(), JsonValue::Str(f.category.clone())),
        (
            "comparison_basis".to_string(),
            JsonValue::Str(f.comparison_basis.clone()),
        ),
        ("affected_range".to_string(), JsonValue::Null),
        ("entities".to_string(), str_array(&f.entities)),
        (
            "measured_values".to_string(),
            JsonValue::Array(
                f.measured_values
                    .iter()
                    .map(measured_value_to_json)
                    .collect(),
            ),
        ),
        ("evidence_refs".to_string(), JsonValue::Array(Vec::new())),
        ("limitations".to_string(), str_array(&f.limitations)),
        ("rank_score".to_string(), JsonValue::Float(f.rank_score)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_float_repr_matches_python() {
        for (v, want) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (1013.29, "1013.29"),
            (0.001, "0.001"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1e16, "1e+16"),
            (1234567890123456.0, "1234567890123456.0"),
            (12345678901234567.0, "1.2345678901234568e+16"),
            (0.1 + 0.2, "0.30000000000000004"),
        ] {
            assert_eq!(py_float_repr(v), want, "{v:e}");
        }
    }

    #[test]
    fn compact_keeps_insertion_order_and_raw_unicode() {
        let v = JsonValue::Object(vec![
            ("b".to_string(), JsonValue::Str("µ\n".to_string())),
            (
                "a".to_string(),
                JsonValue::Array(vec![JsonValue::Int(1), JsonValue::Float(2.0)]),
            ),
        ]);
        assert_eq!(v.to_compact_string(), "{\"b\":\"µ\\n\",\"a\":[1,2.0]}");
    }

    #[test]
    fn scalars_match_pythons_json_dumps() {
        assert_eq!(JsonValue::Null.to_pretty_string(), "null");
        assert_eq!(JsonValue::Bool(true).to_pretty_string(), "true");
        assert_eq!(JsonValue::Bool(false).to_pretty_string(), "false");
        assert_eq!(JsonValue::Int(-42).to_pretty_string(), "-42");
        assert_eq!(JsonValue::Float(1.0).to_pretty_string(), "1.0");
        assert_eq!(
            JsonValue::Float(0.020_004_063_000_708_314).to_pretty_string(),
            "0.020004063000708314"
        );
    }

    #[test]
    fn strings_escape_quotes_control_chars_and_non_ascii() {
        assert_eq!(
            JsonValue::Str("a\"b\\c\nd".to_string()).to_pretty_string(),
            r#""a\"b\\c\nd""#
        );
        // Python: json.dumps(chr(0x3a9)) -> a quoted, backslash-u-escaped
        // 4-digit hex code point (Greek capital omega).
        assert_eq!(
            JsonValue::Str("\u{3a9}".to_string()).to_pretty_string(),
            "\"\\u03a9\""
        );
    }

    #[test]
    fn empty_containers_render_on_one_line() {
        assert_eq!(JsonValue::Array(Vec::new()).to_pretty_string(), "[]");
        assert_eq!(JsonValue::Object(Vec::new()).to_pretty_string(), "{}");
    }

    #[test]
    fn objects_sort_keys_and_arrays_keep_order_with_two_space_indent() {
        // Cross-checked against a live `json.dumps(payload, indent=2,
        // sort_keys=True)` call with the same shape.
        let value = JsonValue::Object(vec![
            (
                "cores".to_string(),
                JsonValue::Array(vec![
                    JsonValue::Str("Core_0".to_string()),
                    JsonValue::Str("Core_1".to_string()),
                ]),
            ),
            ("file".to_string(), JsonValue::Str("trace.btf".to_string())),
            (
                "summary".to_string(),
                JsonValue::Object(vec![
                    ("tasks".to_string(), JsonValue::Int(2)),
                    ("segments".to_string(), JsonValue::Int(4)),
                ]),
            ),
            ("scope".to_string(), JsonValue::Null),
        ]);
        assert_eq!(
            value.to_pretty_string(),
            "{\n\
             \x20\x20\"cores\": [\n\
             \x20\x20\x20\x20\"Core_0\",\n\
             \x20\x20\x20\x20\"Core_1\"\n\
             \x20\x20],\n\
             \x20\x20\"file\": \"trace.btf\",\n\
             \x20\x20\"scope\": null,\n\
             \x20\x20\"summary\": {\n\
             \x20\x20\x20\x20\"segments\": 4,\n\
             \x20\x20\x20\x20\"tasks\": 2\n\
             \x20\x20}\n\
             }"
        );
    }
}
