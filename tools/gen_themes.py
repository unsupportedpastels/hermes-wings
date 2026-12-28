"""Built-in Hermes Desktop themes for the native surfaces (called by gen_design.py).

Emits `crates/wings-tokens/src/themes/generated.rs` with two tables:

* `THEMES`: every built-in theme except the default Portal skin, as the seed colors
  `themes/context.tsx` `applyTheme` paints, for the light and the dark choice.
* `ROLES_LIGHT` / `ROLES_DARK`: each design token under `[data-custom-skin]` as a weighted
  sum of those seeds. The stylesheet only blends in sRGB, so every token is linear in the
  premultiplied seeds, translucent ones included. The same table therefore paints a built-in, an installed or a pushed
  theme, and `check_roles` proves it against the full cascade for every built-in.

`d` is always the `gen_design` module, passed in so this file never imports it back.
"""

from __future__ import annotations

import re
from pathlib import Path
from typing import Any

# Seed order is the Rust `Seed` order (`crates/wings-tokens/src/themes/mod.rs`).
SEEDS: tuple[tuple[str, str], ...] = (
    ("background", "--theme-background-seed"),
    ("foreground", "--theme-foreground"),
    ("card", "--theme-card-seed"),
    ("popover", "--theme-elevated-seed"),
    ("primary", "--theme-primary"),
    ("primary_foreground", "--dt-primary-foreground"),
    ("secondary", "--theme-secondary"),
    ("secondary_foreground", "--dt-secondary-foreground"),
    ("accent", "--theme-accent-soft"),
    ("accent_foreground", "--dt-accent-foreground"),
    ("muted", "--dt-muted"),
    ("border", "--dt-border"),
    ("input", "--dt-input"),
    ("ring", "--dt-ring"),
    ("midground", "--theme-midground"),
    ("midground_foreground", "--dt-midground-foreground"),
    ("composer_ring", "--dt-composer-ring"),
    ("destructive", "--dt-destructive"),
    ("destructive_foreground", "--dt-destructive-foreground"),
    ("sidebar_background", "--theme-sidebar-seed"),
    ("sidebar_border", "--dt-sidebar-border"),
    ("user_bubble", "--theme-bubble-seed"),
    ("user_bubble_border", "--dt-user-bubble-border"),
    ("primary_solid", "--dt-primary-solid"),
    ("scrollbar", "--dt-scrollbar-thumb"),
    ("window", "--portal-skin-window"),
    ("accent_fill", "--portal-raw-accent"),
    ("accent_on", "--portal-raw-accent-on"),
    ("accent_ink_light", "--portal-raw-accent-ink-light"),
    ("accent_ink_dark", "--portal-raw-accent-ink-dark"),
)
# Seeds a theme does not carry: the window follows the chrome unless the theme sets it, and the
# last four belong to the Portal accent.
DERIVED_SEEDS = frozenset({"scrollbar", "window", "accent_fill", "accent_on", "accent_ink_light", "accent_ink_dark"})
THEME_SEEDS = tuple(name for name, _ in SEEDS if name not in DERIVED_SEEDS)
WINDOW_VAR = "--portal-skin-window"
WINDOW_FALLBACK = "ui-bg-chrome"
WEIGHT_EPS = 1e-9


def builtin_names(presets: str) -> list[str]:
    """Names of `BUILTIN_THEMES`, in the order Desktop lists them."""
    m = re.search(r"\bBUILTIN_THEMES\b[^=]*=\s*\{([^}]*)\}", presets)
    if not m:
        return []
    return [a or b for a, b in re.findall(r"^\s*(?:'([^']+)'|([A-Za-z0-9_]+))\s*:", m.group(1), re.M)]


