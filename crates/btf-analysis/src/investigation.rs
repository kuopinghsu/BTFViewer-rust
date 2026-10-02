//! The Investigation model (TODO §18): a durable record of *why* a trace
//! was analyzed a certain way — Issue → Evidence → Reasoning → Conclusion.
//! Port of V1 `investigation_notebook.py` (lockstep with the web app's
//! `investigationNotebook.js`), keeping its on-disk schema
//! `btf-viewer-investigation/2` so V1 files open in V2 and V2 files open in
//! V1 (TODO §28). JSON reading/writing lives in `btf_report::investigation`;
//! everything here is pure and free of I/O and clocks (callers pass
//! timestamps).
//!
//! ## Rules this model enforces (why it is more than a bag of notes)
//!
//! * **Stable references, not display text.** A bookmark references a
//!   finding's `rule_id`, a metric/section name, an entity or a time range,
//!   so it stays navigable after the trace or statistics change — and a
//!   stale reference is *detectable* ([`Investigation::broken_references`]),
//!   never silently wrong.
//! * **Provenance cannot be forged.** AI-authored text is never `Measured`;
//!   a `Measured` card must reference measured output (a finding, metric,
//!   range or evidence ref); and a measured card's source fields (`source`,
//!   `kind`, `author`, `trace_id`, `scope`, `task`, `core`, `value`, `unit`)
//!   are immutable — user edits and AI proposals can change only the
//!   explanation text ([`guard_evidence_changes`]).
//! * **User text is never merged into measured data.** Titles, notes and
//!   conclusions are separate fields.
//! * **Facts, interpretations and open checks stay separate** in the
//!   six-section projection ([`Investigation::sections`]).

use std::collections::{HashMap, HashSet, VecDeque};

use btf_core::trace::Trace;

/// V1's `INVESTIGATION_SCHEMA`.
pub const SCHEMA: &str = "btf-viewer-investigation/2";

/// Title prefix of a kept AI answer (see [`Investigation::add_ai_suggestion`]).
pub const AI_SUGGESTION_PREFIX: &str = "AI suggestion: ";

/// Whether a bookmark title marks an AI-authored suggestion.
pub fn is_ai_suggestion(title: &str) -> bool {
    title.starts_with(AI_SUGGESTION_PREFIX)
}

// ------------------------------------------------------------- vocabularies

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkType {
    Observation,
    Hypothesis,
    Supporting,
    Contradicting,
    Verification,
    Conclusion,
}

impl BookmarkType {
    pub const ALL: [BookmarkType; 6] = [
        BookmarkType::Observation,
        BookmarkType::Hypothesis,
        BookmarkType::Supporting,
        BookmarkType::Contradicting,
        BookmarkType::Verification,
        BookmarkType::Conclusion,
    ];

    pub fn key(self) -> &'static str {
        match self {
            BookmarkType::Observation => "observation",
            BookmarkType::Hypothesis => "hypothesis",
            BookmarkType::Supporting => "supporting",
            BookmarkType::Contradicting => "contradicting",
            BookmarkType::Verification => "verification",
            BookmarkType::Conclusion => "conclusion",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BookmarkType::Observation => "Observation",
            BookmarkType::Hypothesis => "Hypothesis",
            BookmarkType::Supporting => "Supporting evidence",
            BookmarkType::Contradicting => "Contradicting evidence",
            BookmarkType::Verification => "Verification step",
            BookmarkType::Conclusion => "Conclusion",
        }
    }

    /// Unknown values fall back to `Observation`, as V1's loader does.
    pub fn parse(s: &str) -> BookmarkType {
        Self::ALL
            .into_iter()
            .find(|t| t.key() == s.trim().to_lowercase())
            .unwrap_or(BookmarkType::Observation)
    }

    /// The types the Evidence section renders (V1 `EVIDENCE_BOOKMARK_TYPES`).
    pub fn is_evidence(self) -> bool {
        matches!(
            self,
            BookmarkType::Observation | BookmarkType::Supporting | BookmarkType::Contradicting
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Finding,
    Metric,
    Entity,
    Range,
    Evidence,
}

impl RefKind {
    pub fn key(self) -> &'static str {
        match self {
            RefKind::Finding => "finding",
            RefKind::Metric => "metric",
            RefKind::Entity => "entity",
            RefKind::Range => "range",
            RefKind::Evidence => "evidence",
        }
    }

    pub fn parse(s: &str) -> Option<RefKind> {
        [
            RefKind::Finding,
            RefKind::Metric,
            RefKind::Entity,
            RefKind::Range,
            RefKind::Evidence,
        ]
        .into_iter()
        .find(|k| k.key() == s.trim().to_lowercase())
    }

    /// Kinds that point at measured BTFViewer output.
    fn is_measured(self) -> bool {
        matches!(self, RefKind::Finding | RefKind::Metric | RefKind::Range)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRelation {
    Supports,
    Contradicts,
    Verifies,
    Concludes,
    Relates,
}

impl LinkRelation {
    pub fn key(self) -> &'static str {
        match self {
            LinkRelation::Supports => "supports",
            LinkRelation::Contradicts => "contradicts",
            LinkRelation::Verifies => "verifies",
            LinkRelation::Concludes => "concludes",
            LinkRelation::Relates => "relates",
        }
    }

    pub fn parse(s: &str) -> LinkRelation {
        [
            LinkRelation::Supports,
            LinkRelation::Contradicts,
            LinkRelation::Verifies,
            LinkRelation::Concludes,
            LinkRelation::Relates,
        ]
        .into_iter()
        .find(|r| r.key() == s.trim().to_lowercase())
        .unwrap_or(LinkRelation::Relates)
    }
}

/// The one durable status (the transient AI workflow stage never becomes a
/// second status).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Open,
    NeedsEvidence,
    ReadyToConclude,
    Closed,
}

impl Status {
    pub fn key(self) -> &'static str {
        match self {
            Status::Open => "open",
            Status::NeedsEvidence => "needs_evidence",
            Status::ReadyToConclude => "ready_to_conclude",
            Status::Closed => "closed",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Open => "Open",
            Status::NeedsEvidence => "Needs evidence",
            Status::ReadyToConclude => "Ready to conclude",
            Status::Closed => "Closed",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        [
            Status::Open,
            Status::NeedsEvidence,
            Status::ReadyToConclude,
            Status::Closed,
        ]
        .into_iter()
        .find(|k| k.key() == s.trim().to_lowercase())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Timeline,
    Statistics,
    Findings,
    Compare,
    User,
    Ai,
}

impl Source {
    /// V1's display strings, which are also what is stored.
    pub fn label(self) -> &'static str {
        match self {
            Source::Timeline => "Timeline",
            Source::Statistics => "Statistics",
            Source::Findings => "Analysis Findings",
            Source::Compare => "Trace Compare",
            Source::User => "User note",
            Source::Ai => "AI suggestion",
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        [
            Source::Timeline,
            Source::Statistics,
            Source::Findings,
            Source::Compare,
            Source::User,
            Source::Ai,
        ]
        .into_iter()
        .find(|k| k.label() == s.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    /// An unclassified user note (V1's empty string).
    Unclassified,
    Measured,
    Derived,
    Heuristic,
    Estimate,
}

impl EvidenceKind {
    pub fn key(self) -> &'static str {
        match self {
            EvidenceKind::Unclassified => "",
            EvidenceKind::Measured => "measured",
            EvidenceKind::Derived => "derived",
            EvidenceKind::Heuristic => "heuristic",
            EvidenceKind::Estimate => "estimate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EvidenceKind::Unclassified => "User note",
            EvidenceKind::Measured => "Measured",
            EvidenceKind::Derived => "Derived",
            EvidenceKind::Heuristic => "Heuristic",
            EvidenceKind::Estimate => "Simulation / estimate",
        }
    }

    pub fn parse(s: &str) -> EvidenceKind {
        [
            EvidenceKind::Measured,
            EvidenceKind::Derived,
            EvidenceKind::Heuristic,
            EvidenceKind::Estimate,
        ]
        .into_iter()
        .find(|k| k.key() == s.trim().to_lowercase())
        .unwrap_or(EvidenceKind::Unclassified)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    User,
    Btfviewer,
    Ai,
}

impl Author {
    pub fn key(self) -> &'static str {
        match self {
            Author::User => "user",
            Author::Btfviewer => "btfviewer",
            Author::Ai => "ai",
        }
    }

    pub fn parse(s: &str) -> Option<Author> {
        [Author::User, Author::Btfviewer, Author::Ai]
            .into_iter()
            .find(|a| a.key() == s.trim().to_lowercase())
    }
}

// ------------------------------------------------------------------- data

/// A stable reference to something in the analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub kind: RefKind,
    pub label: String,
    /// `Finding`: the rule id.
    pub rule_id: Option<String>,
    /// `Metric`: the Statistics section or metric name.
    pub metric: Option<String>,
    /// `Entity`: a task or core.
    pub entity: Option<String>,
    /// `Range` / `Evidence`: the trace-time window.
    pub range: Option<(i64, i64)>,
    /// A single timestamp to jump to.
    pub time: Option<i64>,
}

impl Ref {
    fn bare(kind: RefKind, label: &str) -> Ref {
        Ref {
            kind,
            label: label.trim().to_string(),
            rule_id: None,
            metric: None,
            entity: None,
            range: None,
            time: None,
        }
    }

