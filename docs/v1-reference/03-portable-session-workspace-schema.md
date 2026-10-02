# Portable session / workspace schema versions (V1)

Current schema version constants (grep these fresh before relying on them —
they change as V1 evolves):

| Constant | Value | File |
|---|---|---|
| `SESSION_PORTABLE_VERSION` | `3` | `btf_viewer_pkg/config.py` |
| `WORKSPACE_VERSION` | `1` | `btf_viewer_pkg/workspace.py` |
| `CASE_VERSION` (AI investigation case) | `1` | `btf_viewer_pkg/ai_case.py` |
| `PROPOSAL_SCHEMA` (Notebook AI proposal envelope) | `"btf-viewer-nb-proposal/1"` | `btf_viewer_pkg/investigation_ai.py` |
| `DEFAULT_DOCK_LAYOUT_VERSION` | `"12"` | `btf_viewer_pkg/config.py` |

## Portable view-state (schema v3)

`PORTABLE_VIEW_STATE_KEYS` (`config.py`) is the **single field list** shared
by the standalone Session export/import and the `.btfw` `state/view.json`
member — Session and Workspace intentionally never grow independent field
lists in V1; preserve that invariant in the Rust port (one `AnalysisScope` /
view-state struct, not two):

```text
version, traceName, cursors, marks, markNextId, timelineViewport,
timelineOptions, tabFilters, findQuery, findMode, pinnedHighlightKey,
scopeToCursors, openPlot, statsSectionCollapsed
```

## `.btfw` workspace container

A `.btfw` package is both the portable workspace and the shareable demo
pack (same container; a `kind` field distinguishes them — see
`workspace.py`). Per TODO §18/§25, it embeds: trace bytes (or a reference),
view state (the v3 fields above), trace health, findings, investigation,
and the generated HTML report.

## Find modes (portable, schema-relevant)

`_PORTABLE_FIND_MODES` (`config.py`) — the `findMode` field's valid values:

```text
contains, exact, regex, migrations, sti, intervals, lifecycle, pointers
```

## Migration guidance (TODO §28)

If the Rust V2 schema changes any of these fields, add version detection
and an explicit migration path — TODO §28 says "never silently reinterpret
old data." A V1 `.btfw`/session opened by V2 must either upgrade
losslessly or be explicitly rejected with a clear message; it must never be
silently misread as a different schema version.
