# BTFViewer V2 — Rust + Slint Migration TODO

## Goal

Implement BTFViewer V2 as a native **Rust + Slint** application with a **single standalone executable per platform**, while preserving BTFViewer's current product direction:

- lightweight
- portable
- report-centric
- RTOS-agnostic
- evidence-driven
- no required installation
- no Python runtime
- no Qt runtime
- no required browser/WebView runtime
- GUI and headless CLI in the same executable

Do **not** translate the current `btf_viewer.py` line-by-line. Use the current implementation as the behavioral reference, but redesign the internal architecture around a shared Rust trace/analysis engine and a thin Slint presentation layer.

---

## 0. Non-Negotiable Constraints

- [ ] Produce one native executable per supported target: Windows x86_64, Linux x86_64, macOS arm64, and macOS x86_64 if still required.
- [x] GUI and CLI must be provided by the same executable.
- [x] Do not require Python, PySide6, Qt, Chromium, Electron, or a system WebView.
- [x] Preserve standalone HTML report export.
- [x] Preserve headless operation for CI/regression use.
- [x] Keep the trace-analysis core independent of Slint.
- [x] Keep the core RTOS-agnostic.
- [x] Preserve current BTF/STI semantics unless a deliberate V2 schema change is documented.
- [x] Preserve current user-visible metric definitions and heuristic disclaimers unless explicitly revised.
- [x] Avoid unnecessary UX redesign outside the approved V2 UX scope.
- [x] Do not port implementation complexity that exists only because of Qt/Python constraints.
- [ ] Do not create duplicate analysis implementations between GUI, CLI, and Web.

---

## 1. Target Architecture

Use a Cargo workspace with strict separation between domain logic and UI.

```text
BTFViewer/
├── Cargo.toml
├── crates/
│   ├── btf-core/
│   │   ├── parser/
│   │   ├── trace/
│   │   ├── index/
│   │   ├── lod/
│   │   └── format/
│   ├── btf-analysis/
│   │   ├── timing/
│   │   ├── scheduling/
│   │   ├── migration/
│   │   ├── synchronization/
│   │   ├── application_events/
│   │   ├── findings/
│   │   ├── compare/
│   │   └── evidence/
│   ├── btf-report/
│   │   ├── html/
│   │   └── json/
│   └── btf-ai/
│       ├── providers/
│       ├── tools/
│       └── investigation/
├── desktop/
│   ├── src/
│   │   ├── main.rs
│   │   ├── app.rs
│   │   ├── commands.rs
│   │   ├── state.rs
│   │   ├── timeline.rs
│   │   └── view_models/
│   └── ui/
│       ├── main.slint
│       ├── toolbar.slint
│       ├── timeline.slint
│       ├── statistics.slint
│       ├── findings.slint
│       ├── investigation.slint
│       ├── compare.slint
│       ├── ai.slint
│       └── settings.slint
└── tests/
    ├── traces/
    ├── expected/
    └── parity/
```

Dependency direction:

```text
Slint UI
   ↓
Desktop View Models
   ↓
Rust Core / Analysis
```

Never allow `btf-core` or `btf-analysis` to depend on Slint.

---

## 2. Preserve Current Behavioral Boundaries

Keep the existing conceptual flow, but remove Qt-specific coupling:

```text
BTF Parser
→ immutable Trace model
→ indexed query layer
→ timeline render model
→ Slint/custom renderer
```

The Rust `Trace` model becomes the single source of truth.

---

## 3. Phase 0 — Freeze V1 Behavior

Before implementation:

- [x] Tag the current V1 implementation used as migration reference.
- [x] Record the exact `btf_viewer.py` version/build.
- [x] Document supported input types (`.btf`, compressed forms, `.xml`, `.btfw`).
- [x] Record current CLI commands/options.
- [x] Record portable-session and workspace schemas.
- [x] Record all Statistics section IDs and metric definitions.
- [x] Record heuristic/estimated metric disclaimers.
- [x] Record settings defaults and AI provider presets.
- [x] Record report schema versions.
- [x] Record Find modes, keyboard shortcuts, and timeline interaction behavior.

