# Parity harness

The runnable cross-layer harness is the desktop crate test
`commands::tests::every_fixture_matches_its_v1_goldens`. It loads every
seeded fixture through `btf-core`, runs the shared `btf-analysis` and
`btf-report` paths, and compares `info`, migrations, Statistics/report,
health, and Perfetto output with `../expected/<trace-stem>/`.

Run it from the Rust workspace with:

```bash
cargo test -p btfviewer commands::tests::every_fixture_matches_its_v1_goldens -- --exact
```

Lower-level parser golden checks live in
`crates/btf-core/tests/golden_metadata.rs`; focused metric parity tests live
beside each analysis module. This directory remains documentation-only so the
harness exercises the actual single executable rather than duplicating its
assembly logic in a test-only crate.
