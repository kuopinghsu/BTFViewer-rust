//! Default AI prompts, embedded in the executable (TODO §23). Each
//! contextual action pairs the shared system prompt with its own task
//! prompt; the evidence text comes from the caller's Evidence/analysis API
//! output, never from the raw trace.

use crate::chat::{ChatMessage, ChatRequest};

pub const SYSTEM: &str = include_str!("../prompts/system.md");
const FINDING: &str = include_str!("../prompts/finding.md");
const STATISTICS: &str = include_str!("../prompts/statistics.md");
const MIGRATIONS: &str = include_str!("../prompts/migrations.md");
const INVESTIGATION: &str = include_str!("../prompts/investigation.md");
const COMPARE: &str = include_str!("../prompts/compare.md");
/// The AI Assistant conversation's task prompt.
pub const ASSISTANT: &str = include_str!("../prompts/assistant.md");

/// Evidence text beyond this many characters is cut (with a note), so a
/// large notebook or table cannot blow the model's context.
pub const CONTEXT_CHAR_LIMIT: usize = 12_000;
/// Answer budget: the CLI's Compact context mode.
pub const MAX_ANSWER_TOKENS: i64 = 1200;
/// Earlier assistant turns (question + answer pairs) sent with a question.
pub const ASSISTANT_HISTORY_TURNS: usize = 6;
/// Each earlier answer is cut to this many characters in the history.
const HISTORY_ANSWER_CHARS: usize = 2_000;

/// A contextual AI action: what the user asked the assistant about.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Finding,
    Statistics,
    Migrations,
    Investigation,
    Compare,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::Finding,
        Action::Statistics,
        Action::Migrations,
        Action::Investigation,
        Action::Compare,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Action::Finding => "finding",
            Action::Statistics => "statistics",
            Action::Migrations => "migrations",
            Action::Investigation => "investigation",
            Action::Compare => "compare",
        }
    }

    /// The action as the UI names it.
    pub fn label(self) -> &'static str {
        match self {
            Action::Finding => "Explain finding",
            Action::Statistics => "Interpret Statistics row",
            Action::Migrations => "Interpret migrations",
            Action::Investigation => "Review investigation",
            Action::Compare => "Interpret trace comparison",
        }
    }

    pub fn prompt(self) -> &'static str {
        match self {
            Action::Finding => FINDING,
            Action::Statistics => STATISTICS,
            Action::Migrations => MIGRATIONS,
            Action::Investigation => INVESTIGATION,
            Action::Compare => COMPARE,
        }
    }
}

/// Every embedded prompt as `(resource path, text)`.
pub fn resources() -> Vec<(String, &'static str)> {
    std::iter::once(("prompts/system.md".to_owned(), SYSTEM))
        .chain(
            Action::ALL
                .iter()
                .map(|a| (format!("prompts/{}.md", a.id()), a.prompt())),
        )
        .chain(std::iter::once((
            "prompts/assistant.md".to_owned(),
            ASSISTANT,
        )))
        .collect()
}

/// `text` cut to at most `limit` characters (on a char boundary), with a
/// note saying how much was left out.
pub fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        None => text.to_owned(),
        Some((cut, _)) => format!(
            "{}\n[… {} more characters omitted]",
            &text[..cut],
            text[cut..].chars().count()
        ),
    }
}

/// The chat request for `action` over `evidence` (no tools: the answer is
/// prose for the user to review).
pub fn request(action: Action, evidence: &str) -> ChatRequest {
    request_with(action.prompt(), evidence)
}

/// The chat request for the task prompt `task` over `evidence`.
pub fn request_with(task: &str, evidence: &str) -> ChatRequest {
    ChatRequest {
        messages: vec![
            ChatMessage::new("system", SYSTEM.trim()),
            ChatMessage::new(
                "user",
                format!(
                    "{}\n\n## Evidence\n\n{}",
                    task.trim(),
                    clip(evidence.trim(), CONTEXT_CHAR_LIMIT)
                ),
            ),
        ],
        tools: Vec::new(),
        max_tokens: Some(MAX_ANSWER_TOKENS),
    }
}

/// The AI Assistant request: the system and assistant prompts with the
/// trace `context` (clipped), the last [`ASSISTANT_HISTORY_TURNS`]
/// `(question, answer)` pairs, then `question`.
pub fn assistant_request(
    context: &str,
    history: &[(String, String)],
    question: &str,
) -> ChatRequest {
    let mut messages = vec![ChatMessage::new(
        "system",
        format!(
            "{}\n\n{}\n\n## Trace context\n\n{}",
            SYSTEM.trim(),
            ASSISTANT.trim(),
            clip(context.trim(), CONTEXT_CHAR_LIMIT)
        ),
    )];
    let skip = history.len().saturating_sub(ASSISTANT_HISTORY_TURNS);
    for (q, a) in &history[skip..] {
        messages.push(ChatMessage::new("user", q.trim()));
        messages.push(ChatMessage::new(
            "assistant",
            clip(a.trim(), HISTORY_ANSWER_CHARS),
        ));
    }
    messages.push(ChatMessage::new("user", question.trim()));
    ChatRequest {
        messages,
        tools: Vec::new(),
        max_tokens: Some(MAX_ANSWER_TOKENS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_an_embedded_prompt_and_resource() {
        let res = resources();
        assert_eq!(res.len(), 2 + Action::ALL.len());
        for (path, text) in &res {
            assert!(path.starts_with("prompts/") && path.ends_with(".md"));
            assert!(!text.trim().is_empty(), "{path} is empty");
        }
        assert!(SYSTEM.contains("Use only the evidence"));
        assert!(res.iter().any(|(p, _)| p == "prompts/assistant.md"));
        assert!(Action::Compare.prompt().contains("baseline trace (A)"));
    }

    #[test]
    fn request_carries_system_task_and_clipped_evidence() {
        let long = "é".repeat(CONTEXT_CHAR_LIMIT + 5);
        let req = request(Action::Statistics, &long);
        assert_eq!(req.messages.len(), 2);
        assert_eq!(req.messages[0].role, "system");
        let user = &req.messages[1].content;
        assert!(user.starts_with("Interpret this Statistics row"));
        assert!(user.contains("## Evidence"));
        assert!(user.ends_with("[… 5 more characters omitted]"));
        assert!(req.tools.is_empty());
        assert_eq!(req.max_tokens, Some(MAX_ANSWER_TOKENS));
        assert_eq!(clip("short", 10), "short");
    }

    #[test]
    fn assistant_request_keeps_the_context_and_recent_turns() {
        let history: Vec<(String, String)> =
            (0..8).map(|i| (format!("q{i}"), format!("a{i}"))).collect();
        let req = assistant_request("CPU load: 50 %", &history, " Why? ");
        let roles: Vec<&str> = req.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles.len(), 2 + 2 * ASSISTANT_HISTORY_TURNS);
        assert_eq!(roles[0], "system");
        assert_eq!(roles[1..3], ["user", "assistant"]);
        assert!(req.messages[0].content.contains("Use only the evidence"));
        assert!(req.messages[0]
            .content
            .ends_with("## Trace context\n\nCPU load: 50 %"));
        assert_eq!(req.messages[1].content, "q2", "oldest turns dropped");
        assert_eq!(req.messages.last().unwrap().content, "Why?");
        assert!(req.tools.is_empty());
    }
}