Do not start UI porting until regression fixtures exist.

---

## 4. Phase 1 — Golden Trace Regression Suite

Create deterministic traces covering:

```text
tests/traces/
├── basic_single_core.btf
├── smp_basic.btf
├── smp_migration.btf
├── migration_ping_pong.btf
├── preemption.btf
├── priority_inheritance.btf
├── mutex_contention.btf
├── queue_activity.btf
├── intervals.btf
├── tags.btf
├── lifecycle.btf
├── tick_health.btf
├── cursor_scope.btf
├── malformed_lines.btf
├── compressed_trace.btf.gz
├── archive_trace.btf.zip
└── large_lod.btf
```

For each trace generate canonical expected output:

```text
tests/expected/<trace>/
├── trace_model.json
├── segments.json
├── migrations.json
├── intervals.json
├── sync.json
├── statistics.json
├── findings.json
└── report_snapshot.json
```

Required invariants:

- [x] event counts match V1
- [x] task/core identity matches
- [x] segment start/end/core matches
- [x] migration counts and paths match
- [x] interval pairing matches
- [x] tag samples match
- [x] mutex/semaphore pairing matches
- [x] lifecycle/TICK handling matches
- [x] scope clipping matches
- [x] p50/p90/p95/p99/p99.9/Max match
- [x] deterministic findings match
- [x] report values match
- [x] heuristic fields remain explicitly identified

---

## 5. Phase 2 — `btf-core`

### 5.1 Compact IDs and storage

Use typed IDs and symbol tables instead of repeated strings.

```rust
pub struct TaskId(u32);
pub struct CoreId(u16);

pub struct Segment {
    pub task: TaskId,
    pub core: CoreId,
    pub start_ns: u64,
    pub end_ns: u64,
}
```

Requirements:

- [x] no duplicated task/core strings per segment
- [x] deterministic ID assignment
- [x] stable display-name mapping
- [x] no UI strings in hot trace storage

### 5.2 Immutable Trace

```rust
pub struct Trace {
    metadata: Metadata,
    symbols: SymbolTable,
    segments: Vec<Segment>,
    sti_events: Vec<StiEvent>,
    migrations: Vec<MigrationEvent>,
    intervals: Vec<IntervalInstance>,
    tags: Vec<TagSample>,
    indexes: TraceIndexes,
    lod: LodStore,
}
```

After parsing, `Trace` should be immutable. Keep viewport, cursors, marks, filters, selection, and investigation state outside the trace.

---

## 6. Phase 3 — Rust BTF Parser

Implement before Slint UI:

- [x] metadata / timeScale / BTF 2.x validation
- [x] task create handling
- [x] resume/preempt reconstruction
- [x] logical task identity / merge-key handling
- [x] core tracking
- [x] STI and TICK parsing
- [x] migration reconstruction
- [x] interval pairing
- [x] tag channels
- [x] task lifecycle
- [x] mutex/semaphore/queue events
- [x] priority events
- [x] malformed-input diagnostics
- [x] gzip / bz2 / ZIP / `.btfw`
- [x] file-size guards
- [x] archive entry-count guards
- [x] compression-bomb protection
- [x] unsafe archive member rejection

Parser requirements:

- [x] stream input where practical
- [x] avoid full-file `Vec<String>` materialization
- [x] avoid unnecessary per-line heap allocation
- [x] report line number and reason on parse failure
- [x] progress callbacks
- [x] cancellation
- [x] no Slint dependency

---

## 7. Phase 4 — Trace Indexes and LOD

Use typed structures that cannot mix raw and LOD indexes accidentally.

```rust
pub struct SegmentLevel {
    pub segments: Vec<SegmentRef>,
    pub starts: Vec<u64>,
}
```

Indexes:

