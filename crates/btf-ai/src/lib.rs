//! `btf-ai` — the AI Assistant is an **optional consumer** of
//! `btf-analysis`'s Evidence API, not an analysis engine. AI queries use
//! scope, findings, evidence refs, statistics, migration, timeline, and
//! compare APIs — never the raw trace. Never compile API keys into the
//! executable.

pub mod benchmark;
pub mod chat;
pub mod investigation;
pub mod live;
pub mod native;
pub mod prompts;
pub mod providers;
pub mod retry;
pub mod suite;
pub mod templates;
pub mod tools;
