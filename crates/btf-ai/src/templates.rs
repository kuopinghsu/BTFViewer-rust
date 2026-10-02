//! The AI Assistant's question templates (V1 `AI_TEMPLATE_QUESTIONS`, its
//! intent landing and "More…" groups). V1's labels are kept; the prompts
//! are worded for a model that answers from the supplied trace context,
//! since BTFViewer V2 sends no viewer tools. V1's tool-only templates
//! (Auto investigate, What-if, Optimize) are not offered.

/// What a template needs before it can be asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Needs {
    /// An open trace.
    Trace,
    /// Two or more timeline cursors (the C1–Cn region).
    Cursors,
    /// A trace with more than one core.
    MultiCore,
    /// At least one Analysis Finding.
    Finding,
    /// Two open traces.
    TwoTraces,
}

impl Needs {
    /// Why the template is unavailable when its need is not met.
    pub fn reason(self) -> &'static str {
        match self {
            Needs::Trace => "Open a trace first.",
            Needs::Cursors => "Place two timeline cursors (C1–Cn) first.",
            Needs::MultiCore => "This trace has a single core — not applicable.",
            Needs::Finding => "There are no Analysis Findings to work from.",
            Needs::TwoTraces => "Open a second trace to compare.",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Template {
    pub id: &'static str,
    pub label: &'static str,
    pub prompt: &'static str,
    pub needs: Needs,
}

/// The Trace Compare template: its evidence is the comparison of two
/// traces rather than the conversation's trace context.
pub const COMPARE_ID: &str = "compare";

/// Templates shown in the dynamic chip row next to "More…".
pub const MRU_MAX: usize = 3;
/// Recently used template ids remembered (most recent first).
pub const RECENT_MAX: usize = 8;

pub const TEMPLATES: &[Template] = &[
    Template {
        id: "findings",
        label: "Analysis Findings",
        prompt: "Summarize up to three actionable Analysis Findings in severity order. \
For each, state the observed issue, strongest evidence, and one relevant Statistics page or \
timeline check. If there are no findings, say so and recommend this order: Timeline Anomalies \
→ Worst Events → Response Time.",
        needs: Needs::Trace,
    },
    Template {
        id: "triage",
        label: "Triage findings",
        prompt: "Select the three findings that deserve investigation first. Rank them by \
severity, affected task, and available evidence. For each, give one reason and one next check. \
Do not perform root-cause analysis.",
        needs: Needs::Finding,
    },
    Template {
        id: "explain_region",
        label: "Explain region",
        prompt: "Explain the current timeline cursor region (C1–Cn, given below). Stay \
strictly inside that window: every jump:TIME you cite must fall between C1 and Cn. Identify the \
longest blocking, migrations, priority changes, wakeups, mutex contention, deadline issues, \
idle gaps, and CPU imbalance the trace context shows for this window. Use only in-window \
jump:TIME evidence (or state that the context has none). End with: Summary, Top issues, \
Evidence, Suggested next action.",
        needs: Needs::Cursors,
    },
    Template {
        id: "investigate",
        label: "Investigate",
        prompt: "Investigate the main scoped performance problem from the trace context. \
Work from the Analysis Findings and the measured values; separate measured facts from \
inference, and weigh one alternative explanation before concluding. Cite Evidence as jump:TIME \
bullets with task/core names and values with units. Output: Goal; Root cause or leading \
explanation; Alternative considered; Evidence; Confidence; Next check.",
        needs: Needs::Trace,
    },
    Template {
        id: "explain_finding",
        label: "Explain evidence",
        prompt: "Explain the selected Analysis Finding (given below) at a technical level. \
Finish with: Summary, What it means, Evidence (jump:TIME), What would disprove this, and one \
next check that names the Statistics page to open.",
        needs: Needs::Finding,
    },
    Template {
        id: "verify",
        label: "Verify finding",
        prompt: "Verify the selected Analysis Finding (given below) without rerunning a full \
investigation. Start from the finding statement and its evidence; look in the trace context for \
evidence that supports or contradicts it. Finish with a verdict: Confirmed, Rejected, or \
Inconclusive; list Evidence as jump:TIME bullets; Confidence (High/Medium/Low); Alternatives \
considered; and one next check that names the Statistics page to open.",
        needs: Needs::Finding,
    },
    Template {
        id: "root_cause",
        label: "Test leading explanation",
        prompt: "Test the leading explanation for the top finding. Follow only \
evidence-supported links among execution, preemption, blocking, synchronization, priority \
inheritance, migration, and deadline behavior. Say root cause only when the chain is supported \
by jump:TIME citations from the context. Output: Verdict; Evidence chain; Root cause or leading \
explanation; Alternative; Confidence; Suggested check.",
        needs: Needs::Finding,
    },
    Template {
        id: "task_profile",
        label: "Task profile",
        prompt: "Build a task behaviour profile for the hottest or most problematic task in \
the context (CPU %, typical and worst execution, dispatch, blocking, migrations, \
synchronization / priority inheritance) from the values given. Name the Statistics pages that \
would confirm each point (Period / Jitter, Response Time, Task Health, Task × Core when they \
apply). End with a short assessment checklist (normal / warning) and one question to ask next.",
        needs: Needs::Trace,
    },
    Template {
        id: "latency",
        label: "Highest latency",
        prompt: "Identify the scoped task with the worst response, dispatch, or blocking tail \
the context supports. Distinguish response, dispatch, execution, and blocking. Name Activation \
Latency (release jitter) and Ready-Gap (time spent ready but not running) as the next \
Statistics checks. Output: Task; Tail evidence; Leading explanation; One relevant next check.",
        needs: Needs::Trace,
    },
    Template {
        id: "wcet",
        label: "WCET / hot CPU",
        prompt: "Which tasks dominate CPU and which have the worst execution-slice maximum? \
Cite typical versus worst values, not only the maximum. Point to Timeline Anomalies, Worst \
Events, Response Time, Period / Jitter, and Task Health, and to Idle Analysis for spare CPU \
headroom. Recommend whether to affinity-pin, reduce fan-out, or inspect preemption.",
        needs: Needs::Trace,
    },
    Template {
        id: "tick",
        label: "Tick health",
        prompt: "Interpret Trace Health (TICK). Are large gaps expected under tickless idle, \
or should the engineer re-check inside a busy cursor window? Do not conflate this with Period / \
Jitter — that page is task inter-arrival, not the tick source. Point to Idle Analysis to \
confirm whether the long gaps are just tickless idle.",
        needs: Needs::Trace,
    },
    Template {
        id: "priority",
        label: "Priority inversion",
        prompt: "Is there priority inversion or L/M/H geometry? Explain any inherit episodes \
and what to verify next. Read the Invert (worst) / Invert (total) columns on Priority \
Inheritance for measured inversion duration, and Queue Backlog / Semaphore Level for a starved \
waiter. If mutex handoff is in play, point to Waiter × Owner (heuristic next-acquirer × \
previous-holder, not a kernel wait queue).",
        needs: Needs::Trace,
    },
    Template {
        id: "deadlines",
        label: "Deadline / budget",
        prompt: "Are there deadline or CPU-budget concerns in the findings? What should the \
engineer measure next? Point to the Task Health deadline band.",
        needs: Needs::Trace,
    },
    Template {
        id: "migrations",
        label: "Migration thrash",
        prompt: "Is there core thrashing, ping-pong, or short dwell? Cite the migration \
counts and the busiest core paths from the context, and any synchronization handoff heuristic \
(not a measured cache-line transfer). Point to Task × Core, Core Utilization Over Time, Switch \
Reason Breakdown (voluntary versus forced switches), and Timeline Anomalies migration bursts \
as next checks.",
        needs: Needs::MultiCore,
    },
    Template {
        id: "balance",
        label: "Core balance",
        prompt: "Is SMP load balance healthy? Interpret the per-core utilization and whether \
Concurrent Core Active or Switch Overhead needs attention. Point to Scheduling Load Over Time \
for the per-core load series, Idle Analysis for spare headroom, and Task × Core for per-task \
per-core share of the scoped span.",
        needs: Needs::MultiCore,
    },
    Template {
        id: COMPARE_ID,
        label: "Trace Compare",
        prompt: "Compare Trace A vs Trace B using the Trace Compare tables in the evidence. \
Classify each major delta as Regression, Improvement, or Neutral (CPU, migrations, latency, \
tick health, sync). State which side is worse for each concern, the likely cause with \
confidence, and which Statistics section or Trace Compare page to open next. Use jump:TIME \
only when a concrete timestamp is given.",
        needs: Needs::TwoTraces,
    },
    Template {
        id: "diagnostic_report",
        label: "Diagnostic report",
        prompt: "Write a structured engineering diagnostic report for this scope: Executive \
summary, Key findings, Root cause (only when the evidence supports it), Recommendations, and an \
Evidence timeline with jump:TIME. Mark anything the context does not cover as Not evaluated.",
        needs: Needs::Trace,
    },
];

/// The empty conversation's intent landing (V1 `AI_TEMPLATE_INTENT_GROUPS`).
pub const INTENT_GROUPS: &[(&str, &[&str])] = &[
    ("Start", &["findings", "triage", "explain_region"]),
    (
        "Investigate",
        &["investigate", "latency", "wcet", "task_profile"],
    ),
    ("SMP", &["migrations", "balance"]),
    ("Verify", &["verify", "explain_finding"]),
    ("Compare", &[COMPARE_ID, "diagnostic_report"]),
];

/// The "More…" menu (V1 `AI_TEMPLATE_MENU_GROUPS`): every template.
pub const MENU_GROUPS: &[(&str, &[&str])] = &[
    ("Start", &["findings", "triage", "explain_region"]),
    (
        "Investigate",
        &[
            "investigate",
            "explain_finding",
            "verify",
            "root_cause",
            "task_profile",
            "latency",
            "wcet",
            "tick",
            "priority",
            "deadlines",
        ],
    ),
    ("SMP", &["migrations", "balance"]),
    ("Compare", &[COMPARE_ID, "diagnostic_report"]),
];

/// The chip row's fallback order (V1 `AI_DEFAULT_TEMPLATE_ORDER`).
pub const DEFAULT_ORDER: &[&str] = &[
    "investigate",
    "verify",
    "explain_finding",
    "triage",
    "explain_region",
    "task_profile",
    "latency",
    "migrations",
    "balance",
    "priority",
    "wcet",
    "tick",
    "deadlines",
    COMPARE_ID,
    "diagnostic_report",
    "findings",
    "root_cause",
];

pub fn template(id: &str) -> Option<&'static Template> {
    TEMPLATES.iter().find(|t| t.id == id)
}

/// The dynamic chip row: up to [`MRU_MAX`] applicable templates, recently
/// used first, then [`DEFAULT_ORDER`].
pub fn visible(
    recent: &[String],
    applicable: impl Fn(&Template) -> bool,
) -> Vec<&'static Template> {
    let mut out: Vec<&'static Template> = Vec::new();
    let ids = recent
        .iter()
        .map(String::as_str)
        .chain(DEFAULT_ORDER.iter().copied());
    for id in ids {
        if out.len() >= MRU_MAX {
            break;
        }
        if let Some(t) = template(id) {
            if applicable(t) && !out.iter().any(|o| o.id == t.id) {
                out.push(t);
            }
        }
    }
    out
}

