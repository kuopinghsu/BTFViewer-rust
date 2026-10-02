//! Rust BTF parser.
//!
//! Scope, ported from `btf_viewer_pkg/parser.py` (behavior, not implementation):
//! - metadata / timeScale / BTF 2.x validation
//! - task create handling; resume/preempt reconstruction
//! - logical task identity / merge-key handling; core tracking
//! - STI and TICK parsing; migration reconstruction; interval pairing
//! - tag channels; task lifecycle; mutex/semaphore/queue events; priority events
//! - malformed-input diagnostics (line number + reason)
//! - gzip / bz2 / ZIP / `.btfw` container support
//! - file-size guards, archive entry-count guards, compression-bomb protection,
//!   unsafe archive member rejection
//!
//! Requirements: stream input where practical, avoid full-file `Vec<String>`
//! materialization, avoid unnecessary per-line heap allocation, progress
//! callbacks, cancellation. No dependency on `btf-report`, `btf-ai`, or Slint.
//!
//! ## What's implemented so far
//!
//! [`parse_lines`] — the tokenizing pass only (V1's own initial
//! file-reading step in `_parse_btf`): split every line into metadata
//! key/values or a [`RawEvent`], with the exact validation `_parse_btf`
//! applies (numeric timestamp, ≥7 CSV fields, the same 8-comma split
//! cap). Unlike V1's hot loop (which only keeps `T` and `STI` event
//! tuples and silently drops everything else, e.g. `C` / `set_frequency`
//! lines), [`parse_lines`] keeps **every** syntactically valid line
//! regardless of `event_type` — filtering by type belongs to the next
//! pass, not the tokenizer.
//!
//! [`segments::reconstruct_segments`] — V1's own state machine over that
//! `Vec<RawEvent>`: resume/preempt → `Segment`, plus the time-bounds
//! calculation.
//!
//! [`migrations::detect_migrations`] — part of V1's own post-processing:
//! groups those `Segment`s by merge key (logical task identity, ignoring
//! which core they ran on) and records every core change between
//! consecutive slices of the same task.
//!
//! [`sti::build_sti_derived`] — STI/TICK channel routing: interval
//! pairing and tag-channel samples.
//!
//! [`sync::build_sync_object_data`] — mutex/semaphore/queue hold
//! reconstruction and correctness-issue detection.
//!
//! [`lifecycle::task_lifecycle_rows`] — per-task creation/delete/suspend/
//! resume summary rows.
//!
//! [`priority::build_priority_data`] — priority-boost / mutex
//! priority-inheritance episode tracking.
//!
//! Malformed event lines are retained as bounded, non-fatal diagnostics with
//! their physical line number and reason. Container decoding is handled by
//! `format::source` before this tokenizer runs; a plain-text file is fed to
//! [`parse_reader_cancellable`] line by line instead of being read whole.

use crate::format::{is_meta_key, try_parse_btf_int};

pub mod lifecycle;
pub mod migrations;
pub mod priority;
pub mod scheduling;
pub mod segments;
pub mod sti;
pub mod sync;
use crate::trace::Metadata;

/// One raw parsed line from a BTF file, before segment reconstruction.
/// Field names/order mirror `parser.py`'s `RawEvent` dataclass and the BTF
/// CSV column layout: `time,source,src_inst,event_type,target,tgt_inst,event,note`.
///
/// `src_inst` and `tgt_inst` are kept as the raw trimmed column text, not
/// parsed to an integer: V1's own parser reads the line into these columns
/// but never actually interprets them (verified — `parser.py` never
/// indexes the 3rd or 6th CSV column after splitting). Don't assume they
/// are always numeric; a future pass that needs them numerically should
/// use [`crate::format::try_parse_btf_int`] itself and decide what an
/// unparseable value means for that specific use, rather than this
/// tokenizer silently deciding for every caller.
///
/// This is a borrowed view of one row of [`Events`], which stores each
/// column as a 4-byte index into its name table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEvent<'a> {
    pub time: i64,
    pub source: &'a Sym,
    pub src_inst: &'a Sym,
    pub event_type: &'a Sym,
    pub target: &'a Sym,
    pub tgt_inst: &'a Sym,
    pub event: &'a Sym,
    pub note: &'a Sym,
}