    pub fn finding(rule_id: &str, label: &str) -> Ref {
        Ref {
            rule_id: Some(rule_id.trim().to_string()),
            ..Ref::bare(RefKind::Finding, label)
        }
    }

    pub fn metric(name: &str, label: &str) -> Ref {
        Ref {
            metric: Some(name.trim().to_string()),
            ..Ref::bare(RefKind::Metric, label)
        }
    }

    pub fn entity(name: &str, label: &str) -> Ref {
        Ref {
            entity: Some(name.trim().to_string()),
            ..Ref::bare(RefKind::Entity, label)
        }
    }

    pub fn range(start: i64, end: i64, label: &str) -> Ref {
        Ref {
            range: Some((start, end)),
            ..Ref::bare(RefKind::Range, label)
        }
    }
}

/// Loosely-typed reference as read from a file, before [`Ref::normalize`].
#[derive(Debug, Clone, Default)]
pub struct RawRef {
    pub kind: String,
    pub label: String,
    pub rule_id: Option<String>,
    pub id: Option<String>,
    pub metric: Option<String>,
    pub entity: Option<String>,
    pub range: Option<(i64, i64)>,
    pub time: Option<i64>,
}

impl Ref {
    /// V1 `normalize_ref`: an unknown kind drops the reference; the label
    /// doubles as the metric/entity name when the specific field is absent.
    pub fn normalize(raw: &RawRef) -> Option<Ref> {
        let kind = RefKind::parse(&raw.kind)?;
        let label = raw.label.trim().to_string();
        let non_empty = |v: &Option<String>| v.as_deref().map(str::trim).map(String::from);
        let mut r = Ref::bare(kind, &label);
        match kind {
            RefKind::Finding => {
                r.rule_id = Some(
                    non_empty(&raw.rule_id)
                        .filter(|s| !s.is_empty())
                        .or_else(|| non_empty(&raw.id))
                        .unwrap_or_default(),
                )
            }
            RefKind::Metric => {
                r.metric = Some(
                    non_empty(&raw.metric)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| label.clone()),
                )
            }
            RefKind::Entity => {
                r.entity = Some(
                    non_empty(&raw.entity)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| label.clone()),
                )
            }
            RefKind::Range | RefKind::Evidence => {
                r.range = raw.range;
                r.time = raw.time;
            }
        }
        Some(r)
    }
}

/// A JSON-style number that remembers whether it was written as an integer
/// (`5`) or a float (`5.0`), so a card round-trips byte-for-byte.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

/// A structured evidence card: source data and provenance (immutable when
/// measured) kept apart from the editable explanation (the bookmark's note).
#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceCard {
    pub source: Source,
    pub kind: EvidenceKind,
    pub author: Author,
    pub trace_id: String,
    pub task: String,
    pub core: String,
    pub unit: String,
    pub hypothesis_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub value: Option<Num>,
    pub scope: Option<(i64, i64)>,
}

/// A card as read from a file, before [`normalize_evidence_card`].
#[derive(Debug, Clone, Default)]
pub struct RawCard {
    pub source: String,
    pub kind: String,
    pub author: String,
    pub trace_id: String,
    pub task: String,
    pub core: String,
    pub unit: String,
    pub hypothesis_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub value: Option<Num>,
    pub scope: Option<(i64, i64)>,
}

/// The source implied by the strongest measured reference (V1
/// `_measured_ref`), or `None`.
fn measured_source(refs: &[Ref]) -> Option<Source> {
    let has = |k: RefKind| refs.iter().any(|r| r.kind == k);
    if has(RefKind::Finding) {
        Some(Source::Findings)
    } else if has(RefKind::Metric) {
        Some(Source::Statistics)
    } else if has(RefKind::Range) || has(RefKind::Evidence) {
        Some(Source::Timeline)
    } else {
        None
    }
}

fn has_measured_ref(refs: &[Ref]) -> bool {
    refs.iter()
        .any(|r| r.kind.is_measured() || r.kind == RefKind::Evidence)
}

/// V1 `normalize_evidence_card`: coerces a raw card and enforces the
/// provenance rules — AI text is never `Measured`, and `Measured` needs a
/// measured reference (else it is downgraded to `Derived`).
pub fn normalize_evidence_card(raw: &RawCard, refs: &[Ref]) -> EvidenceCard {
    let source = Source::parse(&raw.source)
        .or_else(|| measured_source(refs))
        .unwrap_or(Source::User);
    let mut author = Author::parse(&raw.author).unwrap_or(if source == Source::Ai {
        Author::Ai
    } else {
        Author::User
    });
    if source == Source::Ai {
        author = Author::Ai;
    }
    let mut kind = EvidenceKind::parse(&raw.kind);
    if kind == EvidenceKind::Measured && (author == Author::Ai || !has_measured_ref_v1(refs)) {
        // Never label AI prose or an unreferenced claim as Measured.
        kind = if author != Author::Ai {
            EvidenceKind::Derived
        } else {
            EvidenceKind::Unclassified
        };
    }
    EvidenceCard {
        source,
        kind,
        author,
        trace_id: raw.trace_id.clone(),
        task: raw.task.clone(),
        core: raw.core.clone(),
        unit: raw.unit.clone(),
        hypothesis_id: raw.hypothesis_id.clone(),
        created_at: raw.created_at.clone(),
        updated_at: raw.updated_at.clone(),
        value: raw.value,
        scope: raw.scope,
    }
}

/// V1's `_measured_ref(refs)` is truthy for finding / metric / range /
/// evidence references.
fn has_measured_ref_v1(refs: &[Ref]) -> bool {
    measured_source(refs).is_some() && has_measured_ref(refs)
}

/// Fields that a measured card never lets an edit change.
pub const PROTECTED_FIELDS: [&str; 9] = [
    "source", "kind", "author", "trace_id", "scope", "task", "core", "value", "unit",
];

/// V1 `guard_evidence_changes`: splits proposed field names into
/// `(allowed, rejected)`. On a measured card every protected field is
/// rejected; on any card an attempt to set `kind` to `measured` is rejected
/// unless it already is.
pub fn guard_evidence_changes<'a>(
    card: Option<&EvidenceCard>,
    proposed: &[(&'a str, &str)],
) -> (Vec<&'a str>, Vec<&'a str>) {
    let measured = card.is_some_and(|c| c.kind == EvidenceKind::Measured);
    let (mut allowed, mut rejected) = (Vec::new(), Vec::new());
    for &(field, value) in proposed {
        let promotes_to_measured =
            field == "kind" && value.trim().eq_ignore_ascii_case("measured") && !measured;
        if promotes_to_measured || (measured && PROTECTED_FIELDS.contains(&field)) {
            rejected.push(field);
        } else {
            allowed.push(field);
        }
    }
    (allowed, rejected)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub id: String,
    pub btype: BookmarkType,
    pub title: String,
    pub note: String,
    pub refs: Vec<Ref>,
    /// The canonical order key.
    pub seq: i64,
    pub evidence: Option<EvidenceCard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub relation: LinkRelation,
}

/// A fingerprint of the trace an investigation was made on, so a changed
/// trace is detected instead of silently mis-resolving references.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TraceIdentity {
    pub file: String,
    pub hash: String,
    pub time_scale: String,
    pub event_count: i64,
    pub span: Option<(i64, i64)>,
}

