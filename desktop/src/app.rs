//! Slint application shell (TODO §12, prototype scope): one window with a
//! toolbar, the custom timeline (TODO §13), and a status bar. Presentation
//! lives in `ui/*.slint`, view state and interaction rules in
//! [`crate::state`]; this module wires the two together and renders.
//!
//! Traces load on a worker thread (parse + index + LOD) behind a loading
//! overlay, then the immutable [`TimelineIndex`] is shared via `Arc`.
//! Input events only mark the frame dirty; a zero-delay timer coalesces
//! them into at most one render per event-loop turn.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use btf_analysis::plots::PlotMetric;
use btf_core::format::source::{load_bytes, parse_source_cancellable};
use btf_core::format::tag::{format_tag_value, TagFormat, TagScale};
use btf_core::format::time::{format_time, ns_multiplier};
use btf_core::index::{Boundaries, LineStyle, SegmentNav, TimelineIndex};
use btf_core::parser::parse_lines_cancellable;
use btf_core::trace::Trace;
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

use btf_analysis::find::FindMode;
use btf_report::json::report::utc_now_iso;
use btf_report::json::JsonValue;

use crate::palette::{self, Cmd};
use crate::settings::{
    LoadNote, Settings, LABEL_FONT_RANGE, LABEL_WIDTH_RANGE, ROW_HEIGHT_RANGE, TEXT_SCALE_RANGE,
};
use crate::state::{
    Button, Dock, Document, Gesture, KeyResult, MarkKind, PanelKey, State, TagCommand,
};
use crate::timeline::{nice_ticks, Overlays, RowRef, Rows, Theme, ViewMode, Viewport};

slint::include_modules!();

/// Vertical layout column width (V1: `max(row height + gap, 26)`).
const COLUMN_LOGICAL_PX: f32 = 26.0;

/// What the GUI opens at startup.
pub enum Source {
    None,
    /// Trace files, each opened in its own tab.
    Paths(Vec<PathBuf>),
    /// A `.btfw` workspace given on the command line.
    Workspace(PathBuf),
}

/// Where a trace's text comes from.
enum LoadFrom {
    Path(PathBuf),
    /// The trace embedded in (or referenced by) a workspace, plus what to
    /// restore once it has loaded.
    Workspace(Box<WorkspaceLoad>),
}

/// A workspace being opened.
#[derive(Clone)]
struct WorkspaceLoad {
    /// The trace file's raw bytes (plain, gzip, bzip2 or zip).
    bytes: Vec<u8>,
    name: String,
    /// The trace file on disk when the workspace only referenced it.
    path: Option<PathBuf>,
    view: Option<JsonValue>,
    investigation: Option<btf_analysis::investigation::Investigation>,
}

pub fn run(source: Source) -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    let state = Rc::new(RefCell::new(State::new()));
    // Snapshots need the Statistics synchronously to be deterministic.
    state.borrow_mut().background_stats = std::env::var_os("BTFVIEWER_SNAPSHOT").is_none();
    let startup_note = init_settings(&ui, &state);
    wire_callbacks(&ui, &state);
    wire_native_window(&ui, &state);
    #[cfg(target_os = "macos")]
    slint::Timer::single_shot(Duration::ZERO, set_dock_icon);
    match source {
        Source::Paths(paths) => {
            for path in paths {
                start_load(&ui, &state, path);
            }
        }
        Source::Workspace(path) => open_workspace_file(&ui, &state, &path),
        Source::None => {
            ui.set_hover_text(
                "Open a .btf / .btf.gz / .btf.bz2 / .zip trace (Open…, or pass a path).".into(),
            );
            // The welcome page can be captured too (nothing will load).
            schedule_self_snapshot(&ui);
        }
    }
    if let Some(note) = startup_note {
        ui.set_error_text(note.into());
    }
    request_redraw(&ui, &state);
    ui.run()
}

// Winit uses the Slint window icon on Windows and X11. AppKit needs the
// application icon set separately when launching the standalone binary.
#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../ui/icon.png"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(main_thread);
        // SAFETY: AppKit receives a valid, non-null image on the main thread.
        unsafe { app.setApplicationIconImage(Some(&image)) };
    }
}

thread_local! {
    /// Inactive trace tabs (the active one is the shared `State`).
    static TABS: RefCell<crate::tabs::Tabs<State>> = RefCell::new(crate::tabs::Tabs::default());
    /// The Trace Compare result on show, and the id of the latest
    /// comparison (an older one's result is dropped).
    #[allow(clippy::type_complexity)]
    static COMPARE: RefCell<(Option<Arc<btf_analysis::compare::TraceComparison>>, u64)> =
        const { RefCell::new((None, 0)) };
    /// The source path of the trace being handed to `loaded`.
    static LOADED_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// View state and investigation to restore right after a workspace's
    /// trace has loaded.
    #[allow(clippy::type_complexity)]
    static PENDING_RESTORE: RefCell<
        Option<(Option<JsonValue>, Option<btf_analysis::investigation::Investigation>)>,
    > = const { RefCell::new(None) };
    /// The palette rows currently shown (indices from `palette-run`).
    static PALETTE: RefCell<Vec<&'static palette::Entry>> = const { RefCell::new(Vec::new()) };
    /// User settings and whether they may be written back (a file from a
    /// newer version is left untouched).
    static SETTINGS: RefCell<(Settings, bool)> = RefCell::new((Settings::default(), true));
    /// The STI row the tag settings dialog edits.
    static TAG_DIALOG: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Loads the user's settings and applies them; returns a message when the
/// settings file was unreadable or from a newer version.
fn init_settings(ui: &MainWindow, state: &Rc<RefCell<State>>) -> Option<String> {
    let (mut settings, note) = Settings::file()
        .map(|p| Settings::load_from(&p))
        .unwrap_or((Settings::default(), LoadNote::Ok));
    settings.prune_missing();
    let (message, writable) = match note {
        LoadNote::Ok => (None, true),
        LoadNote::Corrupt(e) => (
            Some(format!("Settings file unreadable ({e}); using defaults.")),
            true,
        ),
        LoadNote::NewerVersion(v) => (
            Some(format!(
                "Settings were written by a newer BTFViewer (version {v}); using defaults and leaving the file untouched."
            )),
            false,
        ),
    };
    {
        let mut s = state.borrow_mut();
        apply_display_settings(ui, &mut s, &settings);
        s.stats_panel.visible = false;
        s.stats_panel.layout_ids = (settings.stats_pins.clone(), settings.stats_order.clone());
    }
    ui.set_panel_width(settings.dock_width as f32);
    ui.set_recent_files(recent_model(&settings));
    SETTINGS.with(|cell| *cell.borrow_mut() = (settings, writable));
    message
}

/// Applies the Settings dialog's values (all but the Statistics panel,
/// which opens through the dock) to the state and the UI.
fn apply_display_settings(ui: &MainWindow, s: &mut State, c: &Settings) {
    s.theme = if c.dark { Theme::DARK } else { Theme::LIGHT };
    s.show_sti = c.show_sti;
    s.incident_overlay = c.incident_overlay;
    s.vertical = !c.horizontal;
    s.row_logical_px = c.row_height as f32;
    s.wave_style = if c.wave_step {
        LineStyle::Step
    } else {
        LineStyle::Linear
    };
    ui.set_incident_overlay(c.incident_overlay);
    ui.set_show_cpu_load(c.show_cpu_load);
    ui.set_vertical(!c.horizontal);
    let theme = ui.global::<TimelineTheme>();
    theme.set_dark(c.dark);
    theme.set_text_scale(c.text_scale as f32);
    theme.set_label_font(c.label_font as f32);
    theme.set_label_width(c.label_width as f32);
    ui.set_ai_enabled(c.ai_enabled);
}

/// Settings → AI: the preset list, the fields (empty ones show the preset's
/// value as a hint), and whether the assistant is ready.
fn refresh_ai_settings(ui: &MainWindow, c: &Settings, with_text: bool) {
    use btf_ai::providers::{builtin_preset, BUILTIN_PRESETS};
    ui.set_ai_presets(ModelRc::new(VecModel::from(
        BUILTIN_PRESETS
            .iter()
            .map(|p| SharedString::from(p.label))
            .collect::<Vec<_>>(),
    )));
    ui.set_set_ai_enabled(c.ai_enabled);
    ui.set_set_ai_preset_index(
        BUILTIN_PRESETS
            .iter()
            .position(|p| p.id == c.ai_preset)
            .unwrap_or(0) as i32,
    );
    if with_text {
        ui.set_set_ai_base_url(c.ai_base_url.as_str().into());
        ui.set_set_ai_model(c.ai_model.as_str().into());
        ui.set_set_ai_key_env(c.ai_key_env.as_str().into());
    }
    let preset = builtin_preset(&c.ai_preset);
    let hint = |v: Option<&str>, none: &str| -> SharedString {
        v.filter(|s| !s.is_empty()).unwrap_or(none).into()
    };
    ui.set_ai_base_url_hint(hint(
        preset.map(|p| p.base_url),
        btf_ai::providers::DEFAULT_BASE_URL,
    ));
    ui.set_ai_model_hint(hint(preset.map(|p| p.model), "model id"));
    ui.set_ai_key_env_hint(hint(preset.map(|p| p.api_key_env), "e.g. MY_API_KEY"));
    ui.set_ai_config_status(crate::ai::config_status(c, &crate::ai::provider(c)).into());
    ui.set_ai_enabled(c.ai_enabled);
}

/// Asks the AI Assistant on a worker thread and shows the AI page:
/// `question` is what the conversation shows, `sent` what later questions
/// carry of it as history, and `build` makes the request from the earlier
/// `(sent, answer)` turns. The answer arrives through `ai-ready`.
fn start_turn(
    ui: &MainWindow,
    st: &Rc<RefCell<State>>,
    question: &str,
    sent: &str,
    refs: Vec<btf_analysis::investigation::Ref>,
    build: impl FnOnce(&[(String, String)]) -> btf_ai::chat::ChatRequest + Send + 'static,
) {
    let (enabled, config) = SETTINGS.with(|cell| {
        let c = &cell.borrow().0;
        (c.ai_enabled, crate::ai::provider(c))
    });
    if !enabled {
        ui.invoke_open_ai_settings();
        return;
    }
    let begun = st
        .borrow_mut()
        .begin_assistant(question, sent, refs, &config.model);
    let Some((job, history)) = begun else {
        if st.borrow().assistant.pending() {
            ui.set_hover_text("The AI Assistant is still answering — wait, or press Stop.".into());
        }
        return;
    };
    st.borrow_mut().show_dock(Dock::Assistant);
    after_dock_change(ui, st);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let started = Instant::now();
        let result = crate::ai::send_blocking(&config, &build(&history));
        let elapsed = started.elapsed();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            AI_READY.with(|r| *r.borrow_mut() = Some((job, result, elapsed)));
            ui.invoke_ai_ready();
        });
    });
}

/// A contextual "Ask AI": its own evidence, posted into the conversation.
fn ask_turn(ui: &MainWindow, st: &Rc<RefCell<State>>, ask: Option<crate::ai::AiAsk>) {
    let Some(ask) = ask else {
        ui.set_hover_text("Nothing to ask the AI about yet.".into());
        return;
    };
    let question = ask.question();
    let (action, mut evidence) = (ask.action, ask.evidence);
    if let Some(range) = st.borrow().time_range_line() {
        evidence = format!("{range}\n{evidence}");
    }
    start_turn(ui, st, &question, &question, ask.refs, move |_| {
        btf_ai::prompts::request(action, &evidence)
    });
}

/// A typed question or template: the trace context goes with it.
fn chat_turn(ui: &MainWindow, st: &Rc<RefCell<State>>, question: &str, sent: &str) {
    let Some(context) = crate::ai::assistant_context(&mut st.borrow_mut()) else {
        return;
    };
    let message = sent.trim().to_string();
    start_turn(ui, st, question, sent, Vec::new(), move |history| {
        btf_ai::prompts::assistant_request(&context, history, &message)
    });
}

/// The Trace Compare template: the open comparison, or this trace (B)
/// against the first other open trace (A), compared on the worker.
fn compare_turn(ui: &MainWindow, st: &Rc<RefCell<State>>, t: &'static btf_ai::templates::Template) {
    if let Some(c) = COMPARE.with(|x| x.borrow().0.clone()) {
        let evidence = crate::ai::compare_ask(&c, 0).evidence;
        start_turn(ui, st, t.label, t.label, Vec::new(), move |_| {
            btf_ai::prompts::request_with(t.prompt, &evidence)
        });
        return;
    }
    let (active, n) = TABS.with(|x| (x.borrow().active(), x.borrow().len()));
    let other = (0..n)
        .filter(|&i| i != active)
        .find_map(|i| TABS.with(|x| x.borrow().stashed(i).and_then(State::compare_side)));
    let (Some((ta, na, _)), Some((tb, nb, _))) = (other, st.borrow().compare_side()) else {
        ui.set_hover_text(btf_ai::templates::Needs::TwoTraces.reason().into());
        return;
    };
    start_turn(ui, st, t.label, t.label, Vec::new(), move |_| {
        let c = btf_analysis::compare::compare_traces(&ta, &tb, &na, &nb);
        btf_ai::prompts::request_with(t.prompt, &crate::ai::compare_ask(&c, 0).evidence)
    });
}

/// Turning the assistant off leaves its page (V1 hides the AI tab).
fn leave_assistant_if_off(ui: &MainWindow, st: &Rc<RefCell<State>>, enabled: bool) {
    if !enabled && st.borrow().dock == Dock::Assistant {
        st.borrow_mut().dock = Dock::Closed;
    }
    refresh_dock(ui, &st.borrow());
}

/// Pushes the current settings into the Settings dialog's controls.
fn refresh_settings_dialog(ui: &MainWindow, s: &State) {
    SETTINGS.with(|cell| {
        let c = &cell.borrow().0;
        ui.set_set_theme_index(if c.dark { 0 } else { 1 });
        ui.set_set_text_scale((c.text_scale * 100.0).round() as i32);
        ui.set_set_label_font(c.label_font.round() as i32);
        ui.set_set_stats(s.stats_panel.visible);
        ui.set_set_sti(c.show_sti);
        ui.set_set_show_cpu_load(c.show_cpu_load);
        ui.set_set_incidents(c.incident_overlay);
        ui.set_set_orientation_index(if c.horizontal { 0 } else { 1 });
        ui.set_set_row_height(c.row_height.round() as i32);
        ui.set_set_cpu_load_row_height(c.cpu_load_row_height.round() as i32);
        ui.set_set_label_width(c.label_width.round() as i32);
        ui.set_set_wave_style_index(if c.wave_step { 0 } else { 1 });
        refresh_ai_settings(ui, c, true);
    });
}

fn recent_model(settings: &Settings) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        settings
            .recent
            .iter()
            .map(|p| SharedString::from(p.as_str()))
            .collect::<Vec<_>>(),
    ))
}

/// Remembers the open trace's tag preferences in the settings (V1 keeps
/// them per trace path).
fn save_tag_prefs(s: &State) {
    let Some(path) = s.doc.as_ref().and_then(|d| d.path.as_deref()) else {
        return;
    };
    let key = crate::settings::trace_state_key(path);
    let prefs = s.tag_prefs_json();
    if SETTINGS.with(|c| c.borrow().0.trace_tag_prefs(&key) == Some(&prefs)) {
        return;
    }
    update_settings(None, |c| c.set_trace_tag_prefs(&key, prefs));
}

/// Pushes tag channel [`TAG_DIALOG`]'s preferences into the tag settings
/// dialog (`with_name`: also the name field, unless the user is typing).
fn refresh_tag_dialog(ui: &MainWindow, s: &State, with_name: bool) {
    let Some(sti) = TAG_DIALOG.with(|d| d.get()) else {
        return;
    };
    let Some(row) = s.doc.as_ref().and_then(|d| d.index.sti_rows.get(sti)) else {
        return;
    };
    let p = s.tag_prefs[sti];
    ui.set_tag_channel(row.label.as_str().into());
    if with_name {
        ui.set_tag_name(s.tag_alias[sti].as_str().into());
    }
    ui.set_tag_format_index(match p.format {
        TagFormat::Uint32 => 0,
        TagFormat::Int32 => 1,
        TagFormat::Float32 => 2,
    });
    ui.set_tag_scale_index(i32::from(p.scale == TagScale::Log2));
    ui.set_tag_zero(p.include_zero);
    ui.set_tag_log_label(
        if p.format == TagFormat::Float32 {
            "Log₂ (signed log₂(|value|))"
        } else {
            "Log₂ (signed log₂(1 + |value|))"
        }
        .into(),
    );
    let description = match p.format {
        TagFormat::Uint32 => "Unsigned integer",
        TagFormat::Int32 => "Signed integer",
        TagFormat::Float32 => "IEEE 754 bit interpretation",
    };
    let preview = match row.tag.as_ref().and_then(|t| t.first_bits()) {
        None => "No sample available".to_string(),
        Some(bits) => format!(
            "{description} · 0x{bits:08X} → {}",
            btf_core::format::tag::interpret_tag_bits(bits, p.format)
                .map_or("—".to_string(), format_tag_value)
        ),
    };
    ui.set_tag_preview(preview.into());
    let saved = s.doc.as_ref().is_some_and(|d| d.path.is_some());
    ui.set_tag_status(
        match (s.tag_customized(sti), saved) {
            (false, _) => "Default · UInt32 / Linear / Fit range",
            (true, true) => "Saved for this trace",
            (true, false) => "Changed for this session (trace has no file path)",
        }
        .into(),
    );
}

/// Applies `change` to the settings and writes them (unless read-only).
fn update_settings(ui: Option<&MainWindow>, change: impl FnOnce(&mut Settings)) {
    SETTINGS.with(|cell| {
        let (settings, writable) = &mut *cell.borrow_mut();
        change(settings);
        if let Some(ui) = ui {
            ui.set_recent_files(recent_model(settings));
        }
        if *writable {
            if let Some(path) = Settings::file() {
                if let Err(e) = settings.save_to(&path) {
                    eprintln!("btfviewer: could not save settings: {e}");
                }
            }
        }
    });
}

