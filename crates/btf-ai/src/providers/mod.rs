//! OpenAI-compatible provider configuration shared by the GUI and CLI.
//!
//! This module deliberately contains no HTTP client. It resolves presets,
//! credentials, endpoints, and request headers so a transport can be injected
//! without making provider settings depend on a networking crate. Never put an
//! API key in a preset or compile one into the executable.

use std::fmt;

pub const DEFAULT_PRESET_ID: &str = "ollama";
pub const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";
pub const DEFAULT_MODEL: &str = "qwen3.5:9b";

pub const LOCAL_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "0.0.0.0",
    "::1",
    "host.docker.internal",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuiltinPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    pub model: &'static str,
    pub api_key_env: &'static str,
}

pub const BUILTIN_PRESETS: &[BuiltinPreset] = &[
    BuiltinPreset {
        id: "custom",
        label: "Custom",
        base_url: "",
        model: "",
        api_key_env: "",
    },
    BuiltinPreset {
        id: "ollama",
        label: "Ollama",
        base_url: DEFAULT_BASE_URL,
        model: DEFAULT_MODEL,
        api_key_env: "OLLAMA_API_KEY",
    },
    BuiltinPreset {
        id: "openai",
        label: "OpenAI",
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini",
        api_key_env: "OPENAI_API_KEY",
    },
    BuiltinPreset {
        id: "gemini",
        label: "Google Gemini",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        model: "gemini-flash-lite-latest",
        api_key_env: "GEMINI_API_KEY",
    },
];

pub fn builtin_preset(id: &str) -> Option<BuiltinPreset> {
    let id = normalize_preset_id(id);
    BUILTIN_PRESETS.iter().copied().find(|row| row.id == id)
}

/// Convert a display/import name to the stable settings identifier used by V1.
/// Well-formed unknown identifiers are retained for imported providers.
pub fn normalize_preset_id(raw: &str) -> String {
    let Some(id) = sanitize_preset_id(raw) else {
        return DEFAULT_PRESET_ID.to_owned();
    };
    match id.as_str() {
        "chatgpt" | "open_ai" => "openai".to_owned(),
        "openai_compatible" => "custom".to_owned(),
        "google" | "google_gemini" | "gemini_openai" => "gemini".to_owned(),
        "ollama_cloud" | "local" => "ollama".to_owned(),
        _ => id,
    }
}