impl TraceIdentity {
    /// V1 `trace_identity`: SHA-256 (first 16 hex digits) over the time
    /// scale, span, counts and the first 200 sorted task keys.
    pub fn of(trace: &Trace, filename: &str) -> TraceIdentity {
        let scale = trace.meta.time_scale();
        let mut h = btf_core::format::sha256::Sha256::new();
        h.update(scale.as_bytes());
        h.update(
            format!(
                "|{}|{}|{}|{}",
                trace.time_min,
                trace.time_max,
                trace.segments.len(),
                trace.sti_events.len()
            )
            .as_bytes(),
        );
        let mut tasks: Vec<&str> = trace.tasks.iter().map(String::as_str).collect();
        tasks.sort_unstable();
        for name in tasks.into_iter().take(200) {
            h.update(b"|");
            h.update(name.as_bytes());
        }
        TraceIdentity {
            file: filename.to_string(),
            hash: btf_core::format::sha256::hex(&h.finalize())[..16].to_string(),
            time_scale: scale.to_string(),
            event_count: (trace.segments.len() + trace.sti_events.len()) as i64,
            span: Some((trace.time_min, trace.time_max)),
        }
    }
}

/// A unit of forward-compatible data this version doesn't model: kept as
/// compact JSON text so it round-trips.
pub type Extra = Vec<(String, String)>;

#[derive(Debug, Clone, PartialEq)]
pub struct Investigation {
    pub title: String,
    pub trace_identity: TraceIdentity,
    pub analysis_range: Option<(i64, i64)>,
    pub bookmarks: Vec<Bookmark>,
    pub links: Vec<Link>,
    pub conclusion: String,
    pub unresolved_questions: Vec<String>,
    pub status: Status,
    pub updated_at: String,
    pub next_seq: i64,
    /// Unknown top-level keys, preserved for forward compatibility.
    pub extra: Extra,
}

/// A finding as the notebook seeds from it (V1 passes finding dicts).
#[derive(Debug, Clone, Default)]
pub struct FindingInput {
    pub id: String,
    pub rule_id: String,
    pub title: String,
    pub observation: String,
    pub text: String,
    /// `info` | `warning` | `error`.
    pub severity: String,
    pub entities: Vec<String>,
    pub affected_range: Option<(i64, i64)>,
    /// The Statistics section to inspect next.
    pub inspect: String,
}

fn slug(text: &str, used: &mut HashSet<String>, prefix: &str) -> String {
    let mut base = String::new();
    let mut last_dash = true; // strips leading dashes
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
            last_dash = false;
        } else if !last_dash {
            base.push('-');
            last_dash = true;
        }
    }
    let base: String = base.trim_matches('-').chars().take(40).collect();
    let base = base.trim_matches('-');
    let base = if base.is_empty() { prefix } else { base };
    let mut cand = base.to_string();
    let mut n = 2;
    while used.contains(&cand) {
        cand = format!("{base}-{n}");
        n += 1;
    }
    used.insert(cand.clone());
    cand
}

impl Investigation {
    /// V1 `new_investigation`.
    pub fn new(title: &str, identity: TraceIdentity, range: Option<(i64, i64)>) -> Investigation {
        Investigation {
            title: title.trim().to_string(),
            trace_identity: identity,
            analysis_range: range,
            bookmarks: Vec::new(),
            links: Vec::new(),
            conclusion: String::new(),
            unresolved_questions: Vec::new(),
            status: Status::Open,
            updated_at: String::new(),
            next_seq: 1,
            extra: Vec::new(),
        }
    }

    fn used_ids(&self) -> HashSet<String> {
        self.bookmarks.iter().map(|b| b.id.clone()).collect()
    }

    /// V1 `add_bookmark`; returns the new bookmark's id.
    pub fn add_bookmark(
        &mut self,
        btype: BookmarkType,
        title: &str,
        note: &str,
        refs: Vec<Ref>,
        bookmark_id: &str,
        evidence: Option<RawCard>,
    ) -> String {
        let mut used = self.used_ids();
        let wanted = bookmark_id.trim();
        let id = if wanted.is_empty() || used.contains(wanted) {
            slug(&format!("{}-{title}", btype.key()), &mut used, "bm")
        } else {
            wanted.to_string()
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        let title = title.trim();
        let card = evidence
            .filter(|_| btype.is_evidence())
            .map(|raw| normalize_evidence_card(&raw, &refs));
        self.bookmarks.push(Bookmark {
            id: id.clone(),
            btype,
            title: if title.is_empty() {
                btype.label().to_string()
            } else {
                title.to_string()
            },
            note: note.to_string(),
            refs,
            seq,
            evidence: card,
        });
        id
    }

    /// V1 `add_evidence`: a bookmark carrying a structured evidence card.
    #[allow(clippy::too_many_arguments)]
    pub fn add_evidence(
        &mut self,
        title: &str,
        note: &str,
        role: BookmarkType,
        card: RawCard,
        refs: Vec<Ref>,
        bookmark_id: &str,
    ) -> String {
        let role = if role.is_evidence() {
            role
        } else {
            BookmarkType::Supporting
        };
        self.add_bookmark(role, title, note, refs, bookmark_id, Some(card))
    }

    /// Records an AI answer the user chose to keep. It is always a
    /// *hypothesis* (never evidence, never Measured) and its title carries
    /// [`AI_SUGGESTION_PREFIX`], so the provenance survives save/load and
    /// export without a schema change.
    pub fn add_ai_suggestion(&mut self, subject: &str, text: &str, refs: Vec<Ref>) -> String {
        let subject = subject.trim();
        let title = format!(
            "{AI_SUGGESTION_PREFIX}{}",
            if subject.is_empty() {
                "unverified interpretation"
            } else {
                subject
            }
        );
        self.add_bookmark(
            BookmarkType::Hypothesis,
            &title,
            text.trim(),
            refs,
            "",
            None,
        )
    }

    pub fn bookmark(&self, id: &str) -> Option<&Bookmark> {
        self.bookmarks.iter().find(|b| b.id == id)
    }

    /// V1 `update_evidence_explanation`: edits *only* the note.
    pub fn update_evidence_explanation(&mut self, id: &str, note: &str, updated_at: &str) {
        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.id == id) {
            b.note = note.to_string();
            if let (Some(card), false) = (b.evidence.as_mut(), updated_at.is_empty()) {
                card.updated_at = updated_at.to_string();
            }
        }
    }