/// One stored event: the time plus the seven text columns as indices into
/// [`Events`]' name table (40 bytes, no heap allocation per event).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventRow {
    time: i64,
    columns: [u32; 7],
}

/// The tokenized events of one trace, in file order. Column text is stored
/// once per distinct value in a name table shared by every row.
#[derive(Debug, Clone, Default)]
pub struct Events {
    rows: Vec<EventRow>,
    names: Vec<Sym>,
    index: std::collections::HashMap<Sym, u32>,
}

impl PartialEq for Events {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Eq for Events {}

impl Events {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            rows: Vec::with_capacity(capacity),
            ..Self::default()
        }
    }

    fn name_id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.index.get(s) {
            return i;
        }
        let i = u32::try_from(self.names.len()).expect("fewer than 2^32 distinct column values");
        let sym = Sym::from(s);
        self.names.push(sym.clone());
        self.index.insert(sym, i);
        i
    }

    /// Appends an event from its time and its seven text columns
    /// (`source, src_inst, event_type, target, tgt_inst, event, note`).
    pub fn push(&mut self, time: i64, columns: [&str; 7]) {
        let columns = columns.map(|c| self.name_id(c));
        self.rows.push(EventRow { time, columns });
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn view(&self, row: &EventRow) -> RawEvent<'_> {
        let n = |i: usize| &self.names[row.columns[i] as usize];
        RawEvent {
            time: row.time,
            source: n(0),
            src_inst: n(1),
            event_type: n(2),
            target: n(3),
            tgt_inst: n(4),
            event: n(5),
            note: n(6),
        }
    }

    /// The time of the `i`-th event, without resolving its columns.
    pub fn time(&self, i: usize) -> i64 {
        self.rows[i].time
    }

    fn type_id(&self, event_type: &str) -> Option<u32> {
        self.index.get(event_type).copied()
    }

    /// Indices of the events whose `event_type` is `event_type`, in order.
    /// Rows are matched by name ID, so other rows are never resolved.
    pub fn indices_of_type<'a>(&'a self, event_type: &str) -> impl Iterator<Item = usize> + 'a {
        let id = self.type_id(event_type);
        self.rows
            .iter()
            .enumerate()
            .filter(move |(_, row)| Some(row.columns[2]) == id)
            .map(|(i, _)| i)
    }

    /// The events whose `event_type` is `event_type`, in order.
    pub fn of_type<'a>(&'a self, event_type: &str) -> impl Iterator<Item = RawEvent<'a>> + 'a {
        let id = self.type_id(event_type);
        self.rows
            .iter()
            .filter(move |row| Some(row.columns[2]) == id)
            .map(move |row| self.view(row))
    }

    /// The `i`-th event. Panics when out of range, like slice indexing.
    pub fn get(&self, i: usize) -> RawEvent<'_> {
        self.view(&self.rows[i])
    }

    pub fn iter(&self) -> EventIter<'_> {
        EventIter {
            events: self,
            rows: self.rows.iter(),
        }
    }

    /// Keeps only the events `keep` accepts, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(RawEvent<'_>) -> bool) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.retain(|row| keep(self.view(row)));
        self.rows = rows;
    }

    /// Moves every row of `other` (re-indexing its names) after this one's.
    pub fn append(&mut self, other: &Events) {
        self.rows.reserve(other.len());
        for e in other.iter() {
            self.push(
                e.time,
                [
                    e.source,
                    e.src_inst,
                    e.event_type,
                    e.target,
                    e.tgt_inst,
                    e.event,
                    e.note,
                ]
                .map(|s| &**s),
            );
        }
    }
}

/// Iterator over [`Events`] in file order.
#[derive(Debug, Clone)]
pub struct EventIter<'a> {
    events: &'a Events,
    rows: std::slice::Iter<'a, EventRow>,
}

impl<'a> Iterator for EventIter<'a> {
    type Item = RawEvent<'a>;