/// `recent` with `id` moved to the front (known ids only, capped).
pub fn record_use(recent: &[String], id: &str) -> Vec<String> {
    let ids: Vec<String> = std::iter::once(id.to_string())
        .chain(recent.iter().cloned())
        .collect();
    sanitize_recent(&ids)
}

/// Known template ids from `ids`, each once, capped at [`RECENT_MAX`].
pub fn sanitize_recent(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        if out.len() < RECENT_MAX && template(id).is_some() && !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grouped_id_is_a_template_and_the_menu_covers_them_all() {
        for (_, ids) in INTENT_GROUPS.iter().chain(MENU_GROUPS) {
            for id in *ids {
                assert!(template(id).is_some(), "{id}");
            }
        }
        for t in TEMPLATES {
            assert!(
                MENU_GROUPS.iter().any(|(_, ids)| ids.contains(&t.id)),
                "{} is missing from More…",
                t.id
            );
            assert!(DEFAULT_ORDER.contains(&t.id), "{}", t.id);
            assert!(!t.prompt.contains("  "), "{} has a double space", t.id);
        }
        // Tool-only V1 templates are not offered.
        for id in ["auto_investigate", "what_if", "optimize"] {
            assert!(template(id).is_none());
        }
    }

    #[test]
    fn the_chip_row_puts_recent_templates_first_and_skips_unavailable_ones() {
        let all = |_: &Template| true;
        let ids = |v: Vec<&Template>| v.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(
            ids(visible(&[], all)),
            ["investigate", "verify", "explain_finding"]
        );
        let recent = vec!["wcet".to_string(), "bogus".into(), "investigate".into()];
        assert_eq!(
            ids(visible(&recent, all)),
            ["wcet", "investigate", "verify"]
        );
        let no_findings = |t: &Template| t.needs != Needs::Finding;
        assert_eq!(
            ids(visible(&[], no_findings)),
            ["investigate", "explain_region", "task_profile"]
        );
        let r = record_use(&recent, "verify");
        assert_eq!(r, ["verify", "wcet", "investigate"]);
        assert_eq!(record_use(&r, "wcet"), ["wcet", "verify", "investigate"]);
    }
}