fn wire_callbacks(ui: &MainWindow, state: &Rc<RefCell<State>>) {
    // Receive a finished index (from `start_load`'s worker) on the UI thread.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_loaded(move |name, time_scale, segments, ms| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(index) = LOADED.with(|slot| slot.borrow_mut().take()) else {
            return;
        };
        {
            let mut s = st.borrow_mut();
            let fresh = s.new_tab_like();
            TABS.with(|t| t.borrow_mut().push(name.to_string(), &mut s, fresh));
            let (index, bounds, nav, trace) = index;
            s.open(Document {
                path: LOADED_PATH.with(|p| p.borrow_mut().take()),
                trace,
                name: name.to_string(),
                time_scale: time_scale.to_string(),
                index,
                bounds,
                nav,
            });
            let saved = s
                .doc
                .as_ref()
                .and_then(|d| d.path.as_deref())
                .and_then(|p| {
                    let key = crate::settings::trace_state_key(p);
                    SETTINGS.with(|c| c.borrow().0.trace_tag_prefs(&key).cloned())
                });
            if let Some(saved) = saved {
                s.apply_tag_prefs_json(&saved);
            }
            ui.set_tag_open(false);
            if std::env::var("BTFVIEWER_SNAPSHOT_EXPAND").is_ok() {
                // Dev/CI hook (see `schedule_self_snapshot`): expand every
                // tag channel.
                for sti in 0..s.charts.len() {
                    s.toggle_wave(sti);
                }
            }
        }
        // A workspace restores its view and investigation once the trace is in.
        let mut note = String::new();
        if let Some((view, investigation)) = PENDING_RESTORE.with(|r| r.borrow_mut().take()) {
            sync_geometry(&ui, &mut st.borrow_mut());
            if let Some(view) = view {
                match crate::session::apply(&mut st.borrow_mut(), &view) {
                    Ok(applied) => {
                        if let Some(dark) = applied.dark {
                            ui.global::<TimelineTheme>().set_dark(dark);
                            st.borrow_mut().theme = if dark { Theme::DARK } else { Theme::LIGHT };
                        }
                        ui.set_core_view(st.borrow().mode == ViewMode::Core);
                        note = applied.notes.join(" · ");
                    }
                    Err(e) => note = format!("View state not restored: {e}"),
                }
            }
            if let Some(inv) = investigation {
                st.borrow_mut().set_investigation(inv, None);
            }
        }
        refresh_dock(&ui, &st.borrow());
        refresh_plot(&ui, &st.borrow());
        refresh_tabs(&ui);
        show_heatmap(&ui, &st.borrow());
        refresh_assistant(&ui, &st.borrow());
        ui.set_find_text(SharedString::new());
        ui.set_hover_text(
            if note.is_empty() {
                format!("Loaded {name}: {segments} segments in {ms} ms")
            } else {
                format!("Loaded {name}: {segments} segments in {ms} ms · {note}")
            }
            .into(),
        );
        request_redraw(&ui, &st);
        if !start_next_load(&ui) {
            schedule_self_snapshot(&ui);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_canvas_changed(move || {
        if let Some(ui) = weak.upgrade() {
            request_redraw(&ui, &st);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_toggle_cpu_load(move || {
        let Some(ui) = weak.upgrade() else { return };
        let show = !ui.get_show_cpu_load();
        ui.set_show_cpu_load(show);
        ui.set_cpu_load_hover(-1.0);
        update_settings(Some(&ui), |c| c.show_cpu_load = show);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_cpu_load_toggle_row(move |core| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(collapsed) = st.borrow_mut().cpu_load.collapsed.get_mut(core as usize) {
            *collapsed = !*collapsed;
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_cpu_load_toggle_all(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let collapse = s.cpu_load.collapsed.iter().all(|&collapsed| !collapsed);
        s.cpu_load.collapsed.fill(collapse);
        drop(s);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_cpu_load_resize(move |height| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().cpu_load_height = height;
        ui.set_cpu_load_manual_height(height);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_cpu_load_time_wheel(move |fraction, delta, zoom| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        sync_geometry(&ui, &mut s);
        if zoom {
            let at = fraction as f64 * s.px.0 as f64;
            let factor = 1.0015f64.powf(-(delta * s.scale) as f64);
            s.zoom(at, factor);
        } else {
            let width = s.px.0;
            let pixels = delta as f64 * width as f64 / ui.get_cpu_load_width().max(1.0) as f64;
            s.pan_time(pixels);
        }
        drop(s);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_cpu_load_hover_time(move |fraction, y| {
        if let Some(ui) = weak.upgrade() {
            ui.set_cpu_load_hover(fraction);
            ui.set_cpu_load_hover_y(y);
            request_redraw(&ui, &st);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_file(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Open trace")
            .add_filter("Trace files", &["btf", "gz", "bz2", "zip"])
            .add_filter("All files", &["*"]);
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let picked = dialog.pick_file();
        if let Some(path) = picked {
            start_load(&ui, &st, path);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_fit(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().fit();
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_zoom_1to1(move || {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        st.borrow_mut().zoom_1to1();
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_tab_selected(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let switched = TABS.with(|t| t.borrow_mut().switch(i as usize, &mut st.borrow_mut()));
        if switched {
            after_tab_change(&ui, &st);
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_tab_closed(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let closed = TABS.with(|t| {
            let mut s = st.borrow_mut();
            let fresh = s.new_tab_like();
            t.borrow_mut().close(i as usize, &mut s, || fresh)
        });
        if closed {
            after_tab_change(&ui, &st);
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_toggle_incident_overlay(move || {
        let Some(ui) = weak.upgrade() else { return };
        let on = {
            let mut s = st.borrow_mut();
            s.toggle_incident_overlay();
            s.incident_overlay
        };
        ui.set_incident_overlay(on);
        update_settings(Some(&ui), |c| c.incident_overlay = on);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_zoom(move |factor| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let w = s.px.0;
            s.zoom(w as f64 / 2.0, factor as f64);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_view_changed(move |core| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut()
            .switch_view(if core { ViewMode::Core } else { ViewMode::Task });
        ui.set_core_view(core);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_pinch_zoom(move |fraction, factor| {
        let Some(ui) = weak.upgrade() else { return };
        if !fraction.is_finite() || !factor.is_finite() || factor <= 0.0 || factor == 1.0 {
            return;
        }
        {
            let mut s = st.borrow_mut();
            sync_geometry(&ui, &mut s);
            let at = fraction.clamp(0.0, 1.0) as f64 * s.px.0 as f64;
            s.zoom(at, factor as f64);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_theme_changed(move |dark| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().theme = if dark { Theme::DARK } else { Theme::LIGHT };
        update_settings(Some(&ui), |c| c.dark = dark);
        refresh_plot(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_settings(move || {
        let Some(ui) = weak.upgrade() else { return };
        refresh_settings_dialog(&ui, &st.borrow());
        ui.set_settings_open(true);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_setting_changed(move |key, v| {
        let Some(ui) = weak.upgrade() else { return };
        let on = v != 0;
        match key.as_str() {
            "dark" => ui.invoke_theme_changed(on),
            "stats" => {
                if st.borrow().stats_panel.visible != on {
                    ui.invoke_stats_toggled();
                }
            }
            "sti" => {
                st.borrow_mut().show_sti = on;
                update_settings(Some(&ui), |c| c.show_sti = on);
            }
            "cpu-load" => {
                if ui.get_show_cpu_load() != on {
                    ui.invoke_toggle_cpu_load();
                }
            }
            "cpu-load-row-height" => {
                let px = (v as f64).clamp(ROW_HEIGHT_RANGE.0, ROW_HEIGHT_RANGE.1);
                update_settings(Some(&ui), |c| c.cpu_load_row_height = px);
            }
            "incidents" => {
                if st.borrow().incident_overlay != on {
                    ui.invoke_toggle_incident_overlay();
                }
            }
            "vertical" => set_vertical(&ui, &mut st.borrow_mut(), on),
            "row-height" => {
                let px = (v as f64).clamp(ROW_HEIGHT_RANGE.0, ROW_HEIGHT_RANGE.1);
                st.borrow_mut().row_logical_px = px as f32;
                update_settings(Some(&ui), |c| c.row_height = px);
            }
            "label-width" => {
                let px = (v as f64).clamp(LABEL_WIDTH_RANGE.0, LABEL_WIDTH_RANGE.1);
                ui.global::<TimelineTheme>().set_label_width(px as f32);
                update_settings(Some(&ui), |c| c.label_width = px);
            }
            "wave-style" => {
                let step = v == 0;
                {
                    let mut s = st.borrow_mut();
                    s.wave_style = if step {
                        LineStyle::Step
                    } else {
                        LineStyle::Linear
                    };
                }
                update_settings(Some(&ui), |c| c.wave_step = step);
            }
            "label-font" => {
                let px = (v as f64).clamp(LABEL_FONT_RANGE.0, LABEL_FONT_RANGE.1);
                ui.global::<TimelineTheme>().set_label_font(px as f32);
                update_settings(Some(&ui), |c| c.label_font = px);
            }
            "text-scale" => {
                let f = (v as f64 / 100.0).clamp(TEXT_SCALE_RANGE.0, TEXT_SCALE_RANGE.1);
                ui.global::<TimelineTheme>().set_text_scale(f as f32);
                update_settings(Some(&ui), |c| c.text_scale = f);
            }
            "ai" => {
                update_settings(Some(&ui), |c| c.ai_enabled = on);
                leave_assistant_if_off(&ui, &st, on);
            }
            "ai-preset" => {
                let presets = btf_ai::providers::BUILTIN_PRESETS;
                if let Some(p) = presets.get(v.max(0) as usize) {
                    update_settings(Some(&ui), |c| c.ai_preset = p.id.to_string());
                }
            }
            _ => {}
        }
        refresh_settings_dialog(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_settings_reset(move || {
        let Some(ui) = weak.upgrade() else { return };
        update_settings(Some(&ui), Settings::reset_display);
        let c = SETTINGS.with(|cell| cell.borrow().0.clone());
        apply_display_settings(&ui, &mut st.borrow_mut(), &c);
        leave_assistant_if_off(&ui, &st, c.ai_enabled);
        if st.borrow().stats_panel.visible != c.stats_visible {
            ui.invoke_stats_toggled();
        }
        refresh_plot(&ui, &st.borrow());
        refresh_settings_dialog(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    ui.on_ai_setting_edited(move |key, value| {
        let Some(ui) = weak.upgrade() else { return };
        let value = value.trim().to_string();
        update_settings(Some(&ui), |c| match key.as_str() {
            "base-url" => c.ai_base_url = value,
            "model" => c.ai_model = value,
            "key-env" => c.ai_key_env = value,
            _ => {}
        });
        SETTINGS.with(|cell| refresh_ai_settings(&ui, &cell.borrow().0, false));
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_finding_ask_ai(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().ensure_findings();
        let ask = crate::ai::finding_ask(&st.borrow(), i.max(0) as usize);
        ask_turn(&ui, &st, ask);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_ask_ai(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let ask = crate::ai::stats_ask(&st.borrow(), row.max(0) as usize);
        ask_turn(&ui, &st, ask);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_migrations_ask_ai(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ask = crate::ai::migrations_ask(&st.borrow());
        ask_turn(&ui, &st, ask);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_ask_ai(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ask = crate::ai::investigation_ask(&st.borrow());
        ask_turn(&ui, &st, ask);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_ai_ready(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((job, result, elapsed)) = AI_READY.with(|r| r.borrow_mut().take()) else {
            return;
        };
        let here = st.borrow().assistant.turns.iter().any(|t| t.job == job);
        if here {
            if st.borrow_mut().finish_assistant(job, result, elapsed) {
                refresh_assistant(&ui, &st.borrow());
            }
        } else {
            // Asked from a tab that is no longer active: it keeps the answer.
            TABS.with(|t| {
                for s in t.borrow_mut().stashed_mut() {
                    s.finish_assistant(job, result.clone(), elapsed);
                }
            });
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_assistant(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !SETTINGS.with(|cell| cell.borrow().0.ai_enabled) {
            ui.invoke_open_ai_settings();
            return;
        }
        st.borrow_mut().show_dock(Dock::Assistant);
        after_dock_change(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_send(move |question| {
        let Some(ui) = weak.upgrade() else { return };
        chat_turn(&ui, &st, &question, &question);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_template(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(t) = btf_ai::templates::template(&id) else {
            return;
        };
        update_settings(Some(&ui), |c| {
            c.ai_recent_templates = btf_ai::templates::record_use(&c.ai_recent_templates, t.id);
        });
        if t.id == btf_ai::templates::COMPARE_ID {
            compare_turn(&ui, &st, t);
        } else {
            let message = crate::ai::template_message(&st.borrow(), t);
            chat_turn(&ui, &st, t.label, &message);
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_stop(move || {
        let Some(ui) = weak.upgrade() else { return };
        if st.borrow_mut().stop_assistant() {
            refresh_assistant(&ui, &st.borrow());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_link(move |i, k| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        if st
            .borrow_mut()
            .assistant_go(i.max(0) as usize, k.max(0) as usize)
        {
            refresh_marks_rows(&ui, &st.borrow());
            refresh_scope(&ui, &st.borrow());
            request_redraw(&ui, &st);
        }
    });
    let st = state.clone();
    ui.on_assistant_transcript(move || {
        let s = st.borrow();
        let name = s.doc.as_ref().map_or("no trace", |d| d.name.as_str());
        s.assistant.transcript(name).into()
    });
    let weak = ui.as_weak();
    ui.on_assistant_copied(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_hover_text("Copied the conversation to the clipboard.".into());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_save(move || {
        let Some(ui) = weak.upgrade() else { return };
        let (text, stem) = {
            let s = st.borrow();
            let name = s
                .doc
                .as_ref()
                .map_or("trace".to_string(), |d| d.name.clone());
            (s.assistant.transcript(&name), name)
        };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save AI conversation")
            .add_filter("Markdown", &["md"])
            .set_file_name(format!("{stem} AI conversation.md"))
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, text) {
            Ok(()) => {
                ui.set_hover_text(format!("Saved the conversation to {}", path.display()).into())
            }
            Err(e) => report_failure(&ui, format!("Could not save the conversation: {e}").into()),
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_keep(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        if st
            .borrow_mut()
            .keep_assistant_answer(i.max(0) as usize)
            .is_some()
        {
            ui.set_hover_text("Kept the AI answer in the investigation as a hypothesis.".into());
        }
        refresh_assistant(&ui, &st.borrow());
        refresh_dock(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_assistant_clear(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().assistant = crate::ai::Assistant::default();
        refresh_assistant(&ui, &st.borrow());
    });

    let weak = ui.as_weak();
    ui.on_corridor_resize(move |divider, delta, done| {
        let Some(ui) = weak.upgrade() else { return };
        if done {
            update_settings(None, |c| {
                c.corridor_path_fraction = ui.get_corridor_path_fraction() as f64;
                c.corridor_topology_fraction = ui.get_corridor_topology_fraction() as f64;
                let shares = ui.get_corridor_column_shares();
                for (i, value) in c.corridor_columns.iter_mut().enumerate() {
                    if let Some(share) = slint::Model::row_data(&shares, i) {
                        *value = share as f64;
                    }
                }
            });
            return;
        }
        match divider {
            8 => ui.set_corridor_path_fraction(
                (ui.get_corridor_path_fraction() + delta).clamp(0.30, 0.75),
            ),
            9 => ui.set_corridor_topology_fraction(
                (ui.get_corridor_topology_fraction() + delta).clamp(0.16, 0.45),
            ),
            0..=6 => {
                use slint::Model;
                let columns = ui.get_corridor_column_shares();
                let i = divider as usize;
                if let (Some(left), Some(right)) = (columns.row_data(i), columns.row_data(i + 1)) {
                    let move_by = delta.clamp(0.035 - left, right - 0.035);
                    columns.set_row_data(i, left + move_by);
                    columns.set_row_data(i + 1, right - move_by);
                }
            }
            _ => {}
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_heatmap(move || {
        let Some(ui) = weak.upgrade() else { return };
        if st.borrow_mut().open_heatmap() {
            SETTINGS.with(|settings| {
                let c = &settings.borrow().0;
                ui.set_corridor_path_fraction(c.corridor_path_fraction as f32);
                ui.set_corridor_topology_fraction(c.corridor_topology_fraction as f32);
                ui.set_corridor_column_shares(ModelRc::new(VecModel::from(
                    c.corridor_columns.map(|f| f as f32).to_vec(),
                )));
            });
            if let Some(v) = &mut st.borrow_mut().heatmap {
                v.matrix = false;
                ui.set_corridor_circle(v.circle);
            }
            ui.set_corridor_page(0);
            show_heatmap(&ui, &st.borrow());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_heatmap_option(move |key, value| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            let Some(doc) = &s.doc else { return };
            let trace = doc.trace.clone();
            let Some(v) = s.heatmap.as_mut() else { return };
            match key.as_str() {
                "top" => {
                    let top = crate::view_models::heatmap::TOP_CHOICES
                        .get(value.max(0) as usize)
                        .copied()
                        .unwrap_or(0);
                    v.select_top(top, trace.meta.time_scale());
                }
                "bounce" => {
                    v.bounce_only = value != 0;
                    v.refresh(&trace);
                }
                _ => return,
            }
        }
        show_heatmap(&ui, &st.borrow());
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_heatmap_cell(move |row, col, focus| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let trace = s.doc.as_ref().map(|doc| doc.trace.clone());
        if let Some(v) = s.heatmap.as_mut() {
            v.selected = Some((
                row.max(0) as usize,
                if col < 0 { v.map.bins } else { col as usize },
            ));
            v.selected_task = None;
            if let Some((from, to, _)) = v.selection() {
                let pair = (from, to);
                if col < 0 && !v.expanded.remove(&pair) {
                    v.expanded.insert(pair.clone());
                }
                if v.direction != 0 && v.direction_pair.as_ref() != Some(&pair) {
                    v.direction_pair = Some(pair);
                    if let Some(trace) = &trace {
                        v.refresh(trace);
                    }
                }
            }
        }
        ui.set_corridor_page(1);
        show_heatmap(&ui, &s);
        drop(s);
        if focus {
            ui.invoke_heatmap_focus();
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_corridor_pair(move |row, col| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let Some(v) = s.heatmap.as_mut() else { return };
        let Some(pair) = v
            .cores
            .get(row as usize)
            .zip(v.cores.get(col as usize))
            .map(|(from, to)| (from.clone(), to.clone()))
        else {
            return;
        };
        v.selected = v.cell_for(&pair, None);
        v.selected_task = None;
        ui.set_corridor_page(1);
        show_heatmap(&ui, &s);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_corridor_query_changed(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let Some(trace) = s.doc.as_ref().map(|doc| doc.trace.clone()) else {
            return;
        };
        let Some(v) = s.heatmap.as_mut() else { return };
        v.query = query.to_string();
        v.selected_task = None;
        v.refresh(&trace);
        show_heatmap(&ui, &s);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_corridor_option(move |action, value| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            let Some(trace) = s.doc.as_ref().map(|doc| doc.trace.clone()) else {
                return;
            };
            let Some(v) = s.heatmap.as_mut() else { return };
            match action.as_str() {
                "scope" => {
                    v.scope_mode = value.clamp(0, 3) as usize;
                    s.refresh_inspector_scope();
                }
                "sort" => v.select_sort(value.clamp(0, 7) as usize, trace.meta.time_scale()),
                "direction" => {
                    v.direction = value.clamp(0, 2) as usize;
                    if let Some((from, to, _)) = v.selection() {
                        v.direction_pair = Some((from, to));
                    }
                    v.refresh(&trace);
                }
                "filter-path" => {
                    v.path_filter = v.selection().map(|(from, to, _)| (from, to));
                    v.refresh(&trace);
                }
                "clear-inspector" => {
                    v.query.clear();
                    v.direction = 0;
                    v.direction_pair = None;
                    v.path_filter = None;
                    v.selected_task = None;
                    v.bounce_only = false;
                    v.refresh(&trace);
                }
                "filter-timeline" => s.filter_timeline_to_corridor(),
                "clear-timeline" => s.corridor_timeline_filter.clear(),
                "task" => {
                    v.selected_task = value.checked_sub(1).and_then(|i| {
                        v.task_rows(&trace)
                            .get(i as usize)
                            .map(|(task, _)| task.clone())
                    });
                }
                "inspect-task" => {
                    let Some(task) = v.selected_task.clone() else {
                        return;
                    };
                    s.open_migrations(&btf_analysis::sections::Target::Task(task));
                    show_migrations(&ui, &s);
                }
                "load-balance" => {
                    s.show_dock(crate::state::Dock::Statistics);
                    s.inspect_section("core_utilization");
                }
                _ => return,
            }
            show_heatmap(&ui, &s);
            if action.as_str() == "load-balance" {
                ui.set_heatmap_open(false);
            }
        }
        refresh_dock(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_heatmap_focus(move || {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        if st.borrow_mut().heatmap_focus() {
            refresh_dock(&ui, &st.borrow());
            request_redraw(&ui, &st);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_heatmap_source_migrations(move || {
        let Some(ui) = weak.upgrade() else { return };
        if st.borrow_mut().open_corridor_events() {
            show_migrations(&ui, &st.borrow());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_heatmap_ask_ai(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ask = crate::ai::heatmap_ask(&st.borrow());
        ask_turn(&ui, &st, ask);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_compare_ask_ai(move |page| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(c) = COMPARE.with(|x| x.borrow().0.clone()) else {
            return;
        };
        ask_turn(
            &ui,
            &st,
            Some(crate::ai::compare_ask(&c, page.max(0) as usize)),
        );
    });
    ui.on_panel_resized(|width| {
        update_settings(None, |c| c.dock_width = width as f64);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_orientation_changed(move |vertical| {
        let Some(ui) = weak.upgrade() else { return };
        set_vertical(&ui, &mut st.borrow_mut(), vertical);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_wheel(move |x, y, dx, dy, ctrl, shift| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let scale = s.scale as f64;
            let zoom_dy = dy as f64 * scale;
            // Vertical layout: the time axis is the screen's y axis.
            let (x, dx, dy) = if s.vertical {
                (y as f64 * scale, dy as f64 * scale, dx as f64 * scale)
            } else {
                (x as f64 * scale, dx as f64 * scale, dy as f64 * scale)
            };
            if ctrl {
                // Ctrl/Cmd + wheel: zoom at the pointer (V1 gesture).
                let factor = (1.0015f64).powf(-zoom_dy);
                s.zoom(x, factor);
            } else if shift || dx.abs() > dy.abs() {
                // Shift + wheel (or a horizontal swipe): pan the time axis.
                let d = if shift && dx == 0.0 { dy } else { dx };
                s.pan_time(d);
            } else {
                // Plain wheel: scroll rows (V1 gesture).
                s.vp.scroll_px -= dy;
                s.clamp_scroll();
            }
        }
        request_redraw(&ui, &st);
    });

    // Canvas pointer input, in logical px; `State` owns the gesture rules.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_press(move |x, y, button, ctrl| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let (x, y) = canvas_point(&s, x, y);
            s.press(x, y, button_of(button), ctrl);
        }
        request_redraw(&ui, &st);
    });

    // Right-click timeline menu. Coordinates arrive in logical canvas px;
    // state and rendering use physical px.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_context_action(move |action, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let (x, y) = canvas_point(&s, x, y);
            match action.as_str() {
                "clear-all" => s.clear_all_marks(),
                "zoom-slice" => s.zoom_to_slice(x, y),
                "place-cursor" => {
                    s.place_cursor(x, false);
                }
                "remove-cursor" => s.remove_nearest_cursor(x),
                "clear-cursors" => s.clear_cursors(),
                "bookmark" => s.add_mark_at(x, MarkKind::Bookmark),
                "annotation" => s.add_mark_at(x, MarkKind::Annotation),
                "fit" => s.fit(),
                "migrations" => {
                    let Some(target) = s.target_at(y) else { return };
                    s.open_migrations(&target);
                    drop(s);
                    show_migrations(&ui, &st.borrow());
                    return;
                }
                _ => return,
            }
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_target_at(move |x, y| {
        let Some(ui) = weak.upgrade() else {
            return SharedString::new();
        };
        sync_geometry(&ui, &mut st.borrow_mut());
        let s = st.borrow();
        let (_, y) = canvas_point(&s, x, y);
        s.target_at(y)
            .map(|t| s.target_name(&t))
            .unwrap_or_default()
            .into()
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_migration_go(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        st.borrow_mut().migration_go(i.max(0) as usize);
        ui.invoke_focus_timeline();
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_migrations_add_evidence(move || {
        let Some(ui) = weak.upgrade() else { return };
        let added = st.borrow_mut().add_migration_evidence();
        if added.is_some() {
            let subject = st
                .borrow()
                .migrations
                .as_ref()
                .map(|v| v.subject.clone())
                .unwrap_or_default();
            ui.set_hover_text(
                format!("Added “Migrations — {subject}” to the investigation.").into(),
            );
        }
        refresh_dock(&ui, &st.borrow());
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_pointer_move(move |x, y, shift| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let (x, y) = canvas_point(&s, x, y);
            s.pointer_move(x, y, shift);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_release(move |x, y, button, shift| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let (x, y) = canvas_point(&s, x, y);
            s.release(x, y, button_of(button), shift);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_double_click(move |x, y| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let (x, y) = canvas_point(&s, x, y);
            s.double_click(x, y);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_left(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().cancel();
        request_redraw(&ui, &st);
    });

    // Ruler: click toggles a cursor, drag pans, double-click fits (V1).
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_ruler_click(move |x, shift| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let k = s.scale as f64;
            s.ruler_click(x as f64 * k, shift);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_ruler_drag(move |dx| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        {
            let mut s = st.borrow_mut();
            let delta = dx as f64 * s.scale as f64;
            s.pan_time(delta);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_ruler_double_click(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().fit();
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_minimap_jump(move |frac| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().minimap_jump(frac as f64);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_label_clicked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            if let Some((core, None)) = s.core_of_row(row as usize) {
                s.toggle_core(core);
            } else if let Some(sti) = s.sti_of_row(row as usize) {
                s.toggle_wave(sti);
                s.clamp_scroll();
            }
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_format_clicked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            if let Some(sti) = s.sti_of_row(row as usize) {
                s.change_prefs(sti, |p| {
                    p.format = match p.format {
                        TagFormat::Uint32 => TagFormat::Int32,
                        TagFormat::Int32 => TagFormat::Float32,
                        TagFormat::Float32 => TagFormat::Uint32,
                    }
                });
            }
        }
        save_tag_prefs(&st.borrow());
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_scale_clicked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            if let Some(sti) = s.sti_of_row(row as usize) {
                s.change_prefs(sti, |p| {
                    p.scale = match p.scale {
                        TagScale::Linear => TagScale::Log2,
                        TagScale::Log2 => TagScale::Linear,
                    }
                });
            }
        }
        save_tag_prefs(&st.borrow());
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_tag_settings_clicked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(sti) = st.borrow().sti_of_row(row as usize) else {
            return;
        };
        TAG_DIALOG.with(|d| d.set(Some(sti)));
        refresh_tag_dialog(&ui, &st.borrow(), true);
        ui.set_tag_open(true);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_tag_command(move |command, text| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(sti) = TAG_DIALOG.with(|d| d.get()) else {
            return;
        };
        let index = text.parse::<i32>().unwrap_or(0);
        let command = match command.as_str() {
            "format" => TagCommand::Format(match index {
                1 => TagFormat::Int32,
                2 => TagFormat::Float32,
                _ => TagFormat::Uint32,
            }),
            "scale" => TagCommand::Scale(if index == 1 {
                TagScale::Log2
            } else {
                TagScale::Linear
            }),
            "zero" => TagCommand::ToggleZero,
            "rename" => TagCommand::Rename(text.to_string()),
            "all" => TagCommand::AllChannels,
            "reset" => TagCommand::Reset,
            _ => return,
        };
        let typing = matches!(command, TagCommand::Rename(_));
        st.borrow_mut().tag_command(sti, command);
        save_tag_prefs(&st.borrow());
        refresh_tag_dialog(&ui, &st.borrow(), !typing);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_recent(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let path = SETTINGS.with(|c| c.borrow().0.recent.get(i.max(0) as usize).cloned());
        if let Some(path) = path {
            start_load(&ui, &st, PathBuf::from(path));
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_save_session(move || {
        let Some(ui) = weak.upgrade() else { return };
        let json = build_session_text(&st.borrow());
        let Some(text) = json else {
            ui.set_error_text("Open a trace before saving a session.".into());
            return;
        };
        let default_name = st.borrow().doc.as_ref().map_or("session".to_string(), |d| {
            format!("{}.session.json", d.name)
        });
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Save session")
            .add_filter("Session", &["json"])
            .set_file_name(default_name)
            .save_file()
        {
            match std::fs::write(&path, text) {
                Ok(()) => ui.set_hover_text(format!("Saved session to {}", path.display()).into()),
                Err(e) => report_failure(&ui, format!("Could not save session: {e}").into()),
            }
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_load_session(move || {
        let Some(ui) = weak.upgrade() else { return };
        if st.borrow().doc.is_none() {
            ui.set_error_text("Open a trace before loading a session.".into());
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Load session")
            .add_filter("Session", &["json"])
            .pick_file()
        else {
            return;
        };
        sync_geometry(&ui, &mut st.borrow_mut());
        let outcome = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| JsonValue::parse(&t).map_err(|e| e.to_string()))
            .and_then(|v| crate::session::apply(&mut st.borrow_mut(), &v));
        match outcome {
            Ok(applied) => {
                ui.set_error_text(SharedString::new());
                ui.set_core_view(st.borrow().mode == ViewMode::Core);
                if let Some(dark) = applied.dark {
                    ui.global::<TimelineTheme>().set_dark(dark);
                    st.borrow_mut().theme = if dark { Theme::DARK } else { Theme::LIGHT };
                }
                ui.set_hover_text(
                    if applied.notes.is_empty() {
                        "Session loaded.".to_string()
                    } else {
                        format!("Session loaded. {}", applied.notes.join(" · "))
                    }
                    .into(),
                );
                refresh_stats(&ui, &st.borrow());
            }
            Err(e) => report_failure(&ui, format!("Could not load session: {e}").into()),
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_save_workspace(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(job) = WorkspaceJob::new(&st.borrow()) else {
            ui.set_error_text("Open a trace before saving a workspace.".into());
            return;
        };
        let default_name = st
            .borrow()
            .doc
            .as_ref()
            .map_or("workspace.btfw".to_string(), |d| {
                format!(
                    "{}.btfw",
                    d.name.trim_end_matches(".gz").trim_end_matches(".btf")
                )
            });
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save workspace")
            .add_filter("BTFViewer workspace", &["btfw"])
            .set_file_name(default_name);
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        ui.set_hover_text(format!("Saving workspace to {}…", path.display()).into());
        in_background(
            &ui,
            move || {
                let parts = job.build()?;
                btf_report::workspace::save_workspace(&path, &parts)
                    .map(|_| path)
                    .map_err(|e| e.to_string())
            },
            |ui, result| match result {
                Ok(path) => {
                    ui.set_hover_text(format!("Saved workspace to {}", path.display()).into())
                }
                Err(e) => report_failure(ui, format!("Could not save workspace: {e}").into()),
            },
        );
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_workspace(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Open workspace")
            .add_filter("BTFViewer workspace", &["btfw"]);
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            open_workspace_file(&ui, &st, &path);
        }
    });

    // Statistics computed on a worker thread (`redraw` starts it).
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_ready(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((job, result)) = STATS_READY.with(|r| r.borrow_mut().take()) else {
            return;
        };
        if st.borrow_mut().install_stats(job, result) {
            save_stats_layout(&ui, &st.borrow());
            refresh_dock(&ui, &st.borrow());
            request_redraw(&ui, &st);
        }
    });

    // Statistics panel.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_toggled(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().toggle_dock(Dock::Statistics);
        after_dock_change(&ui, &st);
    });

    // Statistics/Findings over the cursor window (true) or the whole trace.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_analysis_scope(move |scoped| {
        let Some(ui) = weak.upgrade() else { return };
        if !scoped {
            st.borrow_mut().set_analysis(None);
            after_dock_change(&ui, &st);
            refresh_plot(&ui, &st.borrow());
            return;
        }
        let (range, path) = {
            let s = st.borrow();
            let Some(doc) = &s.doc else { return };
            (s.cursor_range(), doc.path.clone())
        };
        let Some((lo, hi)) = range.filter(|(l, h)| h > l) else {
            ui.set_status_text("Place two cursors first (C), then scope the analysis.".into());
            return;
        };
        let Some(scope) = btf_core::trace::Scope::range(lo, hi) else { return };
        // The scoped trace is rebuilt from the source (a window is a
        // different parse, not a filter over the whole-trace one).
        ui.set_status_text("Analysing the cursor window…".into());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = match path {
                Some(p) => Trace::from_path_scoped(&p, scope)
                    .map(Arc::new)
                    .map_err(|e| e.to_string()),
                None => Err("this trace was opened from a workspace; reopen the original file to scope the analysis".to_string()),
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                SCOPED.with(|s| *s.borrow_mut() = Some((scope, result)));
                ui.invoke_analysis_scope_ready();
            });
        });
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_analysis_scope_ready(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((scope, result)) = SCOPED.with(|s| s.borrow_mut().take()) else {
            return;
        };
        match result {
            Ok(trace) => {
                ui.set_status_text(SharedString::new());
                st.borrow_mut().set_analysis(Some((scope, trace)));
                after_dock_change(&ui, &st);
                refresh_plot(&ui, &st.borrow());
            }
            Err(e) => ui.set_status_text(format!("Could not scope the analysis: {e}").into()),
        }
    });

    // Closes the open dialog / right panel (or opens Findings when closed).
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_dock_toggled(move || {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            if s.dock == Dock::Closed {
                s.show_dock(Dock::Findings);
            } else {
                s.dock = Dock::Closed;
                s.stats_panel.visible = false;
            }
        }
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_marks_clicked(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().mark_go(i as usize);
        after_dock_change(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_marks_deleted(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().mark_delete(i as usize);
        after_dock_change(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_marks_text_edited(move |t| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().mark_set_text(&t);
        // The row's own label changes; the LineEdit keeps its text.
        refresh_marks_rows(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_marks_export(move || {
        let Some(ui) = weak.upgrade() else { return };
        let csv = st.borrow().marks_csv();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export marks")
            .add_filter("CSV", &["csv"])
            .set_file_name("marks.csv");
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        match std::fs::write(&path, csv) {
            Ok(()) => ui.set_hover_text(format!("Exported marks to {}", path.display()).into()),
            Err(e) => report_failure(&ui, format!("Could not export marks: {e}").into()),
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_dock_tab_selected(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().show_dock(match i {
            0 => Dock::Findings,
            1 => Dock::Statistics,
            3 => Dock::Marks,
            4 => Dock::Find,
            5 => Dock::Assistant,
            _ => Dock::Investigation,
        });
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_finding_investigate(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().investigate_finding(i.max(0) as usize);
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_findings_investigate_all(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().investigate_all_findings();
        after_dock_change(&ui, &st);
    });

    // Inspect: open Statistics on the section the finding points at.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_finding_inspect(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            let inspect = s
                .findings()
                .get(i.max(0) as usize)
                .map(|f| f.inspect.clone());
            s.show_dock(Dock::Statistics);
            if let Some(m) = inspect {
                s.inspect_section(&m);
            }
        }
        save_stats_layout(&ui, &st.borrow());
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_add_evidence(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        if row >= 0 {
            st.borrow_mut().add_stats_evidence(row as usize);
        }
        after_dock_change(&ui, &st);
    });

    // Investigation: edits, navigation, files.
    let st = state.clone();
    ui.on_inv_title_edited(move |t| st.borrow_mut().set_investigation_title(t.as_str()));
    let st = state.clone();
    ui.on_inv_conclusion_edited(move |t| st.borrow_mut().set_investigation_conclusion(t.as_str()));

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_item_clicked(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        st.borrow_mut().navigate_to_item(id.as_str());
        ui.set_core_view(st.borrow().mode == ViewMode::Core);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_item_removed(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().remove_investigation_item(id.as_str());
        refresh_dock(&ui, &st.borrow());
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_add_window(move || {
        let Some(ui) = weak.upgrade() else { return };
        let added = st
            .borrow_mut()
            .add_range_evidence("Cursor window", "")
            .is_some();
        if !added {
            ui.set_hover_text("Place two cursors (C1–C2) to mark a window first.".into());
        }
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_new(move || {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            s.investigation = None;
            s.investigation_path = None;
        }
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_save(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(inv) = st.borrow().investigation.clone() else {
            ui.set_hover_text("Nothing to save yet — start from a finding first.".into());
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save investigation")
            .add_filter("Investigation", &["json"])
            .set_file_name("investigation.json");
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        let text = format!("{}\n", btf_report::investigation::dump_investigation(&inv));
        match std::fs::write(&path, text) {
            Ok(()) => {
                st.borrow_mut().investigation_path = Some(path.clone());
                ui.set_hover_text(format!("Saved investigation to {}", path.display()).into());
            }
            Err(e) => report_failure(&ui, format!("Could not save investigation: {e}").into()),
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_inv_open(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Open investigation")
            .add_filter("Investigation", &["json"])
            .pick_file()
        else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let inv = btf_report::investigation::load_investigation_text(&text);
                st.borrow_mut().set_investigation(inv, Some(path));
                ui.set_error_text(SharedString::new());
            }
            Err(e) => report_failure(&ui, format!("Could not open investigation: {e}").into()),
        }
        after_dock_change(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_section_selected(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let i = i.max(0) as usize;
        if st.borrow().stats_panel.selected != i {
            ui.set_stats_selected_row(-1);
        }
        st.borrow_mut().select_section(i);
        ui.set_stats_selected(i as i32);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_sort(move |col, desc| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut s = st.borrow_mut();
            let sel = s.stats_panel.selected;
            s.stats_panel.set_sort(sel, col.max(0) as usize, desc);
        }
        ui.set_stats_selected_row(-1);
        refresh_stats(&ui, &st.borrow());
    });

    // Card chrome: expand/collapse, pin, chips, section filter, symptoms.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_card_toggled(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut()
            .stats_panel
            .toggle_expanded(i.max(0) as usize);
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_card_pinned(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().stats_panel.toggle_pin(i.max(0) as usize);
        save_stats_layout(&ui, &st.borrow());
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_card_moved(move |i, up| {
        let Some(ui) = weak.upgrade() else { return };
        if st
            .borrow_mut()
            .stats_panel
            .move_section(i.max(0) as usize, up)
        {
            save_stats_layout(&ui, &st.borrow());
            refresh_stats(&ui, &st.borrow());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_expand_all(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().stats_panel.set_all_expanded(on);
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_reset_order(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().stats_panel.reset_order();
        save_stats_layout(&ui, &st.borrow());
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_chip_toggled(move |label| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(g) = btf_analysis::sections::Group::ALL
            .into_iter()
            .find(|g| g.label() == label.as_str())
        {
            st.borrow_mut().stats_panel.toggle_group(g);
        }
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_clear_filter(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().stats_panel.clear_filter();
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_query(move |q| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().stats_panel.query = q.to_string();
        refresh_stats(&ui, &st.borrow());
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_symptom(move |k| {
        let Some(ui) = weak.upgrade() else { return };
        let target = st
            .borrow()
            .stats_panel
            .symptoms()
            .get(k.max(0) as usize)
            .map(|&(_, t)| t);
        match target {
            Some(Some(i)) => {
                st.borrow_mut().stats_panel.jump_to(i);
                save_stats_layout(&ui, &st.borrow());
                ui.set_stats_selected_row(-1);
                refresh_stats(&ui, &st.borrow());
            }
            // "Unknown issue" lands on Analysis Findings.
            Some(None) => {
                st.borrow_mut().show_dock(Dock::Findings);
                after_dock_change(&ui, &st);
            }
            None => {}
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_export_html(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((render, name)) = st.borrow().stats_report_job() else {
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export Statistics report")
            .add_filter("HTML", &["html"])
            .set_file_name(format!("{name}_stats.html"));
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        ui.set_hover_text(format!("Exporting report to {}…", path.display()).into());
        in_background(
            &ui,
            move || std::fs::write(&path, render()).map(|()| path),
            |ui, result| match result {
                Ok(path) => {
                    ui.set_hover_text(format!("Exported report to {}", path.display()).into())
                }
                Err(e) => report_failure(ui, format!("Could not export report: {e}").into()),
            },
        );
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_row_clicked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        if row < 0 {
            return;
        }
        sync_geometry(&ui, &mut st.borrow_mut());
        ui.set_stats_selected_row(row);
        {
            let mut s = st.borrow_mut();
            s.stats_row_clicked(row as usize);
            // A core target switches the timeline to Core View.
            ui.set_core_view(s.mode == ViewMode::Core);
        }
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_cell_clicked(move |row, col| {
        let Some(ui) = weak.upgrade() else { return };
        if row < 0 || col < 0 {
            return;
        }
        sync_geometry(&ui, &mut st.borrow_mut());
        ui.set_stats_selected_row(row);
        let hit = st
            .borrow_mut()
            .stats_cell_clicked(row as usize, col as usize);
        if let Some((key, title, t, v)) = hit {
            let s = st.borrow();
            ui.set_core_view(s.mode == ViewMode::Core);
            if let Some(doc) = &s.doc {
                ui.set_hover_text(
                    format!(
                        "{} {title} sample at {}: {}",
                        key.title(),
                        format_time(t, &doc.time_scale),
                        key.metric.format_value(v, &doc.time_scale)
                    )
                    .into(),
                );
            }
        }
        request_redraw(&ui, &st);
    });

    // Trace Compare.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_open_compare(move || {
        let Some(ui) = weak.upgrade() else { return };
        open_compare(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_compare_run(move || {
        let Some(ui) = weak.upgrade() else { return };
        run_compare(&ui, &st);
    });
    let weak = ui.as_weak();
    ui.on_compare_export(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(c) = COMPARE.with(|x| x.borrow().0.clone()) else {
            return;
        };
        let stem = |n: &str| {
            std::path::Path::new(n)
                .file_stem()
                .map_or("trace".to_string(), |s| s.to_string_lossy().into_owned())
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export Trace Compare")
            .add_filter("HTML", &["html"])
            .set_file_name(format!(
                "{}_vs_{}_compare.html",
                stem(&c.baseline_name),
                stem(&c.candidate_name)
            ));
        if let Some(dir) = SETTINGS.with(|c| c.borrow().0.last_dir.clone()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        ui.set_hover_text(format!("Exporting Trace Compare to {}…", path.display()).into());
        in_background(
            &ui,
            move || {
                let generator = format!("BTFViewer {}", env!("CARGO_PKG_VERSION"));
                let html = btf_report::compare::compare_html(&c, &generator, &utc_now_iso());
                std::fs::write(&path, html).map(|()| path)
            },
            |ui, result| match result {
                Ok(path) => ui
                    .set_hover_text(format!("Exported Trace Compare to {}", path.display()).into()),
                Err(e) => report_failure(ui, format!("Could not export Trace Compare: {e}").into()),
            },
        );
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_compare_add_evidence(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(c) = COMPARE.with(|x| x.borrow().0.clone()) else {
            return;
        };
        let Some(change) = c.changes.get(i.max(0) as usize) else {
            return;
        };
        let added =
            st.borrow_mut()
                .add_compare_evidence(change, &c.baseline_name, &c.candidate_name);
        if added.is_some() {
            let subject = match &change.task {
                Some(t) => format!("{t} — {}", change.metric.label),
                None => change.metric.label.clone(),
            };
            ui.set_hover_text(format!("Added “{subject}” to the investigation.").into());
        }
        refresh_dock(&ui, &st.borrow());
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_panel_key(move |text| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        sync_geometry(&ui, &mut st.borrow_mut());
        let row = usize::try_from(ui.get_stats_selected_row()).ok();
        let out = st.borrow_mut().panel_key(&text, row);
        match out {
            PanelKey::Ignored => return false,
            PanelKey::Leave => ui.invoke_focus_timeline(),
            PanelKey::Stats { row, cards, plot } => {
                let s = st.borrow();
                ui.set_stats_selected(s.stats_panel.selected as i32);
                ui.set_stats_selected_row(row.map_or(-1, |r| r as i32));
                ui.set_core_view(s.mode == ViewMode::Core);
                if cards {
                    refresh_stats(&ui, &s);
                }
                if plot {
                    refresh_plot(&ui, &s);
                }
            }
            PanelKey::Marks => after_dock_change(&ui, &st),
        }
        request_redraw(&ui, &st);
        true
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_stats_row_plot(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        if row >= 0 && st.borrow_mut().stats_row_plot(row as usize) {
            refresh_plot(&ui, &st.borrow());
            request_redraw(&ui, &st);
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_metric_selected(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let metric = st
            .borrow()
            .plot
            .as_ref()
            .and_then(|p| p.key.metric.family().get(i.max(0) as usize).copied());
        if let Some(metric) = metric {
            st.borrow_mut().set_plot_metric(metric);
            refresh_plot(&ui, &st.borrow());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_task(move || {
        let Some(ui) = weak.upgrade() else { return };
        let opened = {
            let mut s = st.borrow_mut();
            match s.highlighted_task() {
                Some(mk) => s.open_task_plot(&mk, PlotMetric::Execution),
                None => false,
            }
        };
        if opened {
            refresh_plot(&ui, &st.borrow());
            request_redraw(&ui, &st);
        } else {
            ui.set_hover_text("Highlight a task first (click a slice or press Tab).".into());
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_ticks(move || {
        let Some(ui) = weak.upgrade() else { return };
        if st
            .borrow_mut()
            .open_plot(btf_analysis::plots::PlotKey::tick())
        {
            refresh_plot(&ui, &st.borrow());
            request_redraw(&ui, &st);
        }
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_close(move || {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut().plot = None;
        refresh_plot(&ui, &st.borrow());
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_clicked(move |fx, fy, w, h| {
        let Some(ui) = weak.upgrade() else { return };
        let hit = st
            .borrow_mut()
            .plot_click(fx as f64, fy as f64, w as f64, h as f64);
        if let Some((t, v, annotated)) = hit {
            let s = st.borrow();
            if let (Some(doc), Some(plot)) = (&s.doc, &s.plot) {
                ui.set_hover_text(
                    format!(
                        "{} sample at {}: {}{}",
                        plot.key.metric.label(),
                        format_time(t, &doc.time_scale),
                        plot.key.metric.format_value(v, &doc.time_scale),
                        if annotated {
                            " · annotation added"
                        } else {
                            ""
                        }
                    )
                    .into(),
                );
            }
        }
        request_redraw(&ui, &st);
    });
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_plot_resized(move || {
        let Some(ui) = weak.upgrade() else { return };
        // Repaint at the new size once layout settles, not mid-change.
        let weak = ui.as_weak();
        let st = st.clone();
        slint::Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(ui) = weak.upgrade() {
                if let Ok(s) = st.try_borrow() {
                    if s.plot.is_some() {
                        refresh_plot(&ui, &s);
                    }
                }
            }
        });
    });

    // Command palette.
    let weak = ui.as_weak();
    ui.on_palette_query(move |q| {
        if let Some(ui) = weak.upgrade() {
            refresh_palette(&ui, q.as_str());
        }
    });

    let weak = ui.as_weak();
    ui.on_palette_run(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let entry = PALETTE.with(|p| p.borrow().get(i.max(0) as usize).copied());
        ui.set_palette_open(false);
        if let Some(entry) = entry {
            update_settings(Some(&ui), |c| {
                palette::remember(&mut c.recent_commands, entry.id)
            });
            run_command(&ui, entry.cmd);
        }
    });

    // Find bar: query or mode changed / F3 buttons.
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_find_changed(move |query, mode| {
        let Some(ui) = weak.upgrade() else { return };
        st.borrow_mut()
            .set_find(query.as_str(), FindMode::parse(mode.as_str()));
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_find_step(move |forward| {
        let Some(ui) = weak.upgrade() else { return };
        sync_geometry(&ui, &mut st.borrow_mut());
        st.borrow_mut().find_step(forward);
        request_redraw(&ui, &st);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_key(move |text, shift, ctrl| {
        let Some(ui) = weak.upgrade() else { return };
        // Trace tabs: Ctrl+W closes the active one, Ctrl+(Shift+)Tab cycles.
        let tab_key = |k: slint::platform::Key| text.as_str() == char::from(k).to_string();
        if ctrl && text.eq_ignore_ascii_case("w") {
            let active = TABS.with(|t| (t.borrow().len() > 0).then(|| t.borrow().active()));
            if let Some(i) = active {
                ui.invoke_tab_closed(i as i32);
            }
            return;
        }
        if ctrl && (tab_key(slint::platform::Key::Tab) || tab_key(slint::platform::Key::Backtab)) {
            let forward = tab_key(slint::platform::Key::Tab) && !shift;
            let cycled = TABS.with(|t| t.borrow_mut().cycle(forward, &mut st.borrow_mut()));
            if cycled {
                after_tab_change(&ui, &st);
            }
            return;
        }
        sync_geometry(&ui, &mut st.borrow_mut());
        let result = st.borrow_mut().key(text.as_str(), shift, ctrl);
        match result {
            KeyResult::Ignored => return,
            KeyResult::Redraw => {}
            KeyResult::FocusFind => ui.invoke_focus_find(),
            KeyResult::OpenPalette => open_palette(&ui),
            KeyResult::OpenSettings => ui.invoke_open_settings(),
            KeyResult::FocusPanel => ui.invoke_focus_panel(),
            KeyResult::ToggleTheme => {
                let dark = !ui.global::<TimelineTheme>().get_dark();
                ui.global::<TimelineTheme>().set_dark(dark);
                st.borrow_mut().theme = if dark { Theme::DARK } else { Theme::LIGHT };
                update_settings(Some(&ui), |c| c.dark = dark);
                refresh_plot(&ui, &st.borrow());
            }
        }
        // `H` / `V` switch the layout; it is persisted like `I`.
        let vertical = st.borrow().vertical;
        if ui.get_vertical() != vertical {
            set_vertical(&ui, &mut st.borrow_mut(), vertical);
        }
        // `I` (STI rows) is a persisted display setting.
        let show_sti = st.borrow().show_sti;
        if SETTINGS.with(|c| c.borrow().0.show_sti) != show_sti {
            update_settings(Some(&ui), |c| c.show_sti = show_sti);
        }
        request_redraw(&ui, &st);
    });
}

fn build_session_text(s: &State) -> Option<String> {
    crate::session::build(s, &utc_now_iso()).map(|v| format!("{}\n", v.to_pretty_string()))
}

/// Plot image size (physical px) before the panel has been laid out.
const PLOT_SCATTER_PX: (usize, usize) = (1000, 280);
const PLOT_SIDE_PX: (usize, usize) = (600, 280);

/// A chart's on-screen size in physical px, so it is painted 1:1.
fn plot_px(ui: &MainWindow, (w, h): (f32, f32), fallback: (usize, usize)) -> (usize, usize) {
    let sf = ui.window().scale_factor();
    if w < 8.0 || h < 8.0 {
        return fallback;
    }
    let px = |l: f32| ((l * sf).round() as usize).clamp(16, 4096);
    (px(w), px(h))
}

fn plot_image(c: crate::plot::Canvas) -> Image {
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&c.px, c.w as u32, c.h as u32);
    Image::from_rgba8(buf)
}

/// Shows (or hides) the metric plot panel for the active tab's plot.
fn refresh_plot(ui: &MainWindow, s: &State) {
    let (Some(doc), Some(plot)) = (&s.doc, &s.plot) else {
        ui.set_plot_open(false);
        return;
    };
    let metric = plot.key.metric;
    let fmt = |v: i64| metric.format_value(v, &doc.time_scale);
    let color = match plot.color {
        Some(c) => crate::timeline::task_color(c, false, &s.theme),
        None => s.theme.load,
    };
    let pts = &plot.points;
    let summary = btf_analysis::plots::summary(pts, metric);
    ui.set_plot_title(
        format!(
            "{} · {}",
            plot.key.title(),
            if s.analysis_scope().is_some() {
                "cursor window"
            } else {
                "whole trace"
            }
        )
        .into(),
    );
    ui.set_plot_summary(
        match &summary {
            Some(m) => format!(
                "n={}  min={}  p50={}  p95={}  p99={}  max={}",
                m.count,
                fmt(m.min as i64),
                fmt(m.p50 as i64),
                fmt(m.p95 as i64),
                fmt(m.p99 as i64),
                fmt(m.max as i64)
            ),
            None => "No samples for this metric.".into(),
        }
        .into(),
    );
    ui.set_plot_note(
        match metric {
            PlotMetric::Response => "Heuristic: not an explicit release/completion pair.",
            PlotMetric::MutexWait => "Heuristic: owner and wait inferred from take/give order.",
            _ => "",
        }
        .into(),
    );
    let family = metric.family();
    ui.set_plot_metrics(ModelRc::new(VecModel::from(
        family
            .iter()
            .map(|m| SharedString::from(m.label()))
            .collect::<Vec<_>>(),
    )));
    ui.set_plot_metric(family.iter().position(|&m| m == metric).unwrap_or(0) as i32);
    let (sw, sh) = plot_px(
        ui,
        (ui.get_plot_scatter_w(), ui.get_plot_scatter_h()),
        PLOT_SCATTER_PX,
    );
    let (hw, hh) = plot_px(
        ui,
        (ui.get_plot_hist_w(), ui.get_plot_hist_h()),
        PLOT_SIDE_PX,
    );
    ui.set_plot_scatter(plot_image(crate::plot::scatter(
        pts, sw, sh, color, &s.theme,
    )));
    let hist = btf_analysis::plots::histogram(pts, crate::plot::HIST_BINS);
    let (hlo, hhi, counts) = hist.unwrap_or((0, 0, Vec::new()));
    let cdf = btf_analysis::plots::cdf(pts);
    let marks: Vec<i64> = summary
        .as_ref()
        .map_or_else(Vec::new, |m| vec![m.p50 as i64, m.p95 as i64, m.p99 as i64]);
    ui.set_plot_hist(plot_image(crate::plot::distribution(
        &counts,
        (hlo, hhi),
        &cdf,
        &marks,
        hw,
        hh,
        color,
        &s.theme,
    )));
    let (_, vmax) = crate::plot::value_range(pts);
    let (t0, t1) = crate::plot::time_range(pts);
    let origin = doc.index.time_min;
    let tfmt = |v: i64| format_time(v, &doc.time_scale);
    let text = |v: String| -> SharedString {
        if pts.is_empty() {
            SharedString::new()
        } else {
            v.into()
        }
    };
    ui.set_plot_v_max(text(fmt(vmax)));
    ui.set_plot_t_lo(text(tfmt(t0 - origin)));
    ui.set_plot_t_hi(text(tfmt(t1 - origin)));
    ui.set_plot_h_lo(text(fmt(hlo)));
    ui.set_plot_h_mid(text(fmt(hlo + (hhi - hlo) / 2)));
    ui.set_plot_h_hi(text(fmt(hhi)));
    ui.set_plot_h_count(counts.iter().copied().max().unwrap_or(0).to_string().into());
    ui.set_plot_open(true);
}

/// Publishes the trace tab titles and the active tab.
fn refresh_tabs(ui: &MainWindow) {
    let (names, active) = TABS.with(|t| {
        let t = t.borrow();
        (t.names(), t.active())
    });
    ui.set_trace_tabs(ModelRc::new(VecModel::from(
        names
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    ui.set_active_trace_tab(active as i32);
}

/// Shows the newly active trace tab (or the empty window after the last
/// one closed). Display settings follow the window, not the tab.
fn after_tab_change(ui: &MainWindow, st: &Rc<RefCell<State>>) {
    {
        let mut s = st.borrow_mut();
        s.theme = if ui.global::<TimelineTheme>().get_dark() {
            Theme::DARK
        } else {
            Theme::LIGHT
        };
        s.incident_overlay = ui.get_incident_overlay();
        s.show_sti = SETTINGS.with(|c| c.borrow().0.show_sti);
        s.row_logical_px = SETTINGS.with(|c| c.borrow().0.row_height) as f32;
        s.vertical = ui.get_vertical();
        s.restart_stats_job();
        ui.set_trace_name(
            s.doc
                .as_ref()
                .map_or_else(SharedString::new, |d| d.name.as_str().into()),
        );
        ui.set_core_view(s.mode == ViewMode::Core);
        ui.set_cpu_load_manual_height(s.cpu_load_height);
        ui.set_cpu_load_hover(-1.0);
        ui.set_find_text(s.find.query.as_str().into());
    }
    sync_geometry(ui, &mut st.borrow_mut());
    refresh_tabs(ui);
    refresh_dock(ui, &st.borrow());
    refresh_plot(ui, &st.borrow());
    show_heatmap(ui, &st.borrow());
    refresh_assistant(ui, &st.borrow());
    ui.set_hover_text(SharedString::new());
    request_redraw(ui, st);
}

/// Refreshes the dock after a tab or data change, and remembers the
/// Statistics panel state.
fn after_dock_change(ui: &MainWindow, st: &Rc<RefCell<State>>) {
    let stats_open = st.borrow().stats_panel.visible;
    update_settings(Some(ui), |c| c.stats_visible = stats_open);
    refresh_dock(ui, &st.borrow());
    request_redraw(ui, st);
}

/// The Marks tab: one row per mark in time order, plus the edit box.
fn refresh_marks_rows(ui: &MainWindow, s: &State) {
    let Some(doc) = &s.doc else {
        ui.set_marks_rows(ModelRc::default());
        return;
    };
    let origin = doc.index.time_min as f64;
    let rows: Vec<InvRow> = s
        .marks
        .iter()
        .map(|m| InvRow {
            header: false,
            id: m.id.to_string().into(),
            title: if m.text.is_empty() {
                match m.kind {
                    MarkKind::Bookmark => "Bookmark".into(),
                    MarkKind::Annotation => "(empty note)".into(),
                }
            } else {
                m.text.clone().into()
            },
            note: format!("+{}", format_precise(m.t as f64 - origin, &doc.time_scale)).into(),
            badge: match m.kind {
                MarkKind::Bookmark => "Bookmark",
                MarkKind::Annotation => "Note",
            }
            .into(),
            stale: false,
            evidence: false,
            ai: false,
        })
        .collect();
    let selected = s
        .marks_selected
        .and_then(|id| s.marks.iter().position(|m| m.id == id));
    ui.set_marks_selected(selected.map_or(-1, |i| i as i32));
    ui.set_marks_text(selected.map_or(SharedString::new(), |i| s.marks[i].text.clone().into()));
    ui.set_marks_rows(ModelRc::new(VecModel::from(rows)));
}

/// Pushes the dock's state (visibility, tab, and the three tabs' models).
fn refresh_dock(ui: &MainWindow, s: &State) {
    ui.set_dock_visible(s.dock != Dock::Closed);
    ui.set_dock_tab(match s.dock {
        Dock::Statistics => 1,
        Dock::Investigation => 2,
        Dock::Marks => 3,
        Dock::Find => 4,
        Dock::Assistant => 5,
        _ => 0,
    });
    ui.set_stats_visible(s.stats_panel.visible);
    refresh_assistant(ui, s);
    refresh_marks_rows(ui, s);
    refresh_scope(ui, s);
    let findings = s.findings();
    ui.set_findings_status(
        if s.doc.is_none() {
            String::new()
        } else {
            format!("{} finding(s)", findings.len())
        }
        .into(),
    );
    ui.set_findings_rows(ModelRc::new(VecModel::from(
        findings
            .iter()
            .map(|f| FindingRow {
                severity: match f.severity {
                    btf_analysis::findings::Severity::Error => "error",
                    btf_analysis::findings::Severity::Warning => "warning",
                    btf_analysis::findings::Severity::Info => "info",
                }
                .into(),
                title: f.title.as_str().into(),
                text: f.observation.as_str().into(),
            })
            .collect::<Vec<_>>(),
    )));
    refresh_stats(ui, s);
    let rows = s.investigation_rows();
    let evidence = rows
        .iter()
        .filter(|r| !r.header && !r.badge.is_empty())
        .count();
    ui.set_inv_status(
        s.investigation
            .as_ref()
            .map_or("No investigation yet".to_string(), |i| {
                format!("{} · {evidence} item(s)", i.status.label())
            })
            .into(),
    );
    ui.set_inv_title(
        s.investigation
            .as_ref()
            .map_or(SharedString::new(), |i| i.title.as_str().into()),
    );
    ui.set_inv_conclusion(
        s.investigation
            .as_ref()
            .map_or(SharedString::new(), |i| i.conclusion.as_str().into()),
    );
    ui.set_inv_rows(ModelRc::new(VecModel::from(
        rows.into_iter()
            .map(|r| InvRow {
                header: r.header,
                id: r.id.into(),
                title: r.title.into(),
                note: r.note.into(),
                badge: r.badge.into(),
                stale: r.stale,
                evidence: r.evidence,
                ai: r.ai,
            })
            .collect::<Vec<_>>(),
    )));
}

/// Persists the Statistics pins and card order (by section id).
fn save_stats_layout(ui: &MainWindow, s: &State) {
    let (pins, order) = s.stats_panel.layout_ids.clone();
    update_settings(Some(ui), |c| {
        c.stats_pins = pins;
        c.stats_order = order;
    });
}

/// Pushes the analysis scope: the status-bar label and the Statistics banner.
fn refresh_scope(ui: &MainWindow, s: &State) {
    ui.set_analysis_context(s.analysis_context(false).into());
    ui.set_analysis_context_full(s.analysis_context(true).into());
    let (scoped, badge, detail) = s.scope_banner();
    ui.set_scope_label(if scoped {
        detail.as_str().into()
    } else {
        SharedString::new()
    });
    ui.set_scope_scoped(scoped);
    ui.set_scope_badge(badge.into());
    ui.set_scope_detail(detail.into());
}

/// Pushes the Statistics panel: category chips, summary lines, symptom
/// shortcuts, and one card per visible section (rows in its sort order).
/// An expanded Statistics card lists at most this many rows (V1's
/// `PREEMPTION_CHAIN_MAX_ROWS`); sorting still ranks every row.
const MAX_STATS_CARD_ROWS: usize = 2000;

fn stats_card_note(listed: usize, total: usize) -> String {
    if listed < total {
        format!(
            "Showing the first {} of {} rows in this order. Sort by a column to see others.",
            crate::commands::group_thousands(listed as i64),
            crate::commands::group_thousands(total as i64)
        )
    } else {
        String::new()
    }
}

fn refresh_stats(ui: &MainWindow, s: &State) {
    use btf_analysis::sections::Group;
    let panel = &s.stats_panel;
    ui.set_stats_selected(panel.selected as i32);
    ui.set_stats_empty(panel.sections.is_empty());
    ui.set_stats_busy(panel.busy());
    ui.set_stats_has_pins(panel.has_custom_order());
    ui.set_stats_filter_note(
        panel
            .filtered()
            .map_or(String::new(), |(shown, total)| {
                format!("Showing {shown} of {total} sections")
            })
            .into(),
    );
    ui.set_stats_summary(ModelRc::new(VecModel::from(
        panel
            .summary
            .iter()
            .map(|l| SharedString::from(l.as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_stats_symptoms(ModelRc::new(VecModel::from(
        panel
            .symptoms()
            .into_iter()
            .map(|(t, _)| SharedString::from(t))
            .collect::<Vec<_>>(),
    )));
    ui.set_stats_chips(ModelRc::new(VecModel::from(
        Group::ALL
            .iter()
            .filter_map(|&g| {
                let count = panel.sections.iter().filter(|x| x.group == g).count();
                (count > 0).then(|| StatsChip {
                    group: g.label().into(),
                    count: count as i32,
                    on: !panel.hidden_groups.contains(&g),
                })
            })
            .collect::<Vec<_>>(),
    )));
    let cards: Vec<StatsCard> = panel
        .display_order()
        .into_iter()
        .filter(|&i| panel.card_visible(i))
        .map(|i| {
            let sec = &panel.sections[i];
            let quality = match sec.quality {
                btf_analysis::EvidenceQuality::Measured => "Measured",
                btf_analysis::EvidenceQuality::Derived => "Derived",
                btf_analysis::EvidenceQuality::Heuristic => "Heuristic",
                btf_analysis::EvidenceQuality::Configured => "Configured",
            };
            // A trailing percentage column draws a utilisation bar per row.
            let pct_col = sec.columns.len().checked_sub(1).filter(|&c| {
                sec.columns[c].numeric
                    && sec.rows.iter().all(|r| {
                        r.cells
                            .get(c)
                            .is_some_and(|x| x.text.ends_with('%') && x.sort.is_some())
                    })
            });
            let listed = sec.rows.len().min(MAX_STATS_CARD_ROWS);
            let rows: Vec<StatsRow> = if panel.is_expanded(i) {
                panel
                    .order_of(i)
                    .into_iter()
                    .take(listed)
                    .map(|r| {
                        let row = &sec.rows[r];
                        StatsRow {
                            cells: ModelRc::new(VecModel::from(
                                row.cells
                                    .iter()
                                    .map(|c| SharedString::from(c.text.as_str()))
                                    .collect::<Vec<_>>(),
                            )),
                            jump: row.plot.is_some(),
                            bar: pct_col
                                .and_then(|c| row.cells[c].sort)
                                .map_or(-1.0, |p| (p / 100.0) as f32),
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let (sort_col, sort_desc) =
                panel.sort_of(i).map_or((-1, false), |(c, d)| (c as i32, d));
            StatsCard {
                index: i as i32,
                title: sec.title.into(),
                group: sec.group.label().into(),
                badge: match sec.group {
                    Group::Scheduling => "SCHED".into(),
                    g => g.label().to_uppercase().into(),
                },
                quality: match sec.quality {
                    btf_analysis::EvidenceQuality::Heuristic
                    | btf_analysis::EvidenceQuality::Configured => quality,
                    _ => "",
                }
                .into(),
                tip: format!("{quality} · {}", sec.help).into(),
                expanded: panel.is_expanded(i),
                pinned: panel.pins.contains(&i),
                columns: ModelRc::new(VecModel::from(
                    sec.columns
                        .iter()
                        .map(|c| SharedString::from(c.title.as_str()))
                        .collect::<Vec<_>>(),
                )),
                numeric: ModelRc::new(VecModel::from(
                    sec.columns.iter().map(|c| c.numeric).collect::<Vec<_>>(),
                )),
                links: ModelRc::new(VecModel::from(
                    sec.columns
                        .iter()
                        .map(|c| c.percentile.is_some())
                        .collect::<Vec<_>>(),
                )),
                sort_col,
                sort_desc,
                rows: ModelRc::new(VecModel::from(rows)),
                note: stats_card_note(listed, sec.rows.len()).into(),
            }
        })
        .collect();
    ui.set_stats_cards(ModelRc::new(VecModel::from(cards)));
}

/// What only the UI thread can gather for a workspace save; the rest
/// (trace bytes, health, findings, report) is built by [`Self::build`] on a
/// worker thread.
struct WorkspaceJob {
    trace: Arc<Trace>,
    name: String,
    path: PathBuf,
    view_state: Option<btf_report::json::JsonValue>,
    investigation: Option<btf_analysis::investigation::Investigation>,
}

impl WorkspaceJob {
    fn new(s: &State) -> Option<WorkspaceJob> {
        let doc = s.doc.as_ref()?;
        Some(WorkspaceJob {
            trace: doc.trace.clone(),
            name: doc.name.clone(),
            path: doc.path.clone()?,
            view_state: crate::session::build(s, &utc_now_iso()),
            investigation: s.investigation.clone(),
        })
    }

    /// Everything a workspace saves for the open trace: the trace's raw
    /// bytes (re-read from its file), the view state, health, findings, the
    /// current investigation, and the rendered report.
    fn build(self) -> Result<btf_report::workspace::SaveParts, String> {
        use btf_report::json::report::{stats_report_json, trace_health_json};
        let raw: Vec<u8> = std::fs::read(&self.path)
            .map_err(|e| format!("could not re-read {}: {e}", self.path.display()))?;
        let member = if btf_core::format::gzip::is_gzip(&raw) {
            "trace/source.btf.gz"
        } else if raw.starts_with(b"BZh") {
            "trace/source.btf.bz2"
        } else if btf_core::format::zip::is_zip(&raw) {
            "trace/source.btf.zip"
        } else {
            "trace/source.btf"
        };
        let findings = btf_analysis::findings::analysis_findings(
            &self.trace,
            &btf_analysis::timing::DeadlineBudgetAnalysis::default(),
        );
        let version = env!("CARGO_PKG_VERSION");
        let payload = stats_report_json(
            &self.trace,
            &self.name,
            &format!("BTFViewer {version}"),
            &utc_now_iso(),
        );
        Ok(btf_report::workspace::SaveParts {
            trace_member: Some(member.to_string()),
            trace_name: self.name,
            trace_size: raw.len() as u64,
            trace_sha256: btf_core::format::sha256::sha256_hex(&raw),
            trace_bytes: Some(raw),
            view_state: self.view_state,
            health: Some(trace_health_json(&btf_analysis::health::trace_health(
                &self.trace,
            ))),
            findings: Some(
                btf_analysis::findings::investigation::build_investigation_findings(&findings)
                    .iter()
                    .map(btf_report::json::investigation_finding_to_json)
                    .collect(),
            ),
            investigation: self.investigation,
            report_html: Some(btf_report::html::stats_report_html(&payload)),
            btfviewer_version: version.to_string(),
            ..Default::default()
        })
    }
}

/// Opens Trace Compare over two of the open tabs (by default the active
/// one as the candidate) and starts the comparison.
fn open_compare(ui: &MainWindow, st: &Rc<RefCell<State>>) {
    let (names, active) = TABS.with(|t| {
        let t = t.borrow();
        (t.names(), t.active() as i32)
    });
    if names.len() < 2 {
        ui.set_error_text("Open at least two traces to compare them.".into());
        return;
    }
    let n = names.len() as i32;
    let (a, b) = (ui.get_compare_a(), ui.get_compare_b());
    if !(0..n).contains(&a) || !(0..n).contains(&b) || a == b {
        ui.set_compare_a(if active == 0 { 1 } else { 0 });
        ui.set_compare_b(active);
    }
    ui.set_compare_tabs(ModelRc::new(VecModel::from(
        names
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    ui.set_compare_convention(
        format!(
            "{}. Status is for the candidate relative to the baseline.",
            btf_analysis::compare::DELTA_CONVENTION
        )
        .into(),
    );
    ui.set_compare_open(true);
    run_compare(ui, st);
}

/// Compares the chosen tabs (each over what its Statistics cover) on a
/// worker thread — inline in snapshot mode.
fn run_compare(ui: &MainWindow, st: &Rc<RefCell<State>>) {
    let (a, b) = (
        ui.get_compare_a().max(0) as usize,
        ui.get_compare_b().max(0) as usize,
    );
    let active = TABS.with(|t| t.borrow().active());
    let side = |i: usize| {
        if i == active {
            st.borrow().compare_side()
        } else {
            TABS.with(|t| t.borrow().stashed(i).and_then(State::compare_side))
        }
    };
    let job = COMPARE.with(|x| {
        let mut x = x.borrow_mut();
        x.0 = None;
        x.1 += 1;
        x.1
    });
    show_comparison(ui, None);
    let (Some((ta, na, sa)), Some((tb, nb, sb))) = (side(a), side(b)) else {
        return;
    };
    ui.set_compare_scope_a(sa.into());
    ui.set_compare_scope_b(sb.into());
    if a == b {
        ui.set_compare_verdict("Choose two different traces.".into());
        return;
    }
    let work = move || btf_analysis::compare::compare_traces(&ta, &tb, &na, &nb);
    let done = move |ui: &MainWindow, c: btf_analysis::compare::TraceComparison| {
        if COMPARE.with(|x| x.borrow().1) != job {
            return;
        }
        show_comparison(ui, Some(&c));
        COMPARE.with(|x| x.borrow_mut().0 = Some(Arc::new(c)));
    };
    if st.borrow().background_stats {
        ui.set_compare_busy(true);
        in_background(ui, work, done);
    } else {
        done(ui, work());
    }
}

/// Pushes a comparison (or, with `None`, an empty one) to the dialog.
/// Fills the Migrations dialog from `State::migrations` and opens it.
fn show_migrations(ui: &MainWindow, s: &State) {
    let Some(v) = &s.migrations else { return };
    let strings = |v: Vec<String>| {
        ModelRc::new(VecModel::from(
            v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
        ))
    };
    ui.set_migrations_table(CompareTable {
        bars: false,
        numeric: ModelRc::new(VecModel::from(
            v.headers
                .iter()
                .map(|h| matches!(*h, "Time" | "Gap"))
                .collect::<Vec<_>>(),
        )),
        status_col: v
            .headers
            .iter()
            .position(|h| *h == "Note")
            .map_or(-1, |i| i as i32),
        headers: strings(v.headers.iter().map(|h| h.to_string()).collect()),
        rows: ModelRc::new(VecModel::from(
            v.rows
                .iter()
                .zip(&v.lock_bounce)
                .map(|(r, &bounce)| CompareRow {
                    cells: strings(r.clone()),
                    status: if bounce { 3 } else { 0 },
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )),
    });
    ui.set_migrations_title(format!("Migrations — {}", v.subject).into());
    ui.set_migrations_summary(v.summary.clone().into());
    let mut context = v.corridor_scope.as_ref().map_or_else(
        || s.analysis_context(false),
        |(scope, range)| {
            let Some((lo, hi)) = range else {
                return scope.clone();
            };
            let scale = s.doc.as_ref().map_or("ns", |d| d.time_scale.as_str());
            format!("{scope} · Window {}", format_time(hi - lo, scale))
        },
    );
    if v.hidden > 0 {
        context.push_str(&format!(
            " · first {} listed, {} more not shown",
            v.rows.len(),
            v.hidden
        ));
    }
    ui.set_migrations_context(context.into());
    ui.set_migrations_open(true);
}

/// Pushes `State::heatmap` to the dialog (closes it when there is none).
fn show_heatmap(ui: &MainWindow, s: &State) {
    use crate::view_models::heatmap::TOP_CHOICES;
    use btf_analysis::migration::core_short_name;
    use btf_core::format::time::format_time;
    let (Some(v), Some(doc)) = (&s.heatmap, &s.doc) else {
        ui.set_heatmap_open(false);
        return;
    };
    let trace = &doc.trace;
    let ints = |v: Vec<i32>| ModelRc::new(VecModel::from(v));
    let strings = |v: Vec<String>| {
        ModelRc::new(VecModel::from(
            v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
        ))
    };
    let scale = trace.meta.time_scale();
    let task_rows = v.task_rows(trace);
    let task_index = v
        .selected_task
        .as_ref()
        .and_then(|selected| task_rows.iter().position(|(task, _)| task == selected))
        .map_or(0, |i| i as i32 + 1);
    let bools = |v: Vec<bool>| ModelRc::new(VecModel::from(v));
    ui.set_heatmap_rows(ModelRc::new(VecModel::from(
        v.rows()
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let task_detail = v.task_detail(&v.map.rows[i], trace);
                HeatmapRow {
                    label: r.label.into(),
                    total: r.total as i32,
                    levels: ints(r.cells.iter().map(|c| c.1 as i32).collect()),
                    counts: ints(r.cells.iter().map(|c| c.0 as i32).collect()),
                    hatched: bools(r.hatched),
                    metrics: strings(v.metrics_row(&v.map.rows[i], scale)),
                    task_detail: task_detail.into(),
                }
            })
            .collect::<Vec<_>>(),
    )));
    let maximum = v.grid.iter().flatten().copied().max().unwrap_or(0);
    ui.set_corridor_matrix_rows(ModelRc::new(VecModel::from(
        v.cores
            .iter()
            .zip(&v.grid)
            .map(|(core, counts)| HeatmapRow {
                label: core_short_name(core).into(),
                counts: ints(counts.iter().map(|&n| n as i32).collect()),
                levels: ints(
                    counts
                        .iter()
                        .map(|&n| crate::view_models::heatmap::level(n, maximum) as i32)
                        .collect(),
                ),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_heatmap_columns(strings(v.columns()));
    let (lo, hi) = (v.map.t_min - trace.time_min, v.map.t_max - trace.time_min);
    ui.set_heatmap_axis(strings(vec![
        format!("+{}", format_time(lo, scale)),
        format!("+{}", format_time(lo + (hi - lo) / 2, scale)),
        format!("+{}", format_time(hi, scale)),
    ]));
    ui.set_heatmap_top_index(
        TOP_CHOICES
            .iter()
            .position(|&n| n == v.top)
            .unwrap_or(TOP_CHOICES.len() - 1) as i32,
    );
    ui.set_heatmap_has_bounces(v.has_bounces);
    ui.set_heatmap_bounce(v.bounce_only);
    let (row, col) = v.selected.map_or((-1, -1), |(r, c)| (r as i32, c as i32));
    ui.set_heatmap_sel_row(row);
    ui.set_heatmap_sel_col(col);
    let has_events = !v.selected_events(trace).is_empty();
    ui.set_heatmap_can_focus(has_events);
    ui.set_corridor_has_events(has_events);
    ui.set_heatmap_source(
        v.selection()
            .map_or_else(SharedString::new, |(from, _, _)| from.into()),
    );
    ui.set_heatmap_context(
        format!(
            "Scope {} · +{} to +{} · trace unit {}",
            v.scope_label,
            format_time(lo, scale),
            format_time(hi, scale),
            scale
        )
        .into(),
    );
    ui.set_heatmap_detail(v.detail(trace).into());
    ui.set_corridor_scope_index(v.scope_mode as i32);
    ui.set_corridor_cursor_available(s.cursor_range().is_some());
    ui.set_corridor_query(v.query.as_str().into());
    ui.set_corridor_direction(v.direction as i32);
    let headers = crate::view_models::heatmap::HEADERS
        .into_iter()
        .enumerate()
        .map(|(i, header)| {
            if i == v.sort {
                format!("{header} {}", if v.descending { "↓" } else { "↑" })
            } else {
                header.into()
            }
        })
        .collect();
    ui.set_corridor_headers(strings(headers));
    ui.set_corridor_task_index(task_index);
    ui.set_corridor_tasks(strings(
        std::iter::once("All tasks on selection".into())
            .chain(task_rows.iter().map(|(task, count)| {
                format!(
                    "{} ({count})",
                    crate::view_models::migrations::task_name(trace, task)
                )
            }))
            .collect(),
    ));
    ui.set_corridor_info(v.path_info(trace).into());
    ui.set_corridor_overview(v.overview(trace).into());
    ui.set_corridor_timeline_filtered(!s.corridor_timeline_filter.is_empty());
    let path_filter = v
        .path_filter
        .as_ref()
        .map_or("all paths".into(), |(f, t)| format!("{f} → {t}"));
    let direction = if v.direction == 0 {
        String::new()
    } else {
        v.direction_pair.as_ref().map_or(
            " · select a path to apply direction".into(),
            |(from, to)| {
                if v.direction == 1 {
                    format!(" · egress {from}")
                } else {
                    format!(" · ingress {to}")
                }
            },
        )
    };
    let query = if v.query.trim().is_empty() {
        String::new()
    } else {
        format!(" · task {}", v.query)
    };
    ui.set_corridor_filter_status(
        format!(
            "Inspector {path_filter}{direction}{query}{} · Timeline {}",
            if v.bounce_only {
                " · lock bounces"
            } else {
                ""
            },
            if s.corridor_timeline_filter.is_empty() {
                "all tasks".into()
            } else {
                format!("{} filtered tasks", s.corridor_timeline_filter.len())
            }
        )
        .into(),
    );

    let points: Vec<_> = (0..v.cores.len())
        .map(|i| {
            let angle = std::f64::consts::TAU * i as f64 / v.cores.len() as f64
                - std::f64::consts::FRAC_PI_2;
            (50.0 + 40.0 * angle.cos(), 50.0 + 40.0 * angle.sin())
        })
        .collect();
    ui.set_corridor_nodes(ModelRc::new(VecModel::from(
        v.cores
            .iter()
            .zip(&points)
            .map(|(core, &(x, y))| CorridorNode {
                label: core_short_name(core).into(),
                x: (x / 100.0) as f32,
                y: (y / 100.0) as f32,
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_corridor_edges(ModelRc::new(VecModel::from(
        v.map
            .rows
            .iter()
            .take(v.shown_paths())
            .enumerate()
            .filter_map(|(i, row)| {
                let from = v.cores.iter().position(|core| **core == *row.from)?;
                let to = v.cores.iter().position(|core| **core == *row.to)?;
                let ((x0, y0), (x1, y1)) = (points[from], points[to]);
                let (cx, cy) = (50.0 + (y1 - y0) * 0.18, 50.0 - (x1 - x0) * 0.18);
                let (x, y) = (
                    0.25 * x0 + 0.5 * cx + 0.25 * x1,
                    0.25 * y0 + 0.5 * cy + 0.25 * y1,
                );
                Some(CorridorEdge {
                    commands: format!("M {x0:.3} {y0:.3} Q {cx:.3} {cy:.3} {x1:.3} {y1:.3}").into(),
                    x: (x / 100.0) as f32,
                    y: (y / 100.0) as f32,
                    weight: row.total as f32 / maximum.max(1) as f32,
                    row: i as i32,
                })
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_heatmap_open(true);
}

/// Pushes the AI Assistant page: header chips, the intent landing and
/// template chips (unavailable ones say why), the conversation and status.
fn refresh_assistant(ui: &MainWindow, s: &State) {
    use crate::ai::AiStatus;
    use btf_ai::templates::{self, Template, INTENT_GROUPS, MENU_GROUPS};
    let open_traces = TABS.with(|t| t.try_borrow().map_or(1, |t| t.len()));
    let (chips, recent) = SETTINGS.with(|cell| {
        let c = &cell.borrow().0;
        (
            crate::ai::chips(c, &crate::ai::provider(c)),
            c.ai_recent_templates.clone(),
        )
    });
    ui.set_assistant_provider(chips.provider.into());
    ui.set_assistant_local(chips.local);
    ui.set_assistant_privacy(chips.privacy.into());
    ui.set_assistant_privacy_note(chips.privacy_note.into());
    ui.set_assistant_has_trace(s.doc.is_some());
    ui.set_assistant_busy(s.assistant.pending());
    let context: Vec<SharedString> = match &s.doc {
        Some(doc) => vec![
            format!("Trace: {}", doc.name).into(),
            s.analysis_context(false).into(),
        ],
        None => Vec::new(),
    };
    ui.set_assistant_context(ModelRc::new(VecModel::from(context)));
    let chip = |t: &Template| {
        let ok = crate::ai::template_available(s, open_traces, t);
        TemplateChip {
            id: t.id.into(),
            label: t.label.into(),
            enabled: ok,
            tip: if ok || s.doc.is_none() {
                ""
            } else {
                t.needs.reason()
            }
            .into(),
        }
    };
    let groups = |groups: &[(&str, &[&str])]| -> ModelRc<TemplateGroup> {
        ModelRc::new(VecModel::from(
            groups
                .iter()
                .map(|(title, ids)| TemplateGroup {
                    title: (*title).into(),
                    chips: ModelRc::new(VecModel::from(
                        ids.iter()
                            .filter_map(|id| templates::template(id))
                            .map(chip)
                            .collect::<Vec<_>>(),
                    )),
                })
                .collect::<Vec<_>>(),
        ))
    };
    ui.set_assistant_intents(groups(INTENT_GROUPS));
    ui.set_assistant_menu(groups(MENU_GROUPS));
    let row = templates::visible(&recent, |t| {
        crate::ai::template_available(s, open_traces, t)
    });
    ui.set_assistant_row(ModelRc::new(VecModel::from(
        row.into_iter().map(chip).collect::<Vec<_>>(),
    )));
    let single_core = s
        .doc
        .as_ref()
        .is_some_and(|d| d.trace.core_names.len() <= 1);
    ui.set_assistant_prereq(
        if single_core {
            templates::Needs::MultiCore.reason()
        } else {
            ""
        }
        .into(),
    );
    ui.set_assistant_status(s.assistant.status().into());
    ui.set_assistant_usage(
        if s.assistant.tokens > 0 {
            format!("{} tokens", group_thousands(s.assistant.tokens))
        } else {
            String::new()
        }
        .into(),
    );
    let strings = |v: Vec<String>| {
        ModelRc::new(VecModel::from(
            v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
        ))
    };
    ui.set_assistant_turns(ModelRc::new(VecModel::from(
        s.assistant
            .turns
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let (state, answer) = match &t.status {
                    AiStatus::Pending => (0, String::new()),
                    AiStatus::Answered(a) => (1, crate::ai::display_answer(a)),
                    AiStatus::Failed(e) => (2, e.clone()),
                    AiStatus::Stopped => (3, String::new()),
                };
                let (links, steps) = match &t.status {
                    AiStatus::Answered(a) => (
                        s.assistant_links(i)
                            .into_iter()
                            .map(|l| s.link_label(l))
                            .collect(),
                        crate::ai::next_steps(a),
                    ),
                    _ => (Vec::new(), Vec::new()),
                };
                let mut meta = format!("AI · unverified · {}", t.model);
                if let Some(d) = t.elapsed {
                    meta.push_str(&format!(" · {:.1} s", d.as_secs_f64()));
                }
                if t.tokens > 0 {
                    meta.push_str(&format!(" · {} tokens", group_thousands(t.tokens)));
                }
                ChatTurnRow {
                    question: t.question.as_str().into(),
                    answer: answer.into(),
                    state,
                    kept: t.kept.is_some(),
                    links: strings(links),
                    steps: strings(steps),
                    meta: meta.into(),
                }
            })
            .collect::<Vec<_>>(),
    )));
}

/// `n` with thousands separators (1,234,567).
fn group_thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        out.insert(0, '-');
    }
    out
}

fn show_comparison(ui: &MainWindow, c: Option<&btf_analysis::compare::TraceComparison>) {
    use crate::view_models::compare as vm;
    use btf_analysis::compare::Status;
    let table = |t: vm::Table| {
        let strings = |v: Vec<String>| {
            ModelRc::new(VecModel::from(
                v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
            ))
        };
        CompareTable {
            numeric: ModelRc::new(VecModel::from(
                t.headers
                    .iter()
                    .map(|h| {
                        !matches!(
                            *h,
                            "Metric"
                                | "Task"
                                | "Victim"
                                | "Match"
                                | "Status"
                                | "Core"
                                | "Core path"
                        )
                    })
                    .collect::<Vec<_>>(),
            )),
            status_col: t
                .headers
                .iter()
                .position(|h| *h == "Status")
                .map_or(-1, |i| i as i32),
            headers: strings(t.headers.iter().map(|h| h.to_string()).collect()),
            bars: t.rows.iter().any(|r| r.bars.is_some()),
            rows: ModelRc::new(VecModel::from(
                t.rows
                    .into_iter()
                    .map(|r| {
                        let (bar_a, bar_b) = r.bars.unwrap_or((0.0, 0.0));
                        CompareRow {
                            cells: strings(r.cells),
                            status: match r.status {
                                Status::Unchanged => 0,
                                Status::Regressed => 1,
                                Status::Improved => 2,
                                Status::Changed => 3,
                            },
                            bar_a: bar_a as f32,
                            bar_b: bar_b as f32,
                        }
                    })
                    .collect::<Vec<_>>(),
            )),
        }
    };
    ui.set_compare_busy(false);
    ui.set_compare_has_result(c.is_some());
    let Some(c) = c else {
        ui.set_compare_verdict(SharedString::new());
        ui.set_compare_regressions(0);
        ui.set_compare_improvements(0);
        ui.set_compare_warnings(ModelRc::default());
        ui.set_compare_pages(ModelRc::default());
        ui.set_compare_tables(ModelRc::default());
        return;
    };
    ui.set_compare_verdict(vm::verdict_line(c).into());
    ui.set_compare_regressions(c.regressions().count() as i32);
    ui.set_compare_improvements(c.improvements().count() as i32);
    ui.set_compare_warnings(ModelRc::new(VecModel::from(
        c.warnings
            .iter()
            .map(|w| SharedString::from(w.0.as_str()))
            .collect::<Vec<_>>(),
    )));
    let pages = vm::pages(c);
    let mut entries = Vec::with_capacity(pages.len());
    let mut tables = Vec::with_capacity(pages.len());
    for (i, p) in pages.into_iter().enumerate() {
        entries.push(ComparePage {
            group: p.group.into(),
            title: p.title.into(),
            count: if p.title == "Summary" || p.title == "Sync" {
                -1
            } else {
                p.table.rows.len() as i32
            },
            first_in_group: i == 0
                || entries
                    .last()
                    .is_some_and(|e: &ComparePage| e.group != p.group),
        });
        tables.push(table(p.table));
    }
    ui.set_compare_pages(ModelRc::new(VecModel::from(entries)));
    ui.set_compare_tables(ModelRc::new(VecModel::from(tables)));
}

/// Runs `work` on a worker thread, then `done` with its result on the UI
/// thread (for saves and exports that would otherwise stall the UI).
fn in_background<T: Send + 'static>(
    ui: &MainWindow,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&MainWindow, T) + Send + 'static,
) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = work();
        let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, result));
    });
}

/// Opens a `.btfw`: the embedded (or referenced) trace, then its view state
/// and investigation. A workspace from a newer BTFViewer is opened but
/// flagged, and a changed or missing trace is reported instead of ignored.
fn open_workspace_file(ui: &MainWindow, st: &Rc<RefCell<State>>, path: &std::path::Path) {
    use btf_report::workspace::{open_workspace, trace_status};
    let ws = match open_workspace(path) {
        Ok(w) => w,
        Err(e) => {
            report_failure(ui, format!("Could not open workspace: {e}").into());
            return;
        }
    };
    let name = ws
        .manifest
        .get("trace")
        .and_then(|t| t.get("name"))
        .and_then(JsonValue::as_str)
        .filter(|n| !n.is_empty())
        .unwrap_or("workspace trace")
        .to_string();
    // The trace: embedded bytes, else the referenced file if it still exists.
    let (bytes, trace_path) = match ws.trace_bytes {
        Some(b) => (b, None),
        None => match std::fs::read(&ws.trace_ref) {
            Ok(b) => (b, Some(PathBuf::from(&ws.trace_ref))),
            Err(_) => {
                ui.set_error_text(
                    format!(
                        "This workspace references {} which cannot be read; open the trace first, then load the session/investigation from the workspace.",
                        ws.trace_ref
                    )
                    .into(),
                );
                return;
            }
        },
    };
    // Is this the trace the analysis was saved against?
    let current = btf_core::format::sha256::sha256_hex(&bytes);
    let status = trace_status(&ws.manifest, &current, Some(bytes.len() as u64));
    let mut notes: Vec<String> = ws.warnings.clone();
    if ws.read_only {
        notes.push("newer workspace format: opened read-only".into());
    }
    if status.matches == Some(false) {
        notes.push(format!(
            "trace differs from the saved one ({})",
            status.reason
        ));
    }
    if !notes.is_empty() {
        ui.set_error_text(notes.join(" · ").into());
    }
    let load = WorkspaceLoad {
        bytes,
        name,
        path: trace_path,
        view: ws.view_state,
        investigation: ws.investigation,
    };
    let _ = st; // state is updated by the `loaded` callback
    start_load_from(ui, LoadFrom::Workspace(Box::new(load)));
}

/// Opens the palette on an empty query (recent commands first).
fn open_palette(ui: &MainWindow) {
    ui.set_palette_open(true);
    ui.set_palette_selected(0);
    refresh_palette(ui, "");
}

fn refresh_palette(ui: &MainWindow, query: &str) {
    let recent = SETTINGS.with(|c| c.borrow().0.recent_commands.clone());
    let found = palette::search(query, &recent);
    ui.set_palette_items(ModelRc::new(VecModel::from(
        found
            .iter()
            .map(|e| PaletteItem {
                title: e.title.into(),
                shortcut: e.shortcut.into(),
            })
            .collect::<Vec<_>>(),
    )));
    PALETTE.with(|p| *p.borrow_mut() = found);
}

/// Runs a palette command through the toolbar's callbacks or the keyboard
/// handler, so each action has exactly one implementation.
fn run_command(ui: &MainWindow, cmd: Cmd) {
    use slint::platform::Key;
    let key = |text: &str, shift: bool, ctrl: bool| ui.invoke_key(text.into(), shift, ctrl);
    let special = |k: Key| char::from(k).to_string();
    match cmd {
        Cmd::OpenTrace => ui.invoke_open_file(),
        Cmd::SaveSession => ui.invoke_save_session(),
        Cmd::LoadSession => ui.invoke_load_session(),
        Cmd::SaveWorkspace => ui.invoke_save_workspace(),
        Cmd::OpenWorkspace => ui.invoke_open_workspace(),
        Cmd::CloseTab => key("w", false, true),
        Cmd::NextTraceTab => key(&special(Key::Tab), false, true),
        Cmd::PreviousTraceTab => key(&special(Key::Tab), true, true),
        Cmd::FitTrace => ui.invoke_fit(),
        Cmd::ZoomOneToOne => ui.invoke_zoom_1to1(),
        Cmd::ToggleIncidentOverlay => ui.invoke_toggle_incident_overlay(),
        Cmd::PlotTask => ui.invoke_plot_task(),
        Cmd::PlotTicks => ui.invoke_plot_ticks(),
        Cmd::FitCursors => key("r", false, true),
        Cmd::ZoomIn => ui.invoke_zoom(0.5),
        Cmd::ZoomOut => ui.invoke_zoom(2.0),
        Cmd::JumpToStart => key(&special(Key::Home), false, true),
        Cmd::JumpToEnd => key(&special(Key::End), false, true),
        Cmd::LayoutHorizontal => ui.invoke_orientation_changed(false),
        Cmd::LayoutVertical => ui.invoke_orientation_changed(true),
        Cmd::OpenSettings => ui.invoke_open_settings(),
        Cmd::FocusPanel => ui.invoke_focus_panel(),
        Cmd::TraceCompare => ui.invoke_open_compare(),
        Cmd::MigrationHeatmap => ui.invoke_open_heatmap(),
        Cmd::AiAssistant => ui.invoke_open_assistant(),
        Cmd::ToggleCoreView => {
            let core = !ui.get_core_view();
            ui.set_core_view(core);
            ui.invoke_view_changed(core);
        }
        Cmd::ToggleFindings => ui.invoke_dock_tab_selected(0),
        Cmd::ToggleStatistics => ui.invoke_stats_toggled(),
        Cmd::ToggleInvestigation => ui.invoke_dock_tab_selected(2),
        Cmd::ToggleMarks => ui.invoke_dock_tab_selected(3),
        Cmd::InvestigateFindings => ui.invoke_findings_investigate_all(),
        Cmd::ScopeAnalysisToCursors => ui.invoke_analysis_scope(true),
        Cmd::ScopeAnalysisToWhole => ui.invoke_analysis_scope(false),
        Cmd::AddWindowEvidence => ui.invoke_inv_add_window(),
        Cmd::ToggleStiRows => key("i", false, false),
        Cmd::ToggleTheme => key("d", false, false),
        Cmd::FocusFind => ui.invoke_focus_find(),
        Cmd::FindNext => ui.invoke_find_step(true),
        Cmd::FindPrevious => ui.invoke_find_step(false),
        Cmd::NextTask => key(&special(Key::Tab), false, false),
        Cmd::PreviousTask => key(&special(Key::Backtab), false, false),
        Cmd::ClearHighlight => key("\u{1b}", false, false),
        Cmd::AddCursor => key("c", false, false),
        Cmd::ClearCursors => key("c", true, false),
        Cmd::AddBookmark => key("b", false, false),
        Cmd::AddAnnotation => key("a", false, false),
        Cmd::ClearBookmarks => key("b", true, false),
        Cmd::ClearAnnotations => key("a", true, false),
        Cmd::Undo => key("z", false, true),
        Cmd::Redo => key("y", false, true),
    }
}

fn button_of(code: i32) -> Button {
    match code {
        0 => Button::Left,
        1 => Button::Middle,
        _ => Button::Other,
    }
}

/// Dev/CI hook: with `BTFVIEWER_SNAPSHOT=<file.png>` set, capture this
/// window (only its own pixels, via Slint's `take_snapshot`) shortly after
/// a trace loads, write it as PNG, and quit. `BTFVIEWER_SNAPSHOT_HOVER=x,y`
/// (logical px in the canvas) simulates a hover first; `..._CORE=1`
/// switches to Core View; `..._EXPAND=1` expands every tag channel;
/// `..._SCROLL=px` scrolls the rows down by that many logical px;
/// `..._CLICK=x,y[,double]` clicks (or double-clicks) there through the
/// same press/release path as the mouse; `..._KEYS=b,a` then presses those
/// keys (after the hover); `..._FIND=query[,mode]` runs Find and steps to
/// the first hit; `..._STATS_QUERY=text` types into Find section;
/// `..._STATS=section[,row[,col]]` opens the Statistics panel;
/// `..._PALETTE=query` opens the command palette on that query;
/// `..._COMMAND=id,id` runs palette commands by id;
/// `..._DOCK=findings|stats|investigation|marks|find` and
/// `..._INVESTIGATE=all|N` drive the analysis dock;
/// `..._AI=finding:N|investigation` runs an AI action (when enabled).
fn schedule_self_snapshot(ui: &MainWindow) {
    let Ok(path) = std::env::var("BTFVIEWER_SNAPSHOT") else {
        return;
    };
    if std::env::var("BTFVIEWER_SNAPSHOT_CORE").is_ok() {
        ui.set_core_view(true);
        ui.invoke_view_changed(true);
    }
    let hover: Option<(f32, f32)> = std::env::var("BTFVIEWER_SNAPSHOT_HOVER")
        .ok()
        .and_then(|v| {
            v.split_once(',')
                .map(|(a, b)| (a.trim().parse(), b.trim().parse()))
        })
        .and_then(|(a, b)| Some((a.ok()?, b.ok()?)));
    // Simulate input once layout has settled, then capture a later frame.
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(400), move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(px) = std::env::var("BTFVIEWER_SNAPSHOT_SCROLL")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
        {
            ui.invoke_wheel(0.0, 0.0, 0.0, -px, false, false);
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_CLICK") {
            let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
            if let [x, y, rest @ ..] = parts.as_slice() {
                if let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) {
                    ui.invoke_press(x, y, 0, false);
                    ui.invoke_release(x, y, 0, false);
                    if rest.first() == Some(&"double") {
                        ui.invoke_press(x, y, 0, false);
                        ui.invoke_double_click(x, y);
                        ui.invoke_release(x, y, 0, false);
                    }
                }
            }
        }
        if let Some((x, y)) = hover {
            // Two cursors on the ruler, then hover the point.
            ui.invoke_ruler_click(x, false);
            ui.invoke_ruler_click(x + 120.0, false);
            ui.invoke_pointer_move(x, y, false);
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_INVESTIGATE") {
            // `all` = investigate every finding; a number = that finding.
            ui.invoke_dock_tab_selected(0);
            match spec.trim().parse::<i32>() {
                Ok(i) => ui.invoke_finding_investigate(i),
                Err(_) => ui.invoke_findings_investigate_all(),
            }
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_AI") {
            // `finding:N`, `template:ID`, `ask:QUESTION` or `investigation`.
            match spec.trim().split_once(':') {
                Some(("finding", n)) => ui.invoke_finding_ask_ai(n.parse().unwrap_or(0)),
                Some(("template", id)) => ui.invoke_assistant_template(id.into()),
                Some(("ask", q)) => ui.invoke_assistant_send(q.into()),
                _ => ui.invoke_inv_ask_ai(),
            }
        }
        if let Ok(tab) = std::env::var("BTFVIEWER_SNAPSHOT_DOCK") {
            ui.invoke_dock_tab_selected(match tab.trim() {
                "statistics" | "stats" => 1,
                "investigation" => 2,
                "marks" => 3,
                "find" => 4,
                "ai" => 5,
                _ => 0,
            });
        }
        if let Ok(ids) = std::env::var("BTFVIEWER_SNAPSHOT_COMMAND") {
            // Palette commands by id (`view.core,panel.stats`), run through
            // the same dispatcher the palette uses.
            for id in ids.split(',') {
                if let Some(e) = palette::ENTRIES.iter().find(|e| e.id == id.trim()) {
                    run_command(&ui, e.cmd);
                }
            }
        }
        if let Ok(query) = std::env::var("BTFVIEWER_SNAPSHOT_PALETTE") {
            open_palette(&ui);
            refresh_palette(&ui, &query);
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_STATS") {
            // `section[,row[,col]]`: open the Statistics panel with that
            // section pinned open at the top, and click that row (or that
            // row's percentile cell).
            let mut it = spec.split(',').map(|v| v.trim().parse::<i32>().ok());
            ui.invoke_stats_toggled();
            if let Some(Some(section)) = it.next() {
                if section > 0 {
                    ui.invoke_stats_card_pinned(section);
                }
                ui.invoke_stats_section_selected(section);
            }
            if let Some(Some(row)) = it.next() {
                match it.next() {
                    Some(Some(col)) => ui.invoke_stats_cell_clicked(row, col),
                    _ => ui.invoke_stats_row_clicked(row),
                }
            }
        }
        if let Ok(query) = std::env::var("BTFVIEWER_SNAPSHOT_STATS_QUERY") {
            ui.invoke_stats_query(query.into());
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_FIND") {
            let (query, mode) = spec.split_once(',').unwrap_or((spec.as_str(), "Contains"));
            ui.invoke_focus_find();
            ui.invoke_find_changed(query.into(), mode.into());
            ui.invoke_find_step(true);
        }
        if let Ok(keys) = std::env::var("BTFVIEWER_SNAPSHOT_KEYS") {
            // `ctrl+<key>` holds Ctrl; `tab` is the Tab key.
            for k in keys.split(',').filter(|k| !k.is_empty()) {
                let (ctrl, k) = k.strip_prefix("ctrl+").map_or((false, k), |k| (true, k));
                let k = if k == "tab" {
                    char::from(slint::platform::Key::Tab).to_string()
                } else {
                    k.to_string()
                };
                ui.invoke_key(k.into(), false, ctrl);
            }
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_TAP") {
            // Real clicks at logical window positions: `x,y[,right][;…]`.
            use slint::platform::{PointerEventButton, WindowEvent};
            for point in spec.split(';') {
                let xy: Vec<f32> = point
                    .split(',')
                    .filter_map(|v| v.trim().parse().ok())
                    .collect();
                let [x, y] = xy[..] else { continue };
                let button = if point.ends_with(",right") {
                    PointerEventButton::Right
                } else {
                    PointerEventButton::Left
                };
                let position = slint::LogicalPosition::new(x, y);
                let window = ui.window();
                window.dispatch_event(WindowEvent::PointerMoved { position });
                window.dispatch_event(WindowEvent::PointerPressed { position, button });
                window.dispatch_event(WindowEvent::PointerReleased { position, button });
            }
        }
        if let Ok(keys) = std::env::var("BTFVIEWER_SNAPSHOT_PRESS") {
            // Real key presses, routed to whatever has keyboard focus.
            use slint::platform::{Key, WindowEvent};
            for k in keys.split(',').filter(|k| !k.is_empty()) {
                let key = match k {
                    "f6" => Key::F6,
                    "up" => Key::UpArrow,
                    "down" => Key::DownArrow,
                    "left" => Key::LeftArrow,
                    "right" => Key::RightArrow,
                    "home" => Key::Home,
                    "end" => Key::End,
                    "enter" => Key::Return,
                    "esc" => Key::Escape,
                    "delete" => Key::Delete,
                    "tab" => Key::Tab,
                    _ => {
                        eprintln!("BTFVIEWER_SNAPSHOT_PRESS: unknown key {k:?}");
                        continue;
                    }
                };
                let text: SharedString = char::from(key).into();
                let window = ui.window();
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            }
        }
        if let Ok(spec) = std::env::var("BTFVIEWER_SNAPSHOT_PLOT") {
            // `ticks`; `row:N[:TAB]` double-clicks row N of the `_STATS`
            // section (then picks tab TAB); or a metric tab index for the
            // highlighted task.
            if let Some(rest) = spec.trim().strip_prefix("row:") {
                let mut it = rest.split(':').map(|v| v.parse::<i32>().unwrap_or(0));
                ui.invoke_stats_row_plot(it.next().unwrap_or(0));
                if let Some(tab) = it.next() {
                    ui.invoke_plot_metric_selected(tab);
                }
            } else {
                match spec.trim().parse::<i32>() {
                    Ok(metric) => {
                        ui.invoke_plot_task();
                        ui.invoke_plot_metric_selected(metric);
                    }
                    Err(_) => ui.invoke_plot_ticks(),
                }
            }
        }
        let weak = ui.as_weak();
        // An AI action waits for its answer (or failure) to arrive.
        let settle = if std::env::var_os("BTFVIEWER_SNAPSHOT_AI").is_some() {
            3000
        } else {
            300
        };
        let take = move |ui: MainWindow| {
            match ui.window().take_snapshot() {
                Ok(img) => {
                    let png =
                        btf_report::png::encode_rgba(img.width(), img.height(), img.as_bytes());
                    if let Err(err) = std::fs::write(&path, png) {
                        eprintln!("btfviewer: snapshot write failed: {err}");
                    }
                }
                Err(err) => eprintln!("btfviewer: take_snapshot failed: {err}"),
            }
            let _ = slint::quit_event_loop();
        };
        slint::Timer::single_shot(Duration::from_millis(settle), move || {
            let Some(ui) = weak.upgrade() else { return };
            // `TURN,LINK`: follow an answer's evidence link once it arrived.
            let link = std::env::var("BTFVIEWER_SNAPSHOT_AI_LINK")
                .ok()
                .and_then(|v| {
                    let (i, k) = v.split_once(',')?;
                    Some((i.trim().parse().ok()?, k.trim().parse().ok()?))
                });
            match link {
                Some((i, k)) => {
                    ui.invoke_assistant_link(i, k);
                    let weak = ui.as_weak();
                    slint::Timer::single_shot(Duration::from_millis(300), move || {
                        if let Some(ui) = weak.upgrade() {
                            take(ui);
                        }
                    });
                }
                None => take(ui),
            }
        });
    });
}

/// An I/O failure (open/save/export): shown in the status bar and in a
/// modal error dialog (V1 `QMessageBox.critical`).
fn report_failure(ui: &MainWindow, message: SharedString) {
    ui.set_error_text(message.clone());
    ui.set_error_dialog_text(message);
}

/// What a file dropped on the window opens as.
#[derive(Debug, PartialEq, Eq)]
enum DropKind {
    Workspace,
    Trace,
}

fn drop_kind(path: &std::path::Path) -> DropKind {
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("btfw") => DropKind::Workspace,
        _ => DropKind::Trace,
    }
}

/// Handles native window events. A multi-file drop opens the first file,
/// interpreting `.btfw` as a workspace and other files as traces.
fn wire_native_window(ui: &MainWindow, state: &Rc<RefCell<State>>) {
    use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
    let weak = ui.as_weak();
    let st = state.clone();
    let mut taken = false;
    #[cfg(target_os = "windows")]
    let mut taskbar_icon = ui.get_app_icon().to_rgba8().and_then(|pixels| {
        slint::winit_030::winit::window::Icon::from_rgba(
            pixels.as_bytes().to_vec(),
            pixels.width(),
            pixels.height(),
        )
        .ok()
    });
    ui.window().on_winit_window_event(move |_window, event| {
        #[cfg(target_os = "windows")]
        if taskbar_icon.is_some() {
            use slint::winit_030::winit::platform::windows::WindowExtWindows;
            _window.with_winit_window(|window| window.set_taskbar_icon(taskbar_icon.take()));
        }
        match event {
            WindowEvent::HoveredFile(_) => {
                if let Some(ui) = weak.upgrade() {
                    ui.set_drop_hover(true);
                }
            }
            WindowEvent::HoveredFileCancelled => {
                taken = false;
                if let Some(ui) = weak.upgrade() {
                    ui.set_drop_hover(false);
                }
            }
            WindowEvent::DroppedFile(path) => {
                let Some(ui) = weak.upgrade() else {
                    return EventResult::Propagate;
                };
                ui.set_drop_hover(false);
                // winit sends one event per file; open the first only.
                if !taken {
                    taken = true;
                    let (path, ui2, st2) = (path.clone(), ui.as_weak(), st.clone());
                    // Reset after this drop's batch of events is delivered.
                    slint::Timer::single_shot(Duration::from_millis(50), move || {
                        let Some(ui) = ui2.upgrade() else { return };
                        match drop_kind(&path) {
                            DropKind::Workspace => open_workspace_file(&ui, &st2, &path),
                            DropKind::Trace => start_load(&ui, &st2, path),
                        }
                    });
                } else {
                    ui.set_hover_text("Opened the first dropped file only.".into());
                }
            }
            _ => taken = false,
        }
        EventResult::Propagate
    });
}

/// Loads `path` on a worker thread into a new tab; the UI shows a loading
/// overlay. A load requested while another runs waits its turn.
fn start_load(ui: &MainWindow, _state: &Rc<RefCell<State>>, path: PathBuf) {
    start_load_from(ui, LoadFrom::Path(path));
}

/// Starts the next queued load, if any. True when one started.
fn start_next_load(ui: &MainWindow) -> bool {
    match LOAD_QUEUE.with(|q| q.borrow_mut().pop_front()) {
        Some(from) => {
            start_load_from(ui, from);
            true
        }
        None => false,
    }
}

fn start_load_from(ui: &MainWindow, from: LoadFrom) {
    if ui.get_loading() {
        LOAD_QUEUE.with(|q| q.borrow_mut().push_back(from));
        return;
    }
    let name = match &from {
        LoadFrom::Path(path) => path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        LoadFrom::Workspace(w) => w.name.clone(),
    };
    ui.set_loading(true);
    ui.set_loading_progress(0.0);
    ui.set_loading_text(format!("Loading {name}…").into());
    ui.set_error_text(SharedString::new());
    let progress = Arc::new(LoadProgress::default());
    watch_load_progress(ui, progress.clone(), name.clone());
    // The worker never touches `State`; the index comes back via `loaded`.
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let started = Instant::now();
        let message = load_worker(&from, &progress);
        let elapsed = started.elapsed();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_loading(false);
            match message {
                Ok((time_scale, index, bounds, segments)) => {
                    // Absolute, so Recent works from any working directory.
                    if let LoadFrom::Path(path) = &from {
                        let shown = std::path::absolute(path)
                            .unwrap_or_else(|_| path.clone())
                            .to_string_lossy()
                            .into_owned();
                        update_settings(Some(&ui), |c| c.add_recent(&shown));
                    }
                    match &from {
                        LoadFrom::Path(path) => LOADED_PATH.with(|p| {
                            *p.borrow_mut() =
                                Some(std::path::absolute(path).unwrap_or_else(|_| path.clone()))
                        }),
                        LoadFrom::Workspace(w) => {
                            LOADED_PATH.with(|p| *p.borrow_mut() = w.path.clone());
                            PENDING_RESTORE.with(|r| {
                                *r.borrow_mut() = Some((w.view.clone(), w.investigation.clone()))
                            });
                        }
                    }
                    ui.set_trace_name(name.clone().into());
                    LOADED.with(|slot| {
                        *slot.borrow_mut() = Some((
                            Arc::new(index),
                            Arc::new(bounds.0),
                            Arc::new(bounds.1),
                            bounds.2,
                        ))
                    });
                    ui.invoke_loaded(
                        name.into(),
                        time_scale.into(),
                        segments as i32,
                        elapsed.as_millis() as i32,
                    );
                }
                Err(LoadFailure::Cancelled) => {
                    ui.set_hover_text(format!("Loading {name} cancelled.").into());
                    if !start_next_load(&ui) {
                        schedule_self_snapshot(&ui);
                    }
                }
                Err(LoadFailure::Error(err)) => {
                    report_failure(&ui, format!("Could not open {name}: {err}").into());
                    if !start_next_load(&ui) {
                        schedule_self_snapshot(&ui);
                    }
                }
            }
        });
    });
}

/// Why a load produced no trace.
enum LoadFailure {
    Cancelled,
    Error(String),
}

/// The running load's progress, shared with its worker: the stage, the
/// overall fraction (per mille) and the cancel request.
#[derive(Default)]
struct LoadProgress {
    stage: AtomicU32,
    permille: AtomicU32,
    cancel: AtomicBool,
}

const LOAD_STAGES: [&str; 4] = ["Reading", "Parsing", "Building", "Indexing"];

impl LoadProgress {
    fn set(&self, stage: u32, fraction: f64) {
        self.stage.store(stage, Ordering::Relaxed);
        self.permille.store(
            (fraction.clamp(0.0, 1.0) * 1000.0) as u32,
            Ordering::Relaxed,
        );
    }

    fn check(&self) -> Result<(), LoadFailure> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(LoadFailure::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// What a load hands to the UI thread: the time scale, the index, the
/// boundaries / navigation / trace, and the segment count.
type Loaded = (
    String,
    TimelineIndex,
    (Boundaries, SegmentNav, Arc<Trace>),
    usize,
);

/// The load itself (worker thread): read, parse, build, index — reporting
/// each stage to `p` and stopping at the next check once it is cancelled.
fn load_worker(from: &LoadFrom, p: &LoadProgress) -> Result<Loaded, LoadFailure> {
    p.set(0, 0.0);
    let progress = |f| {
        p.set(1, 0.1 + 0.6 * f);
        !p.cancel.load(Ordering::Relaxed)
    };
    let parsed = match from {
        LoadFrom::Path(path) => parse_source_cancellable(path, progress),
        LoadFrom::Workspace(w) => {
            load_bytes(w.bytes.clone(), None).map(|text| parse_lines_cancellable(&text, progress))
        }
    }
    .map_err(|e| LoadFailure::Error(e.to_string()))?
    .ok_or(LoadFailure::Cancelled)?;
    p.set(2, 0.7);
    let trace = Trace::from_parsed(parsed);
    p.check()?;
    p.set(3, 0.85);
    let time_scale = trace.meta.time_scale().to_string();
    let index = TimelineIndex::from_trace(&trace);
    let bounds = Boundaries::from_rows(&index.task_rows);
    let nav = SegmentNav::from_index(&index);
    p.check()?;
    let segments = trace.segments.len();
    Ok((time_scale, index, (bounds, nav, Arc::new(trace)), segments))
}

/// Mirrors the running load's progress into the overlay until it ends, and
/// routes the overlay's Cancel to it.
fn watch_load_progress(ui: &MainWindow, progress: Arc<LoadProgress>, name: String) {
    let cancel = progress.clone();
    ui.on_cancel_load(move || cancel.cancel.store(true, Ordering::Relaxed));
    let weak = ui.as_weak();
    LOAD_TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                if !ui.get_loading() {
                    LOAD_TIMER.with(slint::Timer::stop);
                    return;
                }
                let stage = progress.stage.load(Ordering::Relaxed) as usize;
                let permille = progress.permille.load(Ordering::Relaxed);
                ui.set_loading_progress(permille as f32 / 1000.0);
                ui.set_loading_text(
                    if progress.cancel.load(Ordering::Relaxed) {
                        format!("Cancelling {name}…")
                    } else {
                        format!(
                            "{} {name}… {}%",
                            LOAD_STAGES[stage.min(LOAD_STAGES.len() - 1)],
                            permille / 10
                        )
                    }
                    .into(),
                );
            },
        );
    });
}

/// A finished AI request: its job id, the answer and how long it took.
type AiResult = (u64, Result<crate::ai::Reply, String>, Duration);

thread_local! {
    /// Hands a worker's AI answer to `ai-ready`.
    static AI_READY: RefCell<Option<AiResult>> = const { RefCell::new(None) };
    /// Hands a worker's Statistics to `stats-ready`.
    #[allow(clippy::type_complexity)]
    static STATS_READY: RefCell<Option<(u64, (Vec<btf_analysis::sections::StatsSection>, Vec<String>))>> =
        const { RefCell::new(None) };
    /// A queued frame belongs to the window even if the active trace tab changes.
    static REDRAW_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Polls the running load's progress.
    static LOAD_TIMER: slint::Timer = slint::Timer::default();
    /// Hands a scoped-analysis parse to `analysis-scope-ready`.
    #[allow(clippy::type_complexity)]
    static SCOPED: RefCell<Option<(btf_core::trace::Scope, Result<Arc<Trace>, String>)>> =
        const { RefCell::new(None) };
    /// Loads requested while one is running, in order.
    static LOAD_QUEUE: RefCell<std::collections::VecDeque<LoadFrom>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
    /// Hands the worker's index to the `loaded` callback on the UI thread.
    #[allow(clippy::type_complexity)]
    static LOADED: RefCell<Option<(Arc<TimelineIndex>, Arc<Boundaries>, Arc<SegmentNav>, Arc<Trace>)>> =
        const { RefCell::new(None) };
}

/// Coalesces redraw requests into one render per event-loop turn.
fn request_redraw(ui: &MainWindow, state: &Rc<RefCell<State>>) {
    if REDRAW_PENDING.with(|pending| pending.replace(true)) {
        return;
    }
    let weak = ui.as_weak();
    let st = state.clone();
    slint::Timer::single_shot(Duration::ZERO, move || {
        REDRAW_PENDING.with(|pending| pending.set(false));
        if let Some(ui) = weak.upgrade() {
            redraw(&ui, &mut st.borrow_mut());
        }
    });
}

/// A canvas point (logical px) in `State`'s coordinates: physical px, with
/// x along time — swapped in the vertical layout.
fn canvas_point(s: &State, x: f32, y: f32) -> (f64, f64) {
    let k = s.scale as f64;
    let (x, y) = (x as f64 * k, y as f64 * k);
    if s.vertical {
        (y, x)
    } else {
        (x, y)
    }
}

/// Switches the layout (V1 `_set_orientation`) and persists it.
fn set_vertical(ui: &MainWindow, s: &mut State, vertical: bool) {
    s.vertical = vertical;
    ui.set_vertical(vertical);
    if SETTINGS.with(|c| c.borrow().0.horizontal) == vertical {
        update_settings(Some(ui), |c| c.horizontal = !vertical);
    }
}

/// Refreshes the canvas size (physical px) and scale factor from the UI.
/// Called before every input is interpreted, so input arriving between a
/// resize and the next frame maps with the current geometry.
fn sync_geometry(ui: &MainWindow, s: &mut State) {
    let scale = ui.window().scale_factor();
    let w = (ui.get_canvas_width() * scale).round().max(1.0) as u32;
    let h = (ui.get_canvas_height() * scale).round().max(1.0) as u32;
    let size = if s.vertical { (h, w) } else { (w, h) };
    let time_axis_changed = s.px.0 != size.0 || s.scale != scale;
    s.px = size;
    s.scale = scale;
    s.cpu_load_inset = if s.vertical {
        0
    } else {
        (ui.get_cpu_load_inset() * scale).round() as u32
    };
    let row = if s.vertical {
        COLUMN_LOGICAL_PX.max(s.row_logical_px)
    } else {
        s.row_logical_px
    };
    s.vp.row_px = (row * scale).round() as u32;
    if time_axis_changed {
        s.clamp_time_window();
    }
}

/// The frame with x and y swapped, for the vertical layout.
fn transposed(src: &SharedPixelBuffer<Rgba8Pixel>) -> SharedPixelBuffer<Rgba8Pixel> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(h as u32, w as u32);
    let from = src.as_slice();
    let to = out.make_mut_slice();
    for y in 0..h {
        for (x, px) in from[y * w..(y + 1) * w].iter().enumerate() {
            to[x * h + y] = *px;
        }
    }
    out
}

fn redraw(ui: &MainWindow, s: &mut State) {
    if let Some((job, trace)) = s.stats_job() {
        ui.set_stats_busy(true);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = State::compute_stats(&trace);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                STATS_READY.with(|r| *r.borrow_mut() = Some((job, result)));
                ui.invoke_stats_ready();
            });
        });
    }
    sync_geometry(ui, s);
    if ui.get_heatmap_open() {
        let cursor_available = s.cursor_range().is_some();
        if s.refresh_inspector_scope() || ui.get_corridor_cursor_available() != cursor_available {
            show_heatmap(ui, s);
        }
    }
    let (w, h, scale) = (s.px.0, s.px.1, s.scale);
    ui.set_row_height(s.row_logical_px);
    s.clamp_scroll();

    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let started = Instant::now();
    let Some(doc) = s.doc.as_ref() else {
        let bytes = buffer.make_mut_bytes();
        for px in bytes.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[
                s.theme.background[0],
                s.theme.background[1],
                s.theme.background[2],
                255,
            ]);
        }
        ui.set_timeline_image(Image::from_rgba8(buffer));
        ui.set_row_labels(ModelRc::default());
        ui.set_cpu_load_rows(ModelRc::default());
        ui.set_cpu_load_content_height(0.0);
        ui.set_ticks(ModelRc::default());
        ui.set_marks(ModelRc::default());
        ui.set_status_text(SharedString::new());
        return;
    };
    let index = doc.index.clone();
    let rows = s
        .mode
        .rows_expanded(&index, s.show_sti, &s.charts, &s.core_expanded);
    let grid = Overlays::grid_from(index.time_min as f64, &s.vp, w, 90.0 * scale as f64);
    let overlays = s.overlays(&rows, grid);
    let hover_row = overlays.highlight_row;
    let (vp, theme) = (s.vp, s.theme);
    s.stats = s.renderer.render(
        &index,
        &rows,
        &vp,
        &overlays,
        &theme,
        w,
        h,
        buffer.make_mut_bytes(),
    );
    s.frame_ms = started.elapsed().as_secs_f64() * 1000.0;
    let buffer = if s.vertical {
        transposed(&buffer)
    } else {
        buffer
    };
    ui.set_timeline_image(Image::from_rgba8(buffer));

    // Frozen labels for visible rows only.
    let aliases: Vec<(&str, &str)> = index
        .sti_rows
        .iter()
        .zip(&s.tag_alias)
        .filter(|(_, a)| !a.is_empty())
        .map(|(r, a)| (r.label.as_str(), a.as_str()))
        .collect();
    let labels = visible_labels(
        &rows,
        &vp,
        h,
        scale,
        hover_row,
        (s.mode == ViewMode::Core).then_some((index.as_ref(), &theme, s.core_util.as_slice())),
        &aliases,
    );
    ui.set_row_labels(ModelRc::new(VecModel::from(labels)));

    // Ruler ticks, relative to the trace start.
    // Ticks fall on round offsets from the trace start, not round absolute
    // times, so the relative labels read 0, 50 ms, 100 ms, ….
    let origin = index.time_min as f64;
    let ticks = nice_ticks(vp.t0 - origin, vp.t1 - origin, w, 90.0 * scale as f64);
    let step = ticks.get(1).map_or(1.0, |b| b.0 - ticks[0].0);
    let tick_labels: Vec<TickLabel> = ticks
        .iter()
        .map(|&(t, x)| TickLabel {
            x: (x / scale as f64) as f32,
            text: format_rel(t, step, &doc.time_scale).into(),
        })
        .collect();
    ui.set_ticks(ModelRc::new(VecModel::from(tick_labels)));
    if let Some((lo, hi, cursors)) = s.minimap() {
        ui.set_mini_lo(lo);
        ui.set_mini_hi(hi);
        ui.set_mini_cursors(ModelRc::new(VecModel::from(cursors)));
    }
    let flags: Vec<MarkFlag> = s
        .marks
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let x = vp.x_of(m.t as f64, w);
            (-10.0..w as f64 + 10.0).contains(&x).then(|| MarkFlag {
                x: (x / scale as f64) as f32,
                annotation: m.kind == MarkKind::Annotation,
                text: short_label(&mark_label(m, &doc.time_scale, origin)).into(),
                line: (i % 4) as i32,
            })
        })
        .collect();
    ui.set_marks(ModelRc::new(VecModel::from(flags)));
    refresh_marks_rows(ui, s);

    // Hover, range, and status text.
    if let Some((x, y)) = s.hover {
        let t = vp.time_at(x, w);
        let mut text = format!(
            "t = +{}",
            format_rel(t - origin, (vp.units_per_px(w)).max(1.0), &doc.time_scale)
        );
        if let Some(m) = s.mark_near(x, None) {
            let kind = match m.kind {
                MarkKind::Bookmark => "Bookmark",
                MarkKind::Annotation => "Annotation",
            };
            text.push_str(&format!(
                "   {kind}: {}",
                mark_label(m, &doc.time_scale, origin)
            ));
        }
        if let Some(r) = hover_row {
            let name = match s.sti_of_row(r) {
                Some(sti) => s.sti_name(sti),
                None => rows[r].label(),
            };
            text.push_str(&format!("   {name}"));
            if let Some((ti, what)) = s.instant_under(x, y) {
                text.push_str(&format!(
                    "   {what} @ +{}",
                    format_precise(ti as f64 - origin, &doc.time_scale)
                ));
            }
            if let Some((start, end, color)) = s.span_under(x, y) {
                let task = index
                    .task_labels
                    .get(color as usize)
                    .cloned()
                    .unwrap_or_default();
                if s.mode == ViewMode::Core {
                    text.push_str(&format!(" · {task}"));
                }
                let ts = &doc.time_scale;
                text.push_str(&format!(
                    "   slice +{} … +{}  ({})",
                    format_precise(start as f64 - origin, ts),
                    format_precise(end as f64 - origin, ts),
                    format_precise((end - start) as f64, ts)
                ));
            }
        }
        ui.set_hover_text(text.into());
    }
    ui.set_range_text(range_text(s, &doc.time_scale, index.time_min as f64).into());
    ui.set_has_cursor_range(s.cursor_range().is_some());
    refresh_scope(ui, s);
    ui.set_find_status(s.find.status().into());
    let st = s.stats;
    ui.set_status_text(
        format!(
            "{} · {} rows · span {} · {} {} · {:.1} ms",
            doc.name,
            rows.len(),
            format_time((vp.t1 - vp.t0).round() as i64, &doc.time_scale),
            if st.lod_rows > 0 {
                st.lod_groups
            } else {
                st.raw_spans
            },
            if st.lod_rows > 0 {
                "LOD groups"
            } else {
                "slices"
            },
            s.frame_ms
        )
        .into(),
    );
    redraw_cpu_load(ui, s, &index, &overlays);
}

/// Toolbar readout: the live Ctrl+drag measurement, else the cursor
/// range (C1–Cn) or single cursor, plus the lock-highlighted slice.
fn range_text(s: &State, time_scale: &str, origin: f64) -> String {
    let mut parts = Vec::new();
    if let Gesture::Measure { from, to } = s.gesture {
        parts.push(format!(
            "Measure Δ {}",
            format_precise((to - from).abs(), time_scale)
        ));
    } else if s.cursors.len() >= 2 {
        let lo = s.cursors.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = s.cursors.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        parts.push(format!(
            "C1–C{}: Δ {}",
            s.cursors.len(),
            format_precise(hi - lo, time_scale)
        ));
    } else if let Some(&c) = s.cursors.first() {
        parts.push(format!("C1 @ +{}", format_precise(c - origin, time_scale)));
    }
    if let (Some(lock), Some(doc)) = (s.lock, &s.doc) {
        let task = doc
            .index
            .task_labels
            .get(lock.color as usize)
            .cloned()
            .unwrap_or_default();
        parts.push(format!(
            "{task} +{} ({})",
            format_precise(lock.start as f64 - origin, time_scale),
            format_precise((lock.end - lock.start) as f64, time_scale)
        ));
    }
    parts.join("   ")
}

/// A mark's text: its note/label, or V1's default "Bookmark @ time"
/// (relative to the trace start here, like every other V2 time label).
fn mark_label(m: &crate::state::Mark, time_scale: &str, origin: f64) -> String {
    match (m.kind, m.text.is_empty()) {
        (_, false) => m.text.clone(),
        (MarkKind::Bookmark, true) => {
            format!(
                "Bookmark @ +{}",
                format_precise(m.t as f64 - origin, time_scale)
            )
        }
        (MarkKind::Annotation, true) => String::new(),
    }
}

/// V1 shortens canvas mark labels to 24 characters plus "…".
fn short_label(text: &str) -> String {
    match text.char_indices().nth(24) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

fn redraw_cpu_load(ui: &MainWindow, s: &mut State, index: &TimelineIndex, overlays: &Overlays) {
    use crate::cpu_load::{average, bin_at, core_color, draw_row, TOTAL_COLOR};

    if !ui.get_show_cpu_load() {
        return;
    }
    let selected = overlays.focus_color;
    s.cpu_load.prepare(index, selected);
    let cores = index.core_rows.len();
    let per_core = s.mode == ViewMode::Core || selected.is_some();
    ui.set_cpu_load_multiple_cores(cores > 1);
    ui.set_cpu_load_all_expanded(s.cpu_load.collapsed.iter().all(|&collapsed| !collapsed));
    let width = if s.vertical {
        (ui.get_cpu_load_width() * s.scale).round().max(1.0) as u32
    } else {
        s.px.0
    };
    let expanded_height = SETTINGS.with(|c| c.borrow().0.cpu_load_row_height as f32);
    let row_count = if per_core { cores } else { 1 };
    let row_height = |i: usize| {
        if per_core && s.cpu_load.collapsed[i] {
            20.0
        } else {
            expanded_height
        }
    };
    let content_height = (0..row_count).map(|i| row_height(i) + 2.0).sum::<f32>();
    ui.set_cpu_load_content_height(content_height);
    let visible_height = ui.get_cpu_load_scroll_height();
    let top = ui
        .get_cpu_load_scroll_top()
        .clamp(0.0, (content_height - visible_height).max(0.0));
    let bottom = top + visible_height;
    let fraction = ui.get_cpu_load_hover();
    let hover = if fraction >= 0.0 {
        fraction
    } else {
        s.hover.map_or(-1.0, |(x, _)| (x / s.px.0 as f64) as f32)
    };
    ui.set_cpu_load_hover_fraction(hover);
    let hover_time = s.vp.time_at(hover as f64 * width as f64, width);
    let hover_bin = (0.0..1.0)
        .contains(&hover)
        .then(|| bin_at(index, hover_time));
    let hover_y = ui.get_cpu_load_hover_y();
    let mut y = 0.0;
    let mut rows = Vec::new();
    for i in 0..row_count {
        let core = per_core.then_some(i);
        let collapsed = per_core && s.cpu_load.collapsed[i];
        let height = row_height(i);
        if y + height >= top && y <= bottom {
            let (label, color) = core.map_or(("", TOTAL_COLOR), |i| {
                let name = index.core_rows[i].label.as_str();
                (name, core_color(name))
            });
            let bins = s.cpu_load.bins(core);
            let visible = average(index, bins, s.vp.t0, s.vp.t1) * 100.0;
            let mut percent = format!("{visible:.0}%");
            if let Some((lo, hi)) = overlays.selection {
                let cursor = average(index, bins, lo, hi) * 100.0;
                percent.push_str(&format!(" · C:{cursor:.0}%"));
            }
            let mut hover_label = String::new();
            if let Some(bin) = hover_bin.filter(|_| !collapsed) {
                hover_label = format!("{:.0}%", bins[bin] * 100.0);
                if fraction >= 0.0 && (y..y + height).contains(&hover_y) {
                    if let Some(doc) = &s.doc {
                        let time =
                            format_precise(hover_time - index.time_min as f64, &doc.time_scale);
                        hover_label.push_str(&format!(" · +{time}"));
                    }
                }
            }
            let mut image = Image::default();
            if !collapsed {
                let row_px = (height * s.scale).round().max(1.0) as u32;
                let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, row_px);
                draw_row(
                    index,
                    bins,
                    color,
                    &s.vp,
                    overlays,
                    &s.theme,
                    width,
                    row_px,
                    buffer.make_mut_bytes(),
                );
                image = Image::from_rgba8(buffer);
            }
            rows.push(CpuLoadRow {
                core: core.map_or(-1, |i| i as i32),
                y,
                height,
                label: label.into(),
                percent: percent.into(),
                hover_label: hover_label.into(),
                swatch: slint::Color::from_rgb_u8(color[0], color[1], color[2]),
                collapsed,
                image,
            });
        }
        y += height + 2.0;
    }
    ui.set_cpu_load_rows(ModelRc::new(VecModel::from(rows)));
}

/// Labels for the rows that are at least half visible.
/// Tag channels get V1's ▶/▼ expand indicator; expanded ones also show
/// their format and scale (clickable) and the axis bounds.
fn visible_labels(
    rows: &Rows,
    vp: &Viewport,
    height_px: u32,
    scale: f32,
    hover_row: Option<usize>,
    // Core View: core headers expand (▶/▼) and show utilisation (per core);
    // task sub-rows get a swatch.
    core_view: Option<(&TimelineIndex, &Theme, &[f64])>,
    // Renamed tag channels: (channel, display name).
    aliases: &[(&str, &str)],
) -> Vec<RowLabel> {
    let tag_name = |label: &str| -> String {
        aliases
            .iter()
            .find(|(l, _)| *l == label)
            .map_or(label, |(_, a)| a)
            .to_string()
    };
    let row_px = vp.row_px as f64;
    let first = rows
        .at_unit(vp.scroll_px.max(0.0) / row_px)
        .unwrap_or(rows.len());
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(first) {
        let y = vp.row_y(i, rows);
        if y >= height_px as f64 {
            break;
        }
        let row_h = vp.row_height(i, rows) as f64;
        if y + row_h - row_px / 2.0 < 0.0 {
            continue;
        }
        let mut label = RowLabel {
            y: (y / scale as f64) as f32,
            height: (row_h / scale as f64) as f32,
            row: i as i32,
            text: row.label().into(),
            highlight: Some(i) == hover_row,
            ..RowLabel::default()
        };
        match row {
            RowRef::Spans(r) if core_view.is_some() && r.color.is_none() => {
                let expanded =
                    matches!(rows.get(i + 1), Some(RowRef::Spans(next)) if next.color.is_some());
                label.expandable = true;
                label.text = format!("{} {}", if expanded { "▼" } else { "▶" }, r.label).into();
                let (index, _, util) = core_view.unwrap();
                if let Some(pct) = index
                    .core_rows
                    .iter()
                    .position(|c| c.key == r.key)
                    .and_then(|k| util.get(k))
                {
                    label.util = format!("{pct:.0}%").into();
                }
            }
            RowRef::Spans(r) if core_view.is_some() => {
                let (index, theme, _) = core_view.unwrap();
                let c = r.color.unwrap_or(0);
                let system = index
                    .task_is_system
                    .get(c as usize)
                    .copied()
                    .unwrap_or(false);
                let rgb = crate::timeline::task_color(c, system, theme);
                label.has_swatch = true;
                label.indent = true;
                label.swatch = slint::Color::from_rgb_u8(rgb[0], rgb[1], rgb[2]);
            }
            RowRef::Instants(r) if r.tag.is_some() => {
                label.expandable = true;
                label.text = format!("▶ {}", tag_name(&r.label)).into();
            }
            RowRef::Interval(r) => {
                label.has_swatch = true;
                label.swatch = slint::Color::from_rgb_u8(r.rgb[0], r.rgb[1], r.rgb[2]);
            }
            RowRef::Wave(r, chart) => {
                label.expandable = true;
                label.expanded = true;
                label.text = format!("▼ {}", tag_name(&r.label)).into();
                label.format = chart.prefs.format.label().into();
                label.scale = match chart.prefs.scale {
                    TagScale::Linear => "linear",
                    TagScale::Log2 => "log₂",
                }
                .into();
                label.detail = format!(
                    "{} … {}",
                    format_tag_value(chart.lo),
                    format_tag_value(chart.hi)
                )
                .into();
            }
            _ => {}
        }
        out.push(label);
    }
    out
}

/// `t` (trace units) in the unit matching its magnitude, with decimals down
/// to one trace unit — e.g. `108.090 ms` for a µs-scale trace.
fn format_precise(t: f64, time_scale: &str) -> String {
    let mult = ns_multiplier(time_scale) as f64;
    let ns = t * mult;
    let (div, unit) = match ns.abs() {
        a if a >= 1e9 => (1e9, "s"),
        a if a >= 1e6 => (1e6, "ms"),
        a if a >= 1e3 => (1e3, "µs"),
        _ => (1.0, "ns"),
    };
    let decimals = (div / mult).log10().round().clamp(0.0, 9.0) as usize;
    format!("{:.*} {unit}", decimals, ns / div)
}

/// A relative time label with just enough decimals for tick spacing `step`
/// (both in trace units).
fn format_rel(t: f64, step: f64, time_scale: &str) -> String {
    let mult = ns_multiplier(time_scale) as f64;
    let (ns, step_ns) = (t * mult, (step * mult).max(1e-9));
    // Switch to the larger unit once five steps reach it (0.5 ms, not 500 µs).
    let reach = step_ns * 5.0;
    let (div, unit) = if reach >= 1e9 {
        (1e9, "s")
    } else if reach >= 1e6 {
        (1e6, "ms")
    } else if reach >= 1e3 {
        (1e3, "µs")
    } else {
        (1.0, "ns")
    };
    let decimals = (-(step_ns / div).log10().floor()).clamp(0.0, 6.0) as usize;
    format!("{:.*} {unit}", decimals, ns / div)
}

#[cfg(test)]
mod tests {
    use super::format_rel;

    #[test]
    fn cpu_pane_overlays_timeline_and_follows_view_mode_and_task_lock() {
        use super::*;
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, WindowAdapter};
        use slint::{Model, PhysicalSize, Rgb8Pixel};

        struct TestPlatform(Rc<MinimalSoftwareWindow>);

        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }

        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
        let ui = MainWindow::new().unwrap();
        ui.show().unwrap();
        window.set_size(PhysicalSize::new(1200, 700));

        let path = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/traces/smp_basic.btf"
        ));
        let (name, index, (bounds, nav, trace), _) =
            load_worker(&LoadFrom::Path(path), &LoadProgress::default())
                .ok()
                .unwrap();
        let state = Rc::new(RefCell::new(State::new()));
        state.borrow_mut().open(Document {
            name: name.clone(),
            time_scale: trace.meta.time_scale().to_string(),
            index: Arc::new(index),
            bounds: Arc::new(bounds),
            nav: Arc::new(nav),
            trace,
            path: None,
        });
        ui.set_trace_name(name.into());
        let height = ui.get_canvas_height();
        wire_callbacks(&ui, &state);
        let frame = || {
            // Layout and CPU scroll geometry can schedule a follow-up frame.
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
            }
        };
        request_redraw(&ui, &state);
        frame();
        let rows = ui.get_cpu_load_rows();
        assert_eq!(rows.row_count(), 1);
        let aggregate = rows.row_data(0).unwrap();
        assert!(aggregate.label.is_empty());
        assert!(aggregate.percent.ends_with('%'));
        assert_eq!(ui.get_canvas_height(), height);
        assert!(ui.get_cpu_load_inset() > 40.0);

        ui.invoke_view_changed(true);
        frame();
        assert!(ui.get_core_view());
        let rows = ui.get_cpu_load_rows();
        assert_eq!(rows.row_count(), 2);
        assert_eq!(rows.row_data(0).unwrap().label.as_str(), "Core_0");
        assert_eq!(rows.row_data(1).unwrap().label.as_str(), "Core_1");
        let mut pixels = vec![Rgb8Pixel::default(); 1200 * 700];
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1200);
        }));
        for [r, g, b] in [[255, 153, 51], [51, 187, 255]] {
            assert!(pixels[520 * 1200..]
                .iter()
                .any(|p| (p.r, p.g, p.b) == (r, g, b)));
        }
        let expanded = ui.get_cpu_load_inset();
        ui.invoke_cpu_load_toggle_row(0);
        frame();
        assert!(ui.get_cpu_load_rows().row_data(0).unwrap().collapsed);
        assert_eq!(ui.get_cpu_load_inset(), expanded - 10.0);

        let original = state.borrow().vp;
        let fraction = 0.25_f32;
        let anchor = original.t0 + (original.t1 - original.t0) * fraction as f64;
        ui.invoke_pinch_zoom(fraction, 0.5);
        frame();
        let zoomed = state.borrow().vp;
        assert_eq!(zoomed.t1 - zoomed.t0, (original.t1 - original.t0) * 0.5);
        assert!((zoomed.t0 + (zoomed.t1 - zoomed.t0) * fraction as f64 - anchor).abs() < 1e-6);
        ui.invoke_pinch_zoom(fraction, 2.0);
        frame();
        assert_eq!(state.borrow().vp, original);

        state.borrow_mut().lock = Some(crate::state::Lock {
            color: 0,
            start: original.t0 as i64,
            end: original.t0 as i64 + 1,
        });
        ui.invoke_view_changed(false);
        frame();
        assert!(!ui.get_core_view());
        assert_eq!(ui.get_cpu_load_rows().row_count(), 1);
        assert!(state.borrow().lock.is_none());

        state.borrow_mut().lock = Some(crate::state::Lock {
            color: 0,
            start: original.t0 as i64,
            end: original.t0 as i64 + 1,
        });
        request_redraw(&ui, &state);
        frame();
        assert_eq!(ui.get_cpu_load_rows().row_count(), 2);
        // Even with a scrollbar, the last time column is present in both views.
        ui.invoke_cpu_load_toggle_row(0);
        ui.invoke_cpu_load_resize(40.0);
        let width = ui.get_canvas_width() as u32;
        assert_eq!(ui.get_cpu_load_width(), width as f32);
        state.borrow_mut().cursors = vec![original.time_at((width - 1) as f64, width)];
        request_redraw(&ui, &state);
        frame();
        assert!(ui.get_cpu_load_scroll_height() < ui.get_cpu_load_content_height());
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1200);
        }));
        let edge = ui.get_canvas_left() as usize + width as usize - 1;
        let [r, g, b] = Theme::DARK.cursor;
        let cursor = Rgb8Pixel { r, g, b };
        assert!((0..520).any(|y| pixels[y * 1200 + edge] == cursor));
        let chart_y = (520..700)
            .find(|&y| {
                let [r, g, b] = Theme::DARK.strip;
                let neighbor = pixels[y * 1200 + edge - 2];
                let [core_r, core_g, core_b] = crate::cpu_load::core_color("Core_0");
                pixels[y * 1200 + edge] == cursor
                    && (neighbor == Rgb8Pixel { r, g, b }
                        || neighbor
                            == Rgb8Pixel {
                                r: core_r,
                                g: core_g,
                                b: core_b,
                            })
            })
            .expect("the CPU plot draws the cursor at the timeline's last pixel");
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(edge as f32 - 10.0, chart_y as f32),
                delta_x: 0.0,
                delta_y: -14.0,
            });
        frame();
        assert!(ui.get_cpu_load_scroll_top() > 0.0);
        assert_eq!(state.borrow().vp, original);

        ui.set_show_cpu_load(false);
        assert_eq!(ui.get_cpu_load_inset(), 0.0);
        assert_eq!(ui.get_canvas_height(), height);

        ui.set_vertical(true);
        state.borrow_mut().vertical = true;
        frame();
        let vertical_height = ui.get_canvas_height();
        ui.set_show_cpu_load(true);
        frame();
        assert_eq!(
            ui.get_canvas_height() + ui.get_cpu_load_inset(),
            vertical_height,
            "CPU Load must leave the entire fitted time axis visible"
        );
        ui.invoke_zoom(1000.0);
        frame();
        let state = state.borrow();
        let fit = Viewport::fit(&state.doc.as_ref().unwrap().index);
        assert_eq!((state.vp.t0, state.vp.t1), (fit.t0, fit.t1));
    }

    #[test]
    fn long_stats_cards_say_how_many_rows_are_listed() {
        assert_eq!(super::stats_card_note(60, 60), "");
        assert_eq!(
            super::stats_card_note(super::MAX_STATS_CARD_ROWS, 3540),
            "Showing the first 2,000 of 3,540 rows in this order. Sort by a column to see others."
        );
    }

    #[test]
    fn theme_text_meets_wcag_aa_contrast() {
        // `name: dark ? #rrggbb : #rrggbb;` lines of the TimelineTheme global.
        let src = include_str!("../ui/timeline.slint");
        let color = |name: &str, dark: bool| -> [f64; 3] {
            let line = src
                .lines()
                .find(|l| l.contains(&format!("<color> {name}:")))
                .unwrap_or_else(|| panic!("TimelineTheme.{name}"));
            let hexes: Vec<&str> = line.split('#').skip(1).map(|h| &h[..6]).collect();
            let h = hexes[usize::from(!dark)];
            [0, 2, 4].map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64 / 255.0)
        };
        let luminance = |c: [f64; 3]| {
            let f = |v: f64| {
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        };
        let ratio = |a, b| {
            let (x, y) = (luminance(a), luminance(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        for dark in [true, false] {
            for fg in ["text", "muted", "accent", "warning", "error"] {
                for bg in ["background", "panel"] {
                    let r = ratio(color(fg, dark), color(bg, dark));
                    assert!(r >= 4.5, "{fg} on {bg} (dark: {dark}): {r:.2}");
                }
            }
        }
    }

    #[test]
    fn dropped_files_open_as_workspace_or_trace_by_extension() {
        use super::{drop_kind, DropKind};
        use std::path::Path;
        assert_eq!(drop_kind(Path::new("/a/b.btfw")), DropKind::Workspace);
        assert_eq!(drop_kind(Path::new("B.BTFW")), DropKind::Workspace);
        for p in ["t.btf", "t.btf.gz", "t.btf.bz2", "t.zip", "noext"] {
            assert_eq!(drop_kind(Path::new(p)), DropKind::Trace, "{p}");
        }
    }

    #[test]
    fn a_load_reports_its_stages_and_stops_when_cancelled() {
        use super::{load_worker, LoadFailure, LoadFrom, LoadProgress};
        use std::sync::atomic::Ordering;
        let path = std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/traces/smp_basic.btf"
        ));
        let p = LoadProgress::default();
        let (_, _, (_, _, trace), segments) =
            load_worker(&LoadFrom::Path(path.clone()), &p).ok().unwrap();
        assert_eq!(segments, trace.segments.len());
        assert_eq!(p.stage.load(Ordering::Relaxed), 3);
        assert_eq!(p.permille.load(Ordering::Relaxed), 850);
        p.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            load_worker(&LoadFrom::Path(path), &p),
            Err(LoadFailure::Cancelled)
        ));
        let missing = std::path::PathBuf::from("/no/such/trace.btf");
        assert!(matches!(
            load_worker(&LoadFrom::Path(missing), &LoadProgress::default()),
            Err(LoadFailure::Error(_))
        ));
    }

    #[test]
    fn precise_labels_resolve_one_trace_unit() {
        assert_eq!(super::format_precise(108_090.0, "us"), "108.090 ms");
        assert_eq!(super::format_precise(77.0, "us"), "77 µs");
        assert_eq!(
            super::format_precise(1_500_000_000.0, "ns"),
            "1.500000000 s"
        );
    }

    #[test]
    fn relative_labels_use_the_tick_step_precision() {
        assert_eq!(format_rel(20_000.0, 10_000.0, "us"), "20 ms");
        assert_eq!(format_rel(1_500.0, 500.0, "us"), "1.5 ms");
        assert_eq!(format_rel(250.0, 50.0, "us"), "250 µs");
        assert_eq!(format_rel(3.0, 1.0, "ns"), "3 ns");
        assert_eq!(format_rel(400.0, 200.0, "us"), "0.4 ms");
    }
}
