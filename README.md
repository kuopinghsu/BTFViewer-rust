# BTFViewer V2 (Rust + Slint)

[繁體中文](README_zh-TW.md)

**Status: preview.** BTFViewer V2 rewrites the BTFViewer desktop
application and command-line tool in Rust, with a native
[Slint](https://slint.dev) user interface. It is one executable with no
Python, Qt, or WebView dependency. V2 is still being built and does not
yet replace V1 (`BTFViewer/builds/btf_viewer.py`). [PROGRESS.md](PROGRESS.md)
records what is done and what is still open, and
[BTFVIEWER_V2_RUST_SLINT_TODO.md](BTFVIEWER_V2_RUST_SLINT_TODO.md) is the
migration plan.

V2 reads the same inputs as V1. Its analysis is checked against V1 output
on the golden fixtures in [tests/](tests/README.md). For what each
statistic means, see V1's [STATISTICS.md](../STATISTICS.md); V2 uses the
same definitions.

## Build and run

Requirements: a stable Rust toolchain (1.75 or later). On Linux, also
install the development packages for fontconfig, xkbcommon, and the XCB
shape and xfixes extensions (Debian/Ubuntu: `libfontconfig-dev
libxkbcommon-dev libxcb-shape0-dev libxcb-xfixes0-dev`).

```bash
cd BTFViewer/rust
make                                   # release build of the whole workspace
cargo run --release -p btfviewer       # open the GUI
cargo run --release -p btfviewer -- trace.btf          # open a trace
cargo run --release -p btfviewer -- info trace.btf     # headless command
```

The release executable is `target/release/btfviewer` (`btfviewer.exe` on
Windows). Settings are stored in `settings.json` in the per-user
configuration directory:

- macOS: `~/Library/Application Support/BTFViewer`
- Windows: `%APPDATA%\BTFViewer`
- Linux: `$XDG_CONFIG_HOME/BTFViewer` or `~/.config/BTFViewer`

Set `BTFVIEWER_CONFIG_DIR` to use another directory.

Supported traces: `.btf`, `.btf.gz`, `.btf.bz2`, and a `.btf` inside a ZIP
archive (`archive.zip::member.btf`). V2 also opens portable workspaces
(`.btfw`) and V1 sessions and investigations.

## Desktop application

The window follows the V1 desktop layout. From top to bottom it has a menu
bar, an icon toolbar, and one tab per open trace. Below them, from left to
right: an activity rail (Analysis Findings, Investigation Notebook, Core
Migration Heatmap, Trace Compare, Settings, Help), the timeline, and the
right panel (Statistics, Marks, Find, and AI when the assistant is on)
with its own icon rail. A status bar runs along the bottom.

- **Timeline:** Task View or Core View, horizontal or vertical layout, STI
  and interval rows, tag waveforms, cursors, bookmarks and annotations,
  undo and redo, and zooming down to individual events. An expanded tag
  row's "More…" pill opens Tag Settings: rename the channel, choose the
  data format (UInt32, Int32, Float32) and scale (linear or log₂),
  include zero in the axis, apply the settings to all tag channels, or
  reset them. Tag settings are remembered per trace file.
- **Statistics:** the V1 sections as cards, in V1's categories and order
  (Overview, Triage, Timing, Scheduling, Sync, Detail), including the
  Distribution Explorer. Only Deadlines / CPU budget is missing, because
  it needs configured limits. You can filter cards by category or by name,
  pin and reorder them, and sort their tables. Click a row to highlight its
  task, double-click it to plot its samples (scatter over time, histogram,
  and CDF, with tabs for the related metrics), or click a p50, p95, or p99
  value to jump to that sample. Select "Limit to C1–Cn"
  to restrict Statistics and Findings to the cursor range. A banner always
  shows which scope is active, and the status bar shows the analysis
  context (the scope, its span, and whether placed cursors are unused).
- **Findings and Investigation:** rule-based findings with evidence. You
  can add findings, Statistics rows, cursor ranges, and Trace Compare
  changes to an investigation, then save it or export it as a report.
- **Trace Compare:** choose Navigate → Trace Compare… to compare any two
  open tabs (baseline A, candidate B). The dialog shows a verdict and
  V1's pages in a side list: Overview (changes, summary, all tasks),
  CPU & Cores (top tasks, core utilization, core migrations, core
  paths), Timing (execution, blocking, inter-arrival, response), and
  Contention (preemption, sync, mutex). Task pages are sorted by the
  largest change and draw paired baseline/candidate bars. Core Paths
  compares migrations per source → destination core. You can export the
  comparison as HTML or add a change to the investigation. With the AI
  assistant on, "Ask AI about this" explains the verdict and the page on
  show.
- **Core Migration Heatmap:** choose Navigate → Core Migration Heatmap…
  (or the palette). Each row is a core path (for example c1→c3), each
  column one of 32 time windows over the analysis scope, and the colour
  shows how many migrations happened there. You can show the top 5, 10,
  or 25 paths or all of them, switch to a source × destination matrix
  (the default above 16 cores), and, when the trace has lock bounces,
  show only those. Click a cell to list the tasks that moved. "Focus this
  window" (or a double-click) places C1–C2 on that window, zooms the
  timeline to it, and highlights the task when only one moved.
  "Migrations of …" opens the source core's migration list.
- **Migrations:** right-click a task row (or a core in Core View) and
  choose "Migrations of …". A floating panel lists that task's or
  core's migrations within the analysis scope, with a summary: the
  cores involved, the busiest corridor, the median gap, and lock
  bounces. Click a migration to zoom the timeline to it; the panel stays
  open so you can step through the list. You can also add the summary
  to the investigation.
- **Long operations run in the background:** loading (with a progress
  bar and a Cancel button), Statistics, Trace Compare, report export, and
  workspace saving. The window stays responsive.
- **AI assistant (optional, off by default):** turn it on in Settings →
  AI and pick a provider (Ollama, OpenAI, Google Gemini, or a custom
  OpenAI-compatible endpoint). Then "Ask AI" appears on findings,
  Statistics rows, the Migrations panel, the Core Migration Heatmap,
  Trace Compare, and the investigation notebook, and the right panel
  gains an "AI" page, as in V1. Every "Ask AI" answer lands in that
  page's conversation. The page header shows the provider and whether
  data stays local or goes to the cloud (click either to open Settings
  → AI). An empty conversation lists V1's templates by intent (Start,
  Investigate, SMP, Verify, Compare). Templates that don't apply are
  greyed out with the reason, for example "Explain region" without two
  cursors or Trace Compare with one tab. Your most recent templates sit
  above the input box, and "More…" lists the rest. Type a question and
  press Enter to send (Shift+Enter for a new line). Stop abandons a
  pending answer. Times the answer cites become "Jump" and "Range"
  links: Jump centres the timeline and adds an annotation, Range places
  C1–C2 and zooms. Times outside the trace are not linked. Suggested
  follow-up questions appear as buttons. The status line shows the
  model, the response time, and the tokens used. The "⋯" menu copies,
  saves (Markdown), or clears the conversation. Each question carries a
  summary of the analysis (scope, time range, cursors, core and task
  load, busiest core paths, findings with their evidence times) and the
  last six exchanges. Only analysis results are sent, never the trace.
  The API key is read from an environment variable that you name and is
  never saved. Every answer is labelled "AI · unverified". You can keep
  it in the investigation as a hypothesis, where it is drawn in muted
  italics. Evidence keeps its solid bar and bold title. V1's tool calls
  (apply / skip / undo), Auto-investigate, What-if, and Optimize are not
  ported.
