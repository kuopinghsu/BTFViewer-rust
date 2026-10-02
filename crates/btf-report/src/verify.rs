//! Headless verification against a JSON rule file — the CI gate behind
//! `btfviewer verify trace.btf --rules rules.json`. Port of V1
//! `verify_rules.py` (same rule schema, same result JSON, same exit codes).
//!
//! Exit codes (stable, for scripts): `0` every rule passed (warnings alone
//! still pass unless `strict`), `1` an `error`-severity limit failed, `2`
//! invalid input (bad rule file, unknown metric, insufficient data), `3`
//! internal error (raised by the caller).
//!
//! Rule file:
//!
//! ```json
//! { "schema_version": 1,
//!   "rules": [
//!     {"metric": "load_balance_score", "min": 70, "severity": "error"},
//!     {"metric": "migrations", "max": 500, "severity": "warning"},
//!     {"metric": "gap_max_us", "max": 50},
//!     {"metric": "trace_health", "expect_one_of": ["pass", "caution"]} ] }
//! ```
//!
//! Thresholds are `min`/`max` (native units), `minimum_us`/`maximum_us`
//! (also `_ms`, `_ns`, `_s`) for time metrics, or `expect`/`expect_one_of`
//! for status metrics. A metric name may carry a `_us`/`_ms` suffix
//! (`gap_max_us`) as a display-unit convenience. Only trace-wide and
//! structural-health metrics are supported; a rule scoped to an `entity` on
//! anything else fails with exit code 2.
//!
//! Two V1 quirks are preserved on purpose (checked against live V1):
//! the `minimum_<unit>` / `maximum_<unit>` threshold unit is recorded but
//! never applied, and the snapshot's `*_ns` values are in the trace's own
//! time unit (µs for most traces), so `gap_max_us` divides that by 1000.
//! CI configs written against V1 keep their meaning; fixing either needs a
//! rule-schema version bump (TODO §28).
//!
//! One deliberate hardening over V1: a threshold that is not a number is a
//! clean "invalid rule" error (exit 2) where V1's `float(...)` would raise
//! an uncaught exception for some types.

use btf_analysis::health::HealthStatus;

use crate::json::JsonValue;

pub const VERIFY_SCHEMA_VERSION: i64 = 1;
pub const EXIT_PASS: i32 = 0;
pub const EXIT_FAIL: i32 = 1;
pub const EXIT_INPUT: i32 = 2;
pub const EXIT_INTERNAL: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Number,
    TimeNs,
    Status,
}

/// V1's `_TRACE_METRICS` (snapshot key is the metric name itself).
const TRACE_METRICS: [(&str, Kind); 14] = [
    ("span_ns", Kind::TimeNs),
    ("tasks", Kind::Number),
    ("segments", Kind::Number),
    ("sti_events", Kind::Number),
    ("context_switches", Kind::Number),
    ("gap_avg_ns", Kind::TimeNs),
    ("gap_max_ns", Kind::TimeNs),
    ("migrations", Kind::Number),
    ("migrated_tasks", Kind::Number),
    ("load_balance_score", Kind::Number),
    ("load_balance_sigma", Kind::Number),
    ("tick_health", Kind::Status),
    ("tick_count", Kind::Number),
    ("missed_ticks", Kind::Number),
];

const DERIVED_METRICS: [&str; 2] = ["trace_health", "migration_rate_per_s"];

/// Every metric name a rule may target, sorted.
pub fn supported_metrics() -> Vec<&'static str> {
    let mut v: Vec<&str> = TRACE_METRICS
        .iter()
        .map(|(n, _)| *n)
        .chain(DERIVED_METRICS)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn metric_kind(name: &str) -> Option<Kind> {
    TRACE_METRICS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, k)| *k)
}

/// A validated rule (V1's `normalize_rule` dict).
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub metric: String,
    pub entity: String,
    pub severity: String,
    pub label: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub expect: Option<Vec<String>>,
}

