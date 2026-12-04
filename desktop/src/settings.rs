//! User settings (TODO §20): built-in defaults, overridden by a small JSON
//! file in the user's config directory. Kept apart from portable session
//! state (per-trace view: cursors, marks, viewport — see `session.rs`) and
//! workspace state, which the TODO says must never be mixed.
//!
//! The file is versioned. A file from a newer version is *not* reinterpreted
//! or overwritten (TODO §28 "never silently reinterpret old data"): the
//! defaults are used for the session and saving is disabled, with a message.
//! A corrupt file is reported and replaced only when the user changes a
//! setting.

use std::path::{Path, PathBuf};

use btf_report::json::JsonValue;

pub const SETTINGS_VERSION: i64 = 1;
/// The right dock's width, and the range a saved width is clamped to.
pub const DEFAULT_DOCK_WIDTH: f64 = 420.0;
pub const DOCK_WIDTH_RANGE: (f64, f64) = (280.0, 2000.0);
/// Most recent files remembered.
pub const MAX_RECENT: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub dark: bool,
    pub show_sti: bool,
    pub show_cpu_load: bool,
    /// Timeline incident markers (V1 `show_incident_overlay`).
    pub incident_overlay: bool,
    /// V1 `horizontal`: time runs left → right (else top → bottom).
    pub horizontal: bool,
    pub stats_visible: bool,
    /// Most recent first, absolute paths.
    pub recent: Vec<String>,
    /// Where the Open dialog starts.
    pub last_dir: Option<String>,
    /// Find's default match mode (`FindMode::key`).
    pub find_mode: String,
    /// Command-palette ids, most recent first.
    pub recent_commands: Vec<String>,
    /// Pinned Statistics section ids, top first (V1 `[stats] pinned_sections`).
    pub stats_pins: Vec<String>,
    /// The Statistics card order by section id when the user moved one;
    /// empty: default (V1 `[stats] section_order`).
    pub stats_order: Vec<String>,
    /// The right dock's width in logical px.
    pub dock_width: f64,
    pub corridor_path_fraction: f64,
    pub corridor_topology_fraction: f64,
    pub corridor_columns: [f64; 8],
    /// Timeline row height, label column width and label font, logical px
    /// (V1 Settings → Layout / Appearance).
    pub row_height: f64,
    pub cpu_load_row_height: f64,
    pub label_width: f64,
    pub label_font: f64,
    /// UI text size as a factor of the built-in sizes (V1 "UI / menus").
    pub text_scale: f64,
    /// The optional AI assistant (off by default). Empty base URL / model /
    /// key variable fall back to the preset's. The API key itself is never
    /// stored: it is read from the named environment variable.
    pub ai_enabled: bool,
    pub ai_preset: String,
    pub ai_base_url: String,
    pub ai_model: String,
    pub ai_key_env: String,
    /// AI Assistant template ids, most recently used first (V1 template
    /// history): they lead the assistant's chip row.
    pub ai_recent_templates: Vec<String>,
    /// Tag waveforms join samples with a step (hold value) instead of a
    /// line (V1 `[view] sti_line_style`, default linear).
    pub wave_step: bool,
    /// Per trace (V1 `trace_state_key`, most recent first): its tag
    /// channels' preferences, V1's `tag_representations` object.
    pub tag_prefs: Vec<(String, JsonValue)>,
}

/// Traces whose tag preferences are remembered.
pub const MAX_TAG_PREF_TRACES: usize = 200;

/// Ranges for the numeric settings (V1's spin boxes; the UI text factor is
/// capped so text still fits the fixed-height rows and buttons).
pub const ROW_HEIGHT_RANGE: (f64, f64) = (12.0, 60.0);
pub const LABEL_WIDTH_RANGE: (f64, f64) = (60.0, 600.0);
pub const LABEL_FONT_RANGE: (f64, f64) = (6.0, 24.0);
pub const TEXT_SCALE_RANGE: (f64, f64) = (0.8, 1.3);