pub fn sanitize_preset_id(raw: &str) -> Option<String> {
    let mut id = String::with_capacity(raw.len());
    let mut previous_underscore = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        let ch = match ch {
            '-' | ' ' => '_',
            ch if ch.is_ascii_alphanumeric() || ch == '_' => ch,
            _ => continue,
        };
        if ch == '_' {
            if previous_underscore || id.is_empty() {
                continue;
            }
            previous_underscore = true;
        } else {
            previous_underscore = false;
        }
        id.push(ch);
    }
    while id.ends_with('_') {
        id.pop();
    }
    let valid = id.len() <= 32 && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase);
    valid.then_some(id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthMode {
    None,
    ApiKey,
    Browser,
}

impl AuthMode {
    pub fn parse(value: &str, preset_id: &str, base_url: &str) -> Self {
        match value
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "none" | "local" | "no" | "off" => Self::None,
            "api_key" | "apikey" | "api" | "key" | "token" => Self::ApiKey,
            "browser" | "sign_in" | "signin" | "login" | "oauth" => Self::Browser,
            _ if normalize_preset_id(preset_id) == "ollama" || is_local_host(base_url) => {
                Self::None
            }
            _ => Self::ApiKey,
        }
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(normalize_api_key(&value.into()))
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_empty() {
            "SecretString(empty)"
        } else {
            "SecretString([REDACTED])"
        })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProviderSettings {
    pub preset_id: String,
    pub base_url: String,
    pub model: String,
    pub api_key: SecretString,
    pub api_key_env: String,
    pub auth_mode: String,
    pub tls_verify: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialSource {
    Saved,
    Environment,
    None,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedCredential {
    pub key: SecretString,
    pub source: CredentialSource,
    pub env_name: String,
    pub env_available: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderConfig {
    pub preset_id: String,
    pub base_url: String,
    pub model: String,
    pub credential: ResolvedCredential,
    pub auth_mode: AuthMode,
    pub tls_verify: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    MissingBaseUrl,
    MissingModel,
    InvalidBaseUrl,
    MissingApiKey,
    BrowserAuthNeedsInteractiveSignIn,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingBaseUrl => "AI provider base URL is required",
            Self::MissingModel => "AI provider model is required",
            Self::InvalidBaseUrl => "AI provider base URL must use http:// or https://",
            Self::MissingApiKey => {
                "API key required for remote endpoint (save a key or configure the preset's environment variable)"
            }
            Self::BrowserAuthNeedsInteractiveSignIn => {
                "browser authentication requires an interactive sign-in session"
            }
        })
    }
}

impl std::error::Error for ConfigError {}

impl ProviderConfig {
    pub fn resolve(settings: &ProviderSettings, read_env: impl Fn(&str) -> Option<String>) -> Self {
        let preset_id = normalize_preset_id(&settings.preset_id);
        let preset = builtin_preset(&preset_id);
        let default_base = preset.map_or("", |row| row.base_url);
        let default_model = preset.map_or("", |row| row.model);
        let default_env = preset.map_or("", |row| row.api_key_env);
        let base_url = normalize_base_url(if settings.base_url.trim().is_empty() {
            default_base
        } else {
            &settings.base_url
        });
        let model = if settings.model.trim().is_empty() {
            default_model.to_owned()
        } else {
            settings.model.trim().to_owned()
        };
        let env_name = if settings.api_key_env.trim().is_empty() {
            default_env.to_owned()
        } else {
            settings.api_key_env.trim().to_owned()
        };
        let env_key = if env_name.is_empty() {
            SecretString::default()
        } else {
            SecretString::new(read_env(&env_name).unwrap_or_default())
        };
        let (key, source) = if !settings.api_key.is_empty() {
            (settings.api_key.clone(), CredentialSource::Saved)
        } else if !env_key.is_empty() {
            (env_key.clone(), CredentialSource::Environment)
        } else {
            (SecretString::default(), CredentialSource::None)
        };
        let auth_mode = AuthMode::parse(&settings.auth_mode, &preset_id, &base_url);

        Self {
            preset_id,
            base_url,
            model,
            credential: ResolvedCredential {
                key,
                source,
                env_name,
                env_available: !env_key.is_empty(),
            },
            auth_mode,
            tls_verify: settings.tls_verify.unwrap_or(true),
        }
    }

    pub fn validate_for_request(&self) -> Result<(), ConfigError> {
        if self.base_url.is_empty() {
            return Err(ConfigError::MissingBaseUrl);
        }
        if !self.base_url.starts_with("http://") && !self.base_url.starts_with("https://") {
            return Err(ConfigError::InvalidBaseUrl);
        }
        if self.model.is_empty() {
            return Err(ConfigError::MissingModel);
        }
        if self.auth_mode == AuthMode::Browser {
            return Err(ConfigError::BrowserAuthNeedsInteractiveSignIn);
        }
        if self.auth_mode == AuthMode::ApiKey
            && !is_local_host(&self.base_url)
            && self.credential.key.is_empty()
        {
            return Err(ConfigError::MissingApiKey);
        }
        Ok(())
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    /// Headers are created only at the transport boundary. Callers must not log
    /// the returned values because the authorization header contains the key.
    pub fn request_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = vec![("Content-Type", "application/json".to_owned())];
        if !self.credential.key.is_empty() {
            headers.push((
                "Authorization",
                format!("Bearer {}", self.credential.key.expose_secret()),
            ));
        }
        headers
    }
}

pub fn normalize_base_url(value: &str) -> String {
    let mut url = if value.trim().is_empty() {
        DEFAULT_BASE_URL.to_owned()
    } else {
        value.trim().trim_end_matches('/').to_owned()
    };
    let lower = url.to_ascii_lowercase();
    for suffix in ["/chat/completions", "/completions"] {
        if lower.ends_with(suffix) {
            url.truncate(url.len() - suffix.len());
            url = url.trim_end_matches('/').to_owned();
            break;
        }
    }
    if url.to_ascii_lowercase().ends_with("/api") {
        url.truncate(url.len() - 4);
        url = url.trim_end_matches('/').to_owned();
    }
    let after_scheme = url.split_once("://").map_or(url.as_str(), |(_, tail)| tail);
    if !after_scheme.contains('/') {
        url.push_str("/v1");
    }
    url
}

pub fn normalize_api_key(value: &str) -> String {
    let without_noise: String = value
        .trim()
        .chars()
        .filter(|ch| {
            !matches!(
                ch,
                '\u{feff}' | '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{00a0}'
            )
        })
        .filter(|ch| ('\u{20}'..='\u{7e}').contains(ch))
        .collect();
    let mut key = without_noise.trim().trim_matches(['\"', '\'']).trim();
    if key.len() >= 7 && key[..7].eq_ignore_ascii_case("bearer ") {
        key = key[7..].trim().trim_matches(['\"', '\'']).trim();
    }
    match key.to_ascii_lowercase().as_str() {
        "gemini_api_key" | "your-api-key" | "your_api_key" | "api_key" | "openai_api_key"
        | "<api-key>" | "xxx" => String::new(),
        _ => key.to_owned(),
    }
}

pub fn parse_tls_verify(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "no" | "off" | "disable" | "disabled" | "insecure" => false,
        "1" | "true" | "yes" | "on" | "enable" | "enabled" | "secure" => true,
        _ => default,
    }
}