def _skin_colors(d: Any, colors: dict[str, str]) -> dict[str, str]:
    """Port of `themes/skin.ts` `skinToDesktopTheme` for opaque `#rrggbb` skin colors."""

    def first(*keys: str) -> str | None:
        return next((colors[k].lower() for k in keys if k in colors), None)

    def luminance(value: str) -> float:
        r, g, b, _ = d.parse_css_color(value)
        return 0.2126 * r + 0.7152 * g + 0.0722 * b

    fg_seed = first("ui_text", "banner_text", "status_bar_text")
    background = first("background", "status_bar_bg") or (
        "#141414" if fg_seed and luminance(fg_seed) > 0.5 else "#f7f7f8"
    )
    dark = luminance(background) < 0.4
    foreground = fg_seed or ("#e6e6e6" if dark else "#161616")
    seed = first("ui_accent", "banner_accent", "banner_title") or d._mix_hex(foreground, background, 0.55)
    lift = lambda dark_t, light_t: d._mix_hex(background, foreground, dark_t if dark else light_t)  # noqa: E731
    sidebar = lift(0.02, 0.012)
    accent = d._ensure_contrast(seed, sidebar, 4.5)
    ink = d._readable_ink(accent)
    border = first("ui_border", "banner_border") or lift(0.16, 0.14)
    destructive = first("ui_error") or "#e25563"
    return {
        "background": background,
        "foreground": foreground,
        "card": lift(0.04, 0.025),
        "cardForeground": foreground,
        "muted": lift(0.06, 0.04),
        "mutedForeground": first("banner_dim", "session_border") or d._mix_hex(foreground, background, 0.45),
        "popover": lift(0.08, 0.05),
        "popoverForeground": foreground,
        "primary": accent,
        "primaryForeground": ink,
        "secondary": d._mix_hex(accent, background, 0.72 if dark else 0.86),
        "secondaryForeground": foreground,
        "accent": d._mix_hex(accent, background, 0.82 if dark else 0.88),
        "accentForeground": foreground,
        "border": border,
        "input": first("completion_menu_bg") or lift(0.1, 0.06),
        "ring": accent,
        "midground": accent,
        "midgroundForeground": ink,
        "composerRing": accent,
        "destructive": destructive,
        "destructiveForeground": d._readable_ink(destructive),
        "sidebarBackground": sidebar,
        "sidebarBorder": border,
        "userBubble": d._mix_hex(background, accent, 0.18 if dark else 0.12),
        "userBubbleBorder": border,
    }


def _theme_colors(d: Any, desktop: Path, presets: str, name: str) -> tuple[dict[str, str], dict[str, str], str]:
    """`(light, dark, customCSS)` for a built-in theme."""
    m = re.search(rf"name:\s*'{re.escape(name)}',\s*label:[^\n]*\n[^\n]*\n\s*colors: classicPalette\((\w+)\)"
                  r",\s*darkColors: classicPalette\((\w+)\)", presets)
    if m:
        maps = []
        for ident in m.groups():
            decl = re.search(rf"\bconst {ident}\s*=\s*\{{", presets)
            if not decl:
                raise ValueError(f"skin colors {ident} not found for theme {name!r}")
            maps.append(d._parse_ts_string_map(d._extract_ts_object_body(presets, decl.end() - 1)))
        return _skin_colors(d, maps[0]), _skin_colors(d, maps[1]), ""
    parsed = _shared_colors(d, desktop, name)
    if parsed is not None:
        return parsed[0], parsed[1], ""
    inline = d.parse_builtin_skin_preset(desktop, name)
    if inline is None:
        raise ValueError(f"built-in theme {name!r} not found")
    return inline[0], inline[1], inline[2]


def _shared_colors(d: Any, desktop: Path, name: str) -> tuple[dict[str, str], dict[str, str]] | None:
    """A palette from `shared/src/theme-presets.ts`, with its color constants and tints expanded."""
    path = desktop.parent / "shared/src/theme-presets.ts"
    if not path.is_file():
        return None
    text = path.read_text(encoding="utf-8")
    consts = dict(re.findall(r"^const (\w+) = '([^']+)'$", text, re.M))
    for fn, param, template in re.findall(r"^const (\w+) = \((\w+): number\) => `([^`]+)`$", text, re.M):
        for ident, value in consts.items():
            template = template.replace(f"${{{ident}}}", value)
        text = re.sub(
            rf"\b{fn}\((\d+)\)", lambda m, t=template, p=param: "'" + t.replace(f"${{{p}}}", m.group(1)) + "'", text
        )
    text = re.sub(r"(:\s*)(\w+)(?=,?$)", lambda m: m.group(1) + f"'{consts[m.group(2)]}'" if m.group(2) in consts
                  else m.group(0), text, flags=re.M)
    start = re.search(r"\bTHEME_PRESET_PALETTES\s*=\s*\{", text)
    body = d._extract_ts_object_body(text, start.end() - 1) if start else ""
    preset = d._find_top_level_ts_prop_obj(body, name)
    if preset is None:
        return None
    light = d._parse_ts_string_map(d._find_top_level_ts_prop_obj(preset, "colors") or "")
    dark = d._find_top_level_ts_prop_obj(preset, "darkColors")
    if dark is None:
        return d._synth_light_colors(light), light
    return light, d._parse_ts_string_map(dark)


def _theme_text(presets: str, name: str) -> str:
    m = re.search(rf"name:\s*'{re.escape(name)}',\s*label:\s*(['\"])(.*?)\1", presets)
    if not m:
        raise ValueError(f"built-in theme {name!r} has no label")
    return m.group(2)


