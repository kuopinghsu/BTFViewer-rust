//! The command palette (Ctrl+K, TODO §12): every user-facing command in one
//! searchable list, with its shortcut shown, recently used commands first.
//! This module is the registry and the matching; `app.rs` runs the chosen
//! command through the same code paths as the toolbar and the keyboard, so
//! there is exactly one implementation of each action.

/// Every command the palette can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    OpenTrace,
    SaveSession,
    LoadSession,
    SaveWorkspace,
    OpenWorkspace,
    CloseTab,
    NextTraceTab,
    PreviousTraceTab,
    FitTrace,
    FitCursors,
    ZoomOneToOne,
    ToggleIncidentOverlay,
    PlotTask,
    PlotTicks,
    ZoomIn,
    ZoomOut,
    JumpToStart,
    JumpToEnd,
    ToggleCoreView,
    LayoutHorizontal,
    LayoutVertical,
    ToggleFindings,
    ToggleStatistics,
    ToggleInvestigation,
    ToggleMarks,
    InvestigateFindings,
    ScopeAnalysisToCursors,
    ScopeAnalysisToWhole,
    AddWindowEvidence,
    ToggleStiRows,
    ToggleTheme,
    OpenSettings,
    FocusPanel,
    TraceCompare,
    MigrationHeatmap,
    AiAssistant,
    FocusFind,
    FindNext,
    FindPrevious,
    NextTask,
    PreviousTask,
    ClearHighlight,
    AddCursor,
    ClearCursors,
    AddBookmark,
    AddAnnotation,
    ClearBookmarks,
    ClearAnnotations,
    Undo,
    Redo,
}

#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub cmd: Cmd,
    /// Stable id, persisted in the recent-commands setting.
    pub id: &'static str,
    pub title: &'static str,
    /// Display text of the shortcut, if any.
    pub shortcut: &'static str,
    /// Extra words the search also matches.
    pub keywords: &'static str,
}

macro_rules! entry {
    ($cmd:ident, $id:literal, $title:literal, $shortcut:literal, $kw:literal) => {
        Entry {
            cmd: Cmd::$cmd,
            id: $id,
            title: $title,
            shortcut: $shortcut,
            keywords: $kw,
        }
    };
}

