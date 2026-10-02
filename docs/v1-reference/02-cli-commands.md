# CLI commands (V1)

Source: `BTFViewer/btf_viewer_pkg/cli.py` (`_CLI_HELP` + each subcommand's
`argparse` definition). Verbatim as of the commit in `00-overview.md`.

```text
Headless analysis commands (desktop only — no GUI, no Qt window):

  info         Quick trace summary on stdout (--json for scripts).
  report       Full statistics export (Statistics panel → Export HTML).
  compare      Two-trace diff (Trace Compare dialog → Export).
  analyze      CI regression gate vs a baseline .btf or metrics JSON
               (--fail-on-regression; optional --ai narrative).
  ai-test      AI evidence/validator benchmark (tests/ai dataset).
               Offline fixtures by default; --models runs a live endpoint.
  migrations   Core Migrations table only (CSV).
  snapshot     Export a PNG/SVG image (timeline, migration inspector, or a
               statistics metric plot) without opening the GUI.
  perfetto     Export Chrome Trace JSON for https://ui.perfetto.dev
               (same as Export… → Perfetto).
  slice        Export a timestamp range as a smaller .btf
               (same as Export… → cursor-range BTF).
  workspace    Inspect / extract a portable .btfw workspace.
  verify       Check a trace against a JSON rule file — CI gate with stable
               exit codes (0 pass · 1 limit failed · 2 bad input · 3 internal).
```

TODO §22's V1-parity list maps onto these directly:

```bash
btfviewer trace.btf                              # == GUI mode, no subcommand
btfviewer info trace.btf                         # == `info`
btfviewer report trace.btf -o report.html        # == `report`
btfviewer compare baseline.btf candidate.btf      # == `compare`
btfviewer migrations trace.btf                   # == `migrations`
```

Potential V2 additions the TODO proposes (`stats --json`, `findings --json`,
`verify baseline.btf candidate.btf`) do not exist as-is in V1: `verify`
already exists but takes a rule file, not a second trace — reconcile that
naming collision before implementing the V2 command, don't silently
reinterpret it.

## `--format` (report / compare only)

```text
Output format (--format, report and compare only):
  html   Styled report (default when -o has no extension or ends in .html)
  csv    Tabular export (default when -o ends in .csv)
  json   Machine-readable statistics snapshot (report only)
  both   Write PATH.html and PATH.csv (or stem.html + stem.csv)
  all    Write PATH.html + PATH.csv + PATH.json (report only)

  report accepts all five; compare accepts html, csv, both.
```

`snapshot`'s own `--format` is unrelated (image format): `choices=("png", "svg")`.

## No-subcommand (GUI) mode

Running the executable with a bare trace path (or no arguments) opens the
GUI and restores the previous session from `btf_viewer.rc` if none is given.
GUI and CLI are the same executable in V1 already — TODO §0/§22's "same
executable" constraint is a preserve, not a new requirement.
