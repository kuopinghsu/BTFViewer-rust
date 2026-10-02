# Slint UI files

Presentation only — every state transition is a callback handled in Rust
(`../src/app.rs`). Dependency direction: Slint UI → view models → Rust
core/analysis; nothing here computes trace facts.

The layout mirrors the V1 Python desktop (`btf_viewer_pkg/mainwindow.py`):
menu bar · icon toolbar · trace tabs · left activity rail | timeline (+
metric plot) | right panel | right icon rail · status bar. The heatmap
and compare rail icons have no V1 glyph; `icons/gen_icons.py` draws them
(`EXTRA_RAIL`). The AI page's rail icon is V1's `_RG_AI`.

- `main.slint` — `MainWindow`: menu bar, toolbar, trace tabs, welcome page,
  timeline + navigator + metric plot panel, right panel (Statistics · Marks · Find, Expand
  report), Analysis Findings / Investigation Notebook dialogs, command
  palette, status bar, loading overlay, keyboard focus scope.
- `stats.slint` — Statistics pieces (V1 `btf_viewer_pkg/stats.py`):
  category chips, collapsible section cards with category badge, help
  tooltip, pin, and a sortable row table.
- `assistant.slint` — `AssistantPanel`, the right panel's AI page (V1
  `AiAssistantPanel`): provider and privacy chips, intent templates,
  conversation turns with evidence links, composer, ⋯ and More… menus.
- `chrome.slint` — `IconBtn`, `RailBtn`, `ToolSep`, `DialogFrame`, and the
  window-wide hover tooltip (`Tip` / `TipBubble`).
- `timeline.slint` — `Timeline`: frozen row labels + ruler around one
  `Image` that `src/timeline.rs` renders (no element per segment), plus the
  pointer/wheel input it forwards.
- `icons/` — toolbar and rail glyphs. Regenerate from the V1 glyph table
  with `python3 desktop/ui/icons/gen_icons.py` (run from `BTFViewer/rust`).

Planned files (TODO §1): `findings.slint`,
`investigation.slint`, `compare.slint`, `settings.slint`.

Checking the GUI headlessly: `BTFVIEWER_SNAPSHOT=out.png btfviewer
trace.btf [more.btf …]` (one tab per trace) captures the window after the
last load and exits (see `app.rs`,
`schedule_self_snapshot`); without a trace it captures the welcome page.
Optional: `BTFVIEWER_SNAPSHOT_HOVER=x,y`, `BTFVIEWER_SNAPSHOT_CORE=1`,
`BTFVIEWER_SNAPSHOT_EXPAND=1` (expand every tag waveform),
`BTFVIEWER_SNAPSHOT_SCROLL=px`, `BTFVIEWER_SNAPSHOT_CLICK=x,y[,double]`,
`BTFVIEWER_SNAPSHOT_KEYS=b,a` (`ctrl+w`, `ctrl+tab`, `tab` also work),
`BTFVIEWER_SNAPSHOT_PRESS=f6,down,right` (real key presses routed by
keyboard focus: `f6 up down left right home end enter esc delete tab`),
`BTFVIEWER_SNAPSHOT_TAP=x,y[,right][;x,y…]` (real left or right clicks at logical window
positions, e.g. a dialog tab),
`BTFVIEWER_SNAPSHOT_COMMAND=view.core,panel.stats` (palette command ids),
`BTFVIEWER_SNAPSHOT_PLOT=0|1|2|3|ticks` (plot the highlighted task's
execution / blocking / inter-arrival / response, or the tick interval;
`row:N[:TAB]` double-clicks row N of the `_STATS` section, then picks a tab),
`BTFVIEWER_SNAPSHOT_DOCK=findings|stats|investigation|marks|find|ai`,
`BTFVIEWER_SNAPSHOT_AI=finding:N|template:ID|ask:QUESTION|investigation`
(ask the configured AI and wait 3 s for the answer),
`BTFVIEWER_SNAPSHOT_AI_LINK=TURN,LINK` (then follow that evidence link),
`BTFVIEWER_SNAPSHOT_STATS=section[,row[,col]]` (pin that section open, click a row or that row's percentile cell),
`BTFVIEWER_SNAPSHOT_STATS_QUERY=text` (type into Find section).