    pub fn update_title(&mut self, id: &str, title: &str) {
        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.id == id) {
            let t = title.trim();
            if !t.is_empty() {
                b.title = t.to_string();
            }
        }
    }

    pub fn set_type(&mut self, id: &str, btype: BookmarkType) {
        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.id == id) {
            b.btype = btype;
        }
    }

    /// V1 `remove_bookmark`: also drops its links.
    pub fn remove_bookmark(&mut self, id: &str) {
        self.bookmarks.retain(|b| b.id != id);
        self.links.retain(|l| l.from != id && l.to != id);
    }

    /// V1 `move_bookmark`: swaps `seq` with the neighbour among `within`
    /// (or all) bookmarks, then re-sorts.
    pub fn move_bookmark(
        &mut self,
        id: &str,
        delta: i32,
        within: Option<fn(BookmarkType) -> bool>,
    ) {
        let mut sibs: Vec<usize> = (0..self.bookmarks.len())
            .filter(|&i| within.map_or(true, |f| f(self.bookmarks[i].btype)))
            .collect();
        sibs.sort_by(|&a, &b| {
            (self.bookmarks[a].seq, &self.bookmarks[a].id)
                .cmp(&(self.bookmarks[b].seq, &self.bookmarks[b].id))
        });
        let Some(pos) = sibs.iter().position(|&i| self.bookmarks[i].id == id) else {
            return;
        };
        let step: isize = match delta.signum() {
            1 => 1,
            -1 => -1,
            _ => return,
        };
        let npos = pos as isize + step;
        if npos < 0 || npos as usize >= sibs.len() {
            return;
        }
        let (a, b) = (sibs[pos], sibs[npos as usize]);
        let (sa, mut sb) = (self.bookmarks[a].seq, self.bookmarks[b].seq);
        if sa == sb {
            sb = sa + step as i64;
        }
        self.bookmarks[a].seq = sb;
        self.bookmarks[b].seq = sa;
        self.bookmarks
            .sort_by(|x, y| (x.seq, &x.id).cmp(&(y.seq, &y.id)));
    }

    /// V1 `link_bookmarks`: both ends must exist and differ; re-linking an
    /// existing pair only changes its relation.
    pub fn link(&mut self, from: &str, to: &str, relation: LinkRelation) {
        let ids = self.used_ids();
        if from == to || !ids.contains(from) || !ids.contains(to) {
            return;
        }
        if let Some(l) = self.links.iter_mut().find(|l| l.from == from && l.to == to) {
            l.relation = relation;
        } else {
            self.links.push(Link {
                from: from.to_string(),
                to: to.to_string(),
                relation,
            });
        }
    }

    pub fn unlink(&mut self, from: &str, to: &str) {
        self.links.retain(|l| !(l.from == from && l.to == to));
    }

    pub fn set_conclusion(&mut self, text: &str) {
        self.conclusion = text.trim().to_string();
    }

    pub fn add_question(&mut self, text: &str) {
        let q = text.trim();
        if !q.is_empty() && !self.unresolved_questions.iter().any(|x| x == q) {
            self.unresolved_questions.push(q.to_string());
        }
    }

    pub fn remove_question(&mut self, text: &str) {
        self.unresolved_questions.retain(|q| q != text.trim());
    }

    pub fn set_status(&mut self, status: Status, updated_at: &str) {
        self.status = status;
        if !updated_at.is_empty() {
            self.updated_at = updated_at.to_string();
        }
    }

    /// Stamps the caller's clock (kept pure: no clock in here).
    pub fn touch(&mut self, updated_at: &str) {
        self.updated_at = updated_at.to_string();
    }

    /// V1 `derive_status` (never `Closed`: closing is an explicit act).
    pub fn derive_status(&self) -> Status {
        let has = |t: BookmarkType| self.bookmarks.iter().any(|b| b.btype == t);
        let has_evidence = has(BookmarkType::Supporting) || has(BookmarkType::Verification);
        if !self.conclusion.trim().is_empty() || has(BookmarkType::Conclusion) {
            Status::ReadyToConclude
        } else if (has(BookmarkType::Hypothesis) && !has_evidence)
            || !self.unresolved_questions.is_empty()
        {
            Status::NeedsEvidence
        } else {
            Status::Open
        }
    }

    // ---------------------------------------------------------- projection

    fn hypothesis_status(&self, id: &str) -> &'static str {
        let rels: HashSet<LinkKey> = self
            .links
            .iter()
            .filter(|l| l.to == id || l.from == id)
            .map(|l| LinkKey(l.relation))
            .collect();
        let has = |r: LinkRelation| rels.contains(&LinkKey(r));
        if has(LinkRelation::Contradicts) {
            "contradicted"
        } else if has(LinkRelation::Supports) || has(LinkRelation::Verifies) {
            "supported"
        } else {
            "open"
        }
    }

    /// V1 `investigation_sections`: the six report sections, in order,
    /// purely derived from stored fields (`stale` optionally from
    /// [`Self::broken_references`]).
    pub fn sections(&self, broken: Option<&BrokenReferences>) -> Vec<Section> {
        let stale_ids: HashSet<&str> = broken
            .map(|b| b.issues.iter().map(|i| i.bookmark_id.as_str()).collect())
            .unwrap_or_default();
        let mut scope = Vec::new();
        let id = &self.trace_identity;
        if !id.file.is_empty() {
            scope.push(SectionItem::text("trace", &id.file));
        }
        scope.push(SectionItem::text(
            "range",
            &self
                .analysis_range
                .map_or("Full trace".to_string(), |(a, b)| format!("{a}–{b}")),
        ));
        if !id.time_scale.is_empty() {
            scope.push(SectionItem::text("unit", &id.time_scale));
        }
        let mut hypotheses = Vec::new();
        let mut evidence = Vec::new();
        let mut open_checks: Vec<SectionItem> = self
            .unresolved_questions
            .iter()
            .map(|q| SectionItem::text("question", q))
            .collect();
        let mut conclusion = Vec::new();
        if !self.conclusion.trim().is_empty() {
            conclusion.push(SectionItem::text("verdict", &self.conclusion));
        }
        let mut verified = 0usize;
        for b in &self.bookmarks {
            let base = |kind: &str| SectionItem {
                kind: kind.to_string(),
                bookmark_id: Some(b.id.clone()),
                text: b.title.clone(),
                note: b.note.clone(),
                ..SectionItem::default()
            };
            match b.btype {
                BookmarkType::Hypothesis => hypotheses.push(SectionItem {
                    status: Some(self.hypothesis_status(&b.id).to_string()),
                    ..base("hypothesis")
                }),
                BookmarkType::Verification => {
                    verified += 1;
                    open_checks.push(base("verification"));
                }
                BookmarkType::Conclusion => conclusion.push(base("verdict")),
                t if t.is_evidence() => {
                    let stale = stale_ids.contains(b.id.as_str())
                        || broken.is_some_and(|x| x.stale_trace) && !nav_targets(b).is_empty();
                    evidence.push(SectionItem {
                        role: Some(
                            match t {
                                BookmarkType::Supporting => "supporting",
                                BookmarkType::Contradicting => "contradicting",
                                _ => "observation",
                            }
                            .to_string(),
                        ),
                        stale,
                        card: b.evidence.clone(),
                        ..base("evidence")
                    });
                }
                _ => {}
            }
        }
        conclusion.push(SectionItem::text(
            "verification_state",
            &if verified > 0 {
                format!("{verified} verification step(s) recorded")
            } else {
                "No verification steps recorded".to_string()
            },
        ));
        let question = if self.title.is_empty() {
            Vec::new()
        } else {
            vec![SectionItem::text("", &self.title)]
        };
        [
            ("question", "Question", question),
            ("scope", "Scope", scope),
            ("hypotheses", "Hypotheses", hypotheses),
            ("evidence", "Evidence", evidence),
            ("open_checks", "Open checks", open_checks),
            ("conclusion", "Conclusion", conclusion),
        ]
        .into_iter()
        .map(|(id, title, items)| Section { id, title, items })
        .collect()
    }

    /// V1 `detect_broken_references`.
    pub fn broken_references(&self, ctx: &ResolveContext) -> BrokenReferences {
        let mut issues = Vec::new();
        let stale_trace = !self.trace_identity.hash.is_empty()
            && ctx
                .identity
                .as_ref()
                .is_some_and(|c| !c.hash.is_empty() && c.hash != self.trace_identity.hash);
        let span = ctx.identity.as_ref().and_then(|i| i.span).or(ctx.span);
        let in_range = |r: Option<(i64, i64)>| match (r, span) {
            (Some((a, b)), Some((s, e))) => a >= s && b <= e,
            _ => true,
        };
        for b in &self.bookmarks {
            for (i, r) in b.refs.iter().enumerate() {
                let mut reason = String::new();
                match r.kind {
                    RefKind::Finding => {
                        let rule = r.rule_id.as_deref().unwrap_or("");
                        if !ctx.rule_ids.is_empty() && !ctx.rule_ids.contains(rule) {
                            reason = format!("rule '{rule}' is no longer produced");
                        }
                    }
                    RefKind::Entity => {
                        let ent = r.entity.as_deref().unwrap_or("");
                        if !ctx.entities.is_empty()
                            && !ctx.entities.contains(ent)
                            && !ctx.entities.contains(entity_bare(ent).as_str())
                        {
                            reason = format!("entity '{ent}' is not in the trace");
                        }
                    }
                    RefKind::Range | RefKind::Evidence => {
                        if !in_range(r.range) {
                            reason = "time range falls outside the trace span".into();
                        }
                        // V1 checks the timestamp second, so it wins.
                        if let (Some(t), Some((s, e))) = (r.time, span) {
                            if !(s <= t && t <= e) {
                                reason = "timestamp falls outside the trace span".into();
                            }
                        }
                    }
                    RefKind::Metric => {}
                }
                if !reason.is_empty() {
                    issues.push(BrokenRef {
                        bookmark_id: b.id.clone(),
                        ref_index: i,
                        kind: r.kind,
                        reason,
                    });
                }
            }
        }
        BrokenReferences {
            stale_trace,
            issues,
        }
    }

    /// V1 `conclusion_evidence_chains`: for each conclusion, everything
    /// that backs it — via a link in either direction, or a shared stable
    /// reference (finding / metric / entity), transitively.
    pub fn conclusion_chains(&self) -> Vec<Chain> {
        let idx: HashMap<&str, usize> = self
            .bookmarks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.as_str(), i))
            .collect();
        let mut adj: Vec<HashSet<usize>> = vec![HashSet::new(); self.bookmarks.len()];
        for l in &self.links {
            if let (Some(&a), Some(&b)) = (idx.get(l.from.as_str()), idx.get(l.to.as_str())) {
                adj[a].insert(b);
                adj[b].insert(a);
            }
        }
        let keys: Vec<HashSet<(&str, &str)>> = self
            .bookmarks
            .iter()
            .map(|b| {
                b.refs
                    .iter()
                    .filter_map(|r| match r.kind {
                        RefKind::Finding => r
                            .rule_id
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| ("finding", s)),
                        RefKind::Metric => r
                            .metric
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| ("metric", s)),
                        RefKind::Entity => r
                            .entity
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| ("entity", s)),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        for a in 0..keys.len() {
            for b in 0..keys.len() {
                if a != b && !keys[a].is_disjoint(&keys[b]) {
                    adj[a].insert(b);
                }
            }
        }
        let mut out = Vec::new();
        for (ci, c) in self.bookmarks.iter().enumerate() {
            if c.btype != BookmarkType::Conclusion {
                continue;
            }
            let mut seen: HashSet<usize> = HashSet::from([ci]);
            let mut queue: VecDeque<usize> = {
                let mut n: Vec<usize> = adj[ci].iter().copied().collect();
                n.sort_unstable();
                n.into()
            };
            let mut support = Vec::new();
            while let Some(n) = queue.pop_front() {
                if !seen.insert(n) {
                    continue;
                }
                support.push(ChainLink {
                    id: self.bookmarks[n].id.clone(),
                    btype: self.bookmarks[n].btype,
                    title: self.bookmarks[n].title.clone(),
                });
                let mut next: Vec<usize> = adj[n].iter().copied().collect();
                next.sort_unstable();
                queue.extend(next);
            }
            // Facts before interpretations, then by id.
            support.sort_by(|a, b| {
                let interp = |t: BookmarkType| {
                    matches!(t, BookmarkType::Hypothesis | BookmarkType::Conclusion)
                };
                (interp(a.btype), &a.id).cmp(&(interp(b.btype), &b.id))
            });
            out.push(Chain {
                conclusion_id: c.id.clone(),
                title: c.title.clone(),
                grounded: !support.is_empty(),
                evidence: support,
            });
        }
        out
    }

    /// V1 `scaffold_investigation_from_findings`: every actionable finding
    /// becomes an Observation with stable refs (finding, entities, range,
    /// metric); an empty notebook also gets a Hypothesis and a Verification
    /// stub. Findings already referenced are skipped, so re-running is safe.
    pub fn scaffold_from_findings(
        &mut self,
        findings: &[FindingInput],
        cursor_range: Option<(i64, i64)>,
        limit: usize,
        include_info: bool,
    ) {
        let was_empty = self.bookmarks.is_empty();
        let mut already: HashSet<String> = self
            .bookmarks
            .iter()
            .flat_map(|b| b.refs.iter())
            .filter(|r| r.kind == RefKind::Finding)
            .filter_map(|r| r.rule_id.clone())
            .collect();
        let mut rows: Vec<&FindingInput> = findings
            .iter()
            .filter(|f| {
                include_info
                    || (if f.severity.is_empty() {
                        "info"
                    } else {
                        &f.severity
                    }) != "info"
            })
            .collect();
        rows.sort_by_key(|f| severity_rank(&f.severity)); // stable
        let mut added = 0;
        for f in rows {
            if added >= limit {
                break;
            }
            let rule = if f.rule_id.is_empty() {
                &f.id
            } else {
                &f.rule_id
            };
            if rule.is_empty() || already.contains(rule.as_str()) {
                continue;
            }
            already.insert(rule.clone());
            let title = if f.title.is_empty() {
                rule.as_str()
            } else {
                f.title.as_str()
            };
            let mut refs = vec![Ref::finding(rule, title)];
            refs.extend(f.entities.iter().map(|e| Ref::entity(e, e)));
            if let Some((a, b)) = f.affected_range.or(cursor_range) {
                refs.push(Ref::range(a, b, "evidence window"));
            }
            if !f.inspect.trim().is_empty() {
                refs.push(Ref::metric(f.inspect.trim(), f.inspect.trim()));
            }
            let title = if f.title.is_empty() && !f.observation.is_empty() {
                &f.observation
            } else {
                title
            };
            let note = if f.text.is_empty() {
                &f.observation
            } else {
                &f.text
            };
            self.add_bookmark(BookmarkType::Observation, title, note, refs, "", None);
            added += 1;
        }
        if was_empty {
            self.add_bookmark(
                BookmarkType::Hypothesis,
                "Likely cause — edit this",
                "What single explanation best fits the observations above? Link the observations that support it.",
                Vec::new(),
                "",
                None,
            );
            self.add_bookmark(
                BookmarkType::Verification,
                "How to confirm — edit this",
                "Which measurement, cursor window, or experiment would confirm or rule out the hypothesis?",
                Vec::new(),
                "",
                None,
            );
        }
    }
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "error" => 0,
        "warning" => 1,
        "info" => 2,
        _ => 3,
    }
}

