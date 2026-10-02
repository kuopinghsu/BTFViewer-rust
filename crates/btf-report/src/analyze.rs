//! CI regression baseline and gate used by `btfviewer analyze`.
//! Behavioral reference: `ai_investigation.py`'s
//! `snapshot_from_summary`, `evaluate_regression`, and
//! `format_regression_report`.

use crate::json::JsonValue;

const METRICS: [&str; 10] = [
    "span_ns",
    "tasks",
    "segments",
    "migrations",
    "migrated_tasks",
    "load_balance_score",
    "load_balance_sigma",
    "missed_ticks",
    "tick_health",
    "context_switches",
];

/// Build the version-1 baseline document from a trace summary.
pub fn snapshot_from_summary(summary: &JsonValue, name: &str) -> JsonValue {
    let metrics = METRICS
        .iter()
        .map(|key| {
            (
                (*key).to_string(),
                summary.get(key).cloned().unwrap_or(JsonValue::Null),
            )
        })
        .collect();
    JsonValue::Object(vec![
        ("version".into(), JsonValue::Int(1)),
        ("name".into(), JsonValue::Str(name.into())),
        ("metrics".into(), JsonValue::Object(metrics)),
    ])
}

/// Parse and validate a baseline JSON document.
pub fn load_baseline(text: &str) -> Result<JsonValue, String> {
    let value = JsonValue::parse(text).map_err(|e| e.to_string())?;
    if !matches!(value.get("metrics"), Some(JsonValue::Object(_))) {
        return Err("baseline JSON must contain a metrics object".into());
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    Skip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub label: &'static str,
    pub status: Status,
    pub detail: String,
    pub candidate: Option<JsonValue>,
    pub baseline: Option<JsonValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegressionResult {
    pub failed: bool,
    pub checks: Vec<Check>,
}

#[derive(Clone, Copy)]
enum WorseWhen {
    IncreasePct,
    DecreaseAbs,
    IncreaseAbs,
}

#[derive(Clone, Copy)]
struct Rule {
    label: &'static str,
    metric: &'static str,
    mode: WorseWhen,
    threshold: f64,
}

const RULES: [Rule; 4] = [
    Rule {
        label: "Migrations (total)",
        metric: "migrations",
        mode: WorseWhen::IncreasePct,
        threshold: 20.0,
    },
    Rule {
        label: "Load Balance Score",
        metric: "load_balance_score",
        mode: WorseWhen::DecreaseAbs,
        threshold: 10.0,
    },
    Rule {
        label: "Missed ticks (est.)",
        metric: "missed_ticks",
        mode: WorseWhen::IncreaseAbs,
        threshold: 1.0,
    },
    Rule {
        label: "Migrated tasks",
        metric: "migrated_tasks",
        mode: WorseWhen::IncreasePct,
        threshold: 25.0,
    },
];

fn metrics(snapshot: &JsonValue) -> &JsonValue {
    snapshot.get("metrics").unwrap_or(snapshot)
}

fn threshold(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        v.to_string()
    }
}

/// Apply V1's four default regression rules.
pub fn evaluate_regression(candidate: &JsonValue, baseline: &JsonValue) -> RegressionResult {
    let cand = metrics(candidate);
    let base = metrics(baseline);
    let mut failed = false;
    let checks = RULES
        .iter()
        .map(|rule| {
            let a = cand.get(rule.metric).cloned();
            let b = base.get(rule.metric).cloned();
            let (status, detail) = match (
                a.as_ref().and_then(JsonValue::as_f64),
                b.as_ref().and_then(JsonValue::as_f64),
            ) {
                (Some(av), Some(bv)) => {
                    let thr = rule.threshold;
                    match rule.mode {
                        WorseWhen::IncreasePct => {
                            let delta = if bv == 0.0 {
                                if av > 0.0 {
                                    100.0
                                } else {
                                    0.0
                                }
                            } else {
                                100.0 * (av - bv) / bv.abs()
                            };
                            if delta >= thr {
                                (
                                    Status::Fail,
                                    format!("+{delta:.1}% (threshold {}%)", threshold(thr)),
                                )
                            } else {
                                (
                                    Status::Pass,
                                    format!("{delta:+.1}% (threshold {}%)", threshold(thr)),
                                )
                            }
                        }
                        WorseWhen::DecreaseAbs => {
                            let delta = bv - av;
                            if delta >= thr {
                                (
                                    Status::Fail,
                                    format!("dropped {delta:.1} (threshold {})", threshold(thr)),
                                )
                            } else {
                                (
                                    Status::Pass,
                                    format!(
                                        "Δ score {:+.1} (threshold −{})",
                                        av - bv,
                                        threshold(thr)
                                    ),
                                )
                            }
                        }
                        WorseWhen::IncreaseAbs => {
                            let delta = av - bv;
                            if delta >= thr {
                                (
                                    Status::Fail,
                                    format!("+{delta:.1} (threshold {})", threshold(thr)),
                                )
                            } else {
                                (
                                    Status::Pass,
                                    format!("{delta:+.1} (threshold {})", threshold(thr)),
                                )
                            }
                        }
                    }
                }
                _ => (Status::Skip, "missing metric".into()),
            };
            failed |= status == Status::Fail;
            Check {
                label: rule.label,
                status,
                detail,
                candidate: a,
                baseline: b,
            }
        })
        .collect();
    RegressionResult { failed, checks }
}

fn value(value: &Option<JsonValue>) -> String {
    value
        .as_ref()
        .map_or_else(|| "None".into(), JsonValue::to_compact_string)
}

/// V1-compatible human-readable CI report (`A` candidate, `B` baseline).
pub fn format_regression_report(result: &RegressionResult, title: &str) -> String {
    let mut lines = vec![
        format!("BTF AI / CI Analysis — {title}"),
        String::new(),
        if result.failed {
            "❌ REGRESSION DETECTED".into()
        } else {
            "✅ No regression vs baseline".into()
        },
        String::new(),
    ];
    for check in &result.checks {
        let mark = match check.status {
            Status::Pass => "✓",
            Status::Fail => "✗",
            Status::Skip => "·",
        };
        lines.push(format!(
            "{mark} {}: {} (A={}, B={})",
            check.label,
            check.detail,
            value(&check.candidate),
            value(&check.baseline)
        ));
    }
    lines.push(String::new());
    lines.push(format!(
        "CI status: {}",
        if result.failed { "FAILED" } else { "PASSED" }
    ));
    format!("{}\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(migrations: i64, balance: f64, missed: i64, tasks: i64) -> JsonValue {
        JsonValue::Object(vec![(
            "metrics".into(),
            JsonValue::Object(vec![
                ("migrations".into(), JsonValue::Int(migrations)),
                ("load_balance_score".into(), JsonValue::Float(balance)),
                ("missed_ticks".into(), JsonValue::Int(missed)),
                ("migrated_tasks".into(), JsonValue::Int(tasks)),
            ]),
        )])
    }

    #[test]
    fn default_rules_match_v1s_thresholds_and_report_shape() {
        let result = evaluate_regression(&snap(120, 79.0, 1, 12), &snap(100, 90.0, 0, 10));
        assert!(result.failed);
        assert_eq!(
            result.checks.iter().map(|c| c.status).collect::<Vec<_>>(),
            [Status::Fail, Status::Fail, Status::Fail, Status::Pass]
        );
        let report = format_regression_report(&result, "candidate vs baseline");
        assert!(report.contains("+20.0% (threshold 20%)"));
        assert!(report.contains("dropped 11.0 (threshold 10)"));
        assert!(report.ends_with("CI status: FAILED\n"));
    }

    #[test]
    fn baseline_requires_a_metrics_object() {
        assert!(load_baseline("{}").unwrap_err().contains("metrics object"));
        assert!(load_baseline("{\"metrics\":{}}").is_ok());
    }
}
