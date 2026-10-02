# Statistics section IDs and metric definitions (V1)

**Source of truth: `STATISTICS.md` / `STATISTICS_zh-TW.md`** (repo root,
~1237 lines) — the existing, actively-maintained, human-authored Statistics
Reference. It is rendered in-app (Desktop: `stats_reference.py` embeds it as
`btf_viewer.hlp`; Web: `StatsReferenceViewer.vue` via an `<iframe srcdoc>`)
and is regenerated from source by `scripts/build_docs_html.py`. Do **not**
duplicate its ~40+ sections and their metric definitions into this
directory — it would immediately go stale relative to the real document.
Read it directly when porting each Statistics section to `btf-analysis`.

Section metadata (id → category, id → title, id → help text) is not only in
that prose doc — it is also structured data in code, which is the more
useful form for a mechanical port:

| Registry | File | Shape |
|---|---|---|
| `STATS_SECTION_HELP` | `btf_viewer_pkg/config.py` | `dict[str, str]` — section id → help text (same content as the `STATISTICS.md` per-section blurb) |
| `stats_section_title(section_id)` | `btf_viewer_pkg/config.py` | function — section id → display title |
| `stats_section_category(section_id)` | `btf_viewer_pkg/config.py` | function — section id → category (`Overview` / `Triage` / `Timing` / `Scheduling` / `Sync` / `Detail`, per TODO §15) |
| `resolve_stats_section_id(raw)` | `btf_viewer_pkg/config.py` | function — normalizes an alias/legacy id to the canonical id (AI tools and the Command Palette both go through this; the Rust `btf-analysis` evidence API should keep exactly one canonical id per section, not re-introduce alias drift) |

## Extracting a golden section list

Rather than hand-transcribing, generate the canonical id/category/title
table straight from the running app when building the Phase-1 golden
fixtures:

```bash
cd BTFViewer
python3 -c "
from btf_viewer_pkg.config import STATS_SECTION_HELP, stats_section_title, stats_section_category
for sid in sorted(STATS_SECTION_HELP):
    print(sid, '|', stats_section_category(sid), '|', stats_section_title(sid))
"
```

Pipe that into `tests/expected/<trace>/statistics.json`'s section-id list
(TODO §4) so the golden fixture and the section registry can never drift
apart silently.

## Evidence-quality wording

See `05-heuristic-disclaimers.md` for the measured/estimated/heuristic
vocabulary `STATISTICS.md` uses, and how it maps onto the Rust
`EvidenceQuality` enum (TODO §8).