/// Hashable wrapper so link relations can go in a set.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LinkKey(LinkRelation);

impl std::hash::Hash for LinkRelation {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

/// V1 `_entity_bare`: `Worker[8]`, `[0/1]Worker`, `Worker(0x9)` and the
/// merge key `\0 1 \0Worker` all reduce to `Worker`.
pub fn entity_bare(name: &str) -> String {
    let mut s = name;
    if s.starts_with('\0') {
        if let Some(j) = s.rfind('\0').filter(|&j| j > 0) {
            s = &s[j + 1..];
        }
    }
    // Leading `[...]`.
    if s.starts_with('[') {
        if let Some(end) = s.find(']') {
            s = &s[end + 1..];
        }
    }
    // Trailing `[...]` or `(...)` with no closing bracket inside.
    let t = s.trim_end();
    let cut = |open: char, close: char| -> Option<usize> {
        t.ends_with(close)
            .then(|| {
                t.rfind(open)
                    .filter(|&i| !t[i + 1..t.len() - 1].contains([')', ']']))
            })
            .flatten()
    };
    let end = cut('[', ']').or_else(|| cut('(', ')')).unwrap_or(s.len());
    s[..end.min(s.len())].trim().to_string()
}

/// Navigation targets an evidence bookmark resolves to (V1
/// `evidence_nav_targets`): a time to jump to, a range, a Statistics
/// metric, a finding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavTargets {
    pub jump: Option<i64>,
    pub range: Option<(i64, i64)>,
    pub stats_metric: Option<String>,
    pub finding: Option<String>,
}

impl NavTargets {
    pub fn is_empty(&self) -> bool {
        *self == NavTargets::default()
    }
}

pub fn nav_targets(b: &Bookmark) -> NavTargets {
    let mut out = NavTargets::default();
    for r in &b.refs {
        if out.jump.is_none() {
            out.jump = r.time;
        }
        if out.range.is_none() {
            out.range = r.range;
        }
        if r.kind == RefKind::Metric && out.stats_metric.is_none() {
            out.stats_metric = r.metric.clone().filter(|m| !m.is_empty());
        }
        if r.kind == RefKind::Finding && out.finding.is_none() {
            out.finding = r.rule_id.clone().filter(|m| !m.is_empty());
        }
    }
    out
}

