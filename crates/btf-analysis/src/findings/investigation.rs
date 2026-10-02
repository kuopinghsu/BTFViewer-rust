//! Investigation Findings — the canonical, ranked view of [`Finding`]s that
//! reports and AI consume. Port of V1's `investigation_findings.py`
//! (`RULE_CATALOG`, `normalize_investigation_finding`,
//! `parse_measured_values`, `_rank_score`, `build_investigation_findings`,
//! `investigation_finding_export`).
//!
//! V1's pipeline is normalise → dedupe → rank. Dedupe collapses findings
//! that share a `rule_id` (plus intersecting entities and overlapping
//! ranges); [`super::analysis_findings`] emits each `rule_id` at most once,
//! so that step can never merge anything here and is not ported.

use super::{Finding, MeasuredNumber, MeasuredValue, Severity};

/// One entry of V1's `RULE_CATALOG` — the stable rule interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleSpec {
    pub rule_id: &'static str,
    pub category: &'static str,
    pub observation_kind: &'static str,
    pub comparison_basis: &'static str,
    pub metric: &'static str,
}

const fn spec(
    rule_id: &'static str,
    category: &'static str,
    observation_kind: &'static str,
    comparison_basis: &'static str,
    metric: &'static str,
) -> RuleSpec {
    RuleSpec {
        rule_id,
        category,
        observation_kind,
        comparison_basis,
        metric,
    }
}

/// Port of `RULE_CATALOG` (V1's per-rule default severity is omitted: the
/// normalised finding always keeps the severity the rule actually emitted).
pub const RULE_CATALOG: &[RuleSpec] = &[
    spec(
        "load_imbalance",
        "load",
        "load_spike",
        "Gini of per-core utilization vs even distribution",
        "Core Utilization (excl. IDLE/TICK)",
    ),
    spec(
        "load_balance_ok",
        "load",
        "load_spike",
        "Gini of per-core utilization vs even distribution",
        "Core Utilization (excl. IDLE/TICK)",
    ),
    spec(
        "load_balance_moderate",
        "load",
        "load_spike",
        "Gini of per-core utilization vs even distribution",
        "Core Utilization (excl. IDLE/TICK)",
    ),
    spec(
        "top_cpu",
        "execution",
        "execution_time_high",
        "share of active CPU time in scope",
        "Top Tasks by CPU (excl. IDLE/TICK)",
    ),
    spec(
        "exec_max",
        "execution",
        "execution_time_high",
        "observed slice maxima (not proven WCET)",
        "Execution Time Per Slice",
    ),
    spec(
        "wcet_anomaly",
        "execution",
        "execution_time_high",
        "slice Max vs the entity's own average",
        "Execution Time Per Slice",
    ),
    spec(
        "exec_p95_exceeded",
        "execution",
        "execution_time_high",
        "slice duration vs the entity's p95",
        "Execution Time Per Slice",
    ),
    spec(
        "blocking",
        "blocking",
        "latency_outlier",
        "off-CPU gap count and Max vs peers",
        "Off-CPU Time (Blocking Time)",
    ),
    spec(
        "wakeup_latency_outlier",
        "dispatch",
        "latency_outlier",
        "ready-to-run delay vs the entity's p95",
        "Dispatch / Scheduling Latency",
    ),
    spec(
        "priority_inversion",
        "blocking",
        "latency_outlier",
        "L/M/H priority pattern around a held mutex",
        "Priority Inheritance",
    ),
    spec(
        "thrashing",
        "migration",
        "migration_frequent",
        "migration rate / dwell / ping-pong vs heuristic thresholds",
        "Core Migrations",
    ),
    spec(
        "hot_pairs",
        "migration",
        "migration_frequent",
        "directed core-pair traffic and lock-bounce share",
        "Core-Pair Migration Summary",
    ),
    spec(
        "migration_burst_anomaly",
        "migration",
        "load_spike",
        "migration rate in a window vs the trace mean",
        "Core Migrations",
    ),
    spec(
        "period_instability",
        "jitter",
        "period_instability",
        "inter-arrival CV and missed/extra activations vs nominal period",
        "Period / Jitter",
    ),
    spec(
        "deadlines",
        "deadline",
        "execution_time_high",
        "measured slice / CPU budget vs the configured limit",
        "Deadlines / CPU budget",
    ),
    spec(
        "tick_health",
        "health",
        "period_instability",
        "TICK interval CV and large gaps vs the nominal period",
        "Trace Health (TICK)",
    ),
    spec(
        "missed_ticks",
        "health",
        "long_gap",
        "large TICK gaps vs the nominal period",
        "Trace Health (TICK)",
    ),
    spec(
        "long_gap",
        "general",
        "long_gap",
        "longest unscheduled interval vs the analysed span",
        "Scheduling Load Over Time",
    ),
    spec(
        "sync_bounce",
        "sync",
        "migration_frequent",
        "sync-object core bounces vs zero",
        "Mutex / Semaphore",
    ),
    spec(
        "sync_issues",
        "sync",
        "missing_evidence",
        "unpaired take/give STI events vs zero",
        "Mutex / Semaphore",
    ),
    spec(
        "baseline_regression",
        "general",
        "regression",
        "current metric vs the saved baseline value",
        "Trace Compare",
    ),
    spec(
        "missing_evidence",
        "general",
        "missing_evidence",
        "event types required by the metric vs what the trace contains",
        "Trace Health Check",
    ),
    spec(
        "none",
        "general",
        "missing_evidence",
        "no rule produced a finding in scope",
        "Analysis Findings",
    ),
];

