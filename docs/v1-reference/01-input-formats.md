# Supported input types (V1)

Source: `BTFViewer/btf_viewer_pkg/parser.py` (file-dialog filter string and
`_BTF_NAME_EXTS`), `BTFViewer/btf_viewer_pkg/workspace.py`.

| Extension | Meaning | Notes |
|---|---|---|
| `.btf` | Plain-text BTF trace | Primary format |
| `.btf.gz`, `.gz` | gzip-compressed `.btf` | |
| `.btf.bz2`, `.bz2` | bzip2-compressed `.btf` | |
| `.btf.zip`, `.zip` | ZIP archive containing one or more `.btf` members | Members named `*.btf` and not already `.btf.gz`/`.btf.bz2`; opening a multi-member archive lets the user pick which trace |
| `.btfw` | Portable workspace / demo pack | Both the portable-workspace container (embedded trace + view state + health + findings + investigation + HTML report) and the shareable demo-pack format — same container, `kind` field distinguishes them (see `03-portable-session-workspace-schema.md`) |
| `.xml` | Demo script | Scripted click-through narration format, unrelated to trace data itself |

The desktop file-open dialog filter (verbatim, `parser.py`):

```
Trace files (*.btf *.btf.gz *.btf.bz2 *.btf.zip *.btfw *.xml *.gz *.bz2 *.zip);;
Portable workspace / demo pack (*.btfw);;
```

## Container-format hardening already required (V1)

`parser.py` already guards against the malformed/hostile-input cases TODO
§6/§26 asks the Rust parser to cover — check these call sites for the exact
current limits before choosing Rust-side thresholds:

- ZIP `BadZipFile` handling
- entry enumeration filters (`*.btf` members only, `.btf.gz`/`.btf.bz2`
  members excluded from the "plain .btf members" listing)

Anything not yet covered in V1 (compression-bomb ratio limits, entry-count
caps, path-traversal rejection) should be treated as a **new** requirement
for the Rust parser, not a behavior to match — TODO §6 asks for it
explicitly even where V1 may not enforce it today; verify against the
current `parser.py` rather than assuming this list is complete.