    fn next(&mut self) -> Option<RawEvent<'a>> {
        self.rows.next().map(|row| self.events.view(row))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.rows.size_hint()
    }
}

impl DoubleEndedIterator for EventIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.rows.next_back().map(|row| self.events.view(row))
    }
}

impl ExactSizeIterator for EventIter<'_> {}

impl<'a> IntoIterator for &'a Events {
    type Item = RawEvent<'a>;
    type IntoIter = EventIter<'a>;

    fn into_iter(self) -> EventIter<'a> {
        self.iter()
    }
}

/// Column text shared between events: a trace repeats a few hundred
/// distinct names and event kinds millions of times, so each distinct
/// value is stored once.
pub type Sym = std::sync::Arc<str>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseDiagnostic {
    pub line_number: usize,
    pub reason: &'static str,
}

/// Result of the tokenizing pass over a whole file's text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedLines {
    pub meta: Metadata,
    pub events: Events,
    /// Lines that had ≥7 CSV fields but an unparseable (non-numeric)
    /// timestamp in the first column — counted, not fatal. Mirrors
    /// `_skipped_lines` in `parser.py`, which reports this count in the
    /// trace's metadata rather than aborting the parse.
    pub skipped_lines: usize,
    /// Total malformed non-comment event rows. This includes V1's timestamp
    /// skips and short rows; only the first [`MAX_PARSE_DIAGNOSTICS`] retain
    /// line-level details.
    pub malformed_lines: usize,
    /// Every malformed non-comment event line, including short rows that V1
    /// silently ignored. Diagnostics never make parsing fatal and never retain
    /// the source text, so hostile lines cannot inflate memory a second time.
    pub diagnostics: Vec<ParseDiagnostic>,
    /// Set by [`crate::trace::scope_events`]: the `(lo, hi)` window this
    /// tokenized input was restricted to. `None` for an ordinary parse.
    pub scope: Option<(i64, i64)>,
    /// `(task, core)` of slices [`crate::trace::scope_events`] cut at the
    /// window's low / high edge (synthesized `resume` / `preempt`).
    pub cut_at_lo: Vec<(Sym, Sym)>,
    pub cut_at_hi: Vec<(Sym, Sym)>,
    /// Set by [`crate::trace::scope_events`]: the whole trace's migrations
    /// at a time inside the window. A migration whose next slice starts
    /// after the window still counts there, as in V1.
    pub scoped_migrations: Option<Vec<migrations::Migration>>,
}

/// Maximum number of `,`-splits applied to an event line (9 fields max);
/// mirrors `parser.py`'s `line.split(",", 8)`. A field beyond the 9th is
/// never reached by any V1 code path, so this tokenizer does not preserve
/// it either — verify against `parser.py` again if a future BTF revision
/// widens the column count.
const MAX_CSV_SPLITS: usize = 8;
pub const MAX_PARSE_DIAGNOSTICS: usize = 256;

/// Tokenizes BTF file text into metadata and raw event lines (V1's
/// `_parse_btf` own initial file-reading step). Does not reconstruct
/// segments, migrations, or any other higher-level structure — see the
/// module docs.
///
/// `text` is the whole file's contents; callers doing real I/O should read
/// (and decompress, for a compressed container) before calling this,
/// keeping this function allocation-light and testable without file I/O.
pub fn parse_lines(text: &str) -> ParsedLines {
    parse_lines_cancellable(text, |_| true).expect("never cancelled")
}

/// Lines between [`parse_lines_cancellable`] progress reports.
const PROGRESS_EVERY_LINES: usize = 16 * 1024;

/// [`parse_lines`] that reports the fraction of `text` consumed (0..1)
/// every few thousand lines; `None` when `progress` returns false
/// (cancelled).
pub fn parse_lines_cancellable(
    text: &str,
    mut progress: impl FnMut(f64) -> bool,
) -> Option<ParsedLines> {
    // One event per line at most: sizing up front avoids the doubling
    // growth that would briefly hold two copies of a large trace.
    let mut tokenizer = Tokenizer::new(text.bytes().filter(|&b| b == b'\n').count() + 1);
    for (line_index, line) in text.lines().enumerate() {
        if line_index % PROGRESS_EVERY_LINES == 0 {
            let done = line.as_ptr() as usize - text.as_ptr() as usize;
            if !progress(done as f64 / text.len().max(1) as f64) {
                return None;
            }
        }
        tokenizer.line(line_index, line);
    }
    Some(tokenizer.finish())
}