def _window(custom_css: str, dark: bool) -> str | None:
    """The theme's own window canvas: `:root.dark` wins over `:root` in dark."""
    found = {
        sel.strip(): value.strip()
        for sel, value in re.findall(r"(:root(?:\.dark)?)\s*\{[^}]*?--portal-skin-window:\s*([^;]+);", custom_css)
    }
    return (found.get(":root.dark") if dark else None) or found.get(":root")


def _rendered_dark(d: Any, colors: dict[str, str]) -> bool:
    r, g, b, _ = d.parse_css_color(colors["background"])
    return 0.2126 * r + 0.7152 * g + 0.0722 * b <= 0.5


class Cascade:
    """The stylesheet cascade under `[data-custom-skin]` for one rendered mode."""

    def __init__(self, d: Any, decls: list[Any], dark: bool, base: dict[str, str]):
        self.d, self.decls, self.dark, self.base = d, decls, dark, base
        self.exprs = {k: v.value for k, v in self._winners(base).items()}

    def _winners(self, seeds: dict[str, str]) -> dict[str, Any]:
        mode = "dark" if self.dark else "light"
        return self.d.cascade_tokens(self.decls, {mode: seeds}, {}, self.dark, "blue", custom_skin=True)

    def colors(self, seeds: dict[str, str]) -> dict[str, tuple[float, float, float, float]]:
        env = {**self.exprs, **seeds}
        out = {}
        for name in sorted(env):
            if name in seeds:
                continue
            text, missing = self.d.resolve_var_expr(env[name], env, frozenset({name}))
            if missing:
                continue
            try:
                out[name[2:]] = self.d.parse_css_color(text)
            except ValueError:
                continue
        return out


Role = tuple[tuple[float, ...], list[tuple[int, float]]]


def _premultiplied(c: tuple[float, float, float, float]) -> tuple[float, float, float, float]:
    r, g, b, a = c
    return (r * a, g * a, b * a, a)


def _roles(d: Any, cascade: Cascade) -> dict[str, Role]:
    """Each token as `(premultiplied constant, [(seed, weight)])`."""
    black = {var: "#000000" for _, var in SEEDS}
    ground = {k: _premultiplied(v) for k, v in cascade.colors(black).items()}
    lifted = [
        {k: _premultiplied(v) for k, v in cascade.colors({**black, var: "#ffffff"}).items()} for _, var in SEEDS
    ]
    roles = {}
    for name, base in ground.items():
        terms = []
        for idx, one in enumerate(lifted):
            weights = [one[name][c] - base[c] for c in range(3)]
            if max(weights) - min(weights) > 1e-6 or abs(one[name][3] - base[3]) > WEIGHT_EPS:
                raise ValueError(f"token {name!r} is not a plain blend of the theme colors")
            if abs(weights[0]) > 1e-7:
                terms.append((idx, weights[0]))
        roles[name] = ((*base[:3], base[3] - sum(w for _, w in terms)), terms)
    return roles


def _apply(role: Role, seeds: list[tuple[float, float, float, float]]) -> int:
    base, terms = role
    out4 = [base[c] + sum(w * seeds[i][c] for i, w in terms) for c in range(4)]
    a = out4[3]
    if a <= WEIGHT_EPS:
        return 0
    out = 0
    for value in (*(v / a for v in out4[:3]), a):
        out = (out << 8) | min(255, max(0, int(value * 255 + 0.5 + 1e-7)))
    return out


def _near(a: int, b: int) -> bool:
    return all(abs(((a >> s) & 255) - ((b >> s) & 255)) <= 1 for s in (0, 8, 16, 24))


def check_roles(d: Any, cascade: Cascade, roles: dict, seeds: dict[str, str], label: str) -> None:
    """Every token from the table must equal the full cascade (within one 8-bit step)."""
    full = cascade.colors(seeds)
    values = [_premultiplied(d.parse_css_color(seeds[var])) for _, var in SEEDS]
    for name, role in roles.items():
        want = d.rgba_to_u32(full[name])
        got = _apply(role, values)
        if (want & 255 or got & 255) and not _near(got, want):
            raise ValueError(f"{label}: --{name} is 0x{got:08x} from the table, 0x{want:08x} from the cascade")


def _scrollbar(d: Any, midground: str) -> str:
    """`oklch(from <midground> l 0 h)`: the gray of the same perceived lightness."""
    r, g, b, _ = d.parse_css_color(f"oklch(from {midground} l 0 h)")
    return "#" + "".join(f"{min(255, max(0, int(v * 255 + 0.5))):02x}" for v in (r, g, b))


