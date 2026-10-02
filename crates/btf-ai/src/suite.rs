//! Live `ai-test` XML suite loading and model selection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roxmltree::{Document, Node};

use crate::providers::{is_local_host, normalize_base_url, parse_tls_verify, SecretString};

const MAX_SUITE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct SuiteEndpoint {
    pub base_url: String,
    pub tls_verify: bool,
    pub api_key: SecretString,
    pub api_key_env: String,
    pub preset_id: String,
    pub timeout_s: f64,
}

impl Default for SuiteEndpoint {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            tls_verify: true,
            api_key: SecretString::default(),
            api_key_env: String::new(),
            preset_id: String::new(),
            timeout_s: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SuiteModel {
    pub id: String,
    pub endpoint: SuiteEndpoint,
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BenchmarkSuite {
    pub path: PathBuf,
    pub dataset: PathBuf,
    pub dataset_raw: String,
    pub fail_under: i64,
    pub output: String,
    pub defaults: SuiteEndpoint,
    pub models: Vec<SuiteModel>,
}

impl BenchmarkSuite {
    /// Select models in requested order. With no filter, optional remote
    /// models lacking a key are skipped exactly as in V1.
    pub fn select_models(
        &self,
        models_raw: &str,
        read_env: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<SuiteModel>, String> {
        let wanted = comma_list(models_raw);
        if wanted.is_empty() {
            return Ok(self
                .models
                .iter()
                .filter(|model| {
                    !model.optional
                        || is_local_host(&model.endpoint.base_url)
                        || endpoint_has_key(&model.endpoint, &read_env)
                })
                .cloned()
                .collect());
        }

        let by_id: HashMap<&str, &SuiteModel> = self
            .models
            .iter()
            .map(|model| (model.id.as_str(), model))
            .collect();
        let mut selected = Vec::with_capacity(wanted.len());
        let mut missing = Vec::new();
        for id in wanted {
            match by_id.get(id.as_str()) {
                Some(model) => selected.push((*model).clone()),
                None => missing.push(id),
            }
        }
        if missing.is_empty() {
            Ok(selected)
        } else {
            let known = self
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "model id(s) not in suite XML: {} (have {})",
                missing.join(", "),
                if known.is_empty() { "(none)" } else { &known }
            ))
        }
    }
}

fn endpoint_has_key(endpoint: &SuiteEndpoint, read_env: &impl Fn(&str) -> Option<String>) -> bool {
    if !endpoint.api_key.is_empty() {
        return true;
    }
    !endpoint.api_key_env.is_empty()
        && read_env(&endpoint.api_key_env).is_some_and(|value| !SecretString::new(value).is_empty())
}

pub fn load_benchmark_suite(path: &Path) -> Result<BenchmarkSuite, String> {
    if !path.is_file() {
        return Err(format!("benchmark suite not found: {}", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SUITE_BYTES {
        return Err(format!(
            "benchmark suite is too large (maximum {MAX_SUITE_BYTES} bytes)"
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| format!("invalid benchmark XML {}: not UTF-8", path.display()))?;
    parse_benchmark_suite(text, path)
}

pub fn parse_benchmark_suite(text: &str, path: &Path) -> Result<BenchmarkSuite, String> {
    if text.len() > MAX_SUITE_BYTES {
        return Err(format!(
            "benchmark suite is too large (maximum {MAX_SUITE_BYTES} bytes)"
        ));
    }
    let document = Document::parse(text)
        .map_err(|error| format!("invalid benchmark XML {}: {error}", path.display()))?;
    let root = document.root_element();
    let root_name = root.tag_name().name().to_ascii_lowercase();
    if !matches!(root_name.as_str(), "ai-benchmark" | "benchmark" | "suite") {
        return Err(format!(
            "benchmark XML root must be <ai-benchmark> (got <{}>)",
            root.tag_name().name()
        ));
    }

    let defaults = child(root, &["endpoint", "defaults"])
        .map_or_else(SuiteEndpoint::default, |node| parse_endpoint(node, None));
    let model_parent = child(root, &["models"]).unwrap_or(root);
    let mut models = Vec::new();
    for node in model_parent
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "model")
    {
        let id = attribute(node, &["id", "name"])
            .or_else(|| node.text().map(str::trim).filter(|value| !value.is_empty()))
            .unwrap_or_default()
            .to_owned();
        if id.is_empty() {
            continue;
        }
        let endpoint = parse_endpoint(node, Some(&defaults));
        if endpoint.base_url.is_empty() {
            return Err(format!(
                "model {id:?} has no base-url (set <endpoint> or per-model)"
            ));
        }
        let optional = attribute(node, &["optional", "opt"])
            .is_some_and(|value| parse_tls_verify(value, false));
        models.push(SuiteModel {
            id,
            endpoint,
            optional,
        });
    }
    if models.is_empty() {
        return Err("benchmark XML has no <model id=...> entries".to_owned());
    }

    let dataset_raw = child_text(root, &["dataset"])
        .filter(|value| !value.is_empty())
        .unwrap_or("tests/ai")
        .to_owned();
    let dataset = resolve_path(&dataset_raw, path);
    let fail_under = child_text(root, &["fail-under", "fail_under"])
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let output = child_text(root, &["output"]).unwrap_or_default().to_owned();
    let suite_path = path
        .canonicalize()
        .unwrap_or_else(|_| absolute_from_current(path));

    Ok(BenchmarkSuite {
        path: suite_path,
        dataset,
        dataset_raw,
        fail_under,
        output,
        defaults,
        models,
    })
}

fn parse_endpoint(node: Node<'_, '_>, defaults: Option<&SuiteEndpoint>) -> SuiteEndpoint {
    let mut endpoint = defaults.cloned().unwrap_or_default();
    let url = child_text(node, &["base-url", "base_url", "url"])
        .or_else(|| attribute(node, &["base-url", "base_url"]));
    if let Some(url) = url.filter(|value| !value.is_empty()) {
        endpoint.base_url = normalize_base_url(url);
    }

    let tls = child(node, &["tls-verify", "tls_verify"])
        .and_then(|item| text(item).or_else(|| item.attribute("value")))
        .or_else(|| attribute(node, &["tls-verify", "tls_verify"]));
    if let Some(value) = tls {
        endpoint.tls_verify = parse_tls_verify(value, true);
    }
    if attribute(node, &["insecure"]).is_some_and(|value| parse_tls_verify(value, false)) {
        endpoint.tls_verify = false;
    }

    if let Some(key_node) = child(node, &["api-key", "api_key"]) {
        let env_name = key_node.attribute("env").unwrap_or_default().trim();
        let key = text(key_node).unwrap_or_default();
        endpoint.api_key_env = env_name.to_owned();
        endpoint.api_key = SecretString::new(key);
    } else if let Some(env_name) = attribute(node, &["api-key-env", "api_key_env"]) {
        endpoint.api_key_env = env_name.trim().to_owned();
        endpoint.api_key = SecretString::default();
    }

    if let Some(preset) = child_text(node, &["preset"])
        .or_else(|| attribute(node, &["preset"]))
        .filter(|value| !value.is_empty())
    {
        endpoint.preset_id = preset.to_owned();
    }
    if let Some(timeout) = child_text(node, &["timeout-s", "timeout_s", "timeout"])
        .or_else(|| attribute(node, &["timeout-s", "timeout_s"]))
        .and_then(|value| value.parse::<f64>().ok())
    {
        endpoint.timeout_s = timeout;
    }
    endpoint
}

fn child<'a>(node: Node<'a, 'a>, names: &[&str]) -> Option<Node<'a, 'a>> {
    node.children()
        .find(|child| child.is_element() && names.contains(&child.tag_name().name()))
}

fn text<'a>(node: Node<'a, 'a>) -> Option<&'a str> {
    node.text().map(str::trim).filter(|value| !value.is_empty())
}

fn child_text<'a>(node: Node<'a, 'a>, names: &[&str]) -> Option<&'a str> {
    child(node, names).and_then(text)
}

fn attribute<'a>(node: Node<'a, 'a>, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| node.attribute(*name))
        .map(str::trim)
}

fn comma_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

fn resolve_path(raw: &str, suite_path: &Path) -> PathBuf {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return candidate.to_owned();
    }
    let cwd_candidate = absolute_from_current(candidate);
    if cwd_candidate.exists() {
        return cwd_candidate;
    }
    let suite_candidate = suite_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(candidate);
    if suite_candidate.exists() {
        return suite_candidate.canonicalize().unwrap_or(suite_candidate);
    }
    cwd_candidate
}

fn absolute_from_current(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_suite_matches_v1_defaults_and_overrides() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/ai/benchmark.xml");
        let suite = load_benchmark_suite(&path).unwrap();
        assert_eq!(suite.dataset_raw, "tests/ai");
        assert_eq!(suite.fail_under, 0);
        assert_eq!(suite.output, "AI_BENCHMARK.md");
        assert_eq!(suite.models.len(), 5);
        assert_eq!(suite.defaults.base_url, "http://localhost:11434/v1");
        assert!(!suite.defaults.tls_verify);
        assert_eq!(suite.defaults.timeout_s, 600.0);

        let gemini = &suite.models[2];
        assert_eq!(gemini.id, "gemini-3.8-flash");
        assert_eq!(gemini.endpoint.preset_id, "gemini");
        assert_eq!(gemini.endpoint.api_key_env, "GEMINI_API_KEY");
        assert!(gemini.endpoint.tls_verify);
        assert_eq!(gemini.endpoint.timeout_s, 300.0);
        assert!(format!("{:?}", gemini.endpoint).contains("SecretString(empty)"));
    }

    #[test]
    fn endpoint_defaults_are_inherited_and_keys_are_redacted() {
        let xml = r#"<suite>
          <dataset>fixtures</dataset>
          <endpoint base-url="https://example.com" tls-verify="false" timeout-s="42">
            <api-key>Bearer secret</api-key>
          </endpoint>
          <models><model id="one"/><model id="two" base-url="http://localhost:9/api"/></models>
        </suite>"#;
        let suite = parse_benchmark_suite(xml, Path::new("suite.xml")).unwrap();
        assert_eq!(suite.models[0].endpoint.base_url, "https://example.com/v1");
        assert_eq!(suite.models[0].endpoint.timeout_s, 42.0);
        assert!(!suite.models[0].endpoint.tls_verify);
        assert_eq!(suite.models[0].endpoint.api_key.expose_secret(), "secret");
        assert!(!format!("{suite:?}").contains("secret"));
        assert_eq!(suite.models[1].endpoint.base_url, "http://localhost:9/v1");
    }

    #[test]
    fn optional_remote_models_without_credentials_are_skipped() {
        let xml = r#"<ai-benchmark><models>
          <model id="local" base-url="http://localhost:11434/v1" optional="true"/>
          <model id="missing" base-url="https://example.com/v1" optional="true" api-key-env="MISSING"/>
          <model id="configured" base-url="https://example.com/v1" optional="true" api-key-env="PRESENT"/>
          <model id="required" base-url="https://example.com/v1"/>
        </models></ai-benchmark>"#;
        let suite = parse_benchmark_suite(xml, Path::new("suite.xml")).unwrap();
        let selected = suite
            .select_models("", |name| (name == "PRESENT").then(|| "key".to_owned()))
            .unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["local", "configured", "required"]
        );

        let explicit = suite.select_models("missing,local", |_| None).unwrap();
        assert_eq!(
            explicit
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["missing", "local"]
        );
    }

    #[test]
    fn invalid_or_incomplete_suites_are_rejected() {
        let path = Path::new("bad.xml");
        assert!(parse_benchmark_suite("<wrong/>", path)
            .unwrap_err()
            .contains("root must be"));
        assert!(
            parse_benchmark_suite("<suite><model id='x'/></suite>", path)
                .unwrap_err()
                .contains("has no base-url")
        );
        assert!(parse_benchmark_suite("<suite/>", path)
            .unwrap_err()
            .contains("no <model"));
    }

    #[test]
    fn model_filter_preserves_order_and_reports_unknown_ids() {
        let xml = r#"<suite><endpoint><base-url>http://localhost:1</base-url></endpoint>
          <models><model id="a"/><model id="b"/></models></suite>"#;
        let suite = parse_benchmark_suite(xml, Path::new("suite.xml")).unwrap();
        let selected = suite.select_models("b,a", |_| None).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(
            suite.select_models("c", |_| None).unwrap_err(),
            "model id(s) not in suite XML: c (have a, b)"
        );
    }
}
