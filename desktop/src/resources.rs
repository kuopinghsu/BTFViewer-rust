//! Resources compiled into the executable (TODO §23): normal execution
//! never reads an adjacent resource folder. The window icon, toolbar/rail
//! icons and the Slint UI are embedded by `slint-build`; the report's CSS
//! and every Statistics help text live in the Rust sources that use them;
//! the default AI prompts are embedded by `btf_ai::prompts`; this module
//! holds the schema metadata the `version` command prints.

/// `(what, identifier)` for every versioned data format this build reads
/// or writes, so a bug report or CI log can say exactly which schemas were
/// in play (TODO §23 "schema metadata", §28 compatibility).
pub fn schema_versions() -> Vec<(&'static str, String)> {
    vec![
        (
            "statistics report",
            btf_report::json::report::STATS_REPORT_SCHEMA.to_string(),
        ),
        (
            "portable session",
            format!("v{}", crate::session::SESSION_VERSION),
        ),
        (
            "user settings",
            format!("v{}", crate::settings::SETTINGS_VERSION),
        ),
        ("AI prompts", prompt_digest()),
    ]
}

/// The embedded AI prompt set: how many prompts, and a short SHA-256 of
/// their text, so a changed prompt is visible in `btfviewer version`.
pub fn prompt_digest() -> String {
    let prompts = btf_ai::prompts::resources();
    let mut all = String::new();
    for (path, text) in &prompts {
        all.push_str(path);
        all.push('\n');
        all.push_str(text);
    }
    let hash = btf_core::format::sha256::sha256_hex(all.as_bytes());
    format!("{} embedded ({})", prompts.len(), &hash[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_metadata_names_every_format() {
        let v = schema_versions();
        assert!(v.iter().any(|(_, id)| id == "btf-viewer-stats/2"));
        assert!(v
            .iter()
            .any(|(k, id)| *k == "portable session" && id == "v3"));
        assert!(v
            .iter()
            .any(|(k, id)| *k == "AI prompts" && id.starts_with("7 embedded (")));
    }
}
