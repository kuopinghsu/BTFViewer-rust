# Workspace fixtures (V1 parity)

Written by **live V1** (`report … --format json --save-workspace`, deflated
ZIPs), so they test reading a real V1 `.btfw`:

- `v1_embed.btfw` — `smp_basic.btf` embedded, plus health, findings and the
  investigation from `tests/investigation/inputs/api.json`.
- `v1_ref.btfw` — the same trace referenced by path (`--no-embed-trace`).

`crates/btf-report/src/workspace.rs` opens both, checks every member against
what V1 itself extracted, and re-saves a workspace that V1 reads back
(checked live in both directions when this was added; see `PROGRESS.md`).