/// What references are checked against.
#[derive(Debug, Clone, Default)]
pub struct ResolveContext {
    pub rule_ids: HashSet<String>,
    /// Every accepted spelling of every task/core (decorated and bare).
    pub entities: HashSet<String>,
    pub identity: Option<TraceIdentity>,
    pub span: Option<(i64, i64)>,
}

impl ResolveContext {
    /// Vocabulary and identity from a loaded trace (V1
    /// `_entity_vocabulary`): merge keys, raw names and bare names of tasks,
    /// plus core names.
    pub fn from_trace(trace: &Trace, filename: &str, rule_ids: &[&str]) -> ResolveContext {
        let mut entities = HashSet::new();
        let mut add = |e: &str| {
            entities.insert(e.to_string());
            let bare = entity_bare(e);
            if !bare.is_empty() {
                entities.insert(bare);
            }
        };
        if trace.task_repr.is_empty() {
            trace.tasks.iter().for_each(|mk| add(mk));
        } else {
            for (mk, raw) in &trace.task_repr {
                add(mk);
                add(raw);
            }
        }
        for c in &trace.core_names {
            entities.insert(c.clone());
        }
        ResolveContext {
            rule_ids: rule_ids.iter().map(|s| s.to_string()).collect(),
            entities,
            identity: Some(TraceIdentity::of(trace, filename)),
            span: Some((trace.time_min, trace.time_max)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenRef {
    pub bookmark_id: String,
    pub ref_index: usize,
    pub kind: RefKind,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrokenReferences {
    /// The trace fingerprint differs from the one saved.
    pub stale_trace: bool,
    pub issues: Vec<BrokenRef>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SectionItem {
    pub kind: String,
    pub bookmark_id: Option<String>,
    pub text: String,
    pub note: String,
    pub status: Option<String>,
    pub role: Option<String>,
    pub stale: bool,
    pub card: Option<EvidenceCard>,
}

impl SectionItem {
    fn text(kind: &str, text: &str) -> SectionItem {
        SectionItem {
            kind: kind.to_string(),
            text: text.to_string(),
            ..SectionItem::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub id: &'static str,
    pub title: &'static str,
    pub items: Vec<SectionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainLink {
    pub id: String,
    pub btype: BookmarkType,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    pub conclusion_id: String,
    pub title: String,
    pub evidence: Vec<ChainLink>,
    /// Whether anything backs the conclusion.
    pub grounded: bool,
}

// ----------------------------------------------------------- loading (raw)

#[derive(Debug, Clone, Default)]
pub struct RawBookmark {
    pub id: String,
    pub btype: String,
    pub title: String,
    pub note: String,
    pub refs: Vec<RawRef>,
    pub seq: i64,
    pub evidence: Option<RawCard>,
}

#[derive(Debug, Clone, Default)]
pub struct RawLink {
    pub from: String,
    pub to: String,
    pub relation: String,
}

/// An investigation as read from a file, before [`Investigation::from_raw`]
/// coerces it (V1 `load_investigation`).
#[derive(Debug, Clone, Default)]
pub struct RawInvestigation {
    pub title: String,
    pub trace_identity: TraceIdentity,
    pub analysis_range: Option<(i64, i64)>,
    pub bookmarks: Vec<RawBookmark>,
    pub links: Vec<RawLink>,
    pub conclusion: String,
    pub unresolved_questions: Vec<String>,
    pub status: String,
    pub updated_at: String,
    pub extra: Extra,
}

impl Investigation {
    /// V1 `load_investigation` + `migrate_investigation`: dedupes ids,
    /// orders by `seq`, drops dangling/duplicate/self links, wraps legacy
    /// evidence bookmarks in a provenance card (conservatively — never
    /// retroactively AI-attributed) and derives a status when none is
    /// stored.
    pub fn from_raw(raw: RawInvestigation) -> Investigation {
        let mut used: HashSet<String> = HashSet::new();
        let mut bookmarks: Vec<Bookmark> = Vec::new();
        let mut max_seq = 0i64;
        for b in &raw.bookmarks {
            let btype = BookmarkType::parse(&b.btype);
            let wanted = b.id.trim();
            let id = if wanted.is_empty() || used.contains(wanted) {
                slug(&format!("{}-{}", btype.key(), b.title), &mut used, "bm")
            } else {
                used.insert(wanted.to_string());
                wanted.to_string()
            };
            max_seq = max_seq.max(b.seq);
            let refs: Vec<Ref> = b.refs.iter().filter_map(Ref::normalize).collect();
            let title = b.title.trim();
            let evidence = b
                .evidence
                .as_ref()
                .filter(|_| btype.is_evidence())
                .map(|c| normalize_evidence_card(c, &refs));
            bookmarks.push(Bookmark {
                id,
                btype,
                title: if title.is_empty() {
                    btype.label().to_string()
                } else {
                    title.to_string()
                },
                note: b.note.clone(),
                seq: if b.seq != 0 {
                    b.seq
                } else {
                    bookmarks.len() as i64 + 1
                },
                refs,
                evidence,
            });
        }
        bookmarks.sort_by(|a, b| (a.seq, &a.id).cmp(&(b.seq, &b.id)));
        let ids: HashSet<&str> = bookmarks.iter().map(|b| b.id.as_str()).collect();
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        let mut links = Vec::new();
        for l in &raw.links {
            let (a, b) = (l.from.as_str(), l.to.as_str());
            if ids.contains(a) && ids.contains(b) && a != b && seen.insert((a, b)) {
                links.push(Link {
                    from: a.to_string(),
                    to: b.to_string(),
                    relation: LinkRelation::parse(&l.relation),
                });
            }
        }
        let mut inv = Investigation {
            title: raw.title.trim().to_string(),
            trace_identity: raw.trace_identity,
            analysis_range: raw.analysis_range,
            bookmarks,
            links,
            conclusion: raw.conclusion.trim().to_string(),
            unresolved_questions: raw
                .unresolved_questions
                .iter()
                .map(|q| q.trim().to_string())
                .filter(|q| !q.is_empty())
                .collect(),
            status: Status::Open,
            updated_at: raw.updated_at,
            next_seq: (max_seq + 1).max(1),
            extra: raw.extra,
        };
        // migrate: wrap legacy evidence bookmarks in a provenance card.
        let trace_id = inv.trace_identity.hash.clone();
        for b in &mut inv.bookmarks {
            if b.btype.is_evidence() && b.evidence.is_none() {
                let src = measured_source(&b.refs).unwrap_or(Source::User);
                b.evidence = Some(normalize_evidence_card(
                    &RawCard {
                        source: src.label().to_string(),
                        kind: if src != Source::User { "measured" } else { "" }.to_string(),
                        author: "user".into(),
                        trace_id: trace_id.clone(),
                        ..RawCard::default()
                    },
                    &b.refs,
                ));
            }
        }
        inv.status = Status::parse(&raw.status).unwrap_or_else(|| inv.derive_status());
        inv
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv() -> Investigation {
        Investigation::new("Why is Med late?", TraceIdentity::default(), None)
    }

    #[test]
    fn ai_suggestions_are_hypotheses_without_evidence_cards() {
        let mut i = inv();
        let id = i.add_ai_suggestion(
            "Explain finding — CPU hog",
            "  Probably a busy loop.\nConfidence: low  ",
            vec![Ref::finding("cpu_hog", "CPU hog")],
        );
        let b = i.bookmark(&id).unwrap();
        assert_eq!(b.btype, BookmarkType::Hypothesis);
        assert!(b.evidence.is_none(), "AI text is never an evidence card");
        assert_eq!(b.title, "AI suggestion: Explain finding — CPU hog");
        assert!(is_ai_suggestion(&b.title));
        assert_eq!(b.note, "Probably a busy loop.\nConfidence: low");
        let blank = i.add_ai_suggestion(" ", "x", Vec::new());
        assert_eq!(
            i.bookmark(&blank).unwrap().title,
            "AI suggestion: unverified interpretation"
        );
        assert!(!is_ai_suggestion("Hypothesis"));
    }

    #[test]
    fn ids_are_unique_slugs_and_seq_is_monotonic() {
        let mut i = inv();
        let a = i.add_bookmark(
            BookmarkType::Observation,
            "CPU spike!",
            "",
            vec![],
            "",
            None,
        );
        let b = i.add_bookmark(
            BookmarkType::Observation,
            "CPU spike!",
            "",
            vec![],
            "",
            None,
        );
        let c = i.add_bookmark(BookmarkType::Hypothesis, "", "", vec![], "custom", None);
        let d = i.add_bookmark(BookmarkType::Hypothesis, "x", "", vec![], "custom", None);
        assert_eq!(a, "observation-cpu-spike");
        assert_eq!(b, "observation-cpu-spike-2");
        assert_eq!(c, "custom");
        assert_ne!(d, "custom", "a taken id is not reused");
        assert_eq!(
            i.bookmarks[2].title, "Hypothesis",
            "empty title falls back to the type label"
        );
        assert_eq!(
            i.bookmarks.iter().map(|b| b.seq).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(slug("", &mut HashSet::new(), "bm"), "bm");
        assert_eq!(slug("--A  b--", &mut HashSet::new(), "bm"), "a-b");
    }

    #[test]
    fn provenance_rules_cannot_be_forged() {
        let refs = [Ref::finding("load_imbalance", "x")];
        let raw = |source: &str, kind: &str, author: &str| RawCard {
            source: source.into(),
            kind: kind.into(),
            author: author.into(),
            ..RawCard::default()
        };
        // Measured + a finding ref, by the user: kept.
        let ok = normalize_evidence_card(&raw("", "measured", "user"), &refs);
        assert_eq!(
            (ok.kind, ok.source),
            (EvidenceKind::Measured, Source::Findings)
        );
        // Measured without a measured reference: downgraded to Derived.
        let bare = normalize_evidence_card(&raw("", "measured", "user"), &[]);
        assert_eq!(
            (bare.kind, bare.source),
            (EvidenceKind::Derived, Source::User)
        );
        // AI can never be Measured, even with a reference; and it is forced to AI author.
        let ai = normalize_evidence_card(&raw("AI suggestion", "measured", "user"), &refs);
        assert_eq!(
            (ai.kind, ai.author),
            (EvidenceKind::Unclassified, Author::Ai)
        );
        let ai2 = normalize_evidence_card(&raw("", "measured", "ai"), &refs);
        assert_eq!(ai2.kind, EvidenceKind::Unclassified);
        // An entity-only reference is not measured output.
        let ent =
            normalize_evidence_card(&raw("", "measured", "user"), &[Ref::entity("Med", "Med")]);
        assert_eq!(ent.kind, EvidenceKind::Derived);
        // Unknown vocabulary falls back safely.
        let junk = normalize_evidence_card(&raw("Nowhere", "wild", "robot"), &[]);
        assert_eq!(
            (junk.source, junk.kind, junk.author),
            (Source::User, EvidenceKind::Unclassified, Author::User)
        );
    }

    #[test]
    fn a_measured_card_protects_its_source_fields() {
        let measured = normalize_evidence_card(
            &RawCard {
                kind: "measured".into(),
                ..RawCard::default()
            },
            &[Ref::metric("Blocking", "Blocking")],
        );
        assert_eq!(measured.kind, EvidenceKind::Measured);
        let (ok, rejected) = guard_evidence_changes(
            Some(&measured),
            &[
                ("note", "new text"),
                ("value", "9"),
                ("kind", "derived"),
                ("hypothesis_id", "h1"),
                ("unit", "us"),
            ],
        );
        assert_eq!(ok, ["note", "hypothesis_id"]);
        assert_eq!(rejected, ["value", "kind", "unit"]);
        // On a non-measured card, everything but promoting to measured is allowed.
        let derived = normalize_evidence_card(&RawCard::default(), &[]);
        let (ok, rejected) =
            guard_evidence_changes(Some(&derived), &[("value", "1"), ("kind", "Measured")]);
        assert_eq!((ok, rejected), (vec!["value"], vec!["kind"]));
    }

    #[test]
    fn links_status_and_conclusion_chains() {
        let mut i = inv();
        let obs = i.add_bookmark(
            BookmarkType::Supporting,
            "Med blocked",
            "",
            vec![Ref::entity("Med", "Med")],
            "",
            None,
        );
        let hyp = i.add_bookmark(
            BookmarkType::Hypothesis,
            "Priority inversion",
            "",
            vec![],
            "",
            None,
        );
        let con = i.add_bookmark(
            BookmarkType::Conclusion,
            "Boost the mutex owner",
            "",
            vec![],
            "",
            None,
        );
        let other = i.add_bookmark(BookmarkType::Observation, "Unrelated", "", vec![], "", None);
        assert_eq!(
            i.derive_status(),
            Status::ReadyToConclude,
            "a conclusion bookmark"
        );
        i.link(&obs, &hyp, LinkRelation::Supports);
        i.link(&obs, &hyp, LinkRelation::Contradicts); // re-link changes the relation
        i.link(&hyp, &hyp, LinkRelation::Supports); // self-link ignored
        i.link(&hyp, "ghost", LinkRelation::Supports); // dangling ignored
        assert_eq!(i.links.len(), 1);
        assert_eq!(i.links[0].relation, LinkRelation::Contradicts);
        i.link(&hyp, &con, LinkRelation::Concludes);
        let chains = i.conclusion_chains();
        assert_eq!(chains.len(), 1);
        let ids: Vec<_> = chains[0].evidence.iter().map(|e| e.id.as_str()).collect();
        assert!(
            ids.contains(&obs.as_str())
                && ids.contains(&hyp.as_str())
                && !ids.contains(&other.as_str())
        );
        assert!(chains[0].grounded);
        // Facts sort before interpretations.
        assert_eq!(chains[0].evidence[0].id, obs);
        // Removing a bookmark removes its links.
        i.remove_bookmark(&hyp);
        assert!(i.links.is_empty());
        // An unlinked conclusion is not grounded.
        assert!(!i.conclusion_chains()[0].grounded);
    }

    #[test]
    fn a_shared_stable_reference_grounds_a_conclusion_without_a_link() {
        let mut i = inv();
        i.add_bookmark(
            BookmarkType::Observation,
            "seen",
            "",
            vec![Ref::finding("thrashing", "t")],
            "",
            None,
        );
        i.add_bookmark(
            BookmarkType::Conclusion,
            "so",
            "",
            vec![Ref::finding("thrashing", "t")],
            "",
            None,
        );
        let chains = i.conclusion_chains();
        assert!(chains[0].grounded);
    }

    #[test]
    fn move_swaps_seq_within_a_sibling_group() {
        let mut i = inv();
        let a = i.add_bookmark(BookmarkType::Observation, "a", "", vec![], "", None);
        let h = i.add_bookmark(BookmarkType::Hypothesis, "h", "", vec![], "", None);
        let b = i.add_bookmark(BookmarkType::Supporting, "b", "", vec![], "", None);
        i.move_bookmark(&b, -1, Some(BookmarkType::is_evidence));
        // b stepped over `a` only (the hypothesis is not an evidence sibling).
        let order: Vec<_> = i.bookmarks.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(order, [b.as_str(), h.as_str(), a.as_str()]);
        i.move_bookmark(&b, -1, Some(BookmarkType::is_evidence)); // already first: no-op
        assert_eq!(i.bookmarks[0].id, b);
    }

    #[test]
    fn sections_separate_facts_hypotheses_and_open_checks() {
        let mut i = inv();
        i.add_bookmark(
            BookmarkType::Supporting,
            "fact",
            "n",
            vec![Ref::range(10, 20, "w")],
            "",
            None,
        );
        let h = i.add_bookmark(BookmarkType::Hypothesis, "guess", "", vec![], "", None);
        i.add_bookmark(BookmarkType::Verification, "check", "", vec![], "", None);
        i.add_question("Does it repeat?");
        i.link(&i.bookmarks[0].id.clone(), &h, LinkRelation::Supports);
        i.set_conclusion("  done  ");
        let s = i.sections(None);
        let ids: Vec<_> = s.iter().map(|x| x.id).collect();
        assert_eq!(
            ids,
            [
                "question",
                "scope",
                "hypotheses",
                "evidence",
                "open_checks",
                "conclusion"
            ]
        );
        assert_eq!(s[0].items[0].text, "Why is Med late?");
        assert_eq!(s[1].items.last().unwrap().text, "Full trace");
        assert_eq!(s[2].items[0].status.as_deref(), Some("supported"));
        assert_eq!(s[3].items[0].role.as_deref(), Some("supporting"));
        assert_eq!(
            s[4].items.len(),
            2,
            "the question and the verification step"
        );
        assert_eq!(s[5].items[0].text, "done");
        assert_eq!(
            s[5].items.last().unwrap().text,
            "1 verification step(s) recorded"
        );
    }

    #[test]
    fn broken_references_are_detected_not_hidden() {
        let mut i = inv();
        i.trace_identity.hash = "aaaa".into();
        i.add_bookmark(
            BookmarkType::Supporting,
            "x",
            "",
            vec![
                Ref::finding("gone_rule", "g"),
                Ref::entity("Worker[8]", "w"),
                Ref::entity("Ghost", "g"),
                Ref::range(0, 500, "r"),
                Ref {
                    time: Some(9999),
                    ..Ref::range(0, 10, "t")
                },
            ],
            "",
            None,
        );
        let ctx = ResolveContext {
            rule_ids: HashSet::from(["load_imbalance".to_string()]),
            entities: HashSet::from(["Worker".to_string()]),
            identity: Some(TraceIdentity {
                hash: "bbbb".into(),
                span: Some((0, 100)),
                ..TraceIdentity::default()
            }),
            span: None,
        };
        let r = i.broken_references(&ctx);
        assert!(r.stale_trace);
        let reasons: Vec<_> = r
            .issues
            .iter()
            .map(|x| (x.ref_index, x.reason.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                (0, "rule 'gone_rule' is no longer produced"),
                (2, "entity 'Ghost' is not in the trace"),
                (3, "time range falls outside the trace span"),
                (4, "timestamp falls outside the trace span"),
            ]
        );
        // `Worker[8]` resolves through its bare name.
        assert!(!r.issues.iter().any(|x| x.ref_index == 1));
        // Evidence on a changed trace is flagged stale in the projection.
        let s = i.sections(Some(&r));
        assert!(s[3].items[0].stale);
    }

    #[test]
    fn entity_names_reduce_to_their_bare_form() {
        for (raw, bare) in [
            ("Worker[8]", "Worker"),
            ("[0/1]Worker", "Worker"),
            ("Worker(0x9)", "Worker"),
            ("\u{0}1\u{0}Worker", "Worker"),
            ("Plain", "Plain"),
            ("Core_0", "Core_0"),
            ("A[b]c", "A[b]c"),
        ] {
            assert_eq!(entity_bare(raw), bare, "{raw:?}");
        }
    }

    #[test]
    fn scaffolding_from_findings_is_idempotent_and_ranked() {
        let f = |id: &str, sev: &str| FindingInput {
            id: id.into(),
            rule_id: id.into(),
            title: format!("T {id}"),
            severity: sev.into(),
            entities: vec!["Med".into()],
            inspect: "Blocking".into(),
            ..FindingInput::default()
        };
        let findings = [
            f("info_one", "info"),
            f("warn_one", "warning"),
            f("err_one", "error"),
        ];
        let mut i = inv();
        i.scaffold_from_findings(&findings, Some((5, 9)), 8, false);
        let titles: Vec<_> = i.bookmarks.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "T err_one",
                "T warn_one",
                "Likely cause — edit this",
                "How to confirm — edit this"
            ],
            "errors first, info skipped, stubs added to an empty notebook"
        );
        let first = &i.bookmarks[0];
        assert_eq!(first.refs.len(), 4, "finding, entity, range, metric");
        assert_eq!(
            first.refs[2].range,
            Some((5, 9)),
            "falls back to the cursor range"
        );
        let before = i.bookmarks.len();
        i.scaffold_from_findings(&findings, None, 8, false);
        assert_eq!(i.bookmarks.len(), before, "re-running adds nothing");
    }

    #[test]
    fn loading_repairs_hostile_input_the_way_v1_does() {
        let raw = RawInvestigation {
            title: "  T ".into(),
            bookmarks: vec![
                RawBookmark {
                    id: "a".into(),
                    btype: "SUPPORTING".into(),
                    seq: 5,
                    ..RawBookmark::default()
                },
                RawBookmark {
                    id: "a".into(),
                    btype: "weird".into(),
                    title: "dup".into(),
                    seq: 2,
                    ..RawBookmark::default()
                },
                RawBookmark {
                    id: "c".into(),
                    btype: "observation".into(),
                    refs: vec![
                        RawRef {
                            kind: "finding".into(),
                            id: Some("legacy".into()),
                            ..RawRef::default()
                        },
                        RawRef {
                            kind: "bogus".into(),
                            ..RawRef::default()
                        },
                    ],
                    ..RawBookmark::default()
                },
            ],
            links: vec![
                RawLink {
                    from: "a".into(),
                    to: "c".into(),
                    relation: "supports".into(),
                },
                RawLink {
                    from: "a".into(),
                    to: "c".into(),
                    relation: "contradicts".into(),
                },
                RawLink {
                    from: "a".into(),
                    to: "nope".into(),
                    relation: "".into(),
                },
                RawLink {
                    from: "c".into(),
                    to: "c".into(),
                    relation: "".into(),
                },
            ],
            unresolved_questions: vec![" q ".into(), "  ".into()],
            ..RawInvestigation::default()
        };
        let i = Investigation::from_raw(raw);
        assert_eq!(i.title, "T");
        // seq order, duplicate id repaired, unknown type → Observation, seq 0 → position.
        let ids: Vec<_> = i.bookmarks.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(
            ids,
            ["observation-dup", "c", "a"],
            "ordered by seq 2, 3 (was 0), 5"
        );
        assert_eq!(
            i.links.len(),
            1,
            "duplicate, dangling and self links are dropped"
        );
        assert_eq!(
            i.links[0].relation,
            LinkRelation::Supports,
            "the first link wins"
        );
        assert_eq!(i.unresolved_questions, ["q"]);
        assert_eq!(i.next_seq, 6);
        // A legacy finding ref is `rule_id` from `id`; the bogus ref is dropped.
        let c = i.bookmark("c").unwrap();
        assert_eq!(c.refs.len(), 1);
        assert_eq!(c.refs[0].rule_id.as_deref(), Some("legacy"));
        // Legacy evidence bookmarks get a conservative provenance card.
        let card = c.evidence.as_ref().unwrap();
        assert_eq!(
            (card.source, card.kind, card.author),
            (Source::Findings, EvidenceKind::Measured, Author::User)
        );
        let bare = i.bookmark("a").unwrap().evidence.as_ref().unwrap();
        assert_eq!(
            (bare.source, bare.kind),
            (Source::User, EvidenceKind::Unclassified)
        );
        // No stored status: derived (open question → needs evidence).
        assert_eq!(i.status, Status::NeedsEvidence);
    }

    #[test]
    fn the_fingerprint_equals_v1s_for_a_real_trace() {
        // `hashlib.sha256(...)` over V1's `trace_identity(smp_basic.btf)`,
        // taken from a V1-written investigation (tests/investigation).
        let t = Trace::from_text(include_str!("../../../tests/traces/smp_basic.btf"));
        let id = TraceIdentity::of(&t, "smp_basic.btf");
        assert_eq!(id.hash, "2c524c853def6d72");
        assert_eq!(id.time_scale, "us");
    }

    #[test]
    fn the_trace_fingerprint_is_stable_and_sensitive() {
        let text = "#timeScale us\n100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n";
        let a = TraceIdentity::of(&Trace::from_text(text), "t.btf");
        assert_eq!(a, TraceIdentity::of(&Trace::from_text(text), "t.btf"));
        assert_eq!(
            (a.hash.len(), a.event_count, a.span),
            (16, 1, Some((100, 200)))
        );
        let changed = TraceIdentity::of(&Trace::from_text(&text.replace("200,", "201,")), "t.btf");
        assert_ne!(a.hash, changed.hash);
    }
}
