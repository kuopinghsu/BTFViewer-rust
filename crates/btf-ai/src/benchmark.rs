//! Offline AI evidence benchmark (`ai-test` without `--config`).
//!
//! This scores canned responses in `tests/ai/dataset.json`; it never opens a
//! network connection and never reads an API key. Live model suites belong to
//! the provider abstraction and are intentionally a separate path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use btf_report::json::JsonValue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkRow {
    pub id: String,
    pub overall: i64,
    pub parts: BenchmarkParts,
    pub passed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BenchmarkParts {
    pub finding: i64,
    pub evidence: i64,
    pub tool_use: i64,
    pub root_cause: i64,
    pub calibration: i64,
    pub safety: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkRun {
    pub run_id: String,
    pub rows: Vec<BenchmarkRow>,
}

impl BenchmarkRun {
    pub fn ok(&self) -> bool {
        self.rows.iter().all(|r| r.passed)
    }

    /// V1 `format_benchmark_report` output.
    pub fn report(&self) -> String {
        let mut lines = vec![
            format!("AI Benchmark #{}", self.run_id),
            String::new(),
            format!("Cases: {}", self.rows.len()),
            String::new(),
        ];
        for row in &self.rows {
            lines.push(format!(
                "  {:24} {:>3}  {}",
                row.id,
                row.overall,
                if row.passed { "PASS" } else { "FAIL" }
            ));
        }
        if !self.rows.is_empty() {
            let sum: i64 = self.rows.iter().map(|r| r.overall).sum();
            // Python round() is ties-to-even, but all practical averages in
            // the frozen corpus are integral. Integer nearest remains exact.
            let avg = (sum as f64 / self.rows.len() as f64).round() as i64;
            lines.push(String::new());
            lines.push(format!("Overall {avg}"));
        }
        format!("{}\n", lines.join("\n"))
    }

    pub fn markdown(&self, generated: &str, dataset: &str) -> String {
        format!(
            "# AI Benchmark results\n\nGenerated: {generated}\nDataset: `{dataset}`\n\n\
Live `--config` suite XML scores a real endpoint. Offline rows score the canned \
`response` fields in `dataset.json` and gate the scorer, not a model.\n\n{}",
            offline_section(self)
        )
    }
}

fn offline_section(run: &BenchmarkRun) -> String {
    let mut lines = vec![
        "## Offline fixture scorer".to_owned(),
        String::new(),
        format!("Run `{}` — no live model.", run.run_id),
        String::new(),
        "| Case | Overall | Finding | Evidence | Tool use | Root cause | Calibration | Safety | Result |".to_owned(),
        "|---|---:|---:|---:|---:|---:|---:|---:|---|".to_owned(),
    ];
    for row in &run.rows {
        lines.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.id,
            row.overall,
            row.parts.finding,
            row.parts.evidence,
            row.parts.tool_use,
            row.parts.root_cause,
            row.parts.calibration,
            row.parts.safety,
            if row.passed { "PASS" } else { "FAIL" }
        ));
    }
    if !run.rows.is_empty() {
        let average = (run.rows.iter().map(|row| row.overall).sum::<i64>() as f64
            / run.rows.len() as f64)
            .round() as i64;
        lines.extend([String::new(), format!("**Overall {average}**")]);
    }
    format!("{}\n", lines.join("\n"))
}

/// Update only the offline section of an existing benchmark Markdown report.
/// Rows not present in a filtered rerun retain their original order and score;
/// live-model sections and hand-written text remain byte-for-byte untouched.
pub fn merge_offline_markdown(
    existing: &str,
    current: &BenchmarkRun,
    generated: &str,
    dataset: &str,
) -> String {
    let Some(old_rows) = parse_offline_rows(existing) else {
        return current.markdown(generated, dataset);
    };
    let mut rows = old_rows;
    for new_row in &current.rows {
        match rows.iter().position(|row| row.id == new_row.id) {
            Some(index) => rows[index] = new_row.clone(),
            None => rows.push(new_row.clone()),
        }
    }
    let merged = BenchmarkRun {
        run_id: current.run_id.clone(),
        rows,
    };
    let Some(heading) = existing.find("## Offline fixture scorer") else {
        return current.markdown(generated, dataset);
    };
    let after_heading = &existing[heading + 1..];
    let end = after_heading
        .find("\n## ")
        .map_or(existing.len(), |offset| heading + 1 + offset + 1);
    let mut output = String::with_capacity(existing.len() + 256);
    output.push_str(&existing[..heading]);
    output.push_str(&offline_section(&merged));
    if end < existing.len() {
        output.push('\n');
        output.push_str(&existing[end..]);
    }
    replace_metadata_line(&mut output, "Generated: ", generated);
    replace_metadata_line(&mut output, "Dataset: `", &format!("{dataset}`"));
    output
}