/// [`parse_lines_cancellable`] reading `reader` one line at a time, so the
/// file's text is never held whole. `total_bytes` (the input's length, when
/// known) drives the progress fraction and the up-front event capacity.
/// Invalid UTF-8 is replaced per line, which gives the same text as
/// replacing it over the whole file: a line break never sits inside a
/// UTF-8 sequence.
pub fn parse_reader_cancellable(
    mut reader: impl std::io::BufRead,
    total_bytes: u64,
    mut progress: impl FnMut(f64) -> bool,
) -> std::io::Result<Option<ParsedLines>> {
    let sample = reader.fill_buf()?;
    let sample_lines = sample.iter().filter(|&&b| b == b'\n').count() + 1;
    let estimate = total_bytes as f64 * sample_lines as f64 / sample.len().max(1) as f64;
    let mut tokenizer = Tokenizer::new((estimate * 1.05) as usize + 16);
    let mut buf = Vec::new();
    let mut done = 0u64;
    let mut line_index = 0usize;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if line_index % PROGRESS_EVERY_LINES == 0
            && !progress(done as f64 / total_bytes.max(1) as f64)
        {
            return Ok(None);
        }
        done += n as u64;
        let bytes = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        tokenizer.line(line_index, &String::from_utf8_lossy(bytes));
        line_index += 1;
    }
    Ok(Some(tokenizer.finish()))
}

/// The per-line state of the tokenizing pass, shared by the in-memory and
/// streaming entry points.
struct Tokenizer {
    meta: Metadata,
    events: Events,
    skipped_lines: usize,
    malformed_lines: usize,
    diagnostics: Vec<ParseDiagnostic>,
}

impl Tokenizer {
    fn new(capacity: usize) -> Self {
        Self {
            meta: Metadata::default(),
            events: Events::with_capacity(capacity),
            skipped_lines: 0,
            malformed_lines: 0,
            diagnostics: Vec::new(),
        }
    }

    fn line(&mut self, line_index: usize, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if let Some(rest) = line.strip_prefix('#') {
            parse_meta_line(rest.trim_start(), &mut self.meta);
            return;
        }
        if parse_event_line(line, &mut self.events) {
            return;
        }
        self.malformed_lines += 1;
        // Only an unparseable timestamp counts as "skipped" in V1 (a line
        // with <7 fields is silently ignored, no counter) — reproduced in
        // parse_event_line via the return value, but we need to know
        // *which* case happened to count correctly.
        let reason = if has_enough_fields(line) {
            self.skipped_lines += 1;
            "unparseable timestamp"
        } else {
            "fewer than 7 CSV fields"
        };
        if self.diagnostics.len() < MAX_PARSE_DIAGNOSTICS {
            self.diagnostics.push(ParseDiagnostic {
                line_number: line_index + 1,
                reason,
            });
        }
    }

    fn finish(self) -> ParsedLines {
        ParsedLines {
            meta: self.meta,
            events: self.events,
            skipped_lines: self.skipped_lines,
            malformed_lines: self.malformed_lines,
            diagnostics: self.diagnostics,
            scope: None,
            cut_at_lo: Vec::new(),
            cut_at_hi: Vec::new(),
            scoped_migrations: None,
        }
    }
}

/// `#key value` — records `key` into `meta` (canonicalizing `timeScale`'s
/// casing) iff `key` matches the BTF metadata-key grammar and the line has
/// a value. A key-only comment line (no space) or an invalid key is
/// silently ignored, matching `parser.py`.
fn parse_meta_line(stripped: &str, meta: &mut Metadata) {
    let Some((key, value)) = stripped.split_once(' ') else {
        return;
    };
    if !is_meta_key(key) {
        return;
    }
    let value = value.trim().to_string();
    if key.eq_ignore_ascii_case("timescale") {
        meta.insert("timeScale", value);
    } else {
        meta.insert(key, value);
    }
}

