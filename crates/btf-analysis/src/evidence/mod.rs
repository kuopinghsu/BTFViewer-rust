//! Evidence API.
//!
//! The one interface AI, reports, and CLI use to read findings/statistics —
//! never the raw `Trace`. Also owns the canonical scope/filter model:
//!
//! ```text
//! pub enum AnalysisScope {
//!     FullTrace,
//!     CursorRange { start_ns: u64, end_ns: u64 },
//!     ExplicitRange { start_ns: u64, end_ns: u64 },
//! }
//! ```
//!
//! One filter model for task/core/migration restrictions, shared by
//! Statistics, Findings, Compare, AI, reports, and CLI — no panel-specific
//! scope semantics.
