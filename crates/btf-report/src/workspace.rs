//! Portable Workspace (`.btfw`, TODO §18 "workspace attachment", §26, §28):
//! a versioned ZIP that carries one saved investigation — the trace (or a
//! reference to it), the view state, the deterministic analysis (health +
//! findings), the investigation notebook, an optional AI case and an
//! optional rendered report. Port of V1 `workspace.py`; a workspace saved by
//! V1 opens here and one saved here opens in V1 (and in any ZIP tool).
//!
//! ```text
//! manifest.json
//! trace/source.btf              (only when the trace is embedded)
//! state/view.json               view state (same object as a portable session)
//! analysis/health.json          trace health
//! analysis/findings.json        investigation findings
//! investigation/bookmarks.json  the investigation
//! investigation/ai_case.json    optional AI case (opaque here)
//! reports/report.html           optional
//! attachments/<name>            optional
//! ```
//!
//! ## Safety (never trust an archive)
//!
//! Opening rejects archives with more than [`MAX_ENTRIES`] entries or a
//! decompressed size over [`MAX_UNCOMPRESSED_BYTES`], refuses entries whose
//! expansion ratio looks like a compression bomb, verifies every CRC, skips
//! member names that are not plain relative POSIX paths (with a warning),
//! caps the manifest, and never executes or fetches anything. Extraction
//! re-checks every name and refuses to write outside the destination.
//! Unknown manifest and member fields are preserved; a *newer* workspace
//! schema opens read-only (never reinterpreted).
//!
//! One difference from V1, forced by having no compressor: entries are
//! **stored**, not deflated, so a saved workspace is larger. Every reader
//! handles both.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use btf_analysis::investigation::Investigation;
use btf_core::format::sha256::sha256_hex;
use btf_core::format::zip::{
    is_unsafe_member_name, list_entries, read_member, write_stored_archive, ZipEntry, ZipError,
};

use crate::investigation::{dump_investigation, investigation_from_json};
use crate::json::report::utc_now_iso;
use crate::json::JsonValue;

pub const WORKSPACE_SCHEMA_PREFIX: &str = "btf-viewer-workspace/";
pub const WORKSPACE_VERSION: i64 = 1;
pub const WORKSPACE_SCHEMA: &str = "btf-viewer-workspace/1";
pub const WORKSPACE_EXT: &str = ".btfw";

pub const MANIFEST: &str = "manifest.json";
pub const TRACE_DIR: &str = "trace/";
pub const TRACE_MEMBER: &str = "trace/source.btf";
pub const STATE_VIEW: &str = "state/view.json";
pub const ANALYSIS_HEALTH: &str = "analysis/health.json";
pub const ANALYSIS_FINDINGS: &str = "analysis/findings.json";
pub const INVESTIGATION_BOOKMARKS: &str = "investigation/bookmarks.json";
pub const INVESTIGATION_AI_CASE: &str = "investigation/ai_case.json";
pub const REPORT_HTML: &str = "reports/report.html";
pub const ATTACHMENTS_PREFIX: &str = "attachments/";
pub const DEMO_PREFIX: &str = "demo/";

/// V1's shared container limits (`zip_container.py`).
pub const MAX_ENTRIES: usize = 4096;
pub const MAX_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_COMPRESSION_RATIO: u64 = 250;
pub const BOMB_MIN_SIZE: u64 = 64 * 1024;
pub const MANIFEST_MAX_BYTES: usize = 1024 * 1024;

const KNOWN_MEMBERS: [&str; 8] = [
    MANIFEST,
    TRACE_MEMBER,
    STATE_VIEW,
    ANALYSIS_HEALTH,
    ANALYSIS_FINDINGS,
    INVESTIGATION_BOOKMARKS,
    INVESTIGATION_AI_CASE,
    REPORT_HTML,
];

fn s(v: &str) -> JsonValue {
    JsonValue::Str(v.to_string())
}

fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        members
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

/// V1 `is_safe_member`: a plain relative POSIX path — no `..`, no absolute,
/// drive, home or UNC roots, no backslashes or NUL; one trailing `/` (a
/// directory entry) is allowed.
pub fn is_safe_member(name: &str) -> bool {
    if name.is_empty() || name != name.trim() {
        return false;
    }
    if name.contains('\\') || name.contains('\0') {
        return false;
    }
    if name.starts_with('/') || name.starts_with('~') {
        return false;
    }
    if name.as_bytes().get(1) == Some(&b':') {
        return false;
    }
    let parts: Vec<&str> = name.split('/').collect();
    let last = parts.len() - 1;
    parts
        .iter()
        .enumerate()
        .all(|(i, p)| !matches!(*p, "." | "..") && !(p.is_empty() && i != last))
}

