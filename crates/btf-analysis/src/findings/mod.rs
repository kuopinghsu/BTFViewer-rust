//! Findings and Evidence.
//!
//! Port of V1's "Analysis Findings" rule engine (`stats.py`'s
//! `_build_workflow_analysis_findings`, `_finding`, `_load_balance_metrics`;
//! the shared `enrich_findings_with_ids`/anomaly helpers this feeds into
//! also live in `ai_investigation.py` — findings are genuinely cross-cutting
//! infrastructure in V1, not just a Statistics-report concern, matching
//! this crate's own charter: *"Evidence IDs must survive Statistics →
//! Timeline → Investigation → AI → Report and session restore."*
//!
//! Every rule from V1's `_build_workflow_analysis_findings` (plus
//! `append_wcet_anomaly_finding`, cross-cutting infrastructure V1 itself
//! keeps in `ai_investigation.py`) is ported: load balance, top CPU
//! consumers, execution-time maxima, blocking/off-CPU candidates, priority
//! inversion, migration thrashing, hot core pairs, deadline/CPU budget
//! breaches, tick health, sync bounces/issues, migration-burst anomaly,
//! and the WCET Max/Avg spike anomaly — assembled by [`analysis_findings`],
//! which also reproduces V1's own `NO_FINDINGS_UNDER_RULES` fallback
//! exactly (see that function's own doc comment for the one subtlety:
//! `wcet_anomaly` is appended *after* the fallback decision, not before,
//! matching V1's own two-function split). See `PROGRESS.md` for the full
//! rule inventory and per-rule design notes.
//!
//! Schema note: kept deliberately leaner than this module's own original
//! stub sketch in two ways, both documented here rather than silently
//! diverging: `rule_id: &'static str` does double duty as the stable
//! identity the sketch's separate mutable `id: FindingId` would have
//! held — V1's own `fid` strings (`"load_imbalance"`, `"priority_inversion"`,
//! …) are already stable, unique-per-call-site, and human-readable, so
//! there's no real "assign a fresh id, dedupe on collision" step to port
//! for any rule in this batch (V1's own `enrich_findings_with_ids` only
//! *does* anything when a caller omits `fid` or reuses one, which none of
//! these rules do). `observation` is exactly V1's `text` field (the
//! message a report shows); V1's separate `impact`/`inspect`/`confidence`/
//! `comparison_basis` free-text fields stay separate here too, so report
//! and JSON output can reproduce V1's `text` byte-for-byte. V1's
//! `evidence_text` is not carried — it is always a verbatim substring of
//! `text`.

use btf_core::format::task_name::{is_idle_task_name, parse_task_name, task_display_name};
use btf_core::format::time::{format_time, time_label_sort_key};
use btf_core::numeric::PySum;
use btf_core::parser::migrations::segments_by_merge_key;
use btf_core::trace::Trace;

pub mod investigation;

use crate::scheduling::{
    core_pair_rows, core_utilization, priority_stats_rows, task_migration_rows, TaskMigrationRow,
};
use crate::synchronization::sync_object_stats_rows;
use crate::timing::{
    blocking_rows, exec_slice_rows, execution_samples_ns, tick_health_report,
    DeadlineBudgetAnalysis, TickHealth,
};
use crate::{core_util_stddev, gini_coefficient, EvidenceQuality};

/// Port of the `severity` field's three string values (`"info"` /
/// `"warning"` / `"error"`), kept as a real enum rather than a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Which area of the trace a finding is about — not part of any single
/// V1 tuple field, but implied by which rule produced it (V1 groups
/// findings visually by the same areas: core balance, priority,
/// synchronization, deadlines). Extend this enum as later rule batches
/// land rather than reusing an existing variant for an unrelated rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingCategory {
    CoreBalance,
    Priority,
    Synchronization,
    Deadline,
    TickHealth,
    Migration,
    Cpu,
    /// Cross-cutting or rule-set-level findings that aren't about one
    /// specific area — currently only [`analysis_findings`]'s own
    /// `NO_FINDINGS_UNDER_RULES` fallback.
    General,
}

/// A stable pointer to the trace moment that supports a finding. Not
/// used by any rule in this batch (none of V1's own corresponding rules
/// pass a structured `evidence=` list either — they only set the looser
/// `evidence_text` string, a substring of [`Finding::observation`]) —
/// kept in the schema now, empty until a later batch's rule needs it, so
/// the type doesn't need to change shape again later.
#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceRef {
    pub label: String,
    pub time_ns: i64,
}

/// One interpretive finding. Port of `_finding`'s dict shape, adapted per
/// this module's own doc comment (`rule_id` doubles as stable identity;
/// `observation` is V1's `text`).
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub rule_id: &'static str,
    pub severity: Severity,
    pub category: FindingCategory,
    pub title: String,
    pub observation: String,
    /// V1's `impact` — why the observation matters; `""` when unset.
    pub impact: String,
    /// V1's `inspect` — the Statistics section to open next; `""` when unset.
    pub inspect: String,
    /// V1's `confidence` (e.g. `"High — measured CPU share"`); `""` when unset.
    pub confidence: String,
    /// V1's `comparison_basis` — what the value was compared against.
    pub comparison_basis: String,
    /// V1's structured `measured_values=` list — set by only the two rules
    /// V1 itself attaches one to (`load_imbalance`, `tick_health`); every
    /// other rule leaves it empty and consumers fall back to parsing
    /// `observation` (see [`investigation::parse_measured_values`]).
    pub measured_values: Vec<MeasuredValue>,
    pub evidence_refs: Vec<EvidenceRef>,
    pub limitations: Vec<String>,
    /// Native-time-unit `(start, stop)`, when a finding is about a
    /// specific sub-range rather than the whole trace. `None` for every
    /// rule in this batch — V1's own corresponding rules are all
    /// whole-trace summaries, and a canonical scope/filter type doesn't
    /// exist yet in this crate to give this a real `AnalysisScope`/
    /// `TimeRange` type.
    pub affected_range: Option<(i64, i64)>,
    pub quality: EvidenceQuality,
}

/// A number as V1 stores it in a measured value: Python keeps `int` and
/// `float` distinct, and the report JSON shows the difference (`444` vs
/// `9.135`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasuredNumber {
    Int(i64),
    Float(f64),
}

/// One `{name, value, unit, sample_count?, threshold?}` entry — port of
/// V1's `measured_values` dicts.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredValue {
    pub name: String,
    pub value: MeasuredNumber,
    pub unit: String,
    pub sample_count: Option<i64>,
    pub threshold: Option<f64>,
}

impl MeasuredValue {
    fn new(name: &str, value: MeasuredNumber, unit: &str) -> Self {
        MeasuredValue {
            name: name.to_string(),
            value,
            unit: unit.to_string(),
            sample_count: None,
            threshold: None,
        }
    }
}