- [x] task → segments
- [x] core → segments
- [x] task × core → segments
- [x] STI channel → events
- [x] migration → task/path/time
- [x] interval → ID/task/time
- [x] synchronization object → events
- [x] timestamp search
- [x] visible-range search

LOD:

- [x] fine
- [x] coarse
- [x] ultra
- [x] viewport-aware selection
- [x] deterministic output
- [x] no raw/LOD index mixing

Invariant tests:

```text
starts.len == segments.len
starts[i] == segment[i].start
starts sorted ascending
```

---

## 8. Phase 5 — `btf-analysis`

Move analysis to Rust before porting Statistics UI.

### Timing

- [x] execution
- [x] blocking
- [x] response
- [x] dispatch
- [x] inter-arrival
- [x] period
- [x] jitter
- [x] activation latency
- [x] ready-gap
- [x] switch overhead
- [x] idle analysis
- [x] deadline / CPU budget

### Scheduling / SMP

- [x] core utilization
- [x] task CPU
- [x] task × core
- [x] core utilization over time
- [x] migrations
- [x] core pairs
- [x] affinity
- [x] preemption
- [x] preemption matrix
- [x] concurrency
- [x] switch reason
- [x] scheduling load over time
- [x] priority inheritance

### Synchronization

- [x] mutex/semaphore
- [x] waiter × owner
- [x] mutex blocking
- [x] queue analysis
- [x] queue backlog / semaphore level

### Application Events

- [x] intervals
- [x] tags
- [x] lifecycle

Every metric must carry evidence quality:

```rust
pub enum EvidenceQuality {
    Measured,
    Derived,
    Heuristic,
    Configured,
}
```

UI and AI must not infer quality independently.

---

## 9. Phase 6 — Stable Statistics Schema

Use structured results, not formatted strings.

```rust
pub struct MetricSummary {
    pub count: u64,
    pub min: f64,
    pub avg: f64,
    pub max: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: Option<f64>,
    pub sigma: f64,
    pub quality: EvidenceQuality,
}
```

Each section returns a common `StatsSection` model. UI must not calculate statistics.

---

## 10. Phase 7 — Canonical Scope and Filters

Define one scope model shared by Statistics, Findings, Compare, AI, reports, and CLI.

```rust
pub enum AnalysisScope {
    FullTrace,
    CursorRange { start_ns: u64, end_ns: u64 },
    ExplicitRange { start_ns: u64, end_ns: u64 },
}
```

Use one filter model for task/core/migration restrictions. Do not implement panel-specific scope semantics.

---

## 11. Phase 8 — Findings and Evidence

Implement structured findings with stable evidence references.

```rust
pub struct Finding {
    pub id: FindingId,
    pub rule_id: String,
    pub severity: Severity,
    pub category: FindingCategory,
    pub observation: String,
    pub evidence_refs: Vec<EvidenceRef>,
    pub limitations: Vec<String>,
    pub affected_range: Option<TimeRange>,
    pub quality: EvidenceQuality,
}
```

Evidence IDs must survive Statistics → Timeline → Investigation → AI → Report and session restore. Never use widget row numbers as evidence identity.

---

## 12. Phase 9 — Slint Application Shell

Only begin after parser and core-analysis parity tests pass.

Implement:

- [x] app window
- [x] toolbar
- [x] file open / drag-and-drop / recent files
- [x] tabs
- [x] global status
- [x] analysis workspace
- [x] settings
- [x] theme
- [x] keyboard shortcuts
- [x] command palette
- [x] error dialogs
- [x] loading/progress overlay

Keep presentation in `.slint`; keep commands/state transitions in Rust.

---

## 13. Phase 10 — Custom Timeline Renderer

This is the critical Slint decision gate.

Do **not** create one Slint visual component per segment. Render only visible/LOD-reduced data.

Required behavior:

