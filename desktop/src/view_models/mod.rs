//! View models bridging `btf-core` / `btf-analysis` results to Slint
//! properties. Dependency direction: Slint UI → **view models** → Rust
//! Core/Analysis. View models must not calculate statistics or reconstruct
//! trace facts themselves — they only reshape `btf-analysis` output for
//! presentation.
pub mod compare;
pub mod heatmap;
pub mod migrations;