/// Parses and validates a rule file's text.
pub fn parse_rules(text: &str) -> Result<Vec<Rule>, String> {
    let obj = JsonValue::parse(text).map_err(|e| format!("rule file is not valid JSON: {e}"))?;
    if !matches!(obj, JsonValue::Object(_)) {
        return Err("rule file must be a JSON object".into());
    }
    match obj.get("schema_version") {
        None => {}
        Some(JsonValue::Int(v)) if *v == VERIFY_SCHEMA_VERSION => {}
        Some(other) => {
            return Err(format!(
                "unsupported rule schema_version {} (expected {VERIFY_SCHEMA_VERSION})",
                py_repr(other)
            ))
        }
    }
    let rules = obj.get("rules").map_or(&[][..], JsonValue::as_array);
    if rules.is_empty() {
        return Err("rule file has no 'rules' array".into());
    }
    rules
        .iter()
        .enumerate()
        .map(|(i, r)| normalize_rule(r, i))
        .collect()
}

/// A short Python-`repr`-like rendering for error messages.
fn py_repr(v: &JsonValue) -> String {
    match v {
        JsonValue::Str(s) => format!("'{s}'"),
        JsonValue::Null => "None".into(),
        JsonValue::Bool(true) => "True".into(),
        JsonValue::Bool(false) => "False".into(),
        other => other.to_compact_string(),
    }
}

/// Python's `str(value or "")`-then-strip for optional text fields.
fn text_field(v: Option<&JsonValue>) -> String {
    match v {
        Some(JsonValue::Str(s)) => s.trim().to_string(),
        Some(JsonValue::Int(i)) if *i != 0 => i.to_string(),
        Some(JsonValue::Float(f)) if *f != 0.0 => f.to_string(),
        Some(JsonValue::Bool(true)) => "True".into(),
        _ => String::new(),
    }
}

