"""Regenerate the Slint icon SVGs from the Python desktop's glyph table
(btf_viewer_pkg/config.py), so both desktops draw identical icons.

    python3 desktop/ui/icons/gen_icons.py   # from BTFViewer/rust

Icons are white; Slint tints them with `colorize`.
"""
import ast
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONFIG = HERE.parents[3] / "btf_viewer_pkg" / "config.py"

TOOLBAR = {  # 16-viewBox filled paths (`_svg_icon`)
    "open": "_IC_OPEN",
    "save": "_IC_SAVE_SVG",
    "layout-horizontal": "_IC_HORIZ",
    "layout-vertical": "_IC_VERT",
    "zoom-in": "_IC_ZIN",
    "zoom-out": "_IC_ZOUT",
    "fit": "_IC_FIT",
    "zoom-1to1": "_IC_1TO1",
    "task": "_IC_TASK",
    "core": "_IC_CORE",
    "cpu-load": "_IC_CPU_LOAD",
    "find": "_IC_FIND",
    "theme-light": "_IC_THEME_LIGHT",
    "theme-dark": "_IC_THEME_DARK",
    "sections-expand": "_IC_SECTIONS_EXPAND",
    "sections-collapse": "_IC_SECTIONS_COLLAPSE",
    "sections-reset": "_IC_SECTIONS_RESET_ORDER",
    "pin": "_IC_PIN",
    "pin-filled": "_IC_PIN_FILLED",
}
# V1 has no glyph for these (it reorders Statistics cards by dragging).
EXTRA = {  # 16-viewBox filled paths
    "move-up": "M8 4.5 13 10l-1.4 1.4L8 7.3l-3.6 4.1L3 10z",
    "move-down": "M8 11.5 3 6l1.4-1.4L8 8.7l3.6-4.1L13 6z",
}
RAIL = {  # 24-viewBox stroke markup (`_rail_glyph_icon`)
    "rail-analysis": "_RG_ANALYSIS",
    "rail-notebook": "_RG_NOTEBOOK",
    "rail-help": "_RG_HELP",
    "rail-settings": "_RG_SETTINGS",
    "rail-stats": "_RG_STATS",
    "rail-marks": "_RG_MARKS",
    "rail-find": "_RG_FIND",
    "rail-collapse": "_RG_COLLAPSE",
    "rail-ai": "_RG_AI",
}
# V1 has no rail glyph for these (they live in its menus).
EXTRA_RAIL = {  # 24-viewBox stroke markup
    "rail-heatmap": '<rect x="3" y="3" width="18" height="18" rx="2"/>'
                    '<path d="M3 9h18M3 15h18M9 3v18M15 3v18"/>',
    "rail-compare": '<path d="M8 3v18M16 3v18"/><path d="M4 7l4-4 4 4"/>'
                    '<path d="M12 17l4 4 4-4"/>',
}


def constants() -> dict:
    tree = ast.parse(CONFIG.read_text(encoding="utf-8"))
    out = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            name = getattr(node.targets[0], "id", "")
            if name.startswith(("_IC_", "_RG_")):
                try:
                    out[name] = ast.literal_eval(node.value)
                except ValueError:
                    pass
    return out


def main() -> None:
    c = constants()
    paths = {stem: c[name] for stem, name in TOOLBAR.items()} | EXTRA
    for stem, d in paths.items():
        (HERE / f"{stem}.svg").write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" '
            f'viewBox="0 0 16 16"><path fill="#ffffff" fill-rule="evenodd" d="{d}"/></svg>\n',
            encoding="utf-8")
    rail = {stem: c[name] for stem, name in RAIL.items()} | EXTRA_RAIL
    for stem, markup in rail.items():
        (HERE / f"{stem}.svg").write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" '
            'viewBox="0 0 24 24"><g fill="none" stroke="#ffffff" stroke-width="1.8" '
            f'stroke-linecap="round" stroke-linejoin="round">{markup}</g></svg>\n',
            encoding="utf-8")


if __name__ == "__main__":
    main()