- [x] Task View / Core View
- [x] horizontal orientation
- [x] vertical orientation if retained
- [x] zoom / pan / fit / 1:1
- [x] frozen labels / ruler
- [x] cursors and cursor drag
- [x] marks
- [x] task/core highlight
- [x] Find/finding overlays
- [x] STI rows and tag waveform
- [x] CPU load
- [x] migration overlays
- [x] hover info
- [x] range measurement
- [x] navigator/minimap if retained

Performance contract:

- [x] no O(total_segments) work per frame
- [x] no per-segment widget allocation
- [x] visible-range query only
- [x] smooth LOD transitions
- [x] bounded frame allocations

Mandatory prototype tests:

- [x] 100k segments
- [x] 1M segments
- [x] 10M segments
- [x] hundreds of task rows
- [x] 32+ cores
- [x] rapid zoom/pan
- [x] deep zoom-out
- [x] software-render fallback

If this fails, reevaluate Slint before completing the rewrite.

---

## 14. Phase 11 — V2 UX

Use the approved investigation-centric flow:

```text
Open Trace
→ Review Findings
→ Investigate
→ Inspect Evidence
→ Narrow Scope
→ Verify Explanation
→ Save / Export Report
```

Keep Timeline primary. Implement:

- [x] Global Analysis Context
- [x] Current Investigation
- [x] unified Evidence cards
- [x] Findings → Investigate
- [x] Statistics drill-down
- [x] contextual Migration analysis
- [x] contextual AI actions
- [x] Compare integrated with investigation
- [x] command palette

Avoid recreating V1 panel complexity exactly.

---

## 15. Phase 12 — Statistics UI

Build one generic Statistics-section renderer.

Support:

- [x] category/title/help
- [x] evidence quality
- [x] scope / filtered indicators
- [x] pin / collapse / reorder if retained
- [x] sortable tables
- [x] row virtualization
- [x] metric click → evidence
- [x] task click → timeline highlight
- [x] percentile click → event jump
- [x] plot drill-down

Keep groups:

```text
Overview
Triage
Timing
Scheduling
Sync
Detail
```

Preserve section IDs where possible.

---

## 16. Phase 13 — Plots

Shared components:

- [x] scatter
- [x] histogram
- [x] CDF
- [x] time series
- [x] migration path
- [x] core-time
- [x] preemption
- [x] sync
- [x] interval
- [x] tags

Plots consume analysis results and must not recompute statistics independently.

---

## 17. Phase 14 — Trace Compare

Move comparison logic to `btf-analysis` and expose the same result to GUI, CLI, HTML report, and AI.

Support baseline/candidate, matching, CPU/latency/migration/sync changes, distribution shape delta, and structured regression findings. Preserve documented delta direction consistently.

---

## 18. Phase 15 — Investigation Model

```rust
pub struct Investigation {
    pub id: InvestigationId,
    pub title: String,
    pub finding_refs: Vec<FindingId>,
    pub evidence: Vec<EvidenceRef>,
    pub hypotheses: Vec<Hypothesis>,
    pub notes: Vec<Note>,
    pub conclusion: Option<Conclusion>,
}
```

Primary UX:

```text
Issue
Evidence
Reasoning
Conclusion
```

Support save/restore, workspace attachment, report export, and machine-readable JSON.

---

## 19. Phase 16 — AI

AI is an optional consumer of the Evidence API, not an analysis engine.

Use provider abstraction and preserve current providers/preset behavior. Imported providers such as OpenRouter must persist; Reset to Defaults must remove user-added persisted settings. Never compile API keys into the executable.

AI queries should use scope, findings, evidence refs, statistics, migration, timeline, and compare APIs. Do not send the entire trace to the model.

---

## 20. Phase 17 — Settings

Separate:

```text
built-in defaults
user overrides
portable session state
workspace state
```

Support Appearance, Display, Layout, AI, thresholds, provider presets, recent commands, and Statistics presentation.

---

## 21. Phase 18 — Report Export

Keep reports as standalone HTML.