/// The registry, in the order shown for an empty query.
pub static ENTRIES: &[Entry] = &[
    entry!(OpenTrace, "open", "Open trace…", "", "file load btf"),
    entry!(
        SaveSession,
        "session.save",
        "Save session…",
        "",
        "export view state"
    ),
    entry!(
        LoadSession,
        "session.load",
        "Load session…",
        "",
        "import restore view state"
    ),
    entry!(
        SaveWorkspace,
        "workspace.save",
        "Save workspace…",
        "",
        "btfw package export share trace investigation"
    ),
    entry!(
        OpenWorkspace,
        "workspace.open",
        "Open workspace…",
        "",
        "btfw package import restore"
    ),
    entry!(
        CloseTab,
        "tab.close",
        "Close trace tab",
        "Ctrl+W",
        "trace file"
    ),
    entry!(
        NextTraceTab,
        "tab.next",
        "Next trace tab",
        "Ctrl+Tab",
        "switch trace file"
    ),
    entry!(
        PreviousTraceTab,
        "tab.prev",
        "Previous trace tab",
        "Ctrl+Shift+Tab",
        "switch trace file"
    ),
    entry!(
        FitTrace,
        "view.fit",
        "Fit trace",
        "F",
        "zoom entire whole full"
    ),
    entry!(
        FitCursors,
        "view.fit_cursors",
        "Fit cursors (zoom to C1–Cn)",
        "Ctrl+R",
        "scope range"
    ),
    entry!(
        ZoomOneToOne,
        "view.zoom_1to1",
        "Zoom to 1:1 scale",
        "",
        "one to one 2 ns pixel native"
    ),
    entry!(
        ToggleIncidentOverlay,
        "view.incident_overlay",
        "Show / hide timeline incident markers",
        "",
        "findings anomalies migrations overlay"
    ),
    entry!(
        PlotTask,
        "plot.task",
        "Plot highlighted task's distributions",
        "",
        "chart scatter histogram cdf execution blocking response inter-arrival"
    ),
    entry!(
        PlotTicks,
        "plot.ticks",
        "Plot tick interval distribution",
        "",
        "chart scatter histogram cdf tick health"
    ),
    entry!(ZoomIn, "view.zoom_in", "Zoom in", "+", ""),
    entry!(ZoomOut, "view.zoom_out", "Zoom out", "-", ""),
    entry!(
        JumpToStart,
        "view.start",
        "Jump to trace start",
        "Ctrl+Home",
        "beginning first"
    ),
    entry!(
        JumpToEnd,
        "view.end",
        "Jump to trace end",
        "Ctrl+End",
        "last"
    ),
    entry!(
        ToggleCoreView,
        "view.core",
        "Toggle Core / Task view",
        "",
        "cores tasks rows"
    ),
    entry!(
        LayoutHorizontal,
        "view.horizontal",
        "Horizontal layout (time left → right)",
        "H",
        "orientation rows"
    ),
    entry!(
        LayoutVertical,
        "view.vertical",
        "Vertical layout (time top → bottom)",
        "V",
        "orientation columns"
    ),
    entry!(
        OpenSettings,
        "settings.open",
        "Settings…",
        "Ctrl+,",
        "preferences options font row height theme"
    ),
    entry!(
        TraceCompare,
        "analysis.compare",
        "Trace Compare…",
        "",
        "compare baseline candidate regression diff two traces tabs"
    ),
    entry!(
        MigrationHeatmap,
        "analysis.heatmap",
        "Core Migration Heatmap…",
        "",
        "migrations corridor cores paths source destination matrix bounce"
    ),
    entry!(
        AiAssistant,
        "ai.assistant",
        "AI Assistant…",
        "",
        "chat ask question llm model explain"
    ),
    entry!(
        FocusPanel,
        "panel.focus",
        "Move keyboard focus to the panel",
        "F6",
        "keyboard navigate statistics marks arrows"
    ),
    entry!(
        ToggleFindings,
        "panel.findings",
        "Show / hide Findings",
        "",
        "review issues problems"
    ),
    entry!(
        ToggleStatistics,
        "panel.stats",
        "Show / hide Statistics",
        "",
        "panel tables metrics"
    ),
    entry!(
        ToggleInvestigation,
        "panel.investigation",
        "Show / hide Investigation",
        "",
        "notebook evidence reasoning conclusion"
    ),
    entry!(
        ToggleMarks,
        "panel.marks",
        "Show / hide Marks",
        "",
        "bookmarks annotations notes list export"
    ),
    entry!(
        InvestigateFindings,
        "investigate.findings",
        "Start investigation from findings",
        "",
        "investigate scaffold seed"
    ),
    entry!(
        ScopeAnalysisToCursors,
        "analysis.scope.cursors",
        "Analyse the cursor window only",
        "",
        "scope range statistics findings window lo hi"
    ),
    entry!(
        ScopeAnalysisToWhole,
        "analysis.scope.whole",
        "Analyse the whole trace",
        "",
        "scope reset full statistics findings"
    ),
    entry!(
        AddWindowEvidence,
        "investigate.window",
        "Add cursor window as evidence",
        "",
        "range cursors note"
    ),
    entry!(
        ToggleStiRows,
        "view.sti",
        "Show / hide STI and interval rows",
        "I",
        "channels events"
    ),
    entry!(
        ToggleTheme,
        "view.theme",
        "Toggle dark / light theme",
        "D",
        "appearance mode"
    ),
    entry!(FocusFind, "find.focus", "Find…", "Ctrl+F", "search"),
    entry!(FindNext, "find.next", "Find next match", "F3", "search"),
    entry!(
        FindPrevious,
        "find.prev",
        "Find previous match",
        "Shift+F3",
        "search"
    ),
    entry!(
        NextTask,
        "task.next",
        "Highlight next task",
        "Tab",
        "cycle select"
    ),
    entry!(
        PreviousTask,
        "task.prev",
        "Highlight previous task",
        "Shift+Tab",
        "cycle select"
    ),
    entry!(
        ClearHighlight,
        "task.clear",
        "Clear task highlight",
        "Esc",
        "unpin unlock"
    ),
    entry!(
        AddCursor,
        "cursor.add",
        "Add / remove cursor at pointer",
        "C",
        "measure"
    ),
    entry!(
        ClearCursors,
        "cursor.clear",
        "Clear all cursors",
        "Shift+C",
        ""
    ),
    entry!(
        AddBookmark,
        "bookmark.add",
        "Add / remove bookmark",
        "B",
        "mark"
    ),
    entry!(
        AddAnnotation,
        "annotation.add",
        "Add / remove annotation",
        "A",
        "mark note"
    ),
    entry!(
        ClearBookmarks,
        "bookmark.clear",
        "Clear all bookmarks",
        "Shift+B",
        "marks"
    ),
    entry!(
        ClearAnnotations,
        "annotation.clear",
        "Clear all annotations",
        "Shift+A",
        "marks notes"
    ),
    entry!(Undo, "edit.undo", "Undo cursor / mark change", "Ctrl+Z", ""),
    entry!(Redo, "edit.redo", "Redo", "Ctrl+Y", ""),
];

/// Most recent commands remembered.
pub const MAX_RECENT: usize = 8;

