//! `btf-core` — BTF trace parsing, the immutable `Trace` model, indexes, and
//! level-of-detail (LOD) storage.
//!
//! No module here may depend on Slint, `btf-report`, `btf-ai`, or the
//! `desktop` crate — this crate (and `btf-analysis`) is the single source of
//! truth for trace facts.

pub mod format;
pub mod index;
pub mod lod;
pub mod numeric;
pub mod parser;
pub mod symbols;
pub mod trace;