/// Python's `repr(str)` for the warning text (`'name'`, quotes escaped).
fn py_repr(name: &str) -> String {
    if name.contains('\'') && !name.contains('"') {
        format!("\"{name}\"")
    } else {
        format!("'{}'", name.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// V1 `_sanitize_attachment_name`.
fn sanitize_attachment_name(name: &str) -> String {
    let base = name.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("").trim().to_string();
    let base = base.trim_start_matches('.');
    let base = if base.is_empty() { "attachment" } else { base };
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_alphanumeric() || "-._ ()".contains(*c))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "attachment".to_string()
    } else {
        cleaned.to_string()
    }
}

/// What to save. Every part is optional except the kind's basics.
#[derive(Debug, Clone, Default)]
pub struct SaveParts {
    /// Embed these bytes as the trace member; `None` stores only a reference.
    pub trace_bytes: Option<Vec<u8>>,
    /// Member name for an embedded trace (`trace/source.btf` by default).
    pub trace_member: Option<String>,
    pub trace_ref: String,
    pub trace_name: String,
    pub trace_size: u64,
    pub trace_sha256: String,
    pub view_state: Option<JsonValue>,
    pub health: Option<JsonValue>,
    pub findings: Option<Vec<JsonValue>>,
    pub investigation: Option<Investigation>,
    pub ai_case: Option<JsonValue>,
    pub report_html: Option<String>,
    pub attachments: BTreeMap<String, Vec<u8>>,
    pub analysis_settings: Vec<(String, JsonValue)>,
    pub rule_set_version: String,
    pub locale: String,
    pub btfviewer_version: String,
    /// Keep the original creation time across re-saves.
    pub created: Option<String>,
    pub modified: Option<String>,
}

/// `json.dumps(obj, sort_keys=True, indent=2) + "\n"`.
fn dumps(v: &JsonValue) -> Vec<u8> {
    format!("{}\n", v.to_pretty_string()).into_bytes()
}

/// Serializes a workspace to archive bytes; returns them with the manifest
/// that was written (V1 `save_workspace` without the file handling).
pub fn build_workspace(parts: &SaveParts) -> Result<(Vec<u8>, JsonValue), String> {
    let embedded = parts.trace_bytes.is_some();
    let mut trace_member = parts
        .trace_member
        .clone()
        .unwrap_or_else(|| TRACE_MEMBER.to_string());
    if !(trace_member.starts_with(TRACE_DIR) && is_safe_member(&trace_member)) {
        trace_member = TRACE_MEMBER.to_string();
    }
    let (trace_size, trace_sha) = match &parts.trace_bytes {
        Some(b) => (
            b.len() as u64,
            if parts.trace_sha256.is_empty() {
                sha256_hex(b)
            } else {
                parts.trace_sha256.clone()
            },
        ),
        None => (parts.trace_size, parts.trace_sha256.clone()),
    };

    // Attachments: keep a safe relative sub-path, else sanitize the base name.
    let mut att_items: Vec<(String, Vec<u8>)> = Vec::new();
    let mut att_manifest: Vec<JsonValue> = Vec::new();
    let mut seen: std::collections::HashSet<String> = Default::default();
    for (raw_name, blob) in &parts.attachments {
        let raw = raw_name.replace('\\', "/");
        let raw = raw.trim_matches('/');
        let name = if raw.contains('/') && is_safe_member(raw) {
            raw.to_string()
        } else {
            let mut n = sanitize_attachment_name(raw_name);
            while seen.contains(&n) {
                n.insert(0, '_');
            }
            n
        };
        seen.insert(name.clone());
        att_manifest.push(obj(vec![
            ("name", s(&name)),
            ("size", JsonValue::Int(blob.len() as i64)),
            ("sha256", s(&sha256_hex(blob))),
        ]));
        att_items.push((format!("{ATTACHMENTS_PREFIX}{name}"), blob.clone()));
    }

    let mut contents: Vec<String> = Vec::new();
    if parts.view_state.is_some() {
        contents.push(STATE_VIEW.into());
    }
    if parts.health.is_some() {
        contents.push(ANALYSIS_HEALTH.into());
    }
    if parts.findings.is_some() {
        contents.push(ANALYSIS_FINDINGS.into());
    }
    if parts.investigation.is_some() {
        contents.push(INVESTIGATION_BOOKMARKS.into());
    }
    if parts.ai_case.is_some() {
        contents.push(INVESTIGATION_AI_CASE.into());
    }
    if parts.report_html.is_some() {
        contents.push(REPORT_HTML.into());
    }
    if embedded {
        contents.push(trace_member.clone());
    }
    contents.extend(att_items.iter().map(|(n, _)| n.clone()));
    contents.sort();
    contents.dedup();

    let report_meta = parts.report_html.as_ref().map_or(JsonValue::Null, |h| {
        obj(vec![
            ("path", s(REPORT_HTML)),
            ("size", JsonValue::Int(h.len() as i64)),
            ("sha256", s(&sha256_hex(h.as_bytes()))),
        ])
    });
    let now = utc_now_iso();
    let trace_name = if parts.trace_name.is_empty() && !parts.trace_ref.is_empty() {
        Path::new(&parts.trace_ref)
            .file_name()
            .map_or(String::new(), |n| n.to_string_lossy().into_owned())
    } else {
        parts.trace_name.clone()
    };
    let manifest = obj(vec![
        ("schema", s(WORKSPACE_SCHEMA)),
        ("kind", s("workspace")),
        ("btfviewer_version", s(&parts.btfviewer_version)),
        ("created", s(parts.created.as_deref().unwrap_or(&now))),
        ("modified", s(parts.modified.as_deref().unwrap_or(&now))),
        (
            "trace",
            obj(vec![
                ("name", s(&trace_name)),
                ("size", JsonValue::Int(trace_size as i64)),
                ("sha256", s(&trace_sha)),
                ("embedded", JsonValue::Bool(embedded)),
                ("ref", s(if embedded { "" } else { &parts.trace_ref })),
            ]),
        ),
        (
            "analysis",
            obj(vec![
                (
                    "settings",
                    JsonValue::Object(parts.analysis_settings.clone()),
                ),
                ("rule_set_version", s(&parts.rule_set_version)),
            ]),
        ),
        ("locale", s(&parts.locale)),
        ("report", report_meta),
        ("demo", JsonValue::Null),
        ("attachments", JsonValue::Array(att_manifest)),
        (
            "contents",
            JsonValue::Array(contents.iter().map(|c| s(c)).collect()),
        ),
    ]);

    let mut members: Vec<(String, Vec<u8>)> = vec![(MANIFEST.into(), dumps(&manifest))];
    if let Some(bytes) = &parts.trace_bytes {
        members.push((trace_member, bytes.clone()));
    }
    if let Some(v) = &parts.view_state {
        members.push((STATE_VIEW.into(), dumps(v)));
    }
    if let Some(v) = &parts.health {
        members.push((ANALYSIS_HEALTH.into(), dumps(v)));
    }
    if let Some(list) = &parts.findings {
        members.push((
            ANALYSIS_FINDINGS.into(),
            dumps(&JsonValue::Array(list.clone())),
        ));
    }
    if let Some(inv) = &parts.investigation {
        members.push((
            INVESTIGATION_BOOKMARKS.into(),
            format!("{}\n", dump_investigation(inv)).into_bytes(),
        ));
    }
    if let Some(v) = &parts.ai_case {
        members.push((INVESTIGATION_AI_CASE.into(), dumps(v)));
    }
    if let Some(h) = &parts.report_html {
        members.push((REPORT_HTML.into(), h.clone().into_bytes()));
    }
    members.extend(att_items);
    let bytes = write_stored_archive(&members).map_err(|e| e.to_string())?;
    Ok((bytes, manifest))
}

/// Writes a workspace to `path` atomically (temp file + rename).
pub fn save_workspace(path: &Path, parts: &SaveParts) -> Result<JsonValue, String> {
    let (bytes, manifest) = build_workspace(parts)?;
    let tmp = path.with_extension(format!("btfw.{}.tmp", std::process::id()));
    let write = || -> io::Result<()> {
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(manifest)
}

// -------------------------------------------------------------------- open

/// A workspace as read (V1 `open_workspace`'s result).
#[derive(Debug, Clone)]
pub struct Workspace {
    pub manifest: JsonValue,
    pub schema: String,
    pub kind: String,
    /// A newer schema than this build understands: view, never modify.
    pub read_only: bool,
    pub migrated: bool,
    pub trace_bytes: Option<Vec<u8>>,
    pub trace_embedded: bool,
    pub trace_ref: String,
    pub view_state: Option<JsonValue>,
    pub health: Option<JsonValue>,
    pub findings: Option<JsonValue>,
    pub investigation: Option<Investigation>,
    pub ai_case: Option<JsonValue>,
    pub report_html: Option<String>,
    pub attachments: BTreeMap<String, Vec<u8>>,
    /// Members this version doesn't interpret (kept, not dropped).
    pub extra_members: Vec<String>,
    pub warnings: Vec<String>,
}

fn schema_version(schema: &str) -> Option<i64> {
    schema
        .strip_prefix(WORKSPACE_SCHEMA_PREFIX)?
        .trim()
        .parse()
        .ok()
}

fn zip_error(e: ZipError) -> String {
    match e {
        ZipError::NotAZip => "not a .btfw / ZIP container".to_string(),
        other => other.to_string(),
    }
}

/// Validates the container limits and returns the safe, non-directory
/// members plus warnings for the ones skipped (V1 `read_zip_container`).
/// The safe members of an archive and the warnings for skipped ones.
type Container = (BTreeMap<String, Vec<u8>>, Vec<String>);

fn read_container(bytes: &[u8]) -> Result<Container, String> {
    let entries: Vec<ZipEntry> = list_entries(bytes).map_err(zip_error)?;
    if entries.len() > MAX_ENTRIES {
        return Err(format!(
            "archive has too many entries ({} > {MAX_ENTRIES})",
            entries.len()
        ));
    }
    let mut total = 0u64;
    for e in entries.iter().filter(|e| !e.is_dir()) {
        total = total.saturating_add(e.uncompressed_size());
        if total > MAX_UNCOMPRESSED_BYTES {
            return Err("archive decompressed size exceeds the limit".into());
        }
        if e.uncompressed_size() > BOMB_MIN_SIZE
            && e.compressed_size() > 0
            && e.uncompressed_size() / e.compressed_size() > MAX_COMPRESSION_RATIO
        {
            return Err(format!(
                "archive entry {} looks like a compression bomb",
                py_repr(&e.name)
            ));
        }
    }
    let (mut members, mut warnings) = (BTreeMap::new(), Vec::new());
    for e in entries.iter().filter(|e| !e.is_dir()) {
        if !is_safe_member(&e.name) || is_unsafe_member_name(&e.name) {
            warnings.push(format!("skipped unsafe member name: {}", py_repr(&e.name)));
            continue;
        }
        // `read_member` verifies size and CRC and bounds the inflate.
        let data = read_member(bytes, &entries, &e.name).map_err(|err| match err {
            ZipError::CrcMismatch | ZipError::SizeMismatch => {
                format!("archive entry {} is corrupt", py_repr(&e.name))
            }
            other => other.to_string(),
        })?;
        members.insert(e.name.clone(), data);
    }
    Ok((members, warnings))
}

/// Opens a workspace from archive bytes, in memory; never writes or runs
/// anything.
pub fn open_workspace_bytes(bytes: &[u8]) -> Result<Workspace, String> {
    let (members, mut warnings) = read_container(bytes)?;
    let raw_manifest = members
        .get(MANIFEST)
        .ok_or("workspace has no manifest.json")?;
    if raw_manifest.len() > MANIFEST_MAX_BYTES {
        return Err("manifest.json is implausibly large".into());
    }
    let manifest = JsonValue::parse(&String::from_utf8_lossy(raw_manifest))
        .map_err(|e| format!("manifest.json is not valid JSON: {e}"))?;
    let schema = manifest
        .get("schema")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let ver = schema_version(&schema);
    let read_only = ver.is_some_and(|v| v > WORKSPACE_VERSION);
    // V1 has no migrations yet: an *older* version is stamped current.
    let migrated = ver.is_some_and(|v| v < WORKSPACE_VERSION);
    let manifest = if migrated {
        let mut m = manifest;
        if let JsonValue::Object(fields) = &mut m {
            for (k, v) in fields.iter_mut() {
                if k == "schema" {
                    *v = s(WORKSPACE_SCHEMA);
                }
            }
        }
        m
    } else {
        manifest
    };
    let schema = manifest
        .get("schema")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let trace = manifest.get("trace");
    let embedded = matches!(
        trace.and_then(|t| t.get("embedded")),
        Some(JsonValue::Bool(true))
    );
    let trace_bytes = if embedded {
        // Canonical member first, else the first `trace/*` file (a package
        // built by zipping a folder can keep `trace/source.btf.gz`).
        let name = if members.contains_key(TRACE_MEMBER) {
            Some(TRACE_MEMBER.to_string())
        } else {
            members
                .keys()
                .find(|n| n.starts_with(TRACE_DIR) && !n.ends_with('/'))
                .cloned()
        };
        name.and_then(|n| members.get(&n).cloned()).map(|b| {
            if let Some(want) = trace
                .and_then(|t| t.get("sha256"))
                .and_then(JsonValue::as_str)
                .filter(|w| !w.is_empty())
            {
                if sha256_hex(&b) != want {
                    warnings.push("embedded trace hash does not match the manifest".into());
                }
            }
            b
        })
    } else {
        None
    };
    let json_member = |name: &str| -> Option<JsonValue> {
        JsonValue::parse(&String::from_utf8_lossy(members.get(name)?)).ok()
    };
    let attachments = members
        .iter()
        .filter(|(n, _)| n.starts_with(ATTACHMENTS_PREFIX) && !n.ends_with('/'))
        .map(|(n, b)| (n[ATTACHMENTS_PREFIX.len()..].to_string(), b.clone()))
        .collect();
    let extra_members = members
        .keys()
        .filter(|n| {
            !KNOWN_MEMBERS.contains(&n.as_str())
                && !n.starts_with(ATTACHMENTS_PREFIX)
                && !n.starts_with(DEMO_PREFIX)
                && !n.starts_with(TRACE_DIR)
        })
        .cloned()
        .collect();
    Ok(Workspace {
        kind: manifest
            .get("kind")
            .and_then(JsonValue::as_str)
            .filter(|k| !k.is_empty())
            .unwrap_or("workspace")
            .to_string(),
        read_only,
        migrated,
        trace_embedded: embedded,
        trace_ref: trace
            .and_then(|t| t.get("ref"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        trace_bytes,
        view_state: json_member(STATE_VIEW),
        health: json_member(HEALTH_ALIAS),
        findings: json_member(ANALYSIS_FINDINGS),
        investigation: json_member(INVESTIGATION_BOOKMARKS).map(|v| investigation_from_json(&v)),
        ai_case: json_member(INVESTIGATION_AI_CASE),
        report_html: members
            .get(REPORT_HTML)
            .map(|b| String::from_utf8_lossy(b).into_owned()),
        attachments,
        extra_members,
        warnings,
        schema,
        manifest,
    })
}

const HEALTH_ALIAS: &str = ANALYSIS_HEALTH;

pub fn open_workspace(path: &Path) -> Result<Workspace, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read workspace: {e}"))?;
    open_workspace_bytes(&bytes)
}

/// Whether the workspace's cached analysis can still be trusted for a trace
/// (V1 `workspace_trace_status`): `matches` is `Some` when it can be decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceStatus {
    pub embedded: bool,
    pub referenced: String,
    pub matches: Option<bool>,
    pub reason: &'static str,
}

pub fn trace_status(
    manifest: &JsonValue,
    current_sha256: &str,
    current_size: Option<u64>,
) -> TraceStatus {
    let trace = manifest.get("trace");
    let field = |k: &str| trace.and_then(|t| t.get(k));
    let stored = field("sha256").and_then(JsonValue::as_str).unwrap_or("");
    let embedded = matches!(field("embedded"), Some(JsonValue::Bool(true)));
    let referenced = field("ref")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let mk = |matches, reason| TraceStatus {
        embedded,
        referenced: referenced.clone(),
        matches,
        reason,
    };
    if current_sha256.is_empty() && current_size.is_none() {
        return mk(None, "no current trace to compare");
    }
    if stored.is_empty() {
        return mk(None, "workspace stored no trace hash");
    }
    if !current_sha256.is_empty() {
        return if current_sha256 == stored {
            mk(Some(true), "trace hash matches")
        } else {
            mk(
                Some(false),
                "trace content changed since the workspace was saved",
            )
        };
    }
    let stored_size = field("size").and_then(JsonValue::as_f64).map(|f| f as i64);
    match (current_size, stored_size) {
        (Some(cur), stored) if stored != Some(cur as i64) => mk(
            Some(false),
            "trace size changed since the workspace was saved",
        ),
        _ => mk(None, "size matches but content not verified"),
    }
}

/// Extracts every safe member under `dest`, refusing to write outside it.
/// Returns the paths written.
pub fn extract_workspace(path: &Path, dest: &Path) -> Result<Vec<PathBuf>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read workspace: {e}"))?;
    let (members, _warnings) = read_container(&bytes)?;
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let root = dest.canonicalize().map_err(|e| e.to_string())?;
    let mut written = Vec::new();
    for (name, data) in members {
        let target = root.join(&name);
        // Belt and braces after the name check: the joined path must stay
        // inside the destination.
        if !target.starts_with(&root) {
            return Err(format!(
                "refusing to extract {} outside the destination",
                py_repr(&name)
            ));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&target, data).map_err(|e| e.to_string())?;
        written.push(target);
    }
    Ok(written)
}

/// The manifest alone, migrated like `open_workspace` (fast inspection).
pub fn read_manifest(path: &Path) -> Result<JsonValue, String> {
    open_workspace(path).map(|w| w.manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_analysis::investigation::{BookmarkType, TraceIdentity};

    fn parts() -> SaveParts {
        let mut inv = Investigation::new("Why?", TraceIdentity::default(), None);
        inv.add_bookmark(BookmarkType::Hypothesis, "H", "note", vec![], "", None);
        SaveParts {
            trace_bytes: Some(b"#timeScale us\n100,Core_0,0,T,A,0,resume,\n".to_vec()),
            trace_name: "t.btf".into(),
            view_state: Some(obj(vec![("version", JsonValue::Int(3))])),
            health: Some(obj(vec![("status", s("pass"))])),
            findings: Some(vec![obj(vec![("id", s("f1"))])]),
            investigation: Some(inv),
            report_html: Some("<html>r</html>".into()),
            btfviewer_version: "2.0.0".into(),
            created: Some("2026-01-01T00:00:00+00:00".into()),
            modified: Some("2026-01-02T00:00:00+00:00".into()),
            ..SaveParts::default()
        }
    }

    #[test]
    fn a_saved_workspace_opens_with_everything_intact() {
        let (bytes, manifest) = build_workspace(&parts()).unwrap();
        let ws = open_workspace_bytes(&bytes).unwrap();
        assert_eq!(
            (ws.schema.as_str(), ws.kind.as_str()),
            ("btf-viewer-workspace/1", "workspace")
        );
        assert!(
            !ws.read_only && !ws.migrated && ws.warnings.is_empty(),
            "{:?}",
            ws.warnings
        );
        // Same content (the file has sorted keys; the returned value keeps insertion order).
        assert_eq!(ws.manifest.to_pretty_string(), manifest.to_pretty_string());
        assert_eq!(ws.trace_bytes.as_deref(), parts().trace_bytes.as_deref());
        assert_eq!(
            ws.view_state.as_ref().unwrap().get("version"),
            Some(&JsonValue::Int(3))
        );
        assert_eq!(ws.investigation.as_ref().unwrap().bookmarks.len(), 1);
        assert_eq!(ws.report_html.as_deref(), Some("<html>r</html>"));
        assert_eq!(ws.findings.as_ref().unwrap().as_array().len(), 1);
        // The manifest lists exactly what was written, sorted.
        let contents: Vec<&str> = manifest
            .get("contents")
            .unwrap()
            .as_array()
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        assert_eq!(
            contents,
            [
                "analysis/findings.json",
                "analysis/health.json",
                "investigation/bookmarks.json",
                "reports/report.html",
                "state/view.json",
                "trace/source.btf"
            ]
        );
        let t = manifest.get("trace").unwrap();
        assert_eq!(t.get("embedded"), Some(&JsonValue::Bool(true)));
        assert_eq!(
            t.get("size").and_then(JsonValue::as_f64),
            Some(parts().trace_bytes.unwrap().len() as f64)
        );
        // Saving the same content twice gives identical bytes.
        assert_eq!(bytes, build_workspace(&parts()).unwrap().0);
    }

    #[test]
    fn a_referenced_trace_stores_no_bytes() {
        let mut p = parts();
        p.trace_bytes = None;
        p.trace_ref = "/data/run1/t.btf".into();
        p.trace_name = String::new();
        p.trace_sha256 = "abc".into();
        p.trace_size = 99;
        let ws = open_workspace_bytes(&build_workspace(&p).unwrap().0).unwrap();
        assert!(!ws.trace_embedded && ws.trace_bytes.is_none());
        assert_eq!(ws.trace_ref, "/data/run1/t.btf");
        let t = ws.manifest.get("trace").unwrap();
        assert_eq!(
            t.get("name").and_then(JsonValue::as_str),
            Some("t.btf"),
            "name from the ref"
        );
        assert_eq!(t.get("size").and_then(JsonValue::as_f64), Some(99.0));
    }

    #[test]
    fn trace_freshness_is_decided_by_hash_then_size() {
        let (_, manifest) = build_workspace(&parts()).unwrap();
        let sha = sha256_hex(&parts().trace_bytes.unwrap());
        assert_eq!(trace_status(&manifest, &sha, None).matches, Some(true));
        assert_eq!(
            trace_status(&manifest, "deadbeef", None).matches,
            Some(false)
        );
        assert_eq!(
            trace_status(&manifest, "", None).reason,
            "no current trace to compare"
        );
        let size = parts().trace_bytes.unwrap().len() as u64;
        assert_eq!(
            trace_status(&manifest, "", Some(size)).matches,
            None,
            "size only: unverified"
        );
        assert_eq!(
            trace_status(&manifest, "", Some(size + 1)).matches,
            Some(false)
        );
        let mut p = parts();
        p.trace_sha256 = String::new();
        p.trace_bytes = None;
        let (_, no_hash) = build_workspace(&p).unwrap();
        assert_eq!(
            trace_status(&no_hash, "x", None).reason,
            "workspace stored no trace hash"
        );
    }

    #[test]
    fn a_tampered_trace_is_flagged_and_a_newer_schema_is_read_only() {
        // Same archive, but the manifest hash no longer matches the trace.
        let mut p = parts();
        p.trace_sha256 = "0".repeat(64);
        let ws = open_workspace_bytes(&build_workspace(&p).unwrap().0).unwrap();
        assert!(ws
            .warnings
            .iter()
            .any(|w| w.contains("hash does not match")));
        // A future schema opens, read-only, untouched.
        let manifest =
            br#"{"schema":"btf-viewer-workspace/9","kind":"workspace","future":{"x":1}}"#.to_vec();
        let zip = write_stored_archive(&[("manifest.json".into(), manifest)]).unwrap();
        let ws = open_workspace_bytes(&zip).unwrap();
        assert!(ws.read_only && !ws.migrated);
        assert_eq!(ws.schema, "btf-viewer-workspace/9");
        assert!(
            ws.manifest.get("future").is_some(),
            "unknown fields survive"
        );
        // An older schema is stamped current.
        let old = write_stored_archive(&[(
            "manifest.json".into(),
            br#"{"schema":"btf-viewer-workspace/0"}"#.to_vec(),
        )])
        .unwrap();
        let ws = open_workspace_bytes(&old).unwrap();
        assert!(ws.migrated && ws.schema == "btf-viewer-workspace/1");
    }

    #[test]
    fn hostile_archives_are_refused_or_skipped_never_trusted() {
        let mf = |name: &str| {
            (
                name.to_string(),
                br#"{"schema":"btf-viewer-workspace/1"}"#.to_vec(),
            )
        };
        // Not a ZIP, and a ZIP without a manifest.
        assert_eq!(
            open_workspace_bytes(b"hello").unwrap_err(),
            "not a .btfw / ZIP container"
        );
        let no_manifest = write_stored_archive(&[("x".into(), vec![1])]).unwrap();
        assert_eq!(
            open_workspace_bytes(&no_manifest).unwrap_err(),
            "workspace has no manifest.json"
        );
        // Unsafe member names are skipped with a warning, the rest still open.
        let zip = write_stored_archive(&[
            mf("manifest.json"),
            ("../evil.txt".into(), b"x".to_vec()),
            ("/abs.txt".into(), b"x".to_vec()),
            ("a\\b".into(), b"x".to_vec()),
            ("C:/win".into(), b"x".to_vec()),
            ("notes/ok.txt".into(), b"fine".to_vec()),
        ])
        .unwrap();
        let ws = open_workspace_bytes(&zip).unwrap();
        assert_eq!(ws.warnings.len(), 4, "{:?}", ws.warnings);
        assert!(ws.warnings[0].starts_with("skipped unsafe member name: '../evil.txt'"));
        assert_eq!(ws.extra_members, ["notes/ok.txt"]);
        // An enormous manifest is refused.
        let big =
            write_stored_archive(&[("manifest.json".into(), vec![b' '; MANIFEST_MAX_BYTES + 1])])
                .unwrap();
        assert_eq!(
            open_workspace_bytes(&big).unwrap_err(),
            "manifest.json is implausibly large"
        );
        // A corrupt entry (flipped payload byte) fails the CRC.
        let mut bad = write_stored_archive(&[mf("manifest.json")]).unwrap();
        let at = bad.iter().position(|&b| b == b'{').unwrap();
        bad[at + 1] ^= 0xFF;
        assert!(open_workspace_bytes(&bad)
            .unwrap_err()
            .contains("is corrupt"));
        // Invalid manifest JSON.
        let junk = write_stored_archive(&[("manifest.json".into(), b"not json".to_vec())]).unwrap();
        assert!(open_workspace_bytes(&junk)
            .unwrap_err()
            .starts_with("manifest.json is not valid JSON"));
    }

    fn fixture(name: &str) -> Vec<u8> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/workspaces")
            .join(name);
        std::fs::read(p).unwrap()
    }

    /// A workspace written by live V1 (deflated ZIP) opens, and every member
    /// is what V1 wrote.
    #[test]
    fn a_workspace_written_by_v1_opens_completely() {
        let ws = open_workspace_bytes(&fixture("v1_embed.btfw")).unwrap();
        assert_eq!(ws.schema, "btf-viewer-workspace/1");
        assert!(
            !ws.read_only && !ws.migrated && ws.warnings.is_empty(),
            "{:?}",
            ws.warnings
        );
        let trace = ws.trace_bytes.expect("embedded trace");
        assert_eq!(
            trace,
            std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces/smp_basic.btf")
            )
            .unwrap(),
            "the embedded bytes are the trace file, inflated from V1's deflate stream"
        );
        let t = ws.manifest.get("trace").unwrap();
        assert_eq!(
            t.get("name").and_then(JsonValue::as_str),
            Some("smp_basic.btf")
        );
        assert_eq!(
            t.get("sha256").and_then(JsonValue::as_str),
            Some(sha256_hex(&trace).as_str())
        );
        // The investigation is V1's, loaded and identical to V1's dump.
        let inv = ws.investigation.unwrap();
        let expected = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/investigation/expected/api.json"),
        )
        .unwrap();
        assert_eq!(dump_investigation(&inv), expected);
        assert_eq!(
            ws.health.unwrap().get("status").and_then(JsonValue::as_str),
            Some("caution")
        );
        assert_eq!(ws.findings.unwrap().as_array().len(), 8);
        assert!(ws.report_html.is_none() && ws.extra_members.is_empty());
        // Referenced trace: no bytes, but the path and hash survive.
        let r = open_workspace_bytes(&fixture("v1_ref.btfw")).unwrap();
        assert!(!r.trace_embedded && r.trace_bytes.is_none());
        assert!(r.trace_ref.ends_with("smp_basic.btf"), "{}", r.trace_ref);
    }

    /// What Rust re-saves from a V1 workspace opens again unchanged.
    #[test]
    fn a_v1_workspace_survives_a_rust_resave() {
        let ws = open_workspace_bytes(&fixture("v1_embed.btfw")).unwrap();
        let parts = SaveParts {
            trace_bytes: ws.trace_bytes.clone(),
            trace_name: "smp_basic.btf".into(),
            health: ws.health.clone(),
            findings: ws.findings.as_ref().map(|f| f.as_array().to_vec()),
            investigation: ws.investigation.clone(),
            created: ws
                .manifest
                .get("created")
                .and_then(JsonValue::as_str)
                .map(String::from),
            ..SaveParts::default()
        };
        let again = open_workspace_bytes(&build_workspace(&parts).unwrap().0).unwrap();
        assert_eq!(again.trace_bytes, ws.trace_bytes);
        assert_eq!(again.health, ws.health);
        assert_eq!(again.findings, ws.findings);
        assert_eq!(again.investigation, ws.investigation);
        assert_eq!(
            again.manifest.get("created"),
            ws.manifest.get("created"),
            "the creation time is preserved across re-saves"
        );
    }

    /// A hostile archive: one member that expands ~1000:1 (a deflated
    /// megabyte of zeros). The reader refuses it before inflating.
    #[test]
    fn a_compression_bomb_is_refused() {
        const BOMB_DEFLATE_HEX: &str = "edc101010000008220ffaf6e4840010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000af06";
        let raw: Vec<u8> = (0..BOMB_DEFLATE_HEX.len() / 2)
            .map(|i| u8::from_str_radix(&BOMB_DEFLATE_HEX[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let (name, crc, usize_): (&str, u32, u32) = ("manifest.json", 0x1279cb9e, 1_000_000);
        let mut zip = Vec::new();
        zip.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 8, 0, 0, 0, 0x21, 0]);
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        zip.extend_from_slice(&usize_.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(&raw);
        let cd = zip.len() as u32;
        zip.extend_from_slice(&[
            0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0x21, 0,
        ]);
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        zip.extend_from_slice(&usize_.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&[0; 12]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        let cd_len = zip.len() as u32 - cd;
        zip.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0]);
        zip.extend_from_slice(&cd_len.to_le_bytes());
        zip.extend_from_slice(&cd.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        // Sanity: it is a valid archive whose member really is 1 MB.
        let entries = list_entries(&zip).unwrap();
        assert_eq!(entries[0].uncompressed_size(), 1_000_000);
        assert!(raw.len() < 4000, "{}", raw.len());
        let err = open_workspace_bytes(&zip).unwrap_err();
        assert!(err.contains("looks like a compression bomb"), "{err}");
    }

    #[test]
    fn member_names_follow_v1s_safe_path_rules() {
        for ok in ["a", "a/b.txt", "dir/", "trace/source.btf", "a b/c (1).txt"] {
            assert!(is_safe_member(ok), "{ok:?}");
        }
        for bad in [
            "", " a", "a ", "/a", "~/a", "C:/a", "a\\b", "a//b", "./a", "a/../b", "..", "a\0b",
        ] {
            assert!(!is_safe_member(bad), "{bad:?}");
        }
        assert_eq!(
            sanitize_attachment_name("../../.secret file?.txt"),
            "secret file.txt"
        );
        assert_eq!(sanitize_attachment_name("///"), "attachment");
    }

    #[test]
    fn attachments_are_sanitized_and_extraction_stays_inside_the_destination() {
        let mut p = parts();
        p.attachments.insert("../up.txt".into(), b"1".to_vec());
        p.attachments.insert("notes/plan.md".into(), b"2".to_vec());
        p.attachments.insert("up.txt".into(), b"3".to_vec());
        let (bytes, manifest) = build_workspace(&p).unwrap();
        let names: Vec<&str> = manifest
            .get("attachments")
            .unwrap()
            .as_array()
            .iter()
            .filter_map(|a| a.get("name").and_then(JsonValue::as_str))
            .collect();
        assert!(
            names.contains(&"notes/plan.md")
                && names.contains(&"up.txt")
                && names.contains(&"_up.txt"),
            "{names:?}"
        );
        let dir = std::env::temp_dir().join(format!("btfw-extract-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("w.btfw");
        std::fs::write(&file, &bytes).unwrap();
        let out = dir.join("out");
        let written = extract_workspace(&file, &out).unwrap();
        assert!(written.len() >= 8);
        for w in &written {
            assert!(w.starts_with(out.canonicalize().unwrap()), "{w:?}");
        }
        assert_eq!(
            std::fs::read(out.join("attachments/notes/plan.md")).unwrap(),
            b"2"
        );
        assert!(
            !dir.join("up.txt").exists(),
            "nothing escaped the destination"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn saving_is_atomic_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("btfw-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("w.btfw");
        save_workspace(&path, &parts()).unwrap();
        assert!(open_workspace(&path).is_ok());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }
}