- **Settings** (Ctrl+,): theme, UI text size, timeline label font, row
  height, label column width, tag waveform style (step or linear), which
  panels are shown, and the AI assistant.

### Keyboard shortcuts

| Keys | Action |
|---|---|
| Ctrl+K | Command palette (every command, with its shortcut) |
| Ctrl+F, F3, Shift+F3 | Find, next match, previous match |
| Ctrl+, | Settings |
| F6 | Move keyboard focus between the timeline and the right panel |
| ← → (↑ ↓ in vertical layout) | Pan along time; with Shift, jump to the previous or next boundary |
| ↑ ↓ (← → in vertical layout) | Scroll rows |
| + / −, F or Ctrl+0, Ctrl+R | Zoom in or out, fit the trace, fit to the cursors |
| Tab, Shift+Tab | Highlight the next or previous task |
| C, Shift+C | Toggle a cursor, clear all cursors |
| B, A, Ctrl+Shift+B | Toggle a bookmark or annotation |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| H, V, D, I | Horizontal or vertical layout, toggle the theme, toggle STI rows |
| Ctrl+W, Ctrl+Tab | Close the tab, switch to the next tab |
| Esc | Clear the highlight |

When the right panel has keyboard focus:

- **Statistics:** ↑ ↓ Home End move between card headers and the rows of
  open cards, → ← open or close a card, and Enter or Space toggles a card
  or plots a row.