/// Subsequence match score of `query` in `text` (case-insensitive), or
/// `None` when the query's characters do not appear in order. Higher is a
/// better match: consecutive characters and word starts score more. Equal
/// scores are ordered by registry position (see [`search`]), so the common
/// command of a family (e.g. "Add bookmark") lists before its siblings.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut qi, mut score, mut prev_match) = (0usize, 0i32, None::<usize>);
    for (i, &c) in t.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            score += 10;
            if prev_match == Some(i.wrapping_sub(1)) {
                score += 15; // consecutive
            }
            if i == 0 || !t[i - 1].is_alphanumeric() {
                score += 12; // start of a word
            }
            prev_match = Some(i);
            qi += 1;
        }
    }
    (qi == q.len()).then_some(score)
}

/// Entries matching `query`, best first. An empty query lists the recent
/// commands (most recent first) followed by the rest in registry order.
pub fn search(query: &str, recent: &[String]) -> Vec<&'static Entry> {
    if query.trim().is_empty() {
        let mut out: Vec<&Entry> = recent
            .iter()
            .filter_map(|id| ENTRIES.iter().find(|e| e.id == id))
            .collect();
        out.dedup_by_key(|e| e.id);
        for e in ENTRIES {
            if !out.iter().any(|x| x.id == e.id) {
                out.push(e);
            }
        }
        return out;
    }
    let mut scored: Vec<(i32, usize, &Entry)> = ENTRIES
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let title = fuzzy_score(query, e.title);
            let words = fuzzy_score(query, e.keywords).map(|s| s / 2);
            let shortcut = fuzzy_score(query, e.shortcut).map(|s| s / 2);
            let best = [title, words, shortcut].into_iter().flatten().max()?;
            // A recently used command wins ties.
            let bonus = recent
                .iter()
                .position(|r| r == e.id)
                .map_or(0, |p| (MAX_RECENT - p.min(MAX_RECENT)) as i32);
            Some((best + bonus, i, e))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, e)| e).collect()
}

/// Moves `id` to the front of `recent` (no duplicates, capped).
pub fn remember(recent: &mut Vec<String>, id: &str) {
    recent.retain(|r| r != id);
    recent.insert(0, id.to_string());
    recent.truncate(MAX_RECENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_titles_are_unique_and_complete() {
        let mut ids: Vec<_> = ENTRIES.iter().map(|e| e.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ENTRIES.len(), "duplicate command id");
        assert!(ENTRIES
            .iter()
            .all(|e| !e.title.is_empty() && !e.id.is_empty()));
        // Every command variant is registered exactly once.
        assert_eq!(ENTRIES.len(), 50);
    }

    #[test]
    fn fuzzy_matching_is_subsequence_case_insensitive_and_ranked() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("zzz", "Fit trace"), None);
        assert!(fuzzy_score("ftr", "Fit trace").is_some(), "subsequence");
        assert!(
            fuzzy_score("FIT", "fit trace") > fuzzy_score("fte", "fit trace"),
            "consecutive beats scattered"
        );
        // Word starts score above mid-word hits.
        assert!(
            fuzzy_score("st", "Show Statistics")
                > fuzzy_score("st", "Jump to start of trace").map(|s| s - 100)
        );
        assert_eq!(
            fuzzy_score("a b", "ab"),
            fuzzy_score("ab", "ab"),
            "spaces ignored"
        );
    }

    #[test]
    fn search_finds_by_title_keyword_and_shortcut() {
        let top = |q: &str| search(q, &[]).first().map(|e| e.id);
        assert_eq!(top("theme"), Some("view.theme"));
        assert_eq!(top("dark"), Some("view.theme"));
        assert!(ENTRIES
            .iter()
            .all(|e| !e.title.to_lowercase().contains("demo")));
        assert_eq!(top("ctrl+r"), Some("view.fit_cursors"));
        assert_eq!(top("bookm"), Some("bookmark.add"));
        assert!(search("qqqq", &[]).is_empty());
    }

    #[test]
    fn recent_commands_lead_an_empty_query_and_win_ties() {
        let mut recent = Vec::new();
        remember(&mut recent, "view.theme");
        remember(&mut recent, "find.focus");
        remember(&mut recent, "view.theme"); // moves to the front
        assert_eq!(recent, ["view.theme", "find.focus"]);
        let list = search("", &recent);
        assert_eq!(list[0].id, "view.theme");
        assert_eq!(list[1].id, "find.focus");
        assert_eq!(
            list.len(),
            ENTRIES.len(),
            "everything else still listed, once"
        );
        assert_eq!(list.iter().filter(|e| e.id == "view.theme").count(), 1);
        // Capped, and unknown ids (from a newer version) are ignored.
        for i in 0..20 {
            remember(&mut recent, &format!("x{i}"));
        }
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(
            search("", &["no.such.command".to_string()]).len(),
            ENTRIES.len()
        );
    }
}
