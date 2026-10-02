//! Live benchmark orchestration over an injected chat completion function.

use btf_report::json::JsonValue;

use crate::benchmark::{score_response, BenchmarkRow};
use crate::chat::ChatUsage;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ContextMode {
    Compact,
    Balanced,
    Full,
}

impl ContextMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Balanced => "Balanced",
            Self::Full => "Full Evidence",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Balanced => "balanced",
            Self::Full => "full",
        }
    }
}

pub fn parse_context_modes(raw: &str, compare: bool) -> Vec<ContextMode> {
    if compare
        || matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "all" | "compare" | "compare-context" | "three"
        )
    {
        return vec![
            ContextMode::Compact,
            ContextMode::Balanced,
            ContextMode::Full,
        ];
    }
    let text = raw.trim().to_ascii_lowercase();
    if text.is_empty() || matches!(text.as_str(), "default" | "full" | "full evidence") {
        return vec![ContextMode::Full];
    }
    let mut modes = Vec::new();
    for part in text.split(|ch: char| ch == ',' || ch.is_ascii_whitespace()) {
        let mode = match part {
            "compact" => ContextMode::Compact,
            "balanced" | "balance" => ContextMode::Balanced,
            "full" | "evidence" => ContextMode::Full,
            _ => continue,
        };
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    if modes.is_empty() {
        vec![ContextMode::Balanced]
    } else {
        modes
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveTurn {
    pub content: String,
    pub tools: Vec<String>,
    pub usage: ChatUsage,
    pub elapsed_s: f64,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveRow {
    pub score: BenchmarkRow,
    pub usage: ChatUsage,
    pub elapsed_s: f64,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveBlock {
    pub model: String,
    pub context_mode: ContextMode,
    pub run_id: String,
    pub rows: Vec<LiveRow>,
}

impl LiveBlock {
    pub fn ok(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.score.passed && row.error.is_empty())
    }

    pub fn average(&self) -> i64 {
        if self.rows.is_empty() {
            0
        } else {
            (self.rows.iter().map(|row| row.score.overall).sum::<i64>() as f64
                / self.rows.len() as f64)
                .round() as i64
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveRun {
    pub run_id: String,
    pub blocks: Vec<LiveBlock>,
}

impl LiveRun {
    pub fn ok(&self) -> bool {
        self.blocks.iter().all(LiveBlock::ok)
    }

    pub fn report(&self) -> String {
        let mut output = String::new();
        for block in &self.blocks {
            let block_id =
                if self.blocks.iter().any(|other| {
                    other.model == block.model && other.context_mode != block.context_mode
                }) {
                    format!("{} ({})", block.model, block.context_mode.label())
                } else {
                    block.model.clone()
                };
            output.push_str(&format!(
                "AI Benchmark #{}-{}\n\nCases: {}\n\n",
                block.run_id,
                block_id,
                block.rows.len()
            ));
            for row in &block.rows {
                output.push_str(&format!(
                    "  {:24} {:>3}  {}\n",
                    row.score.id,
                    row.score.overall,
                    if row.score.passed && row.error.is_empty() {
                        "PASS"
                    } else {
                        "FAIL"
                    }
                ));
            }
            if !block.rows.is_empty() {
                output.push_str(&format!("\nOverall {}\n", block.average()));
            }
        }
        output
    }

    pub fn markdown(&self, generated: &str, dataset: &str) -> String {
        let mut lines = vec![
            "# AI Benchmark results".to_owned(),
            String::new(),
            format!("Generated: {generated}"),
            format!("Dataset: `{dataset}`"),
            String::new(),
            "Live `--config` suite XML scores a real endpoint. Offline rows score the canned `response` fields in `dataset.json` and gate the scorer, not a model.".to_owned(),
            String::new(),
            "## Comparison".to_owned(),
            String::new(),
            "| Model | Context | Overall | Pass | Total tok | Mean latency |".to_owned(),
            "|---|---|---:|---:|---:|---:|".to_owned(),
        ];
        for block in &self.blocks {
            let passed = block
                .rows
                .iter()
                .filter(|row| row.score.passed && row.error.is_empty())
                .count();
            let tokens: i64 = block.rows.iter().map(|row| row.usage.total_tokens).sum();
            let latency = if block.rows.is_empty() {
                0.0
            } else {
                block.rows.iter().map(|row| row.elapsed_s).sum::<f64>() / block.rows.len() as f64
            };
            lines.push(format!(
                "| `{}` | {} | {} | {}/{} | {} | {:.1}s |",
                block.model,
                block.context_mode.label(),
                block.average(),
                passed,
                block.rows.len(),
                tokens,
                latency
            ));
        }
        lines.extend([String::new(), "## Live models".to_owned(), String::new()]);
        for block in &self.blocks {
            lines.extend([
                format!("### `{}` — {}", block.model, block.context_mode.label()),
                String::new(),
                format!("Run `{}`.", block.run_id),
                String::new(),
                "| Case | Overall | Finding | Evidence | Tool use | Root cause | Calibration | Safety | Result |".to_owned(),
                "|---|---:|---:|---:|---:|---:|---:|---:|---|".to_owned(),
            ]);
            for row in &block.rows {
                let score = &row.score;
                lines.push(format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    score.id,
                    score.overall,
                    score.parts.finding,
                    score.parts.evidence,
                    score.parts.tool_use,
                    score.parts.root_cause,
                    score.parts.calibration,
                    score.parts.safety,
                    if row.error.is_empty() {
                        if score.passed {
                            "PASS"
                        } else {
                            "FAIL"
                        }
                    } else {
                        "ERROR"
                    }
                ));
            }
            lines.extend([String::new(), format!("**Overall {}**", block.average())]);
            if !block.rows.is_empty() {
                let latency = block.rows.iter().map(|row| row.elapsed_s).sum::<f64>()
                    / block.rows.len() as f64;
                let prompt: i64 = block.rows.iter().map(|row| row.usage.prompt_tokens).sum();
                let completion: i64 = block
                    .rows
                    .iter()
                    .map(|row| row.usage.completion_tokens)
                    .sum();
                let total: i64 = block.rows.iter().map(|row| row.usage.total_tokens).sum();
                lines.extend([
                    String::new(),
                    format!("Mean latency: **{latency:.1}s** / case."),
                    String::new(),
                    format!(
                        "Tokens: **{prompt}** prompt + **{completion}** completion = **{total}** total."
                    ),
                ]);
            }
            lines.push(String::new());
        }
        format!("{}\n", lines.join("\n").trim_end())
    }
}

/// Merge a filtered live rerun into an existing benchmark report. Blocks are
/// keyed by model and context; rows are keyed by case id. Any offline section
/// and later hand-written sections remain untouched.
pub fn merge_live_markdown(
    existing: &str,
    current: &LiveRun,
    generated: &str,
    dataset: &str,
) -> String {
    let old_blocks = parse_live_blocks(existing);
    if old_blocks.is_empty() {
        let markdown = current.markdown(generated, dataset);
        let fragment = live_fragment(&markdown);
        let mut output = existing.trim_end().to_owned();
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(fragment.trim_start());
        return replace_metadata(output, generated, dataset);
    }

    let mut blocks = old_blocks;
    for new_block in &current.blocks {
        match blocks.iter_mut().find(|block| {
            block.model == new_block.model && block.context_mode == new_block.context_mode
        }) {
            Some(block) => {
                block.run_id = new_block.run_id.clone();
                for new_row in &new_block.rows {
                    match block
                        .rows
                        .iter()
                        .position(|row| row.score.id == new_row.score.id)
                    {
                        Some(index) => block.rows[index] = new_row.clone(),
                        None => block.rows.push(new_row.clone()),
                    }
                }
            }
            None => blocks.push(new_block.clone()),
        }
    }
    let merged = LiveRun {
        run_id: current.run_id.clone(),
        blocks,
    };
    let markdown = merged.markdown(generated, dataset);
    let fragment = live_fragment(&markdown);
    let Some(live_heading) = existing.find("## Live models") else {
        return replace_metadata(merged.markdown(generated, dataset), generated, dataset);
    };
    let start = existing[..live_heading]
        .rfind("## Comparison")
        .unwrap_or(live_heading);
    let after_live_heading = live_heading + "## Live models".len();
    let end = existing[after_live_heading..]
        .find("\n## ")
        .map_or(existing.len(), |offset| after_live_heading + offset + 1);
    let mut output = String::with_capacity(existing.len() + fragment.len());
    output.push_str(&existing[..start]);
    output.push_str(fragment);
    if end < existing.len() {
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&existing[end..]);
    }
    replace_metadata(output, generated, dataset)
}

fn live_fragment(markdown: &str) -> &str {
    markdown
        .find("## Comparison")
        .map_or(markdown, |start| &markdown[start..])
}

fn replace_metadata(mut text: String, generated: &str, dataset: &str) -> String {
    replace_line(&mut text, "Generated: ", generated);
    replace_line(&mut text, "Dataset: `", &format!("{dataset}`"));
    text
}

fn replace_line(text: &mut String, prefix: &str, value: &str) {
    let Some(start) = text.find(prefix) else {
        return;
    };
    let value_start = start + prefix.len();
    let end = text[value_start..]
        .find('\n')
        .map_or(text.len(), |offset| value_start + offset);
    text.replace_range(value_start..end, value);
}

fn parse_live_blocks(markdown: &str) -> Vec<LiveBlock> {
    let Some(section) = markdown.split("## Live models").nth(1) else {
        return Vec::new();
    };
    let section = section.split("\n## ").next().unwrap_or(section);
    section
        .split("\n### `")
        .skip(1)
        .filter_map(parse_live_block)
        .collect()
}

fn parse_live_block(section: &str) -> Option<LiveBlock> {
    let (model, rest) = section.split_once("` — ")?;
    let (context_label, body) = rest.split_once('\n')?;
    let context_mode = match context_label.trim() {
        "Compact" => ContextMode::Compact,
        "Balanced" => ContextMode::Balanced,
        "Full Evidence" => ContextMode::Full,
        _ => return None,
    };
    let run_id = body
        .lines()
        .find_map(|line| line.trim().strip_prefix("Run `"))
        .and_then(|line| line.strip_suffix("`."))
        .unwrap_or_default()
        .to_owned();
    let mut lines = body.lines();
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
        rows.push(LiveRow {
            score: BenchmarkRow {
                id: cells[0].to_owned(),
                overall: number(1),
                parts: crate::benchmark::BenchmarkParts {
                    finding: number(2),
                    evidence: number(3),
                    tool_use: number(4),
                    root_cause: number(5),
                    calibration: number(6),
                    safety: number(7),
                },
                passed: cells[8].eq_ignore_ascii_case("PASS"),
            },
            usage: ChatUsage::default(),
            elapsed_s: 0.0,
            error: if cells[8].eq_ignore_ascii_case("ERROR") {
                "recorded error".to_owned()
            } else {
                String::new()
            },
        });
    }
    let latency = body
        .lines()
        .find_map(|line| line.trim().strip_prefix("Mean latency: **"))
        .and_then(|line| line.split("s**").next())
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    for row in &mut rows {
        row.elapsed_s = latency;
    }
    if let Some(line) = body
        .lines()
        .find(|line| line.trim().starts_with("Tokens: **"))
    {
        let numbers = line
            .split(|ch: char| !ch.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<i64>().ok())
            .collect::<Vec<_>>();
        if numbers.len() >= 3 && !rows.is_empty() {
            rows[0].usage = ChatUsage {
                prompt_tokens: numbers[0],
                completion_tokens: numbers[1],
                total_tokens: numbers[2],
            };
        }
    }
    Some(LiveBlock {
        model: model.to_owned(),
        context_mode,
        run_id,
        rows,
    })
}

pub fn run_live(
    cases: &[JsonValue],
    models: &[String],
    modes: &[ContextMode],
    fail_under: i64,
    run_id: &str,
    mut complete: impl FnMut(&str, &JsonValue, ContextMode) -> LiveTurn,
) -> Result<LiveRun, String> {
    if models.is_empty() {
        return Err("live benchmark needs at least one model id".to_owned());
    }
    let modes = if modes.is_empty() {
        &[ContextMode::Full][..]
    } else {
        modes
    };
    let mut blocks = Vec::new();
    for model in models {
        for &mode in modes {
            let rows = cases
                .iter()
                .map(|case| {
                    let turn = complete(model, case, mode);
                    let mut score = score_response(case, &turn.content, &turn.tools, fail_under);
                    if !turn.error.is_empty() {
                        score.passed = false;
                    }
                    LiveRow {
                        score,
                        usage: turn.usage,
                        elapsed_s: turn.elapsed_s,
                        error: turn.error,
                    }
                })
                .collect();
            blocks.push(LiveBlock {
                model: model.clone(),
                context_mode: mode,
                run_id: run_id.to_owned(),
                rows,
            });
        }
    }
    Ok(LiveRun {
        run_id: run_id.to_owned(),
        blocks,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::benchmark::{load_dataset, selected_cases};

    #[test]
    fn context_modes_match_v1_cli_defaults_and_comparison() {
        assert_eq!(parse_context_modes("", false), [ContextMode::Full]);
        assert_eq!(
            parse_context_modes("compact,balanced", false),
            [ContextMode::Compact, ContextMode::Balanced]
        );
        assert_eq!(
            parse_context_modes("anything", false),
            [ContextMode::Balanced]
        );
        assert_eq!(parse_context_modes("full", true).len(), 3);
    }

    #[test]
    fn injected_live_run_scores_and_reports_each_model_and_context() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/ai");
        let cases = selected_cases(load_dataset(&root).unwrap(), "migration_thrash").unwrap();
        let run = run_live(
            &cases,
            &["model-a".to_owned()],
            &[ContextMode::Compact, ContextMode::Full],
            70,
            "run",
            |_, case, _| LiveTurn {
                content: case
                    .get("response")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .to_owned(),
                tools: vec!["investigate".to_owned()],
                usage: ChatUsage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    total_tokens: 15,
                },
                elapsed_s: 1.25,
                error: String::new(),
            },
        )
        .unwrap();
        assert!(run.ok());
        assert_eq!(run.blocks.len(), 2);
        assert!(run.report().contains("model-a (Compact)"));
        let markdown = run.markdown("stamp", "tests/ai");
        assert!(markdown.contains("| `model-a` | Compact |"));
        assert!(markdown.contains("Tokens: **10** prompt + **5** completion"));
    }

    #[test]
    fn live_merge_replaces_only_rerun_rows_and_preserves_other_sections() {
        let score = |id: &str, overall: i64| BenchmarkRow {
            id: id.to_owned(),
            overall,
            parts: crate::benchmark::BenchmarkParts {
                finding: overall,
                ..crate::benchmark::BenchmarkParts::default()
            },
            passed: overall >= 70,
        };
        let row = |id: &str, overall: i64| LiveRow {
            score: score(id, overall),
            usage: ChatUsage {
                prompt_tokens: 2,
                completion_tokens: 1,
                total_tokens: 3,
            },
            elapsed_s: 1.0,
            error: String::new(),
        };
        let old = LiveRun {
            run_id: "old".to_owned(),
            blocks: vec![
                LiveBlock {
                    model: "a".to_owned(),
                    context_mode: ContextMode::Full,
                    run_id: "old".to_owned(),
                    rows: vec![row("one", 70), row("two", 80)],
                },
                LiveBlock {
                    model: "b".to_owned(),
                    context_mode: ContextMode::Compact,
                    run_id: "old".to_owned(),
                    rows: vec![row("one", 75)],
                },
            ],
        };
        let existing = old.markdown("before", "old-data").replace(
            "## Comparison",
            "## Offline fixture scorer\n\nkept\n\n## Comparison",
        ) + "\n## Notes\n\nkeep me\n";
        let current = LiveRun {
            run_id: "new".to_owned(),
            blocks: vec![LiveBlock {
                model: "a".to_owned(),
                context_mode: ContextMode::Full,
                run_id: "new".to_owned(),
                rows: vec![row("two", 95)],
            }],
        };
        let merged = merge_live_markdown(&existing, &current, "after", "new-data");
        assert!(merged.contains("## Offline fixture scorer\n\nkept"));
        assert!(merged.contains("| one | 70 |"));
        assert!(merged.contains("| two | 95 |"));
        assert!(merged.contains("### `b` — Compact"));
        assert!(merged.contains("## Notes\n\nkeep me"));
        assert!(merged.contains("Generated: after"));
        assert!(merged.contains("Dataset: `new-data`"));
    }
}