/// Port of Python's `round(x, ndigits)` for display-sized values: format to
/// `ndigits` decimals (exact, ties-to-even on the binary value — the same
/// rule CPython's `round` applies) and parse back.
pub(crate) fn py_round(x: f64, ndigits: usize) -> f64 {
    format!("{x:.ndigits$}").parse().unwrap_or(x)
}

/// How many affected task/item names a finding's own message text names
/// by hand before falling back to "and N more" — a presentation choice
/// baked into the message string itself, not a completeness limit on the
/// underlying rows a rule inspects (contrast with `PREEMPTION_CHAIN_MAX_ROWS`
/// and friends, which this crate deliberately does *not* port into a
/// metric's own returned row count). Port of `_WF_FINDING_CAP`.
const WF_FINDING_CAP: usize = 5;

const WF_LOAD_SIGMA_WARN: f64 = 30.0;
const WF_LOAD_SCORE_WARN: f64 = 70.0;
const WF_LOAD_SCORE_OK: f64 = 85.0;

/// `{score, gini, stddev}` for at least two cores with nonzero total
/// utilization, or `None` otherwise. Port of `_load_balance_metrics`
/// (its `zone`/`amber`/`red` fields are a presentation-layer bucketing
/// of the same `score`/`stddev` values [`load_balance_finding`] already
/// re-derives for itself, so they aren't repeated here).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadBalanceMetrics {
    pub score: f64,
    pub gini: f64,
    pub stddev: f64,
}

pub fn load_balance_metrics(pcts: &[f64]) -> Option<LoadBalanceMetrics> {
    if pcts.len() < 2 {
        return None;
    }
    if pcts.iter().py_sum() <= 0.0 {
        return None;
    }
    let gini = gini_coefficient(pcts);
    let stddev = core_util_stddev(pcts);
    let score = (100.0 * (1.0 - gini)).max(0.0);
    Some(LoadBalanceMetrics {
        score,
        gini,
        stddev,
    })
}

/// Core-utilization balance: a warning when the load is meaningfully
/// uneven, otherwise an informational note on how balanced it looks.
/// `None` when there are fewer than two cores with nonzero utilization
/// (matches [`load_balance_metrics`] returning `None`). Port of the
/// "Load balance" section of `_build_workflow_analysis_findings`.
/// `EvidenceQuality::Derived` — arithmetic (Gini/stddev) over already-
/// measured per-core utilization.
pub fn load_balance_finding(trace: &Trace) -> Option<Finding> {
    let pcts: Vec<f64> = core_utilization(trace).iter().map(|r| r.pct).collect();
    let lb = load_balance_metrics(&pcts)?;
    let metrics_text = format!(
        "Load Balance Score {:.0}% (σ={:.1}%, G={:.3})",
        lb.score, lb.stddev, lb.gini
    );

    let lb_confidence = "High — derived from measured core utilization";
    let lb_inspect = "Core Utilization (excl. IDLE/TICK)";
    let (rule_id, severity, title, observation, impact, basis, measured_values) = if lb.score
        < WF_LOAD_SCORE_WARN
        || lb.stddev > WF_LOAD_SIGMA_WARN
    {
        (
            "load_imbalance",
            Severity::Warning,
            "Load imbalance across cores",
            format!(
                "{metrics_text}. Uneven core placement — check Core Affinity and \
                     Core Migrations."
            ),
            "Uneven utilization can hide a hot core even when average load looks fine.",
            format!(
                "Load Balance Score < {WF_LOAD_SCORE_WARN:.0}% or σ > {WF_LOAD_SIGMA_WARN:.0}%"
            ),
            vec![
                MeasuredValue {
                    sample_count: Some(pcts.len() as i64),
                    ..MeasuredValue::new(
                        "Load Balance Score",
                        MeasuredNumber::Float(py_round(lb.score, 1)),
                        "%",
                    )
                },
                MeasuredValue {
                    threshold: Some(WF_LOAD_SIGMA_WARN),
                    ..MeasuredValue::new("σ", MeasuredNumber::Float(py_round(lb.stddev, 1)), "%")
                },
                MeasuredValue::new("G", MeasuredNumber::Float(py_round(lb.gini, 3)), ""),
            ],
        )
    } else if lb.score >= WF_LOAD_SCORE_OK {
        (
            "load_balance_ok",
            Severity::Info,
            "Core Utilization balance",
            format!(
                "{metrics_text} — cores look reasonably balanced. A high score means \
                     even distribution, not healthy utilization."
            ),
            "",
            String::new(),
            Vec::new(),
        )
    } else {
        (
            "load_balance_moderate",
            Severity::Info,
            "Core Utilization balance",
            format!(
                "{metrics_text} — moderate spread; review Core Utilization if the \
                     workload is expected to be even."
            ),
            "",
            String::new(),
            Vec::new(),
        )
    };

    Some(Finding {
        rule_id,
        severity,
        category: FindingCategory::CoreBalance,
        title: title.to_string(),
        observation,
        impact: impact.to_string(),
        inspect: lb_inspect.to_string(),
        confidence: lb_confidence.to_string(),
        comparison_basis: basis,
        measured_values,
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Derived,
    })
}

