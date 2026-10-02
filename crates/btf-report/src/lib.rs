//! `btf-report` — standalone HTML + JSON report export.
//!
//! Reports are self-contained HTML (no external server/CDN dependency) and
//! machine-readable JSON, consuming `btf-analysis` results as-is. Include
//! BTFViewer version, trace metadata/fingerprint, analysis schema version,
//! scope, filters, evidence quality, findings, statistics, investigation,
//! and limitations — see `../../docs/v1-reference/07-report-schema-versions.md`
//! for the V1 schema fields this must preserve or explicitly version.

pub mod analyze;
pub mod compare;
pub mod csv;
pub mod html;
pub mod investigation;
pub mod json;
pub mod perfetto;
pub mod png;
pub mod time;
pub mod verify;
pub mod workspace;
