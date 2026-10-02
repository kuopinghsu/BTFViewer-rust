//! CSV cell formatting shared by every CSV export (`migrations`, and
//! later `report --format csv` / `compare --format csv`). Behavioral
//! reference: `btf_viewer_pkg/cli.py`'s `_csv_sanitize_cell` /
//! `_trim_time_pad` / `_compare_csv_cell`.

mod statistics;

pub use statistics::statistics_csv;

use btf_analysis::scheduling::{task_migration_rows, web_time_or_dash};
use btf_core::trace::Trace;

use crate::time::trim_time_pad;

/// One CSV cell's value before formatting — kept as a small enum rather
/// than a bare `String` because V1's own formula-injection guard
/// (`_csv_sanitize_cell`) only ever applies to genuine Python `str`
/// values; an `int` can never start with `=`/`+`/`-`/`@`/tab/CR, so it
/// always skips that check. Modeling the distinction here (instead of
/// stringifying every cell up front) keeps that V1 behavior exact rather
/// than accidentally guarding a number that happens to render with a
/// leading `-` (a negative count, say) the way a blanket string check
/// would.
#[derive(Debug, Clone, PartialEq)]
pub enum CsvCell {
    Str(String),
    Int(i64),
}

/// Characters that make a spreadsheet (Excel/Sheets) interpret a cell as
/// a formula on open (CWE-1236) — port of `_CSV_FORMULA_LEAD_CHARS`.
const CSV_FORMULA_LEAD_CHARS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// Port of `_csv_sanitize_cell`'s string branch: prefix with `'` when the
/// value starts with a formula-injection character, forcing spreadsheet
/// text interpretation.
fn sanitize_str(s: &str) -> String {
    if s.starts_with(CSV_FORMULA_LEAD_CHARS) {
        format!("'{s}")
    } else {
        s.to_string()
    }
}

/// Port of `_compare_csv_cell`: sanitize (string cells only), trim
/// formatted-time padding (every cell, a no-op on anything that isn't a
/// `"<number> <unit>"` string), then CSV-quote (doubling embedded quotes)
/// when the result contains a comma, quote, or newline.
pub fn compare_csv_cell(cell: &CsvCell) -> String {
    let sanitized = match cell {
        CsvCell::Str(s) => sanitize_str(s),
        CsvCell::Int(i) => i.to_string(),
    };
    let trimmed = trim_time_pad(&sanitized);
    if trimmed.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", trimmed.replace('"', "\"\""))
    } else {
        trimmed
    }
}

/// Joins one CSV row from already-built [`CsvCell`]s — port of
/// `",".join(_compare_csv_cell(c) for c in row)`.
pub fn csv_row(cells: &[CsvCell]) -> String {
    cells
        .iter()
        .map(compare_csv_cell)
        .collect::<Vec<_>>()
        .join(",")
}

/// `1234567` → `1,234,567`.
pub(crate) fn group_digits(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Header row of the "Core Migrations" CSV — port of
/// `_build_migrations_csv`'s literal header.
const MIGRATIONS_CSV_HEADER: &str = "Task,Migrations,Migr rate,Avg dwell,Core count,\
Primary core,Primary %,Ping-pong,STI near,Avg gap after,Avg gap other";

/// The whole-trace "Core Migrations" table as CSV text (header + one
/// line per migrated task, `\n`-terminated) — port of
/// `_build_migrations_csv` with `lo`/`hi` unset. Every cell goes through
/// [`compare_csv_cell`] exactly like V1's own export, formula guard and
/// time-padding trim included.
pub fn migrations_csv(trace: &Trace) -> String {
    let scale = trace.meta.time_scale();
    let mut lines = vec![MIGRATIONS_CSV_HEADER.to_string()];
    for row in task_migration_rows(trace) {
        lines.push(csv_row(&[
            CsvCell::Str(row.label.clone()),
            CsvCell::Int(row.migration_count as i64),
            CsvCell::Str(row.rate_label()),
            CsvCell::Str(row.dwell_label(scale)),
            CsvCell::Int(row.core_count as i64),
            CsvCell::Str(row.primary_core.clone()),
            CsvCell::Str(format!("{:.1}", row.primary_pct)),
            CsvCell::Int(row.ping_pong_count as i64),
            CsvCell::Int(row.sti_near_count as i64),
            CsvCell::Str(web_time_or_dash(row.avg_gap_after_tu, scale)),
            CsvCell::Str(web_time_or_dash(row.avg_gap_other_tu, scale)),
        ]));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_never_get_the_formula_guard_even_with_a_leading_minus() {
        assert_eq!(compare_csv_cell(&CsvCell::Int(-5)), "-5");
    }

    #[test]
    fn strings_starting_with_a_formula_lead_char_get_prefixed() {
        assert_eq!(
            compare_csv_cell(&CsvCell::Str("=SUM(A1)".to_string())),
            "'=SUM(A1)"
        );
        assert_eq!(
            compare_csv_cell(&CsvCell::Str("-Task".to_string())),
            "'-Task"
        );
        assert_eq!(
            compare_csv_cell(&CsvCell::Str("Producer[1]".to_string())),
            "Producer[1]"
        );
    }

    #[test]
    fn the_dash_placeholder_gets_the_formula_guard_like_v1_does() {
        // A real V1 quirk, not fixed: "-" is a valid `_migration_rows`
        // placeholder for "no gap samples," but it also starts with a
        // formula-lead character, so V1's own CSV export emits "'-" for
        // it — reproduced here, not corrected.
        assert_eq!(compare_csv_cell(&CsvCell::Str("-".to_string())), "'-");
    }

    #[test]
    fn a_formatted_time_string_gets_trimmed_before_the_quote_check() {
        assert_eq!(
            compare_csv_cell(&CsvCell::Str("945.000 \u{b5}s".to_string())),
            "945 \u{b5}s"
        );
    }

    #[test]
    fn a_cell_containing_a_comma_gets_quoted_with_doubled_inner_quotes() {
        assert_eq!(
            compare_csv_cell(&CsvCell::Str("a, \"b\"".to_string())),
            "\"a, \"\"b\"\"\""
        );
    }

    #[test]
    fn csv_row_joins_cells_with_commas() {
        assert_eq!(
            csv_row(&[
                CsvCell::Str("Producer[1]".to_string()),
                CsvCell::Int(3),
                CsvCell::Str("50.0".to_string()),
            ]),
            "Producer[1],3,50.0"
        );
    }

    #[test]
    fn statistics_export_is_bom_crlf_safe_and_uses_shared_sections() {
        let trace =
            Trace::from_text("100,Core_0,0,T,=Task,0,resume,\n150,Core_0,0,T,=Task,0,preempt,\n");
        let bytes = statistics_csv(&trace, "trace,one.btf");
        assert!(bytes.starts_with(&[0xef, 0xbb, 0xbf]));
        let text = std::str::from_utf8(&bytes[3..]).unwrap();
        assert!(text.contains("Trace file,\"trace,one.btf\"\r\n"));
        assert!(text.contains("Execution Time Per Slice\r\n"));
        assert!(text.contains("'=Task"));
        assert!(!text.replace("\r\n", "").contains('\n'));
    }
}
