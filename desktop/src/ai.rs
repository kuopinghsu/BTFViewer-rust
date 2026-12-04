//! The optional AI Assistant (TODO §14 "contextual AI actions", §19; V1
//! `AiAssistantPanel`). One conversation per trace, in the right panel:
//! typed questions and templates carry the trace context, and every
//! contextual "Ask AI" (a finding, a Statistics row, the Migrations
//! summary, the investigation, the heatmap, Trace Compare) posts its own
//! evidence — analysis results already on screen, never the raw trace.
//! Answers are unverified interpretations; the user may keep one as a
//! hypothesis, never as evidence.

use std::time::Duration;

use btf_ai::chat::{complete, ChatRequest};
use btf_ai::native::NativeTransport;
use btf_ai::prompts::Action;
use btf_ai::providers::{CredentialSource, ProviderConfig};
use btf_ai::retry::with_retries;
use btf_ai::templates::{Needs, Template};
use btf_analysis::investigation::Ref;
use btf_analysis::EvidenceQuality;

use crate::settings::Settings;
use crate::state::State;

/// One request to the model: the answer is bounded by this, per attempt.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Transient failures (rate limits, a model still loading) are retried.
const RETRY_ATTEMPTS: usize = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);
/// Statistics rows sent around the selected one, for comparison.
const STATS_ROWS: usize = 20;
/// Migration rows listed in the evidence.
const MIGRATION_ROWS: usize = 30;
/// Assistant context: findings, tasks and core paths listed.
const CONTEXT_FINDINGS: usize = 12;
const CONTEXT_TASKS: usize = 10;
const CONTEXT_PATHS: usize = 8;
/// Evidence times listed per finding in the assistant context.
const CONTEXT_FINDING_REFS: usize = 3;
/// Trace Compare evidence: rows of the page on show, and changes.
const COMPARE_ROWS: usize = 25;
/// Evidence links and follow-up questions offered under one answer.
pub const MAX_LINKS: usize = 8;
pub const MAX_NEXT_STEPS: usize = 3;

/// What one contextual action sends.
#[derive(Debug, Clone, PartialEq)]
pub struct AiAsk {
    pub action: Action,
    /// What the question is about, e.g. the finding's title.
    pub subject: String,
    pub evidence: String,
    /// References a kept answer carries back to the evidence it is about.
    pub refs: Vec<Ref>,
}

impl AiAsk {
    /// How the conversation shows the question.
    pub fn question(&self) -> String {
        format!("{}: {}", self.action.label(), self.subject)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiStatus {
    Pending,
    Answered(String),
    Failed(String),
    /// The user pressed Stop; a late answer is dropped.
    Stopped,
}

/// A model answer and the tokens it used (0 when the endpoint does not say).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub tokens: i64,
}

fn quality_label(q: EvidenceQuality) -> &'static str {
    match q {
        EvidenceQuality::Measured => "Measured",
        EvidenceQuality::Derived => "Derived",
        EvidenceQuality::Heuristic => "Heuristic",
        EvidenceQuality::Configured => "Configured",
    }
}

/// The resolved provider for the user's AI settings (the API key only ever
/// comes from the named environment variable).
pub fn provider(settings: &Settings) -> ProviderConfig {
    ProviderConfig::resolve(&settings.ai_provider(), |name| std::env::var(name).ok())
}

/// Settings → AI status line: off, ready (and where the key comes from),
/// or what is missing.
pub fn config_status(settings: &Settings, config: &ProviderConfig) -> String {
    if !settings.ai_enabled {
        return "The AI assistant is off. Analysis never depends on it.".into();
    }
    if let Err(e) = config.validate_for_request() {
        return format!("Not ready: {e}.");
    }
    let key = match config.credential.source {
        CredentialSource::Environment => {
            format!("API key from ${}", config.credential.env_name)
        }
        _ if config.credential.env_name.is_empty() => "no API key".into(),
        _ => format!("no API key (${} is not set)", config.credential.env_name),
    };
    format!("Ready: {} at {} · {key}", config.model, config.base_url)
}

/// The assistant header's chips (V1 auth and privacy chips): the provider
/// with its credential state, and whether findings leave the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chips {
    pub provider: String,
    pub local: bool,
    pub privacy: String,
    pub privacy_note: String,
}

pub fn chips(settings: &Settings, config: &ProviderConfig) -> Chips {
    let preset =
        btf_ai::providers::builtin_preset(&settings.ai_preset).map_or("Custom", |p| p.label);
    let local = btf_ai::providers::is_local_host(&config.base_url);
    let auth = match config.credential.source {
        CredentialSource::Environment => format!("Key from ${}", config.credential.env_name),
        _ if local => "No key needed".into(),
        _ if config.credential.env_name.is_empty() => "No key".into(),
        _ => format!("Needs ${}", config.credential.env_name),
    };
    Chips {
        provider: format!("{preset} · {auth}"),
        local,
        privacy: if local { "Local" } else { "Cloud" }.into(),
        privacy_note: if local {
            "Findings and metrics stay on this machine."
        } else {
            "Findings and metrics are sent to the configured endpoint; the raw trace never is."
        }
        .into(),
    }
}

/// Sends `req` and waits for the answer (call off the UI thread).
pub fn send_blocking(config: &ProviderConfig, req: &ChatRequest) -> Result<Reply, String> {
    config.validate_for_request().map_err(|e| format!("{e}."))?;
    let transport = NativeTransport;
    let (response, _) = with_retries(RETRY_ATTEMPTS, RETRY_DELAY, std::thread::sleep, || {
        complete(config, req, REQUEST_TIMEOUT, &transport)
    })
    .map_err(|e| e.message)?;
    let text = response.content.trim();
    if text.is_empty() {
        return Err("The model returned an empty answer.".into());
    }
    Ok(Reply {
        text: text.to_string(),
        tokens: response.usage.total_tokens.max(0),
    })
}