Support Statistics, Investigation, Trace Compare, AI report/conversation where retained, and machine-readable JSON.

Include BTFViewer version, trace metadata/fingerprint, analysis schema version, scope, filters, evidence quality, findings, statistics, investigation, and limitations.

No external server or CDN dependency.

---

## 22. Phase 19 — CLI

GUI and CLI remain the same executable.

```bash
btfviewer trace.btf
btfviewer info trace.btf
btfviewer report trace.btf -o report.html
btfviewer compare baseline.btf candidate.btf
btfviewer migrations trace.btf
```

Potential V2 commands:

```bash
btfviewer stats trace.btf --json
btfviewer findings trace.btf --json
btfviewer verify baseline.btf candidate.btf
```

CLI must not initialize Slint.

---

## 23. Phase 20 — Single-Executable Packaging

Embed non-user resources:

- [x] icons
- [x] default theme
- [x] default AI prompts
- [x] report CSS/JavaScript
- [x] Statistics help
- [x] ~~optional demo trace~~ (dropped 2026-10-01: no demo trace is shipped)
- [x] schema metadata

Use `include_bytes!`, `include_str!`, or generated Rust resources.

Normal execution must not depend on adjacent resource folders.

Release artifacts:

```text
btfviewer-v2.0.0-windows-x86_64.exe
btfviewer-v2.0.0-linux-x86_64
btfviewer-v2.0.0-macos-aarch64
btfviewer-v2.0.0-macos-x86_64
```

---

## 24. Phase 21 — Performance Targets

Benchmark before optimizing:

- parse time
- peak memory
- startup time
- time to first timeline
- Statistics calculation
- C1–C2 recalculation
- Find latency
- Trace Compare
- timeline frame time
- zoom/pan latency
- report generation

Trace sizes:

```text
Small   <100k events
Medium    1M events
Large    10M events
Stress    50M+ events
```

Goals:

- [x] no Python-style per-event object overhead
- [x] no duplicate task/core strings in hot storage
- [x] no full-trace scan for viewport painting
- [x] parallelize independent analysis where useful
- [x] bounded table materialization/rendering
- [x] cancellation/progress for long operations

Do not claim performance improvements without benchmark data.

---

## 25. Phase 22 — Concurrency

Keep the Slint UI thread free of heavy work.

Candidates for worker execution:

- [x] parsing
- [x] index construction
- [x] LOD generation
- [x] expensive Statistics
- [x] Trace Compare
- [x] report generation

Prefer immutable shared state (`Arc<Trace>`) plus message passing/result snapshots over global mutable state.

---

## 26. Phase 23 — Input Hardening

Test oversized/malformed traces, corrupt compressed input, ZIP traversal, too many entries, decompression bombs, invalid UTF-8, duplicate IDs, incomplete intervals/mutex operations, and trace-end edge cases.

Malformed user input must never crash the GUI.

---

## 27. Phase 24 — Desktop/Web Shared Core

If Web remains Vue:

```text
Desktop: Slint → native Rust Core
Web:     Vue   → Rust Core compiled to WASM
```

Target shared parser, trace model, indexes, LOD, Statistics, migration, preemption, synchronization, Findings, Compare, and Evidence model.

Avoid recreating migrated Rust algorithms in JavaScript.

---

## 28. Phase 25 — Compatibility

Preserve where practical:

- existing trace/container formats
- portable sessions/workspaces
- marks/cursors/filters
- Statistics scope
- report export
- AI settings
- current CLI semantics

If schemas change, provide version detection and migration. Never silently reinterpret old data.

---

## 29. Phase 26 — UI/UX Acceptance

- [x] polished native window
- [x] HiDPI
- [x] dark/light theme
- [x] keyboard navigation
- [x] readable/virtualized tables
- [x] accessible contrast
- [x] scalable fonts
- [x] responsive resizing
- [x] panel persistence
- [x] no unnecessary modal workflow
- [x] Timeline remains primary
- [x] AI remains optional
- [x] evidence remains visually stronger than AI interpretation