- **Marks:** ↑ ↓ select a mark and Delete removes it.
- Esc returns focus to the timeline.

## Command line

`btfviewer <command>` runs without opening a window. `btfviewer --help`
lists every command and its options.

| Command | Purpose |
|---|---|
| `info`, `health` | Trace summary and structural health (`--json`) |
| `stats`, `report` | Statistics sections (JSON) and the report (HTML, CSV, JSON) |
| `findings`, `migrations` | Rule-based findings; the core-migrations table (CSV) |
| `compare` | Baseline vs candidate (text, HTML, JSON); Δ = Baseline A − Candidate B |
| `analyze`, `verify` | CI regression gate against a baseline; rule checks with exit codes |
| `slice`, `perfetto`, `snapshot` | Export a time range as `.btf`, as Perfetto JSON, or the timeline as PNG |
| `workspace`, `investigation` | Inspect or extract a `.btfw`; read, repair, or export an investigation |
| `ai-test` | Offline or live AI evidence benchmark |
| `version` | Version and data-format schema identifiers |

Commands that take `--lo T --hi T` restrict analysis to that time window,
just as "Limit to C1–Cn" does in the GUI.

## Architecture

| Crate | Responsibility |
|---|---|
| `crates/btf-core` | Input formats (gzip, bzip2, ZIP), the parser, the trace model, indexes, and level-of-detail data for drawing |
| `crates/btf-analysis` | Statistics sections, findings and evidence, health, Trace Compare, migration and synchronization analysis, and the investigation model |
| `crates/btf-report` | HTML, CSV, and JSON reports; Perfetto; PNG; `.btfw` workspaces; and the `verify` and `analyze` gates |
| `crates/btf-ai` | Optional AI providers, tools, and the benchmark suite |
| `desktop` | The `btfviewer` executable: the CLI, the Slint UI (`desktop/ui/*.slint`), the application state, and view models |

The dependency direction is Slint UI → desktop view models → core and
analysis. `btf-core` and `btf-analysis` never depend on Slint or on
`desktop`, so the GUI, the CLI, and the reports all share one
implementation of each metric. Shared traces are immutable (`Arc<Trace>`).
Work that runs off the UI thread gets a snapshot of the data it needs and
returns its result to the UI thread. A result that arrives after the user
has changed scope or tab is discarded.

## Development

```bash
cargo test --workspace                          # unit tests and V1 golden parity
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
make smoke                                      # release build + headless smoke test
```

- [tests/README.md](tests/README.md) and
  [tests/parity/README.md](tests/parity/README.md) describe the golden
  fixtures and how to regenerate them from V1.
- [desktop/ui/README.md](desktop/ui/README.md) describes the UI files and
  the headless snapshot hooks (`BTFVIEWER_SNAPSHOT=out.png` plus options
  that open panels, press keys, or click widgets before capturing).
- [docs/v1-reference/](docs/v1-reference/README.md) records the V1
  behavior that V2 must keep.
- CI (`.github/workflows/btf-viewer-ci.yml`, job `rust`) builds and tests
  on Ubuntu, macOS, and Windows, and uploads each platform's executable.
