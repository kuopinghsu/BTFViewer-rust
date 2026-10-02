# V1 reference point

| Field | Value |
|---|---|
| Repository | `FreeRTOS-BTF-Trace` (this repo), `BTFViewer/` subtree |
| Commit | `a718a8657a53a9aaed171db811d40b1f59e9bf69` |
| Commit date | 2026-09-27 17:19:52 +0800 |
| Git tag | `btfviewer-v2-rust-reference` (annotated, local — see below) |
| `_APP_VERSION` (`btf_viewer_pkg/config.py`) | `1.0.1` |
| Desktop stack | Python 3 + PySide6 (Qt) |
| Web stack | Vue 3 `<script setup>`, built by Vite |
| Bundle | `scripts/bundle_viewer.py` concatenates `btf_viewer_pkg/*.py` into `builds/btf_viewer.py` (single-file desktop distributable); `builds/btf_viewer.html` is the single-file web build |

To reproduce this exact reference point:

```bash
git checkout a718a8657a53a9aaed171db811d40b1f59e9bf69 -- BTFViewer
# or, if the tag is present locally:
git checkout btfviewer-v2-rust-reference -- BTFViewer
```

## Why this commit

This is simply "current HEAD" at the moment the Rust + Slint migration TODO
(`BTFViewer/rust/BTFVIEWER_V2_RUST_SLINT_TODO.md`) was first acted on — not a
specially curated stable point. `_APP_VERSION` (`1.0.1`) does not track a
public release cadence; treat the commit hash as the actual reference, not
the version string.

## Regenerating this snapshot

If V1 keeps changing while the Rust port is in progress (bug fixes,
wording fixes, etc.), re-run the extraction this document was built from
rather than hand-editing stale facts:

```bash
cd BTFViewer
grep -n '_APP_VERSION = ' btf_viewer_pkg/config.py
git rev-parse HEAD
```

...and re-check each fact against the file/constant cited in the sibling
documents in this directory before relying on it for parity tests.