fn next_job() -> u64 {
    static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// One AI Assistant exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTurn {
    pub job: u64,
    /// The question as the conversation shows it.
    pub question: String,
    /// What later questions carry of it as history (the typed question or
    /// the template's prompt).
    pub sent: String,
    /// References a kept answer carries back to its evidence.
    pub refs: Vec<Ref>,
    pub model: String,
    pub status: AiStatus,
    pub elapsed: Option<Duration>,
    pub tokens: i64,
    /// Kept in the investigation (as the bookmark with this id).
    pub kept: Option<String>,
}

/// The AI Assistant conversation about the open trace.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Assistant {
    pub turns: Vec<ChatTurn>,
    /// Tokens the conversation used, as the endpoints reported them.
    pub tokens: i64,
}

impl Assistant {
    pub fn pending(&self) -> bool {
        self.turns.iter().any(|t| t.status == AiStatus::Pending)
    }

    /// The status line under the composer.
    pub fn status(&self) -> String {
        let Some(t) = self.turns.last() else {
            return String::new();
        };
        match &t.status {
            AiStatus::Pending => format!("Asking {}…", t.model),
            AiStatus::Answered(_) => match t.elapsed {
                Some(d) => format!("Answered by {} in {:.1} s", t.model, d.as_secs_f64()),
                None => format!("Answered by {}", t.model),
            },
            AiStatus::Failed(_) => format!("The request to {} failed.", t.model),
            AiStatus::Stopped => "Stopped.".into(),
        }
    }

    /// The conversation as Markdown (⋯ → Copy / Save conversation).
    pub fn transcript(&self, trace: &str) -> String {
        let mut out = format!("# AI Assistant — {trace}\n\n");
        out.push_str(
            "_AI answers are unverified interpretations of BTFViewer's analysis results, not evidence._\n",
        );
        for t in &self.turns {
            out.push_str(&format!("\n## {}\n\n", t.question));
            match &t.status {
                AiStatus::Answered(a) => {
                    out.push_str(a.trim());
                    out.push_str(&format!("\n\n_{} · unverified_\n", t.model));
                }
                AiStatus::Failed(e) => out.push_str(&format!("_The request failed: {e}_\n")),
                AiStatus::Stopped => out.push_str("_Stopped._\n"),
                AiStatus::Pending => out.push_str("_Waiting for the answer._\n"),
            }
        }
        out
    }
}

/// A `jump:TIME` or `range:LO/HI` citation in an answer (raw trace time
/// units), shown as a link that moves the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Jump(i64),
    Range(i64, i64),
}

/// The number at the start of `s` (digits, optionally `.digits`) and the
/// rest of `s`.
fn leading_number(s: &str) -> Option<(i64, &str)> {
    let int = s.bytes().take_while(u8::is_ascii_digit).count();
    if int == 0 {
        return None;
    }
    let mut end = int;
    if s[int..].starts_with('.') {
        let frac = s[int + 1..].bytes().take_while(u8::is_ascii_digit).count();
        if frac > 0 {
            end = int + 1 + frac;
        }
    }
    let v: f64 = s[..end].parse().ok()?;
    Some((v.round() as i64, &s[end..]))
}

/// The answer's evidence links, in order, each once (at most [`MAX_LINKS`]).
pub fn links(text: &str) -> Vec<Link> {
    let mut out = Vec::new();
    let mut rest = text;
    while out.len() < MAX_LINKS {
        let jump = rest.find("jump:");
        let range = rest.find("range:");
        let (link, tail) = match (jump, range) {
            (Some(j), r) if r.is_none_or(|r| j < r) => {
                let after = &rest[j + 5..];
                match leading_number(after) {
                    Some((t, tail)) => (Some(Link::Jump(t)), tail),
                    None => (None, after),
                }
            }
            (_, Some(r)) => {
                let after = &rest[r + 6..];
                let range = leading_number(after).and_then(|(lo, tail)| {
                    let (hi, tail) = leading_number(tail.strip_prefix('/')?)?;
                    Some((Link::Range(lo.min(hi), lo.max(hi)), tail))
                });
                match range {
                    Some((l, tail)) => (Some(l), tail),
                    None => (None, after),
                }
            }
            _ => break,
        };
        if let Some(l) = link {
            if !out.contains(&l) {
                out.push(l);
            }
        }
        rest = tail;
    }
    out
}

/// A `nextstep:` line's question, if `line` is one.
fn next_step_line(line: &str) -> Option<&str> {
    let l = line.trim().trim_start_matches(['-', '*', '•']).trim_start();
    let head = l.get(..9)?;
    head.eq_ignore_ascii_case("nextstep:")
        .then(|| l[9..].trim().trim_matches(['{', '}', '`']).trim())
        .filter(|q| !q.is_empty())
}

/// The answer's follow-up questions (`nextstep:` lines).
pub fn next_steps(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(next_step_line)
        .take(MAX_NEXT_STEPS)
        .map(String::from)
        .collect()
}