impl Settings {
    /// Settings → Reset to Defaults: the dialog's own settings only (recent
    /// files, Statistics pins/order and the dock width are kept).
    pub fn reset_display(&mut self) {
        let d = Settings::default();
        self.dark = d.dark;
        self.show_sti = d.show_sti;
        self.show_cpu_load = d.show_cpu_load;
        self.incident_overlay = d.incident_overlay;
        self.horizontal = d.horizontal;
        self.stats_visible = d.stats_visible;
        self.row_height = d.row_height;
        self.cpu_load_row_height = d.cpu_load_row_height;
        self.label_width = d.label_width;
        self.label_font = d.label_font;
        self.text_scale = d.text_scale;
        self.ai_enabled = d.ai_enabled;
        self.ai_preset = d.ai_preset;
        self.ai_base_url = d.ai_base_url;
        self.ai_model = d.ai_model;
        self.ai_key_env = d.ai_key_env;
        self.wave_step = d.wave_step;
    }

    /// The tag preferences saved for trace `key`.
    pub fn trace_tag_prefs(&self, key: &str) -> Option<&JsonValue> {
        self.tag_prefs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Remembers trace `key`'s tag preferences (an empty object forgets
    /// them), most recent first and capped.
    pub fn set_trace_tag_prefs(&mut self, key: &str, prefs: JsonValue) {
        self.tag_prefs.retain(|(k, _)| k != key);
        if !matches!(&prefs, JsonValue::Object(m) if m.is_empty()) {
            self.tag_prefs.insert(0, (key.to_string(), prefs));
            self.tag_prefs.truncate(MAX_TAG_PREF_TRACES);
        }
    }

    /// The AI provider settings (no saved key: see [`Settings::ai_key_env`]).
    pub fn ai_provider(&self) -> btf_ai::providers::ProviderSettings {
        btf_ai::providers::ProviderSettings {
            preset_id: self.ai_preset.clone(),
            base_url: self.ai_base_url.clone(),
            model: self.ai_model.clone(),
            api_key_env: self.ai_key_env.clone(),
            ..Default::default()
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            dark: true,
            show_sti: true,
            show_cpu_load: true,
            incident_overlay: false,
            horizontal: true,
            stats_visible: false,
            recent: Vec::new(),
            last_dir: None,
            find_mode: "contains".into(),
            recent_commands: Vec::new(),
            stats_pins: Vec::new(),
            stats_order: Vec::new(),
            dock_width: DEFAULT_DOCK_WIDTH,
            corridor_path_fraction: 0.39,
            corridor_topology_fraction: 0.25,
            corridor_columns: [0.19, 0.14, 0.11, 0.11, 0.11, 0.14, 0.09, 0.11],
            row_height: 20.0,
            cpu_load_row_height: 30.0,
            label_width: 180.0,
            label_font: 12.0,
            text_scale: 1.0,
            ai_enabled: false,
            ai_preset: btf_ai::providers::DEFAULT_PRESET_ID.into(),
            ai_base_url: String::new(),
            ai_model: String::new(),
            ai_key_env: String::new(),
            ai_recent_templates: Vec::new(),
            wave_step: false,
            tag_prefs: Vec::new(),
        }
    }
}

/// V1 `_trace_state_key`: `trace_` + the first 16 hex digits of the
/// SHA-256 of the absolute path.
pub fn trace_state_key(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let digest = btf_core::format::sha256::sha256_hex(abs.to_string_lossy().as_bytes());
    format!("trace_{}", &digest[..16])
}

/// How loading went, so the UI can tell the user instead of silently
/// dropping their settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadNote {
    /// No file yet, or read fine.
    Ok,
    /// The file could not be parsed; defaults are in use.
    Corrupt(String),
    /// Written by a newer BTFViewer; defaults are in use and the file is
    /// left untouched.
    NewerVersion(i64),
}