def render_themes_rs(d: Any, desktop: Path, tokens: dict, commit: str, baseline: str | None) -> str | None:
    """Render the module, or `None` when the source tree has no theme registry (test fixtures).

    A token every theme shares with the default Portal skin is left out: the lookup falls back to it.
    """
    presets_path = desktop / "src/themes/presets.ts"
    presets = presets_path.read_text(encoding="utf-8") if presets_path.is_file() else ""
    names = [n for n in builtin_names(presets) if n != "portal"]
    if not names:
        return None
    decls, _, _ = d._collect_base_decls(desktop)
    themes = [(n, _theme_text(presets, n), *_theme_colors(d, desktop, presets, n)) for n in names]
    var_of = dict(SEEDS)
    probe = d._build_theme_seeds(themes[0][2], False)
    accent = Cascade(d, decls, False, probe).colors({})

    def hex_of(token: str) -> str:
        return "#%06x" % (d.rgba_to_u32(accent[token]) >> 8)

    portal_accent = {var_of[s]: hex_of(var_of[s][2:]) for s in
                     ("accent_fill", "accent_on", "accent_ink_light", "accent_ink_dark")}
    tables = {}
    for dark in (False, True):
        cascade = Cascade(d, decls, dark, d._build_theme_seeds(themes[0][3 if dark else 2], dark))
        tables[dark] = (cascade, _roles(d, cascade))
    if set(tables[False][1]) != set(tables[True][1]):
        raise ValueError("light and dark resolve different token sets")

    shared = {
        name for name in tables[False][1]
        if name in tokens["paired_colors"]
        and all(not tables[dark][1][name][1] and _apply(tables[dark][1][name], []) == tokens["paired_colors"][name][dark]
                for dark in (False, True))
    }

    rows: list[str] = []
    for name, label, light, dark_colors, css in themes:
        rows.append(f"    BuiltinTheme {{ name: {d.rust_escape_str(name)}, label: {d.rust_escape_str(label)},")
        for field, colors, choice in (("light", light, False), ("dark", dark_colors, True)):
            rendered = _rendered_dark(d, colors)
            seeds = d._build_theme_seeds(colors, rendered)
            seeds["--dt-scrollbar-thumb"] = _scrollbar(d, seeds["--theme-midground"])
            seeds.update(portal_accent)
            cascade, roles = tables[rendered]
            window = _window(css, rendered)
            if window is None:
                got = cascade.colors({**seeds, WINDOW_VAR: "#000000"})[WINDOW_FALLBACK]
                seeds[WINDOW_VAR] = "#%06x" % (d.rgba_to_u32(got) >> 8)
            else:
                seeds[WINDOW_VAR] = window
            only = {var: seeds[var] for _, var in SEEDS}
            check_roles(d, cascade, roles, only, f"theme {name} ({field})")
            values = ", ".join(f"0x{d.rgba_to_u32(d.parse_css_color(seeds[var_of[s]])):08x}" for s in THEME_SEEDS)
            own = "None" if window is None else f"Some(0x{d.rgba_to_u32(d.parse_css_color(window)):08x})"
            rows.append(f"        {field}: ThemeSeeds {{ colors: [{values}], window: {own} }},")
        rows.append("    },")

    header, rerun, _ = d._generated_header_and_version(commit, baseline)
    out = [
        header,
        rerun,
        "",
        "use super::{BuiltinTheme, Role, ThemeSeeds};",
        "",
        "/// Built-in themes other than the default Portal skin, in Hermes Desktop's order.",
        "pub const THEMES: &[BuiltinTheme] = &[",
        *rows,
        "];",
    ]
    for dark, ident in ((False, "ROLES_LIGHT"), (True, "ROLES_DARK")):
        roles = tables[dark][1]
        out += ["", f"/// Design tokens of a theme that paints {'dark' if dark else 'light'}, sorted by name.",
                f"pub const {ident}: &[(&str, Role)] = &["]
        for name in sorted(set(roles) - shared):
            constant, terms = roles[name]
            base = ", ".join(_num(v) for v in constant)
            mix = ", ".join(f"({i}, {_num(w)})" for i, w in terms)
            out.append(f"    ({d.rust_escape_str(name)}, Role {{ base: [{base}], mix: &[{mix}] }}),")
        out.append("];")
    return "\n".join(out) + "\n"


def _num(value: float) -> str:
    text = f"{round(value, 9) + 0.0:.9f}".rstrip("0")
    return text + "0" if text.endswith(".") else text


def add_to(files: dict, d: Any, desktop: Path, tokens: dict, tokens_rs: Path, commit: str, baseline: str | None) -> None:
    """Add the generated module next to the token module."""
    text = render_themes_rs(d, desktop, tokens, commit, baseline)
    if text is not None:
        files[tokens_rs.parent / "themes/generated.rs"] = text.encode("utf-8")