pub fn is_local_host(value: &str) -> bool {
    let normalized = normalize_base_url(value);
    let authority = normalized
        .split_once("://")
        .map_or(normalized.as_str(), |(_, tail)| tail)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(rest, |(host, _)| host)
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    LOCAL_HOSTS
        .iter()
        .any(|local| host.eq_ignore_ascii_case(local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_match_v1() {
        assert_eq!(BUILTIN_PRESETS.len(), 4);
        assert_eq!(builtin_preset("chatgpt").unwrap().id, "openai");
        assert_eq!(builtin_preset("google-gemini").unwrap().id, "gemini");
        assert_eq!(normalize_preset_id("Open Router"), "open_router");
        assert_eq!(normalize_preset_id("123 invalid"), DEFAULT_PRESET_ID);
    }

    #[test]
    fn base_url_normalization_matches_v1() {
        assert_eq!(normalize_base_url(""), DEFAULT_BASE_URL);
        assert_eq!(
            normalize_base_url("http://localhost:11434/api"),
            DEFAULT_BASE_URL
        );
        assert_eq!(
            normalize_base_url("https://example.com"),
            "https://example.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://example.com/v1/chat/completions/"),
            "https://example.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://example.com/vendor/openai"),
            "https://example.com/vendor/openai"
        );
    }

    #[test]
    fn local_host_detection_handles_ports_and_ipv6() {
        for url in [
            "localhost:11434",
            "http://127.0.0.1:8000/v1",
            "http://[::1]:11434/v1",
            "http://host.docker.internal:11434",
        ] {
            assert!(is_local_host(url), "{url}");
        }
        assert!(!is_local_host("https://localhost.example.com/v1"));
    }

    #[test]
    fn api_keys_are_cleaned_and_debug_is_redacted() {
        let key = SecretString::new(" \u{feff}'Bearer secret-123' \u{200b}");
        assert_eq!(key.expose_secret(), "secret-123");
        assert_eq!(format!("{key:?}"), "SecretString([REDACTED])");
        assert!(SecretString::new("YOUR-API-KEY").is_empty());
    }

    #[test]
    fn resolves_only_the_active_presets_environment_variable() {
        let settings = ProviderSettings {
            preset_id: "gemini".to_owned(),
            ..ProviderSettings::default()
        };
        let config = ProviderConfig::resolve(&settings, |name| match name {
            "OPENAI_API_KEY" => Some("wrong-key".to_owned()),
            "GEMINI_API_KEY" => Some("gemini-key".to_owned()),
            _ => None,
        });
        assert_eq!(config.credential.source, CredentialSource::Environment);
        assert_eq!(config.credential.key.expose_secret(), "gemini-key");
        assert_eq!(config.credential.env_name, "GEMINI_API_KEY");
    }

    #[test]
    fn saved_key_wins_but_environment_availability_is_retained() {
        let settings = ProviderSettings {
            preset_id: "openai".to_owned(),
            api_key: SecretString::new("saved"),
            ..ProviderSettings::default()
        };
        let config = ProviderConfig::resolve(&settings, |_| Some("environment".to_owned()));
        assert_eq!(config.credential.source, CredentialSource::Saved);
        assert_eq!(config.credential.key.expose_secret(), "saved");
        assert!(config.credential.env_available);
    }

    #[test]
    fn local_provider_needs_no_key() {
        let config = ProviderConfig::resolve(&ProviderSettings::default(), |_| None);
        assert_eq!(config.auth_mode, AuthMode::None);
        assert_eq!(config.validate_for_request(), Ok(()));
        assert_eq!(
            config.chat_completions_url(),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(config.request_headers().len(), 1);
    }

    #[test]
    fn remote_provider_requires_its_key() {
        let settings = ProviderSettings {
            preset_id: "openai".to_owned(),
            ..ProviderSettings::default()
        };
        let missing = ProviderConfig::resolve(&settings, |_| None);
        assert_eq!(
            missing.validate_for_request(),
            Err(ConfigError::MissingApiKey)
        );

        let configured = ProviderConfig::resolve(&settings, |_| Some("key".to_owned()));
        assert_eq!(configured.validate_for_request(), Ok(()));
        assert_eq!(
            configured.request_headers()[1],
            ("Authorization", "Bearer key".to_owned())
        );
    }

    #[test]
    fn custom_provider_uses_explicit_values() {
        let settings = ProviderSettings {
            preset_id: "openrouter".to_owned(),
            base_url: "https://openrouter.ai/api/v1/".to_owned(),
            model: "vendor/model".to_owned(),
            api_key_env: "OPENROUTER_API_KEY".to_owned(),
            tls_verify: Some(false),
            ..ProviderSettings::default()
        };
        let config = ProviderConfig::resolve(&settings, |name| {
            (name == "OPENROUTER_API_KEY").then(|| "router-key".to_owned())
        });
        assert_eq!(config.preset_id, "openrouter");
        assert_eq!(config.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(config.model, "vendor/model");
        assert!(!config.tls_verify);
        assert_eq!(config.validate_for_request(), Ok(()));
    }

    #[test]
    fn auth_and_tls_aliases_match_v1() {
        assert_eq!(AuthMode::parse("OAuth", "openai", ""), AuthMode::Browser);
        assert_eq!(AuthMode::parse("token", "custom", ""), AuthMode::ApiKey);
        assert!(!parse_tls_verify("insecure", true));
        assert!(parse_tls_verify("enabled", false));
        assert!(parse_tls_verify("nonsense", true));
    }
}
