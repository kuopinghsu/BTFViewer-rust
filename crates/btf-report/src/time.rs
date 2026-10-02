//! Re-export of [`btf_core::format::time`] — the formatters live in
//! `btf-core` so `btf-analysis` (Findings message text) can use the same
//! implementation reports and the CLI do, instead of a second copy.

pub use btf_core::format::time::*;