impl Settings {
    /// The per-user config directory (`BTFVIEWER_CONFIG_DIR` overrides it).
    pub fn config_dir() -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("BTFVIEWER_CONFIG_DIR") {
            return Some(PathBuf::from(dir));
        }
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        if cfg!(target_os = "macos") {
            home().map(|h| h.join("Library/Application Support/BTFViewer"))
        } else if cfg!(windows) {
            std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("BTFViewer"))
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| home().map(|h| h.join(".config")))
                .map(|c| c.join("btfviewer"))
        }
    }

    pub fn file() -> Option<PathBuf> {
        Self::config_dir().map(|d| d.join("settings.json"))
    }

    /// Reads `path`; a missing file is just the defaults.
    pub fn load_from(path: &Path) -> (Settings, LoadNote) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Settings::default(), LoadNote::Ok)
            }
            Err(e) => return (Settings::default(), LoadNote::Corrupt(e.to_string())),
        };
        match JsonValue::parse(&text) {
            Ok(v) => Settings::from_json(&v),
            Err(e) => (Settings::default(), LoadNote::Corrupt(e.to_string())),
        }
    }

    pub fn from_json(v: &JsonValue) -> (Settings, LoadNote) {
        let version = match v.get("version") {
            Some(JsonValue::Int(i)) => *i,
            _ => 0,
        };
        if version > SETTINGS_VERSION {
            return (Settings::default(), LoadNote::NewerVersion(version));
        }
        let mut s = Settings::default();
        let flag = |k: &str, d: bool| match v.get(k) {
            Some(JsonValue::Bool(b)) => *b,
            _ => d,
        };
        s.dark = flag("dark", s.dark);
        s.show_sti = flag("showSti", s.show_sti);
        s.show_cpu_load = flag("showCpuLoad", s.show_cpu_load);
        s.stats_visible = flag("statsVisible", s.stats_visible);
        s.incident_overlay = flag("incidentOverlay", s.incident_overlay);
        s.horizontal = flag("horizontal", s.horizontal);
        s.ai_enabled = flag("aiEnabled", s.ai_enabled);
        if let Some(mode) = v.get("findMode").and_then(JsonValue::as_str) {
            s.find_mode = mode.to_string();
        }
        let text = |k: &str| v.get(k).and_then(JsonValue::as_str).map(str::trim);
        if let Some(id) = text("aiPreset").and_then(btf_ai::providers::sanitize_preset_id) {
            s.ai_preset = id;
        }
        for (k, field) in [
            ("aiBaseUrl", &mut s.ai_base_url),
            ("aiModel", &mut s.ai_model),
            ("aiKeyEnv", &mut s.ai_key_env),
        ] {
            if let Some(t) = text(k) {
                *field = t.to_string();
            }
        }
        s.last_dir = v
            .get("lastDir")
            .and_then(JsonValue::as_str)
            .filter(|d| !d.is_empty())
            .map(String::from);
        s.recent_commands = v
            .get("recentCommands")
            .map_or(&[][..], JsonValue::as_array)
            .iter()
            .filter_map(|p| p.as_str().map(String::from))
            .take(crate::palette::MAX_RECENT)
            .collect();
        let ids = |k: &str| -> Vec<String> {
            v.get(k)
                .map_or(&[][..], JsonValue::as_array)
                .iter()
                .filter_map(|p| p.as_str().map(String::from))
                .collect()
        };
        let num = |k: &str, d: f64, (lo, hi): (f64, f64)| {
            v.get(k)
                .and_then(JsonValue::as_f64)
                .filter(|x| x.is_finite())
                .map_or(d, |x| x.clamp(lo, hi))
        };
        s.dock_width = num("dockWidth", s.dock_width, DOCK_WIDTH_RANGE);
        s.corridor_path_fraction = num(
            "corridorPathFraction",
            s.corridor_path_fraction,
            (0.30, 0.75),
        );
        s.corridor_topology_fraction = num(
            "corridorTopologyFraction",
            s.corridor_topology_fraction,
            (0.16, 0.45),
        );
        if let Some(columns) = v.get("corridorColumns") {
            let columns: Option<Vec<_>> =
                columns.as_array().iter().map(JsonValue::as_f64).collect();
            if let Some(columns) = columns.filter(|c| {
                c.len() == 8
                    && c.iter().all(|&f| (0.035..0.8).contains(&f))
                    && (c.iter().sum::<f64>() - 1.0).abs() < 0.001
            }) {
                s.corridor_columns.copy_from_slice(&columns);
            }
        }
        s.row_height = num("rowHeight", s.row_height, ROW_HEIGHT_RANGE);
        s.cpu_load_row_height = num("cpuLoadRowHeight", s.cpu_load_row_height, ROW_HEIGHT_RANGE);
        s.label_width = num("labelWidth", s.label_width, LABEL_WIDTH_RANGE);
        s.label_font = num("labelFont", s.label_font, LABEL_FONT_RANGE);
        s.text_scale = num("textScale", s.text_scale, TEXT_SCALE_RANGE);
        s.wave_step = v.get("stiLineStyle").and_then(JsonValue::as_str) == Some("step");
        if let Some(JsonValue::Object(m)) = v.get("tagRepresentations") {
            s.tag_prefs = m
                .iter()
                .filter(|(_, p)| matches!(p, JsonValue::Object(_)))
                .take(MAX_TAG_PREF_TRACES)
                .cloned()
                .collect();
        }
        s.stats_pins = ids("statsPins");
        s.stats_order = ids("statsOrder");
        s.ai_recent_templates = btf_ai::templates::sanitize_recent(&ids("aiRecentTemplates"));
        s.recent = v
            .get("recent")
            .map_or(&[][..], JsonValue::as_array)
            .iter()
            .filter_map(|p| p.as_str().map(String::from))
            .take(MAX_RECENT)
            .collect();
        (s, LoadNote::Ok)
    }

    pub fn to_json(&self) -> JsonValue {
        let s = |t: &str| JsonValue::Str(t.to_string());
        JsonValue::Object(vec![
            ("version".into(), JsonValue::Int(SETTINGS_VERSION)),
            ("dark".into(), JsonValue::Bool(self.dark)),
            ("showSti".into(), JsonValue::Bool(self.show_sti)),
            ("showCpuLoad".into(), JsonValue::Bool(self.show_cpu_load)),
            ("statsVisible".into(), JsonValue::Bool(self.stats_visible)),
            (
                "incidentOverlay".into(),
                JsonValue::Bool(self.incident_overlay),
            ),
            ("horizontal".into(), JsonValue::Bool(self.horizontal)),
            ("findMode".into(), s(&self.find_mode)),
            (
                "lastDir".into(),
                self.last_dir.as_deref().map_or(JsonValue::Null, s),
            ),
            (
                "recent".into(),
                JsonValue::Array(self.recent.iter().map(|p| s(p)).collect()),
            ),
            (
                "recentCommands".into(),
                JsonValue::Array(self.recent_commands.iter().map(|p| s(p)).collect()),
            ),
            ("dockWidth".into(), JsonValue::Float(self.dock_width)),
            (
                "corridorPathFraction".into(),
                JsonValue::Float(self.corridor_path_fraction),
            ),
            (
                "corridorTopologyFraction".into(),
                JsonValue::Float(self.corridor_topology_fraction),
            ),
            (
                "corridorColumns".into(),
                JsonValue::Array(
                    self.corridor_columns
                        .iter()
                        .copied()
                        .map(JsonValue::Float)
                        .collect(),
                ),
            ),
            ("rowHeight".into(), JsonValue::Float(self.row_height)),
            (
                "cpuLoadRowHeight".into(),
                JsonValue::Float(self.cpu_load_row_height),
            ),
            ("labelWidth".into(), JsonValue::Float(self.label_width)),
            ("labelFont".into(), JsonValue::Float(self.label_font)),
            ("textScale".into(), JsonValue::Float(self.text_scale)),
            ("aiEnabled".into(), JsonValue::Bool(self.ai_enabled)),
            ("aiPreset".into(), s(&self.ai_preset)),
            ("aiBaseUrl".into(), s(&self.ai_base_url)),
            ("aiModel".into(), s(&self.ai_model)),
            ("aiKeyEnv".into(), s(&self.ai_key_env)),
            (
                "aiRecentTemplates".into(),
                JsonValue::Array(self.ai_recent_templates.iter().map(|p| s(p)).collect()),
            ),
            (
                "stiLineStyle".into(),
                s(if self.wave_step { "step" } else { "linear" }),
            ),
            (
                "tagRepresentations".into(),
                JsonValue::Object(self.tag_prefs.clone()),
            ),
            (
                "statsPins".into(),
                JsonValue::Array(self.stats_pins.iter().map(|p| s(p)).collect()),
            ),
            (
                "statsOrder".into(),
                JsonValue::Array(self.stats_order.iter().map(|p| s(p)).collect()),
            ),
        ])
    }

    /// Writes atomically (temp file + rename), creating the directory.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{}\n", self.to_json().to_pretty_string()))?;
        std::fs::rename(&tmp, path)
    }

    /// Moves `path` to the front of the recent list (no duplicates, capped)
    /// and remembers its folder.
    pub fn add_recent(&mut self, path: &str) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_string());
        self.recent.truncate(MAX_RECENT);
        if let Some(dir) = Path::new(path).parent().and_then(Path::to_str) {
            if !dir.is_empty() {
                self.last_dir = Some(dir.to_string());
            }
        }
    }

    /// Drops recent entries whose file no longer exists (a `::member`
    /// suffix is ignored when checking).
    pub fn prune_missing(&mut self) {
        self.recent
            .retain(|p| Path::new(p.split("::").next().unwrap_or(p)).exists());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("btfviewer-settings-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn defaults_apply_when_there_is_no_file() {
        let d = temp("none");
        let (s, note) = Settings::load_from(&d.join("settings.json"));
        assert_eq!((s, note), (Settings::default(), LoadNote::Ok));
    }

    #[test]
    fn settings_round_trip_and_recents_are_capped_and_deduped() {
        let d = temp("rt");
        let path = d.join("nested/settings.json");
        let mut s = Settings {
            dark: false,
            stats_visible: true,
            incident_overlay: true,
            horizontal: false,
            find_mode: "regex".into(),
            recent_commands: vec!["view.theme".into()],
            stats_pins: vec!["blocking".into()],
            stats_order: vec!["task_cpu".into(), "core_utilization".into()],
            dock_width: 512.0,
            row_height: 28.0,
            label_width: 240.0,
            label_font: 14.0,
            text_scale: 1.2,
            ai_enabled: true,
            ai_preset: "openai".into(),
            ai_model: "gpt-x".into(),
            ai_key_env: "MY_KEY".into(),
            ai_recent_templates: vec!["wcet".into(), "verify".into()],
            wave_step: true,
            ..Settings::default()
        };
        s.set_trace_tag_prefs(
            "trace_0123456789abcdef",
            JsonValue::parse(r#"{"tag0_event":{"format":"int32"}}"#).unwrap(),
        );
        assert!(
            !s.to_json().to_pretty_string().contains("apiKey\""),
            "no API key field is ever written"
        );
        for i in 0..15 {
            s.add_recent(&format!("/traces/t{i}.btf"));
        }
        s.add_recent("/traces/t3.btf"); // moves to front, no duplicate
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], "/traces/t3.btf");
        assert_eq!(
            s.recent.iter().filter(|p| *p == "/traces/t3.btf").count(),
            1
        );
        assert_eq!(s.last_dir.as_deref(), Some("/traces"));
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), (s, LoadNote::Ok));
        assert!(
            !path.with_extension("json.tmp").exists(),
            "temp file renamed away"
        );
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn a_newer_or_corrupt_file_is_reported_not_reinterpreted() {
        let d = temp("bad");
        let newer = d.join("newer.json");
        std::fs::write(&newer, r#"{"version":99,"dark":false}"#).unwrap();
        let (s, note) = Settings::load_from(&newer);
        assert_eq!(note, LoadNote::NewerVersion(99));
        assert!(s.dark, "defaults, not the file's values");
        let corrupt = d.join("corrupt.json");
        std::fs::write(&corrupt, "{ not json").unwrap();
        assert!(matches!(
            Settings::load_from(&corrupt).1,
            LoadNote::Corrupt(_)
        ));
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn wrong_typed_fields_fall_back_individually() {
        let v = JsonValue::parse(r#"{"version":1,"dark":"yes","recent":["a",3,"b"],"findMode":5}"#)
            .unwrap();
        let (s, note) = Settings::from_json(&v);
        assert_eq!(note, LoadNote::Ok);
        assert!(s.dark, "a non-bool keeps the default");
        assert_eq!(s.recent, ["a", "b"]);
        assert_eq!(s.find_mode, "contains");
    }

    #[test]
    fn numeric_settings_are_clamped_and_reset_keeps_recents_and_pins() {
        let v = JsonValue::parse(
            r#"{"version":1,"rowHeight":500,"labelWidth":-3,"textScale":"big","dockWidth":1e9}"#,
        )
        .unwrap();
        let (mut s, _) = Settings::from_json(&v);
        assert_eq!((s.row_height, s.label_width), (60.0, 60.0));
        assert_eq!((s.text_scale, s.dock_width), (1.0, DOCK_WIDTH_RANGE.1));
        s.dark = false;
        s.recent = vec!["/a.btf".into()];
        s.stats_pins = vec!["blocking".into()];
        s.ai_enabled = true;
        s.ai_preset = "gemini".into();
        s.ai_base_url = "https://proxy.example/v1".into();
        s.reset_display();
        assert!(s.dark && s.row_height == 20.0 && s.label_width == 180.0);
        assert!(!s.ai_enabled && s.ai_preset == "ollama" && s.ai_base_url.is_empty());
        assert_eq!((s.recent.len(), s.stats_pins.len()), (1, 1));
        assert_eq!(s.dock_width, DOCK_WIDTH_RANGE.1);
    }

    #[test]
    fn tag_prefs_are_kept_per_trace_most_recent_first_and_capped() {
        let key = trace_state_key(Path::new("/traces/a.btf"));
        assert!(key.starts_with("trace_") && key.len() == 6 + 16, "{key}");
        assert_eq!(key, trace_state_key(Path::new("/traces/a.btf")));
        assert_ne!(key, trace_state_key(Path::new("/traces/b.btf")));
        let prefs = |f: &str| JsonValue::parse(&format!(r#"{{"tag0_event":"{f}"}}"#)).unwrap();
        let mut s = Settings::default();
        for i in 0..MAX_TAG_PREF_TRACES + 5 {
            s.set_trace_tag_prefs(&format!("trace_{i}"), prefs("int32"));
        }
        assert_eq!(s.tag_prefs.len(), MAX_TAG_PREF_TRACES);
        s.set_trace_tag_prefs("trace_7", prefs("float32"));
        assert_eq!(s.tag_prefs[0].0, "trace_7");
        assert_eq!(s.trace_tag_prefs("trace_7"), Some(&prefs("float32")));
        s.set_trace_tag_prefs("trace_7", JsonValue::Object(vec![]));
        assert_eq!(
            s.trace_tag_prefs("trace_7"),
            None,
            "an empty object forgets"
        );
        assert_eq!(s.tag_prefs.len(), MAX_TAG_PREF_TRACES - 1);
    }

    #[test]
    fn missing_recents_are_pruned() {
        let d = temp("prune");
        let real = d.join("a.btf");
        std::fs::write(&real, "").unwrap();
        let mut s = Settings {
            recent: vec![
                real.to_str().unwrap().into(),
                "/no/such/file.btf".into(),
                format!("{}::inner.btf", real.display()),
            ],
            ..Settings::default()
        };
        s.prune_missing();
        assert_eq!(
            s.recent.len(),
            2,
            "the archive-member entry is checked by its file"
        );
        std::fs::remove_dir_all(d).ok();
    }
}
