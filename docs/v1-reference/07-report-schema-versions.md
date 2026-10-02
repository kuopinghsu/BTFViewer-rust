# Report / session / case schema versions (V1)

Cross-reference of every versioned envelope a Rust port must either match
byte-for-byte or explicitly re-version (TODO §21, §28 — "never silently
reinterpret old data"):

| Envelope | Version marker | Value | File |
|---|---|---|---|
| Portable session / `.btfw` view-state | `SESSION_PORTABLE_VERSION` | `3` | `config.py` |
| `.btfw` workspace container | `WORKSPACE_VERSION` | `1` | `workspace.py` |
| AI investigation case | `CASE_VERSION` | `1` | `ai_case.py` |
| Notebook AI proposal envelope | `PROPOSAL_SCHEMA` | `"btf-viewer-nb-proposal/1"` | `investigation_ai.py` |
| Dock layout | `DEFAULT_DOCK_LAYOUT_VERSION` | `"12"` | `config.py` |
| `report --format json` / `--ai-package` snapshot | `schema` field | `"btf-viewer-stats/2"` | verified live: `python3 builds/btf_viewer.py report <trace> -o out.json --format json` → top-level `"schema"` key |

## HTML / JSON report contents (TODO §21)

The standalone HTML report and `report --format json` must include (per
TODO §21, cross-checked against `btf_viewer_pkg/html_report.py`'s actual
field set before treating this as exhaustive):

- BTFViewer version (`_APP_VERSION` — see `00-overview.md`)
- trace metadata / fingerprint
- analysis schema version
- scope + filters
- evidence quality (see `05-heuristic-disclaimers.md`)
- findings
- statistics
- investigation (when attached)
- limitations

No external server or CDN dependency — the HTML report is fully
self-contained (inline CSS/JS), matching the artifact-authoring constraint
this whole project already follows for its own generated pages.

## Where this is generated today (parity reference for the Rust port)

- Desktop: `btf_viewer_pkg/html_report.py`
- Web: `web/src/utils/htmlReport.js`

These two are kept in lockstep today (shared wording, shared version
constant via `APP_VERSION` re-exports) — TODO §27's "avoid recreating
migrated Rust algorithms in JavaScript" is asking the Rust port to
*replace* this Desktop/Web duplication with one `btf-report` implementation
both platforms call, not to add a third parallel implementation.