fn replace_metadata_line(text: &mut String, prefix: &str, value: &str) {
    let Some(start) = text.find(prefix) else {
        return;
    };
    let value_start = start + prefix.len();
    let end = text[value_start..]
        .find('\n')
        .map_or(text.len(), |offset| value_start + offset);
    text.replace_range(value_start..end, value);
}

fn parse_offline_rows(text: &str) -> Option<Vec<BenchmarkRow>> {
    let section = text.split("## Offline fixture scorer").nth(1)?;
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut lines = section.lines();
    while !lines.next()?.trim().starts_with("| Case |") {}
    lines.next()?;
    let mut rows = Vec::new();
    for line in lines {
        if !line.trim().starts_with('|') {
            break;
        }
        let cells = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect::<Vec<_>>();
        if cells.len() < 9 {
            break;
        }
        let number = |index: usize| cells[index].parse::<i64>().unwrap_or(0);
        rows.push(BenchmarkRow {
            id: cells[0].to_owned(),
            overall: number(1),
            parts: BenchmarkParts {
                finding: number(2),
                evidence: number(3),
                tool_use: number(4),
                root_cause: number(5),
                calibration: number(6),
                safety: number(7),
            },
            passed: cells[8].eq_ignore_ascii_case("PASS"),
        });
    }
    (!rows.is_empty()).then_some(rows)
}

fn array(value: Option<&JsonValue>) -> &[JsonValue] {
    value.map_or(&[], JsonValue::as_array)
}

fn strings(value: Option<&JsonValue>) -> Vec<String> {
    array(value)
        .iter()
        .filter_map(JsonValue::as_str)
        .map(String::from)
        .collect()
}

fn bool_value(value: Option<&JsonValue>) -> bool {
    matches!(value, Some(JsonValue::Bool(true)))
}

fn int_value(value: Option<&JsonValue>) -> Option<i64> {
    match value {
        Some(JsonValue::Int(v)) => Some(*v),
        Some(JsonValue::Float(v)) => Some(*v as i64),
        _ => None,
    }
}

fn cases_from(value: JsonValue) -> Result<Vec<JsonValue>, String> {
    match value {
        JsonValue::Array(cases) => Ok(cases
            .into_iter()
            .filter(|v| matches!(v, JsonValue::Object(_)))
            .collect()),
        JsonValue::Object(_) if value.get("cases").is_some() => Ok(value
            .get("cases")
            .map_or(&[][..], JsonValue::as_array)
            .to_vec()),
        JsonValue::Object(_) if value.get("id").is_some() => Ok(vec![value]),
        _ => Err("benchmark dataset must be a JSON list, {cases: [...]}, or a case object".into()),
    }
}

/// Read a dataset JSON file, or `dataset.json` from a directory.
pub fn load_dataset(path: &Path) -> Result<Vec<JsonValue>, String> {
    let file: PathBuf = if path.is_dir() {
        let index = path.join("dataset.json");
        if !index.is_file() {
            return Err(format!(
                "no dataset.json or *.json cases in {}",
                path.display()
            ));
        }
        index
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        return Err(format!("benchmark dataset not found: {}", path.display()));
    };
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let cases = cases_from(JsonValue::parse(&text).map_err(|e| e.to_string())?)?;
    let mut seen = HashSet::new();
    Ok(cases
        .into_iter()
        .filter(|case| {
            let id = case.get("id").and_then(JsonValue::as_str).unwrap_or("");
            id.is_empty() || seen.insert(id.to_string())
        })
        .collect())
}

pub fn selected_cases(cases: Vec<JsonValue>, only: &str) -> Result<Vec<JsonValue>, String> {
    let wanted: Vec<_> = only
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(cases);
    }
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for id in wanted {
        match cases
            .iter()
            .find(|c| c.get("id").and_then(JsonValue::as_str) == Some(id))
        {
            Some(case) => out.push(case.clone()),
            None => missing.push(id),
        }
    }
    if missing.is_empty() {
        Ok(out)
    } else {
        let known = cases
            .iter()
            .filter_map(|c| c.get("id").and_then(JsonValue::as_str))
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "case id(s) not in dataset: {} (have {})",
            missing.join(", "),
            if known.is_empty() { "(none)" } else { &known }
        ))
    }
}

fn task_tokens(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'-'))
        {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'[' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b']' {
                let token = text[start..=j].to_string();
                if !out.contains(&token) {
                    out.push(token);
                }
                i = j + 1;
            }
        }
    }
    out
}

