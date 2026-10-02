# V1 behavioral reference (migration Phase 0)

Frozen facts about the current Python/Qt + Vue/Web implementation, gathered
as the migration reference point per
`../../BTFVIEWER_V2_RUST_SLINT_TODO.md` §3 ("Phase 0 — Freeze V1 Behavior").
Everything here is extracted directly from the V1 source at the commit
recorded in [`00-overview.md`](00-overview.md) — not reconstructed from
memory or the design docs alone — but this is a **snapshot**, not a
substitute for the source. When a Rust module's behavior is in question,
the cited V1 file/constant is the tie-breaker, not this document.

| File | Covers | TODO §3 checklist item(s) |
|---|---|---|
| [00-overview.md](00-overview.md) | version/commit tag | "Tag the current V1 implementation", "Record the exact build" |
| [01-input-formats.md](01-input-formats.md) | supported file types | "Document supported input types" |
| [02-cli-commands.md](02-cli-commands.md) | CLI commands/options | "Record current CLI commands/options" |
| [03-portable-session-workspace-schema.md](03-portable-session-workspace-schema.md) | session/workspace schema versions | "Record portable-session and workspace schemas" |
| [04-statistics-sections.md](04-statistics-sections.md) | Statistics section IDs + metrics | "Record all Statistics section IDs and metric definitions" |
| [05-heuristic-disclaimers.md](05-heuristic-disclaimers.md) | evidence-quality wording | "Record heuristic/estimated metric disclaimers" |
| [06-settings-defaults-ai-presets.md](06-settings-defaults-ai-presets.md) | settings + AI provider presets | "Record settings defaults and AI provider presets" |
| [07-report-schema-versions.md](07-report-schema-versions.md) | report/case/proposal schema versions | "Record report schema versions" |
| [08-find-modes-shortcuts-timeline.md](08-find-modes-shortcuts-timeline.md) | Find modes, shortcuts, timeline interaction | "Record Find modes, keyboard shortcuts, and timeline interaction behavior" |

Do not start Slint UI porting until the golden trace regression suite
(`../../tests/`) exists and passes against the Rust parser (TODO §3, §4).