/// The answer as shown: without its `nextstep:` lines (they become chips).
pub fn display_answer(text: &str) -> String {
    text.lines()
        .filter(|l| next_step_line(l).is_none())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// The trace context every assistant question carries: the scope, the
/// trace's time range and cursors (as citable `jump:` times), core and
/// task load, the findings with their evidence times and the busiest core
/// paths — analysis results only, never the raw trace.
pub fn assistant_context(s: &mut State) -> Option<String> {
    use btf_core::format::time::format_time;
    s.ensure_findings();
    let trace = s.analysis_trace()?;
    let scale = trace.meta.time_scale();
    let mut e = vec![
        format!("Trace: {}", s.analysis_context(true)),
        format!(
            "Span: {} · cores: {} · slices: {} · migrations: {} (Measured)",
            format_time(trace.time_max - trace.time_min, scale),
            trace.core_names.len(),
            trace.segments.len(),
            trace.migrations.len()
        ),
        format!(
            "Time range: jump:{} to jump:{} (raw trace time units: {scale})",
            trace.time_min, trace.time_max
        ),
    ];
    match s.cursor_range() {
        Some((lo, hi)) => e.push(format!(
            "Cursor region C1–C{}: range:{lo}/{hi} ({})",
            s.cursors.len(),
            format_time(hi - lo, scale)
        )),
        None => {
            if let Some(c) = s.cursors.first() {
                e.push(format!("Cursor C1: jump:{}", c.round() as i64));
            }
        }
    }
    let util = btf_analysis::scheduling::core_utilization(&trace);
    if !util.is_empty() {
        let cores: Vec<String> = util
            .iter()
            .map(|u| format!("{} {:.1} %", u.core, u.pct))
            .collect();
        e.push(format!(
            "Core utilization, excluding IDLE and TICK (Derived): {}",
            cores.join(", ")
        ));
    }
    let tasks = btf_analysis::scheduling::task_cpu(&trace);
    if !tasks.is_empty() {
        e.push(format!(
            "Busiest tasks by CPU share (Derived, top {}):",
            tasks.len().min(CONTEXT_TASKS)
        ));
        for t in tasks.iter().take(CONTEXT_TASKS) {
            e.push(format!(
                "- {}: {:.1} % ({})",
                crate::view_models::migrations::task_name(&trace, &t.task_mk),
                t.pct,
                format_time(t.active_tu, scale)
            ));
        }
    }
    let paths = btf_analysis::migration::migration_heatmap(&trace, None, 1, false);
    if !paths.rows.is_empty() {
        e.push("Busiest core paths (Measured migrations):".into());
        for r in paths.rows.iter().take(CONTEXT_PATHS) {
            e.push(format!("- {}: {}", r.label, r.total));
        }
    }
    let findings = s.findings();
    if findings.is_empty() {
        e.push("Analysis findings: none.".into());
    } else {
        e.push(format!(
            "Analysis findings ({} total, most severe first):",
            findings.len()
        ));
        for f in findings.iter().take(CONTEXT_FINDINGS) {
            e.push(format!(
                "- [{:?}, {}] {} — {}",
                f.severity,
                quality_label(f.quality),
                f.title,
                f.observation
            ));
            for r in f.evidence_refs.iter().take(CONTEXT_FINDING_REFS) {
                e.push(format!("  - {} at jump:{}", r.label, r.time_ns));
            }
        }
    }
    if !s.stats_panel.summary.is_empty() {
        e.push("Statistics summary:".into());
        e.extend(s.stats_panel.summary.iter().map(|l| format!("- {l}")));
    }
    Some(e.join("\n"))
}

/// Whether template `t` can be asked now (`open_traces`: trace tabs open).
pub fn template_available(s: &State, open_traces: usize, t: &Template) -> bool {
    let Some(doc) = &s.doc else { return false };
    match t.needs {
        Needs::Trace => true,
        Needs::Cursors => s.cursor_range().is_some(),
        Needs::MultiCore => doc.trace.core_names.len() > 1,
        Needs::Finding => !s.findings().is_empty(),
        Needs::TwoTraces => open_traces >= 2,
    }
}

/// The user message for template `t`: its prompt, with the cursor region
/// or the selected (most severe) finding it works on.
pub fn template_message(s: &State, t: &Template) -> String {
    let mut m = t.prompt.to_string();
    match t.id {
        "explain_region" => {
            if let Some((lo, hi)) = s.cursor_range() {
                m.push_str(&format!(
                    "\n\nCursor region: C1 = jump:{lo}, C{} = jump:{hi} (range:{lo}/{hi}).",
                    s.cursors.len()
                ));
            }
        }
        "verify" | "explain_finding" | "root_cause" => {
            if let Some(f) = s.findings().first() {
                m.push_str(&format!(
                    "\n\nSelected finding: {} [{:?}, rule {}] — {}",
                    f.title, f.severity, f.rule_id, f.observation
                ));
                for r in f.evidence_refs.iter().take(CONTEXT_FINDING_REFS) {
                    m.push_str(&format!("\n- {} at jump:{}", r.label, r.time_ns));
                }
            }
        }
        _ => {}
    }
    m
}

/// Findings → Ask AI: finding `i` (an index into [`State::findings`]).
pub fn finding_ask(s: &State, i: usize) -> Option<AiAsk> {
    let f = *s.findings().get(i)?;
    let scale = s.doc.as_ref()?.trace.meta.time_scale().to_string();
    let mut e = vec![
        format!("Trace: {}", s.analysis_context(true)),
        format!("Finding: {}", f.title),
        format!(
            "Rule: {} · Severity: {:?} · Evidence quality: {}",
            f.rule_id,
            f.severity,
            quality_label(f.quality)
        ),
        format!("Observation: {}", f.observation),
    ];
    for (label, text) in [
        ("Impact", &f.impact),
        ("Confidence", &f.confidence),
        ("Comparison basis", &f.comparison_basis),
        ("Statistics section to inspect", &f.inspect),
    ] {
        if !text.is_empty() {
            e.push(format!("{label}: {text}"));
        }
    }
    if !f.measured_values.is_empty() {
        e.push("Measured values:".into());
        for m in &f.measured_values {
            let value = match m.value {
                btf_analysis::findings::MeasuredNumber::Int(v) => v.to_string(),
                btf_analysis::findings::MeasuredNumber::Float(v) => format!("{v:.3}"),
            };
            let mut line = format!("- {}: {value} {}", m.name, m.unit);
            if let Some(n) = m.sample_count {
                line.push_str(&format!(" ({n} samples)"));
            }
            if let Some(t) = m.threshold {
                line.push_str(&format!(" (threshold {t})"));
            }
            e.push(line);
        }
    }
    if !f.evidence_refs.is_empty() {
        e.push("Evidence references:".into());
        for r in &f.evidence_refs {
            e.push(format!("- {} at t = {} {scale}", r.label, r.time_ns));
        }
    }
    if !f.limitations.is_empty() {
        e.push("Limitations:".into());
        e.extend(f.limitations.iter().map(|l| format!("- {l}")));
    }
    Some(AiAsk {
        action: Action::Finding,
        subject: f.title.clone(),
        evidence: e.join("\n"),
        refs: vec![Ref::finding(f.rule_id, &f.title)],
    })
}

/// Statistics → Ask AI: display row `display_row` of the selected section,
/// with the rows around it for comparison.
pub fn stats_ask(s: &State, display_row: usize) -> Option<AiAsk> {
    let order = s.stats_panel.order();
    let row_idx = *order.get(display_row)?;
    let sec = s.stats_panel.sections.get(s.stats_panel.selected)?;
    let row = sec.rows.get(row_idx)?;
    let subject_cell = row
        .cells
        .first()
        .map(|c| c.text.clone())
        .unwrap_or_default();
    let line = |cells: &[btf_analysis::sections::Cell]| {
        cells
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let mut e = vec![
        format!("Trace: {}", s.analysis_context(true)),
        format!("Statistics section: {}", sec.title),
        format!("About this section: {}", sec.help),
        format!("Evidence quality: {}", quality_label(sec.quality)),
        format!(
            "Columns: {}",
            sec.columns
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        ),
        format!("Selected row: {}", line(&row.cells)),
    ];
    let start = display_row.saturating_sub(STATS_ROWS / 2);
    let shown: Vec<usize> = order.iter().copied().skip(start).take(STATS_ROWS).collect();
    if shown.len() > 1 {
        e.push(format!(
            "Rows {}–{} of {} in the current sort order (→ marks the selected row):",
            start + 1,
            start + shown.len(),
            order.len()
        ));
        for r in shown {
            let mark = if r == row_idx { "→ " } else { "  " };
            e.push(format!("{mark}{}", line(&sec.rows[r].cells)));
        }
    }
    let mut refs = vec![Ref::metric(sec.title, sec.title)];
    if let Some(t) = &row.target {
        let name = s.target_name(t);
        refs.push(Ref::entity(&name, &name));
    }
    Some(AiAsk {
        action: Action::Statistics,
        subject: format!("{} — {subject_cell}", sec.title),
        evidence: e.join("\n"),
        refs,
    })
}

/// Migrations → Ask AI: the open Migrations summary and its first rows.
pub fn migrations_ask(s: &State) -> Option<AiAsk> {
    let v = s.migrations.as_ref()?;
    let mut e = vec![
        format!("Trace: {}", s.analysis_context(true)),
        format!("Migrations of: {}", v.subject),
        "Evidence quality: Measured".into(),
        format!("Summary: {}", v.summary),
    ];
    if !v.rows.is_empty() {
        e.push(format!("Columns: {}", v.headers.join(" | ")));
        for (row, bounce) in v.rows.iter().zip(&v.lock_bounce).take(MIGRATION_ROWS) {
            let note = if *bounce {
                "  (follows a cross-core mutex hold)"
            } else {
                ""
            };
            e.push(format!("{}{note}", row.join(" | ")));
        }
        let more = v.rows.len().saturating_sub(MIGRATION_ROWS) + v.hidden;
        if more > 0 {
            e.push(format!("[{more} more migrations not listed]"));
        }
    }
    Some(AiAsk {
        action: Action::Migrations,
        subject: format!("Migrations — {}", v.subject),
        evidence: e.join("\n"),
        refs: vec![
            Ref::metric("task_migrations", "Migrations"),
            Ref::entity(&v.subject, &v.subject),
        ],
    })
}

/// Investigation → Ask AI: the notebook's sections as text, each item with
/// its evidence kind, so the model can weigh what is measured.
pub fn investigation_ask(s: &State) -> Option<AiAsk> {
    let inv = s.investigation.as_ref()?;
    let rows = s.investigation_rows();
    if !rows.iter().any(|r| !r.header && !r.id.is_empty()) {
        return None;
    }
    let mut e = vec![format!("Trace: {}", s.analysis_context(true))];
    for r in rows {
        if r.header {
            e.push(format!("\n## {}", r.title));
            continue;
        }
        let mut line = String::from("- ");
        if r.ai {
            line.push_str("[AI suggestion, unverified] ");
        } else if !r.badge.is_empty() {
            line.push_str(&format!("[{}] ", r.badge));
        }
        line.push_str(&r.title);
        if !r.note.is_empty() {
            line.push_str(&format!(" — {}", r.note));
        }
        if r.stale {
            line.push_str(" (stale: its reference no longer resolves)");
        }
        e.push(line);
    }
    let subject = if inv.title.trim().is_empty() {
        "Investigation".to_string()
    } else {
        inv.title.trim().to_string()
    };
    Some(AiAsk {
        action: Action::Investigation,
        subject,
        evidence: e.join("\n"),
        refs: Vec::new(),
    })
}

/// Core Migration Heatmap → Ask AI: the busiest core paths with their
/// per-bin counts, and the selected cell.
pub fn heatmap_ask(s: &State) -> Option<AiAsk> {
    let v = s.heatmap.as_ref()?;
    let trace = &s.doc.as_ref()?.trace;
    Some(AiAsk {
        action: Action::Migrations,
        subject: "Migration & Corridor Inspector".into(),
        evidence: v.evidence(trace, &s.doc.as_ref()?.name),
        refs: vec![Ref::metric("task_migrations", "Core Migration Heatmap")],
    })
}

/// Trace Compare → Ask AI: the verdict, the warnings, the significant
/// changes and the rows of the page on show.
pub fn compare_ask(c: &btf_analysis::compare::TraceComparison, page: usize) -> AiAsk {
    use crate::view_models::compare as vm;
    use btf_report::compare::{format_cell, format_change};
    let mut e = vec![
        format!("Baseline (A): {}", c.baseline_name),
        format!("Candidate (B): {}", c.candidate_name),
        "Evidence quality: Derived (computed from each trace's analysis)".into(),
        format!("Verdict: {}", vm::verdict_line(c)),
        format!("Convention: {}", btf_analysis::compare::DELTA_CONVENTION),
    ];
    if !c.warnings.is_empty() {
        e.push("Warnings:".into());
        e.extend(c.warnings.iter().map(|w| format!("- {}", w.0)));
    }
    if !c.changes.is_empty() {
        e.push("Significant changes (largest first):".into());
        for ch in c.changes.iter().take(COMPARE_ROWS) {
            let m = &ch.metric;
            let subject = match &ch.task {
                Some(t) => format!("{t} — {}", m.label),
                None => m.label.clone(),
            };
            e.push(format!(
                "- {subject}: A {} → B {} ({}) · {}",
                format_cell(m.kind, m.baseline),
                format_cell(m.kind, m.candidate),
                format_change(m.kind, m),
                ch.status.label()
            ));
        }
    }
    let pages = vm::pages(c);
    let p = pages.get(page).filter(|p| p.title != "Changes");
    let subject = match p {
        Some(p) => {
            e.push(format!("Page on show: {} › {}", p.group, p.title));
            e.push(format!("Columns: {}", p.table.headers.join(" | ")));
            for r in p.table.rows.iter().take(COMPARE_ROWS) {
                e.push(r.cells.join(" | "));
            }
            let more = p.table.rows.len().saturating_sub(COMPARE_ROWS);
            if more > 0 {
                e.push(format!("[{more} more rows not listed]"));
            }
            format!("{} vs {} — {}", c.baseline_name, c.candidate_name, p.title)
        }
        None => format!("{} vs {}", c.baseline_name, c.candidate_name),
    };
    AiAsk {
        action: Action::Compare,
        subject,
        evidence: e.join("\n"),
        refs: Vec::new(),
    }
}

impl State {
    /// Asks the assistant: adds `question` (shown) / `sent` (history) as a
    /// pending turn and returns its job id with the earlier answered turns
    /// as `(sent, answer)` pairs, or `None` while another question is
    /// pending or for an empty question.
    pub fn begin_assistant(
        &mut self,
        question: &str,
        sent: &str,
        refs: Vec<Ref>,
        model: &str,
    ) -> Option<(u64, Vec<(String, String)>)> {
        let (question, sent) = (question.trim(), sent.trim());
        if question.is_empty() || sent.is_empty() || self.assistant.pending() {
            return None;
        }
        let history = self
            .assistant
            .turns
            .iter()
            .filter_map(|t| match &t.status {
                AiStatus::Answered(a) => Some((t.sent.clone(), a.clone())),
                _ => None,
            })
            .collect();
        let job = next_job();
        self.assistant.turns.push(ChatTurn {
            job,
            question: question.to_string(),
            sent: sent.to_string(),
            refs,
            model: model.to_string(),
            status: AiStatus::Pending,
            elapsed: None,
            tokens: 0,
            kept: None,
        });
        Some((job, history))
    }

    /// Installs an answer; false when its turn was cleared or stopped.
    pub fn finish_assistant(
        &mut self,
        job: u64,
        result: Result<Reply, String>,
        elapsed: Duration,
    ) -> bool {
        let Some(t) = self.assistant.turns.iter_mut().find(|t| t.job == job) else {
            return false;
        };
        if t.status != AiStatus::Pending {
            return false;
        }
        t.elapsed = Some(elapsed);
        t.status = match result {
            Ok(r) => {
                t.tokens = r.tokens;
                self.assistant.tokens += r.tokens;
                AiStatus::Answered(r.text)
            }
            Err(e) => AiStatus::Failed(e),
        };
        true
    }

    /// Stop: the pending question is abandoned (its answer, when it comes,
    /// is dropped).
    pub fn stop_assistant(&mut self) -> bool {
        match self
            .assistant
            .turns
            .iter_mut()
            .find(|t| t.status == AiStatus::Pending)
        {
            Some(t) => {
                t.status = AiStatus::Stopped;
                true
            }
            None => false,
        }
    }

    /// "Keep as hypothesis" on turn `i` (once): the answer joins the
    /// investigation as an AI-labelled hypothesis with the turn's refs.
    pub fn keep_assistant_answer(&mut self, i: usize) -> Option<String> {
        let t = self.assistant.turns.get(i)?.clone();
        let AiStatus::Answered(text) = &t.status else {
            return None;
        };
        if t.kept.is_some() {
            return t.kept;
        }
        let note = format!(
            "Q: {}\n{}\n— {}, not verified against the trace",
            t.question,
            display_answer(text),
            t.model
        );
        let id = self
            .investigation_mut()?
            .add_ai_suggestion(&t.question, &note, t.refs.clone());
        self.assistant.turns[i].kept = Some(id.clone());
        Some(id)
    }

    /// The evidence links of turn `i`'s answer.
    /// The answer's `jump:` / `range:` links that fall inside this trace;
    /// a time the model made up is not offered as a link.
    pub fn assistant_links(&self, i: usize) -> Vec<Link> {
        let (Some(doc), Some(AiStatus::Answered(a))) =
            (&self.doc, self.assistant.turns.get(i).map(|t| &t.status))
        else {
            return Vec::new();
        };
        let inside = |t: i64| (doc.index.time_min..=doc.index.time_max).contains(&t);
        links(a)
            .into_iter()
            .filter(|link| match *link {
                Link::Jump(t) => inside(t),
                Link::Range(lo, hi) => lo < hi && inside(lo) && inside(hi),
            })
            .collect()
    }

    /// The citable time range, for asks whose evidence has no other times.
    pub fn time_range_line(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        Some(format!(
            "Time range: jump:{} to jump:{} (raw trace time units: {})",
            doc.index.time_min,
            doc.index.time_max,
            doc.trace.meta.time_scale()
        ))
    }

    /// Follows link `k` of turn `i` (V1 jump / range links): `jump:` centers
    /// the timeline there and drops an annotation; `range:` places C1–C2 on
    /// the window and zooms to it.
    pub fn assistant_go(&mut self, i: usize, k: usize) -> bool {
        let Some(link) = self.assistant_links(i).get(k).copied() else {
            return false;
        };
        if self.doc.is_none() {
            return false;
        }
        let (min, max) = (self.time_min() as i64, self.time_max() as i64);
        self.push_undo();
        match link {
            Link::Jump(t) => {
                let t = t.clamp(min, max);
                self.center_on(t as f64);
                let note = format!("AI evidence jump:{t}");
                if !self.marks.iter().any(|m| m.t == t && m.text == note) {
                    self.add_mark(t, crate::state::MarkKind::Annotation, &note);
                }
            }
            Link::Range(lo, hi) => {
                let (lo, hi) = (lo.clamp(min, max), hi.clamp(min, max).max(lo + 1));
                self.cursors = vec![lo as f64, hi as f64];
                let pad = (hi - lo) as f64 * 0.05;
                self.show_range(lo as f64 - pad, hi as f64 + pad);
            }
        }
        true
    }

    /// A link's label: the time from the trace start, like the Marks list.
    pub fn link_label(&self, link: Link) -> String {
        use btf_core::format::time::format_time;
        let Some(doc) = &self.doc else {
            return String::new();
        };
        let scale = doc.trace.meta.time_scale();
        let at = |t: i64| format!("+{}", format_time(t - doc.index.time_min, scale));
        match link {
            Link::Jump(t) => format!("Jump {}", at(t)),
            Link::Range(lo, hi) => format!("Range {} – {}", at(lo), at(hi)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::state;
    use crate::state::Dock;
    use btf_analysis::investigation::{BookmarkType, RefKind};

    fn reply(text: &str, tokens: i64) -> Result<Reply, String> {
        Ok(Reply {
            text: text.into(),
            tokens,
        })
    }

    #[test]
    fn a_finding_question_carries_its_evidence_and_reference() {
        let mut s = state();
        s.toggle_dock(Dock::Findings);
        let f = s.findings()[0].clone();
        let ask = finding_ask(&s, 0).unwrap();
        assert_eq!(ask.action, Action::Finding);
        assert_eq!(ask.subject, f.title);
        assert_eq!(ask.question(), format!("Explain finding: {}", f.title));
        assert!(ask.evidence.contains(&format!("Finding: {}", f.title)));
        assert!(ask.evidence.contains(&format!("Rule: {}", f.rule_id)));
        assert!(ask.evidence.contains("Evidence quality: "));
        assert!(ask.evidence.starts_with("Trace: t · Scope: Full Trace"));
        assert_eq!(ask.refs[0].kind, RefKind::Finding);
        assert!(finding_ask(&s, 999).is_none());
    }

    #[test]
    fn a_statistics_question_marks_the_selected_row_among_its_neighbours() {
        let mut s = state();
        s.toggle_dock(Dock::Statistics);
        let sec = s
            .stats_panel
            .sections
            .iter()
            .position(|x| x.id == "task_cpu")
            .unwrap();
        s.stats_panel.selected = sec;
        let ask = stats_ask(&s, 0).unwrap();
        assert_eq!(ask.action, Action::Statistics);
        assert!(ask.subject.starts_with(s.stats_panel.sections[sec].title));
        assert!(ask.evidence.contains("Selected row: "));
        assert!(ask.evidence.contains("→ "), "{}", ask.evidence);
        let quality = quality_label(s.stats_panel.sections[sec].quality);
        assert!(ask
            .evidence
            .contains(&format!("Evidence quality: {quality}")));
        assert_eq!(ask.refs[0].kind, RefKind::Metric);
    }

    #[test]
    fn contextual_answers_join_the_conversation_and_are_kept_only_as_hypotheses() {
        let mut s = state();
        s.toggle_dock(Dock::Findings);
        let ask = finding_ask(&s, 0).unwrap();
        let (job, _) = s
            .begin_assistant(&ask.question(), &ask.question(), ask.refs.clone(), "m")
            .unwrap();
        assert_eq!(
            s.keep_assistant_answer(0),
            None,
            "nothing to keep while pending"
        );
        let answer = "Likely a busy loop at jump:120.\nConfidence: low\nnextstep: Which core?";
        assert!(s.finish_assistant(job, reply(answer, 42), Duration::from_millis(1500)));
        assert!(!s.finish_assistant(job, reply("twice", 1), Duration::ZERO));
        assert_eq!(s.assistant.tokens, 42);
        assert_eq!(s.assistant.status(), "Answered by m in 1.5 s");
        let id = s.keep_assistant_answer(0).unwrap();
        assert_eq!(s.keep_assistant_answer(0), Some(id.clone()), "kept once");
        let inv = s.investigation.as_ref().unwrap();
        let b = inv.bookmark(&id).unwrap();
        assert_eq!(b.btype, BookmarkType::Hypothesis);
        assert!(b.evidence.is_none());
        assert!(b.note.contains("— m, not verified against the trace"));
        assert!(!b.note.contains("nextstep"), "follow-ups are not kept");
        assert_eq!(b.refs, ask.refs);
        // The notebook shows it as an AI row, not as evidence.
        let row = s
            .investigation_rows()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert!(row.ai && !row.evidence);
        assert_eq!(row.badge, "AI · unverified");
        // …and a notebook review labels it so the model cannot cite it as fact.
        let review = investigation_ask(&s).unwrap();
        assert!(review
            .evidence
            .contains("[AI suggestion, unverified] AI suggestion: Explain finding: "));
    }

    #[test]
    fn stop_drops_the_late_answer_and_failures_are_never_kept() {
        let mut s = state();
        let (job, _) = s.begin_assistant("Why?", "Why?", Vec::new(), "m").unwrap();
        assert!(s.stop_assistant());
        assert!(!s.stop_assistant(), "nothing left to stop");
        assert!(!s.finish_assistant(job, reply("late", 9), Duration::ZERO));
        assert_eq!(s.assistant.turns[0].status, AiStatus::Stopped);
        assert_eq!(
            (s.assistant.tokens, s.assistant.status().as_str()),
            (0, "Stopped.")
        );
        let (job, _) = s
            .begin_assistant("Again", "Again", Vec::new(), "m")
            .unwrap();
        assert!(s.finish_assistant(job, Err("HTTP 401".into()), Duration::ZERO));
        assert_eq!(s.keep_assistant_answer(1), None, "a failure is never kept");
        assert_eq!(s.assistant.status(), "The request to m failed.");
    }

    #[test]
    fn a_question_goes_to_the_configured_endpoint_with_prompts_and_evidence() {
        let Some((url, server)) = serve_once(
            r#"{"choices":[{"message":{"role":"assistant","content":"  A busy loop.\nConfidence: low  "}}],"usage":{"prompt_tokens":90,"completion_tokens":10,"total_tokens":100}}"#,
        ) else {
            return;
        };
        let mut s = state();
        s.toggle_dock(Dock::Findings);
        let ask = finding_ask(&s, 0).unwrap();
        let c = Settings {
            ai_enabled: true,
            ai_preset: "custom".into(),
            ai_base_url: url,
            ai_model: "test-model".into(),
            ..Settings::default()
        };
        let req = btf_ai::prompts::request(ask.action, &ask.evidence);
        let answer = send_blocking(&provider(&c), &req).unwrap();
        assert_eq!(answer.text, "A busy loop.\nConfidence: low");
        assert_eq!(answer.tokens, 100);
        let req = server.join().unwrap();
        assert!(req.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(req.contains(r#""model":"test-model""#));
        assert!(req.contains("Use only the evidence supplied below"));
        assert!(req.contains("Explain this analysis finding"));
        assert!(req.contains(&format!("Finding: {}", ask.subject)));
        assert!(
            !req.to_ascii_lowercase().contains("authorization:"),
            "no key, no header"
        );
    }

    /// A one-shot loopback chat endpoint: returns its URL and, once joined,
    /// the request it received.
    fn serve_once(body: &'static str) -> Option<(String, std::thread::JoinHandle<String>)> {
        use std::io::{Read, Write};
        let listener = match std::net::TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(e) => panic!("failed to bind loopback test server: {e}"),
        };
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut req = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&req);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8(req).unwrap()
        });
        Some((format!("http://{addr}/v1"), handle))
    }

    #[test]
    fn the_assistant_converses_with_context_and_history() {
        let mut s = state();
        let context = assistant_context(&mut s).unwrap();
        assert!(context.starts_with("Trace: t · Scope: Full Trace"));
        assert!(context.contains("Span: "));
        assert!(context.contains("Time range: jump:"));
        assert!(context.contains("Analysis findings"));

        assert_eq!(
            s.begin_assistant("  ", "x", Vec::new(), "m"),
            None,
            "empty question"
        );
        let (first, history) = s
            .begin_assistant(" Why? ", "Why?", Vec::new(), "m")
            .unwrap();
        assert!(history.is_empty());
        assert_eq!(s.assistant.turns[0].question, "Why?");
        assert!(
            s.begin_assistant("Again", "Again", Vec::new(), "m")
                .is_none(),
            "one at a time"
        );
        assert!(s.finish_assistant(first, reply("Because.", 0), Duration::ZERO));
        // A template shows its label but sends (and remembers) its prompt.
        let (second, history) = s
            .begin_assistant("Investigate", "Investigate the main…", Vec::new(), "m")
            .unwrap();
        assert_eq!(history, [("Why?".to_string(), "Because.".to_string())]);
        assert!(s.finish_assistant(second, reply("It is X.", 0), Duration::ZERO));
        let (_, history) = s
            .begin_assistant("Then?", "Then?", Vec::new(), "m")
            .unwrap();
        assert_eq!(history[1].0, "Investigate the main…");
        let md = s.assistant.transcript("t.btf");
        assert!(md.starts_with("# AI Assistant — t.btf\n"));
        assert!(md.contains("\n## Investigate\n\nIt is X.\n\n_m · unverified_\n"));
        assert!(md.contains("\n## Then?\n\n_Waiting for the answer._\n"));
    }

    #[test]
    fn answers_yield_evidence_links_and_follow_up_questions() {
        let text = "Burst at jump:1200 and jump:1200.5, window range:900/1500, \
                    bad jump:x, range:5/ and range:30/10.\n\
                    - nextstep: Which task migrates most?\n\
                    NEXTSTEP: {Open Task × Core}\n\
                    Confidence: low";
        assert_eq!(
            links(text),
            [
                Link::Jump(1200),
                Link::Jump(1201),
                Link::Range(900, 1500),
                Link::Range(10, 30)
            ]
        );
        assert_eq!(
            next_steps(text),
            ["Which task migrates most?", "Open Task × Core"]
        );
        let shown = display_answer(text);
        assert!(shown.ends_with("range:30/10.\nConfidence: low"), "{shown}");
        assert!(links(&"jump:1 ".repeat(20)).len() == 1);
        let many: String = (0..20).map(|i| format!("jump:{i} ")).collect();
        assert_eq!(links(&many).len(), MAX_LINKS);
    }

    #[test]
    fn links_move_the_timeline_and_leave_an_annotation() {
        let mut s = state();
        let (lo, hi) = (s.time_min() as i64, s.time_max() as i64);
        let mid = (lo + hi) / 2;
        let (job, _) = s.begin_assistant("Q", "Q", Vec::new(), "m").unwrap();
        let answer = format!("See jump:{} and jump:{mid} and range:{lo}/{mid}.", hi + 1);
        s.finish_assistant(job, reply(&answer, 0), Duration::ZERO);
        assert_eq!(s.link_label(Link::Jump(lo)), "Jump +0.000 ns");
        assert!(s.assistant_go(0, 0));
        let view_mid = (s.vp.t0 + s.vp.t1) / 2.0;
        assert!((view_mid - mid as f64).abs() < 1.0 || s.vp.t1 >= hi as f64);
        let note = format!("AI evidence jump:{mid}");
        assert_eq!(s.marks.iter().filter(|m| m.text == note).count(), 1);
        assert!(s.assistant_go(0, 0));
        assert_eq!(
            s.marks.iter().filter(|m| m.text == note).count(),
            1,
            "one annotation per time"
        );
        assert!(s.assistant_go(0, 1));
        assert_eq!(s.cursor_range(), Some((lo, mid)));
        assert!(!s.assistant_go(0, 2));
        assert!(!s.assistant_go(5, 0));
    }

    #[test]
    fn templates_need_their_context_and_carry_it() {
        use btf_ai::templates::template;
        let mut s = state();
        s.ensure_findings();
        let region = template("explain_region").unwrap();
        assert!(!template_available(&s, 1, region), "needs two cursors");
        s.cursors = vec![10.0, 50.0];
        assert!(template_available(&s, 1, region));
        assert!(template_message(&s, region).ends_with("(range:10/50)."));
        let compare = template("compare").unwrap();
        assert!(!template_available(&s, 1, compare));
        assert!(template_available(&s, 2, compare));
        let verify = template("verify").unwrap();
        assert_eq!(template_available(&s, 1, verify), !s.findings().is_empty());
        if let Some(f) = s.findings().first() {
            assert!(
                template_message(&s, verify).contains(&format!("Selected finding: {}", f.title))
            );
        }
        let mut empty = State::new();
        assert!(!template_available(
            &empty,
            1,
            template("findings").unwrap()
        ));
        assert!(assistant_context(&mut empty).is_none());
    }

    #[test]
    fn heatmap_and_compare_questions_carry_their_tables() {
        let mut s = state();
        assert!(heatmap_ask(&s).is_none());
        s.open_heatmap();
        let ask = heatmap_ask(&s).unwrap();
        assert_eq!(ask.action, Action::Migrations);
        assert!(ask.evidence.contains("Core migration heatmap: "));
        assert!(ask.evidence.contains("Time bins: 32 of "));

        let trace = s.doc.as_ref().unwrap().trace.clone();
        let c = btf_analysis::compare::compare_traces(&trace, &trace, "a.btf", "b.btf");
        let pages = crate::view_models::compare::pages(&c);
        let core = pages.iter().position(|p| p.title == "Core Paths").unwrap();
        let ask = compare_ask(&c, core);
        assert_eq!(ask.action, Action::Compare);
        assert_eq!(ask.subject, "a.btf vs b.btf — Core Paths");
        assert!(ask.evidence.contains("Baseline (A): a.btf"));
        assert!(ask
            .evidence
            .contains("Page on show: CPU & Cores › Core Paths"));
        assert!(ask.evidence.contains("Columns: Core path | Migr A"));
        assert_eq!(compare_ask(&c, 0).subject, "a.btf vs b.btf");
    }

    #[test]
    fn config_status_and_chips_name_the_provider_and_where_data_goes() {
        let mut c = Settings::default();
        assert!(config_status(&c, &provider(&c)).starts_with("The AI assistant is off"));
        c.ai_enabled = true;
        let local = provider(&c);
        assert_eq!(local.base_url, btf_ai::providers::DEFAULT_BASE_URL);
        assert!(config_status(&c, &local).starts_with("Ready: "));
        let ch = chips(&c, &local);
        assert!(ch.local);
        assert_eq!(ch.privacy, "Local");
        assert!(ch.provider.ends_with(" · No key needed"), "{}", ch.provider);
        c.ai_preset = "custom".into();
        assert!(config_status(&c, &provider(&c)).starts_with("Not ready: AI provider model"));
        c.ai_base_url = "https://example.invalid/v1".into();
        c.ai_model = "m".into();
        c.ai_key_env = "BTFVIEWER_TEST_UNSET_KEY_VAR".into();
        assert!(config_status(&c, &provider(&c)).contains("API key required"));
        let ch = chips(&c, &provider(&c));
        assert!(!ch.local);
        assert_eq!(ch.privacy, "Cloud");
        assert_eq!(ch.provider, "Custom · Needs $BTFVIEWER_TEST_UNSET_KEY_VAR");
    }
}
