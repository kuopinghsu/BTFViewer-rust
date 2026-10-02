//! Transport-neutral OpenAI-compatible chat request and response handling.

use std::fmt;
use std::time::Duration;

use btf_report::json::JsonValue;

use crate::providers::{ConfigError, ProviderConfig};

#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<ChatToolCall>,
    pub tool_call_id: String,
    pub name: String,
}

impl ChatMessage {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
            name: String::new(),
        }
    }

    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ChatToolCall>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
            tool_calls,
            tool_call_id: String::new(),
            name: String::new(),
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: "tool".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: tool_call_id.into(),
            name: name.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<JsonValue>,
    pub max_tokens: Option<i64>,
}

impl ChatRequest {
    pub fn json_body(&self, model: &str) -> String {
        let messages = self
            .messages
            .iter()
            .map(|message| {
                let mut fields = vec![
                    ("role", string(&message.role)),
                    (
                        "content",
                        if message.role == "assistant"
                            && message.content.is_empty()
                            && !message.tool_calls.is_empty()
                        {
                            JsonValue::Null
                        } else {
                            string(&message.content)
                        },
                    ),
                ];
                if !message.tool_calls.is_empty() {
                    fields.push((
                        "tool_calls",
                        JsonValue::Array(message.tool_calls.iter().map(tool_call_json).collect()),
                    ));
                }
                if !message.tool_call_id.is_empty() {
                    fields.push(("tool_call_id", string(&message.tool_call_id)));
                }
                if !message.name.is_empty() {
                    fields.push(("name", string(&message.name)));
                }
                object(fields)
            })
            .collect();
        let mut fields = vec![
            ("model", string(model)),
            ("messages", JsonValue::Array(messages)),
            ("stream", JsonValue::Bool(false)),
        ];
        if let Some(limit) = self.max_tokens.filter(|limit| *limit > 0) {
            fields.push(("max_tokens", JsonValue::Int(limit)));
        }
        if !self.tools.is_empty() {
            fields.push(("tools", JsonValue::Array(self.tools.clone())));
        }
        object(fields).to_compact_string()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatToolCall {
    pub id: String,
    pub name: String,
    pub arguments: JsonValue,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChatUsage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ChatToolCall>,
    pub usage: ChatUsage,
}

impl ChatResponse {
    pub fn parse(body: &str) -> Result<Self, TransportError> {
        let root = JsonValue::parse(body)
            .map_err(|error| TransportError::new(format!("invalid chat response JSON: {error}")))?;
        let choice = root
            .get("choices")
            .map(JsonValue::as_array)
            .and_then(|choices| choices.first());
        let message = choice
            .and_then(|value| value.get("message"))
            .or_else(|| root.get("message"));
        let content_value = message
            .and_then(|value| value.get("content"))
            .or_else(|| choice.and_then(|value| value.get("text")));
        let content = content_text(content_value);
        let calls = message
            .and_then(|value| value.get("tool_calls"))
            .or_else(|| choice.and_then(|value| value.get("tool_calls")))
            .map(JsonValue::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(parse_tool_call)
            .collect();
        let usage = root.get("usage");
        Ok(Self {
            content,
            tool_calls: calls,
            usage: ChatUsage {
                prompt_tokens: integer(usage.and_then(|value| value.get("prompt_tokens"))),
                completion_tokens: integer(usage.and_then(|value| value.get("completion_tokens"))),
                total_tokens: integer(usage.and_then(|value| value.get("total_tokens"))),
            },
        })
    }

    pub fn is_empty(&self) -> bool {
        self.content.trim().is_empty() && self.tool_calls.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Clone, Eq, PartialEq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
    pub timeout: Duration,
    pub tls_verify: bool,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    *name,
                    if name.eq_ignore_ascii_case("authorization") {
                        "[REDACTED]"
                    } else {
                        value
                    },
                )
            })
            .collect::<Vec<_>>();
        f.debug_struct("HttpRequest")
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body", &self.body)
            .field("timeout", &self.timeout)
            .field("tls_verify", &self.tls_verify)
            .finish()
    }
}

