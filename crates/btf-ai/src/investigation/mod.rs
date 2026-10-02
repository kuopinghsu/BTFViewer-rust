//! Investigation model.
//!
//! ```text
//! pub struct Investigation {
//!     pub id: InvestigationId,
//!     pub title: String,
//!     pub finding_refs: Vec<btf_analysis::findings::FindingId>,
//!     pub evidence: Vec<btf_analysis::evidence::EvidenceRef>,
//!     pub hypotheses: Vec<Hypothesis>,
//!     pub notes: Vec<Note>,
//!     pub conclusion: Option<Conclusion>,
//! }
//! ```
//!
//! Primary UX: Issue → Evidence → Reasoning → Conclusion. Support
//! save/restore, workspace attachment, report export, and machine-readable
//! JSON. AI must not become the owner of this content (behavioral parity
//! with V1's Investigation Notebook: user-owned record, AI suggestions stay
//! opt-in proposals — never applied automatically).
