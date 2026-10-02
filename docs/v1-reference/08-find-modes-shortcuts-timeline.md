# Find modes, keyboard shortcuts, and timeline interaction (V1)

Source: `web/src/App.vue`'s in-app "Keyboard shortcuts" help dialog — the
app's own authoritative, user-facing reference, quoted verbatim below
(Desktop's shortcut set is kept in lockstep with this; verify
`btf_viewer_pkg/mainwindow.py`'s shortcut registrations if the two ever need
reconciling). This is what the Slint shell's own shortcut table (TODO §12)
must reproduce.

## Find modes

`_PORTABLE_FIND_MODES` (`config.py`) — see `03-portable-session-workspace-schema.md`:

```text
contains, exact, regex, migrations, sti, intervals, lifecycle, pointers
```

## Keyboard shortcuts

| Key | Action |
|---|---|
| `H` / `V` | Horizontal / Vertical layout |
| `C` | Place cursor at hover / centre |
| `Shift+C` | Clear all cursors |
| `Ctrl+Z` | Undo cursor / mark changes |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |
| `Ctrl+F` | Open Find panel |
| `F3` / `Shift+F3` | Find next / previous match |
| `Ctrl+R` | Fit Cursors — zoom to the C1–Cn Scope |
| `Ctrl+G` | Jump to time |
| `Ctrl+Home` / `End` | Jump to trace start / end |
| `Ctrl+Shift+C` | Copy viewport to clipboard (no editor) |
| `Ctrl+W` | Close active tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous trace tab |
| `F` / `Ctrl+0` | Fit Trace — zoom to show the entire trace |
| `Shift+F` | Toggle Focus Mode |
| `Esc` | Exit Focus Mode |
| `G` | Toggle grid |
| `I` | Show/hide STI channels |
| `D` | Toggle dark/light mode |
| `Ctrl+S` | Open Snapshot Editor |
| `Ctrl+Shift+S` | Save viewport as SVG |
| `Ctrl+K` | Command palette |
| `Ctrl+B` / `B` | Add bookmark at current position |
| `Ctrl+Shift+B` / `A` | Add annotation at current position |
| `Shift+B` | Clear all bookmarks |
| `Shift+A` | Clear all annotations |
| `S` | Open Snapshot Editor |
| `+` / `-` | Zoom in / out (until Fit) |
| `Tab` / `Shift+Tab` | Next / previous segment |

## Mouse / trackpad

| Gesture | Action |
|---|---|
| Wheel | Scroll task rows |
| `Shift` + Wheel | Pan timeline left/right |
| `Ctrl`/`Cmd` + Wheel | Zoom at pointer |
| Middle-drag | Draw a time region and zoom in on release |
| `Ctrl` + left-drag | Measure time between two points (double-arrow ruler + Δtime) |
| Left-drag ruler | Pan timeline |
| Click timeline | Place/remove cursor (`Shift` = snap to segment boundary) |
| `Shift` + right-click | Clear all cursors |
| Arrows | Scroll time (time axis) or rows (orthogonal axis) |
| `Shift` + arrows | Jump to previous / next segment boundary |
| Move mouse | Live hover cursor in timeline and CPU-load view |
| Drag cursor/mark | Move the same cursor, bookmark, or annotation in both views |
| **Right-click timeline** | **Open context menu** (bookmark/annotation add lives here — not double-click; verified against `TimelinePanel.vue`'s `contextMenuEvent`-equivalent handler and desktop's `contextMenuEvent()` in `view.py`) |
| Context menu | Copy screenshot |
| Double-click ruler | Fit entire trace |
| Double-click segment | Zoom to segment; repeat to restore previous zoom |

Note the deliberate distinction: **double-click never adds a mark** — it
zooms (to a segment, or the label-column-resize auto-fit). Marks are added
via the keyboard (`B`/`A`/`Ctrl+B`/`Ctrl+Shift+B`) or the right-click
context menu. A past empty-state string in `emptyState.js`/`empty_state.py`
briefly said "double-click" for this and was corrected — treat any new
"double-click to add a mark" claim in the Rust port as a bug, not a feature
to preserve.
