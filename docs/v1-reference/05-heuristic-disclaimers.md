# Heuristic / estimated metric disclaimers (V1)

Verbatim from `STATISTICS.md` (repo root), the sentence every Statistics
reader sees before any metric table:

> Some values are measured directly from recorded events. Others are
> marked as **estimated** or **heuristic**, meaning they are inferred from
> observable events because the trace does not contain an explicit kernel
> event. An estimate is useful evidence, but it is not a guarantee.

V1's vocabulary is a **binary** distinction per metric: *measured directly*
vs. *estimated/heuristic*. TODO §8 asks for a **four-way** enum instead:

```rust
pub enum EvidenceQuality {
    Measured,   // read directly from recorded trace events
    Derived,    // computed from measured values (e.g. a percentile)
    Heuristic,  // inferred where the trace does not directly record the fact
    Configured, // comes from user-supplied configuration, not the trace
}
```

When porting a V1 metric, do not default everything V1 calls "measured" to
`Measured` — check whether it is a raw event read (`Measured`) or a
computed aggregate over raw events (`Derived`, e.g. p95, avg, a rate).
V1's "estimated"/"heuristic" metrics map to `Heuristic`. `Configured` is new
in the TODO's model (no V1 equivalent) — used for values that come from a
threshold/setting the user chose, not from the trace at all (e.g. the
deadline/CPU-budget section's user-supplied deadline value).

## Where "heuristic" appears as a first-class field (not just prose)

`btf_viewer_pkg/ai_case.py` already has an evidence-**strength** concept for
the AI investigation flow — a 0–100 score banded into
`strong / medium-high / medium / weak / insufficient`
(`evidence_quality_band()`). This is a different axis from `EvidenceQuality`
above: it scores *how well-supported a conclusion is*, not *where one
metric's value came from*. Keep both concepts in the Rust port — do not
collapse the AI confidence band into the per-metric `EvidenceQuality` enum,
or vice versa.
