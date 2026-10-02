//! Cross-checks [`btf_core::parser::parse_lines`] against the golden fixture
//! at `../../../tests/traces/smp_basic.btf` and its V1-generated expected
//! output at `../../../tests/expected/smp_basic/trace_model.json` (see
//! `../../../tests/README.md` for how that fixture was produced).
//!
//! Only `meta` is cross-checked here — the golden JSON's `summary` counts
//! (segments, sti_events, migrations, …) are *post-segment-reconstruction*
//! numbers that don't exist yet (`parse_lines` is only V1's own initial
//! file-reading/tokenizing pass; see `btf_core::parser`'s module docs).
//! Extend this test once segment reconstruction is wired in here, instead
//! of loosely approximating those counts from raw line counts now.
//!
//! Hardcodes the expected values (rather than parsing the JSON at test
//! time) to avoid adding a JSON-parsing dependency to this early,
//! deliberately dependency-free crate. If `trace_model.json` is
//! regenerated, update the constants below to match — don't let this test
//! silently drift from the fixture it names in its own doc comment.

use std::path::PathBuf;

use btf_core::parser::parse_lines;

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces/smp_basic.btf")
}

#[test]
fn metadata_matches_v1_trace_model_json() {
    let path = fixture_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));

    let parsed = parse_lines(&text);

    // From tests/expected/smp_basic/trace_model.json's "meta" object.
    assert_eq!(parsed.meta.get("version"), Some("2.2.0"));
    assert_eq!(parsed.meta.get("creator"), Some("FreeRTOS trace logger"));
    assert_eq!(
        parsed.meta.get("creationDate"),
        Some("2026-09-13T06:13:44Z")
    );
    assert_eq!(parsed.meta.time_scale(), "us");

    // A real, well-formed trace should tokenize every non-header line and
    // never hit the "unparseable timestamp" counter.
    assert_eq!(
        parsed.skipped_lines, 0,
        "no line in this trace should fail to parse"
    );
    assert!(
        parsed.events.len() > 9_000,
        "expected several thousand raw event lines, got {}",
        parsed.events.len()
    );

    // The file's first two data lines, spot-checked verbatim (see
    // tests/traces/smp_basic.btf) — catches an off-by-one in field mapping
    // that a pure count check would miss.
    assert_eq!(parsed.events.get(0).time, 1_013_196);
    assert_eq!(&**parsed.events.get(0).source, "Core_0");
    assert_eq!(&**parsed.events.get(0).event, "set_frequency");
    assert_eq!(&**parsed.events.get(1).source, "Core_1");
}

#[test]
fn compressed_and_plain_fixtures_agree_once_decompressed() {
    // tests/README.md documents that compressed_trace.btf.gz is the exact
    // same trace, still gzipped. `btf_core::format::gzip::decompress` is a
    // real, from-scratch gzip/DEFLATE decoder now (see its own module
    // docs) — this is no longer a skippable placeholder check.
    let gz_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/traces/compressed_trace.btf.gz");
    let gz_bytes = std::fs::read(&gz_path)
        .unwrap_or_else(|e| panic!("failed to read golden fixture {gz_path:?}: {e}"));
    let decompressed = btf_core::format::gzip::decompress(&gz_bytes)
        .unwrap_or_else(|e| panic!("failed to decompress {gz_path:?}: {e}"));
    let decompressed_text = String::from_utf8(decompressed)
        .unwrap_or_else(|e| panic!("decompressed {gz_path:?} was not valid UTF-8: {e}"));

    let plain = std::fs::read_to_string(fixture_path()).expect("read smp_basic.btf");
    assert_eq!(decompressed_text, plain);
    assert_eq!(parse_lines(&decompressed_text), parse_lines(&plain));
}