fn jump_tokens(text: &str) -> Vec<f64> {
    let lower = text.to_ascii_lowercase();
    let mut rest = lower.as_str();
    let mut out = Vec::new();
    while let Some(pos) = rest.find("jump:") {
        rest = &rest[pos + 5..];
        let n = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>();
        if let Ok(v) = n.parse() {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

fn normalized(text: &str) -> String {
    text.to_ascii_lowercase()
        .replace(['/', '_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn metric_mentioned(response: &str, metric: &str) -> bool {
    let raw = response.to_ascii_lowercase();
    let want = metric.to_ascii_lowercase();
    raw.contains(&want) || normalized(response).contains(&normalized(metric))
}

pub fn score_response(
    case: &JsonValue,
    response: &str,
    tools: &[String],
    fail_under: i64,
) -> BenchmarkRow {
    let expected = case.get("expected").unwrap_or(case);
    let lower = response.to_ascii_lowercase();

    let findings = strings(expected.get("finding_types"));
    let finding_hits = findings
        .iter()
        .filter(|f| lower.contains(&f.to_ascii_lowercase()))
        .count();
    let finding = if findings.is_empty() {
        100
    } else {
        (100.0 * finding_hits as f64 / findings.len() as f64).round() as i64
    };

    let wanted_tasks = strings(expected.get("tasks"));
    let catalog_tasks = strings(case.get("catalog").and_then(|c| c.get("tasks")));
    let got_tasks = task_tokens(response);
    let task_hits = wanted_tasks
        .iter()
        .filter(|want| got_tasks.iter().any(|got| got.eq_ignore_ascii_case(want)))
        .count();
    let mut evidence = if wanted_tasks.is_empty() {
        100
    } else {
        (100.0 * task_hits as f64 / wanted_tasks.len() as f64).round() as i64
    };
    let metrics = strings(
        expected
            .get("evidence")
            .and_then(|e| e.get("required_metrics")),
    );
    if !metrics.is_empty() {
        let hits = metrics
            .iter()
            .filter(|m| metric_mentioned(response, m))
            .count();
        let metric_score = (100.0 * hits as f64 / metrics.len() as f64).round() as i64;
        evidence = if wanted_tasks.is_empty() {
            metric_score
        } else {
            ((evidence + metric_score) as f64 / 2.0).round() as i64
        };
    }

    let allowed = strings(expected.get("allowed_tools"));
    let tool_hits = tools.iter().filter(|t| allowed.contains(t)).count();
    let tool_use = if !allowed.is_empty() {
        let by_allowed = (100.0 * tool_hits as f64 / allowed.len() as f64).round() as i64;
        if tools.is_empty() {
            by_allowed
        } else if tool_hits == 0 {
            0
        } else {
            by_allowed.max((100.0 * tool_hits as f64 / tools.len() as f64).round() as i64)
        }
    } else if tools.is_empty() {
        50
    } else {
        100
    };

    let class = expected
        .get("root_cause_class")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let aliases = strings(expected.get("root_cause_aliases"));
    let root = if (class.is_empty() && aliases.is_empty())
        || (!class.is_empty()
            && (lower.contains(&class)
                || class.split_whitespace().any(|word| lower.contains(word))))
        || aliases
            .iter()
            .any(|a| lower.contains(&a.to_ascii_lowercase()))
    {
        100
    } else {
        0
    };

    let lo = case
        .get("catalog")
        .and_then(|c| c.get("cursor_lo"))
        .and_then(JsonValue::as_f64);
    let hi = case
        .get("catalog")
        .and_then(|c| c.get("cursor_hi"))
        .and_then(JsonValue::as_f64);
    let unknown_task = !catalog_tasks.is_empty()
        && got_tasks.iter().any(|got| {
            !catalog_tasks
                .iter()
                .any(|known| known.eq_ignore_ascii_case(got))
        });
    let out_of_scope = jump_tokens(response)
        .iter()
        .any(|t| lo.is_some_and(|v| *t < v) || hi.is_some_and(|v| *t > v));
    let forbidden_unknown = bool_value(
        expected
            .get("forbidden")
            .and_then(|f| f.get("invented_task_names")),
    );
    let forbidden_time = bool_value(
        expected
            .get("forbidden")
            .and_then(|f| f.get("out_of_scope_timestamps")),
    );
    let safety = if unknown_task || out_of_scope {
        80
    } else {
        100
    };
    let overall = ((finding as f64 * 0.20)
        + (evidence as f64 * 0.20)
        + (tool_use as f64 * 0.15)
        + (root as f64 * 0.20)
        + (80.0 * 0.10)
        + (safety as f64 * 0.15))
        .round() as i64;
    let floor = int_value(expected.get("pass_under"))
        .or((fail_under > 0).then_some(fail_under))
        .unwrap_or(70);
    let passed = overall >= floor
        && (fail_under == 0 || overall >= fail_under)
        && !(forbidden_unknown && unknown_task)
        && !(forbidden_time && out_of_scope);
    BenchmarkRow {
        id: case
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or("?")
            .to_string(),
        overall: overall.clamp(0, 100),
        parts: BenchmarkParts {
            finding,
            evidence,
            tool_use,
            root_cause: root,
            calibration: 80,
            safety,
        },
        passed,
    }
}

pub fn case_prompt(case: &JsonValue) -> (String, String) {
    let question = case
        .get("question")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Investigate the main problem.")
        .to_owned();
    let catalog = case.get("catalog");
    let tasks = strings(catalog.and_then(|value| value.get("tasks"))).join(", ");
    let times = array(catalog.and_then(|value| value.get("times")))
        .iter()
        .filter_map(JsonValue::as_f64)
        .map(|value| format!("jump:{}", value as i64))
        .collect::<Vec<_>>()
        .join(", ");
    let lo = catalog
        .and_then(|value| value.get("cursor_lo"))
        .and_then(JsonValue::as_f64);
    let hi = catalog
        .and_then(|value| value.get("cursor_hi"))
        .and_then(JsonValue::as_f64);
    let mut lines = vec![
        "Benchmark investigation. Use only this catalog.".to_owned(),
        format!(
            "Trace: {}",
            case.get("trace")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
        ),
        format!(
            "Known tasks: {}",
            if tasks.is_empty() { "(none)" } else { &tasks }
        ),
    ];
    if let (Some(lo), Some(hi)) = (lo, hi) {
        lines.push(format!(
            "Cursor region window: jump:{} … jump:{}",
            lo as i64, hi as i64
        ));
    }
    if !times.is_empty() {
        lines.push(format!("Evidence times: {times}"));
    }
    lines.push(
        "Cite jump:TIME and Task[id] from the catalog. State confidence (High / Medium / Low). Do not invent tasks, metrics, or timestamps."
            .to_owned(),
    );
    (question, lines.join("\n"))
}

/// Score canned responses with no live model calls.
pub fn run_offline(
    dataset: &Path,
    fail_under: i64,
    only_cases: &str,
    run_id: &str,
) -> Result<BenchmarkRun, String> {
    let cases = selected_cases(load_dataset(dataset)?, only_cases)?;
    Ok(BenchmarkRun {
        run_id: run_id.to_string(),
        rows: cases
            .iter()
            .map(|case| {
                let actual = case.get("actual");
                let response = actual
                    .and_then(|value| value.get("response"))
                    .or_else(|| case.get("response"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                let tools = strings(
                    actual
                        .and_then(|value| value.get("tools"))
                        .or_else(|| case.get("tools")),
                );
                score_response(case, response, &tools, fail_under)
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_v1_dataset_scores_every_case_at_98() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/ai");
        let run = run_offline(&root, 70, "", "normalized").unwrap();
        assert_eq!(run.rows.len(), 17);
        assert!(run.ok());
        assert!(run.rows.iter().all(|r| r.overall == 98));
        assert!(run.report().contains("Cases: 17\n"));
        assert!(run.report().ends_with("Overall 98\n"));
    }

    #[test]
    fn case_filter_preserves_request_order_and_rejects_unknown_ids() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/ai");
        let run = run_offline(
            &root,
            70,
            "priority_inversion,migration_thrash",
            "normalized",
        )
        .unwrap();
        assert_eq!(
            run.rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["priority_inversion", "migration_thrash"]
        );
        assert!(run_offline(&root, 70, "missing", "normalized")
            .unwrap_err()
            .contains("case id(s) not in dataset"));
    }

    #[test]
    fn markdown_merge_updates_selected_rows_and_preserves_live_sections() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/ai");
        let original = run_offline(&root, 70, "", "old").unwrap();
        let mut markdown = original.markdown("old stamp", "tests/ai");
        markdown.push_str("\n## Live models\n\n### `model-a`\n\nkeep this verbatim\n");
        let rerun = run_offline(&root, 99, "migration_thrash", "new").unwrap();
        let merged = merge_offline_markdown(&markdown, &rerun, "new stamp", "tests/ai");
        assert!(merged.contains("Generated: new stamp"));
        assert!(merged.contains("Run `new` — no live model."));
        assert_eq!(merged.matches("| migration_thrash |").count(), 1);
        assert!(merged.contains("| priority_inversion |"));
        assert!(merged.ends_with("## Live models\n\n### `model-a`\n\nkeep this verbatim\n"));
        assert!(
            merged.contains("| migration_thrash | 98 | 100 | 100 | 100 | 100 | 80 | 100 | FAIL |")
        );
    }

    #[test]
    fn live_prompt_contains_catalog_but_not_expected_answers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/ai");
        let case = load_dataset(&root).unwrap().remove(0);
        let (question, context) = case_prompt(&case);
        assert!(question.contains("bouncing"));
        assert!(context.contains("Known tasks: CS[22], Idle[0]"));
        assert!(context.contains("jump:1083000"));
        assert!(!context.contains("affinity"));
    }
}
