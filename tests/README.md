# Golden trace regression suite (TODO §4, Phase 1)

`traces/` holds input fixtures; `expected/<trace-stem>/` holds V1-generated
reference output. The cross-layer harness is
`desktop::commands::tests::every_fixture_matches_its_v1_goldens`; parser and
metric modules add focused parity tests beside their implementations. See
`parity/README.md` for the exact command.

## Seeded so far

| Fixture | Source | Expected output |
|---|---|---|
| `traces/smp_basic.btf` | decompressed from `tracedata/example-2cores.btf.gz` (repo root) | `expected/smp_basic/trace_model.json`, `expected/smp_basic/report_snapshot.json` |
| `traces/compressed_trace.btf.gz` | copy of the same source, still gzipped | `expected/compressed_trace/trace_model.json` (content-identical to `smp_basic`'s except the `file` field — proves decompression transparency) |
| `traces/basic_single_core.btf` | purpose-built single-core trace | full CLI golden set under `expected/basic_single_core/` |
| `traces/tick_health.btf.gz` | purpose-built TICK-health trace | full CLI golden set under `expected/tick_health/` |
| `traces/mutex_contention.btf` | V1 `slice` of `smp_basic` 1066807–1083263 (the MX phase: 6 mutex-blocking rows) | full CLI golden set |
| `traces/queue_activity.btf` | V1 `slice` of `smp_basic` 1127131–1143688 (QP/QC phase: a queue with 72 send/recv holds) | full CLI golden set |
| `traces/intervals.btf` | V1 `slice` of `smp_basic` 1105220–1119439 (NC/NW phase: 144 interval instances) | full CLI golden set |
| `traces/priority_inheritance.btf` | V1 `slice` of `smp_basic` 1147171–1251145 (Low/Med/High phase: `priority_inherit` episodes, "Mutex inherit + L/M/H") | full CLI golden set |
| `traces/lifecycle.btf` | V1 `slice` of `smp_basic` 1241982–1250197 (SR/SF phase: task suspend/resume/delete) | full CLI golden set |
| `traces/tags.btf` | V1 `slice` of `smp_basic` 1249934–1310445 (TL phase: 61 tag samples) | full CLI golden set |
| `traces/preemption.btf` | V1 `slice` of `smp_basic` 1142698–1147825 (PS/PF phase: `set_priority` and heavy preemption) | full CLI golden set |
| `traces/smp_migration.btf` | V1 `slice` of `tracedata/example-8cores.btf.gz` 1015239–1030000 (121 migrations over 8 cores) | full CLI golden set |
| `traces/migration_ping_pong.btf` | V1 `slice` of `tracedata/example-4cores.btf.gz` 1014540–1040000 (34 ping-pongs; V1 only counts a 3-core cycle, so a 2-core trace never has any) | full CLI golden set |
| `traces/malformed_lines.btf` | `tags.btf` plus 6 injected bad lines (bad timestamps, too few fields, blank, unknown type) | full CLI golden set |
| `traces/large_lod.btf.gz` | `traces/gen_large_lod.py` (2 cores, 4 tasks, 10,000 segments per task: a fitted row is drawn as LOD groups) | full CLI golden set |
| (window of `migration_ping_pong.btf`) | V1 `info`/`migrations`/`report` with `--lo 1020000 --hi 1030000` | `expected/cursor_scope/` |

Every trace in TODO §4's list is seeded. `archive_trace.btf.zip` is
checked for decompression transparency in `btf-core` (`format::source`)
rather than with its own golden set. The harness compares
`cursor_scope` exactly for `migrations`, and for `info`/`report` after
blanking the documented V2 divergences for a window: `summary.tasks`
(tasks active in the window, not the whole trace), `time_min`/`time_max`
(the window's bounds), and `sync_objects` (state from before the window
is unknown). It also blanks the `timestamp_skips` health summary, which
V2 rewords on purpose (line numbers and reasons, short rows counted too);
V1's bad-timestamp count is still compared through `meta._skipped_lines`.

## Smoke test of a built executable

`smoke.sh` runs a built `btfviewer` headlessly: `version`, `info` on
plain, gzip, bzip2 and zip-member traces, a report from a Unicode path
longer than Windows' 260-character limit, findings / migrations /
Perfetto / compare exports, a software-rendered timeline PNG, and a
clean failure on a missing file. It needs no display or GPU. CI runs it
on Linux, macOS and Windows after the release build; locally:

```bash
make -C BTFViewer/rust smoke
```

## How these were generated (reproduce / extend with this)

```bash
cd BTFViewer
gunzip -k -c ../tracedata/example-2cores.btf.gz > rust/tests/traces/smp_basic.btf
cp ../tracedata/example-2cores.btf.gz rust/tests/traces/compressed_trace.btf.gz

python3 builds/btf_viewer.py info rust/tests/traces/smp_basic.btf --json \
  > rust/tests/expected/smp_basic/trace_model.json
python3 builds/btf_viewer.py report rust/tests/traces/smp_basic.btf \
  -o /tmp/report.json --format json
python3 builds/btf_viewer.py migrations rust/tests/traces/smp_basic.btf \
  > rust/tests/expected/smp_basic/migrations.csv
python3 builds/btf_viewer.py slice rust/tests/traces/smp_basic.btf \
  --lo 1100000 --hi 1150000 -o rust/tests/expected/smp_basic/slice_1100000_1150000.btf
python3 builds/btf_viewer.py perfetto rust/tests/traces/smp_basic.btf \
  --lo 1100000 --hi 1150000 -o rust/tests/expected/smp_basic/perfetto_1100000_1150000.json
```

For a whole fixture at once, `rust/tests/gen_goldens.sh <name> <trace>`
(run from `BTFViewer/`) writes every golden file for it — this is how
`basic_single_core` and `tick_health` were produced.

`statistics.csv` is V1's `report --format csv` output, with the trace
basename as the trace name. `btf-report`'s
`statistics_csv_matches_every_v1_golden` compares it byte for byte.

`findings.json` and `investigation_findings.json` are the `findings` /
`investigation_findings` arrays of `report_snapshot.json`, re-serialised
with `json.dumps(..., indent=2, sort_keys=True)` plus a trailing newline.

`builds/btf_viewer.py` needs Python >= 3.12 (it uses backslashes inside
f-string expressions) and imports PySide6 at module load even for
headless subcommands. On a machine without PySide6, `tests/qtstub.py`
installs a permissive fake `PySide6` so the CLI paths (which never touch
Qt at runtime) still run:

```bash
cd BTFViewer
PYTHONPATH=rust/tests python3.13 -c "import qtstub, sys, runpy; \
  sys.argv = ['btf_viewer.py', 'migrations', 'rust/tests/traces/smp_basic.btf']; \
  runpy.run_path('builds/btf_viewer.py', run_name='__main__')"
```

Only trust it for headless commands; anything that actually renders
(`snapshot`, the GUI) would silently produce stub output.

## Normalization — do this before committing any new golden file

V1's JSON output is **not otherwise deterministic across machines/runs**;
strip these before saving as an "expected" fixture, or the golden compare
will fail on unrelated noise:

- `info --json`'s `"file"` field is the **absolute path** the CLI was
  invoked with — rewrite it to the fixture's path relative to
  `BTFViewer/rust/` (e.g. `"tests/traces/smp_basic.btf"`).
- `report --format json`'s `"generated"` field is a wall-clock ISO
  timestamp — replace with a fixed placeholder
  (`"<normalized-for-golden-fixture>"`), don't compare it.
- `report --format json`'s `"generator"` field embeds `_APP_VERSION`
  (currently `"BTFViewer 1.0.1"`, see `../docs/v1-reference/00-overview.md`)
  — this one is legitimately meaningful (which V1 build produced this
  golden), but expect it to go stale if V1's version bumps without
  regenerating fixtures; don't silently rewrite it away.
- Re-serialize with `sort_keys=True` and a trailing newline so future diffs
  are line-level, not whole-blob noise.

None of `segments.json`, `migrations.json`, `intervals.json`, `sync.json`
exist as separate V1 CLI outputs today — V1 bundles everything the CLI
exposes into one `info`/`report` JSON. TODO §4 wants per-domain files.
Either add a V1-side `--ai-package`-style granular dump before treating
those as "V1 ground truth", or — more likely — generate them from the
**Rust** `Trace`/analysis structs directly once Phase 2/5 exist and
cross-check *those* against the coarser V1 `report --format json` numbers
(segment counts, migration counts, etc. must still agree) rather than
expecting V1 to hand you a pre-split fixture.
