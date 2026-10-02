# Settings defaults and AI provider presets (V1)

## AI provider presets

Verbatim from `AI_PRESETS` (`btf_viewer_pkg/ai_assistant.py`), format
`(id, label, base_url, model)`:

| id | label | base_url | default model |
|---|---|---|---|
| `custom` | Custom | *(empty — user fills in)* | *(empty)* |
| `ollama` | Ollama | `http://localhost:11434/v1` | `qwen3.5:9b` |
| `openai` | OpenAI | `https://api.openai.com/v1` | `gpt-4o-mini` |
| `gemini` | Google Gemini | `https://generativelanguage.googleapis.com/v1beta/openai` | `gemini-flash-lite-latest` (a rolling alias — do not hardcode a dated snapshot) |

`DEFAULT_AI_PRESET = "ollama"` — local, no API key required by default.

TODO §19 explicitly requires: imported providers such as OpenRouter must
persist across "Reset to Defaults" (that action removes only *user-added*
persisted settings, never *imported* ones — check the current
`ai_assistant.py` reset-to-defaults path for the exact distinction before
porting it, this doc does not re-derive that logic). Never compile API keys
into the executable — V1 keeps them in user settings/OS keychain, not
source or the binary.

Context modes (token-budget tiers, shared by every AI action):
`Compact` / `Balanced` (default) / `Full Evidence` — see
`ai_context_limits()` in `btf_viewer_pkg/ai_case.py` for the exact per-mode
findings/tool-row/history/max-token knobs; verify those numbers fresh, they
have changed during V1's own lifetime.

## Window / layout defaults

| Constant | Value | File |
|---|---|---|
| `UI_FONT_SIZE` | `8` (pt; Qt application font — menus/toolbar/status bar) | `config.py` |
| `DEFAULT_WINDOW_WIDTH` / `HEIGHT` | `1916` / `1088` | `config.py` |
| `DEFAULT_WINDOW_X` / `Y` | `254` / `47` | `config.py` |
| `DEFAULT_DOCK_LAYOUT_VERSION` | `"12"` | `config.py` |

Web's equivalent user-adjustable font size is `uiFontSize`
(`web/src/utils/settingsStore.js`, range 8–18px) driving the `--type-*` CSS
custom-property scale — see that file for the exact formula before
reproducing it as a Slint property binding.

## Settings categories (TODO §20)

V1 already separates settings this way; TODO §20 asks to preserve the split
in Rust, not to invent a new one: Appearance, Display, Layout, AI,
thresholds, provider presets, recent commands, Statistics presentation.
Find the concrete list in `SettingsDialog.vue` (Web) /
`btf_viewer_pkg/stats.py`'s settings dialog builder (Desktop) — both should
already agree; if they don't, that mismatch is itself worth recording
before porting either one.
