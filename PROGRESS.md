# V2 Rust+Slint migration — progress

Tracks status against `BTFVIEWER_V2_RUST_SLINT_TODO.md`. This is a
multi-month rewrite; nothing below implies more than what's listed as done.

## Done

**Phase 0 — Freeze V1 Behavior** (§3)
- [x] Tag the current V1 implementation: local annotated tag
      `btfviewer-v2-rust-reference` on commit `a718a8657a53a9aaed171db811d40b1f59e9bf69`
      (not pushed anywhere).
- [x] Recorded version/build, input types, CLI commands, portable-session /
      workspace schemas, Statistics section registry (pointer, not a
      duplicate — see rationale in the file itself), heuristic disclaimers,
      settings defaults + AI presets, report schema versions, Find modes,
      keyboard shortcuts, and timeline mouse/keyboard interaction — all in
      `docs/v1-reference/`, each fact cited to the exact V1 file/constant it
      came from.

**Target Architecture scaffold** (§1)
- [x] Cargo workspace at `BTFViewer/rust/` (the plan's own tree diagram
      roots at `BTFViewer/`; adapted one level down since `BTFViewer/`
      already holds the V1 Python/Vue tree).
- [x] `crates/btf-core`, `crates/btf-analysis`, `crates/btf-report`,
      `crates/btf-ai`, `desktop/` (bin crate, CLI-only stub — **no Slint
      dependency added yet**, intentionally, per §12 "only begin after
      parser and core-analysis parity tests pass").
- [x] Every module directory from §1's tree exists with a doc comment
      describing its future scope and the TODO section(s)/V1 file it
      corresponds to — no logic implemented.
- [x] `cargo fmt --check`, `cargo clippy --workspace --all-targets`,
      `cargo build --workspace`, `cargo test --workspace` all pass clean
      (§31's CI gate, zero external dependencies so this runs offline).

**Phase 1 — Golden Trace Regression Suite** (§4) — seeded, not built out
- [x] 2 of ~16 fixtures: `tests/traces/smp_basic.btf` (decompressed from
      the repo's existing `tracedata/example-2cores.btf.gz`) and
      `tests/traces/compressed_trace.btf.gz` (the same source, still
      gzipped — proves decompression transparency: their `info --json`
      output is byte-identical except the `file` field).
- [x] `tests/expected/{smp_basic,compressed_trace}/trace_model.json` +
      `tests/expected/smp_basic/report_snapshot.json`, generated from the
      real V1 CLI (`builds/btf_viewer.py info --json` / `report --format
      json`), with non-deterministic fields normalized (see
      `tests/README.md` for exactly which fields and why).

**Phase 3 — Rust BTF Parser** (§6) — started: tokenizing pass only
- [x] `btf_core::format`: `try_parse_btf_int` (decimal + `0x`/`+0x`/`-0x`
      hex, port of `_try_parse_btf_int`) and `is_meta_key` (port of
      `_META_KEY_RE`), each with unit tests including the exact edge cases
      V1's regexes accept/reject. One known, documented divergence: decimal
      digits are ASCII-only here vs. Python's Unicode-`\d` default (real
      timestamps are ASCII; revisit only if a fixture ever proves otherwise).
- [x] `btf_core::trace::Metadata` — the `#key value` header dict + the
      `timeScale` accessor (defaults to `"ns"`, matching V1).
- [x] `btf_core::parser::parse_lines` — V1's `_parse_btf` "Phase 1: file
      reading" only: splits every line into metadata or a `RawEvent`
      (`time,source,src_inst,event_type,target,tgt_inst,event,note`),
      applying V1's exact validation (`≥7` CSV fields, numeric timestamp,
      the same `split(",", 8)` 9-field cap — verified against real Python
      behavior, not assumed: an earlier version of this port's own test
      wrongly assumed the note field absorbs a 10th comma-separated field;
      it doesn't, `parts[8]` is simply unread by both V1 and this port).
      Also ported: `_parse_task_name` (`format::task_name::parse_task_name`
      — all three raw-name forms `[core/task]name` / `name[task]` /
      `name(task)`, plus IDLE-variant detection; each grammar's exact
      regex-backtracking behavior was hand-traced against real Python
      output, not assumed — see the module's own doc comments and tests for
      the specific cases that pinned each one down, e.g. the lazy
      `(.+?)\[id\]$` suffix form and the IDLE pattern's two separate `\s*`
      groups), `_is_core_entity`, and `_core_from_task_entity`.
- [x] `crates/btf-core/tests/golden_metadata.rs` — an integration test
      that reads the *real* `tests/traces/smp_basic.btf` fixture and checks
      `parse_lines`'s metadata output against the hand-verified values from
      `tests/expected/smp_basic/trace_model.json`'s `meta` object (values
      hardcoded in the test rather than parsed from JSON, to avoid adding a
      JSON dependency this early). A second test in the same file wants to
      cross-check the still-gzipped fixture too, but currently no-ops
      (prints "skipping") since gzip decompression isn't implemented yet.
- [x] `parser::segments::reconstruct_segments` — V1's "Phase 2"
      resume/preempt state machine (two passes per timestamp: resume opens
      the next task's segment, naked preempt closes the previous one — see
      the module doc comment for exactly why "naked" ends up meaning
      "every preempt line" for a core-sourced emitter like this fixture,
      confirmed by hand-tracing, not assumed from the name alone) +
      `drawable_time_range` (the *separate*, tighter span V1 actually
      reports, ported from `_drawable_time_range` — distinct from the raw
      Phase-1 time bounds, which run wider because they include the
      boot-time `task_create` burst).
      The later parser batches now also cover STI/TICK routing, intervals,
      tags, lifecycle, synchronization, priority events, compressed sources,
      and bounded malformed-line diagnostics; see their current entries
      below. `.btfw` trace-source loading remains separate workspace work.
- [x] `parser::migrations::detect_migrations` — V1's Phase-3
      `_build_migration_index`: groups the reconstructed `Segment`s by
      merge key (`format::task_name::task_merge_key`, also newly ported —
      collapses `[0/1]MyTask`/`[1/1]MyTask` into one cross-core task
      identity) and records a `Migration` for every core change between
      consecutive same-task slices, excluding IDLE/`TICK` groups and
      merge keys with fewer than 2 segments. Deliberately does **not**
      re-sort each merge-key's segment list by start time before scanning
      — V1 doesn't either, trusting insertion order; this port relies on
      the same property to stay behaviorally identical rather than "more
      correct than V1" in a way that could produce a different order on
      data where the two approaches diverge. `migrated_task_count` (count
      of distinct merge keys with >=1 migration) is the full-trace-scope
      reduction of `_trace_summary_snapshot`'s `mig_tasks`.
- [x] `format::sti` + `parser::sti::build_sti_derived` — V1's
      `_build_sti_derived`: single pass over every `STI`-type raw event
      (`TICK` excluded, same as V1's own Phase 1) routes each into an
      `interval_start`/`interval_stop` marker, a tag-channel sample, or a
      regular channel. Ported: `_is_tag_sti_channel` (all 9
      `tag[0-7]?_event` spellings, case-insensitive — enumerated directly
      rather than hand-rolling the regex, since there are exactly 9 valid
      strings), `_parse_interval_note` (the `"IID tid:TASKID"` vs. bare-id
      note forms and the pairing key each builds), `_parse_tag_value` /
      `_tag_raw_uint32` (hex vs. float-then-truncate-then-mask-to-u32
      parsing), the LIFO stack-based interval pairing (sorted by
      `(time, is_start_ord)` so same-tick starts pair before stops), and
      `_sti_channel_sort_key` / `_id_sort_key`. One real finding along the
      way: `sti_channels` and `tag_channels` **overlap** in V1 — a tag
      channel is added to the general channel set unconditionally, *and*
      separately tracked as a tag channel; this was not obvious from
      `_build_sti_derived`'s own variable names and is pinned down by a
      test (`regular_and_tag_channels_both_land_in_sti_channels`).
      **Not implemented**: `sti_by_target` and `marker_by_id` (two of the
      9-tuple's outputs — UI-navigation groupings with no golden-number
      cross-check to verify against, deferred rather than guessed at).
- [x] **Six exact golden-parity numbers now, cross-checked against the
      real V1 CLI, not just the JSON fixture** — segment count (2899),
      `drawable_time_range` = `(1013290, 1310636)` / span 297346 (matching
      V1's own `info` CLI output verbatim, not merely the JSON's derived
      `span_ns`), migration count (610) + migrated-task count (43), and
      now STI event count (3134) — `trace_model.json`'s
      `summary.migrations` / `summary.migrated_tasks` / `summary.sti_events`.
      Also cross-checked, though not itself a `trace_model.json` field:
      this fixture's 736 `interval_start` + 736 `interval_stop` raw lines
      pair into exactly 736 instances with 0 unmatched, and its 297
      `tag0_event` lines all become valid samples — both counted directly
      from the raw `.btf` text, not asserted from memory. The raw Phase-1
      time bounds (`SegmentReconstruction::time_min`/`time_max`,
      1013196…1310636, span 297440) intentionally do **not** match the
      drawable range — that gap is what `drawable_time_range` exists to
      close, and is itself pinned down by a test so it can't silently
      drift.
- [x] Confirmed one real finding worth recording: V1's `RawEvent`
      dataclass declares `src_inst`/`tgt_inst` as columns, but
      `parser.py`'s actual hot loop never reads them for `T`/`STI` events —
      this port keeps them as raw unparsed strings rather than fabricating
      an integer-parsing rule V1 itself doesn't apply.
- [x] `format::sync` + `parser::sync::build_sync_object_data` — V1's
      `_build_sync_object_data`: replays every `create`/`take`/`give`/
      `delete`/`send`/`recv` STI event on a `mutex`/`sem`/`queue` target,
      in one global `(time, action)`-sorted pass, into per-object hold
      intervals plus a flat, time-sorted correctness-issue list. Needed
      (and added) two display-side helpers that a previous pass had
      explicitly deferred as "not needed for reconstruction itself":
      `task_name::task_display_name` / `task_id_display_string` (ported
      from `_task_display_name`/`_task_id_display_string`, plus
      `idle_task_index`/`normalize_idle_name`) — sync-object issues need a
      human-readable task label, unlike segment/migration/STI
      reconstruction, which never format anything for display. Also added
      `segments::build_core_lookup` (per-core segment lists with TICK
      excluded, plus first-seen raw-name-per-merge-key) since sync-object
      tracking needs the same `(core_segs, task_repr)` pair V1 builds once
      in `_parse_btf` and reuses — priority-episode tracking (still not
      implemented) will need the exact same pair, so it's shared rather
      than rebuilt per caller. One correctness subtlety worth flagging for
      whoever ports priority tracking next: `_record_hold`'s `take`/`give`
      parameters are **positional roles, not "who ends up holding it"** —
      for a queue's send/recv pairing, the *sender* is passed as the
      `take` argument, so `holder_mk`/`holder_label` end up naming the
      sender, not the receiver. Ported literally (see `record_hold`'s doc
      comment), not "fixed", since this is V1's actual behavior.
      Real finding while building golden fixtures: the fixture's own
      `report_snapshot.json` `sync_objects` table (22 rows, one per
      object) already gives per-object `holds`/`issues`/`waiters`/
      `max_nest` counts under whole-trace scope — but for full-detail
      cross-checking (create/delete timestamps, exact issue kinds) this
      pass loaded `builds/btf_viewer.py` directly (the flat bundled app,
      not the `btf_viewer_pkg` package — importing the package standalone
      hits a `NameError` on `_LOD_SUMMARY_BINS`, since `from .config
      import *` never imports underscore-prefixed names; the bundled
      single-file app has no such module boundary) and read
      `trace.sync_objects`/`trace.sync_issues` straight from the real
      parser, which is what `real_fixture_matches_v1s_golden_sync_object_counts_exactly`
      asserts against: 22 objects, 132 holds total, exactly 3 issues (all
      `delete_while_held`), plus per-object spot checks.
- [x] `parser::lifecycle` — `scan_task_create_signals`/`build_task_create_index`
      (port of `_task_create_raw`/`_task_create_pri_raw` Phase-1 collection
      and the `_task_create_times`/`_task_create_repr` merge-key index
      built from it) plus `task_lifecycle_rows` (port of
      `_task_lifecycle_rows`, whole-trace scope only — V1's `lo`/`hi`
      scope-filtering isn't ported, matching every other query so far).
      Reused `parser::migrations::segments_by_merge_key` for `run_count`
      rather than re-deriving `seg_map_by_merge_key` a second time — see
      the correctness fix noted below.
- [x] `format::priority` + `parser::priority::build_priority_data` — port
      of `_build_priority_data`: priority-boost / mutex
      priority-inheritance episode tracking. `_PRIORITY_STI_RE`'s middle
      `(.+?)` group is genuinely ambiguous against the literal `pri:` that
      follows it (unlike every other lazy-group pattern ported so far,
      where the surrounding structure made the match unambiguous) — ported
      via direct simulation of the regex engine's backtracking (try every
      split point, shortest first) rather than assuming the common case,
      with a test (`a_task_ref_containing_pri_colon_still_resolves_...`)
      pinning down what happens when a task ref itself contains `"pri:"`.
      `task_display_name`/`task_id_display_string` (added last phase for
      sync-object labels) turned out to be needed here too, confirming
      they weren't a one-off.
- [x] **Correctness fix in already-shipped code, found while reusing it**:
      `parser::migrations`'s per-merge-key segment grouping
      (`group_by_merge_key_preserving_first_seen_order`) relied on
      segment-append order already coinciding with start-time order,
      documented as "V1 never explicitly sorts" — re-reading `_parse_btf`
      while looking for `seg_map_by_merge_key` (needed for lifecycle's
      `run_count`) found that V1's *call site* **does** explicitly sort
      each merge-key's list (`_lst.sort(key=_seg_start_key)`) immediately
      before passing it to `_build_migration_index`, which itself doesn't
      sort. Renamed the function to `segments_by_merge_key` (now `pub(crate)`,
      shared with `lifecycle`) and added the matching explicit sort.
      Confirmed via the existing golden test that this was a latent
      robustness gap, not an active bug on this fixture: migration
      counts (610/43) are unchanged with the sort added, since append
      order already matched start order here — but nothing guaranteed
      that for every trace, and now something does.
- [x] Two of my own test-authoring mistakes, not code bugs: wrote
      `real_fixture_matches_v1s_golden_priority_data_exactly` expecting
      `medium_tasks.len() == 45` and `2` `Med[93]` episodes from *eyeballing*
      a live-parser dump's printed Python list/count instead of counting
      it programmatically — the real values are 47 and 3. Both were
      caught by the test itself failing (`left` = my Rust code's actual
      — and correct — output; `right` = my miscounted literal), fixed the
      assertions, not the code.
- [x] 114 unit tests (`format`, `format::task_name`, `format::sti`,
      `format::sync`, `format::priority`, `parser`, `parser::segments`,
      `parser::migrations`, `parser::sti`, `parser::sync`,
      `parser::lifecycle`, `parser::priority`) + 2 integration tests, all
      passing; full CI gate (`fmt`/`clippy`/`build`/`test --workspace`)
      still clean, still zero external dependencies.

**This closes out V1's "Phase 3: post-processing" at the `btf-core`
parser layer** — segments, migrations, STI/interval/tag routing,
sync-object tracking, task lifecycle, and priority episodes are all
ported and golden-verified against the real V1 parser on
`tests/traces/smp_basic.btf`. What's left in `parser::mod`'s own
"not yet implemented" list is now empty for ordinary trace parsing —
everything else is either done or was
deliberately deferred as UI-navigation plumbing with no golden number to
verify against (`sti_by_target`/`marker_by_id`, `task_sort_key`).

- [x] **`btf-core::trace::Trace` assembly** — the TODO's own staged order
      is "golden tests → parser → Trace model → indexes → LOD →
      Statistics → …"; `trace::mod.rs` now has `Trace::from_text(text: &str)
      -> Trace`, calling `parse_lines` → `reconstruct_segments` →
      `detect_migrations`/`migrations_by_merge_key` → `build_core_lookup`
      → `build_sti_derived` → `scan_task_create_signals`/
      `build_task_create_index` → `build_priority_data` →
      `build_sync_object_data` in the same order `_parse_btf` does, and
      storing the results as fields (mirroring `BtfTrace`'s dataclass,
      `parser.py` ~line 2727) — but **only** the fields backed by
      something already implemented; deliberately excludes LOD pyramids,
      viewport bisect caches (`*_starts`), `core_task_order`/
      `core_task_segs`, full-trace statistics harvests, `tick_sti_times`/
      `tick_sti_counts`, `lock_bounce_migration_ns`, `task_affinity_mask`,
      and the sorted `tasks` list (needs `task_sort_key`) — none of it
      stubbed with placeholder values, all documented in `trace/mod.rs`'s
      own module doc as simply not built yet.
      One real ordering subtlety ported deliberately, not "cleaned up":
      V1 calls `_build_priority_data`/`_build_sync_object_data` with the
      **raw** Phase-1 `time_max` (to force-close anything still open at
      end-of-trace), and only computes the tighter *drawable* span
      afterward for the trace's own `time_min`/`time_max` fields —
      `Trace::from_text` passes `recon.time_max` (not the drawable one)
      into both builders, matching that exact order rather than the more
      "obviously correct at a glance" choice of reusing the trace's own
      displayed span for both purposes. Golden test
      `real_fixture_matches_every_previously_established_golden_number_at_once`
      re-checks 7 already-independently-verified numbers at once — its
      job isn't to establish new golden numbers, just to catch a
      wrong-field-wired-to-wrong-pass mistake in the assembly itself.
- [x] One more of my own test-authoring mistakes, caught immediately by
      the test itself (not a code bug): a new `migrations_by_merge_key`
      test used a same-tick preempt+resume of the *same* task across two
      cores (both logged at `ns=1100`) as a shortcut for "task migrates
      twice." That's a genuinely degenerate input for this state
      machine — the naked-preempt pass can't distinguish "this segment
      was reopened moments ago by this exact task's own resume" from
      "unrelated," so it immediately re-closes what Pass A just opened,
      net zero migrations. Real migrations in this fixture (and in the
      already-passing `a_task_moving_between_two_cores_is_one_migration`
      test) have the preempt and the other core's resume on **different**
      ticks; fixed the test to match that shape rather than changing the
      (correct) state-machine behavior.
- [x] 117 unit tests total (added `trace::tests`, one more
      `parser::migrations` test) + 2 integration tests, all passing; full
      CI gate still clean, still zero external dependencies.

- [x] `task_sort_key` (`format::task_name`) + `parser::scheduling::{scheduling_stats,
      gap_avg_max_ns}` — port of `_task_sort_key` and `_scheduling_stats`
      (whole-trace scope). Wired into `Trace::from_text` as three new
      fields: `tasks` (sorted merge-key list, TICK excluded — the field
      this crate's docs had been calling out as blocked on `task_sort_key`
      not existing; it now exists, so it's no longer deferred),
      `core_names` (numeric `Core_<N>` sort), `context_switches` +
      `core_gaps_ns`. `gap_avg_max_ns` matches Python's `round()`
      (round-half-to-even on an exact `.5`), not Rust's default
      round-half-away-from-zero — a real, if narrow, divergence risk that
      would only ever bite on an exact tie.
- [x] **First real end-to-end artifact: `btfviewer info <trace.btf>`**
      (`desktop/src/commands.rs`), built on `Trace::from_text` — the CLI
      is no longer a "not implemented yet" stub for at least this one
      subcommand. Verified **byte-for-byte** against a live
      `builds/btf_viewer.py info` run on the golden fixture (diffed the
      two programs' actual stdout, not just individual numbers): every
      line matches exactly except the `File:` line (different path
      argument, expected) and V1's trailing `TICK health:` line (which
      this port doesn't have the data to print yet, so it simply doesn't
      print anything, rather than a placeholder line). Two real V1 quirks
      reproduced deliberately, not "cleaned up": the text line's
      `Instrumentation: priority=… sync=… intervals=…` deliberately omits
      a `tags=` field that the `--json` payload has but the *text* line
      never prints (confirmed live, not assumed), and Python's `True`/
      `False` capitalization is matched rather than Rust's lowercase
      `Display` default. `--json` output, `--range` scoping, and TICK
      health are explicitly not implemented — see the command's own doc
      comment for the exact list.
- [x] `btf-report::time::format_time` — port of `timeline_util.py`'s
      `_format_time` (ns -> `s`/`ms`/`µs`/`ns` auto-scaling, 3 decimals).
      First code in `btf-report` (previously an empty stub); lives there
      rather than in `btf-core` since it's a display/report-formatting
      concern (shared by report export and the CLI), not a trace-model
      one — matches `btf-core`'s own "no UI/display formatting" scope.
- [x] 132 unit tests total (`format::task_name::task_sort_key` cases,
      `parser::scheduling`, `trace`, `btf_report::time`) + 2 integration
      tests, all passing; full CI gate still clean, still zero external
      dependencies in `btf-core`/`btf-analysis`/`btf-report`/`btf-ai` (the
      `desktop` bin only depends on those four in-workspace crates, still
      no Slint).

**Phase 5 — `btf-analysis` (§8), started.** Per an explicit user decision
(asked directly, mid-session, when "continue until UI is completed" ran
into the TODO's own Slint gate): follow the plan's staged order —
`btf-analysis` first, in Rust, with its own parity tests, *before* any
Slint/GUI code — rather than jumping ahead to a prototype window. Phase 5
lists ~31 metrics across Timing/Scheduling/SMP/Synchronization/
Application-Events; only 2 are done so far. This is intentionally the
start of a long stretch of similar work, not a milestone that closes
anything out.

- [x] `EvidenceQuality` (already scaffolded, unchanged) + new
      `MetricSummary`/`percentile_index`/`summarize_duration_samples` in
      `btf-analysis`'s own `lib.rs` — the "Phase 6 — Stable Statistics
      Schema" struct from the TODO itself
      (count/min/avg/max/p50/p90/p95/p99/p999/sigma/quality). Important
      distinction from every `btf-core` port so far: this is a **new**
      schema this crate defines for V2, not a mechanical 1:1 port of one
      V1 dict shape — V1 computes the same underlying numbers slightly
      differently in several ad hoc dicts across `parser.py`/
      `ux_explore.py` (`_duration_stats`, `_summarize_time_samples`, …).
      `summarize_duration_samples` ports `ux_explore.py`'s `_duration_stats`
      specifically (drops non-positive samples, nearest-rank percentiles
      via `percentile_index` — same formula as `parser.py`'s
      `_nearest_rank_index`/`_sync_object_stats_rows`'s already-ported
      `p95`/`p99` — round-half-to-even for `avg`/`sigma`).
      Moved the round-half-to-even helper into a new shared
      `btf-core::numeric` module (previously private inside
      `parser::scheduling`) rather than duplicating it a second time now
      that `btf-analysis` needs the identical rounding rule for the same
      reason.
- [x] `timing::{execution_samples_ns, execution_time_by_task,
      execution_time_overall}` — port of `_exec_slice_samples` +
      `_duration_stats` (whole-trace scope). First real `btf-analysis`
      metric. Golden-verified two ways on the same fixture: per-task (merge
      key "CS[10]": 175 samples) and whole-trace (2899 samples, matching
      `trace.segments.len()` exactly since every segment in this fixture
      happens to have positive duration) — both cross-checked directly
      against the live V1 parser's own `_duration_stats(_exec_slice_samples(...))`
      output, down to the raw 175-sample list itself (embedded as a
      `const` array in the test, not just the derived summary numbers).
- [x] `timing::{inter_arrival_samples_ns, inter_arrival_time_by_task}` —
      port of `_inter_arrival_samples` + `_duration_stats`. Shares a new
      `per_task_summary` helper with `execution_time_by_task` (group
      `trace.segments` by merge key via `parser::migrations::segments_by_merge_key`
      — made `pub`, not `pub(crate)`, since this is the first time
      something outside `btf-core` itself needs it — then summarize each
      group's samples). Golden-verified against CS[10] again: 174 samples
      (one fewer than execution's 175, since inter-arrival needs
      consecutive *pairs*).
- [x] `timing::{blocking_samples_ns, blocking_time_by_task}` — port of
      `_blocking_time_samples` + `_duration_stats`. Distinct from
      inter-arrival even though both walk the same consecutive-pairs-of-
      one-task's-segments shape: inter-arrival measures start-to-start
      (includes the earlier dispatch's own execution time), blocking
      measures *end*-to-start (excludes it) — a test
      (`blocking_samples_measure_end_to_start_not_start_to_start`) pins
      down the two giving different numbers on the same input so they
      can't silently collapse into one implementation later. Marked
      `EvidenceQuality::Measured`, not `Derived` — V1's own doc comment
      calls this "off-CPU gaps," not "contended wait time": it can't
      distinguish a voluntary yield from actual mutex/queue contention,
      so this function makes no claim beyond the raw measurement: that
      distinction is a `synchronization`-layer concern, not this one's.
      Golden-verified against CS[10] again: 174 samples, distinct numbers
      from inter-arrival's own 174-sample summary on the same task
      (min=13 vs. 29, avg=218 vs. 301, …) — confirms the two aren't
      accidentally computing the same thing despite the shared shape.
- [x] `timing::{response_samples_ns, response_time_by_task}` — port of
      `ux_explore.py`'s `analyze_response_times`, but **only its
      sample-generation core**, not the event-pairing/evidence-drill-down
      half (`worst_ev`/`min_ev`/`p50_ev`/…) — deliberately deferred to
      `findings`/`evidence` once those exist, per the design-decision note
      "How to resume" flagged before starting this. A third distinct
      "consecutive-pairs" shape alongside blocking/inter-arrival: the
      first dispatch's sample is its own execution duration (no earlier
      dispatch to be "ready" from); every later one is *this* dispatch's
      end minus the *previous* dispatch's end — end-anchored like
      blocking, but including the current dispatch's own execution time
      like inter-arrival includes the previous one's. Tests pin down all
      three giving different numbers on the same two-segment input.
      First metric marked `EvidenceQuality::Heuristic` rather than
      `Measured` — V1's own doc comment is explicit this is "not an
      explicit BTF release/completion pair," and the real UI attaches a
      disclaimer string per row; this crate has no per-metric disclaimer
      field, so the quality enum itself carries that "don't treat as
      ground truth" signal instead. Golden-verified two ways: first
      against my own hand-derivation of the algorithm, *then* against the
      actual end-to-end `analyze_response_times(harvest_ux_events(trace))`
      call (not just the hand-derivation) to rule out sharing the same
      misunderstanding twice — both agreed exactly (175 samples for
      CS[10]).
- [x] 163 unit tests total (17 in `btf-analysis` now: `lib.rs`'s
      `MetricSummary`/`percentile_index` cases plus `timing`'s execution +
      blocking + response + inter-arrival cases, seven of them
      exact-golden-fixture checks) + 2 integration tests, all passing;
      full CI gate still clean, still zero external dependencies anywhere
      in the workspace.
- [x] `timing::dispatch_latency_by_task` — port of `_dispatch_latency_by_mk`,
      again only its sample-generation core (same defer-to-`findings`
      decision as `response`, for its `min_seg`/`max_seg`/`points`
      evidence-drill-down fields). This one needed a real `Trace` schema
      addition, not just a new function: V1 pairs two things this crate's
      `Trace` didn't retain anywhere — a task's "ready" signals (creation
      time, already had this; **plus** `task`-channel STI `resume Name`
      notes, which nothing had captured before) against its segment
      starts. Added `parser::lifecycle::task_resume_ready_signals`
      (deliberately *not* reusing `task_lifecycle_rows`'s note-parsing —
      an unnamed `resume` is silently dropped here, not given a fallback
      identity, matching V1's own `if not task_label: continue`) and a
      new `Trace.task_resume_ready_signals: Vec<(String, i64)>` field,
      populated in `Trace::from_text` alongside the existing
      `task_create_times`. `Trace`'s own module doc now explains *why*
      it's this narrow, purpose-built field and not a general "keep the
      raw events around" bag (V1's `BtfTrace.sti_events` is exactly that
      bag; this crate has deliberately avoided reproducing it, adding
      only the specific derived signal each new metric actually needs).
      First metric marked `EvidenceQuality::Derived` — it pairs two
      independently measured facts (a ready signal, a segment start)
      rather than reading one recorded quantity directly, distinct from
      `Measured` (execution/blocking/inter-arrival) and `Heuristic`
      (response). One subtlety caught while writing the test before it
      ran, not after a failure: V1's `_add` itself only rejects a
      *negative* latency (a same-instant ready+dispatch is a valid
      zero-latency sample at that layer) — but `summarize_duration_samples`
      (mirroring V1's own downstream `_duration_stats`) filters samples
      to strictly `> 0` before computing any statistic either way, so a
      zero sample is kept at the `dispatch_latency_by_task` layer for
      fidelity to `_add`'s own logic, then still never surfaces in the
      returned `MetricSummary` regardless — ported both layers' behavior
      correctly instead of only checking the end-to-end observable result
      and mistakenly "simplifying" one of them away.
      Golden-verified against SR0[97] (the task with the most
      dispatch-latency samples in this fixture, 5) and against the
      fixture-wide total sample count across all 59 merge keys (67 —
      matches 59 `task_create` signals + 8 resume-note signals, none
      dropped) — both against the real `_dispatch_latency_by_mk(trace)`
      output directly, not a hand re-derivation.
- [x] 169 unit tests total (143 `btf-core` + 21 `btf-analysis` + 5
      `btf-report`) + 2 integration tests, all passing; full CI gate still
      clean, still zero external dependencies anywhere in the workspace.
- [x] `timing::{period_samples_ns, period_by_task}` + a new
      `PeriodSummary` struct — port of `analyze_task_periods`. First
      Timing metric that **doesn't** return `MetricSummary` at all: V1's
      real output here (a period *estimate*, plus missed/extra/burst
      dispatch counts relative to it) is a genuinely different shape than
      count/min/avg/max/percentiles/sigma, so it gets its own struct
      rather than being forced into the shared schema — `timing/mod.rs`'s
      own module doc now says so explicitly, so a future reader doesn't
      assume every metric must fit `MetricSummary`.
      Reuses `inter_arrival_samples_ns` directly for the gap list (V1's
      own `analyze_task_periods` reads the *identical*
      `nxt.start - prev.start` computation, just reached through the
      `harvest_ux_events` "inter" pipeline instead of calling
      `_inter_arrival_samples` directly — confirmed by reading
      `_harvest_ux_events_from_segments`, not assumed from the name
      alone) rather than re-deriving the same formula a second time.
      That same pipeline also excludes IDLE/TICK tasks before
      `analyze_task_periods` ever sees them — a filter
      `inter_arrival_time_by_task` itself doesn't have (and shouldn't;
      it ports `_inter_arrival_samples` directly, which has no such
      filter) — so `period_by_task` adds its own IDLE/TICK exclusion
      specifically, rather than either skipping the filter (wrong) or
      retrofitting it onto the unrelated `inter_arrival` function
      (would silently change that function's own already-verified
      behavior).
      Marked `EvidenceQuality::Heuristic` — the headline missed/extra/
      burst counts are threshold-based judgment calls (1.5×/0.5×/0.25×
      of the estimated period) about what counts as "off-schedule," not
      direct measurements, distinct from `inter_arrival_time_by_task`
      reporting the same underlying gaps as a plain, unclassified
      `MetricSummary`.
      Two tests exercise `expected`'s fallback branch (median gap
      non-positive -> use rounded mean; mean rounds to zero too -> floor
      at `1`) by calling the private `summarize_period` helper directly
      with a hand-built slice — confirmed first that this branch is
      genuinely unreachable through the public `period_by_task` path
      (`inter_arrival_samples_ns` already filters gaps to `> 0`, so a
      sorted all-positive list can never have a non-positive median),
      matching this workspace's existing practice of still porting a
      guard V1 has even where the immediate caller can't trigger it.
      Golden-verified against CS[10] (10 fields: count, expected, min,
      avg, max, p95, p99, jitter, rms, cv, missed, extra, burst — all
      exact) and the fixture-wide row count (53 of 59 tasks — the rest
      excluded by IDLE/TICK or the 3-gap minimum), both against the real
      `analyze_task_periods(harvest_ux_events(trace))` output directly.
- [x] 175 unit tests total (143 `btf-core` + 27 `btf-analysis` + 5
      `btf-report`) + 2 integration tests, all passing; full CI gate still
      clean, still zero external dependencies anywhere in the workspace.

**Out-of-band: gzip/DEFLATE support (§26's container hardening, pulled
forward).** Triggered by the user running `btfviewer info
tests/traces/compressed_trace.btf.gz` and hitting "stream did not contain
valid UTF-8" — `run_info` was reading every file with plain
`std::fs::read_to_string`, which can't handle a `.gz`'s binary bytes at
all. This was a known, already-documented gap (`naive_gunzip` in
`golden_metadata.rs` was a literal `None`-returning placeholder), but
real usage hit it directly, so it jumped ahead of the Phase-5 metric
backlog above rather than waiting.

- [x] `format::inflate` — a from-scratch DEFLATE decoder (RFC 1951): bit
      reader (LSB-first, per §3.1.1), canonical Huffman table
      construction + decode (§3.2.2), stored/fixed-Huffman/dynamic-Huffman
      blocks, the length/distance extra-bits tables (§3.2.5), and the
      code-length run-length symbols (16/17/18, §3.2.7) dynamic blocks use
      to compress their own Huffman tables. Zero dependencies, matching
      `btf-core`'s own constraint — no `flate2`/`miniz_oxide`. Verified
      against real tool-generated test vectors (Python
      `zlib.compressobj(level, DEFLATED, -15)`), not hand-encoded bits:
      one forcing a fixed-Huffman block with back-references, one forcing
      a dynamic-Huffman block (confirmed the BTYPE bits live, not
      assumed) exercising the run-length code-length symbols.
- [x] `format::gzip` — RFC 1952 container on top of `inflate`: header
      parsing (all four optional-field flags: FEXTRA/FNAME/FCOMMENT/FHCRC),
      trailer verification (CRC32 — a from-scratch table-based
      implementation, checked against the standard `"123456789"` /
      `"The quick brown fox…"` test vectors — and ISIZE). Verified against
      a real Python-generated gzip file, and — the actual reported bug —
      against the real `tests/traces/compressed_trace.btf.gz` fixture
      end-to-end: decompresses byte-for-byte identical to its plain
      `smp_basic.btf` sibling and re-parses identically
      (`golden_metadata.rs`'s `naive_gunzip` placeholder is gone; the test
      is a real, non-skippable check now).
- [x] `format::source::load_source` — reads a file, sniffs the gzip magic
      bytes (matching `_sniff_compression`'s own magic-byte-first,
      extension-fallback order — though this function only needs to
      distinguish gzip from not-gzip), decompresses if needed, then
      lossily decodes as UTF-8 (`errors="replace"`-equivalent), matching
      every branch of V1's own `_open_btf_text` doing the same. Wired into
      `desktop::commands::run_info` in place of the raw
      `std::fs::read_to_string` that couldn't handle binary input at all —
      confirmed by re-running the user's exact reported command against
      the rebuilt binary.
- [x] 12 more unit tests (`inflate`: 6, `gzip`: 4, `source`: 2) + the
      now-real `compressed_and_plain_fixtures_agree_once_decompressed`
      integration test; 155 unit tests total (141 `btf-core` + 9
      `btf-analysis` + 5 `btf-report`) + 2 integration tests.
      `.bz2`/`.zip`/`.btfw`
      containers are still not implemented — `load_source` only
      distinguishes "gzip" from "not gzip" and will silently misdecode a
      bz2/zip file as garbage text rather than naming the real problem;
      this is called out explicitly in `source.rs`'s own module doc so
      it doesn't get mistaken for full container-format coverage.

**Continued Phase 5, three more Timing metrics in one push (user asked to
"continue until UI interface is completed, do not stop").**

- [x] `timing::{TaskJitterSummary, jitter_by_task}` — port of
      `unified_jitter`: a per-task jitter-and-cv dashboard across six
      sample categories (exec/block/inter/response/dispatch/wakeup).
      Two real findings from reading `unified_jitter` closely instead of
      assuming its shape from the name: (1) **`wakeup` is mathematically
      identical to `block`** — proved algebraically from V1's own
      `wait_ns = dur - exec_ns` formula, then confirmed against the real
      output for CS[10] (1502/1.9429, exactly matching `block`), so
      `wakeup_by_task` just reuses `block`'s own jitter/cv rather than
      recomputing anything. (2) **exec/block/inter/response exclude
      IDLE/TICK tasks; `dispatch` does not** — traced to
      `_harvest_ux_events_from_segments` filtering IDLE/TICK per-task
      before generating those four event kinds, while
      `_dispatch_latency_by_mk` (dispatch's own source) has no such
      filter at all; confirmed on the real fixture that IDLE0[2]/IDLE1[3]
      each still get a jitter row (from their one dispatch-latency sample
      alone) with every other category at zero. `TaskJitterSummary`
      deliberately has **no single `quality` field** — its six categories
      genuinely span `Measured`/`Derived`/`Heuristic` (mirroring each
      category's own dedicated function), and picking one would
      misrepresent at least one of them; documented as a decision, not
      an oversight. Refactored `dispatch_latency_by_task` to expose its
      raw per-task sample lists as a private
      `dispatch_latency_samples_by_task` so `jitter_by_task` could reuse
      them instead of recomputing ready-signal pairing a second time.
      Golden-verified against CS[10] (all six categories, plus confirming
      wakeup==block on the real numbers, not just the derivation), a spot
      check on IDLE0[2], and the fixture-wide row count (59 — every
      task).
- [x] `timing::{SwitchOverheadRow, switch_overhead_by_core}` — port of
      `_switch_overhead_rows`. Per-*core*, not per-task, reusing the same
      inter-slice gap computation `btf_core::parser::scheduling::scheduling_stats`
      already sums across every core, just broken out core by core with
      min/avg/max/total/percent-of-span. `EvidenceQuality::Measured`
      (V1's own tuple has no quality concept at all; added one anyway per
      Phase 5's "every metric must carry evidence quality" requirement,
      rather than leaving a metric unclassified because V1's raw shape
      happened not to need it). Golden-verified against both fixture
      rows exactly, plus a cross-check the golden dump itself doesn't
      make explicit: summed switch counts across cores (1728+1169=2897)
      match `Trace.context_switches` exactly, since both ultimately come
      from the same underlying gaps.
- [x] `timing::{CoreIdleRow, IdleAnalysis, idle_analysis}` — port of
      `_idle_analysis_rows`: per-core IDLE-time breakdown plus a
      sweep-line computation of the longest stretch where *every* core
      was IDLE simultaneously. Two subtleties caught by reading the
      source closely rather than assuming a "sum some spans" port would
      suffice: (1) Python's `max()` returns the **first** maximal element
      on a tie, while Rust's `Iterator::max_by_key` returns the **last**
      — used a manual first-wins loop for `longest_start_ns` instead,
      since a real trace could plausibly have two idle fragments of
      identical duration. (2) the all-cores-idle sweep sorts
      `(time, delta)` events with **end** (`-1`) sorting before **start**
      (`+1`) at the same instant (Python tuple ordering, not incidental),
      so a window closing and another reopening at the exact same
      timestamp doesn't get double-counted; ported the identical tuple
      ordering rather than "simplifying" to separate start/end passes.
      One hand-built test caught a real bug in *the test itself*, not the
      port: using the bare raw name `"idle"` for IDLE segments on two
      different cores collided in the segment-reconstruction state
      machine (`open_seg` is keyed by raw task name, not per-core) and
      silently produced the wrong segments for that input — fixed by
      using distinct per-core IDLE names (`"idle0"`/`"idle1"`), matching
      how every real trace (including the golden fixture's own
      `"IDLE0[2]"`/`"IDLE1[3]"`) already has to name them for exactly
      this reason. Golden-verified against both fixture rows and the
      exact all-cores-idle window (19157ns starting at 1251221).
- [x] 185 unit tests total (143 `btf-core` + 37 `btf-analysis` + 5
      `btf-report`) + 2 integration tests, all passing; full CI gate still
      clean, still zero external dependencies anywhere in the workspace.
- [x] `timing::{ActivationLatencySummary, activation_latency_by_task}` —
      port of `_activation_latency_rows`'s whole-trace numeric core. Fits
      each qualifying periodic task to the same `anchor + k*T` grid V1
      uses (`T` is `period_by_task`'s already-ported median period), keeps
      zero-error samples exactly as `_sample_variability` does, and uses
      Python-compatible half-to-even rounding both when selecting the
      nearest grid point and when reporting mean/sigma. Classified
      `EvidenceQuality::Heuristic` because the ideal grid is inferred from
      observed dispatches, not an explicit release/deadline signal.
      Golden-verified against all 53 V1 rows and CS[10]'s complete numeric
      row (174 samples, min/avg/max 0/26/52, sigma 15, p50/p95/p99
      27/49/52).
- [x] `timing::{ReadyGapSummary, ready_gap_by_task}` plus the private
      `classify_offcpu_gaps` — ports `_classify_offcpu_gaps` and
      `_ready_gap_rows` whole-trace behavior. This required two narrow new
      immutable-`Trace` signal sets rather than retaining all raw events:
      task-channel `suspend Name` signals and mutex/semaphore/queue
      `take`/`recv` signals with their source cores. The classifier keeps
      V1's exact precedence (preempted → suspended → blocked → period wait
      → unknown), 50-native-unit STI window, 80%-IDLE threshold, and even
      its non-obvious `bisect_right(...)-1` core-segment scan start.
      Golden-verified all cause totals exactly (1425 preempted, 61 blocked,
      6 suspended, 16 period waits, 1254 unknown across 54 tasks), all 54
      ready-gap rows, and CS[10]'s exact summary including preempt percent.
- [x] 191 unit tests total (143 `btf-core` + 43 `btf-analysis` + 5
      `btf-report`) + 2 integration tests, all passing; full CI gate
      (`fmt --check`, clippy with warnings denied, workspace tests) clean.
- [x] `timing::{DeadlineBudgetAnalysis, deadline_budget_analysis}` — port
      of `_deadline_violations`'s whole-trace path and the final Timing
      metric. The Rust API accepts `cpu_budget_pct` and
      `task_deadlines_ns` explicitly rather than putting UI settings into
      `Trace`; deadline keys match in V1's merge-key/task-name/display-name
      order, configured nanoseconds convert to the trace's native unit,
      and IDLE/TICK remain excluded. Both result row types carry
      `EvidenceQuality::Configured`. Golden-verified with the real V1
      function at a 5% CPU budget and a 100,000ns CS[10] deadline: 67
      slice violations, 4 CPU violations, identical worst slice and top
      CPU percentage.
- [x] **Timing subsection complete:** all entries in TODO §8's Timing list
      now have Rust implementations and parity coverage. 193 unit tests
      total (143 `btf-core` + 45 `btf-analysis` + 5 `btf-report`) + 2
      integration tests; full CI gate clean.
- [x] **Scheduling/SMP started — first five metrics:**
      `scheduling::{core_utilization, task_cpu, task_core_matrix,
      core_utilization_over_time, migration_summary}`. Core and task CPU
      preserve V1's IDLE/TICK exclusions and native-unit/span percentages;
      task × core retains zero cells and first-slice evidence for every
      core; the time grid preserves V1's floating-width 4..32-bin geometry,
      integer truncation, and one-decimal half-even rounding; migration
      summary reuses `btf-core`'s already-verified migration index for
      total/rate/top-task/top-pair/median-dwell/ping-pong values. Every
      result carries `EvidenceQuality::Derived`. Golden-verified against
      the live V1 functions/cache, including the complete two-core util
      rows, all 57 task CPU/task-core rows, the default 16-bin grid's
      geometry and first bin, and the 610-migration compact summary.
      One test-authoring error was caught here: the first core's active
      time was initially reverse-derived from a rounded percentage as
      207043; querying V1's actual segment sum showed the correct value is
      207039 (the Rust result was already correct), so the literal—not the
      implementation—was fixed.
- [x] 199 unit tests total (143 `btf-core` + 51 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`Trace.lock_bounce_migration_ns`** (`parser::sync::build_lock_bounce_migration_set`)
      — a real `btf-core` `Trace` field addition (port of V1's own
      `BtfTrace.lock_bounce_migration_ns`, built the same way V1 does:
      cross-referencing every mutex's holds against
      `migrations_by_mk` for the holder task, keeping any migration
      timestamp that falls inside a hold whose `take_core`/`give_core`
      differ). Needed because **`core pairs`** (the next Scheduling/SMP
      metric) reads it directly, and 7 other V1 call sites do too — a
      genuinely shared derived fact, not a one-off local computation, so
      it went on `Trace` itself rather than being recomputed inline in
      `btf-analysis`. The golden fixture's own set is **empty** (its
      mutex holds never cross cores — already implied by 0
      `CORE_MIGRATION_WHILE_HELD` issues, ported earlier), so a
      hand-built positive-case test does the real verification: caught
      itself hitting the *exact* same same-tick-preempt-and-resume trap
      `parser::migrations`'s own tests flagged earlier in this project —
      first draft used the same tick for the preempt and the other
      core's resume, which collapsed to zero migrations; fixed by
      spacing them onto different ticks, matching the established
      workaround.
- [x] `scheduling::core_pair_rows` — port of `_core_pair_rows`: per
      `(from_core, to_core)` migration count, bounce count (via the new
      `lock_bounce_migration_ns`), and average gap. One acknowledged,
      real tie-break divergence: V1 sorts by count descending with ties
      resolved by Python dict insertion order (a stable sort over an
      insertion-ordered dict); this port ties on `(from_core, to_core)`
      ascending instead, since a `HashMap` has no insertion-order
      substitute — documented in the function's own doc comment, not
      silently different. Golden-verified against both fixture rows
      (306/0/805 and 304/0/345, summing to exactly 610 migrations) plus
      a hand-built bounce-counting test reusing the same lock-bounce
      scenario from the `Trace` field's own test.
- [x] 205 unit tests total (146 `btf-core` + 54 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`affinity`** — `format::affinity::parse_affinity_set_note` (port of
      `_AFFINITY_NOTE_RE`, resolving the same lazy-middle-group ambiguity
      as `format::priority` by trying every split point shortest-first),
      `parser::lifecycle::task_affinity_signals` (a new `Trace` field,
      `task_affinity_signals: Vec<(String, i64, i64)>` — same
      purpose-built-signal pattern as `task_resume_ready_signals`, not a
      general raw-event bag), and
      `scheduling::{TaskCoreAffinityRow, task_core_affinity}` (port of
      `_task_core_affinity_rows`, returning structured mask history /
      observed cores / violation cores rather than V1's pre-formatted
      display strings). `strip_ci_prefix` was promoted from a
      `format::priority`-private helper to a shared one in `format/mod.rs`
      on this second real use. One real, documented divergence: the
      allowed-cores bitmask check narrows V1's `0 <= idx < 4096` bound to
      `0..64`, reasoned equivalent (not a silent shortcut) because the
      mask itself is stored as `i64` and can never have a bit set past 63.
      Golden-verified against the live V1 function's exact three rows
      (`Aff[103]`/`Aff[104]`/`AffM[105]`, none with violations on this
      fixture); since the golden fixture has zero violations, a
      hand-built positive-case test (`task_core_affinity_flags_a_slice_
      that_violates_its_active_mask`) exercises the violation branch
      directly, per the lesson written into "How to resume" after
      `core_pair_rows`/`build_lock_bounce_migration_set`.
- [x] 213 unit tests total (151 `btf-core` + 57 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`preemption`** — `scheduling::{collect_preemption_events,
      PreemptionChainRow, preemption_chain_rows}`, port of V1's
      `_collect_preemption_events` (raw victim/preemptor/overlap events,
      via a `bisect_right`-equivalent `slice::partition_point` binary
      search over each core's already-sorted `Trace.core_segs`, no new
      `Trace` field needed — everything comes from `segments`/`core_segs`/
      `task_repr`, already exposed) and `_preemption_chain_rows`
      (aggregated per victim/preemptor pair: count, total, avg via
      `round_half_to_even`, max). As with `core_pair_rows`, kept raw
      native-time-unit fields (`total_tu`/`avg_tu`/`max_tu`) rather than
      V1's pre-formatted `_format_time` strings, and — matching
      `task_cpu`/`task_core_matrix`'s own precedent — returns every row
      uncapped rather than porting V1's `PREEMPTION_CHAIN_MAX_ROWS`
      truncation, since that's a display-layer concern. One clippy fix
      applied during this metric: `s.start <= gap_end - 1` flagged by
      `clippy::int_plus_one`, simplified to the equivalent `s.start <
      gap_end`. Golden-verified against the live V1 function's exact 202
      rows (1425 raw events summing to 142605 total time units across
      every row), including the top two rows by total time descending,
      plus a hand-built test exercising `×2` grouping of repeated
      preemptions by the same task (which — as expected, not a bug —
      also produces a reciprocal one-count row the other direction, since
      a task preempting twice must itself run twice and get preempted
      once in between).
- [x] 218 unit tests total (151 `btf-core` + 60 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`concurrency`** — `scheduling::{ConcurrencyRow,
      concurrent_core_active_rows}`, port of `_concurrent_core_active_rows`:
      a sweep-line histogram (open/close events per non-IDLE/non-TICK core
      segment, same technique `core_utilization_over_time` already uses)
      bucketed by *how many* cores were simultaneously active, not by time
      bin. Whole-trace scope only, no new `Trace` field. Golden-verified
      against the live V1 function's exact three rows (0/1/2 active cores,
      70225/130778/96343 native time units, summing to exactly
      `trace.time_max - trace.time_min`), plus a hand-built two-core
      overlap test pinning the sweep's level transitions and confirming a
      never-occurring level (0, in that test) is dropped rather than
      emitted as a zero-duration row.
- [x] 221 unit tests total (151 `btf-core` + 63 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`switch reason`** — `scheduling::{SwitchReasonRow,
      switch_reason_rows}`, port of `_switch_reason_rows`: per-task
      counts of why each off-CPU gap happened (preempted/blocked/
      suspended/period-wait/unknown) plus an involuntary-preemption rate
      per second. Reuses `timing::classify_offcpu_gaps` (and its
      `OffCpuGapKind`) rather than reclassifying gaps a second way —
      that function and its `OffCpuGap`/`OffCpuGapKind` types were
      promoted from `timing`-private to `pub(crate)` on this second real
      use, same "extract on the second recurrence" pattern as
      `strip_ci_prefix` in `btf-core`. No new `Trace` field. Rate
      conversion reuses the same native-unit-to-seconds multiplier
      (`ns`/`us`/`ms`) `migration_summary` already established.
      `EvidenceQuality::Heuristic`, matching `ready_gap_by_task` (the
      other `classify_offcpu_gaps` consumer) since the gap-cause
      classification itself is inferred, not read directly.
      Golden-verified against the live V1 function's exact 54 rows, whose
      preempted/blocked/suspended/period-wait/unknown column totals
      (1425/61/6/16/1254) match `timing`'s own already-verified
      `classify_offcpu_gaps` golden counts exactly — a real cross-check,
      not just an isolated new number — plus a hand-built test with a
      round 1-second span giving a clean `1.0`/s preempt rate.
- [x] 224 unit tests total (151 `btf-core` + 66 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`scheduling load over time`** — `scheduling::{SchedLoadBin,
      sched_load_over_time}`, port of `_sched_load_over_time_rows`.
      Investigated whether this needed the `ux_explore.py`
      `harvest_ux_events` engine the same way `preemption matrix` did
      (it takes an `events` parameter too) — confirmed empirically, not
      just by name, that it doesn't: V1's own grid function
      (`core_util_over_time(events, ...)`) only reads `kind == "exec"`
      events, which are a one-to-one projection of the same non-IDLE/TICK
      segments `core_utilization_over_time` (already ported) sweeps —
      checked on the golden fixture that both report the identical
      `lo`/`hi`/`bin_ns`/per-bin cells. So this metric is built directly
      on top of the already-ported grid rather than a second bin-geometry
      implementation, adding only what V1 computes on top of it: `ctx`
      (context-switch proxy — segment starts per bin, via
      `slice::partition_point`, ported faithfully including that it
      counts IDLE segment starts, since V1's own `core_segs` isn't
      IDLE-filtered here unlike `concurrent_core_active_rows`),
      `ctx_per_s` (same time-scale multiplier convention as
      `migration_summary`/`switch_reason_rows`), and `sigma_pct`/
      `lb_score` (ported `_core_util_stddev`/`_gini_coefficient` as new
      private helpers — `lb_score` stays `Option<f64>`, `None` when fewer
      than two cores have data or the bin was fully idle, matching V1's
      own `lb_score = None` default rather than a synthesized value).
      Golden-verified against the live V1 function's exact bin 0, bin 1,
      and last-bin (15) values (ctx/ctx_per_s/sigma_pct/lb_score/
      busiest_core/peak_pct all pinned), plus a hand-built single-core
      test confirming `lb_score` is `None` (not a fake 100) when there's
      only one core to compare.
- [x] 227 unit tests total (151 `btf-core` + 69 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`priority inheritance`** — `scheduling::{PriorityStatsRow,
      priority_stats_rows}`, port of `_priority_stats_rows` (whole-trace
      scope — V1's own `lo`/`hi` clipping degenerates to each episode's
      own `start_ns`/`stop_ns` exactly when both are `None`, so nothing
      is lost by skipping the clipping itself). Built entirely on data
      already exposed by `Trace` (`priority_episodes_by_mk`,
      `task_base_priority`, `has_priority_instrumentation`, all ported
      earlier in `btf-core::parser::priority` — this metric needed zero
      new `Trace` fields, just new aggregation over existing ones). Two
      new private helpers ported alongside it: `merge_intervals`
      (`_merge_intervals`) and `intervals_overlap_measure`
      (`_intervals_overlap_measure`), used by the new
      `priority_inversion_time` (`_priority_inversion_time`) to measure
      wall-clock time a "medium priority" task actually ran while the
      boosted holder itself did not. Field names keep
      `PriorityEpisode`'s own `_ns` suffix (native time units, not true
      nanoseconds) for consistency within that one data family, matching
      the naming `PriorityEpisode.start_ns`/`stop_ns` already carried
      over unchanged. Golden-verified against the live V1 function's
      exact 3 rows (Low[92] with genuine measured inversion, Med[93] and
      PS[78] with none), plus a hand-built inheritance-episode test
      (Holder inherits above a medium-priority Med task, Holder itself
      never runs) pinning a clean, fully-attributable inversion time.
- [x] 230 unit tests total (151 `btf-core` + 72 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Scheduling/SMP subsection complete** (11 of its 12 listed metrics
      — `preemption matrix` is deliberately skipped, see below): core
      utilization, task CPU, task × core, core utilization over time,
      migrations, core pairs, affinity, preemption, concurrency, switch
      reason, scheduling load over time, priority inheritance.
- [x] **`mutex/semaphore`** (Synchronization, §8) —
      `synchronization::{SyncObjectStatus, SyncObjectStatsRow,
      sync_object_stats_rows}`, the first metric in a brand-new
      `btf-analysis::synchronization` module. Port of
      `_sync_object_stats_rows` (whole-trace scope; V1's own `lo`/`hi`
      scoping and `kind_filter` are UI cursor-range/tab-filter concerns).
      Needed **zero new `Trace` fields** — `Trace.sync_objects`
      (`SyncObject`/`Hold`/`SyncIssue`, with `holds`/`issues`/`waiters`/
      `max_nest` already exposed) and `has_sync_object_instrumentation`
      were fully ported earlier in this project for `core_pair_rows`'s
      `lock_bounce_migration_ns` dependency — checked first, per the
      lesson from `priority inheritance`, rather than assuming a new
      field was needed. Ported `_SYNC_MIN_SAMPLE`/`_SYNC_HIGH_BOUNCE_PCT`
      thresholds and `_sync_object_status`'s promotion rule (a
      cross-core-bounce ratio ≥25% on ≥20 holds promotes an otherwise-"ok"
      object to "warning" even with zero recorded issues) as a real
      `SyncObjectStatus` enum, not string labels; reused
      `crate::percentile_index` (already public in `lib.rs`, built for
      `timing`) for the p95/p99 hold-duration fields instead of
      reimplementing nearest-rank percentile logic a second time.
      Golden-verified against the live V1 function's exact 22 rows
      (warning-before-ok ordering, including the fixture's own
      `queue:0x8001cf60` — a real *zero-issue, bounce-ratio-only*
      promotion case, 72 holds/43 bounces/59.7%), plus a hand-built
      queue-signal test for the same promotion path. That hand-built
      test's first draft used mutex take-then-give pairs and got 20
      spurious `CORE_MIGRATION_WHILE_HELD` issues (V1 only raises that
      issue for `kind == "mutex"`, confirmed by reading `parser.py`'s
      give-handling directly); its second draft used a queue but
      take-before-give pairing, which left the very first take and the
      very last give each unmatched (a real V1 behavior, checked against
      the live function before assuming it was a Rust bug) — a queue's
      real pairing is give-before-take (produce-then-consume), so the
      final version signals (gives) before it consumes (takes) in each
      cycle.
- [x] 233 unit tests total (151 `btf-core` + 75 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`waiter × owner`** — `synchronization::{MutexWaitRow,
      mutex_waiter_owner_rows}`, port of
      `waiter_owner_matrix(pair_mutex_waits(harvest_mutex_holds(trace)))`'s
      per-`(waiter, owner)`-pair aggregation (not its own top-N-task
      matrix reshaping, and not its `jump_ns`/`section` UI-navigation
      fields — same pattern as `preemption_chain_rows` vs. the deferred
      `preemption matrix`). Unlike `preemption matrix`, this one checked
      out fine: `harvest_mutex_holds` reads straight from
      `trace.sync_objects` (already fully ported), not from
      `harvest_ux_events` — confirmed by reading the function, not
      assumed from being in the same `ux_explore.py` file. Needed zero
      new `Trace` fields. `EvidenceQuality::Heuristic`, matching V1's own
      docstring: a hand-off is *inferred* from hold adjacency within
      `MUTEX_HANDOFF_SLACK_NS` (1,000,000 native units), not a directly
      measured "started waiting" event — no such event exists in the
      trace format. No established V1 sort order exists for the flat
      pair list (only the top-N task list inside the matrix shaping is
      sorted); this port's own choice (total wait time descending, then
      label ascending) is documented as such, not presented as a ported
      V1 behavior. Golden-verified against the live V1 functions' exact
      4 pairs (12 mutex holds → 10 waits → 4 aggregated pairs, summing to
      179770 wait units and 10 wait events). The hand-built handoff test
      needed two real fixes after checking against the live V1 function
      directly: a first draft placed the give exactly
      `POST_CREATE_GIVE_MAX_NS` (1000 units) after the mutex's creation,
      which V1 silently treats as the kernel's own post-create unlock
      (not a real give) and leaves the take permanently unmatched — moved
      the give further out to a genuine hand-off.
- [x] 236 unit tests total (151 `btf-core` + 78 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`mutex blocking`** — `synchronization::{MutexHandoffWait (private),
      mutex_handoff_waits (private), MutexBlockingRow,
      mutex_blocking_rows}`, port of
      `mutex_blocking_table(pair_mutex_waits(harvest_mutex_holds(trace)))`.
      Consumes the exact same underlying hand-off facts as `waiter ×
      owner`, just grouped by `(waiter, object)` instead of `(waiter,
      owner)` — extracted the shared hold-adjacency loop into a private
      `mutex_handoff_waits` helper both metrics now call, rather than
      duplicating it (this crate's usual "extract on the second use"
      rule). `owner_label` per row is whichever owner caused that
      `(waiter, object)` pair's *worst* (longest) wait, not every owner
      that ever held the object — ported faithfully from V1's own
      only-update-on-a-new-max logic. Golden-verified against the live
      V1 function's exact 4 rows (which, on this fixture, carry the same
      count/total/worst numbers as `waiter × owner`'s own 4 rows, since
      every `(waiter, object)` pair here happens to involve only one
      owner — not a coincidence to worry about, confirmed deliberately
      with a hand-built test where a single waiter is blocked by *two*
      different owners on the same object: `waiter × owner` splits that
      into two rows, `mutex_blocking_rows` correctly merges it into one).
- [x] 239 unit tests total (151 `btf-core` + 81 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`queue analysis`** — not a new function: V1's own Queue panel
      (`stats.py::_populate_queue`) is `_sync_object_stats_rows(...,
      kind_filter="queue")`, the *exact* function already ported for
      `mutex/semaphore`. `sync_object_stats_rows` returns every kind
      unfiltered per this crate's own "return every row, let the
      presentation layer filter" rule, so a UI consumer gets "queue
      analysis" for free by filtering `rows.iter().filter(|r| r.kind ==
      "queue")` — confirmed by reading `_populate_queue`'s source, not
      assumed from the TODO item's name alone.
- [x] **`queue backlog / semaphore level`** — a genuinely new metric, and
      the first Synchronization one needing a new `Trace` field:
      `parser::sync::queue_sem_level_signals` (new, in `btf-core`) builds
      `Trace.sync_level_signals: HashMap<String, Vec<(i64, i32)>>` —
      `(time, delta)` give/send/take/recv/create signals per queue/sem
      object (`+1`/`-1`/`0`-as-reset; `delete` excluded entirely), the
      first real materialization of the `sti_by_target`-shaped signal
      this project's "Not done" list flagged as deliberately deferred
      until something actually needed it. `synchronization::{
      QueueSemLevelRow, queue_sem_level_rows}` then replays that signal
      history with V1's own two-pass algorithm (`_sync_level_rows`: pass
      1 finds `max_level`/`starved`/`first_starve`, pass 2 uses the now-
      known `max_level` to find `time_at_max`/`peak_start`/`end_level`)
      — ported as two passes deliberately, not "optimized" into one, to
      keep the direct correspondence with V1's own two loops. One real
      tie-break subtlety ported faithfully rather than glossed over: V1's
      `evts.sort()` is a plain tuple sort, so two same-timestamp events
      (e.g. a `create`'s `delta=0` and a `take`'s `delta=-1`) order by
      delta ascending — confirmed this crate's `Vec<(i64, i32)>::sort()`
      does the same and pinned it directly in a hand-built test.
      Golden-verified against the live V1 function's exact 20 rows,
      including the busiest semaphore's real starvation count (4) and the
      lowest-priority queue's all-zero row (level activity limited to its
      own creation).
- [x] **Synchronization subsection complete** (all 5 metrics): mutex/
      semaphore, waiter × owner, mutex blocking, queue analysis (via
      `kind_filter` reuse), queue backlog/semaphore level.
- [x] 242 unit tests total (153 `btf-core` + 84 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`intervals`** — `application_events::{IntervalStatsRow,
      interval_stats_rows}`, the first metric in a brand-new
      `btf-analysis::application_events` module. Port of
      `_interval_stats_rows` (whole-trace scope; V1's own `lo`/`hi`
      scoping is a UI cursor-range concern). **Correction to this same
      file's previous "How to resume" note**: it claimed this needed a
      genuinely new `btf-core` parsing domain — wrong, caught before
      writing any new parser code. `interval_start`/`interval_stop`
      pairing (`format::sti::parse_interval_note`,
      `parser::sti::build_sti_derived`'s `IntervalInstance`/
      `interval_ids`/`instances_by_id`, all exposed on `Trace.sti`) was
      already fully ported and tested from earlier work on STI/tag
      post-processing — the previous note's claim came from not grepping
      `parser/sti.rs` before writing it. So this metric needed **zero**
      new `Trace` fields, just a new aggregation function over
      `Trace.sti.interval_ids`/`Trace.sti.instances_by_id`, the same
      shape as most other metrics since `core pairs`. Lesson for next
      time: grep the whole crate for the domain noun (`interval`, `tag`,
      …) before concluding a parsing domain doesn't exist yet — don't
      trust a prior "How to resume" note's own claim about what's missing
      without re-checking it.
      One real, faithfully-ported V1 quirk (not "fixed"): an interval's
      owning-task label lookup keys a `tid -> name` map by *plain-decimal*
      task id (from `format::task_name::parse_task_name`), but an
      interval's own recorded `task_id` is whatever token form its STI
      note used — so a hex `tid:0x…` token misses that lookup and falls
      back to a raw `"task {token}"` label instead of the real task name,
      exactly as V1 does. Golden-verified against the live V1 function's
      exact 12 rows (ids `0`..`11`, in `Trace.sti.interval_ids`'s own
      order — V1 itself never re-sorts these rows), plus hand-built tests
      for a single-instance zero-jitter case and both the resolved-owner
      and `"(mixed)"`-owner label paths.
- [x] 249 unit tests total (153 `btf-core` + 89 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`tags`** — `application_events::{TagStatsRow, tag_stats_rows}`,
      port of `_tag_stats_rows` (whole-trace scope). Needed one small new
      `btf-core` helper alongside the already-ported tag-channel
      infrastructure: `format::sti::tag_channel_label` (`"Tag"`/`"Tag N"`
      display names), added next to `is_tag_sti_channel`/`parse_tag_value`
      in the same file since it's the same tag-channel-name grammar,
      not a new domain. **Deliberately does not port** V1's per-channel
      value-*representation* override (`trace.tag_representations`,
      letting a user reinterpret the same raw uint32 bits as int32/
      float32/log2-uint32): that's a user-configured session preference
      with no default derivable from the trace file itself, so it's out
      of scope the same way `sti_by_target`/`marker_by_id` UI-navigation
      groupings are — confirmed on the golden fixture that the *default*
      representation ("uint32", already what `TagSample.value` holds)
      produces output identical to V1's own live function, so this
      doesn't change anything for a trace that hasn't had a
      representation override configured (every trace so far). Unlike
      `IntervalStatsRow`'s native-time-unit fields, kept as raw
      unrounded `f64` throughout (matching V1's own `avg = total / count`
      with no `int(round(...))` here). Golden-verified against the live
      V1 function's single real tag channel (`tag0_event`, 297 samples),
      plus a hand-built 3-sample test pinning min/avg/max/jitter/sigma/
      percentiles exactly.
- [x] 252 unit tests total (155 `btf-core` + 92 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **`lifecycle`** — the **last remaining metric in all of Phase 5**.
      `btf_core::parser::lifecycle::task_lifecycle_rows` (port of
      `_task_lifecycle_rows`) already existed and was already tested, but
      it took raw `events`/`segments`/`create_index`/`task_repr` as
      parameters, not `&Trace` — `Trace` deliberately doesn't retain raw
      events, so it couldn't be called after construction the way every
      other metric in this project is. Fixed by: (1) calling it once
      inside `Trace::from_text` (while `events` is still in scope) and
      caching the result as a new `Trace.task_lifecycle: Vec<TaskLifecycleRow>`
      field — the same reason `build_priority_data`/`build_sync_object_data`'s
      *results*, not just their raw inputs, are cached fields on `Trace`
      too; (2) a thin `application_events::{TaskLifecycleRow,
      task_lifecycle_rows}` wrapper in `btf-analysis` that adds
      `quality: EvidenceQuality::Measured` (directly-recorded
      timestamps/counts, no statistical inference) — `btf-core`'s own
      `TaskLifecycleRow` can't carry that field itself without a
      wrong-direction dependency (`EvidenceQuality` lives in
      `btf-analysis`, which depends on `btf-core`, not the other way).
      Golden-verified against the live V1 function's already-established
      59-row/54-delete/2-suspend/2-resume counts (cross-checked once
      already at the `btf-core` level; this pass only re-confirms the
      wrapper's wiring and its `Measured` quality), plus a hand-built
      create/suspend/resume/delete/run test.
- [x] 255 unit tests total (155 `btf-core` + 95 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Application Events subsection complete** (all 3 metrics):
      intervals, tags, lifecycle.
- [x] **All of Phase 5 (§8, `btf-analysis`) is now complete** except the
      one deliberately-skipped `preemption matrix` (see below): Timing (9
      metrics), Scheduling/SMP (11 of 12), Synchronization (all 5),
      Application Events (all 3) — 28 metrics ported and golden-verified
      across `timing`, `scheduling`, `synchronization`, and
      `application_events`. This closes out migration-order item **"6.
      Rust Statistics"** in the TODO's own Phase 29 (§32) checklist.

- [x] **Findings/Evidence — first batch**:
      `findings::{Severity, FindingCategory, EvidenceRef, Finding,
      LoadBalanceMetrics, load_balance_metrics, load_balance_finding,
      priority_inversion_finding, sync_bounce_finding,
      deadline_budget_finding}`, in a brand-new `btf-analysis::findings`
      module (V1's own "Analysis Findings" rule engine —
      `stats.py::{_finding, _build_workflow_analysis_findings,
      _load_balance_metrics}`, whose shared `enrich_findings_with_ids`/
      anomaly-append helpers actually live in `ai_investigation.py`,
      confirming findings are genuinely cross-cutting in V1 too, not a
      Statistics-report-only concern). Four of V1's ~10 rule groups
      ported — the ones needing zero data beyond what's already in
      `scheduling`/`synchronization`/`timing`: load balance (3 variants,
      via `core_utilization` + newly-shared `gini_coefficient`/
      `core_util_stddev`, promoted from `scheduling`-private to
      `crate`-shared on this second real use), priority inversion (via
      `priority_stats_rows`), sync bounces/issues (via
      `sync_object_stats_rows` + `Trace.sync_issues`), deadline/CPU
      budget breaches (via the already-ported
      `timing::deadline_budget_analysis`). Schema deliberately leaner
      than this module's own original stub sketch, documented as such
      rather than silently diverging: `rule_id: &'static str` does
      double duty as stable identity (V1's own `fid` strings are already
      stable/unique/human-readable for every rule in this batch, so
      there's no real "assign-and-dedupe" step to port — confirmed by
      reading `enrich_findings_with_ids` in `ai_investigation.py`), and
      `observation: String` absorbs V1's separate `impact`/`confidence`/
      `comparison_basis`/`evidence_text` (each informal free text in V1,
      not a structured type). Golden-verified against the live V1
      functions — and two of the golden test's own three predictions
      (load-balance zone, which sync branch fires) were **wrong on the
      first hand-derivation** and caught only by actually running the
      live V1 function before finalizing the test, not by re-deriving
      the Gini/threshold math by hand — plus hand-built tests for a
      clearly-uneven two-core case and an orphan-give-only sync case.
      **Deliberately not yet implemented**: the top-level
      `_build_workflow_analysis_findings`/`enrich_findings_with_ids`
      aggregator and its `NO_FINDINGS_UNDER_RULES` fallback — V1's own
      fallback condition is "no warning/error finding *and* no `top_cpu`
      finding fired," which can't be evaluated correctly until the
      `top_cpu` rule (see below) exists; building the aggregator now
      would either omit that exception incorrectly or need to be
      rewritten once `top_cpu` lands, so each rule is exposed as its own
      independent, fully-correct function for now instead.
- [x] 262 unit tests total (155 `btf-core` + 102 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Tick health / missed ticks** — a genuinely new metric, ported in
      two layers: `parser::sti::tick_sti_signals` (new, in `btf-core`) +
      two new `Trace` fields, `tick_sti_times: Vec<i64>`/
      `tick_sti_counts: Vec<Option<i64>>` (port of `_parse_btf`'s own
      `tick_sti_notes` scan — the doc comment at the top of `trace/mod.rs`
      already anticipated these two field names as "not yet built," so
      this closes that out); then `timing::{TickHealth, LargeTickGap,
      TickHealthReport, tick_health_report}` (port of
      `_tick_health_report`, placed in `timing` as the closest conceptual
      fit even though it was never one of the original Timing metrics —
      it exists because Findings and the CLI's `info` output both need
      it). `findings::tick_health_finding` then wraps it into the
      "Tick health"/"Estimated missed ticks" finding pair. Two real V1
      quirks found by reading closely and ported literally, not fixed:
      (1) V1's severity expression (`"warning" if health != "bad" else
      "error"`) can never actually produce `"error"`, since
      `_tick_health_report` never produces a `"bad"` health value — so
      this rule's severity is *always* `Warning`, even for `Critical`
      health. (2) The `"missed_ticks"` branch is mathematically
      unreachable: `missed_estimate` is only ever incremented in the same
      step a `large_gaps` entry is appended (and every appended gap has
      `missed >= 1`), so `missed_estimate > 0` implies `health != Good` —
      but that branch only runs when `health == Good`. Ported for a
      literal correspondence with V1's source anyway, documented as
      unreachable, and deliberately left untested (there's no real input
      that can reach it, unlike every other branch in this project that's
      merely untested-on-the-one-fixture rather than provably
      impossible). Golden-verified against the live V1 function's exact
      321-tick/996-avg-period/1051-max-gap/"good"-health/0.0200-CV
      result (no finding fires on this fixture — both branches are
      silent), plus a hand-built test with a deliberate 5000-unit gap and
      two same-tick "catch-up replay" rows (`xTaskResumeAll()`'s pended-
      tick replay) that must be excluded from the delta/CV computation.
- [x] 269 unit tests total (156 `btf-core` + 108 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Migration thrashing / hot core-pair traffic / migration burst
      anomaly** — a new per-task metric plus three finding rules.
      `scheduling::{TaskMigrationRow, task_migration_rows}` (port of
      `_migration_rows`, deliberately scoped to only the ~9 fields this
      batch's finding rules actually read — `_migration_rows`'s full
      15-field V1 row also carries UI-only fields (`cores_str`,
      `sti_near`, formatted rate/dwell/gap display strings) nothing in
      this crate needs yet; documented in the struct's own doc comment
      so a future "Core Migrations" UI table knows what's missing, not
      silently dropped). `rate_per_s` is `Option<f64>` rather than V1's
      own `-1.0` sentinel — every threshold check on it only ever compares
      with `>=` against a positive constant, so the two representations
      are behaviorally identical and the option type is clearer. Needed
      **zero** other new `Trace` fields — everything comes from
      `Trace.migrations_by_mk`/`Trace.segments`/`Trace.core_names`, all
      already exposed. Then `findings::{migration_thrash_finding,
      hot_core_pair_finding, migration_burst_anomaly_finding}`
      (`is_thrashing` factored out as a shared private predicate all
      three read, matching V1's own `hot`/`thrash`-dependency structure).
      **A second provably-unreachable V1 branch found by reading closely**
      (after tick health's own two): `migration_burst_anomaly`'s firing
      condition (`rate >= 10.0 && migration_count >= 10`) is a strict
      subset of `is_thrashing`'s own `rate >= 1.0 && migration_count >=
      10` disjunct, so every row that could trigger a burst finding is
      already excluded by being flagged as thrashing first — ported
      literally (not simplified away or dropped), documented as
      unreachable, and deliberately left untested for the same reason as
      the tick-health quirk. Golden-verified against the live V1
      functions' exact 43-row/610-total-migration `task_migration_rows`
      output and the real fixture's 16-task thrashing finding (with
      `hot_pairs`/`migration_burst_anomaly` both correctly silent on it —
      a real, not just reasoned, confirmation that the "unreachable"
      claim holds on real data too), plus hand-built tests for a
      high-rate frequent migrator (thrashing) and a fully cross-core-
      bounced 5-count pair (`hot_pairs`).
- [x] 284 unit tests total (156 `btf-core` + 123 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Findings — CPU/blocking/WCET batch.** Added the two remaining
      combined per-task row metrics to `timing::mod.rs` —
      `exec_slice_rows` (port of `_exec_slice_rows_export`, reusing the
      already-ported `execution_samples_ns`) and `blocking_rows` (port
      of `_blocking_time_rows_export`, reusing `blocking_samples_ns`) —
      plus a private `summarize_export_samples` helper (5%-trimmed mean,
      jitter, stddev, p50/p95) shared by both. Then added the four
      finding functions this unlocked to `findings/mod.rs`:
      `top_cpu_finding`, `exec_max_finding`, `blocking_candidates_finding`,
      `wcet_anomaly_finding` (the last recomputes an unrounded mean
      directly from `execution_samples_ns` rather than reusing
      `exec_slice_rows`'s rounded fields, matching V1's own separate
      computation). All four golden-verified against the live V1
      functions on the real fixture. This completes every Findings rule
      in V1's `_build_workflow_analysis_findings` list.
- [x] **Findings/Evidence — top-level aggregator.** Added
      `analysis_findings(trace, deadline_budget) -> Vec<Finding>`,
      calling all 12 rule functions in V1's own
      `_build_workflow_analysis_findings` order (load balance, top CPU,
      exec max, blocking, priority inversion, migration thrash, hot core
      pairs, deadline/CPU budget, tick health, sync bounce, migration
      burst anomaly) then applying the exact `NO_FINDINGS_UNDER_RULES`
      fallback (no Warning/Error finding *and* no `top_cpu` finding) —
      ported faithfully including the one real V1 quirk: `wcet_anomaly`
      is appended *after* the fallback decision already ran, matching
      V1's own two-function split (`_build_workflow_analysis_findings`
      vs. the caller's `_append_exec_anomaly_findings`), so a
      `wcet_anomaly` finding and the fallback finding can legally
      coexist. Golden-verified against a live run of V1's exact
      aggregation pipeline on the real fixture (8 findings, exact
      rule-id order); hand-built test for the fallback firing on an
      empty trace. This completes Findings/Evidence's first full pass —
      every rule from V1's `_build_workflow_analysis_findings` +
      `append_wcet_anomaly_finding` now exists and is wired together.
- [x] 286 unit tests total (156 `btf-core` + 125 `btf-analysis` + 5
      `btf-report`) + 2 integration tests; full CI gate clean.
- [x] **Rust CLI (item 8 in the TODO's own §32 migration-order
      checklist) — started.** Two pieces:
      1. `btf-report::json::JsonValue` + `to_pretty_string` — a small,
         zero-dependency JSON tree + serializer reproducing Python's own
         `json.dumps(payload, indent=2, sort_keys=True)` byte-for-byte:
         2-space indent, keys sorted at serialize time (so callers build
         payloads in whatever order reads best), `null`/`true`/`false`
         lowercase, floats always carrying a decimal point (`1.0`, not
         Rust's own bare `1`), and non-ASCII characters escaped as
         `\uXXXX` (`ensure_ascii=True`, `json.dumps`'s default, which V1
         never overrides) including surrogate pairs above the BMP. This
         is genuinely reusable infrastructure, not `info`-specific — the
         TODO's own "Potential V2 commands" list (`stats --json`,
         `findings --json`) will use the same type.
      2. `desktop::commands::run_info` gained `--json` (full parity with
         `_trace_info_payload`'s field names/shapes except: `meta` is
         omitted — this crate's `Trace` doesn't expose the raw `#key
         value` header pairs on a path this command reaches without a
         new field just for this one command; `scope` is always `null`;
         and `tick_health` omits V1's own `tick_deltas` list, the same
         omission `btf_analysis::timing::TickHealthReport` itself
         already makes) and a TICK health line in the text output
         (`tick_health_report` already existed — see the Findings/CPU
         batch above — this was purely wiring). Golden-verified: both
         the text output and the `--json` output are byte-identical to a
         live `builds/btf_viewer.py info` / `info --json` run on the real
         fixture (field-for-field, modulo an expected ~1e-16 float-noise
         difference in `tick_cv`'s last decimal digit — the two
         implementations sum the same deltas in a different order).
         `--lo`/`--hi` are refused with a clear error rather than
         silently producing whole-trace output under a flag that looks
         like it should scope it — range scoping needs the same
         "Canonical Scope and Filters" type `findings` also defers (see
         above), not a one-off `info`-only hack.
- [x] 290 unit tests total (156 `btf-core` + 125 `btf-analysis` + 9
      `btf-report` + 4 `btfviewer` bin) + 2 integration tests; full CI
      gate clean.
- [x] **Rust CLI — `migrations` (CSV).** `btfviewer migrations
      <trace> [-o PATH]`, port of `_cli_migrations_run` /
      `_build_migrations_csv`: stdout by default, or a UTF-8-BOM file
      (V1's `utf-8-sig`) plus the path echoed on stdout. `--lo`/`--hi`
      refused, same as `info`. Needed three things:
      1. `scheduling::TaskMigrationRow` gained every remaining numeric
         field of V1's 15-field `_migration_rows` tuple — `tick_count`
         (`_tick_count_for_task`), `sti_near_count`
         (`_migration_sti_near_count`, `MIGRATION_STI_WINDOW = 500`,
         keyed on `Migration::ns` = the *previous* slice's end),
         `avg_gap_after_tu` / `avg_gap_other_tu` (`int(mean)` of positive
         post-migration / any-consecutive-slice gaps, `None` = V1's
         `"-"`). Only `cores_str` is still omitted. Display strings are
         built by the consumer, not stored in the row.
      2. Two latent parity fixes in the same function, neither visible on
         the golden fixture: dwell samples now drop zero-length slices
         (V1's `_core_dwell_samples` keeps only `dur > 0`), and primary
         core ties now resolve by first-seen core (Python's
         `max(dict, key=...)` over insertion order) rather than
         `core_names` order.
      3. `btf-report::csv::migrations_csv` (rate label from
         `_format_migration_rate`, `format_time_web` for dwell/gaps, every
         cell through the already-ported `compare_csv_cell`).
      Golden-verified **byte-for-byte**: `tests/expected/smp_basic/
      migrations.csv` is a live V1 run, and the Rust output matches it
      on stdout, via `.btf.gz`, and in `-o` file mode (BOM included).
      V1 itself was run via the new `tests/qtstub.py` — see
      `tests/README.md` (PySide6 isn't installed on this machine).
- [x] 305 unit tests total (156 `btf-core` + 126 `btf-analysis` + 17
      `btf-report` + 6 `btfviewer` bin) + 2 integration tests; full CI
      gate clean.
- [x] **Findings text parity fix + `findings` CLI (V2 addition).**
      Comparing full finding *text* against V1's `report --format json`
      `findings[]` (previously only rule-id order was golden-checked)
      exposed three real divergences, now fixed:
      1. `Finding::observation` had absorbed V1's separate `impact`/
         `confidence`/`comparison_basis` strings. They are now their own
         fields (plus `inspect`), and `observation` is exactly V1's `text`.
      2. `exec_max`/`blocking` printed raw native units (`Max 1406`)
         instead of `_format_time` (`Max 1.406 ms`); `exec_max` also now
         sorts by the *formatted* label parsed back to ns
         (`time_label_sort_key`, port of `_time_label_sort_key`), as V1
         does.
      3. `thrashing` printed `Rate=…/s` without the `· …/tick` half and a
         unitless dwell. It now uses `TaskMigrationRow::rate_label()` /
         `dwell_label()` (moved out of `btf-report::csv` so the CSV and the
         finding share one implementation). `hot_pairs` also regained its
         `AvgGap=` part, which had been dropped for the same "no
         formatter at this layer" reason.
      To allow that, the time formatters moved from `btf-report::time` to
      `btf-core::format::time` (`btf-report::time` now re-exports them).
      New `btfviewer findings <trace> [--json]`: text output ports
      `_format_analysis_findings_text`; `--json` is
      `{schema: "btfviewer-findings/1", trace_file, scope, findings[]}`
      where each entry is V1's five report keys (`id`, `rule_id`,
      `severity`, `title`, `text`) plus `impact`, `inspect`, `confidence`,
      `comparison_basis`, `category`, `quality`, `limitations`.
      Golden-verified: the five V1 keys of all 8 findings match
      `tests/expected/smp_basic/findings.json` (extracted from
      `report_snapshot.json`) byte-for-byte.
- [x] 307 unit tests total (164 `btf-core` + 126 `btf-analysis` + 10
      `btf-report` + 7 `btfviewer` bin) + 2 integration tests; full CI
      gate clean.
- [x] **`report --format json` (`btf-viewer-stats/2`) — full golden
      parity.** `btfviewer report <trace> -o PATH [--format json]` (port of
      `_cli_report_run` + `write_statistics_json_report`, whole-trace, no
      anonymizer). The Rust payload is **byte-identical** to
      `tests/expected/smp_basic/report_snapshot.json` (given the same
      normalised `generated`/`generator` values). Getting there needed:
      - `findings::investigation` — port of `investigation_findings.py`:
        `RULE_CATALOG`, normalisation, `parse_measured_values` (V1's
        `_MEASURE_RE` hand-ported, since the workspace has no dependencies),
        Core-entity extraction, `_rank_score`, and export. Dedupe is
        deliberately not ported: `analysis_findings` emits each rule id at
        most once, so it can never merge anything.
        `Finding` gained `measured_values` (structured, only for
        `load_imbalance`/`tick_health`, as in V1).
      - `TaskMigrationRow::cores_str`. V1's `migrations_top[].dwell` key
        actually carries the joined core list (tuple index 4); this quirk
        is reproduced for schema compatibility.
      - `task_cpu` ties now keep first-appearance order (V1 stable-sorts
        its dict) instead of breaking ties by merge key.
      - **`btf_core::numeric::py_sum` / `PySum`**: CPython 3.12+ `sum()`
        over floats is Neumaier-compensated, not a left fold, and V1's
        build needs Python >= 3.12. All 11 `.sum::<f64>()` sites in
        `btf-analysis` now use `.py_sum()`. This closed the long-standing
        last-digit `tick_cv` mismatch.
      - `html`/`csv`/`both`/`all` formats are refused with a clear error,
        so a partial report is never written.
- [x] **`info --json` — now byte-identical** to both `trace_model.json`
      goldens (plain and gzipped). `meta` was added (from
      `Trace.meta.fields`), `tick_health.tick_deltas` was added
      (`TickHealthReport::tick_deltas`), and `file` is now absolute like
      V1's.
- [x] 318 unit tests total (165 `btf-core` + 130 `btf-analysis` + 11
      `btf-report` + 10 `btfviewer` bin) + 2 integration tests; full CI
      gate clean.
- [x] **`slice` and `perfetto` CLI — both byte-identical to V1.**
      - `slice <trace> --lo T --hi T -o PATH`: `btf_core::format::slice::
        filter_btf_text_to_range` (port of `_filter_btf_lines`, including
        Python universal-newline splitting). `.gz` output is written with
        `gzip::compress_stored` (valid gzip using stored deflate blocks,
        since there is no compressor; `gunzip` and this crate both read
        it). V1's `reconstruct_btf_slice` fallback is unreachable from the
        CLI (the output always has a `#sliced` line), so it is not ported.
      - `perfetto <trace> -o PATH [--lo T --hi T]`: `btf_report::perfetto`
        (port of `perfetto_export.py`, all six track groups: cores, tasks,
        STI + TICK, intervals, tag counters, sync holds). Its `--lo/--hi`
        is the exporter's own `[lo, hi)` clip window, so it is supported
        rather than refused.
      - New shared pieces: `Trace::sti_events` (V1's file-order
        `sti_events`), `SyncObject::order` (V1's dict insertion order),
        `Metadata::order`/`ordered()` (file order of `#key` lines),
        `JsonValue::to_compact_string` (insertion order,
        `ensure_ascii=False`), and `json::py_float_repr` (Python float
        `repr`, including `1e-05`/`1e+16` exponent forms), which the
        sorted pretty writer now uses too.
      Goldens: `tests/expected/smp_basic/slice_1100000_1150000.btf` and
      `perfetto_1100000_1150000.json` (live V1 runs).
- [x] 324 unit tests total (167 `btf-core` + 130 `btf-analysis` + 13
      `btf-report` + 12 `btfviewer` bin) + 2 integration tests; full CI
      gate clean.
- [x] **Two more golden fixtures + a determinism bug fix.**
      - `tests/traces/basic_single_core.btf` (from
        `tracedata/example.btf.gz`: 1 core, 0 migrations, priority/sync/
        interval instrumentation) and `tests/traces/tick_health.btf.gz`
        (`tracedata/example-4cores.btf.gz`: 4 cores, 4282 migrations,
        **tickless**, WARNING tick health, so the tick-health finding
        fires). Neither was assumed from its name; both were checked with
        `info` first.
      - `tests/gen_goldens.sh <name> <trace>` regenerates a fixture's full
        golden set from live V1 (`trace_model.json`, `migrations.csv`,
        `report_snapshot.json`, `findings.json`,
        `investigation_findings.json`, `perfetto.json.gz`).
      - `every_fixture_matches_its_v1_goldens` (desktop bin tests) checks
        `info --json`, `migrations`, `report --format json`, and `perfetto`
        byte-for-byte on all three fixtures. **Everything matched on the
        first run except one real bug:** `reconstruct_segments` flushed
        still-open segments at end of trace in `HashMap` order, so segment
        order (and every output listing segments) was **nondeterministic**.
        V1 flushes its insertion-ordered `open_seg` dict (re-opened tasks
        move to the end); the Rust side now stamps each open segment with an
        insertion sequence number. A unit test pins the order.
- [x] **Wide V1 parity sweep over every `tracedata/*.btf.gz`** (8, 16 and
      128 cores, 50k, stress-128; ad hoc, not stored as goldens since the
      outputs are multi-MB). Now **byte-identical on `info --json`,
      `migrations`, `report --format json`, and `perfetto` for all seven**,
      after fixing what the sweep found:
      - `gini_coefficient` and tag stats still summed floats with
        `let total: f64 = ….sum()` (a form the earlier `.sum::<f64>()`
        replacement missed). Both now use `py_sum`, which fixes last-digit
        `load_balance_score` drift on 16/128-core traces.
      - **`_is_migrated_task` was ported wrong.** It falls back to "ran on
        2+ cores" when the trace has no migrations at all (stress-128: only
        IDLE tasks move, and IDLE groups never produce `Migration`s). V1
        reported 128 migrated tasks there and Rust reported 0. New
        `Trace::migrated_task_keys()` ports the predicate over
        `trace.tasks`; `task_migration_rows`, `info`, and the report summary
        use it. Fallback rows have no rate (V1's `-1`), and row order is now
        stable over task order instead of breaking ties by merge key.
      - CLI `file` paths now fold `..` like `os.path.abspath`.
- [x] **Container support: ZIP and bzip2** (TODO §6), both dependency-free
      and both **byte-identical to V1** on every command
      (`tracedata/tickless-8cores.zip`, both by default member and via
      `archive.zip::member.btf`; a 1.7 MB level-9 bzip2 of the 16-core
      trace):
      - `format::zip`: central-directory reader (stored and deflate
        members), V1's member rules (`_list_zip_btf_members`,
        `_pick_zip_btf_member`, `_zip_no_btf_message`,
        `_split_zip_member_path`). **New hardening V1 lacks** (TODO §6/§26):
        entry cap (10,000), per-member output cap (4 GiB) enforced *during*
        inflation, CRC and size checks, absolute/`..` member names never
        selected, ZIP64 and encryption refused with clear errors.
        `inflate::inflate_limited` adds the output cap.
      - `format::bzip2`: full decoder (Huffman/selectors, RUNA/RUNB, MTF,
        inverse BWT, final RLE, block and stream CRCs, concatenated
        streams, output cap). The deprecated randomised-block mode is
        refused. A deterministic corruption test confirms it errors rather
        than panics.
      - `load_source` now handles plain, gzip, bzip2, ZIP, and
        `::member`; `slice` accepts `::member` paths like V1 does.
        Embedded `.btfw` workspaces are trace sources too, including a
        compressed `trace/*` member; reference-only workspaces fail with a
        specific external-trace message instead of a generic ZIP error.
      - New fixtures: `tests/traces/compressed_trace.btf.bz2` (5 blocks at
        level 1) and `tests/traces/archive_trace.btf.zip` (top-level and
        nested `.btf` members plus a non-trace file).
- [x] **Slint timeline prototype (TODO §12/§13) — performance gate PASSED.**
      After the user's go-ahead (2026-09-29), with Slint 1.18.1 (MSRV 1.92
      for `desktop` only; core crates stay on 1.75) and `rfd` 0.17 for the
      native Open dialog.
      - `btf_core::index`: `RowSpans` (sorted spans plus prefix-max ends;
        visible range = two binary searches, correct even with overlapping
        spans; `span_at` for hit-testing) and `TimelineIndex` (Task and Core
        views, color id = position in `trace.tasks`). Raw and LOD ranges are
        distinct private-field newtypes (`RawRange` / `LodRange`), so they
        can't be mixed (the TODO §7 requirement).
      - `btf_core::lod`: greedy merge levels (×4 widths, a level is kept
        only if it has ≤¾ of the previous level's groups, so stored groups
        are ≤ 4× the spans even for sparse rows); each group keeps busy time
        and a dominant color; `pick(units_per_px)` returns the coarsest
        level ≤ 2 px wide.
      - `desktop::timeline::Renderer`: CPU rasterizer into one RGBA buffer
        (a single Slint `Image`, no element per segment); per-pixel coverage
        keeps sub-pixel slices visible; row lines are composited once and
        copied; scratch buffers are reused, so steady frames allocate only
        the output image.
      - **Gate** (`btfviewer bench-timeline`, release, 1920×1080, synthetic
        500 tasks / 64 cores, worst frame over fit, rapid zoom to 10⁻⁶ of
        the span and back, and random pans + vertical scroll):
        100k segments 3.95 ms, 1M 5.57 ms, **10M 6.93 ms** (budget 16.7 ms).
        Index + LOD build for 10M is 0.95 s at ~1.2 GB RSS (synthetic path,
        both views). Before compositing whole rows once, the same run took
        up to 39 ms; that bottleneck was per-pixel color conversion, not
        span work.
      - **Software fallback** verified: `SLINT_BACKEND=winit-software`
        renders the same window (0.4 ms frames on the 4-core trace).
      - GUI (`ui/main.slint` + `ui/timeline.slint`, `src/app.rs`): toolbar
        (Open…, Fit, zoom ±, Core view, Dark), frozen row labels (visible
        rows only), ruler on round offsets from the trace start with the
        renderer's grid drawn from the *same* tick list, status bar (hover
        time/row/task/slice, rows, span, slices-or-LOD-groups drawn, frame
        ms), loading overlay with parse + index on a worker thread, HiDPI
        (buffer rendered at physical px). V1 gestures: wheel scrolls rows,
        Shift+wheel/horizontal swipe pans, Ctrl/Cmd+wheel zooms at the
        pointer, click places/removes a cursor (Shift snaps to a slice
        edge), cursor range shading plus Δ readout; keys `F`, `+`/`-`, `C`,
        `Shift+C`, `D`, `Ctrl+R`, arrows. Deviation: left-drag on the canvas
        pans (V1 pans by dragging the ruler).
        `btfviewer` / `btfviewer <trace>` opens the GUI; CLI subcommands
        never create a window.
      - `snapshot <trace> -o x.png --view timeline [--view-mode task|core]
        [--lo --hi --width --height --theme]` renders the same pixels
        headlessly (V1's `snapshot` interface, timeline view only; PNG via
        the new dependency-free `btf_report::png`).
      - Dev/CI hook: `BTFVIEWER_SNAPSHOT=x.png` (+ `_HOVER=x,y`, `_CORE=1`)
        makes the GUI capture its **own** window via `take_snapshot` after
        loading, then quit. That is how the GUI was checked this session
        without screen-capturing anything else. It also exposed and fixed a
        real bug: input that arrives between a resize and the next frame
        used stale canvas geometry (`sync_geometry` now runs before every
        input).

- [x] **Timeline: STI rows, migration markers, CPU-load strip** (TODO
      §13; built at the end of the previous session, recorded here after
      re-verifying it builds, passes, and renders).
      - `btf_core::index::Instants` (sorted times + text; `count_in`,
        `nearest`, `next_at_or_after`, all O(log n)). Task rows carry their
        migrations as markers (`migration Core_0 → Core_1`); one
        `InstantRow` per STI channel in V1's channel order, colored from the
        shared id table.
      - The renderer walks visible instants when there are fewer than the
        pixel width, otherwise counts per pixel by binary search, so a dense
        channel costs O(width · log n). A pixel with 2+ events is opaque.
      - Pinned CPU-load strip above the rows: non-IDLE/TICK coverage summed
        over core rows ÷ core count, as an area chart. It is cached on
        (window, width, grid, theme, index), so hover and vertical scroll
        don't redraw it. `I` toggles STI rows (V1 key). Hover names the
        event or marker under the pointer.
- [x] **Timeline: tag waveforms** (TODO §13 "STI rows and tag waveform";
      V1's expanded STI row, `_BatchStiWaveformItem`).
      - `btf_core::format::tag`: port of `_TAG_REPRESENTATIONS`,
        `_tag_preferences` (format/scale/includeZero; alias not modelled —
        session state), `_interpret_tag_value` (uint32 / int32 / float32,
        non-finite float32 dropped), `_tag_transform` (log₂ incl. the
        float32 subnormal-floor variant), `_tag_axis_bounds`, and
        `_format_tag_value` (`1,234` / Python `{:g}`, checked against
        CPython output, including float32 max as a 39-digit integer).
      - `btf_core::index::{TagSeries, TagChart}`: each tag channel's
        `InstantRow` carries its 32-bit words (V1 reads `ev.note or
        ev.event`). A `TagChart` (series read with one `TagPrefs`) is built
        on expand or format change, O(n) then, never per frame. It holds a
        min/max pyramid, so a pixel column's value envelope is one
        O(log n) query. The envelope is exact for both of V1's line
        styles (`Linear`, V1's default, and `Step`); no line before the
        first or after the last sample, as in V1.
      - Rows now have heights: `timeline::Rows` keeps prefix offsets in row
        units, and an expanded tag row is 4 units (V1: 80 px vs 20 px
        rows). `row_at`/`row_y`/`clamp_scroll` go through it.
      - GUI: tag labels show V1's ▶/▼; clicking toggles the waveform.
        Expanded rows show the axis bounds and two pills: format (UInt32 →
        Int32 → Float32) and scale (linear ↔ log₂). V1 draws bounds and
        format inside the chart. Here they sit in the frozen label column
        because the renderer has no text. Prefs persist per channel while
        collapsed. Hover shows the nearest sample's value (`= 12,345
        (UInt32)`). Snapshot hooks gained `BTFVIEWER_SNAPSHOT_EXPAND=1`
        and `BTFVIEWER_SNAPSHOT_SCROLL=px`; checked on `smp_basic`
        (`tag0_event`, 8,320 … 38,656).
      - Not ported yet: `includeZero` toggle and the step/linear switch in
        the UI (both exist in the model), `alias`, the waveform-height
        setting, and the vertical-orientation waveform column.
      - Gate still passes (`bench-timeline`, worst frame 13.0 ms vs the
        16.7 ms budget). That run was in macOS Low Power Mode
        (`pmset lowpowermode 1`); the previous session's 6.93 ms was
        presumably not. The frame path without waveforms only gained
        O(rows) work, but no same-conditions A/B was done.
- [x] 364 unit tests total (195 `btf-core` + 130 `btf-analysis` + 14
      `btf-report` + 25 `btfviewer` bin) + 2 integration tests; fmt +
      clippy clean.

- [x] **Timeline interaction: V1 pointer and keyboard rules** (TODO §13
      cursors/cursor drag, task highlight, zoom, range measurement).
      - `desktop/src/state.rs` (was an empty stub) now owns the view state
        and a pointer-gesture state machine without Slint UI objects. Slint
        forwards raw down/move/up/double-click (`ui/timeline.slint`), so
        each rule is unit-tested headlessly (7 tests over a real parsed
        trace). Ordering checked in Slint 1.18.1's `TouchArea` source:
        `double-clicked` fires on the second release, before its Up event.
      - Rules, each from V1's `view.py`: a press within 8 px of a cursor
        drags it (Shift snaps), and a press on it without movement removes
        it. A click on a slice lock-highlights it: other tasks dimmed to
        alpha 45/255 (`_dim_brush_if_follow`), the slice outlined, and its
        task, start and length in the toolbar; clicking it again releases
        it. A click on empty space places a cursor. Shift snaps to the
        nearest slice start or end within 8 px (`_snap_to_boundary`; it
        was "nearest edge of the slice under the pointer").
        Ctrl/Cmd+drag measures (band + `Measure Δ`, hidden on release).
        Middle-drag zooms to the band. Double-click on a slice zooms to it
        with V1's 10% margin, and again on the same slice restores the
        saved view. The double-click's first cursor is rolled back
        (`_dbl_click_undo_ns`). Ruler: click toggles a cursor, drag pans,
        double-click fits.
      - Keys: arrows step 20% of the view (V1; was 12.5% / 3 rows),
        Shift+←/→ centers the previous/next slice start beyond the view
        edge (`bisect` over all starts), Ctrl+Home/End, Ctrl+0 fit.
        Navigation keeps the window inside the trace, like V1's clamped
        scroll area. Esc clears the lock highlight (a V2 addition; V1's
        Esc exits Focus Mode, which doesn't exist here yet).
      - `btf_core::index::Boundaries` (sorted unique starts, and
        starts ∪ ends) backs Shift-snap and Shift+arrows. It is built on the
        load worker.
      - Checked in the real GUI with a new `BTFVIEWER_SNAPSHOT_CLICK=x,y[,double]`
        hook: lock highlight on `basic_single_core`'s `Low[63]`, and a
        double-click zoom to exactly 128 µs (108 µs slice + 2 × 10%).
      - Left-drag on the canvas pans, which *is* V1 behavior
        (`ScrollHandDrag` over the 6 px drag threshold). The prototype entry
        above wrongly called it a deviation. Not ported yet: Tab/Shift+Tab
        task cycling
        (`_cycle_highlighted_task`), undo/redo of cursor changes, and
        Shift+right-click clear are not ported.
- [x] 373 unit tests total (196 `btf-core` + 130 `btf-analysis` + 14
      `btf-report` + 33 `btfviewer` bin) + 2 integration tests; fmt +
      clippy clean.

- [x] **Timeline: bookmarks, annotations, undo/redo** (TODO §13
      "marks"; V1 `mainwindow.py` `_add_bookmark_at_center` /
      `_add_annotation_at_center` / `_toggle_mark_near_ns` /
      `_push_undo_snapshot`, `scene.py` `_draw_marks`).
      - `B`/Ctrl+B bookmark, `A`/Ctrl+Shift+B annotation, at the hover
        time, else the first cursor, else the view center. Pressing again
        within 8 px removes the mark. Shift+B / Shift+A clear by kind.
        Marks are clamped to the trace span, as V1 does for annotations.
      - Drawn like V1: full-height line (bookmark solid #FFD700,
        annotation dashed #FF8C00) under the cursors, a triangle/diamond
        flag at the ruler's bottom edge, and the label (24 chars + "…") on
        four staggered lines at the top of the canvas. Hover names the mark.
        An empty bookmark label reads "Bookmark @ +t", relative to the trace
        start like every V2 time label (V1 stores an absolute-time label).
      - A press within 6 px of a mark (and not on a cursor) drags it, as V1's
        `_mark_drag_threshold`.
      - One 50-deep undo stack over cursors + marks (Ctrl+Z; Ctrl+Y and
        Ctrl+Shift+Z redo; a new change clears redo). A snapshot is taken on
        every placement/removal/clear and on grabbing a cursor or mark (V1
        `pre_change`). A grab that never moves drops its snapshot, and the
        double-click rollback leaves no step behind. Writing that test caught
        a real bug: the double-click's second press grabs the cursor the
        first click just placed, so the rollback popped the wrong snapshot.
      - Ctrl+letter also works when the platform reports it as a control
        character (`\u{1a}` for Ctrl+Z; the earlier Ctrl+R special case is
        now this general rule).
      - Checked in the GUI via a new `BTFVIEWER_SNAPSHOT_KEYS=b,a` hook.
      - Not ported: editing annotation notes / bookmark labels (V1 does it
        in the Marks panel, which doesn't exist yet), the Marks list itself,
        mark export, and the right-click "add bookmark here" menu.
- [x] 386 unit tests total (199 `btf-core` + 134 `btf-analysis` + 14
      `btf-report` + 39 `btfviewer` bin) + 2 integration tests; fmt +
      clippy clean.

- [x] **Timeline: interval rows, Tab task cycling, Find** (TODO §13).
      - *Interval rows* (V1 `_add_interval_horizontal_rows`):
        `TimelineIndex::interval_rows` — one lane per interval id in V1's
        order, nested instances culled once in time space
        (`cull_nested`, port of `_interval_instances_cull_nested`), V1's
        10-color palette by `abs(int(id)) % 10` (`interval_color`), a color
        swatch in the label, and start/stop ticks (darker(155) solid /
        lighter(118) for stops). They show and hide with the STI rows (`I`).
        Interval bars never lock-highlight. GUI-checked on `smp_basic`.
      - *Tab / Shift+Tab* (`_cycle_highlighted_task`,
        `_pick_next_task_by_time`): `SegmentNav` (all slices except TICK,
        all cores and per core) + `pick`, with V1's first-stop rule (anchor
        on the earliest cursor/mark in view, else the view start), skipping
        the current task, wrapping once, per-core in Core View, centering the
        slice when it isn't fully in view and scrolling its row into view.
      - *Find* (V1 `mvvm/find_logic.py`): `btf_analysis::find` — all eight
        modes (contains, exact, regex, migrations, STI, intervals,
        lifecycle, pointers), the mode help texts, regex length cap (200),
        sorted unique hit times. Regex is a caller-supplied matcher so
        `btf-analysis` stays dependency-free; `desktop` adds `regex`
        (already in the lock file through Slint) and compiles it
        case-insensitively. Differences from V1: Python `re` vs Rust
        `regex` syntax (no lookaround/backrefs; those report "Regex error"),
        and tag-channel *aliases* are not searched (aliases are not modelled).
      - Find UI: field + mode combo + ◀/▶ + "N / M" counter in the toolbar;
        Enter and F3 step forward, Shift+F3 back, Ctrl+F focuses the field.
        Hits are green ticks along the top of the canvas; the current hit is
        a full-height line and is centered. The first jump seeds from the view
        center (V1). `Document` now keeps `Arc<Trace>` for Find (memory cost:
        the parsed trace stays resident next to the index).
      - Bug found by GUI-checking: centering on a hit with the whole trace
        in view slid the window past the trace start (`keep_in_trace` skipped
        clamping when the span *equaled* the trace span). Fixed and tested.
      - Annotation notes are searched, but there is no UI to edit notes yet.

- [x] **`report --format html`** (TODO §21, a P0 item): standalone HTML.
      - `btf_report::html::stats_report_html(&JsonValue)` renders the same
        `btf-viewer-stats/2` payload the JSON report writes (so the two
        can't disagree, and every number is one already golden-checked
        against V1). One file, inline CSS, **no script, font, image or
        network reference** (asserted by tests: no `<script`, `http(s)://`,
        `@import`, `url(`); light/dark follows the system; prints cleanly.
        Contents per TODO §21: version, trace name, scope, span, time scale,
        schema version, generated time, KPI cards, findings with severity,
        core utilisation and top-CPU bars, execution / off-CPU / migration /
        sync-object tables, investigation findings (category, observation,
        measured values, limitations) and V1's own "measured vs
        estimated/heuristic" limitations sentence. Names from the trace are
        HTML-escaped (a trace named `<script>…` cannot inject).
      - CLI: `report <trace> -o PATH [--format html|json]`; the format is
        inferred from the extension like V1 (`.html`/`.htm` → html, `.json`
        → json, `.csv` → csv, otherwise html) and the extension is appended
        when missing. `csv`, `both` and `all` are still refused with an
        explicit message (they need the Statistics CSV writer).
      - Deliberately **not** a copy of V1's HTML layout (V1: ~2,800 lines
        of Python generating SVG charts through a Qt app; the TODO asks for
        the contents, not the layout). Not included yet: charts/plots,
        Trace Compare and AI sections, and the `--lo/--hi` scope. The
        version line shows the workspace version (`BTFViewer 0.9.0` since
        2026-10-02).

- [x] **Statistics UI: generic section model + panel** (TODO §9, §15).
      - `btf_analysis::sections`: `StatsSection { id, group, title, help,
        quality, columns, rows }`, `Cell { text, sort }`, `Row { cells,
        target }`, `Group` (Overview / Timing / Scheduling / Sync / Detail;
        Triage stays in `findings`). 12 sections, all reshapings of the
        existing golden-verified row functions (nothing recomputed):
        `core_utilization`, `task_cpu`, `exec_slice`, `blocking`,
        `task_migrations`, `core_pairs`, `preemption_chain`, `priority`,
        `sync_objects`, `mutex_blocking`, `intervals`, `tags`; empty ones
        (e.g. sync objects in an uninstrumented trace) are omitted. Each
        carries its `EvidenceQuality`. Time and count cells keep their raw
        value as the sort key, so sorting never parses text
        (`"20.000 µs"` sorts above `"900.000 ns"` correctly, tested).
      - `Row::target` names the timeline row a click should highlight
        (`Target::Task(merge key)` / `Target::Core(name)`).
      - GUI: a **Statistics** toolbar toggle opens a 300 px panel under the
        timeline: a section selector ("Timing · Execution time per slice"),
        the evidence-quality chip, the help line, and one `StandardTableView`
        (virtualized by Slint; clickable headers sort ascending/descending).
        Sections are computed on first open (whole report incl. parse takes
        ≈0.3 s on the largest sample traces, so no worker needed yet).
      - **Click → timeline** (V1's task lock): a task row dims every other
        task, keeps its own row highlighted and scrolls it into view; a core
        row switches to Core View. Esc clears. GUI-checked on `smp_basic`
        (Med[93]).
      - Not done from §15 (later items below close some): plot drill-down,
        pin/collapse/reorder, a `--lo/--hi` scope indicator, Overview KPIs
        and the Triage/Findings tab in the panel, and numeric right-alignment
        (`StandardTableView` left-aligns every column).
      - Deliberately no per-section anonymizer, CSV export button or
        section IDs beyond the slugs above; V1's ~40 sections are not all
        here yet (Statistics parity is a long tail: TICK/health,
        dispatch/activation latency, deadline/budget, idle, switch overhead,
        task×core matrix, concurrency, switch reasons, lifecycle, queue/sem
        levels, etc. exist in `btf-analysis` but have no section yet).

- [x] **Settings, recent files, portable sessions** (TODO §12, §20, §28;
      P0 "portable settings/session basics").
      - `btf_report::json::parse` — a dependency-free, strict RFC 8259 JSON
        reader (`JsonValue::parse`), hardened for untrusted files: nesting
        capped at 128, documents at 64 MiB, no comments/trailing commas/NaN/
        leading zeros, lone surrogates become U+FFFD, out-of-range numbers
        rejected. Round-trips with both writers. Plus `get` / `as_str` /
        `as_array` / `as_f64` accessors. Sessions, settings, workspaces and AI
        presets all need it.
      - `desktop/src/settings.rs` — **user settings**, separate from session
        and workspace state as TODO §20 requires: built-in defaults
        overridden by `settings.json` in the per-user config dir
        (`~/Library/Application Support/BTFViewer`, `%APPDATA%\BTFViewer`,
        `$XDG_CONFIG_HOME/btfviewer`; `BTFVIEWER_CONFIG_DIR` overrides).
        Versioned; written atomically (temp + rename). Holds dark mode, STI
        rows, Statistics-panel state, Find's default mode, last folder and 10
        recent files (absolute paths, deduped, missing ones pruned; a
        `zip::member` entry is checked by its file). **A file from a newer
        version is not reinterpreted or overwritten** (defaults for the
        session, file left untouched, user told); a corrupt file is reported
        and only replaced when a setting changes. Wrong-typed fields fall back
        one by one. Verified end to end in the real GUI (theme + STI toggles
        persisted and restored on the next launch; a `{"version":99}` file
        survived a run untouched).
      - `desktop/src/session.rs` — **portable session, schema v3**, the file
        V1 Desktop/Web write and read: `version, traceName, exportedAt,
        cursors, marks, markNextId, timelineViewport, timelineOptions,
        tabFilters, findQuery, findMode, pinnedHighlightKey, scopeToCursors,
        openPlot, statsSectionCollapsed`. V2 writes all of V1's keys (fields
        it has no counterpart for are V1's neutral defaults, so a V2 session
        opens in V1) and reads versions 1–3. Import validates everything:
        unknown/future versions are refused with a message; bad cursors,
        marks, viewport ranges are skipped and counted ("Ignored N invalid
        session entries"); marks are clamped into the trace and ids never
        collide with `markNextId`; a trace-name mismatch is reported; loading
        is one undo step. Not yet restored: `tabFilters`, `openPlot`,
        `statsSectionCollapsed`, orientation, grid/CPU toggles (V2 has no such
        state yet).
      - GUI: **Recent ▾** and **Session ▾** (Save…/Load…) popups in the
        toolbar; the Open dialog starts in the last folder.
      - **Found and fixed while checking light mode:** the std-widgets
        (buttons, combo boxes, checkboxes, table) followed the OS palette, not
        the app theme, so the light theme showed near-invisible toolbar text
        (this also affected the `D` toggle). `Palette.color-scheme` is now
        bound to the theme.
      - Not done from §12/§20: **drag-and-drop** (Slint 1.18 exposes no
        external file-drop event; Open…, Recent and the command-line path
        cover opening), **tabs** (one trace per window), command palette, and
        the Appearance/Display/Layout/AI/threshold settings pages (only the
        persisted toggles above exist). `.btfw` workspaces are still missing.

- [x] **Single-executable packaging basics** (TODO §23, P0).
      - Nothing is read from an adjacent folder at run time: the Slint UI
        and window icon (`desktop/ui/icon.png`, generated) are compiled in by
        `slint-build`; report CSS and every Statistics help text are string
        constants in the crates that use them; and `desktop/src/resources.rs`
        embeds the remaining data with `include_bytes!`. Checked on macOS
        with `otool -L`: the binary links only system frameworks.
      - ~~Embedded demo trace~~ — removed 2026-10-01 at the user's
        direction (no Demo button, no `--demo`, no `resources/demo.btf.gz`);
        `btf_core::format::source::load_bytes` stays for workspace members.
      - `btfviewer version` / `--version` prints the version and every data
        schema this build reads or writes (`btf-viewer-stats/2`, portable
        session v3, settings v1) — the "schema metadata" item. `--help`
        lists the commands; an unknown command now prints that help and exits
        2 instead of "CLI not implemented yet".
      - Release profile `strip = true`: the release binary went from
        21.6 MB to 17.7 MB (macOS arm64).
      - Not done from §23: release artifacts for the four target platforms
        (only macOS arm64 has been built here), a CI workflow, code signing /
        notarization, and the default AI prompts (there is no AI code yet).

- [x] **`health` and `verify` — byte-identical to live V1.**
      - `btf_analysis::health` — port of `trace_health.py` +
        `trace_quality.py`'s warning collection (whole-trace scope): the 11
        stable check ids, severities, summaries and metric-limitation lists
        verbatim, plus the pass/caution/insufficient status. `health <trace>
        [--json]` prints V1's exact `TraceHealthResult` JSON. **Identical to
        V1's `build_trace_health_result` on 12 of 12 sample traces**
        (fixtures, `tracedata/*` incl. 128-core, 16-core, stress and the zip);
        `health.json` goldens for the 3 fixtures are checked by the fixture
        test and generated by `gen_goldens.sh`. Evidence times are raw trace
        units like V1's CLI (`trace_health_with(_, true)` gives readable ones,
        which is what V1's GUI passes).
      - `btf_report::verify` + `verify <trace> --rules rules.json [--strict]
        [--json] [--list-metrics]` — port of `verify_rules.py` (the CI gate):
        same rule schema, result JSON, text report and exit codes (0 pass, 1 a
        limit failed, 2 bad input/insufficient data — data errors outrank
        limit failures, 3 internal). **60 comparisons against live V1 (5
        traces × 3 rule files × text/JSON × ±`--strict`): 0 mismatches**
        including exit codes; `--list-metrics` identical; a V1-generated
        golden (text + strict JSON) is a regression test. `--lo/--hi` is
        refused (exit 2) until the canonical scope exists. Hardening over V1:
        a non-numeric threshold is a clean "invalid rule" (exit 2) where V1's
        `float()` can raise.
      - **Three V1 quirks, preserved on purpose and documented** (CI configs
        written against V1 keep their meaning; fixing them needs a rule-schema
        version bump per TODO §28): (1) `minimum_<unit>` / `maximum_<unit>`
        thresholds record their unit but it is never applied — only a
        metric-name suffix (`gap_max_us`) converts; (2) the snapshot's `*_ns`
        values are actually in the trace's own time unit (µs for most traces),
        so `gap_max_us` reports 0.017 for a 17 µs gap; (3) `migration_rate_per_s`
        divides that µs span as if it were ns, giving 2,051,482/s where the
        real rate is ≈2,051/s. All three are visible in the golden.

- [x] **Trace Compare** (TODO §17, P1; also the TODO's headline CLI
      command): `btfviewer compare <baseline> <candidate> [-o PATH]
      [--format text|html|json]`.
      - `btf_analysis::compare::compare_traces` — one structured result
        (`TraceComparison`) shared by CLI, HTML and JSON; the GUI and AI can
        take the same struct. It is **V2-native, not a port of V1's row
        builder**: V1's is ~900 lines of string-formatting tangled with the
        UX-event machinery (TODO §33 "port behavior, not artifacts"). What is
        kept from V1 is the *behavior*: the polarity table (which direction
        is worse), the significance thresholds (`COMPARE_NOTABLE_*`), the
        verdict wording, the tick-mode warnings, and the KS distribution-shape
        statistic (needs ≥ 3 samples per side).
      - **Delta direction is documented and stated on every output:
        `Δ = Baseline A − Candidate B`** (README). Status is always for the
        *candidate relative to the baseline* (`Regressed` = candidate worse),
        and each change also carries `relative_change = (B − A)/|A|`.
      - **Everything is in real nanoseconds / per second.** V1 keeps values in
        each trace's own unit under `_ns` names, so its "50 µs" threshold is
        really 50 ms on a µs trace and its `/s` rates are off by 1000× (the
        same quirks documented under `verify`); traces recorded in *different*
        scales also compare correctly here (with a warning). Consequence: V2
        compare numbers are **not** meant to match V1's compare CSV cell for
        cell.
      - Content: 26 summary metrics (span, counts, context switches and
        rates, core gaps, migrations, blocking, load balance, tick, sync,
        mutex blocking, worst response P99 — IDLE/TICK never "worst"); a per-
        task table (CPU share, runs, exec avg/max, off-CPU gaps, inter-arrival,
        migrations, preemptions, response P99, exec/blocking shape KS);
        core utilization; and the significant changes, largest relative
        change first (V1 sorted by |Δ| across mixed units).
      - **Matching:** by display name (`Name[id]`), then by base name when
        unambiguous on both sides (`Matched::ByName`, e.g. ids changed between
        builds); appeared/disappeared tasks are listed, never dropped. Warnings
        for tick-mode disagreement, filename-vs-detection tick hints, different
        worst-response tasks, time scales, core counts, spans ≥ 2× apart and
        < 50% task overlap.
      - Output: `btf-viewer-compare/1` JSON (raw numbers with `kind` units),
        a text report, and standalone HTML (same no-script/no-network rules
        as the stats report, names escaped).
      - Two bugs found by the tests while writing it, both nondeterminism:
        the worst-response task depended on `HashMap` order (a trace compared
        to itself said "different tasks"), and a float sum in map order could
        differ in the last bits (a phantom change). Both fixed; a
        trace-vs-itself test pins "no significant change".
      - Not done: `--lo/--hi` scoped compare (refused with exit 2), CSV/`both`
        (refused), the GUI Compare dialog and multi-trace tabs, AI narrative,
        cross-trace trends for 3+ traces, and V1's `analyze` (baseline gate).

- [x] **Command palette** (Ctrl+K; TODO §12, and §20 "recent commands").
      - `desktop/src/palette.rs`: a registry of 28 commands (`Cmd`, stable
        ids like `view.theme`, title, shortcut text, search keywords), a
        subsequence fuzzy matcher (consecutive characters and word starts score
        higher; equal scores keep registry order so "Add bookmark" lists
        before "Clear all bookmarks"; matches title, keywords and shortcut
        text — `ctrl+r` finds Fit cursors), and `remember` for the recent list
        (capped at 8, deduped, most recent first; unknown ids from a newer
        version are ignored). An empty query lists recent commands first.
      - Recent commands persist in `settings.json` (`recentCommands`).
      - UI: an overlay with an input, arrow-key selection, Enter to run, Esc or
        a click outside to close (`FocusScope.capture-key-pressed`), shortcuts
        shown on the right.
      - **One implementation per action:** the palette runs commands through
        the same toolbar callbacks and the same `State::key` handler as the
        keyboard (`run_command`), so it cannot drift from them. Checked in the
        real GUI (hooks `BTFVIEWER_SNAPSHOT_PALETTE=query` and
        `BTFVIEWER_SNAPSHOT_COMMAND=id,id`): Core view, Statistics and theme
        toggled from palette ids.
      - Found while building: an element inside an `if` cannot be addressed
        from outside it (the input focuses itself in `init`), and element ids
        must be unique across the file.

- [x] **Investigation model — reads and writes V1's files byte-for-byte**
      (TODO §18, P1).
      - `btf_analysis::investigation`: the typed, pure model and every rule
        of V1's `investigation_notebook.py`. Bookmarks are typed (observation,
        hypothesis, supporting, contradicting, verification, conclusion) and
        carry **stable references** (a finding `rule_id`, a metric/section, an
        entity, a time range) instead of display text; links (supports,
        contradicts, verifies, concludes, relates); questions, conclusion, and
        one durable status. Operations: add/update/remove/move/link, seeding
        from findings (`scaffold_from_findings`, idempotent), the six-section
        projection (Question, Scope, Hypotheses, Evidence, Open checks,
        Conclusion), conclusion→evidence chains (by link or shared stable
        reference, transitively, facts before interpretations), and
        **broken-reference detection** against the current trace (rule no
        longer produced, unknown entity — matched through its bare name so
        `Worker[8]` finds `Worker` —, range/timestamp outside the span, trace
        fingerprint changed) — stale evidence stays visible and is flagged.
      - **Provenance cannot be forged** (the point of the model): AI-authored
        text is never `Measured`; a `Measured` card must reference measured
        output (finding, metric, range or evidence ref) or it is downgraded to
        `Derived`; and a measured card's source fields (`source`, `kind`,
        `author`, `trace_id`, `scope`, `task`, `core`, `value`, `unit`) are
        immutable — user edits and AI proposals can change only the
        explanation text (`guard_evidence_changes`). Legacy schema/1 evidence
        is wrapped in a *conservative* card on load (never retroactively
        AI-attributed).
      - `btf_report::investigation`: `btf-viewer-investigation/2` JSON in and
        out, plus a text summary and standalone HTML (facts, interpretations,
        measured cards and stale references clearly marked). Reading applies
        Python's coercions (`str(x or "")`, `int(...)`, truthiness) and keeps
        unknown top-level keys; text that isn't JSON becomes a blank
        investigation. Writing is `json.dumps(sort_keys=True, indent=2)`.
      - **Verified against live V1:** 13 investigation files — built through
        V1's own API (with measured/derived/AI cards, links, questions,
        status), scaffolded from findings, legacy schema/1, and deliberately
        messy documents (wrong types, duplicate ids, self/dangling links,
        floats for ints, unknown keys) — load and re-dump **byte-identically**
        to `dump_investigation(load_investigation(text))`. They are frozen as
        goldens in `tests/investigation/` with the generator scripts. Also
        checked: `SHA-256` fingerprint (`btf_core::format::sha256`, NIST
        vectors incl. the million-`a` case) equals V1's `trace_identity` hash
        for `smp_basic.btf` (`2c524c853def6d72`), so a V1 investigation
        recognizes its own trace and flags a different one.
      - CLI: `investigation <file.json> [--trace T] [--format text|json|html]
        [-o PATH]` (`--trace` checks references against that trace).
      - Differences (deliberate): V1 raises `TypeError` on `"bookmarks": 7`;
        V2 treats it as empty. `trace_identity` is a fixed five-field record
        (a blank one is written `{}` like V1). V1's `next_seq` is derived from
        the raw `seq` values, so reloading a repaired file can raise it a step
        (V1 does the same; reproduced, not "fixed").
      - Not done: the GUI Investigation panel (add evidence from Statistics /
        Findings / a cursor range, edit, save/restore), undo/redo history,
        attaching to `.btfw` workspaces, `report --investigation`, and the
        AI proposal envelope (`btf-viewer-nb-proposal/1`).