pub trait ChatTransport {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransportError {
    pub message: String,
    pub http_status: Option<u16>,
}

impl TransportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
        }
    }

    pub fn http(status: u16, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self {
            message: format!(
                "HTTP {status}: {}",
                if detail.trim().is_empty() {
                    "request failed"
                } else {
                    detail.trim()
                }
            ),
            http_status: Some(status),
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransportError {}

impl From<ConfigError> for TransportError {
    fn from(error: ConfigError) -> Self {
        Self::new(error.to_string())
    }
}

pub fn complete(
    config: &ProviderConfig,
    request: &ChatRequest,
    timeout: Duration,
    transport: &impl ChatTransport,
) -> Result<ChatResponse, TransportError> {
    config.validate_for_request()?;
    let request = HttpRequest {
        url: config.chat_completions_url(),
        headers: config.request_headers(),
        body: request.json_body(&config.model),
        timeout,
        tls_verify: config.tls_verify,
    };
    let response = transport.post(&request)?;
    if !(200..300).contains(&response.status) {
        return Err(TransportError::http(
            response.status,
            error_detail(&response.body),
        ));
    }
    ChatResponse::parse(&response.body)
}

fn error_detail(body: &str) -> String {
    JsonValue::parse(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.get("message").or(Some(error)))
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(400).collect())
}

fn content_text(value: Option<&JsonValue>) -> String {
    match value {
        Some(JsonValue::Str(text)) => text.to_owned(),
        Some(JsonValue::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.as_str().or_else(|| {
                    part.get("text")
                        .or_else(|| part.get("content"))
                        .and_then(JsonValue::as_str)
                })
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn parse_tool_call(value: &JsonValue) -> Option<ChatToolCall> {
    let function = value.get("function").unwrap_or(value);
    let name = function.get("name").and_then(JsonValue::as_str)?.to_owned();
    let arguments = match function.get("arguments") {
        Some(JsonValue::Str(raw)) => {
            JsonValue::parse(raw).unwrap_or_else(|_| JsonValue::Str(raw.to_owned()))
        }
        Some(value) => value.clone(),
        None => JsonValue::Object(Vec::new()),
    };
    Some(ChatToolCall {
        id: value
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned(),
        name,
        arguments,
    })
}

fn tool_call_json(call: &ChatToolCall) -> JsonValue {
    object(vec![
        ("id", string(&call.id)),
        ("type", string("function")),
        (
            "function",
            object(vec![
                ("name", string(&call.name)),
                ("arguments", string(&call.arguments.to_compact_string())),
            ]),
        ),
    ])
}

fn integer(value: Option<&JsonValue>) -> i64 {
    match value {
        Some(JsonValue::Int(value)) => (*value).max(0),
        Some(JsonValue::Float(value)) => (*value as i64).max(0),
        _ => 0,
    }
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
    use crate::providers::{ProviderConfig, ProviderSettings, SecretString};

    struct FakeTransport(HttpResponse);

    impl ChatTransport for FakeTransport {
        fn post(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
            assert!(request.body.contains("\"stream\":false"));
            assert!(!format!("{request:?}").contains("secret-key"));
            Ok(self.0.clone())
        }
    }

    #[test]
    fn request_shape_is_openai_compatible_without_tool_choice() {
        let request = ChatRequest {
            messages: vec![ChatMessage::new("user", "why?")],
            tools: vec![object(vec![("type", string("function"))])],
            max_tokens: Some(42),
        };
        let json = request.json_body("model");
        assert_eq!(
            JsonValue::parse(&json)
                .unwrap()
                .get("model")
                .and_then(JsonValue::as_str),
            Some("model")
        );
        assert!(json.contains("\"max_tokens\":42"));
        assert!(json.contains("\"tools\""));
        assert!(!json.contains("tool_choice"));
    }

    #[test]
    fn response_reads_text_tools_and_usage() {
        let body = r#"{"choices":[{"message":{"content":[{"type":"text","text":"Done"}],"tool_calls":[{"id":"c1","function":{"name":"investigate","arguments":"{\"task\":\"CS[22]\"}"}}]}}],"usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}"#;
        let response = ChatResponse::parse(body).unwrap();
        assert_eq!(response.content, "Done");
        assert_eq!(response.tool_calls[0].name, "investigate");
        assert_eq!(
            response.tool_calls[0]
                .arguments
                .get("task")
                .and_then(JsonValue::as_str),
            Some("CS[22]")
        );
        assert_eq!(response.usage.total_tokens, 15);
    }

    #[test]
    fn request_serializes_canonical_assistant_and_tool_followups() {
        let call = ChatToolCall {
            id: "call_7".to_owned(),
            name: "investigate".to_owned(),
            arguments: object(vec![("task", string("CS[22]"))]),
        };
        let request = ChatRequest {
            messages: vec![
                ChatMessage::assistant_tool_calls("", vec![call]),
                ChatMessage::tool_result("call_7", "investigate", r#"{"ok":true}"#),
            ],
            tools: Vec::new(),
            max_tokens: None,
        };
        let value = JsonValue::parse(&request.json_body("model")).unwrap();
        let messages = value.get("messages").unwrap().as_array();
        assert!(matches!(messages[0].get("content"), Some(JsonValue::Null)));
        assert_eq!(
            messages[0].get("tool_calls").unwrap().as_array()[0]
                .get("function")
                .unwrap()
                .get("arguments")
                .and_then(JsonValue::as_str),
            Some(r#"{"task":"CS[22]"}"#)
        );
        assert_eq!(
            messages[1].get("tool_call_id").and_then(JsonValue::as_str),
            Some("call_7")
        );
        assert_eq!(
            messages[1].get("name").and_then(JsonValue::as_str),
            Some("investigate")
        );
    }

    #[test]
    fn complete_validates_builds_and_parses() {
        let settings = ProviderSettings {
            preset_id: "openai".to_owned(),
            api_key: SecretString::new("secret-key"),
            ..ProviderSettings::default()
        };
        let config = ProviderConfig::resolve(&settings, |_| None);
        let transport = FakeTransport(HttpResponse {
            status: 200,
            body: r#"{"choices":[{"message":{"content":"answer"}}]}"#.to_owned(),
        });
        let response = complete(
            &config,
            &ChatRequest {
                messages: vec![ChatMessage::new("user", "question")],
                tools: Vec::new(),
                max_tokens: None,
            },
            Duration::from_secs(120),
            &transport,
        )
        .unwrap();
        assert_eq!(response.content, "answer");
    }

    #[test]
    fn http_errors_extract_provider_message() {
        let error =
            TransportError::http(503, error_detail(r#"{"error":{"message":"high demand"}}"#));
        assert_eq!(error.to_string(), "HTTP 503: high demand");
    }
}