fn has_enough_fields(line: &str) -> bool {
    line.splitn(MAX_CSV_SPLITS + 1, ',').count() >= 7
}

/// Splits one CSV event line and validates it the way `parser.py` does:
/// ≥7 fields, and a numeric first column, appending it to `events`.
/// Returns `false` for either failure — the caller distinguishes "too few fields" (silently ignored)
/// from "bad timestamp" (`skipped_lines` counter) since only the latter is
/// user-visible in V1.
fn parse_event_line(line: &str, events: &mut Events) -> bool {
    let mut parts = [""; MAX_CSV_SPLITS + 1];
    let mut count = 0;
    for (slot, field) in parts.iter_mut().zip(line.splitn(MAX_CSV_SPLITS + 1, ',')) {
        *slot = field;
        count += 1;
    }
    if count < 7 {
        return false;
    }
    let Some(time) = try_parse_btf_int(parts[0].trim()) else {
        return false;
    };
    events.push(time, [1, 2, 3, 4, 5, 6, 7].map(|i| parts[i].trim()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "\
#version 2.2.0
#creator FreeRTOS trace logger
#creationDate 2026-09-13T06:13:44Z
#timeScale us
";

    #[test]
    fn parses_metadata_header() {
        let parsed = parse_lines(HEADER);
        assert_eq!(parsed.meta.get("version"), Some("2.2.0"));
        assert_eq!(parsed.meta.get("creator"), Some("FreeRTOS trace logger"));
        assert_eq!(
            parsed.meta.get("creationDate"),
            Some("2026-09-13T06:13:44Z")
        );
        assert_eq!(parsed.meta.time_scale(), "us");
        assert!(parsed.events.is_empty());
        assert_eq!(parsed.skipped_lines, 0);
    }

    #[test]
    fn timescale_key_is_case_insensitive_but_canonicalized() {
        let parsed = parse_lines("#timescale ms\n");
        assert_eq!(parsed.meta.fields.len(), 1);
        assert_eq!(parsed.meta.time_scale(), "ms");
    }

    #[test]
    fn missing_timescale_defaults_to_ns() {
        assert_eq!(Metadata::default().time_scale(), "ns");
    }

    #[test]
    fn parses_a_real_event_line() {
        // The 2nd content line of tests/traces/smp_basic.btf, verbatim.
        let parsed = parse_lines("1013196,Core_0,0,C,Core_0,0,set_frequency,20000000\n");
        assert_eq!(parsed.events.len(), 1);
        let ev = parsed.events.get(0);
        assert_eq!(ev.time, 1_013_196);
        assert_eq!(&**ev.source, "Core_0");
        assert_eq!(&**ev.event_type, "C");
        assert_eq!(&**ev.target, "Core_0");
        assert_eq!(&**ev.event, "set_frequency");
        assert_eq!(&**ev.note, "20000000");
        assert_eq!(parsed.skipped_lines, 0);
    }

    #[test]
    fn events_store_compact_rows_over_one_shared_name_table() {
        assert_eq!(std::mem::size_of::<EventRow>(), 40);
        let parsed = parse_lines(
            "100,Core_0,0,T,A,0,resume,\n200,Core_0,0,T,A,0,preempt,\n300,Core_1,0,T,A,0,resume,\n",
        );
        assert_eq!(parsed.events.len(), 3);
        // Core_0, 0, T, A, resume, "", preempt, Core_1.
        assert_eq!(parsed.events.names.len(), 8);
        let (a, b) = (parsed.events.get(0), parsed.events.get(2));
        assert!(Sym::ptr_eq(a.target, b.target));
        assert_eq!(parsed.events.iter().next_back().map(|e| e.time), Some(300));
    }

    #[test]
    fn line_with_too_few_fields_is_silently_ignored_not_counted_as_skipped() {
        let parsed = parse_lines("1,2,3,4,5,6\n"); // only 6 fields
        assert!(parsed.events.is_empty());
        assert_eq!(parsed.skipped_lines, 0);
        assert_eq!(
            parsed.diagnostics,
            [ParseDiagnostic {
                line_number: 1,
                reason: "fewer than 7 CSV fields"
            }]
        );
    }

    #[test]
    fn unparseable_timestamp_increments_skipped_lines() {
        let parsed = parse_lines("not-a-number,Core_0,0,T,Task,0,resume,\n");
        assert!(parsed.events.is_empty());
        assert_eq!(parsed.skipped_lines, 1);
        assert_eq!(parsed.diagnostics[0].line_number, 1);
        assert_eq!(parsed.diagnostics[0].reason, "unparseable timestamp");
    }

    #[test]
    fn diagnostics_report_physical_line_numbers_without_storing_hostile_text() {
        let parsed = parse_lines("#version 2.2\n\nshort\nbad,Core_0,0,T,Task,0,resume,\n");
        assert_eq!(parsed.diagnostics.len(), 2);
        assert_eq!(parsed.diagnostics[0].line_number, 3);
        assert_eq!(parsed.diagnostics[1].line_number, 4);
    }

    #[test]
    fn diagnostic_storage_is_bounded_but_the_total_is_exact() {
        let text = "short\n".repeat(MAX_PARSE_DIAGNOSTICS + 44);
        let parsed = parse_lines(&text);
        assert_eq!(parsed.malformed_lines, 300);
        assert_eq!(parsed.diagnostics.len(), MAX_PARSE_DIAGNOSTICS);
        assert_eq!(parsed.diagnostics.last().unwrap().line_number, 256);
    }

    #[test]
    fn a_tenth_field_is_dropped_not_absorbed_into_note() {
        // split(",", 8) semantics: maxsplit=8 splits only the first 8 commas,
        // so index 7 ("note") is the plain 8th field and anything from the
        // 9th comma onward lands in the unread 9th element (index 8), not
        // appended to note. Verified against Python's actual
        // `"...".split(",", 8)` behavior, not assumed.
        let parsed = parse_lines("1,Core_0,0,T,Task,0,resume,note,with,commas\n");
        assert_eq!(&**parsed.events.get(0).note, "note");
    }

    #[test]
    fn blank_and_whitespace_only_lines_are_skipped() {
        let parsed = parse_lines("\n   \n\t\n");
        assert!(parsed.events.is_empty());
        assert_eq!(parsed.skipped_lines, 0);
    }

    #[test]
    fn comment_line_without_a_value_is_ignored() {
        let parsed = parse_lines("#justakey\n");
        assert!(parsed.meta.fields.is_empty());
    }

    #[test]
    fn invalid_meta_key_is_ignored() {
        // "has,comma" is not a valid meta key (comma is outside [\w.-]).
        let parsed = parse_lines("#has,comma value\n");
        assert!(parsed.meta.fields.is_empty());
    }

    #[test]
    fn meta_value_may_itself_contain_spaces() {
        let parsed = parse_lines("#creator FreeRTOS trace logger\n");
        assert_eq!(parsed.meta.get("creator"), Some("FreeRTOS trace logger"));
    }

    #[test]
    fn progress_rises_to_the_end_and_false_cancels() {
        let line = "100,Core_0,0,T,A,0,resume,\n";
        let text = line.repeat(PROGRESS_EVERY_LINES * 3 + 5);
        let mut seen = Vec::new();
        let parsed = parse_lines_cancellable(&text, |f| {
            seen.push(f);
            true
        })
        .unwrap();
        assert_eq!(parsed.events.len(), PROGRESS_EVERY_LINES * 3 + 5);
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0], 0.0);
        assert!(seen.windows(2).all(|w| w[0] < w[1]) && seen[3] < 1.0);
        let mut calls = 0;
        assert!(parse_lines_cancellable(&text, |_| {
            calls += 1;
            calls < 2
        })
        .is_none());
        assert_eq!(calls, 2, "stops at the first refusal");
    }
}