- [x] **Analysis dock: Findings → Investigate → Statistics → Investigation**
      (TODO §14, the approved flow "Open Trace → Review Findings →
      Investigate → Inspect Evidence"; timeline stays primary).
      - One toolbar **Analysis** toggle opens a tabbed dock under the
        timeline (380 px, layout-driven; the timeline keeps the rest):
        **Findings · Statistics · Investigation**. Palette commands for each
        tab, "Start investigation from findings" and "Add cursor window as
        evidence".
      - **Findings tab:** the current analysis findings, most severe first,
        each with a severity bar, title, observation, **Inspect** (opens
        Statistics on the section the finding names in `inspect`, best-effort
        title match) and **Investigate** (adds it to the Current
        Investigation), plus **Investigate all** (V1's "Start from current
        Findings"; actionable findings only, idempotent).
      - **Investigation tab:** the six V1 sections (Question, Scope,
        Hypotheses, Evidence, Open checks, Conclusion) as rows — Scope is one
        joined line — with a badge per item (evidence-card kind, hypothesis
        status, or role), a "stale" flag when its references no longer resolve
        against the open trace, ✕ to remove, an editable question and
        conclusion (the status follows: a conclusion makes it *Ready to
        conclude*), New / Open… / Save… (V1-compatible JSON) and **Add
        window** (the C1–Cn cursor range as Timeline evidence). **Clicking an
        item navigates:** its range is shown on the timeline and the task it
        names is highlighted.
      - **Statistics → evidence:** "Add as evidence" turns the selected row
        into a Statistics evidence card (a metric reference to the section,
        the task/core as an entity reference, the row's numbers as the
        explanation).
      - **Provenance stays honest in the UI:** a finding-derived card's kind
        follows that finding's own `EvidenceQuality` and is never stronger; a
        Statistics card follows its section's quality; a user's cursor-window
        note is an unclassified *User note*, not "Measured". All authored by
        `btfviewer` / `user`, fingerprinted to the trace (V1's hash).
      - Fixed on the way: a Slint **binding loop** (`height: min(380px,
        root.height * 0.5)` → deprecated, "may cause panic at runtime") — the
        dock now uses `preferred-height`/`max-height`/`min-height`.
        Checked in the real GUI (hooks `BTFVIEWER_SNAPSHOT_DOCK` and
        `..._INVESTIGATE=all|N`).
      - Not done: undo/redo of investigation edits, editing hypotheses/notes/
        links in place (add/remove/edit-conclusion only), per-item note editing
        UI, attaching to `.btfw`, `report --investigation`, and the AI
        proposal flow.

- [x] **Portable workspaces (`.btfw`) — interoperable with V1 in both
      directions** (TODO §18 "workspace attachment", §26 hardening, §28).
      - `btf_core::format::zip`: public entry-size accessors and
        `write_stored_archive` — a ZIP *writer* (stored entries: there is no
        compressor here, but they are ordinary ZIP; fixed 1980 timestamps and
        mode 0644 as V1, so saving identical content twice gives identical
        bytes; refuses ZIP64).
      - `btf_report::workspace`: manifest, `build_workspace`/`save_workspace`
        (atomic temp + rename), `open_workspace`, `trace_status` (matches /
        changed / unverified, V1's exact reasons), `extract_workspace`. The
        container reader keeps V1's limits (≤ 4096 entries, ≤ 512 MiB
        decompressed, a > 250:1 expansion on entries over 64 KiB is refused
        as a bomb, CRCs verified, 1 MiB manifest cap) and **V1's safe-name
        rules** (no `..`, absolute/drive/home roots, backslashes, NUL, empty
        segments — skipped with V1's warning text). Extraction re-checks that
        every target stays inside the destination. A *newer* schema opens
        read-only and untouched; an older one is stamped current; unknown
        manifest fields and members are preserved.
      - CLI: `workspace <file.btfw> [--extract DIR] [--report OUT.html]
        [--json]` and `report … --save-workspace W.btfw [--no-embed-trace]
        [--investigation FILE]`.
      - **Verified against live V1, both ways.** A workspace written by Rust
        is read by V1's own `workspace` command with **identical text output,
        identical `--json` manifest and identical stderr** (embedded and
        `--no-embed-trace`; V1's `zipfile` accepts our stored archives and
        passes its CRC test). A workspace written by V1 (deflated) is read by
        Rust with the same identical text/manifest, and `--extract` produces an
        **identical file tree**. The analysis members Rust writes for the same
        trace — `analysis/health.json`, `analysis/findings.json`,
        `investigation/bookmarks.json`, `trace/source.btf` — are
        **byte-identical to V1's**; manifests match apart from timestamps and
        V2 always attaching the HTML report (V1 only when HTML was requested).
        Two V1-written workspaces are frozen in `tests/workspaces/` and read by
        regression tests; a compression-bomb archive (a real 985-byte deflate of
        1 MB of zeros) is refused before inflating.
      - GUI: **Session ▾ → Save workspace… / Open workspace…**, palette
        commands, and `btfviewer file.btfw` opens one. Open restores the trace
        (embedded bytes, or the referenced file if it still exists), then the
        view state (the same schema-v3 session object) and the investigation,
        and *reports* a changed trace (hash/size), a newer format or archive
        warnings instead of ignoring them. Checked in the real window with
        V1's own workspace: question, contradicted hypothesis, Measured cards,
        the stale flag, and the forged "AI claims measured" card shown as a
        User note all appear as V1 saved them.
      - Not done: `kind: "demo"` tours (their script and voice packs — read
        as attachments only), the AI case member (opaque, kept), a "reference
        this trace instead" choice in the save dialog, deflate on write, and
        workspace attachments in the GUI.
- [x] **Canonical analysis scope (`--lo`/`--hi`)** (TODO §10).
      - `btf_core::trace::Scope {Full, Range{lo,hi}}`, `Trace::from_text_scoped`
        and `Trace.scope`. `scope_events` keeps events inside the window,
        synthesizes `resume` at `lo` / `preempt` at `hi` for tasks running
        across an edge (so cut slices count with their clipped length), and
        sets `time_min/max` to the window. Applied to `info`, `migrations`,
        `findings`, `report`, `health`, `verify`; V1's error messages and
        exit 1 for bad bounds. JSON: `trace.scope` is `null` for Full and
        `{type:"C1-C2",lo,hi}` (report) / `{lo,hi}` (info) for a range.
      - Checked against live V1 on smp_basic [1100000,1150000]: segments,
        context switches, migrations, STI, ticks, span, core utilisation,
        top tasks, blocking max, migration top and tick health are identical.
      - **Known V1 divergences, kept on purpose:** `summary.tasks` counts the
        tasks active in the window (V2 36, V1 59 = whole trace); state
        established before the window (object kind, held lock, boost) is
        unknown, so `sync_objects` and the `sync_bounce` count differ. V2
        says so with a new Info health check `scope_state_unknown` (never
        present for a whole trace, so the V1 health goldens are unchanged).
        Execution-time statistics (per-task exec, exec slice rows, WCET
        finding, jitter, compare) follow V1's "fully inside the window" rule:
        slices the window cut at an edge (`Trace::without_cut_slices`) are
        left out of them, while CPU share and utilisation still use the
        clipped part. This was the SM[33] 17-vs-18 `runs` difference; the
        scoped `exec_slice_max` now matches V1.
      - `compare` takes `--lo/--hi` for both sides and `--lo-a/--hi-a`,
        `--lo-b/--hi-b` per side (so two windows of one trace can be
        compared, e.g. before/after an event).
      - GUI: the dock header has a "Scope: cursors" / "Whole trace" button
        (and palette commands "Analyse the cursor window only" / "Analyse
        the whole trace"). It re-parses the source on a worker thread with
        `Trace::from_text_scoped` and recomputes Statistics and Findings;
        the timeline keeps showing the whole trace, and the header shows
        the active window. Reopening a trace resets it. Works for files and
        the demo; a trace opened from a `.btfw` (bytes not retained) says to
        reopen the original file. Not verified in a live window capture yet.
- [x] **Navigator minimap** (TODO §13): a 14 px strip under the timeline
      showing the visible window as a box and the cursors as ticks; click or
      drag centers the view (`State::minimap_jump`, zoom kept, clamped to the
      trace). Checked in a real capture. No density picture inside it yet.
- [x] **Marks panel** (TODO §13): a fourth dock tab listing every
      bookmark/annotation in time order; click selects and centers, the
      edit box changes the label/note (consecutive edits of one mark are one
      undo step), × deletes, Export… writes `id,kind,time,relative,label`
      CSV; palette "Show / hide Marks". Checked in a real capture.
- [x] **Statistics CSV report + multi-format CLI export** (TODO §21/§22).
      `report --format csv|both|all` now shares `btf-analysis::sections`
      with the native Statistics UI instead of recalculating metrics. CSV
      output uses an Excel-compatible UTF-8 BOM, CRLF records, the existing
      formula-injection guard, normalized `us` units, summary/findings/TICK
      health, and every non-empty common Statistics section. `both` and
      `all` follow V1's stem/extension rules and scoped traces work through
      the already-canonical `Scope`. Superseded below: the CSV now writes
      all of V1's tables byte-identically.
- [x] **Statistics parity with V1: every section, with distribution
      plots** (TODO §15/§16).
      - **CSV:** `report --format csv` (`btf-report::csv::statistics`) writes
        all 45 V1 blocks in V1's order and cell formats. It is
        byte-identical to the V1 `statistics.csv` goldens on all 14
        fixtures (`statistics_csv_matches_every_v1_golden`).
      - **GUI:** the GUI has every V1 Statistics section except Deadlines /
        CPU budget, which needs configured limits that the GUI does not
        have. Sections follow V1's category order, with a new `Triage`
        group.
      - **New sections:**
        - Overview: trace health (TICK) and task health.
        - Triage: timeline anomalies, worst events and recurring
          patterns.
        - Timing: response, dispatch, critical path, period / jitter,
          unified jitter, inter-arrival, activation latency and ready gap.
        - Scheduling: task × core, core utilization over time, affinity,
          concurrency, switch reasons and scheduling load.
        - Sync: waiter × owner, pairing issues, queues and queue levels.
        - Detail: core time breakdown, idle analysis, kernel switch
          overhead, the Distribution Explorer and task lifecycle.
      - **Explore metrics:** `btf-analysis::explore` holds the V1 "UX
        event" metrics.
      - **Sessions:** `V1_SECTION_IDS` maps every section to its V1 id.
      - **Plots:** new plot metrics are Dispatch, Activation and Ready gap
        (task tabs) and Switch overhead (core tab). Every row double-click
        opens scatter, histogram and CDF views.
      - **Distribution Explorer:** one row per task × task metric (N, min,
        avg, p50/p90/p95/p99/p99.9, max, CV, trend). It is computed from
        the same points the plot shows (`plots::task_family_points`), so
        each row matches its histogram. Tests check that percentile cells
        match the plotted samples, and that the batch sweep equals
        `plots::points`.
      - **Cost:** `stats --json` on `large_lod.btf.gz` (release build)
        takes about 0.25 s once warm. The CSV report takes about 0.34 s on
        the same file.
- [x] **`analyze` CI regression gate** (TODO §22): candidate traces compare
      against either a baseline trace or a version-1 metrics JSON; supports
      independent candidate/baseline scopes, `--save-baseline`, and
      `--fail-on-regression`. The four V1 default gates (migration total,
      load-balance score, missed ticks, migrated tasks), inclusive thresholds,
      baseline JSON bytes, report text, and exit behavior are ported. A live
      V1 run and Rust now produce byte-identical saved baselines and reports
      for `smp_basic.btf`. `--ai` is explicitly refused until `btf-ai` has a
      real provider rather than silently omitting the requested narrative.
- [x] **`stats --json`** (TODO §22): exports every non-empty common
      Statistics section under `btfviewer-stats-sections/1`, with stable
      section IDs, help, evidence quality, columns, display cells, raw numeric
      values, and task/core navigation targets. It supports canonical scope
      and consumes the same `StatsSection` values as the GUI and CSV report.
- [x] **Offline `ai-test` benchmark** (TODO §19/§22): dependency-free
      dataset loading, duplicate suppression, `--only-cases`, evidence/task/
      metric/tool/root-cause/grounding scoring, per-case thresholds, and
      `--fail-under`. All 17 frozen V1 cases score the same 98/PASS, and a
      filtered command report matches live V1 byte-for-byte after normalizing
      the run timestamp. Markdown output now also matches V1 byte-for-byte and
      merges filtered reruns into the existing offline table without deleting
      older cases, live-model sections, or hand-written trailing content. Live
      `--config` suites use the native path described below and can no longer be
      silently mislabeled as offline runs.
- [x] **AI provider configuration foundation** (TODO §19): the four V1
      presets and aliases, imported-provider IDs, OpenAI-compatible endpoint
      normalization, local-host detection (including bracketed IPv6), auth/TLS
      aliases, strict per-preset environment-key lookup, saved-key precedence,
      and request validation now live in `btf-ai::providers`. Credentials use a
      redacted debug wrapper and are materialized into an Authorization header
      only at the transport boundary. V1-compatible benchmark XML loading now
      handles inherited endpoints, TLS/timeouts, environment-key references,
      optional models, model filters, path resolution, and input-size limits.
      A transport-neutral chat contract covers request JSON, text/tool-call
      responses, usage, HTTP errors, secret-safe diagnostics, and the fixed
      ten-attempt retry policy.
- [x] **Native live `ai-test --config` path** (TODO §19/§22): benchmark suites
      now run through a blocking Rustls HTTP adapter with explicit global
      timeout, an 8 MiB response cap, opt-in insecure TLS, non-success response
      bodies, model/case/context filters, environment credentials, live scoring,
      usage/latency collection, text reporting, and standalone Markdown. The
      client is pinned to `ureq` 3.1.4 (MSRV 1.71) so `btf-ai` retains the
      workspace's Rust 1.75 contract; ureq 3.2+ requires Rust 1.85. A loopback
      integration-style CLI test exercises suite → HTTP → response → score.
      Each case now exposes only its V1 allow-listed OpenAI-compatible tool
      schemas. Tool calls are recorded, returned as canonical assistant/tool
      messages with a catalog-only host result, and followed by a second
      conclusion request when the first response lacks confidence. Filtered
      live reruns merge by model/context/case while preserving offline and
      hand-written report sections.
- [x] **Malformed-input diagnostics** (TODO §6/§26): every malformed event
      row now records a physical 1-based line number and a stable reason.
      V1's `skipped_lines` timestamp count remains unchanged for parity;
      V2 additionally counts short CSV rows and exposes examples through
      Trace Health. Detail storage is capped at 256 entries while the total
      remains exact, preventing hostile input from duplicating unbounded text.
- [x] **Preemption matrix** (TODO §8): ported V1's distinct UX-event
      harvesting semantics—per-task execution slices, between-slice block
      windows, same-core overlap pairs, victim/preemptor aggregation, top-four
      ranking, worst event, and story chain. The shared Statistics section is
      consumed by GUI and exports. Live V1 parity on the real fixture is exact:
      6,657 pairs totaling 695,404 native units, with identical top row.
- [x] **STI navigation indexes:** the single-pass STI derivation now also
      produces V1's complete `events_by_target` and
      `interval_markers_by_id` indexes. Marker navigation retains unmatched
      events and the start-before-stop ordering at equal timestamps.
- [x] **Shell and timeline gaps closed (2026-10-01):** multiple trace tabs
      (`desktop/src/tabs.rs`: inactive tabs' `State` stashed and swapped;
      Ctrl+W / Ctrl+Tab / Ctrl+Shift+Tab, × and middle-click close; loads
      queue so several files or drops open one tab each), drag-and-drop
      open, modal error dialog for I/O failures, Zoom 1:1 (V1 2 ns per
      logical pixel), and timeline incident markers (V1
      `show_incident_overlay`, off by default, persisted): finding evidence
      times and `jump:` references, then migrations as the anomaly source
      (V1 uses raw UX-event starts, which are mostly slice starts — a
      deliberate deviation), capped at 120.
- [x] **Plots (TODO §16, first slice):** `btf_analysis::plots` returns
      `(time, value)` samples for execution / blocking / inter-arrival /
      response per task and the tick interval. The table sample functions
      now derive from the same `*_points` functions, so a plot can't
      disagree with its Statistics row (tested). The desktop plot panel
      under the timeline draws a scatter (click → centre the timeline on
      the nearest sample and highlight the task), histogram (30 bins) and
      CDF, with metric tabs and the table's summary line. Opened by
      double-clicking a task row in Statistics or from the palette. Plots
      follow the analysis scope (the cursor window when scoped), like
      Statistics.
- [x] **Plots (TODO §16, complete):** every Statistics row carries a
      `PlotKey` (`btf_analysis::plots`), so double-click plots the samples
      behind that row — V1's plot kinds: per-task execution / blocking /
      inter-arrival / response; migration dwell / time between migrations
      / post-migration gap; core-pair gap and rate; per-core idle
      fragments and busy % over time (V1 `core_time` bins); preemption
      chain (victim × preemptor); priority-boost episodes; sync-object
      hold durations; mutex waits (waiter × object); interval durations;
      tag values and tag intervals; tick interval. Same-target metrics are
      tabs. Points come from the functions behind the tables (tested: each
      row's count equals its plot's sample count on the real fixture).
- [x] **Hardening:** V1's 2 GiB file-size guard (`MAX_TRACE_FILE_BYTES`)
      and a 4 GiB gzip output cap (same as bzip2/ZIP).
- [x] **Statistics:** Heuristic/Configured sections show an
      evidence-quality chip on the card header.
- [x] **Vertical layout (V1 `_set_orientation`):** View menu, toolbar
      pair, palette and `H` / `V` switch it; persisted as V1's
      `horizontal` setting. Time runs top → bottom with 26 px columns
      (V1 `max(row height + gap, 26)`), a left ruler column and a header
      of rotated row names. `State` stays in horizontal coordinates: the
      app swaps x/y of canvas input and transposes the rendered frame,
      so hit-testing, gestures and LOD are the same code. Arrow keys
      follow the screen (Up/Down move in time). Tag format/scale pills
      are horizontal-only.
- [x] **Percentile click → event jump (TODO §15):** p50 / p95 / p99
      cells of rows with samples are accent links. A click centres the
      timeline on the nearest-rank sample (`plots::sample_at_percentile`
      over the row's plot points), highlights the row's task or core and
      shows the sample in the status line. Tested: every percentile cell
      on `smp_basic` equals the sample its click jumps to.
- [x] **Statistics scope and filter indicators (TODO §15):** a V1-style
      scope banner (`FULL TRACE` / orange `CURSOR RANGE` badge with
      `C1–Cn: lo … hi (span)`, or `Window:` once the cursors moved); the
      status bar shows the same detail. "Showing N of M sections · Show
      all" appears while category chips or Find section hide cards.
- [x] **Statistics pin / collapse / reorder and panel persistence
      (TODO §15, §29):** Move up / Move down arrows on the hovered card
      header (within the pins, or within the unpinned cards; hidden cards
      are skipped) — V1 drags headers, which Slint's `for` layout can't
      hit-test reliably. Pins and the custom order persist by section id
      (`statsPins` / `statsOrder`, V1 `[stats] pinned_sections` /
      `section_order`) and are re-applied when sections are recomputed;
      Reset clears both. The dock width persists (`dockWidth`). Cards keep
      their expanded state across a scope change, and the portable
      session's `statsSectionCollapsed` is now written and read with V1's
      section ids (`sections::V1_SECTION_IDS`; unmapped V1 ids ignored).
- [x] **Settings dialog (TODO §12) and scalable fonts (§29):** a
      gear rail button (V1 `_RG_SETTINGS`), the palette and Ctrl+, open
      V1's Appearance / Display / Layout pages with only controls V2 acts
      on: theme, UI text size (80–130 %), timeline label font (6–24 px);
      Statistics panel, STI events, incident markers; orientation, row
      height (12–60 px), label column (60–600 px). Edits apply live and
      persist; Reset to Defaults resets those (recent files, Statistics
      pins/order and the dock width are kept). Every `font-size` in the
      `.slint` files and the window's default font scale with
      `TimelineTheme.text-scale`. V1's AI page waits for AI in the GUI;
      its analysis thresholds, row gap, STI heights, max cursors and time
      precision have no V2 counterpart yet.
- [x] **CI (TODO §31):** a `rust` job in `.github/workflows/btf-viewer-ci.yml`
      on Ubuntu, macOS and Windows: `cargo fmt --check` and
      `clippy -D warnings` (Linux), `cargo test --workspace --locked`
      (unit + V1 golden parity suites), a release build, and the
      executable uploaded as an artifact per OS. `.gitattributes` keeps
      fixtures LF on Windows. Not yet: performance regression reporting.
- [x] **Load progress and cancellation (TODO §5, §24):**
      `parser::parse_lines_cancellable` reports the fraction of bytes
      parsed every 16 K lines and stops when its callback returns false
      (`parse_lines` is the uncancellable wrapper). The GUI's load worker
      reports its stage (Reading, Parsing, Building, Indexing) and
      progress through atomics. A 100 ms timer drives a progress overlay
      with a Cancel button. A cancelled load leaves the previous view
      untouched, reports it in the status bar, and starts the next queued
      file.
- [x] **Statistics and reports off the UI thread (TODO §25):** in the
      GUI, Statistics are computed on a worker (`State::stats_job` /
      `install_stats`) with a "Computing…" state. Each result carries a
      global job id, and a result is dropped if the scope changed or the
      tab was switched meanwhile. A finding's "Inspect" waits for the
      sections to arrive. Snapshot mode stays synchronous. Export HTML
      and Save workspace show the save dialog on the UI thread, then
      build the report (plus health, findings and the trace hash for a
      workspace) and write the file on a worker. Trace Compare runs only
      from the CLI so far.
- [x] **Keyboard navigation in panels (TODO §29):** F6 (or the
      palette's "Move keyboard focus to the panel") moves focus from the
      timeline to the right panel, opening the last one if needed. Esc or
      F6 moves it back, and clicking a card, row or mark also focuses the
      panel. In Statistics, Up/Down/Home/End walk the card headers and the
      rows of open cards; a row highlights its task as a click does.
      Right/Left open and close a card (Left on a row goes to its header),
      and Enter/Space toggles a card or plots a row. The focused header
      gets an accent ring, and both the card list and the card's row list
      scroll to keep the selection in view. In Marks, Up/Down/Home/End
      select and centre a mark, and Delete removes it. In Find, focus goes
      to the query field. Keys a panel doesn't use still reach the
      timeline. `BTFVIEWER_SNAPSHOT_PRESS` sends real key presses through
      the focus chain for snapshot checks. The Findings and Investigation
      dialogs rely on Slint's standard Tab traversal.
- [x] **GUI Trace Compare (TODO §16, §17, §25):** Navigate → "Trace
      Compare…" (or the palette) with two or more tabs open. The dialog
      compares baseline A and candidate B, any two tabs; by default the
      active tab is the candidate. A Swap button flips them. Each side
      covers what its Statistics cover: the cursor range when that tab's
      "Limit to C1–Cn" is on, else the whole trace, and the dialog says
      which. `compare_traces` runs on a worker; a newer run's result
      replaces an older one. The dialog shows the verdict, the
      regression, improvement and warning counts, the comparability
      warnings, and four tabs: significant changes (largest first),
      summary metrics, tasks (coloured by each task's worst change) and
      core utilization. Values are formatted as in the HTML report
      (`btf_report::compare::format_cell` / `format_change`). A change's
      "+" adds it to the active tab's investigation as measured evidence
      (source "Trace Compare", metric and task refs, both trace names),
      without closing the dialog. "Export HTML…" writes `compare_html` on
      a worker. Tables come from `view_models::compare`, presentation from
      `ui/compare.slint`. `BTFVIEWER_SNAPSHOT_TAP` clicks real widgets in
      snapshots. Not ported: V1's per-section nav pages (migration,
      blocking and inter-arrival tables) and its bar charts.
- [x] **Statistics drill-down (TODO §16):** clicking a row highlights
      its task or core on the timeline, double-clicking plots the row's
      samples, a p50/p95/p99 value jumps to its sample, and the keyboard
      does the same from the panel.
- [x] **V2 README (TODO §34):** `README.md` and `README_zh-TW.md` in
      `BTFViewer/rust` cover status, build and run, the desktop window
      and its shortcuts, CLI commands, the crate architecture and
      threading model, and development (tests, snapshot hooks, CI). The
      two are kept section-for-section aligned. The top-level
      `BTFViewer/README*.md` still describe V1 and stay that way until V2
      replaces it.
- [x] **Accessible contrast (TODO §29):** every theme text colour
      (text, muted, accent, and the new `warning` and `error`) has at
      least WCAG AA contrast (4.5:1) on the background and panel colours
      in both themes. `app::tests::theme_text_meets_wcag_aa_contrast`
      reads the colours from `timeline.slint` and checks every pair. The
      accent changed to #5c97f7 (dark) and #2a63c8 (light). Hard-coded
      warning, error, Compare A/B and "Changed" colours now use the theme;
      in the light theme they were at 2–3:1.
- [x] **Global Analysis Context (TODO §14):** the status bar shows what
      the analysis covers, as V1's Analysis Context strip did: "Scope:
      Full Trace", or "Scope: C1–Cn · span" / "Scope: Window · span" when
      Statistics and Findings are limited, plus "Not limited to cursors"
      when 2+ cursors are placed but not used. The Findings dialog header
      adds the trace name. One function, `State::analysis_context`,
      builds both, so they can't disagree.
- [x] **Contextual Migration analysis (TODO §14):** right-click a task
      row, a core sub-row, or a core header → "Migrations of …". The
      dialog lists the task's (or core's in and out) migrations within
      the analysis scope: time (relative, like the ruler), task, from, to,
      gap, and a "Lock bounce" note. A summary line gives the count, the
      cores touched (for a core: in/out and the busiest task), the busiest
      corridor, the median gap and the lock-bounce count. These come from
      `btf_analysis::migration::migration_profile`, and
      `view_models::migrations` only formats them. Clicking a row
      highlights the task and zooms to the move. "Add to Investigation"
      records the summary as measured evidence (task_migrations metric,
      entity, and the scope range when scoped). Lists stop at 5000 rows,
      and the dialog says how many more there are.
      `BTFVIEWER_SNAPSHOT_TAP` accepts `x,y,right` for right-clicks.
- [x] **Large-trace memory (TODO §5, §24, §34):** measured on generated
      4-core, 60-task traces (`#timeScale ns`, resume/preempt pairs; 1M
      events = 41 MB, 10M events = 423 MB), release build, peak RSS from
      `/usr/bin/time -l`:

      | Load | Before | After |
      |------|--------|-------|
      | `btfviewer info`, 1M events | 767 MB, 1.6 s | 337 MB, 1.4 s |
      | `btfviewer info`, 10M events | 7.28 GB, 11.4 s | 3.18 GB, 7.6 s |
      | GUI open (snapshot), 1M events | 1.07 GB, 2.1 s | 0.71 GB, 1.9 s |
      | GUI open (snapshot), 10M events | 8.16 GB, 13.6 s | 4.07 GB, 10.3 s |

      Changes: event columns, segment task/core names and migration
      names are interned `Sym` (`Arc<str>`) values, so a name is stored
      once and per-core segment lists and migrations share it (pinned by
      `trace::tests::task_and_core_names_are_stored_once`). The tokenizer
      splits a line into a fixed array, so a line allocates nothing
      unless it brings a new name or note. Segment reconstruction walks a
      stable sort of event indices instead of a map of per-tick lists.
      A valid UTF-8 file keeps its buffer instead of being copied. For
      10M events the peak is now: file text 0.41 GB, tokenized events
      +1.14 GB, segments +0.3 GB, migrations +0.69 GB (this trace
      migrates on 76% of switches), the rest +0.5 GB. The file text is
      no longer part of that peak for plain files (see "Streamed input"
      below). The tokenized events are still held for the whole build,
      but are now a third of their old size (see "Compact tokenized
      events" below).
      STI events, tag samples, and sync-object holds reuse the events'
      `Sym` names too (pinned by
      `parser::sti::tests::sti_events_and_tag_samples_share_their_names`),
      and STI grouping allocates a channel name only the first time it is
      seen. Task labels in sync and priority rows are still owned strings
      (one per hold or episode, not per event).
- [x] **Streamed input (TODO §6):** a plain-text trace is tokenized
      line by line from a 1 MiB buffered reader
      (`format::source::parse_source_cancellable`,
      `parser::parse_reader_cancellable`, `Trace::from_path_scoped`), so
      its text is never held whole. The event vector is sized from the line
      density of the first buffer. Gzip, bzip2, ZIP, `archive::member` and
      workspace inputs still decode into memory first, because the
      decoders in `format` work on whole buffers. The GUI load, the
      cursor-scope rebuild (which also moved its read off the UI thread),
      and every CLI command that only needs the trace use it; `slice`
      still needs the raw lines. Invalid UTF-8 is replaced per line, which
      gives the same text as before. Tests:
      `streaming_a_trace_parses_it_exactly_like_reading_it_whole` (every
      fixture plus a ZIP member) and
      `streaming_keeps_line_numbers_and_replacement_characters` (CRLF,
      invalid and truncated UTF-8, malformed lines, cancellation).
      Measured on the generated traces above, release build, peak RSS from
      `/usr/bin/time -l` (three runs each for `info`, two for the GUI):

      | Load | Before | After |
      |------|--------|-------|
      | `btfviewer info`, 1M events (41 MB) | 336–339 MB, 0.65 s | 288–297 MB, 0.65 s |
      | `btfviewer info`, 5M events (210 MB) | 1.54–1.56 GB, 3.27 s | 1.33–1.35 GB, 3.3 s |
      | GUI open (snapshot), 5M events | 2.41–2.42 GB, 4.9 s | 2.20–2.25 GB, 4.9 s |

      Wall time is unchanged. `info --json` on 5M events and
      `stats --json` on 1M events are byte-identical before and after.
- [x] **Typed task/core IDs (TODO §5.1):** a `Segment` is now
      `{ task: TaskId, start, end, core: CoreId }` (`Copy`, no strings).
      `btf_core::symbols::SymbolTable` (on `Trace::symbols`) stores each
      task and core name once and assigns IDs in first-seen order during
      segment reconstruction, so a file always gets the same IDs (test
      `trace::tests::task_and_core_ids_are_assigned_in_first_seen_order`).
      Names are resolved with `Trace::seg_task` / `Trace::seg_core`;
      `segments_by_merge_key`, `detect_migrations`, `build_core_lookup`,
      `build_sync_object_data` and `task_lifecycle_rows` take the table.
      The scope cut sets are `(TaskId, CoreId)` pairs and the timeline
      index resolves a task's colour once per ID, not once per segment.
      `Migration` and the tokenized events still hold `Sym` names.
      Measured on the generated traces, release build, peak RSS from
      `/usr/bin/time -l` (three to five runs each):

      | Command | Before | After |
      |---------|--------|-------|
      | `btfviewer info`, 1M events | 283–285 MB, 0.69 s | 250–255 MB, 0.66–0.70 s |
      | `btfviewer info`, 5M events | 1.29–1.31 GB, 3.53 s | 1.12–1.15 GB, 3.38–3.40 s |
      | `btfviewer stats --json`, 1M events | 2.02–2.03 GB, 3.36–3.49 s | 2.0 GB typical, 3.11–3.25 s |

      The `stats` peak is set by the Statistics sections, not by trace
      storage. Over eight runs the old binary peaked at 2.03 GB every time;
      the new one peaked at 2.0 GB in six and about 1.5 GB in two. So the
      typical saving is 1–2%. The lower runs vary with how the parallel
      sections overlap.
      `info --json` (1M and 5M), `stats --json`, `findings --json`,
      `health --json`, `migrations` CSV, `perfetto` and the report CSV
      are byte-identical before and after; the HTML/JSON reports differ
      only in their generation timestamp.
- [x] **Compact tokenized events (TODO §24, "no Python-style per-event
      object overhead"):** `parser::Events` stores each event as a 40-byte
      row (time plus seven 4-byte indices into one name table) instead of
      a time plus seven 16-byte `Arc<str>` handles (120 bytes). Passes read
      events through `RawEvent<'_>`, a borrowed view with the same field
      names. `Events::of_type` / `indices_of_type` match the event type by
      its index, so a pass that only wants `STI` or `T` rows never
      resolves the others. No per-event heap allocation, no unsafe code.
      Test: `parser::tests::events_store_compact_rows_over_one_shared_name_table`.
      Same traces and method as above (three runs each, after the typed-ID
      change):

      | Command | Before | After |
      |---------|--------|-------|
      | `btfviewer info`, 1M events | 248–256 MB, 0.68–0.69 s | 172–178 MB, 0.63–0.64 s |
      | `btfviewer info`, 5M events | 1.12 GB, 3.46–3.54 s | 0.75–0.76 GB, 3.18–3.20 s |

      `stats --json` is unchanged at 2.0 GB, because the events are freed
      before the Statistics sections run. `info --json` (1M and 5M),
      `stats --json`, `findings --json`, `health --json`, `migrations`,
      `perfetto` and the report CSV are byte-identical before and after.
- [x] **Statistics speed (TODO §24):** same traces, release build,
      `btfviewer stats <trace> --json` (load + every section), wall time
      from `/usr/bin/time -p`. Output is byte-identical before and after
      (`cmp`).

      | Trace | Before | Faster aggregation, serial | + parallel sections |
      |-------|--------|----------------------------|---------------------|
      | 1M events | 6.16 s | 2.18 s | 2.09 s |
      | 5M events | 31.6 s | 9.00 s | 6.86 s |

      Changes: the preemption matrix finds victims and preemptors through
      maps instead of linear scans, and each task's key and label are
      built once and compared by pointer. Segments are grouped by merge
      key once per distinct task name instead of once per segment. The
      five costliest, mutually independent row sets (execution slices,
      blocking, task migrations, preemption chains, preemption matrix)
      run on scoped threads (`std::thread::scope`, no new dependency). The
      sections are still assembled in order. Parallelism pays off on
      large traces only; on 1M events it is within noise.
- [x] **Bounded tables (TODO §24):** an expanded Statistics card lists
      at most 2,000 rows (V1's `PREEMPTION_CHAIN_MAX_ROWS`). Sorting still
      ranks every row, and the card says "Showing the first 2,000 of N
      rows in this order". Only Preemption chain grows with trace length
      (3,540 rows on 5M events); the others have one row per task, core,
      or object. The Migrations dialog stops at 5,000 rows, Findings are
      capped per rule, and Find steps through matches without building a
      list.
- [x] **No unnecessary modal workflow (TODO §29):** the Migrations list
      is a floating panel at the bottom right with no backdrop. The
      timeline stays usable, and clicking a migration zooms to it without
      closing the list. Statistics, Investigation, Marks, and Find are
      side panels. Modal dialogs remain only where V1 uses them or where
      the choice blocks further work: Analysis Findings (as in the Python
      desktop; "Inspect" moves to the Statistics panel), Settings, Trace
      Compare, the command palette, and load/save errors.
- [x] **Smooth LOD transitions (TODO §21):** raw spans and LOD groups
      both paint per-pixel coverage (a group paints its busy fraction),
      so the switch between them doesn't change how dense a row looks.
      `timeline::tests::switching_from_raw_spans_to_lod_keeps_the_painted_density`
      renders a 20,000-span row just under (raw) and just over (LOD) the
      3-spans-per-pixel budget. It reads the busy time back from the
      pixels per 1000-unit block: both paths stay within 5% of the true
      busy time and of each other (measured: within 3%).
- [x] **AI assistant in the GUI (TODO §14 contextual AI actions, §23
      default AI prompts, §29 evidence stronger than AI):**
      - **Off by default.** Settings → AI has the provider preset (V1's
        custom / Ollama / OpenAI / Gemini), base URL, model, and the
        *name* of the API-key environment variable. Empty fields fall
        back to the preset. No key is ever written to `settings.json`, and
        Reset to Defaults clears the AI settings. A status line says
        whether the assistant is ready or what is missing.
      - **Contextual actions** appear only when the assistant is on:
        "Ask AI" on each finding, an "AI" glyph on Statistics rows (next
        to "+"), "Ask AI" in the Migrations panel, and "Ask AI to review"
        in the notebook. `desktop/src/ai.rs` builds the evidence text from
        what those views already show: the finding's fields and quality,
        the row with up to 20 neighbours, the migration summary and its
        first 30 rows, and the notebook items with their kinds. It never
        reads the raw trace. The request runs on a worker thread
        (`btf_ai::chat::complete` over `NativeTransport`, 3 attempts, a
        120 s timeout each), and a reply to a replaced or closed question
        is dropped.
      - **Default prompts** are embedded with `include_str!`
        (`crates/btf-ai/prompts/*.md`: one system prompt and one per
        action) through `btf_ai::prompts`. `btfviewer version` prints
        their count and a short SHA-256.
      - **Evidence stays visually stronger.** The answer panel is
        floating and non-modal, with a warning-coloured "AI suggestion —
        unverified" banner. Nothing enters the investigation unless the
        user clicks "Keep as hypothesis". A kept answer is a Hypothesis
        with no evidence card (`Investigation::add_ai_suggestion`, title
        prefix `AI suggestion: `, so it survives save, load and export).
        The notebook draws it in muted italics with an outlined bar and
        the badge "AI · unverified". Evidence rows get a solid bar and a
        bold title. A notebook review labels kept answers, so the model
        is not handed them as facts.
      - **Tests:** `ai::tests` covers the evidence text for findings and
        Statistics rows, matching answers to their request, keeping an
        answer only as a hypothesis, and the settings status. One test
        sends a request to a loopback endpoint and checks the model,
        prompts and evidence it receives, and that no auth header is sent
        without a key. There are also prompt-embedding and settings
        round-trip tests. A GUI snapshot (`BTFVIEWER_SNAPSHOT_AI=finding:0`
        against a local mock endpoint) shows the panel with the answer.
- [x] **Trace Compare pages (TODO §14 / §32 "core V1 analysis workflows"):**
      the Compare dialog now has V1's page list instead of four tabs. A
      left rail groups the pages, with row counts: Overview (Changes,
      Summary, All tasks), CPU & Cores (Top Tasks, Core Utilization, Core
      Migrations, Core Paths), Timing (Execution, Blocking, Inter-Arrival, Response),
      and Contention (Preemption, Sync, Mutex).
      - `compare::TaskRow` gained the per-task metrics these pages need:
        inter-arrival max, migration rate, dwell, ping-pongs, cores used,
        total preemption, and mutex wait. They come from the same
        `btf-analysis` rows the Statistics sections use. The `compare`
        JSON report is unchanged.
      - Each task page sorts by the largest |Δ| of its key metric and
        draws paired baseline/candidate bars (blue/amber, scaled to the
        page maximum) in the first column. Core Utilization bars show
        each core's busy %.
      - Page 0 (Changes) keeps "add evidence" to the notebook.
      - `view_models::compare::tests` checks that every page's rows match
        its headers, that sorting is by |Δ|, the bar scaling, and that
        Sync rows come from the summary's Sync section.
- [x] **Tag channel settings (V1 `_tag_settings_menu`,
      `_update_tag_preferences`, `[view] sti_line_style`):** an expanded
      tag row's "More…" pill opens Tag Settings. Every change applies
      immediately.
      - **Controls:** Name (alias, control whitespace flattened, at most
        80 characters, empty restores the channel name), Data format
        with V1's first-sample preview (e.g. `Unsigned integer ·
        0x000003E8 → 1,000`), Chart scale (the log₂ label follows the
        format), and Include zero.
      - **Bulk actions:** "Apply to All Tag Channels" copies everything
        but the alias. "Reset to Default" keeps the alias, as in V1.
      - **Where the alias shows:** the row label and the hover status
        line.
      - **Persistence:** preferences are saved per trace in
        `settings.json` under `tagRepresentations`. The key is V1's
        `trace_` + 16 hex digits of the SHA-256 of the absolute path
        (checked against V1 for the same path), and the value is V1's
        object, so legacy string values like `"log2-uint32"` still
        load. Only customised channels are written, at most 200 traces
        are kept (most recent first), and a trace opened from a
        workspace (no path) is changed for the session only.
      - **Waveform style:** Settings → Layout → Tag waveform chooses
        Step (hold value) or Linear (V1's default). The renderer already
        supported both, but nothing set it before.
      - **Tests:** `state::tests::tag_settings_follow_v1_and_round_trip_as_tag_representations`
        and `settings::tests::tag_prefs_are_kept_per_trace_most_recent_first_and_capped`.
        GUI snapshots checked the dialog, a saved setting, and its
        restore on reopen.
- [x] **Core Migration Heatmap (V1 Migration & Corridor Inspector,
      heatmap view):** Navigate → Core Migration Heatmap… or the palette
      (`analysis.heatmap`). A floating dialog over the analysis scope.
      - `btf_analysis::migration::{migration_heatmap, migration_matrix,
        heatmap_cell_tasks}` follow V1: 32 bins, each `[lo, hi)` with the
        last closed at the scope end; paths `cN→cM` sorted by total;
        the source × destination matrix is the default above 16 cores;
        Top 10 is the default above 8 cores; "Lock bounces only" uses
        `lock_bounce_migration_ns` and is shown only when the trace has
        bounces.
      - `view_models::heatmap` turns counts into colour levels 1–5 (V1's
        sky palette, light and dark), the summary, the selected cell's
        detail (path, window, count, tasks) and the AI evidence.
      - Clicking a cell selects it. "Focus this window" (or a
        double-click) places C1–C2 on the window as one undo step, zooms
        to it, and highlights the task when only one moved. "Migrations
        of cN…" opens the existing Migrations panel for the source core.
        "Ask AI" (when on) sends the busiest paths with their per-bin
        counts.
      - **Tests:** `migration::tests::the_heatmap_bins_core_paths_like_v1`,
        `view_models::heatmap::tests` (levels, selection, focus window,
        matrix, bounce filter) and
        `state::tests::heatmap_focus_places_cursors_on_the_cell_and_highlights_a_lone_task`.
        GUI snapshots on `migration_ping_pong.btf` checked the paths view
        (254 migrations on 12 paths), a selected cell, focus (C1–C2 Δ
        790 µs), and the matrix.
- [x] **AI Assistant conversation (V1 AI assistant panel):** Navigate →
      AI Assistant… or the palette (`ai.assistant`). A floating panel.
      - With AI off it explains how to turn it on, with an "Open
        Settings…" button.
      - With AI on: a question box, four suggested questions, Send and
        Clear. Answers are labelled "AI · unverified" and each can be kept
        as a hypothesis (with its question). Only one question runs at a
        time; a failed one shows the error and is not sent as history.
      - Each question sends `btf_ai::prompts::assistant_request`: the
        system prompt, the new `prompts/assistant.md`, and the trace
        context from `ai::assistant_context` (scope, span, core
        utilization, the 10 busiest tasks, the 8 busiest core paths, up
        to 12 findings and the Statistics summary, clipped to 12,000
        characters), then the last 6 answered exchanges and the question.
        Analysis results only, never the raw trace.
      - The conversation belongs to its trace tab. An answer that
        arrives after a tab switch goes to the tab that asked.
      - **Tests:** `prompts::tests::assistant_request_keeps_the_context_and_recent_turns`
        and `ai::tests::the_assistant_converses_with_context_history_and_keeps_answers_as_hypotheses`.
        A GUI run against a local mock OpenAI-compatible endpoint showed
        the answer and confirmed the request carried the context.
- [x] **Trace Compare additions:**
      - **Core Paths page** (CPU & Cores): migrations per directed core
        path in A and B (`TraceComparison::core_paths`), largest change
        first, with Δ, status and paired bars.
      - **"Ask AI about this"** (when AI is on): new `Action::Compare`
        with `prompts/compare.md`. The evidence is the verdict, the
        warnings, up to 25 significant changes, and the rows of the page
        on show. The answer opens in the usual AI answer panel.
      - **Tests:** `view_models::compare::tests::core_paths_compare_migrations_per_direction`
        and `ai::tests::heatmap_and_compare_questions_carry_their_tables`.
        The embedded prompt count is now 7.
- [x] **Rail buttons for the new tools:** the left activity rail has
      Core Migration Heatmap and Trace Compare (enabled with two or more
      tabs) under the notebook; the right icon rail has AI Assistant under
      Find. Each shows as active while its dialog is open, and the
      heatmap and assistant buttons close their panel when clicked again.
      V1 has no rail glyphs for these, so `gen_icons.py` gained
      `EXTRA_RAIL` (`rail-heatmap`, `rail-compare`) in the same 24-px
      stroke style.
- [x] **AI panel parity with V1 `AiAssistantPanel`:** the floating
      assistant and the separate AI answer dialog are replaced by a
      right-panel "AI" page (`desktop/ui/assistant.slint`, rail icon
      V1 `_RG_AI`, shown only while AI is on). Every "Ask AI" action posts
      a turn into this conversation. With AI off, the palette's AI
      Assistant opens Settings on the AI tab.
      - **Header:** the provider chip ("Preset · Key from $X", "No key
        needed (local)", "Needs $X") and the Local / Cloud privacy chip
        open Settings → AI. The ⋯ menu offers Copy / Save (Markdown) /
        Clear conversation and AI Settings….
      - **Templates** (`btf_ai::templates`): the 17 V1 templates that
        need no tool calls, grouped by V1 intent on the empty landing,
        with V1's applicability rules (cursor region, multi-core,
        finding, two traces) shown as the disabled reason. The three most
        recent sit above the composer (`aiRecentTemplates` in settings),
        and More… lists the rest. Trace Compare compares the active tab
        with the first other tab on the worker.
      - **Turns:** question bubble, answer, `jump:` / `range:` evidence
        links (Jump centres and adds an "AI evidence" annotation, Range
        sets C1–C2 and zooms; times outside the trace are dropped), up to
        three `nextstep:` follow-up buttons, model · time · tokens, and
        "Keep as hypothesis". Stop abandons the pending request; usage
        totals are shown under the composer. Contextual asks now carry
        the trace time range so the model can cite real times.
      - **Not ported:** V1 tool calls with apply / skip / undo,
        Auto-investigate, What-if, Optimize, cost estimates, answer
        language, Mermaid diagrams, notebook collaboration.
      - **Tests:** `templates::tests` (2), the `ai::tests` set for chips,
        status, links, next steps, transcript, template applicability and
        link navigation, and the settings round trip. GUI snapshots
        against a local mock endpoint checked the landing, a template
        answer with links, a finding ask with a Jump link, the Range link,
        both menus, Copy via the clipboard, and the AI-off path.
- [x] **Headless smoke test for every CI platform (prepares TODO §31
      "smoke tests pass", "headless CLI", "Unicode and long paths"):**
      `tests/smoke.sh <btfviewer>` runs `version`; `info` on plain,
      gzip, bzip2 and zip-member traces; `info` and an HTML report from
      a Unicode path longer than 260 characters; findings, migrations,
      Perfetto and compare exports; a software-rendered timeline PNG
      (signature checked); and a clean failure on a missing file. No
      display or GPU needed. The CI `rust` job runs it on Ubuntu, macOS
      and Windows after the release build (`shell: bash`), and
      `make smoke` runs it locally. It passes on macOS arm64 (debug and
      release). The TODO boxes stay open until CI has run on Windows and
      Linux — the Rust workspace is not committed yet, so it never has.
      Writing it found that the CLI panicked with "Broken pipe" when its
      output was cut off (`btfviewer stats x --json | head`). `main.rs`
      now installs a panic hook on the CLI path that exits quietly (0)
      for exactly that panic and passes every other panic to the default
      hook (`tests::only_a_closed_stdout_panic_is_silenced`).
- [x] 611 tests: 609 unit (40 `btf-ai` + 220 `btf-core` + 184
      `btf-analysis` + 52 `btf-report` + 113 `btfviewer` bin) + 2 integration; fmt +
      clippy clean. TODO checkboxes audited against the code on
      2026-10-02 (230 ticked, 15 open).

## Not done (next, in TODO §32's order)

- [x] **Rust CLI command migration.** Done: `info` (text + `--json`),
      `migrations` (CSV), `findings` (text + `--json`, a V2 addition),
      `report --format html|csv|json|both|all`, `health`, `verify`, `compare`.
      (`ai-test` offline and live, `stats --json`, `analyze`, `slice`,
      `perfetto`, `snapshot`, `workspace`, and `verify` are done.)
- [x] **Evidence identity and canonical scope:** findings carry typed,
      stable `EvidenceRef` values into Investigation evidence cards and
      exported reports; UI tests verify navigation survives that handoff.
      `trace::Scope::{Full, Range}` is shared by trace reconstruction,
      Statistics, Findings, reports, CLI windows, and the GUI cursor-scope
      toggle, including cut-slice provenance at both range edges.
- [x] **All golden fixtures seeded (TODO §4, §34):** `smp_migration`,
      `migration_ping_pong`, `preemption`, `priority_inheritance`,
      `mutex_contention`, `queue_activity`, `intervals`, `tags`,
      `lifecycle`, `malformed_lines`, `large_lod`, and `cursor_scope`. Ten
      are V1 `slice` windows of the bundled example traces, each picked
      because its Statistics show the behavior (sources and windows are in
      `tests/README.md`). `malformed_lines` is `tags` with 6 injected bad
      lines, and `large_lod` comes from `tests/traces/gen_large_lod.py`
      (the GUI draws its rows as LOD groups). Goldens come from
      `tests/gen_goldens.sh` (live V1). 14 fixtures pass
      `every_fixture_matches_its_v1_goldens` (info, migrations, report
      with findings, health, Perfetto). `cursor_scope` has its own test that
      blanks only the documented window divergences. The new fixtures found
      four parity bugs, now fixed:
      - `meta` lacked V1's `_skipped_lines` count (bad-timestamp lines);
        `Trace.meta` now carries it, so `info` and Perfetto `btf_meta`
        match.
      - A scoped trace dropped a migration whose next slice starts after
        the window; it now keeps the whole trace's migrations timed
        inside the window, as V1 does (gap after included).
      - Scoped off-CPU gap samples (Blocking table, the blocking finding,
        jitter, plots, compare, and the migrations "Avg gap other") used
        slices the window cut at an edge. V1 only uses gaps between slices
        fully inside the window, so cut slices are now left out
        (`Trace::is_cut_slice`).
      - Documented divergences, kept on purpose: for a window `info`
        reports the window's `time_min`/`time_max` (V1: the whole trace's),
        alongside the existing `summary.tasks` and `sync_objects`
        divergences; `timestamp_skips` is reworded and also counts short
        rows.
      Whole-trace output is unchanged (`stats --json` on 1M events is
      byte-identical).
- [x] **Golden parity harness:**
      `commands::tests::every_fixture_matches_its_v1_goldens` loads every
      seeded trace through the real shared crates and diffs info, migrations,
      Statistics/report, health, and Perfetto against V1 output. Focused
      parser/metric parity tests remain beside their modules; the command is
      documented in `tests/parity/README.md`.
- [ ] Per-domain expected fixtures (`segments.json`, `migrations.json`,
      `intervals.json`, `sync.json`) — V1 has no CLI output that maps 1:1 to
      these; see `tests/README.md` for how to derive them once
      `btf-core`/`btf-analysis` exist.
- [ ] Open TODO items (audited 2026-10-02; the AI, typed-ID,
      compact-event, Compare-page and tag-settings items are done). The
      rest are platform builds, signing, and the WASM de-duplication
      listed below.
- [ ] Larger or not possible on this machine: the Web app using the
      Rust core (WASM) so analysis isn't duplicated; Windows/Linux builds
      and smoke tests; macOS signing/notarization.

## How to resume

1. Read `docs/v1-reference/` before writing more Rust parser code — it's
   the fastest way back into "what must this byte-match."
2. **`btf-analysis` Phase 5 (§8) is complete** (every Timing/Scheduling/
   Synchronization/Application-Events metric ported and golden-verified —
   see "Done" above for the full list and per-metric design notes), and
   **Findings/Evidence (item 7 in the TODO's own §32 migration-order
   checklist) is also complete**: every rule from V1's
   `_build_workflow_analysis_findings` + `append_wcet_anomaly_finding` is
   ported in `btf-analysis::findings`, wired together by
   `analysis_findings`, and golden-verified against a live V1 run on the
   real fixture (exact rule-id order). Two design questions are still
   open (evidence-ref identity; whether a canonical scope/filter type
   needs to land before any rule can take explicit `lo`/`hi` — see "Not
   done" above for both) — revisit only if a future rule genuinely needs
   one, don't design them speculatively.
3. **Rust CLI (item 8) is largely done.** Byte-identical to live V1 on
   every fixture and `tracedata/` trace: `info` (text/`--json`),
   `migrations`, `report --format json`, `slice`, `perfetto`, `health`,
   `verify` (60 comparisons, exit codes included). V2-native (not V1 byte
   parity, by design): `findings`, `report --format html`, `compare`,
   `stats`-section tables in the GUI, `version`. Inputs: plain, gzip, bzip2,
   ZIP (`::member`), and embedded `.btfw`. Live `ai-test --config` and the
   GUI scope toggle are also complete. Remaining CLI work is `snapshot` for
   views other than the timeline.
   Keep verifying against live V1: `tests/gen_goldens.sh`, and a script that
   runs the monolith (`runpy.run_path('builds/btf_viewer.py',
   run_name='v1_lib')` after `import qtstub`) and calls V1 functions directly,
   as done for `health`/`verify`. Write a hand-built test when real output is
   trivial on the available fixtures.
4. Add more golden fixtures (Phase 1) in step with whatever behavior
   you're about to implement (e.g. don't implement a metric against zero
   fixtures that actually exercise it).
5. **The Slint gate is crossed** (2026-09-29, at the user's direction) and
   the GUI is well past the prototype: timeline (task/core views, LOD, STI +
   interval rows, tag waveforms, cursors/marks/undo, Find, Tab cycling, zoom
   gestures), Statistics panel, settings, recent files, sessions, command
   palette. Since 2026-10-01 the window uses the V1 Python desktop layout:
   menu bar, icon toolbar, trace tab, left activity rail (Analysis findings
   and Investigation notebook as dialogs, Help), right panel (Statistics ·
   Marks · Find, Expand report) with its icon rail, and a welcome page.
   Icons are generated from the V1 glyph table by
   `desktop/ui/icons/gen_icons.py`. Next by the TODO's own order: finish the shell
   (tabs, error dialogs, Marks panel, context menu), then Investigation,
   AI, plots, `.btfw` workspaces, and the V1 parity audit. See "Not done"
   for the precise gaps.