pub fn rule_spec(rule_id: &str) -> Option<&'static RuleSpec> {
    RULE_CATALOG.iter().find(|s| s.rule_id == rule_id.trim())
}

/// A normalised, ranked finding — the fields of V1's
/// `investigation_finding_export`. `status` is always `"new"` (no triage
/// state exists yet) and `evidence_refs`/`affected_range` are always empty
/// (no rule attaches timed evidence yet).
#[derive(Debug, Clone, PartialEq)]
pub struct InvestigationFinding {
    pub id: String,
    pub rule_id: String,
    pub severity: Severity,
    pub status: &'static str,
    pub observation: String,
    pub category: String,
    pub comparison_basis: String,
    pub entities: Vec<String>,
    pub measured_values: Vec<MeasuredValue>,
    pub limitations: Vec<String>,
    pub rank_score: f64,
}

/// Port of `build_investigation_findings(findings)` + export: normalise
/// every finding, then sort by rank score descending, id ascending.
pub fn build_investigation_findings(findings: &[Finding]) -> Vec<InvestigationFinding> {
    let mut out: Vec<InvestigationFinding> = findings.iter().map(normalize).collect();
    out.sort_by(|a, b| {
        b.rank_score
            .total_cmp(&a.rank_score)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn normalize(f: &Finding) -> InvestigationFinding {
    let spec = rule_spec(f.rule_id);
    let measured_values = if f.measured_values.is_empty() {
        parse_measured_values(&f.observation)
    } else {
        f.measured_values.clone()
    };
    let limitations = if f.limitations.is_empty() {
        limitations_from_confidence(&f.confidence)
    } else {
        f.limitations.clone()
    };
    let rank_score = rank_score(f.severity, &measured_values);
    InvestigationFinding {
        id: f.rule_id.to_string(),
        rule_id: if f.rule_id.is_empty() {
            "general".to_string()
        } else {
            f.rule_id.to_string()
        },
        severity: f.severity,
        status: "new",
        observation: f.observation.trim().to_string(),
        category: spec.map_or("general", |s| s.category).to_string(),
        comparison_basis: if f.comparison_basis.is_empty() {
            spec.map_or("", |s| s.comparison_basis).to_string()
        } else {
            f.comparison_basis.clone()
        },
        entities: core_entities(&format!("{} {}", f.title, f.observation)),
        measured_values,
        limitations,
        rank_score,
    }
}

/// Port of `_limitations` with no explicit list: a Low/Medium,
/// heuristic, or estimated confidence becomes a `"Confidence: …"` caveat.
fn limitations_from_confidence(confidence: &str) -> Vec<String> {
    let conf = confidence.trim();
    let low = conf.to_lowercase();
    if low.starts_with("low")
        || low.starts_with("medium")
        || low.contains("heuristic")
        || low.contains("estimate")
    {
        vec![format!("Confidence: {conf}")]
    } else {
        Vec::new()
    }
}

fn severity_weight(s: Severity) -> f64 {
    match s {
        Severity::Error => 1.0,
        Severity::Warning => 0.66,
        Severity::Info => 0.33,
    }
}

fn magnitude_base(s: Severity) -> f64 {
    match s {
        Severity::Error => 0.85,
        Severity::Warning => 0.55,
        Severity::Info => 0.25,
    }
}

fn number(v: MeasuredNumber) -> f64 {
    match v {
        MeasuredNumber::Int(i) => i as f64,
        MeasuredNumber::Float(f) => f,
    }
}

/// Port of `_rank_score` for a finding with no evidence refs and no
/// affected range (duration term 0, evidence quality `"estimated"` = 0.3).
fn rank_score(severity: Severity, measured: &[MeasuredValue]) -> f64 {
    let base = magnitude_base(severity);
    let mut magnitude = base;
    for mv in measured {
        let name = mv.name.to_lowercase();
        if matches!(
            name.as_str(),
            "ratio" | "excess" | "ratio_over_avg" | "over"
        ) {
            magnitude = (number(mv.value) / 10.0).clamp(0.0, 1.0);
            break;
        }
        if let Some(t) = mv.threshold.filter(|&t| t != 0.0) {
            let r = (number(mv.value) / t).abs();
            magnitude = (0.5 * base).max((r - 1.0).min(1.0));
            break;
        }
    }
    let score = 0.50 * severity_weight(severity) + 0.25 * magnitude + 0.15 * 0.0 + 0.10 * 0.3;
    super::py_round(score, 6)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Port of `_entities`' fallback: `\bCore[_ ]?\d+\b` (case-insensitive)
/// over title + text, spaces normalised to `_`, first-seen order.
fn core_entities(blob: &str) -> Vec<String> {
    let chars: Vec<char> = blob.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut p = 0;
    while p + 4 <= chars.len() {
        let boundary = p == 0 || !is_word(chars[p - 1]);
        let word: String = chars[p..p + 4].iter().collect();
        if boundary && word.eq_ignore_ascii_case("core") {
            let mut q = p + 4;
            if q < chars.len() && (chars[q] == '_' || chars[q] == ' ') {
                q += 1;
            }
            let d0 = q;
            while q < chars.len() && chars[q].is_ascii_digit() {
                q += 1;
            }
            let matched_end = if q > d0 && (q == chars.len() || !is_word(chars[q])) {
                Some(q)
            } else {
                None
            };
            if let Some(end) = matched_end {
                let tok: String = chars[p..end].iter().collect::<String>().replace(' ', "_");
                if !out.contains(&tok) {
                    out.push(tok);
                }
                p = end;
                continue;
            }
        }
        p += 1;
    }
    out
}

const MEASURE_NAMES: [&str; 20] = [
    "Max", "Min", "Avg", "Mean", "Median", "CV", "G", "σ", "n", "p50", "p95", "p99", "Count",
    "Migr", "Rate", "Score", "Dwell", "Ping", "missed", "Gap",
];
const UNITS: [&str; 7] = ["%", "ns", "µs", "us", "μs", "ms", "s"];

fn starts_with_at(chars: &[char], p: usize, lit: &str) -> bool {
    let lit: Vec<char> = lit.chars().collect();
    p + lit.len() <= chars.len() && chars[p..p + lit.len()] == lit[..]
}

/// `-?\d+(?:\.\d+)?` at `p` → (end, text).
fn match_number(chars: &[char], p: usize) -> Option<(usize, String)> {
    let mut q = p;
    if q < chars.len() && chars[q] == '-' {
        q += 1;
    }
    let d0 = q;
    while q < chars.len() && chars[q].is_ascii_digit() {
        q += 1;
    }
    if q == d0 {
        return None;
    }
    if q + 1 < chars.len() && chars[q] == '.' && chars[q + 1].is_ascii_digit() {
        q += 1;
        while q < chars.len() && chars[q].is_ascii_digit() {
            q += 1;
        }
    }
    Some((q, chars[p..q].iter().collect()))
}

/// `\s*(unit)?` at `p` → (end, unit).
fn match_unit(chars: &[char], p: usize) -> (usize, String) {
    let mut q = p;
    while q < chars.len() && chars[q].is_whitespace() {
        q += 1;
    }
    for u in UNITS {
        if starts_with_at(chars, q, u) {
            return (q + u.chars().count(), u.to_string());
        }
    }
    (q, String::new())
}

/// Alternative 1 of `_MEASURE_RE`: `name\s*[=:]\s*number\s*unit?`, where
/// name is `[A-Za-zµσ][\w./%-]{0,23}`. The name class excludes whitespace,
/// `=` and `:`, so only the greedy name length can ever be followed by the
/// separator — no backtracking over the name is needed.
fn match_key_value(chars: &[char], p: usize) -> Option<(usize, String, String, String)> {
    let c = chars[p];
    if !(c.is_ascii_alphabetic() || c == 'µ' || c == 'σ') {
        return None;
    }
    let mut q = p + 1;
    while q < chars.len() && q - p <= 23 && (is_word(chars[q]) || "./%-".contains(chars[q])) {
        q += 1;
    }
    let name: String = chars[p..q].iter().collect();
    while q < chars.len() && chars[q].is_whitespace() {
        q += 1;
    }
    if q >= chars.len() || (chars[q] != '=' && chars[q] != ':') {
        return None;
    }
    q += 1;
    while q < chars.len() && chars[q].is_whitespace() {
        q += 1;
    }
    let (q, value) = match_number(chars, q)?;
    let (q, unit) = match_unit(chars, q);
    Some((q, name, value, unit))
}

/// Alternative 2: `\b(Max|Min|…)\s+number\s*unit?`.
fn match_label_value(chars: &[char], p: usize) -> Option<(usize, String, String, String)> {
    let boundary = (p == 0 || !is_word(chars[p - 1])) != !is_word(chars[p]);
    if !boundary {
        return None;
    }
    for name in MEASURE_NAMES {
        if !starts_with_at(chars, p, name) {
            continue;
        }
        let mut q = p + name.chars().count();
        let s0 = q;
        while q < chars.len() && chars[q].is_whitespace() {
            q += 1;
        }
        if q == s0 {
            continue;
        }
        if let Some((q, value)) = match_number(chars, q) {
            let (q, unit) = match_unit(chars, q);
            return Some((q, name.to_string(), value, unit));
        }
    }
    None
}

/// Port of `parse_measured_values`: a best-effort, deterministic
/// `{name, value, unit}` list scanned out of a finding's text — at most 8
/// entries, deduplicated on `(name.lower(), value, unit)`.
///
/// V1 scans `evidence_text + " " + text`; every rule's `evidence_text` is
/// a verbatim piece of `text` with no measurable token before it, so
/// scanning `text` alone yields the identical list.
pub fn parse_measured_values(text: &str) -> Vec<MeasuredValue> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<MeasuredValue> = Vec::new();
    let mut seen: Vec<(String, f64, String)> = Vec::new();
    let mut p = 0;
    while p < chars.len() {
        let Some((end, name, raw, unit)) =
            match_key_value(&chars, p).or_else(|| match_label_value(&chars, p))
        else {
            p += 1;
            continue;
        };
        p = end.max(p + 1);
        let name = name.trim_matches(|c| " .:=-".contains(c)).to_string();
        let name = if name.is_empty() {
            "value".to_string()
        } else {
            name
        };
        let unit = match unit.as_str() {
            "us" | "μs" => "µs".to_string(),
            _ => unit,
        };
        let Ok(value) = raw.parse::<f64>() else {
            continue;
        };
        let key = (name.to_lowercase(), value, unit.clone());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let value = if value.fract() == 0.0 && value.abs() < 9.0e15 {
            MeasuredNumber::Int(value as i64)
        } else {
            MeasuredNumber::Float(value)
        };
        out.push(MeasuredValue::new(&name, value, &unit));
        if out.len() >= 8 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(name: &str, value: MeasuredNumber, unit: &str) -> MeasuredValue {
        MeasuredValue::new(name, value, unit)
    }

    #[test]
    fn parses_key_value_and_label_forms_with_units() {
        use MeasuredNumber::{Float, Int};
        assert_eq!(
            parse_measured_values("Load Balance Score 86% (σ=15.2%, G=0.140) — ok"),
            vec![
                mv("Score", Int(86), "%"),
                mv("σ", Float(15.2), "%"),
                mv("G", Float(0.14), ""),
            ]
        );
        assert_eq!(
            parse_measured_values("X (Max/Avg=6.7×, n=113)."),
            vec![mv("Max/Avg", Float(6.7), ""), mv("n", Int(113), "")]
        );
        assert_eq!(
            parse_measured_values("A (Max 1.406 ms), B (Dwell=87 us)"),
            vec![mv("Max", Float(1.406), "ms"), mv("Dwell", Int(87), "µs")]
        );
    }

    #[test]
    fn dedupes_and_caps_at_eight() {
        let text = (0..12)
            .map(|i| format!("n={i}, n=0"))
            .collect::<Vec<_>>()
            .join("; ");
        let got = parse_measured_values(&text);
        assert_eq!(got.len(), 8);
        assert_eq!(got[0].value, MeasuredNumber::Int(0));
        assert_eq!(got[1].value, MeasuredNumber::Int(1));
    }

    #[test]
    fn core_entities_need_digits_and_word_boundaries() {
        assert_eq!(
            core_entities("Core_0→Core_1 (Count=5); core 2; Core Migrations; xCore_3; Core_4a"),
            vec!["Core_0", "Core_1", "core_2"]
        );
    }

    #[test]
    fn rank_score_matches_v1s_severity_bands_and_threshold_magnitude() {
        assert_eq!(rank_score(Severity::Warning, &[]), 0.4975);
        assert_eq!(rank_score(Severity::Info, &[]), 0.2575);
        let sigma = MeasuredValue {
            threshold: Some(30.0),
            ..mv("σ", MeasuredNumber::Float(45.0), "%")
        };
        // magnitude = max(0.5 * 0.55, min(1, 1.5 - 1)) = 0.5
        assert_eq!(rank_score(Severity::Warning, &[sigma]), 0.485);
    }
}