/// A warning when at least one task's priority-boost episodes show the
/// L/M/H (low/medium/high) priority-inversion pattern. Port of the
/// "Priority inversion" section of `_build_workflow_analysis_findings`.
/// `EvidenceQuality::Derived` — reads `priority_stats_rows`' already-
/// classified `pattern` field.
pub fn priority_inversion_finding(trace: &Trace) -> Option<Finding> {
    let rows = priority_stats_rows(trace);
    let names: Vec<&str> = rows
        .iter()
        .filter(|r| r.pattern.contains("L/M/H"))
        .map(|r| r.label.as_str())
        .collect();
    if names.is_empty() {
        return None;
    }
    let shown = names[..names.len().min(WF_FINDING_CAP)].join(", ");

    Some(Finding {
        rule_id: "priority_inversion",
        severity: Severity::Warning,
        category: FindingCategory::Priority,
        title: "Priority inversion (L/M/H) suspected".to_string(),
        observation: format!(
            "Tasks with L/M/H pattern: {shown}. Inspect Priority Inheritance boost \
             episodes and the holding mutex."
        ),
        impact: String::new(),
        inspect: String::new(),
        confidence: String::new(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Derived,
    })
}

/// A warning when any mutex/semaphore/queue object bounced across cores
/// while held, or (failing that) when any sync-object pairing issue was
/// recorded at all. Port of the "Sync / mutex bounces" section of
/// `_build_workflow_analysis_findings` — the two branches are mutually
/// exclusive, matching V1's own `if ... elif ...`.
pub fn sync_bounce_finding(trace: &Trace) -> Option<Finding> {
    let rows = sync_object_stats_rows(trace);
    let bounce_objs = rows.iter().filter(|r| r.bounces > 0).count();
    let bounce_issues = trace
        .sync_issues
        .iter()
        .filter(|issue| {
            let kind_upper = issue.kind.to_ascii_uppercase();
            kind_upper.contains("BOUNCE")
                || kind_upper.contains("MIGRATION_WHILE_HELD")
                || issue.detail.to_ascii_lowercase().contains("bounc")
        })
        .count();
    let issue_n = trace.sync_issues.len();

    if bounce_objs > 0 || bounce_issues > 0 {
        let mut observation = format!("{bounce_objs} sync object(s) with Core bounce > 0");
        if bounce_issues > 0 {
            observation.push_str(&format!(
                "; {bounce_issues} CORE_MIGRATION_WHILE_HELD-style issue(s)"
            ));
        }
        observation.push_str(". Cross-check Core-Pair Migration Summary Bounce %.");
        Some(Finding {
            rule_id: "sync_bounce",
            severity: Severity::Warning,
            category: FindingCategory::Synchronization,
            title: "Mutex / semaphore core-boundary bounces".to_string(),
            observation,
            impact: String::new(),
            inspect: String::new(),
            confidence: String::new(),
            comparison_basis: String::new(),
            measured_values: Vec::new(),
            evidence_refs: Vec::new(),
            limitations: Vec::new(),
            affected_range: None,
            quality: EvidenceQuality::Derived,
        })
    } else if issue_n > 0 {
        Some(Finding {
            rule_id: "sync_issues",
            severity: Severity::Warning,
            category: FindingCategory::Synchronization,
            title: "Sync pairing issues".to_string(),
            observation: format!(
                "{issue_n} mutex/semaphore pairing issue(s) in scope (orphan give, \
                 unmatched take, etc.)."
            ),
            impact: String::new(),
            inspect: "Mutex / Semaphore".to_string(),
            confidence: "High — unpaired STI events".to_string(),
            comparison_basis: String::new(),
            measured_values: Vec::new(),
            evidence_refs: Vec::new(),
            limitations: Vec::new(),
            affected_range: None,
            quality: EvidenceQuality::Measured,
        })
    } else {
        None
    }
}

/// An error when at least one configured per-task deadline or the
/// configured CPU budget was breached. Port of the "Deadlines / CPU
/// budget" section of `_build_workflow_analysis_findings`.
/// `EvidenceQuality::Configured` — matches `SliceDeadlineViolation`/
/// `CpuBudgetViolation`'s own quality: the violation counts are
/// measured, but only meaningful relative to a user-supplied limit.
pub fn deadline_budget_finding(analysis: &DeadlineBudgetAnalysis) -> Option<Finding> {
    if analysis.slice_violations.is_empty() && analysis.cpu_violations.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !analysis.slice_violations.is_empty() {
        parts.push(format!(
            "{} slice deadline violation(s)",
            analysis.slice_violations.len()
        ));
    }
    if !analysis.cpu_violations.is_empty() {
        parts.push(format!(
            "{} CPU budget violation(s)",
            analysis.cpu_violations.len()
        ));
    }

    Some(Finding {
        rule_id: "deadlines",
        severity: Severity::Error,
        category: FindingCategory::Deadline,
        title: "Deadline / CPU budget breaches".to_string(),
        observation: format!(
            "{} in scope. See Deadlines / CPU budget tables below.",
            parts.join(", ")
        ),
        impact: String::new(),
        inspect: "Deadlines / CPU budget".to_string(),
        confidence: "High — compared with configured limits".to_string(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Configured,
    })
}

/// A warning when tick health is anything other than good, or (failing
/// that) when a nonzero missed-tick estimate exists on its own. Port of
/// the "Tick health" section of `_build_workflow_analysis_findings`.
///
/// Two real, verified-by-reading V1 quirks ported literally, not fixed:
/// (1) V1's own severity expression is `"warning" if health != "bad"
/// else "error"` — but `_tick_health_report` never actually produces a
/// `"bad"` health value (only good/warning/critical), so this rule's
/// severity is *always* `Warning`, even for a `Critical` health reading,
/// never `Error`. (2) The `elif missed > 0` branch below is
/// mathematically unreachable: `tick_health_report` only ever increments
/// `missed_estimate` in the same step it appends a `large_gaps` entry
/// (and every large gap has `missed >= 1`, since reaching that branch at
/// all requires a delta past the threshold), so `missed_estimate > 0`
/// implies `health != Good` — meaning by the time this `else` runs (which
/// only happens when `health == Good`), `missed_estimate` is provably
/// `0`. Ported anyway for a literal correspondence with V1's own source,
/// not simplified away, but not given a test either — there is no real
/// input that reaches it, unlike every other branch in this crate that's
/// merely rare-on-the-one-available-fixture rather than provably
/// impossible.
pub fn tick_health_finding(trace: &Trace) -> Option<Finding> {
    let report = tick_health_report(trace);
    if report.tick_count == 0 {
        return None;
    }

    if report.health != TickHealth::Good {
        let mode = if report.is_tickless {
            "TICKLESS"
        } else {
            "TICK"
        };
        let health_label = match report.health {
            TickHealth::Critical => "CRITICAL",
            _ => "WARNING",
        };
        Some(Finding {
            rule_id: "tick_health",
            severity: Severity::Warning,
            category: FindingCategory::TickHealth,
            title: format!("Trace Health (TICK) = {health_label}"),
            observation: format!(
                "Mode={mode}, CV={:.2}%, missed≈{}. Investigate large TICK gaps and long \
                 slices.",
                report.tick_cv * 100.0,
                report.missed_estimate
            ),
            impact: String::new(),
            inspect: "Trace Health (TICK)".to_string(),
            confidence: "High — measured TICK intervals".to_string(),
            comparison_basis: "TICK interval CV / large gaps vs the nominal period".to_string(),
            measured_values: vec![
                MeasuredValue::new(
                    "CV",
                    MeasuredNumber::Float(py_round(report.tick_cv * 100.0, 2)),
                    "%",
                ),
                MeasuredValue {
                    sample_count: Some(report.tick_count as i64),
                    ..MeasuredValue::new("missed", MeasuredNumber::Int(report.missed_estimate), "")
                },
            ],
            evidence_refs: Vec::new(),
            limitations: Vec::new(),
            affected_range: None,
            quality: EvidenceQuality::Measured,
        })
    } else if report.missed_estimate > 0 {
        Some(Finding {
            rule_id: "missed_ticks",
            severity: Severity::Warning,
            category: FindingCategory::TickHealth,
            title: "Estimated missed ticks".to_string(),
            observation: format!(
                "About {} missed tick(s) estimated from large gaps. See Trace Health (TICK) \
                 large-gap table.",
                report.missed_estimate
            ),
            impact: String::new(),
            inspect: String::new(),
            confidence: String::new(),
            comparison_basis: String::new(),
            measured_values: Vec::new(),
            evidence_refs: Vec::new(),
            limitations: Vec::new(),
            affected_range: None,
            quality: EvidenceQuality::Heuristic,
        })
    } else {
        None
    }
}

const WF_THRASH_PING_MIN: usize = 3;
const WF_THRASH_RATE_PER_S: f64 = 1.0;
const WF_THRASH_MIG_MIN: usize = 10;
const WF_PAIR_BOUNCE_PCT: f64 = 25.0;
const WF_PAIR_COUNT_MIN: usize = 5;
const WF_MIG_BURST_RATE: f64 = 10.0;

/// Port of `_build_workflow_analysis_findings`'s own inline `hot`
/// expression: a task is flagged as thrashing if it ping-pongs often
/// enough on its own, or migrates frequently *and* either sustains a
/// high migration rate or spends most of its time off its own primary
/// core.
fn is_thrashing(row: &TaskMigrationRow) -> bool {
    row.ping_pong_count >= WF_THRASH_PING_MIN
        || (row.rate_per_s.is_some_and(|r| r >= WF_THRASH_RATE_PER_S)
            && row.migration_count >= WF_THRASH_MIG_MIN)
        || (row.migration_count >= WF_THRASH_MIG_MIN
            && row.avg_dwell_tu > 0
            && row.primary_pct < 55.0
            && row.core_count >= 2)
}

/// A warning listing every task whose migration pattern looks like
/// thrashing (frequent core hops, a high migration rate, and/or little
/// time on a stable "primary" core). Port of the "Core thrashing /
/// excessive bouncing" section of `_build_workflow_analysis_findings`.
/// `EvidenceQuality::Heuristic` — matches V1's own "Medium — heuristic
/// threshold" confidence text for this rule specifically (unlike most of
/// this module's other rules, which read as directly measured/derived).
pub fn migration_thrash_finding(trace: &Trace) -> Option<Finding> {
    let scale = trace.meta.time_scale();
    let rows = task_migration_rows(trace);
    let thrash: Vec<&TaskMigrationRow> = rows.iter().filter(|r| is_thrashing(r)).collect();
    if thrash.is_empty() {
        return None;
    }

    let shown = thrash[..thrash.len().min(WF_FINDING_CAP)]
        .iter()
        .map(|r| {
            format!(
                "{} (Migr={}, Rate={}, Dwell={}, Ping={})",
                r.label,
                r.migration_count,
                r.rate_label(),
                r.dwell_label(scale),
                r.ping_pong_count
            )
        })
        .collect::<Vec<_>>()
        .join("; ");

    Some(Finding {
        rule_id: "thrashing",
        severity: Severity::Warning,
        category: FindingCategory::Migration,
        title: "Excessive core migration".to_string(),
        observation: format!(
            "High migration rate, short dwell, and/or ping-pong detected: {shown}. See Core \
             Migrations and Core-Pair Migration Summary."
        ),
        impact: "May increase cache misses and scheduling overhead.".to_string(),
        inspect: "Core Migrations".to_string(),
        confidence: "Medium — heuristic threshold".to_string(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Heuristic,
    })
}

/// A warning listing directed core pairs with heavy migration traffic
/// and a high cross-core lock-bounce share (or, failing that and only
/// when no task is already flagged as thrashing, a pair with an
/// exceptionally large migration count on its own). Port of the "Core
/// thrashing" section's own core-pair half in
/// `_build_workflow_analysis_findings`, `AvgGap=` included (formatted with
/// `format_time`, `—` for a zero average, exactly as V1).
/// `EvidenceQuality::Derived`.
pub fn hot_core_pair_finding(trace: &Trace) -> Option<Finding> {
    let thrashing = task_migration_rows(trace).iter().any(is_thrashing);
    let pairs = core_pair_rows(trace);

    let mut hot_pairs = Vec::new();
    for pair in &pairs {
        let bounce_pct = if pair.count > 0 {
            100.0 * pair.bounces as f64 / pair.count as f64
        } else {
            0.0
        };
        if pair.count >= WF_PAIR_COUNT_MIN && bounce_pct >= WF_PAIR_BOUNCE_PCT {
            let avg_gap = if pair.avg_gap_tu != 0 {
                format_time(pair.avg_gap_tu, trace.meta.time_scale())
            } else {
                "—".to_string()
            };
            hot_pairs.push(format!(
                "{}→{} (Count={}, Bounce={:.0}%, AvgGap={avg_gap})",
                pair.from_core, pair.to_core, pair.count, bounce_pct
            ));
        } else if pair.count >= (WF_PAIR_COUNT_MIN * 2).max(20) && !thrashing {
            hot_pairs.push(format!(
                "{}→{} (Count={})",
                pair.from_core, pair.to_core, pair.count
            ));
        }
    }
    if hot_pairs.is_empty() {
        return None;
    }

    let shown = hot_pairs[..hot_pairs.len().min(WF_FINDING_CAP)].join("; ");
    Some(Finding {
        rule_id: "hot_pairs",
        severity: Severity::Warning,
        category: FindingCategory::Migration,
        title: "Hot core-pair migration traffic".to_string(),
        observation: format!(
            "Directed pairs with heavy traffic and/or lock-bounce share: {shown}."
        ),
        impact: String::new(),
        inspect: String::new(),
        confidence: String::new(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Derived,
    })
}

/// A warning for a task whose migration rate is far above the thrash
/// heuristic. Port of `ai_investigation.py::append_migration_burst_anomaly`,
/// fed (in V1) by exactly the tasks [`migration_thrash_finding`] does
/// *not* already report.
///
/// **Provably unreachable in practice**, ported anyway for a literal
/// correspondence with V1's source: this rule's own firing condition
/// (`rate >= 10.0 && migration_count >= 10`) is a strict subset of
/// [`is_thrashing`]'s second disjunct (`rate >= 1.0 && migration_count >=
/// 10`) — `10.0 >= 1.0` always holds, so any row that could satisfy this
/// rule already satisfies `is_thrashing` and gets excluded first. (This
/// port additionally excludes by matching each row's own identity rather
/// than V1's own `name in thrash_message_text` substring check, which is
/// fragile for task names that are literal prefixes of one another —
/// this crate's bracket-suffixed task-name grammar makes that collision
/// impossible in practice, so the two exclusion methods agree on every
/// real trace even though they aren't the same algorithm.) Deliberately
/// left untested: there is no real input that reaches it, unlike every
/// other branch in this project that's merely untested-on-the-one-fixture
/// rather than provably impossible.
pub fn migration_burst_anomaly_finding(trace: &Trace) -> Option<Finding> {
    let rows = task_migration_rows(trace);
    let thrashing_labels: std::collections::HashSet<&str> = rows
        .iter()
        .filter(|r| is_thrashing(r))
        .map(|r| r.label.as_str())
        .collect();

    let mut bursts = Vec::new();
    for row in &rows {
        if thrashing_labels.contains(row.label.as_str()) {
            continue;
        }
        let Some(rate) = row.rate_per_s else {
            continue;
        };
        if rate >= WF_MIG_BURST_RATE && row.migration_count >= 10 {
            bursts.push(format!(
                "{} ({rate:.1}/s, Migr={})",
                row.label, row.migration_count
            ));
        }
    }
    if bursts.is_empty() {
        return None;
    }

    let shown = bursts[..bursts.len().min(WF_FINDING_CAP)].join("; ");
    Some(Finding {
        rule_id: "migration_burst_anomaly",
        severity: Severity::Warning,
        category: FindingCategory::Migration,
        title: "Anomaly: migration burst".to_string(),
        observation: format!(
            "Migration rate far above thrash heuristic: {shown}. Check the Migration & \
             Corridor Inspector for a short thrash window."
        ),
        impact: String::new(),
        inspect: String::new(),
        confidence: String::new(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Heuristic,
    })
}

const WF_WCET_MAX_AVG_RATIO: f64 = 5.0;

/// An informational note naming the tasks with the largest share of
/// active CPU time. Port of the "Highest CPU consumers" section of
/// `_build_workflow_analysis_findings`. `exec_slice_rows` is already
/// sorted by CPU share descending, so this just takes its first
/// [`WF_FINDING_CAP`] rows. `EvidenceQuality::Measured`.
pub fn top_cpu_finding(trace: &Trace) -> Option<Finding> {
    let rows = exec_slice_rows(trace);
    if rows.is_empty() {
        return None;
    }
    let shown = rows[..rows.len().min(WF_FINDING_CAP)]
        .iter()
        .map(|r| format!("{} ({:.1}%)", r.label, r.cpu_pct))
        .collect::<Vec<_>>()
        .join(", ");

    Some(Finding {
        rule_id: "top_cpu",
        severity: Severity::Info,
        category: FindingCategory::Cpu,
        title: "Highest CPU consumers".to_string(),
        observation: format!(
            "Largest share of active CPU time: {shown}. High CPU share is not the same as a \
             long worst-case slice."
        ),
        impact: String::new(),
        inspect: "Top Tasks by CPU (excl. IDLE/TICK)".to_string(),
        confidence: "High — measured CPU share".to_string(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Measured,
    })
}

/// An informational note naming the tasks with the largest single
/// observed execution slice. Port of the "Largest execution-time maxima"
/// section — a *separate* re-sort of `exec_slice_rows` by max duration
/// descending, not the same order [`top_cpu_finding`] reads.
/// `EvidenceQuality::Measured`.
pub fn exec_max_finding(trace: &Trace) -> Option<Finding> {
    let rows = exec_slice_rows(trace);
    if rows.is_empty() {
        return None;
    }
    // V1 sorts by the *formatted* Max label parsed back to nanoseconds
    // (`_time_label_sort_key`), stable over the CPU-share order — so two
    // maxima that format identically keep their CPU-share order.
    let scale = trace.meta.time_scale();
    let mut labelled: Vec<(String, f64, &str)> = rows
        .iter()
        .map(|r| {
            let label = format_time(r.max_ns, scale);
            let key = time_label_sort_key(&label);
            (label, key, r.label.as_str())
        })
        .collect();
    labelled.sort_by(|a, b| b.1.total_cmp(&a.1));

    let shown = labelled[..labelled.len().min(WF_FINDING_CAP)]
        .iter()
        .map(|(max, _, task)| format!("{task} (Max {max})"))
        .collect::<Vec<_>>()
        .join(", ");

    Some(Finding {
        rule_id: "exec_max",
        severity: Severity::Info,
        category: FindingCategory::Cpu,
        title: "Largest execution-time maxima".to_string(),
        observation: format!(
            "Longest observed slices: {shown}. See Execution Time Per Slice for the maximum \
             observed slice. These are observed maxima, not proven WCET."
        ),
        impact: String::new(),
        inspect: "Execution Time Per Slice".to_string(),
        confidence: "High — measured slice durations".to_string(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Measured,
    })
}

/// A warning (or, on a smaller sample, an informational note) naming the
/// tasks with the most off-CPU gaps. Port of the "Blocking" section of
/// `_build_workflow_analysis_findings`. `blocking_rows` is already sorted
/// by sample count descending, so this just takes its first
/// [`WF_FINDING_CAP`] rows; severity escalates to `Warning` only when the
/// single worst task has at least 20 gaps. `EvidenceQuality::Measured`.
pub fn blocking_candidates_finding(trace: &Trace) -> Option<Finding> {
    let rows = blocking_rows(trace);
    if rows.is_empty() {
        return None;
    }
    let shown = rows[..rows.len().min(WF_FINDING_CAP)]
        .iter()
        .map(|r| {
            format!(
                "{} (n={}, Max {})",
                r.label,
                r.count,
                format_time(r.max_ns, trace.meta.time_scale())
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let severity = if rows[0].count >= 20 {
        Severity::Warning
    } else {
        Severity::Info
    };

    Some(Finding {
        rule_id: "blocking",
        severity,
        category: FindingCategory::Cpu,
        title: "Off-CPU / scheduling-delay candidates".to_string(),
        observation: format!(
            "Tasks with the most off-CPU gaps: {shown}. Cross-check Preemption Chain and \
             Mutex/Semaphore. Off-CPU time is not necessarily resource blocking."
        ),
        impact: "Long or frequent off-CPU gaps delay the next resume.".to_string(),
        inspect: "Off-CPU Time (Blocking Time)".to_string(),
        confidence: "Medium — measured gaps, mixed causes".to_string(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Measured,
    })
}

/// A warning for a task whose observed maximum execution slice is many
/// times its own average — a multimodal or bursty workload, not
/// necessarily a bug. Port of
/// `ai_investigation.py::append_wcet_anomaly_finding`, fed (in V1) by a
/// fresh scan of every task's own execution-slice samples — deliberately
/// **not** [`exec_slice_rows`]'s already-computed `avg_ns`/`max_ns`
/// (which round `avg_ns` to the nearest integer): V1 itself recomputes an
/// *unrounded* mean here rather than reusing its own `_exec_slice_rows_export`
/// output, so this port does too, for a faithful ratio. `EvidenceQuality::Heuristic`
/// — a distributional judgment ("multimodal/bursty"), not a plain
/// measurement.
pub fn wcet_anomaly_finding(trace: &Trace) -> Option<Finding> {
    let mut spikes = Vec::new();
    for (mk, segs) in segments_by_merge_key(&trace.segments, &trace.symbols) {
        let raw = trace.task_repr.get(&mk).map(String::as_str).unwrap_or(&mk);
        let (_, _, tname) = parse_task_name(raw);
        if is_idle_task_name(&tname) || tname == "TICK" {
            continue;
        }
        let owned: Vec<btf_core::parser::segments::Segment> = segs.into_iter().cloned().collect();
        let samples = execution_samples_ns(&trace.without_cut_slices(&owned));
        if samples.len() < 5 {
            continue;
        }
        let avg_ns = samples.iter().sum::<i64>() as f64 / samples.len() as f64;
        if avg_ns <= 0.0 {
            continue;
        }
        let max_ns = *samples.iter().max().expect("checked len >= 5 above");
        let ratio = max_ns as f64 / avg_ns;
        if ratio >= WF_WCET_MAX_AVG_RATIO {
            let label = task_display_name(raw);
            spikes.push(format!(
                "{label} (Max/Avg={ratio:.1}\u{d7}, n={})",
                samples.len()
            ));
        }
    }
    if spikes.is_empty() {
        return None;
    }

    let shown = spikes[..spikes.len().min(WF_FINDING_CAP)].join("; ");
    Some(Finding {
        rule_id: "wcet_anomaly",
        severity: Severity::Warning,
        category: FindingCategory::Cpu,
        title: "Anomaly: WCET spike vs typical execution".to_string(),
        observation: format!(
            "Execution Max is much larger than Avg — multimodal or bursty slices: {shown}. \
             Open Execution Time and jump to Max."
        ),
        impact: String::new(),
        inspect: String::new(),
        confidence: String::new(),
        comparison_basis: String::new(),
        measured_values: Vec::new(),
        evidence_refs: Vec::new(),
        limitations: Vec::new(),
        affected_range: None,
        quality: EvidenceQuality::Heuristic,
    })
}

/// Port of V1's `NO_FINDINGS_UNDER_RULES` constant — the fallback finding's
/// title when no rule produces an actionable result.
pub const NO_FINDINGS_UNDER_RULES: &str = "No findings under the current rules";

/// Run every Findings rule against `trace` (and `deadline_budget`, computed
/// separately since it needs caller-configured budgets/deadlines that
/// aren't part of `Trace` itself) and return every finding that fired, in
/// V1's own `_build_workflow_analysis_findings` order, with the same
/// `NO_FINDINGS_UNDER_RULES` fallback appended when nothing actionable was
/// found.
///
/// Two V1 details preserved deliberately: (1) the fallback check itself —
/// "no Warning/Error finding fired *and* no `top_cpu` finding is present"
/// — runs against the *first* 11 rules only, matching V1's own
/// `_build_workflow_analysis_findings`/`build_analysis_findings` split,
/// where `_append_exec_anomaly_findings` (this port's `wcet_anomaly_finding`)
/// is appended by the *caller*, strictly after that function already
/// returned and its own fallback decision already ran; (2) `wcet_anomaly`
/// is therefore appended unconditionally afterward, regardless of whether
/// the fallback fired — a `wcet_anomaly` finding and a `NO_FINDINGS_UNDER_RULES`
/// finding can both be present in the same result, exactly as in V1.
pub fn analysis_findings(trace: &Trace, deadline_budget: &DeadlineBudgetAnalysis) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(load_balance_finding(trace));
    findings.extend(top_cpu_finding(trace));
    findings.extend(exec_max_finding(trace));
    findings.extend(blocking_candidates_finding(trace));
    findings.extend(priority_inversion_finding(trace));
    findings.extend(migration_thrash_finding(trace));
    findings.extend(hot_core_pair_finding(trace));
    findings.extend(deadline_budget_finding(deadline_budget));
    findings.extend(tick_health_finding(trace));
    findings.extend(sync_bounce_finding(trace));
    findings.extend(migration_burst_anomaly_finding(trace));

    let actionable = findings
        .iter()
        .any(|f| matches!(f.severity, Severity::Warning | Severity::Error));
    let has_top_cpu = findings.iter().any(|f| f.rule_id == "top_cpu");
    if !actionable && !has_top_cpu {
        findings.push(Finding {
            rule_id: "none",
            severity: Severity::Info,
            category: FindingCategory::General,
            title: NO_FINDINGS_UNDER_RULES.to_string(),
            observation: "No rule produced a finding in the current scope. This is not a clean \
                          bill of health — review the tables below for detail."
                .to_string(),
            impact: String::new(),
            inspect: String::new(),
            confidence: String::new(),
            comparison_basis: String::new(),
            measured_values: Vec::new(),
            evidence_refs: Vec::new(),
            limitations: Vec::new(),
            affected_range: None,
            quality: EvidenceQuality::Heuristic,
        });
    }

    findings.extend(wcet_anomaly_finding(trace));
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_trace() -> Trace {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        Trace::from_text(&text)
    }

    #[test]
    fn load_balance_metrics_is_none_below_two_cores_or_zero_total() {
        assert!(load_balance_metrics(&[50.0]).is_none());
        assert!(load_balance_metrics(&[0.0, 0.0]).is_none());
    }

    #[test]
    fn load_balance_finding_flags_a_clearly_uneven_pair_of_cores() {
        // A runs the whole 900-unit span on Core_0 (100% active); B runs
        // only 100 of those units on Core_1 (11.11% active) — confirmed
        // against the live V1 function before writing this test:
        // pcts=[100.0, 11.11] -> gini≈0.4 -> score=60 < 70 -> warning,
        // regardless of stddev.
        let text = "\
1000,Core_0,0,T,A,0,resume,\n\
1900,Core_0,0,T,A,0,preempt,\n\
1000,Core_1,0,T,B,0,resume,\n\
1100,Core_1,0,T,B,0,preempt,\n\
";
        let trace = Trace::from_text(text);
        let finding = load_balance_finding(&trace).expect("two cores with nonzero total");
        assert_eq!(finding.rule_id, "load_imbalance");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.category, FindingCategory::CoreBalance);
        assert!(finding.observation.contains("Load Balance Score"));
        assert_eq!(finding.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn a_trace_with_no_priority_inversion_pattern_has_no_finding() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(priority_inversion_finding(&trace).is_none());
    }

    #[test]
    fn a_trace_with_no_sync_activity_has_no_bounce_finding() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(sync_bounce_finding(&trace).is_none());
    }

    #[test]
    fn sync_issues_finding_fires_when_there_are_pairing_issues_but_no_bounce() {
        // An orphan give (no matching take) is a pairing issue with a
        // "orphan_give" kind — doesn't match the bounce-detection
        // substrings ("BOUNCE"/"MIGRATION_WHILE_HELD"/"bounc"), and no
        // hold ever completes, so `bounces` stays 0 for every object.
        let text = "1000,Core_0,0,STI,mutex,0,trigger,give 0x1000\n";
        let trace = Trace::from_text(text);
        assert!(!trace.sync_issues.is_empty());
        let finding = sync_bounce_finding(&trace).expect("an orphan give is a pairing issue");
        assert_eq!(finding.rule_id, "sync_issues");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.quality, EvidenceQuality::Measured);
    }

    #[test]
    fn deadline_budget_finding_is_none_with_no_violations() {
        let analysis = DeadlineBudgetAnalysis::default();
        assert!(deadline_budget_finding(&analysis).is_none());
    }

    #[test]
    fn real_fixture_load_balance_and_priority_and_sync_findings_match_v1() {
        // Live V1 `_load_balance_metrics`/`_build_workflow_analysis_findings`
        // on this fixture — confirmed directly against the real functions,
        // not hand-derived, after a first draft of this test guessed wrong
        // on all three: two cores at 69.629%/39.155% utilization ->
        // gini ≈ 0.140 -> score ≈ 86.0, which is >= 85 (`WF_LOAD_SCORE_OK`),
        // landing on "load_balance_ok" rather than "moderate". Priority
        // inversion fires for *two* tasks (Low[92], pattern "Mutex inherit
        // + L/M/H"; PS[78], pattern "L/M/H pattern"). Sync bounce fires as
        // "sync_bounce" (not the "sync_issues" fallback): 11 sync objects
        // on this fixture have a nonzero cross-core bounce count (already
        // established in this crate's own `sync_object_stats_rows` golden
        // tests), so the bounce branch fires before the plain-issue-count
        // branch ever gets a chance to.
        let trace = fixture_trace();

        let lb_finding = load_balance_finding(&trace).expect("two active cores");
        assert_eq!(lb_finding.rule_id, "load_balance_ok");
        assert_eq!(lb_finding.severity, Severity::Info);

        let pi_finding = priority_inversion_finding(&trace).expect("two tasks have L/M/H pattern");
        assert_eq!(pi_finding.rule_id, "priority_inversion");
        assert!(pi_finding.observation.contains("Low[92]"));
        assert!(pi_finding.observation.contains("PS[78]"));

        let sync_finding = sync_bounce_finding(&trace).expect("known cross-core bounces exist");
        assert_eq!(sync_finding.rule_id, "sync_bounce");
        assert_eq!(sync_finding.severity, Severity::Warning);
    }

    #[test]
    fn tick_health_finding_is_none_with_no_ticks_at_all() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(tick_health_finding(&trace).is_none());
    }

    #[test]
    fn tick_health_finding_fires_a_warning_for_a_large_gap() {
        // Same scenario `timing::tests::tick_health_report_flags_a_large_gap_and_catch_up_replays`
        // already verified in full: a 5000-unit gap pushes health to
        // "warning" (never "error" — see this function's own doc comment
        // on why V1's severity expression can't actually reach "error").
        let text = "\
0,Core_0,0,STI,TICK,0,trigger,0\n\
1000,Core_0,0,STI,TICK,0,trigger,1\n\
2000,Core_0,0,STI,TICK,0,trigger,2\n\
2500,Core_0,0,STI,TICK,0,trigger,2\n\
3000,Core_0,0,STI,TICK,0,trigger,2\n\
8000,Core_0,0,STI,TICK,0,trigger,3\n\
9000,Core_0,0,STI,TICK,0,trigger,4\n\
";
        let trace = Trace::from_text(text);
        let finding = tick_health_finding(&trace).expect("a large gap exists");
        assert_eq!(finding.rule_id, "tick_health");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.category, FindingCategory::TickHealth);
        assert!(finding.title.contains("WARNING"));
        assert!(finding.observation.contains("TICKLESS"));
        assert!(finding.observation.contains("missed≈4"));
        assert_eq!(finding.quality, EvidenceQuality::Measured);
    }

    #[test]
    fn real_fixture_has_no_tick_health_finding() {
        // Live V1: health is "good" and missed_estimate is 0 on this
        // fixture (see `timing`'s own golden test), so neither branch of
        // this rule fires — matches this crate's own already-established
        // reasoning that the two branches can never both be silent AND
        // `missed_estimate > 0` at once.
        let trace = fixture_trace();
        assert!(tick_health_finding(&trace).is_none());
    }

    #[test]
    fn a_trace_with_no_migrations_has_no_migration_findings() {
        let text = "1000,Core_0,0,T,A,0,resume,\n1100,Core_0,0,T,A,0,preempt,\n";
        let trace = Trace::from_text(text);
        assert!(migration_thrash_finding(&trace).is_none());
        assert!(hot_core_pair_finding(&trace).is_none());
        assert!(migration_burst_anomaly_finding(&trace).is_none());
    }

    fn alternating_core_trace(segments: usize) -> Trace {
        let mut text = String::new();
        let mut t: i64 = 0;
        for i in 0..segments {
            let core = if i % 2 == 0 { "Core_0" } else { "Core_1" };
            text.push_str(&format!("{t},{core},0,T,W,0,resume,\n"));
            text.push_str(&format!("{},{core},0,T,W,0,preempt,\n", t + 1000));
            t += 1100;
        }
        Trace::from_text(&text)
    }

    #[test]
    fn migration_thrash_finding_fires_for_a_frequent_high_rate_migrator() {
        // 11 segments strictly alternating Core_0/Core_1 -> 10 migrations,
        // confirmed against the live V1 function directly: rate_per_s is
        // huge (short "ns"-scale slices), satisfying the thrash rule's
        // `rate >= 1.0 && migration_count >= 10` disjunct on its own
        // (ping_pong_count is 0 here — strict two-core alternation never
        // satisfies `_count_ping_pong`'s specific round-trip check).
        let trace = alternating_core_trace(11);
        let finding = migration_thrash_finding(&trace).expect("10 migrations, high rate");
        assert_eq!(finding.rule_id, "thrashing");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.category, FindingCategory::Migration);
        assert!(finding.observation.contains('W'));
        assert!(finding.observation.contains("Migr=10"));
        assert_eq!(finding.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn hot_core_pair_finding_fires_for_a_high_bounce_pair() {
        // Five Core_0->Core_1 hand-offs, each bouncing a held mutex across
        // the switch — confirmed against the live V1 function directly:
        // `core_pair_rows` reports (Core_0, Core_1, count=5, bounces=5),
        // a 100% bounce share well past the 25% threshold on a count past
        // the 5-sample floor. This same trace has only 9 total migrations
        // for its one task, so `migration_thrash_finding` does *not* also
        // fire (`migration_count < WF_THRASH_MIG_MIN`), keeping this test
        // focused on the pair rule's own primary branch.
        let mut text = String::from("0,Core_0,0,STI,mutex,0,trigger,create 0x1000\n");
        let mut t: i64 = 10_000;
        for _ in 0..5 {
            let base = t;
            text.push_str(&format!("{base},Core_0,0,T,W,0,resume,\n"));
            text.push_str(&format!(
                "{},Core_0,0,STI,mutex,0,trigger,take 0x1000\n",
                base + 1000
            ));
            text.push_str(&format!("{},Core_0,0,T,W,0,preempt,\n", base + 2000));
            text.push_str(&format!("{},Core_1,0,T,W,0,resume,\n", base + 2100));
            text.push_str(&format!(
                "{},Core_1,0,STI,mutex,0,trigger,give 0x1000\n",
                base + 3000
            ));
            text.push_str(&format!("{},Core_1,0,T,W,0,preempt,\n", base + 4000));
            t = base + 10_000;
        }
        let trace = Trace::from_text(&text);
        assert!(!task_migration_rows(&trace).iter().any(is_thrashing));

        let finding = hot_core_pair_finding(&trace).expect("a fully-bounced pair exists");
        assert_eq!(finding.rule_id, "hot_pairs");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.category, FindingCategory::Migration);
        assert!(finding.observation.contains("Core_0→Core_1"));
        assert!(finding.observation.contains("Count=5"));
        assert!(finding.observation.contains("Bounce=100%"));
        assert_eq!(finding.quality, EvidenceQuality::Derived);
    }

    #[test]
    fn real_fixture_migration_thrash_fires_but_pair_and_burst_do_not() {
        // Live V1 on this fixture: 16 tasks flagged as thrashing (CS[5..10],
        // Runner[1], NC[40], … — all via the high-rate disjunct);
        // `hot_pairs` finds no core pair meeting the count/bounce
        // threshold; `migration_burst_anomaly` finds zero remaining
        // candidates once every high-rate task is excluded for already
        // being in the thrash list — a real, not just hypothetical,
        // confirmation of this rule's own "provably unreachable" doc
        // comment, on the one fixture available.
        let trace = fixture_trace();
        let thrash = migration_thrash_finding(&trace).expect("16 tasks thrash on this fixture");
        assert!(thrash.observation.contains("CS[6]"));
        assert!(hot_core_pair_finding(&trace).is_none());
        assert!(migration_burst_anomaly_finding(&trace).is_none());
    }

    #[test]
    fn a_trace_with_no_segments_has_no_cpu_or_blocking_findings() {
        let trace = Trace::from_text("");
        assert!(top_cpu_finding(&trace).is_none());
        assert!(exec_max_finding(&trace).is_none());
        assert!(blocking_candidates_finding(&trace).is_none());
        assert!(wcet_anomaly_finding(&trace).is_none());
    }

    #[test]
    fn wcet_anomaly_finding_fires_for_a_bursty_task() {
        // Five 100-unit slices followed by one 3000-unit spike -> average
        // 583.33, ratio 3000/583.33 ≈ 5.14×, just past the 5.0× threshold
        // — confirmed against the live V1 function directly.
        let mut text = String::new();
        let mut t: i64 = 0;
        for _ in 0..5 {
            text.push_str(&format!("{t},Core_0,0,T,A,0,resume,\n"));
            text.push_str(&format!("{},Core_0,0,T,A,0,preempt,\n", t + 100));
            t += 200;
        }
        text.push_str(&format!("{t},Core_0,0,T,A,0,resume,\n"));
        text.push_str(&format!("{},Core_0,0,T,A,0,preempt,\n", t + 3000));
        let trace = Trace::from_text(&text);

        let finding = wcet_anomaly_finding(&trace).expect("a clear spike exists");
        assert_eq!(finding.rule_id, "wcet_anomaly");
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.category, FindingCategory::Cpu);
        assert!(finding.observation.contains('A'));
        assert!(finding.observation.contains("n=6"));
        assert_eq!(finding.quality, EvidenceQuality::Heuristic);
    }

    #[test]
    fn real_fixture_cpu_and_blocking_findings_match_v1() {
        // Live V1 on this fixture: top CPU consumer is Med[93] at 17.8%;
        // the largest single observed slice belongs to QP[66] (Max 1406,
        // *not* the same task as the CPU-share leader — confirming this
        // is a genuinely separate re-sort, not a duplicate of `top_cpu`);
        // the worst off-CPU-gap task is Med[93] again with 444 gaps
        // (>= 20, so severity escalates to Warning); and Runner[1] is the
        // one WCET spike on this fixture (Max/Avg ≈ 6.7×, n=113 — already
        // cross-checked against `timing`'s own golden
        // `exec_slice_rows`/`blocking_rows` tests, which share the same
        // Med[93]/Runner[1] facts).
        let trace = fixture_trace();

        let top_cpu = top_cpu_finding(&trace).expect("tasks exist");
        assert_eq!(top_cpu.rule_id, "top_cpu");
        assert_eq!(top_cpu.severity, Severity::Info);
        assert!(top_cpu.observation.contains("Med[93] (17.8%)"));

        let exec_max = exec_max_finding(&trace).expect("tasks exist");
        assert_eq!(exec_max.rule_id, "exec_max");
        assert!(exec_max.observation.contains("QP[66] (Max 1.406 ms)"));

        let blocking = blocking_candidates_finding(&trace).expect("tasks exist");
        assert_eq!(blocking.rule_id, "blocking");
        assert_eq!(blocking.severity, Severity::Warning);
        assert!(blocking
            .observation
            .contains("Med[93] (n=444, Max 9.135 ms)"));

        let wcet = wcet_anomaly_finding(&trace).expect("Runner[1] spikes");
        assert_eq!(wcet.rule_id, "wcet_anomaly");
        assert!(wcet.observation.contains("Runner[1]"));
        assert!(wcet.observation.contains("n=113"));
    }

    fn empty_deadline_budget() -> DeadlineBudgetAnalysis {
        DeadlineBudgetAnalysis {
            slice_violations: Vec::new(),
            cpu_violations: Vec::new(),
        }
    }

    #[test]
    fn real_fixture_analysis_findings_matches_v1s_exact_rule_order() {
        // Live V1's `_build_workflow_analysis_findings` +
        // `append_wcet_anomaly_finding` on this fixture (no deadline/CPU
        // budgets configured) produces exactly these 8 ids in this order:
        // load balance is healthy enough to be "ok" (not imbalanced, not
        // merely moderate); `hot_pairs`/`tick_health`/`missed_ticks`/
        // `sync_issues`/`migration_burst_anomaly` all have nothing to
        // report on this fixture (already established by this module's
        // other golden tests); and since `blocking`/`priority_inversion`/
        // `thrashing`/`sync_bounce` are all Warnings, the
        // `NO_FINDINGS_UNDER_RULES` fallback does not fire.
        let trace = fixture_trace();
        let deadline_budget = empty_deadline_budget();

        let findings = analysis_findings(&trace, &deadline_budget);

        let rule_ids: Vec<&str> = findings.iter().map(|f| f.rule_id).collect();
        assert_eq!(
            rule_ids,
            vec![
                "load_balance_ok",
                "top_cpu",
                "exec_max",
                "blocking",
                "priority_inversion",
                "thrashing",
                "sync_bounce",
                "wcet_anomaly",
            ]
        );
    }

    #[test]
    fn analysis_findings_falls_back_to_no_findings_under_rules_when_nothing_fires() {
        // An empty trace has zero span, so `exec_slice_rows`/`blocking_rows`
        // are both empty (no `top_cpu`/`exec_max`/`blocking`/`wcet_anomaly`),
        // there's no second core (no `load_balance`), and no migrations,
        // sync activity, priority changes, or ticks at all — every rule
        // this aggregator calls returns `None`, so the fallback must fire.
        let trace = Trace::from_text("");
        let deadline_budget = empty_deadline_budget();

        let findings = analysis_findings(&trace, &deadline_budget);

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "none");
        assert_eq!(findings[0].severity, Severity::Info);
        assert_eq!(findings[0].category, FindingCategory::General);
        assert_eq!(findings[0].title, NO_FINDINGS_UNDER_RULES);
        assert_eq!(findings[0].quality, EvidenceQuality::Heuristic);
    }
}
