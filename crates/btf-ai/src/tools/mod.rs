//! AI tool schema (behavioral reference: `btf_viewer_pkg/ai_tools.py` /
//! `web/src/utils/aiTools.js`). Tools read the Evidence API; they must not
//! reconstruct trace facts independently.

use btf_report::json::JsonValue;

use crate::chat::{ChatMessage, ChatToolCall};

/// Return only the tools explicitly permitted by a frozen benchmark case.
pub fn allowed_tool_names(case: &JsonValue) -> Vec<String> {
    case.get("expected")
        .and_then(|value| value.get("allowed_tools"))
        .map(JsonValue::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(JsonValue::as_str)
        .map(str::to_owned)
        .collect()
}

/// OpenAI-compatible function declarations for the case's allow-list.
///
/// Live benchmarks deliberately expose a read-only recorder rather than the
/// desktop's Evidence API: the supplied evidence catalog remains the sole
/// source of truth, while tool names and arguments can still be scored.
pub fn tool_schemas(names: &[String]) -> Vec<JsonValue> {
    names
        .iter()
        .map(|name| {
            object(vec![
                ("type", string("function")),
                (
                    "function",
                    object(vec![
                        ("name", string(name)),
                        (
                            "description",
                            string(
                                "Read-only BTFViewer investigation tool. Use only the supplied evidence catalog.",
                            ),
                        ),
                        (
                            "parameters",
                            object(vec![
                                ("type", string("object")),
                                ("properties", JsonValue::Object(Vec::new())),
                                ("additionalProperties", JsonValue::Bool(true)),
                            ]),
                        ),
                    ]),
                ),
            ])
        })
        .collect()
}

pub fn has_confidence_statement(content: &str) -> bool {
    let normalized = content
        .to_ascii_lowercase()
        .replace(['*', '_'], "")
        .replace(' ', "");
    ["high", "medium", "low"]
        .iter()
        .any(|level| normalized.contains(&format!("confidence:{level}")))
}

pub fn host_tool_result(call: &ChatToolCall, case: &JsonValue) -> String {
    let catalog = case.get("catalog");
    object(vec![
        ("ok", JsonValue::Bool(true)),
        ("tool", string(&call.name)),
        (
            "message",
            string(&format!(
                "Host recorded `{}`. The catalog in Findings is the only evidence. Write your investigation conclusion in plain text now. Cite jump:TIME and Task[id] from the catalog. State confidence (High / Medium / Low).",
                call.name
            )),
        ),
        (
            "tasks",
            catalog
                .and_then(|value| value.get("tasks"))
                .cloned()
                .unwrap_or_else(|| JsonValue::Array(Vec::new())),
        ),
        (
            "times",
            catalog
                .and_then(|value| value.get("times"))
                .cloned()
                .unwrap_or_else(|| JsonValue::Array(Vec::new())),
        ),
        (
            "cursor_lo",
            catalog
                .and_then(|value| value.get("cursor_lo"))
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
        (
            "cursor_hi",
            catalog
                .and_then(|value| value.get("cursor_hi"))
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
    ])
    .to_compact_string()
}

pub fn followup_messages(
    initial: &[ChatMessage],
    response_content: &str,
    calls: &[ChatToolCall],
    case: &JsonValue,
) -> Vec<ChatMessage> {
    let mut messages = initial.to_vec();
    messages.push(ChatMessage::assistant_tool_calls(
        response_content,
        calls.to_vec(),
    ));
    for (index, call) in calls.iter().enumerate() {
        let id = if call.id.trim().is_empty() {
            format!("call_{index}")
        } else {
            call.id.clone()
        };
        messages.push(ChatMessage::tool_result(
            id,
            &call.name,
            host_tool_result(call, case),
        ));
    }
    messages.push(ChatMessage::new(
        "user",
        "Tool results are above. Do not call any more tools. Write your investigation conclusion in plain text now. Cite jump:TIME and Task[id] from the catalog. State confidence (High / Medium / Low).",
    ));
    messages
}

fn string(value: &str) -> JsonValue {
    JsonValue::Str(value.to_owned())
}

fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case() -> JsonValue {
        JsonValue::parse(
            r#"{"expected":{"allowed_tools":["investigate","query_raw_metric"],"root_causes":["secret"]},"catalog":{"tasks":["CS[22]"],"times":[1000],"cursor_lo":900,"cursor_hi":1100}}"#,
        )
        .unwrap()
    }

    #[test]
    fn schemas_are_limited_to_case_allow_list() {
        let names = allowed_tool_names(&case());
        assert_eq!(names, ["investigate", "query_raw_metric"]);
        let schemas = tool_schemas(&names);
        assert_eq!(schemas.len(), 2);
        assert_eq!(
            schemas[0]
                .get("function")
                .unwrap()
                .get("name")
                .and_then(JsonValue::as_str),
            Some("investigate")
        );
    }

    #[test]
    fn followup_is_canonical_and_does_not_leak_expected_answer() {
        let calls = vec![ChatToolCall {
            id: String::new(),
            name: "investigate".to_owned(),
            arguments: JsonValue::Object(Vec::new()),
        }];
        let messages =
            followup_messages(&[ChatMessage::new("user", "question")], "", &calls, &case());
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[2].role, "tool");
        assert_eq!(messages[2].tool_call_id, "call_0");
        assert!(messages[2].content.contains("CS[22]"));
        assert!(!messages[2].content.contains("secret"));
        assert_eq!(messages[3].role, "user");
    }

    #[test]
    fn confidence_detection_accepts_markdown_spacing() {
        assert!(has_confidence_statement("**Confidence:** Medium"));
        assert!(!has_confidence_statement("I am highly confident"));
    }
}