fn number(v: &JsonValue, what: &str, index: usize) -> Result<f64, String> {
    let n = match v {
        JsonValue::Int(i) => Some(*i as f64),
        JsonValue::Float(f) => Some(*f),
        JsonValue::Bool(b) => Some(f64::from(u8::from(*b))),
        JsonValue::Str(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    n.filter(|f| f.is_finite())
        .ok_or_else(|| format!("rule #{} has a non-numeric {what}", index + 1))
}

fn normalize_rule(rule: &JsonValue, index: usize) -> Result<Rule, String> {
    if !matches!(rule, JsonValue::Object(_)) {
        return Err(format!("rule #{} is not an object", index + 1));
    }
    let metric = text_field(rule.get("metric"));
    if metric.is_empty() {
        return Err(format!("rule #{} has no 'metric'", index + 1));
    }
    let severity = match text_field(rule.get("severity")).to_lowercase().as_str() {
        s @ ("info" | "warning" | "error") => s.to_string(),
        _ => "error".to_string(),
    };
    let first = |keys: &[&str]| keys.iter().find_map(|k| rule.get(k));
    let mut lo = first(&["min", "minimum"]);
    let mut hi = first(&["max", "maximum"]);
    for u in ["ns", "us", "ms", "s"] {
        if let Some(v) = rule.get(&format!("minimum_{u}")) {
            lo = Some(v);
        }
        if let Some(v) = rule.get(&format!("maximum_{u}")) {
            hi = Some(v);
        }
    }
    let expect_one_of = rule
        .get("expect_one_of")
        .map(JsonValue::as_array)
        .filter(|a| !a.is_empty());
    let expect = match (rule.get("expect"), expect_one_of) {
        (Some(e), _) if !matches!(e, JsonValue::Null) => Some(vec![scalar_text(e)]),
        (_, Some(list)) => Some(list.iter().map(scalar_text).collect()),
        _ => None,
    };
    if expect.is_none() && lo.is_none() && hi.is_none() {
        return Err(format!(
            "rule #{} ({metric}) has no threshold (min / max / minimum_us / maximum_us / expect / expect_one_of)",
            index + 1
        ));
    }
    // V1 converts thresholds with `float(...)` even alongside `expect`.
    let min = lo.map(|v| number(v, "min", index)).transpose()?;
    let max = hi.map(|v| number(v, "max", index)).transpose()?;
    Ok(Rule {
        entity: text_field(rule.get("entity")),
        label: text_field(rule.get("label")),
        metric,
        severity,
        min,
        max,
        expect,
    })
}

/// Python's `str(x)` for a JSON scalar.
fn scalar_text(v: &JsonValue) -> String {
    match v {
        JsonValue::Str(s) => s.clone(),
        JsonValue::Bool(true) => "True".into(),
        JsonValue::Bool(false) => "False".into(),
        JsonValue::Null => "None".into(),
        other => other.to_compact_string(),
    }
}

/// `('gap_max_us')` → `('gap_max', 'us')`; anything else keeps `ns`.
fn split_unit_suffix(metric: &str) -> (&str, &'static str) {
    for u in ["us", "ms"] {
        if let Some(base) = metric.strip_suffix(&format!("_{u}")) {
            return (base, if u == "us" { "us" } else { "ms" });
        }
    }
    (metric, "ns")
}

/// `(canonical name, kind, display unit)`.
fn canonical_metric(name: &str) -> Option<(String, Kind, &'static str)> {
    if let Some(k) = metric_kind(name) {
        return Some((name.to_string(), k, "ns"));
    }
    let (base, unit) = split_unit_suffix(name);
    if let Some(k) = metric_kind(base) {
        return Some((base.to_string(), k, unit));
    }
    let with_ns = format!("{base}_ns");
    metric_kind(&with_ns).map(|k| (with_ns, k, unit))
}

fn unit_divisor(unit: &str) -> f64 {
    match unit {
        "us" => 1_000.0,
        "ms" => 1_000_000.0,
        "s" => 1_000_000_000.0,
        _ => 1.0,
    }
}

/// What a rule is evaluated against.
pub struct Subject<'a> {
    /// The `summary` object of the statistics report (V1's
    /// `_trace_summary_snapshot`).
    pub snapshot: &'a JsonValue,
    pub health: Option<HealthStatus>,
}

/// One rule's outcome (V1's result dict).
#[derive(Debug, Clone, PartialEq)]
pub struct RuleResult {
    pub metric: String,
    pub entity: String,
    pub severity: String,
    pub label: String,
    /// `pass` | `fail` | `error`.
    pub status: &'static str,
    pub value: Option<ResultValue>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResultValue {
    Number(f64),
    Text(String),
}

fn num_str(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn snapshot_number(snapshot: &JsonValue, key: &str) -> Option<f64> {
    snapshot.get(key).and_then(JsonValue::as_f64)
}

fn evaluate_rule(rule: &Rule, subject: &Subject) -> RuleResult {
    let metric = rule.metric.as_str();
    let mut out = RuleResult {
        metric: rule.metric.clone(),
        entity: rule.entity.clone(),
        severity: rule.severity.clone(),
        label: if rule.label.is_empty() {
            rule.metric.clone()
        } else {
            rule.label.clone()
        },
        status: "pass",
        value: None,
        message: String::new(),
    };
    let err = |mut o: RuleResult, m: String| {
        o.status = "error";
        o.message = m;
        o
    };

    if !rule.entity.is_empty()
        && !DERIVED_METRICS.contains(&metric)
        && canonical_metric(metric).is_none()
    {
        return err(
            out,
            format!(
                "per-entity metric '{metric}' for '{}' is not supported by verify yet",
                rule.entity
            ),
        );
    }

    // Status metric (tick_health): string equality against `expect`.
    if metric_kind(metric) == Some(Kind::Status) {
        let actual = subject
            .snapshot
            .get(metric)
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        out.value = Some(ResultValue::Text(actual.clone()));
        let want = rule.expect.clone().unwrap_or_default();
        if want.is_empty() {
            return err(
                out,
                format!("metric '{metric}' needs expect / expect_one_of"),
            );
        }
        if actual.is_empty() {
            return err(out, "insufficient data for this metric".into());
        }
        if !want.contains(&actual) {
            out.status = "fail";
            out.message = format!("'{actual}' not in {}", py_list(&want));
        }
        return out;
    }

    if metric == "trace_health" {
        let status = subject.health;
        out.value = status.map(|s| ResultValue::Text(s.token().to_string()));
        if let Some(expect) = &rule.expect {
            let want: Vec<String> = expect.iter().map(|x| x.to_lowercase()).collect();
            match status {
                None => return err(out, "trace health was not computed".into()),
                Some(s) if !want.iter().any(|w| w == s.token()) => {
                    out.status = "fail";
                    out.message = format!(
                        "structural health '{}' not in {}",
                        s.token(),
                        py_list(&want)
                    );
                }
                Some(_) => {}
            }
            return out;
        }
        let Some(s) = status else {
            return err(out, "trace health was not computed".into());
        };
        // Worst allowed rank via `max` (0 pass, 1 caution, 2 insufficient);
        // V1 defaults to 1 and truncates with `int()`.
        let limit = rule.max.map_or(1, |m| m as i64);
        if i64::from(s.rank()) > limit {
            out.status = "fail";
            out.message = format!(
                "structural health '{}' worse than the allowed rank {limit}",
                s.token()
            );
        }
        return out;
    }

    // Numeric metrics.
    let value = if metric == "migration_rate_per_s" {
        let span = snapshot_number(subject.snapshot, "span_ns").unwrap_or(0.0);
        let migs = snapshot_number(subject.snapshot, "migrations").unwrap_or(0.0);
        if span <= 0.0 {
            return err(out, "trace span is zero".into());
        }
        migs / (span / 1e9)
    } else {
        let Some((canon, kind, unit)) = canonical_metric(metric) else {
            return err(out, format!("unknown metric '{metric}'"));
        };
        let Some(raw) = snapshot_number(subject.snapshot, &canon) else {
            return err(out, "insufficient data for this metric".into());
        };
        if kind == Kind::TimeNs && unit != "ns" {
            raw / unit_divisor(unit)
        } else {
            raw
        }
    };
    out.value = Some(ResultValue::Number(value));
    if let Some(lo) = rule.min.filter(|lo| value < *lo) {
        out.status = "fail";
        out.message = format!("{} < min {}", num_str(value), num_str(lo));
    } else if let Some(hi) = rule.max.filter(|hi| value > *hi) {
        out.status = "fail";
        out.message = format!("{} > max {}", num_str(value), num_str(hi));
    }
    out
}

/// Python's list `repr` of strings: `['a', 'b']`.
fn py_list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The whole verification (V1's `run_verification` result dict).
#[derive(Debug, Clone, PartialEq)]
pub struct Verification {
    pub results: Vec<RuleResult>,
    pub passed: usize,
    pub failed: usize,
    pub errored: usize,
    pub blocking: usize,
    pub exit_code: i32,
    pub strict: bool,
}

pub fn run_verification(subject: &Subject, rules: &[Rule], strict: bool) -> Verification {
    let results: Vec<RuleResult> = rules.iter().map(|r| evaluate_rule(r, subject)).collect();
    let count = |s: &str| results.iter().filter(|r| r.status == s).count();
    let (passed, failed, errored) = (count("pass"), count("fail"), count("error"));
    let blocking = results
        .iter()
        .filter(|r| {
            r.status == "fail" && (r.severity == "error" || (strict && r.severity == "warning"))
        })
        .count();
    // Data errors (2) outrank limit failures (1), as in V1.
    let exit_code = if errored > 0 {
        EXIT_INPUT
    } else if blocking > 0 {
        EXIT_FAIL
    } else {
        EXIT_PASS
    };
    Verification {
        results,
        passed,
        failed,
        errored,
        blocking,
        exit_code,
        strict,
    }
}

impl Verification {
    /// V1's `--json` payload.
    pub fn to_json(&self) -> JsonValue {
        let s = |t: &str| JsonValue::Str(t.to_string());
        let obj = |m: Vec<(&str, JsonValue)>| {
            JsonValue::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
        };
        obj(vec![
            (
                "results",
                JsonValue::Array(
                    self.results
                        .iter()
                        .map(|r| {
                            obj(vec![
                                ("metric", s(&r.metric)),
                                ("entity", s(&r.entity)),
                                ("severity", s(&r.severity)),
                                ("label", s(&r.label)),
                                ("status", s(r.status)),
                                (
                                    "value",
                                    match &r.value {
                                        None => JsonValue::Null,
                                        Some(ResultValue::Number(n)) => JsonValue::Float(*n),
                                        Some(ResultValue::Text(t)) => s(t),
                                    },
                                ),
                                ("message", s(&r.message)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("passed", JsonValue::Int(self.passed as i64)),
            ("failed", JsonValue::Int(self.failed as i64)),
            ("errored", JsonValue::Int(self.errored as i64)),
            ("blocking", JsonValue::Int(self.blocking as i64)),
            ("exit_code", JsonValue::Int(i64::from(self.exit_code))),
            ("strict", JsonValue::Bool(self.strict)),
        ])
    }

    /// V1's text report.
    pub fn to_text(&self, title: &str) -> String {
        let mut lines = Vec::new();
        if !title.is_empty() {
            lines.push(format!("Verify: {title}"));
        }
        for r in &self.results {
            let tag = match r.status {
                "pass" => "PASS",
                "fail" => "FAIL",
                "error" => "DATA",
                _ => "?",
            };
            let val = match &r.value {
                None => "—".to_string(),
                Some(ResultValue::Text(t)) => t.clone(),
                Some(ResultValue::Number(n)) => num_str(*n),
            };
            let ent = if r.entity.is_empty() {
                String::new()
            } else {
                format!(" [{}]", r.entity)
            };
            let msg = if r.message.is_empty() {
                String::new()
            } else {
                format!("  {}", r.message)
            };
            lines.push(format!(
                "  {tag:4}  {}{ent} = {val}  ({}){msg}",
                r.label, r.severity
            ));
        }
        lines.push(format!(
            "  {} passed, {} failed, {} data error(s) → exit {}",
            self.passed, self.failed, self.errored, self.exit_code
        ));
        lines.join("\n") + "\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> JsonValue {
        JsonValue::parse(
            r#"{"span_ns":297346000,"tasks":59,"migrations":610,"load_balance_score":85.99,
                "gap_max_ns":17000,"tick_health":"good","context_switches":2897}"#,
        )
        .unwrap()
    }

    fn run(rules: &str, health: Option<HealthStatus>, strict: bool) -> Verification {
        let snap = snapshot();
        let rules = parse_rules(rules).unwrap();
        run_verification(
            &Subject {
                snapshot: &snap,
                health,
            },
            &rules,
            strict,
        )
    }

    #[test]
    fn rule_files_are_validated() {
        for (text, needle) in [
            ("nope", "not valid JSON"),
            ("[]", "must be a JSON object"),
            (
                r#"{"schema_version":2,"rules":[{"metric":"tasks","min":1}]}"#,
                "unsupported rule schema_version 2",
            ),
            (r#"{"rules":[]}"#, "no 'rules' array"),
            (r#"{"rules":[3]}"#, "rule #1 is not an object"),
            (r#"{"rules":[{"min":1}]}"#, "no 'metric'"),
            (r#"{"rules":[{"metric":"tasks"}]}"#, "has no threshold"),
            (
                r#"{"rules":[{"metric":"tasks","min":[1]}]}"#,
                "non-numeric min",
            ),
        ] {
            let e = parse_rules(text).unwrap_err();
            assert!(e.contains(needle), "{text:?}: {e}");
        }
        let ok = parse_rules(
            r#"{"rules":[{"metric":"gap_max_us","maximum_us":50,"severity":"WARNING","label":" g "}]}"#,
        )
        .unwrap();
        assert_eq!(ok[0].severity, "warning");
        assert_eq!((ok[0].label.as_str(), ok[0].max), ("g", Some(50.0)));
        // Unknown severities fall back to `error`, like V1.
        assert_eq!(
            parse_rules(r#"{"rules":[{"metric":"tasks","min":1,"severity":"loud"}]}"#).unwrap()[0]
                .severity,
            "error"
        );
    }

    #[test]
    fn numeric_rules_pass_fail_and_convert_units() {
        let r = run(
            r#"{"rules":[
                {"metric":"load_balance_score","min":70},
                {"metric":"migrations","max":500},
                {"metric":"gap_max_us","max":50},
                {"metric":"gap_max_us","max":10,"severity":"warning"},
                {"metric":"span_ns","maximum_ms":500}]}"#,
            None,
            false,
        );
        let st: Vec<_> = r.results.iter().map(|x| x.status).collect();
        // Like V1 (checked live), `maximum_ms` does not convert: the
        // threshold is compared as-is against the metric's own unit, so the
        // last rule compares 297346000 > 500.
        assert_eq!(st, ["pass", "fail", "pass", "fail", "fail"]);
        assert_eq!(r.results[1].message, "610 > max 500");
        assert_eq!(
            r.results[2].value,
            Some(ResultValue::Number(17.0)),
            "the `_us` suffix divides by 1000"
        );
        assert_eq!(r.results[3].message, "17 > max 10");
        assert_eq!(
            (r.passed, r.failed, r.blocking),
            (2, 3, 2),
            "the warning doesn't block"
        );
        assert_eq!(r.exit_code, EXIT_FAIL);
        // `--strict` makes warnings blocking too; without the error rule it
        // is the warning alone that trips it.
        let only_warning = r#"{"rules":[{"metric":"gap_max_us","max":10,"severity":"warning"}]}"#;
        assert_eq!(run(only_warning, None, false).exit_code, EXIT_PASS);
        assert_eq!(run(only_warning, None, true).exit_code, EXIT_FAIL);
    }

    #[test]
    fn status_and_derived_metrics() {
        let r = run(
            r#"{"rules":[
                {"metric":"tick_health","expect_one_of":["good","warning"]},
                {"metric":"tick_health","expect":"bad"},
                {"metric":"trace_health","expect_one_of":["pass","caution"]},
                {"metric":"trace_health","max":0},
                {"metric":"migration_rate_per_s","max":100000}]}"#,
            Some(HealthStatus::Caution),
            false,
        );
        let st: Vec<_> = r.results.iter().map(|x| x.status).collect();
        assert_eq!(st, ["pass", "fail", "pass", "fail", "pass"]);
        assert_eq!(r.results[1].message, "'good' not in ['bad']");
        assert_eq!(
            r.results[3].message,
            "structural health 'caution' worse than the allowed rank 0"
        );
        // 610 migrations over 0.297 s ≈ 2051/s.
        let Some(ResultValue::Number(rate)) = r.results[4].value else {
            panic!()
        };
        assert!((rate - 610.0 / 0.297346).abs() < 1e-6);
    }

    #[test]
    fn data_problems_exit_2_and_outrank_failures() {
        let r = run(
            r#"{"rules":[
                {"metric":"nonsense","max":1},
                {"metric":"tasks","max":1},
                {"metric":"tasks","max":1,"entity":"Runner"},
                {"metric":"cpu_pct","min":1,"entity":"Runner"},
                {"metric":"trace_health","expect":"pass"}]}"#,
            None,
            false,
        );
        assert_eq!(r.results[0].message, "unknown metric 'nonsense'");
        assert_eq!(r.results[1].status, "fail");
        assert_eq!(
            r.results[2].status, "fail",
            "an entity on a supported metric is just checked trace-wide"
        );
        assert_eq!(
            r.results[3].message,
            "per-entity metric 'cpu_pct' for 'Runner' is not supported by verify yet"
        );
        assert_eq!(r.results[4].message, "trace health was not computed");
        assert_eq!(
            r.exit_code, EXIT_INPUT,
            "data errors win over limit failures"
        );
    }

    #[test]
    fn reports_read_like_v1() {
        let r = run(
            r#"{"rules":[{"metric":"migrations","max":500,"label":"Migrations"}]}"#,
            None,
            false,
        );
        assert_eq!(
            r.to_text("t.btf"),
            "Verify: t.btf\n  FAIL  Migrations = 610  (error)  610 > max 500\n  0 passed, 1 failed, 0 data error(s) → exit 1\n"
        );
        let j = r.to_json().to_pretty_string();
        assert!(
            j.contains("\"exit_code\": 1") && j.contains("\"value\": 610.0"),
            "{j}"
        );
        assert!(supported_metrics().contains(&"trace_health"));
        assert_eq!(supported_metrics().len(), 16);
    }
}