---

## 30. Phase 27 — Cross-Platform Validation

### Windows
- [ ] standalone `.exe`
- [ ] HiDPI
- [ ] file open / drag-drop
- [ ] GPU path / software fallback
- [ ] Unicode and long paths

### Linux
- [ ] X11
- [ ] Wayland
- [ ] no discrete GPU
- [ ] software fallback
- [ ] headless CLI

### macOS
- [x] Apple Silicon
- [x] Retina
- [x] standalone CLI
- [ ] signing/notarization path

---

## 31. Phase 28 — CI / Regression Gate

Every PR:

```text
cargo fmt --check
cargo clippy
cargo test
parser golden tests
analysis golden tests
report snapshot tests
CLI tests
```

Build Windows/Linux/macOS. Add performance regression reporting with defined thresholds; do not fail on benchmark noise.

---

## 32. Phase 29 — Migration Strategy

Do not use a big-bang rewrite.

```text
1. Golden tests
2. Rust parser
3. Rust Trace model
4. Rust indexes
5. Rust LOD
6. Rust Statistics
7. Rust Findings/Evidence
8. Rust CLI
9. Slint timeline prototype
10. Slint shell
11. Statistics UI
12. Investigation
13. Compare
14. AI
15. Reports
16. Settings/session/workspace
17. V1 parity audit
18. Retire Python Desktop implementation
```

Maintain runnable V1 parity tests throughout migration.

---

## 33. Do Not Port These Patterns Directly

Do not copy framework-specific complexity:

- QGraphicsScene rebuild architecture
- Qt size-hint workarounds
- Qt stylesheet-specific behavior
- Qt dock-state binary serialization
- Qt WebEngine initialization workarounds
- Python daemon-thread shutdown workarounds
- Python dataclass-per-event storage
- duplicated parser/index logic
- UI-owned statistics calculations

Port behavior, not implementation artifacts.

---

## 34. Definition of Done for V2.0.0

- [x] Rust parser passes golden parity suite
- [x] Rust Statistics passes golden parity suite
- [x] Findings/Evidence pass parity suite
- [x] Slint timeline passes performance gate
- [x] GUI requires no Python/Qt/WebView
- [x] CLI runs without GUI initialization
- [x] one executable contains required built-in resources
- [x] core V1 analysis workflows are available
- [x] standalone report export works
- [x] major current input formats are supported
- [x] sessions/workspaces are migrated or explicitly rejected
- [ ] Windows/Linux/macOS smoke tests pass
- [x] large-trace memory usage is measured
- [ ] migrated Desktop/Web analysis logic is no longer duplicated
- [x] AI remains optional
- [x] documentation reflects Rust + Slint architecture
- [x] EN and zh-TW documentation remain aligned
- [x] no unnecessary RTOS-specific terminology is introduced

---

## 35. Recommended V2.0 Scope

### P0

- Rust parser
- immutable Trace model
- indexes
- LOD
- core Statistics
- Findings/Evidence
- Slint timeline
- Slint application shell
- CLI
- HTML report
- portable settings/session basics
- regression suite
- single-executable packaging

### P1

- Investigation workflow
- Trace Compare
- Migration Inspector
- AI Assistant
- advanced plots
- workspace restore
- snapshot editor parity

### Post-V2

- rule packs
- plugin architecture
- custom analysis extensions
- broader WASM shared-core migration
- advanced CI regression profiles

Do not delay V2.0 for optional extensibility.

---

## 36. Final Architecture Principle

> **Rust owns truth; Slint owns presentation.**

Rust Core owns:

```text
trace
statistics
findings
evidence
comparison
scope semantics
```

Slint owns:

```text
layout
interaction
navigation
visual state
```

AI consumes evidence. Reports consume analysis results. CLI consumes the same core. No layer independently reconstructs or reinterprets trace facts.
