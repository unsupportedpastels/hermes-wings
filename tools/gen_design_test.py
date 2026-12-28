#!/usr/bin/env python3
"""Unit tests for tools/gen_design.py."""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import unittest
import xml.etree.ElementTree as ET
from collections.abc import Sequence
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gen_design as gd  # noqa: E402


def _hex(expr: str) -> str:
    return f"0x{gd.rgba_to_u32(gd.parse_css_color(expr)):08x}"


class ColorConversionTests(unittest.TestCase):
    def test_hex_forms(self) -> None:
        self.assertEqual(_hex("#000"), "0x000000ff")
        self.assertEqual(_hex("#fff"), "0xffffffff")
        self.assertEqual(_hex("#f0a8"), "0xff00aa88")
        self.assertEqual(_hex("#0000f2"), "0x0000f2ff")
        self.assertEqual(_hex("#171719cc"), "0x171719cc")
        with self.assertRaises(ValueError):
            gd.parse_css_color("#12345")

    def test_rgb_and_rgba(self) -> None:
        self.assertEqual(_hex("rgb(23, 23, 25)"), "0x171719ff")
        self.assertEqual(_hex("rgba(0, 0, 0, 0.5)"), "0x00000080")
        self.assertEqual(_hex("rgb(135 145 255 / 0.08)"), "0x8791ff14")
        self.assertEqual(_hex("rgb(100% 0% 50% / 50%)"), "0xff008080")

    def test_hsl_and_hsla(self) -> None:
        self.assertEqual(_hex("hsl(0, 100%, 50%)"), "0xff0000ff")
        self.assertEqual(_hex("hsl(120deg 100% 50%)"), "0x00ff00ff")
        self.assertEqual(_hex("hsl(0.5turn 100% 50% / 50%)"), "0x00ffff80")
        self.assertEqual(_hex("hsla(240, 100%, 50%, 0.25)"), "0x0000ff40")
        self.assertEqual(_hex("hsl(200grad 100% 25%)"), "0x008080ff")

    def test_oklch_and_relative_oklch(self) -> None:
        # Tailwind v4 blue-600: oklch(54.6% 0.245 262.881) -> #155dfc
        self.assertEqual(_hex("oklch(54.6% 0.245 262.881)"), "0x155dfcff")
        # Tailwind v4 blue-400: oklch(70.7% 0.165 254.624) -> #51a2ff
        self.assertEqual(_hex("oklch(70.7% 0.165 254.624)"), "0x51a2ffff")
        # Relative color syntax (styles.css:480 --dt-scrollbar-thumb): chroma -> 0 is achromatic gray.
        gray = gd.rgba_to_u32(gd.parse_css_color("oklch(from #0000f2 l 0 h)"))
        r, g, b, a = (gray >> 24) & 0xFF, (gray >> 16) & 0xFF, (gray >> 8) & 0xFF, gray & 0xFF
        self.assertEqual(a, 0xFF)
        self.assertEqual((r, g, b), (r, r, r))
        self.assertGreater(r, 40)
        self.assertLess(r, 140)

    def test_color_mix_srgb_and_rounding(self) -> None:
        # Premultiplied alpha with transparent (CSS Color 5).
        self.assertEqual(_hex("color-mix(in srgb, #f2f2f2 70%, transparent)"), "0xf2f2f2b3")
        self.assertEqual(_hex("color-mix(in srgb, #00f279 60%, transparent)"), "0x00f27999")
        # Sum < 100% scales output alpha.
        self.assertEqual(_hex("color-mix(in srgb, #ff0000 20%, #0000ff 30%)"), "0x66009980")
        # Violet dark --portal-surface-brand-hover: 217*0.86 + 242*0.14 = 220.5 -> 221 (0xdd).
        self.assertEqual(_hex("color-mix(in srgb, #6d28d9 86%, #f2f2f2)"), "0x8044ddff")
        # Nested color-mix (Portal --portal-surface-chrome dark).
        chrome = (
            "color-mix(in srgb, #fff 5%, "
            "color-mix(in srgb, #000 60%, color-mix(in srgb, #0000f2 20%, transparent)))"
        )
        # 0.05 + 0.95 * (0.60 + 0.40 * 0.20) = 0.696; 0.696 * 255 = 177.48 -> 0xb1.
        self.assertEqual(_hex(chrome), "0x12122db1")
        # currentColor is explicitly rejected (never silently coerced to black).
        with self.assertRaises(ValueError):
            gd.parse_css_color("color-mix(in srgb, currentColor 3%, transparent)")

    def test_color_mix_oklab_and_oklch(self) -> None:
        oklab_mid = gd.rgba_to_u32(gd.parse_css_color("color-mix(in oklab, #ffffff, #000000)"))
        r = (oklab_mid >> 24) & 0xFF
        # Midpoint in perceptual OKLab is darker than sRGB midpoint (128).
        self.assertTrue(90 <= r <= 105, f"unexpected oklab midpoint r={r}")
        oklch_same = _hex("color-mix(in oklch shorter hue, #ff0000 100%, #0000ff)")
        self.assertEqual(oklch_same, "0xff0000ff")
        # Achromatic/transparent hue is powerless.
        oklch_fade = gd.rgba_to_u32(gd.parse_css_color("color-mix(in oklch, #0000f2 50%, transparent)"))
        self.assertEqual(oklch_fade & 0xFF, 0x80)
        self.assertEqual((oklch_fade >> 24) & 0xFF, 0x00)

    def test_var_resolution_fallback_and_cycle_guard(self) -> None:
        env = {
            "--a": "var(--b)",
            "--b": "#112233",
            "--c": "var(--d)",
            "--d": "var(--c)",
            "--e": "var(--missing, #445566)",
            "--f": "var(--missing, var(--b))",
            "--g": "var(--c, #778899)",
        }
        self.assertEqual(gd.resolve_var_expr("var(--a)", env), ("#112233", []))
        self.assertEqual(gd.resolve_var_expr("var(--e)", env), ("#445566", []))
        self.assertEqual(gd.resolve_var_expr("var(--f)", env), ("#112233", []))
        self.assertEqual(gd.resolve_var_expr("var(--g)", env), ("#778899", []))
        _, reasons = gd.resolve_var_expr("var(--c)", env)
        self.assertTrue(any("cycle" in r for r in reasons))
        _, miss_reasons = gd.resolve_var_expr("var(--nope)", env)
        self.assertTrue(any("undefined" in r for r in miss_reasons))

    def test_calc_evaluator(self) -> None:
        self.assertEqual(gd.eval_css_calc("calc(0.6 * 0.5rem)"), (4.8, "px"))
        self.assertEqual(gd.eval_css_calc("calc(17.5rem - 4.5rem)"), (208.0, "px"))
        self.assertEqual(gd.eval_css_calc("calc(-1 * 2px)"), (-2.0, "px"))
        self.assertIsNone(gd.eval_css_calc("calc(100vw - 3.5rem)"))


class SyntheticPipelineTests(unittest.TestCase):
    def _make_synthetic_desktop(self, root: Path) -> Path:
        desktop = root / "apps/desktop"
        (desktop / "src/app/redesign/tokens").mkdir(parents=True)
        (desktop / "src/i18n/redesign").mkdir(parents=True)
        (desktop / "src/assets").mkdir(parents=True)
        (desktop / "src/fonts").mkdir(parents=True)
        (desktop / "src/lib").mkdir(parents=True)
        (desktop / "node_modules/pixelarticons/svg").mkdir(parents=True)
        (desktop / "node_modules/lucide-react/dist/esm/icons").mkdir(parents=True)
        (desktop / "node_modules/@tabler/icons-react/dist/esm/icons").mkdir(parents=True)
        (desktop / "node_modules/@vscode/codicons/src/icons").mkdir(parents=True)
        (desktop / "node_modules/@icons-pack/react-simple-icons/icons").mkdir(parents=True)

        (desktop / "package.json").write_text(
            json.dumps(
                {
                    "name": "hermes-test",
                    "dependencies": {
                        "pixelarticons": "2.4.2",
                        "lucide-react": "0.577.0",
                        "@tabler/icons-react": "3.49.0",
                        "@vscode/codicons": "0.0.45",
                        "@icons-pack/react-simple-icons": "13.15.1",
                    },
                }
            ),
            encoding="utf-8",
        )
        (desktop / "src/styles.css").write_text(
            ":root { --ui-base: #111111; --z-modal: 130; --radius: 0.5rem; --font-weight-normal: 400; }\n"
            ":root.dark { --ui-base: #eeeeee; }\n",
            encoding="utf-8",
        )
        (desktop / "src/app/redesign/tokens/index.css").write_text("@import './color.css';\n", encoding="utf-8")
        (desktop / "src/app/redesign/tokens/color.css").write_text(
            ":root[data-shell='portal'] {\n"
            "  --portal-raw-accent: #0000f2;\n"
            "  --portal-text-primary: var(--ui-base);\n"
            "  --portal-text-muted: color-mix(in srgb, var(--ui-base) 50%, transparent);\n"
            "  --portal-brand: var(--portal-raw-accent);\n"
            "  --portal-space-tight: 0.5rem;\n"
            "  --portal-type-body-size: 0.875rem;\n"
            "  --portal-settings-row-label-line: 1.4;\n"
            "  --portal-bad-color: color-mix(in srgb, currentColor 10%, transparent);\n"
            "}\n"
            ":root[data-shell='portal'][data-portal-accent='green'] {\n"
            "  --portal-raw-accent: #00f279;\n"
            "}\n"
            ":root[data-shell='portal']:not(.dark) {\n"
            "  --portal-text-muted: color-mix(in srgb, var(--ui-base) 80%, transparent);\n"
            "}\n",
            encoding="utf-8",
        )
        # Sample icon files across all supported packages
        (desktop / "node_modules/pixelarticons/svg/file.svg").write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">\n'
            '  <path d="M6 4H4v16h2z"/>\n'
            "</svg>\n",
            encoding="utf-8",
        )
        (desktop / "node_modules/lucide-react/dist/esm/defaultAttributes.js").write_text(
            'var defaultAttributes = { xmlns: "http://www.w3.org/2000/svg", width: 24, height: 24, '
            'viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", strokeWidth: 2, strokeLinecap: "round" };\n',
            encoding="utf-8",
        )
        (desktop / "node_modules/lucide-react/dist/esm/icons/paperclip.js").write_text(
            'const __iconNode = [["path", { d: "M1 2L3 4", key: "k1" }]];\n',
            encoding="utf-8",
        )
        (desktop / "node_modules/@tabler/icons-react/dist/esm/defaultAttributes.mjs").write_text(
            'var defaultAttributes = { outline: { xmlns: "http://www.w3.org/2000/svg", width: 24, height: 24, '
            'viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", strokeWidth: 2 } };\n',
            encoding="utf-8",
        )
        (desktop / "node_modules/@tabler/icons-react/dist/esm/icons/IconCommand.mjs").write_text(
            'const __iconNode = [["path", { "d": "M7 9a2 2 0 1 1 2 -2", "key": "svg-0" }]];\n'
            'const IconCommand = createReactComponent("outline", "command", "Command", __iconNode);\n',
            encoding="utf-8",
        )
        (desktop / "node_modules/@vscode/codicons/src/icons/files.svg").write_text(
            '<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M0 0h16"/></svg>',
            encoding="utf-8",
        )
        (desktop / "node_modules/@icons-pack/react-simple-icons/icons/SiGithub.mjs").write_text(
            'const x = { viewBox: "0 0 24 24", children: [jsx("path", { d: "M12 0z" })] };\n',
            encoding="utf-8",
        )
        (desktop / "src/assets/custom.svg").write_text(
            '<svg viewBox="0 0 12 12" xmlns="http://www.w3.org/2000/svg"><rect x="1" y="1" width="10" height="10"/></svg>',
            encoding="utf-8",
        )
        (desktop / "src/lib/pixel-icon-registry.ts").write_text(
            "const PxStopSolid: any = props =>\n"
            "  createElement(\n"
            "    'svg',\n"
            "    {\n"
            "      fill: 'currentColor',\n"
            "      height: 24,\n"
            "      viewBox: '0 0 24 24',\n"
            "      width: 24,\n"
            "      xmlns: 'http://www.w3.org/2000/svg',\n"
            "      ...props\n"
            "    },\n"
            "    createElement('path', { d: 'M4 4h16v16H4z' })\n"
            "  )\n"
            "export const PIXEL_ICONS = { 'stop-solid': PxStopSolid } as const\n",
            encoding="utf-8",
        )
        # Sample i18n TS (plain Node 22 strip-types compatible without esbuild)
        (desktop / "src/i18n/en.ts").write_text(
            "const extra = { greeting: `Hello\\n\"World\"` };\n"
            "export const en = {\n"
            "  ...extra,\n"
            "  nav: { sessions: 'Sessions', countLabel: 'Items: {count}' },\n"
            "  plural: (count: number) => `${count} item${count === 1 ? '' : 's'}`,\n"
            "  simple: (name: string) => `Open ${name}`,\n"
            "  tips: ['One', 'Two'],\n"
            "};\n",
            encoding="utf-8",
        )
        (desktop / "src/i18n/redesign/en.ts").write_text(
            "export const enRedesign = { nav: { sessions: 'Chats' } };\n",
            encoding="utf-8",
        )
        (desktop / "src/fonts/Sample.ttf").write_bytes(b"FAKEFONT")
        return desktop

    def test_end_to_end_and_determinism_check(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-test-") as tmp:
            root = Path(tmp)
            desktop = self._make_synthetic_desktop(root)
            icon_list = root / "icons.json"
            icon_list.write_text(
                json.dumps(
                    [
                        {"name": "files", "variant": "Files", "source": "pixelarticons", "icon": "file"},
                        {"name": "clip", "variant": "Clip", "source": "lucide-react", "icon": "paperclip"},
                        {"name": "cmd", "variant": "Cmd", "source": "@tabler/icons-react", "icon": "IconCommand"},
                        {"name": "cod-files", "variant": "CodFiles", "source": "@vscode/codicons", "icon": "files"},
                        {"name": "github", "variant": "Github", "source": "@icons-pack/react-simple-icons", "icon": "SiGithub"},
                        {"name": "custom", "variant": "Custom", "source": "file", "icon": "src/assets/custom.svg"},
                        {"name": "stop", "variant": "Stop", "source": "pixelarticons-inline", "icon": "stop-solid"},
                    ]
                ),
                encoding="utf-8",
            )
            out1 = root / "out1"
            out2 = root / "out2"
            rc1 = gd.main(["--desktop", str(desktop), "--out", str(out1), "--icon-list", str(icon_list), "--quiet"])
            self.assertEqual(rc1, 0)
            rc2 = gd.main(["--desktop", str(desktop), "--out", str(out2), "--icon-list", str(icon_list), "--quiet"])
            self.assertEqual(rc2, 0)

            # Byte-identical across independent output directories.
            for p1 in sorted(out1.rglob("*")):
                if p1.is_file():
                    p2 = out2 / p1.relative_to(out1)
                    self.assertTrue(p2.is_file(), f"missing {p2}")
                    self.assertEqual(p1.read_bytes(), p2.read_bytes(), f"diff in {p1.name}")

            # Verify manifest contents.
            manifest = json.loads((out1 / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["icons"]["count"], 7)
            self.assertEqual(manifest["tokens"]["colors"]["portal-text-muted"]["light"], "0x111111cc")
            self.assertEqual(manifest["tokens"]["colors"]["portal-text-muted"]["dark"], "0xeeeeee80")
            self.assertEqual(manifest["tokens"]["summary"]["colors_unresolved_light"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["accent_varying_colors"], 2)
            self.assertEqual(manifest["tokens"]["summary"]["z_index"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["spacing_px"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["radii_px"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["font_sizes_px"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["font_weights"], 1)
            self.assertEqual(manifest["tokens"]["summary"]["line_heights_ratio"], 1)
            # i18n overlay merged, dynamic {count} preserved, functions recorded separately.
            i18n_rs = (out1 / "i18n/generated.rs").read_text(encoding="utf-8")
            self.assertIn('("nav.sessions", "Chats")', i18n_rs)
            self.assertIn('("nav.countLabel", "Items: {count}")', i18n_rs)
            self.assertIn('("greeting", "Hello\\n\\"World\\"")', i18n_rs)
            self.assertIn('("simple", "(name) => Open {name}")', i18n_rs)
            self.assertEqual(manifest["i18n"]["summary"]["function_count"], 2)
            self.assertEqual(manifest["i18n"]["summary"]["classic_override_count"], 1)
            # Lucide stroke-width and stroke-linecap preserved.
            clip_svg = (out1 / "icons/svg/clip.svg").read_text(encoding="utf-8")
            self.assertIn('stroke-width="2"', clip_svg)
            self.assertIn('stroke-linecap="round"', clip_svg)
            self.assertNotIn("key=", clip_svg)

            # --check passes on identical output.
            self.assertEqual(
                gd.main(["--desktop", str(desktop), "--out", str(out1), "--icon-list", str(icon_list), "--check", "--quiet"]),
                0,
            )
            # --check fails on mutation.
            (out1 / "icons/svg/files.svg").write_text("<svg/>\n", encoding="utf-8")
            self.assertNotEqual(
                gd.main(["--desktop", str(desktop), "--out", str(out1), "--icon-list", str(icon_list), "--check", "--quiet"]),
                0,
            )

            # --copy-assets skips retired MonaSans assets (while keeping them in
            # the manifest inventory) and leaves existing WingsSans files untouched.
            (desktop / "src/fonts/MonaSans.ttf").write_bytes(b"RETIRED")
            licenses = desktop / "public/licenses/fonts"
            licenses.mkdir(parents=True, exist_ok=True)
            (licenses / "MonaSans-OFL.txt").write_text("RETIRED LICENSE\n", encoding="utf-8")
            (licenses / "Sample-OFL.txt").write_text("SAMPLE LICENSE\n", encoding="utf-8")
            out_assets = root / "out_assets"
            (out_assets / "fonts").mkdir(parents=True)
            (out_assets / "fonts/WingsSans-Regular.ttf").write_bytes(b"KEEP_WINGS")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(
                    gd.main(["--desktop", str(desktop), "--out", str(out_assets), "--icon-list", str(icon_list), "--copy-assets", "--quiet"]),
                    0,
                )
                self.assertEqual(
                    gd.main(["--desktop", str(desktop), "--out", str(out_assets), "--icon-list", str(icon_list), "--check", "--copy-assets", "--quiet"]),
                    0,
                )
            assets_manifest = json.loads((out_assets / "manifest.json").read_text(encoding="utf-8"))
            self.assertIn("src/fonts/MonaSans.ttf", {f["path"] for f in assets_manifest["fonts"]})
            self.assertEqual((out_assets / "fonts/Sample.ttf").read_bytes(), b"FAKEFONT")
            self.assertEqual((out_assets / "fonts/Sample-OFL.txt").read_text(encoding="utf-8"), "SAMPLE LICENSE\n")
            self.assertFalse((out_assets / "fonts/MonaSans.ttf").exists())
            self.assertFalse((out_assets / "fonts/MonaSans-OFL.txt").exists())
            self.assertEqual((out_assets / "fonts/WingsSans-Regular.ttf").read_bytes(), b"KEEP_WINGS")

    def test_ref_extraction_and_baseline_metadata(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-ref-test-") as tmp:
            root = Path(tmp)
            repo = root / "upstream"
            desktop = self._make_synthetic_desktop(repo)
            (repo / "assets").mkdir(parents=True)
            (repo / "assets/nous-girl-white.svg").write_text(
                '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>\n',
                encoding="utf-8",
            )
            (repo / "package.json").write_text('{"name": "hermes-root"}\n', encoding="utf-8")
            (repo / "pnpm-lock.yaml").write_text("lockfileVersion: '9.0'\n", encoding="utf-8")
            (repo / ".gitignore").write_text("node_modules/\n", encoding="utf-8")

            def git(*args: str) -> str:
                return subprocess.run(
                    ["git", "-C", str(repo), *args],
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout.strip()

            git("init", "-b", "main")
            git("add", ".")
            git("-c", "user.name=test-user", "-c", "user.email=test@example.test", "commit", "-m", "v1")
            c1_short = git("rev-parse", "--short=7", "HEAD")

            # Mutate HEAD in commit 2; --ref c1_short must still yield commit 1's copy.
            (desktop / "src/i18n/redesign/en.ts").write_text(
                "export const enRedesign = { nav: { sessions: 'Later' } };\n",
                encoding="utf-8",
            )
            git("add", ".")
            git("-c", "user.name=test-user", "-c", "user.email=test@example.test", "commit", "-m", "v2")

            icon_list = root / "icons.json"
            icon_list.write_text(
                json.dumps(
                    [
                        {"name": "files", "variant": "Files", "source": "pixelarticons", "icon": "file"},
                        {"name": "brand", "variant": "Brand", "source": "file", "icon": "../../assets/nous-girl-white.svg"},
                    ]
                ),
                encoding="utf-8",
            )
            out_dir = root / "out"
            rc = gd.main(
                [
                    "--desktop",
                    str(desktop),
                    "--ref",
                    c1_short,
                    "--out",
                    str(out_dir),
                    "--icon-list",
                    str(icon_list),
                    "--quiet",
                ]
            )
            self.assertEqual(rc, 0)

            manifest = json.loads((out_dir / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["source"]["baseline"], c1_short)
            self.assertTrue(manifest["source"]["commit"].startswith(c1_short))
            self.assertEqual(manifest["icons"]["count"], 2)

            for rel in ("tokens/generated.rs", "icons/generated.rs", "i18n/generated.rs"):
                text = (out_dir / rel).read_text(encoding="utf-8")
                self.assertIn(f"(baseline={c1_short})", text)
                self.assertIn(f'pub const GENERATED_VERSION: &str = "{c1_short}";', text)
            i18n_rs = (out_dir / "i18n/generated.rs").read_text(encoding="utf-8")
            self.assertIn('("nav.sessions", "Chats")', i18n_rs)

            self.assertEqual(
                gd.main(
                    [
                        "--desktop",
                        str(desktop),
                        "--ref",
                        c1_short,
                        "--out",
                        str(out_dir),
                        "--icon-list",
                        str(icon_list),
                        "--check",
                        "--quiet",
                    ]
                ),
                0,
            )


class I18nTemplateTests(unittest.TestCase):
    @staticmethod
    def _format_plural(entry: dict[str, object], count: int) -> str:
        params = entry["params"]
        assert isinstance(params, list) and len(params) == 1
        param = params[0]
        plural = entry.get("plural")
        if isinstance(plural, dict):
            tmpl = plural["one"] if count == 1 else plural["other"]
        else:
            tmpl = entry["template_hint"]
        assert isinstance(tmpl, str)
        return tmpl.replace(f"{{{param}}}", str(count))

    def test_unescapes_js_literals_and_extracts_plural_templates(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-i18n-tmpl-") as tmp:
            root = Path(tmp)
            desktop = SyntheticPipelineTests()._make_synthetic_desktop(root)
            (desktop / "src/i18n/en.ts").write_text(
                "export const en = {\n"
                "  statusStack: {\n"
                "    subagents: (count: number) => `${count} Subagent${count === 1 ? '' : 's'}`,\n"
                "    tasksRunning: (count: number) => `${count} task${count === 1 ? '' : 's'} running`,\n"
                "  },\n"
                "  assistant: {\n"
                "    thread: {\n"
                "      waitingFirstToken: (model: string) => `Waiting for ${model} \\xB7 first token`,\n"
                "      waitingSlowModel: (model: string) => `Waiting for ${model} \\xB7 taking longer than usual`,\n"
                "      resumeWhenBackgroundDone: (count: number) =>\n"
                "        count === 1\n"
                "          ? 'Will resume when the background task finishes'\n"
                "          : `Will resume when ${count} background tasks finish`,\n"
                "      escaped: (name: string) => `\\u{1F534} \\u201C${name}\\u201D \\u2014 \\xD7 \\\\xB7`,\n"
                "    },\n"
                "  },\n"
                "  shell: {\n"
                "    statusbar: {\n"
                "      subagents: (count: number) => `${count} subagent${count === 1 ? '' : 's'}`,\n"
                "      failed: (count: number) => `${count} failed`,\n"
                "    },\n"
                "  },\n"
                "  inverted: (n: number) => `${n} item${n !== 1 ? 's' : ''}`,\n"
                "  complex: (count: number) => `${count.toLocaleString()} item${count === 1 ? '' : 's'}`,\n"
                "  zeroArg: () => '\\u201D suffix.',\n"
                "  zeroArgDynamic: () => String(1),\n"
                "  multiPlural: (group: string, count: number) => `\\u201C${group}\\u201D (${count} agent${count === 1 ? '' : 's'})`,\n"
                "  multiAmbiguous: (a: number, b: number) => `${a === 1 ? 'x' : 'xs'} ${b === 1 ? 'y' : 'ys'}`,\n"
                "};\n",
                encoding="utf-8",
            )
            icon_list = root / "icons.json"
            icon_list.write_text("[]", encoding="utf-8")
            out = root / "out"
            rc = gd.main(["--desktop", str(desktop), "--out", str(out), "--icon-list", str(icon_list), "--quiet"])
            self.assertEqual(rc, 0)

            manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["i18n"]["summary"]["function_count"], 14)
            by_key = {entry["key"]: entry for entry in manifest["i18n"]["functions"]}

            self.assertEqual(self._format_plural(by_key["statusStack.subagents"], 1), "1 Subagent")
            self.assertEqual(self._format_plural(by_key["statusStack.subagents"], 15), "15 Subagents")
            self.assertEqual(self._format_plural(by_key["statusStack.tasksRunning"], 1), "1 task running")
            self.assertEqual(self._format_plural(by_key["statusStack.tasksRunning"], 15), "15 tasks running")
            self.assertEqual(
                self._format_plural(by_key["assistant.thread.resumeWhenBackgroundDone"], 1),
                "Will resume when the background task finishes",
            )
            self.assertEqual(
                self._format_plural(by_key["assistant.thread.resumeWhenBackgroundDone"], 15),
                "Will resume when 15 background tasks finish",
            )
            self.assertEqual(self._format_plural(by_key["shell.statusbar.subagents"], 1), "1 subagent")
            self.assertEqual(self._format_plural(by_key["shell.statusbar.subagents"], 15), "15 subagents")
            self.assertEqual(self._format_plural(by_key["shell.statusbar.failed"], 1), "1 failed")
            self.assertEqual(self._format_plural(by_key["shell.statusbar.failed"], 15), "15 failed")
            self.assertEqual(self._format_plural(by_key["inverted"], 1), "1 item")
            self.assertEqual(self._format_plural(by_key["inverted"], 15), "15 items")

            self.assertIsNone(by_key["complex"]["template_hint"])
            self.assertNotIn("plural", by_key["complex"])
            self.assertEqual(by_key["zeroArg"]["template_hint"], "\u201d suffix.")
            self.assertNotIn("plural", by_key["zeroArg"])
            self.assertIsNone(by_key["zeroArgDynamic"]["template_hint"])
            self.assertEqual(
                by_key["multiPlural"]["template_hint"],
                "\u201c{group}\u201d ({count} agent) | \u201c{group}\u201d ({count} agents)",
            )
            self.assertNotIn("plural", by_key["multiPlural"])
            self.assertIsNone(by_key["multiAmbiguous"]["template_hint"])

            self.assertEqual(
                by_key["assistant.thread.waitingFirstToken"]["template_hint"],
                "Waiting for {model} \u00b7 first token",
            )
            self.assertEqual(
                by_key["assistant.thread.waitingSlowModel"]["template_hint"],
                "Waiting for {model} \u00b7 taking longer than usual",
            )
            self.assertEqual(
                by_key["assistant.thread.escaped"]["template_hint"],
                "\U0001f534 \u201c{name}\u201d \u2014 \u00d7 \\xB7",
            )

            i18n_rs = (out / "i18n/generated.rs").read_text(encoding="utf-8")
            self.assertIn(
                '("statusStack.subagents", "(count) => {count} Subagent | {count} Subagents")',
                i18n_rs,
            )
            self.assertIn(
                '("statusStack.subagents", "count", "{count} Subagent", "{count} Subagents")',
                i18n_rs,
            )
            self.assertIn(
                '("assistant.thread.waitingFirstToken", "(model) => Waiting for {model} \u00b7 first token")',
                i18n_rs,
            )
            self.assertNotIn("Waiting for {model} \\\\xB7", i18n_rs)

    def test_committed_i18n_has_subagents_plural_and_middle_dot(self) -> None:
        repo_root = Path(__file__).resolve().parent.parent
        i18n_rs = (repo_root / "crates/wings-i18n/src/generated.rs").read_text(encoding="utf-8")
        funcs_start = i18n_rs.index("pub const FUNCTIONS:")
        funcs_end = i18n_rs.index("];", funcs_start)
        funcs_block = i18n_rs[funcs_start:funcs_end]
        self.assertNotIn("\\\\xB7", funcs_block)
        self.assertIn(
            '("assistant.thread.waitingFirstToken", "(model) => Waiting for {model} \u00b7 first token")',
            funcs_block,
        )
        self.assertIn(
            '("assistant.thread.waitingSlowModel", "(model) => Waiting for {model} \u00b7 taking longer than usual")',
            funcs_block,
        )
        self.assertIn(
            '("statusStack.subagents", "(count) => {count} Subagent | {count} Subagents")',
            funcs_block,
        )
        self.assertIn(
            '("statusStack.subagents", "count", "{count} Subagent", "{count} Subagents")',
            i18n_rs,
        )
        self.assertIn(
            '("statusStack.tasksRunning", "count", "{count} task running", "{count} tasks running")',
            i18n_rs,
        )
        self.assertIn(
            '("assistant.thread.resumeWhenBackgroundDone", "count", '
            '"Will resume when the background task finishes", '
            '"Will resume when {count} background tasks finish")',
            i18n_rs,
        )
        self.assertIn(
            '("shell.statusbar.subagents", "count", "{count} subagent", "{count} subagents")',
            i18n_rs,
        )
        self.assertIn('("shell.statusbar.failed", "(count) => {count} failed")', funcs_block)
        self.assertIn(
            '("assistant.tool.runSummary.delegate.past", "Delegated")',
            i18n_rs,
        )
        self.assertIn(
            '("assistant.tool.runSummary.delegate.present", "Delegating")',
            i18n_rs,
        )
        self.assertIn(
            'pub const ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PAST: &str = "Delegated";',
            i18n_rs,
        )
        self.assertIn(
            'pub const ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PRESENT: &str = "Delegating";',
            i18n_rs,
        )
        self.assertIn(
            '("redesign.portalBranch.moreBranches", "count", "1 more branch", "{count} more branches")',
            i18n_rs,
        )
        self.assertIn(
            '("sidebar.messageCount", "count", "{count} message", "{count} messages")',
            i18n_rs,
        )
        self.assertIn('("sidebar.row.statusDelegatingSimple", "(count) => {count} running")', funcs_block)
        self.assertIn(
            '("sidebar.row.statusDelegatingAdvanced", "count", "{count} subagent", "{count} subagents")',
            i18n_rs,
        )
        self.assertIn(
            '("sidebar.row.popoverDelegatingSimple", "count", '
            '"Finishing up \u00b7 {count} task left", "Finishing up \u00b7 {count} tasks left")',
            i18n_rs,
        )
        self.assertIn(
            '("sidebar.row.popoverDelegatingAdvanced", "count", '
            '"{count} subagent running", "{count} subagents running")',
            i18n_rs,
        )
        self.assertIn(
            '("sidebar.row.popoverWorkingSimple", "count", '
            '"Writing reply \u00b7 {count} task running", "Writing reply \u00b7 {count} tasks running")',
            i18n_rs,
        )
        self.assertIn(
            '("sidebar.row.popoverWorkingAdvanced", "count", '
            '"Writing reply \u00b7 {count} subagent running", "Writing reply \u00b7 {count} subagents running")',
            i18n_rs,
        )
        self.assertIn(
            '("bots.group.created", "(group, count) => \u201c{group}\u201d created with {count} agent | '
            '\u201c{group}\u201d created with {count} agents")',
            funcs_block,
        )
        self.assertIn(
            '("bots.group.disbandDescSuffix", '
            '"() => \u201d and its shared chat history. Your agents and their individual chats are kept.")',
            funcs_block,
        )

    def test_extracts_run_summary_delegate_copy(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-run-summary-") as tmp:
            root = Path(tmp)
            desktop = SyntheticPipelineTests()._make_synthetic_desktop(root)
            rs_path = desktop / "src/components/assistant-ui/tool/run-summary.ts"
            rs_path.parent.mkdir(parents=True)
            rs_path.write_text(
                "type RunCategory = 'delegate' | 'other'\n"
                "const CATEGORY_COPY: Record<RunCategory, { noun: [string, string]; past: string; present: string }> = {\n"
                "  delegate: { noun: ['task', 'tasks'], past: 'Delegated', present: 'Delegating' },\n"
                "  other: { noun: ['tool', 'tools'], past: 'Used', present: 'Using' },\n"
                "}\n",
                encoding="utf-8",
            )
            icon_list = root / "icons.json"
            icon_list.write_text("[]", encoding="utf-8")
            out = root / "out"
            rc = gd.main(["--desktop", str(desktop), "--out", str(out), "--icon-list", str(icon_list), "--quiet"])
            self.assertEqual(rc, 0)
            i18n_rs = (out / "i18n/generated.rs").read_text(encoding="utf-8")
            self.assertIn('pub const ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PAST: &str = "Delegated";', i18n_rs)
            self.assertIn('pub const ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PRESENT: &str = "Delegating";', i18n_rs)
            manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["i18n"]["summary"]["string_count"], 5)
            self.assertEqual(manifest["i18n"]["summary"]["total_keys"], 8)


class BuiltinSkinsTests(unittest.TestCase):
    def _make_skin_desktop(self, root: Path) -> Path:
        desktop = root / "apps/desktop"
        (desktop / "src/app/redesign/tokens").mkdir(parents=True)
        (desktop / "src/themes").mkdir(parents=True)
        (root / "apps/shared/src").mkdir(parents=True)

        (desktop / "src/styles.css").write_text(
            ":root {\n"
            "  --theme-neutral-chrome: #f3f3f3;\n"
            "  --theme-neutral-sidebar: #f3f3f3;\n"
            "  --theme-neutral-card: #fcfcfc;\n"
            "  --ui-base: var(--theme-foreground);\n"
            "  --ui-bg-chrome: color-mix(in srgb, var(--theme-background-seed) var(--theme-mix-chrome), var(--theme-neutral-chrome));\n"
            "  --ui-bg-sidebar: color-mix(in srgb, var(--theme-sidebar-seed) var(--theme-mix-sidebar), var(--theme-neutral-sidebar));\n"
            "  --ui-bg-elevated: color-mix(in srgb, var(--theme-elevated-seed) var(--theme-mix-elevated), var(--theme-neutral-card));\n"
            "}\n"
            ":root.dark {\n"
            "  --theme-neutral-chrome: #0d0d0e;\n"
            "  --theme-neutral-sidebar: #0a0a0b;\n"
            "  --theme-neutral-card: #161618;\n"
            "}\n",
            encoding="utf-8",
        )
        (desktop / "src/app/redesign/tokens/index.css").write_text(
            "@import './color.css';\n", encoding="utf-8"
        )
        (desktop / "src/app/redesign/tokens/color.css").write_text(
            ":root[data-shell='portal'] {\n"
            "  --portal-surface-tint: #0000f2;\n"
            "  --portal-surface-canvas: var(--portal-skin-window, var(--ui-bg-chrome));\n"
            "  --portal-artwork-ground-vanilla: color-mix(in srgb, #ffffff 2%, color-mix(in srgb, #000000 94%, color-mix(in srgb, var(--portal-surface-tint) 20%, #0b0b24)));\n"
            "  --portal-surface-stage: #0d0d1c;\n"
            "  --portal-sidebar-background: #0a0a17;\n"
            "  --portal-surface-card: #141428;\n"
            "  --portal-surface-elevated: #0d0d1e;\n"
            "  --portal-surface-floating: #202033;\n"
            "  --portal-composer-fill: #171635;\n"
            "  --portal-stroke-divider: color-mix(in srgb, var(--ui-base) 10%, transparent);\n"
            "  --portal-text-primary: var(--ui-base);\n"
            "  --portal-text-secondary: color-mix(in srgb, var(--ui-base) 70%, transparent);\n"
            "}\n"
            ":root[data-shell='portal']:not(.dark) {\n"
            "  --portal-surface-canvas: var(--portal-skin-window, color-mix(in srgb, var(--ui-base) 5%, var(--ui-bg-chrome)));\n"
            "  --portal-text-secondary: color-mix(in srgb, var(--ui-base) 80%, transparent);\n"
            "}\n"
            ":root[data-shell='portal'][data-custom-skin] {\n"
            "  --portal-surface-tint: transparent;\n"
            "  --portal-surface-canvas: var(--portal-skin-window, var(--ui-bg-chrome));\n"
            "  --portal-surface-stage: var(--theme-background-seed);\n"
            "  --portal-sidebar-background: var(--ui-bg-sidebar);\n"
            "  --portal-composer-fill: var(--ui-bg-elevated);\n"
            "  --portal-surface-card: color-mix(in srgb, var(--ui-base) 4%, var(--theme-background-seed));\n"
            "  --portal-surface-elevated: var(--ui-bg-elevated);\n"
            "  --portal-surface-floating: var(--ui-bg-elevated);\n"
            "}\n",
            encoding="utf-8",
        )
        (desktop / "src/themes/portal.ts").write_text(
            "export const portalTheme = {\n"
            "  name: 'portal',\n"
            "  colors: { background: '#f2f2f2', foreground: '#171719', card: '#fafafa', cardForeground: '#171719',\n"
            "    muted: '#e8e8e8', mutedForeground: '#62626b', popover: '#fafafa', popoverForeground: '#171719',\n"
            "    primary: '#0000f2', primaryForeground: '#f2f2f2', secondary: '#e5e5e5', secondaryForeground: '#303037',\n"
            "    accent: '#e8e8e8', accentForeground: '#171719', border: '#d8d8d8', input: '#c5c5c5', ring: '#0000f2',\n"
            "    destructive: '#b3293d', destructiveForeground: '#ffffff', sidebarBackground: '#eeeeee', sidebarBorder: '#d8d8d8' },\n"
            "  darkColors: { background: '#07071a', foreground: '#f2f2f2', card: '#131325', cardForeground: '#f2f2f2',\n"
            "    muted: '#1c1c20', mutedForeground: '#a1a1ab', popover: '#0d0d1e', popoverForeground: '#f2f2f2',\n"
            "    primary: '#8585ff', primaryForeground: '#0e0e10', secondary: '#202024', secondaryForeground: '#f2f2f2',\n"
            "    accent: '#242429', accentForeground: '#f2f2f2', border: '#29292f', input: '#383840', ring: '#8585ff',\n"
            "    destructive: '#f0949e', destructiveForeground: '#0e0e10', sidebarBackground: '#0a0a1a', sidebarBorder: '#171727' },\n"
            "  customCSS: `:root { --portal-skin-window: #ededed; } :root.dark { --portal-skin-window: #0a0a1a; }`\n"
            "}\n",
            encoding="utf-8",
        )
        (desktop / "src/themes/presets.ts").write_text(
            "import { THEME_PRESET_PALETTES } from '@hermes/shared'\n"
            "export const monoTheme: DesktopTheme = {\n"
            "  name: 'mono',\n"
            "  label: 'Mono',\n"
            "  ...THEME_PRESET_PALETTES.mono\n"
            "}\n"
            "export const noirTheme: DesktopTheme = {\n"
            "  name: 'noir',\n"
            "  label: 'Noir',\n"
            "  colors: { background: '#fafafa', foreground: '#181818', card: '#ffffff', cardForeground: '#181818',\n"
            "    muted: '#f4f4f4', mutedForeground: '#525252', popover: '#ffffff', popoverForeground: '#181818',\n"
            "    primary: '#181818', primaryForeground: '#fafafa', secondary: '#e4e4e4', secondaryForeground: '#181818',\n"
            "    accent: '#f4f4f4', accentForeground: '#181818', border: '#d4d4d4', input: '#e4e4e4', ring: '#181818',\n"
            "    destructive: '#b91c1c', destructiveForeground: '#ffffff', sidebarBackground: '#f4f4f4', sidebarBorder: '#e4e4e4',\n"
            "    userBubble: '#f4f4f4', userBubbleBorder: '#e4e4e4' },\n"
            "  darkColors: { background: '#09090b', foreground: '#f5f5f5', card: '#101010', cardForeground: '#f5f5f5',\n"
            "    muted: '#181818', mutedForeground: '#a1a1a1', popover: '#141416', popoverForeground: '#f5f5f5',\n"
            "    primary: '#fafafa', primaryForeground: '#09090b', secondary: '#1f1f1f', secondaryForeground: '#e4e4e4',\n"
            "    accent: '#232323', accentForeground: '#f5f5f5', border: '#272727', input: '#333333', ring: '#fafafa',\n"
            "    destructive: '#f87171', destructiveForeground: '#09090b', sidebarBackground: '#09090b', sidebarBorder: '#1f1f1f',\n"
            "    userBubble: '#141416', userBubbleBorder: '#141416' },\n"
            "  customCSS: `:root { --portal-skin-window: #ffffff; } :root.dark { --portal-skin-window: #000000; }`\n"
            "}\n",
            encoding="utf-8",
        )
        (root / "apps/shared/src/theme-presets.ts").write_text(
            "export const THEME_PRESET_PALETTES = {\n"
            "  mono: {\n"
            "    colors: { background: '#0e0e0e', foreground: '#eaeaea', card: '#141414', cardForeground: '#eaeaea',\n"
            "      muted: '#1e1e1e', mutedForeground: '#808080', popover: '#181818', popoverForeground: '#eaeaea',\n"
            "      primary: '#eaeaea', primaryForeground: '#0e0e0e', secondary: '#262626', secondaryForeground: '#c8c8c8',\n"
            "      accent: '#222222', accentForeground: '#d8d8d8', border: '#2a2a2a', input: '#2a2a2a', ring: '#9a9a9a',\n"
            "      midground: '#9a9a9a', destructive: '#a84040', destructiveForeground: '#fef2f2',\n"
            "      sidebarBackground: '#0a0a0a', sidebarBorder: '#202020', userBubble: '#1a1a1a', userBubbleBorder: '#363636' }\n"
            "  }\n"
            "} satisfies Record<string, unknown>\n",
            encoding="utf-8",
        )
        return desktop

    def test_noir_and_mono_extraction_and_custom_skin_cascade(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-skins-test-") as tmp:
            desktop = self._make_skin_desktop(Path(tmp))
            tokens = gd.extract_tokens(desktop)

            # Portal default remains unchanged (not polluted by noir/mono or [data-custom-skin]).
            self.assertEqual(tokens["paired_colors"]["portal-surface-tint"], (0x0000F2FF, 0x0000F2FF))
            self.assertEqual(tokens["paired_colors"]["portal-surface-canvas"], (0xEDEDEDFF, 0x0A0A1AFF))
            self.assertEqual(tokens["paired_colors"]["portal-artwork-ground-vanilla"], (0x06060AFF, 0x06060AFF))

            noir = tokens["skins"]["noir"]
            self.assertFalse(noir["synthesized_light"])
            np = noir["palette"]
            self.assertEqual(np["window"], (0xFFFFFFFF, 0x000000FF))
            self.assertEqual(np["canvas"], (0xFFFFFFFF, 0x000000FF))
            self.assertEqual(np["background"], (0xFAFAFAFF, 0x09090BFF))
            self.assertEqual(np["sidebar"], (0xF4F4F4FF, 0x09090BFF))
            self.assertEqual(np["stage"], (0xFAFAFAFF, 0x09090BFF))
            self.assertEqual(np["card"], (0xFFFFFFFF, 0x101010FF))
            self.assertEqual(np["popover"], (0xFFFFFFFF, 0x141416FF))
            self.assertEqual(np["muted"], (0xF4F4F4FF, 0x181818FF))
            self.assertEqual(np["muted_foreground"], (0x525252FF, 0xA1A1A1FF))
            self.assertEqual(np["border"], (0xD4D4D4FF, 0x272727FF))
            self.assertEqual(np["divider"], (0x1818181A, 0xF5F5F51A))
            self.assertEqual(np["foreground"], (0x181818FF, 0xF5F5F5FF))
            self.assertEqual(np["accent"], (0xF4F4F4FF, 0x232323FF))
            self.assertEqual(np["primary"], (0x181818FF, 0xFAFAFAFF))
            self.assertEqual(np["input"], (0xE4E4E4FF, 0x333333FF))
            self.assertEqual(np["ring"], (0x181818FF, 0xFAFAFAFF))
            self.assertEqual(np["surface_tint"], (0x00000000, 0x00000000))
            self.assertEqual(np["surface_card"], (0xF1F1F1FF, 0x121214FF))
            self.assertEqual(np["surface_elevated"], (0xFDFDFDFF, 0x151517FF))

            # Mono is dark-only in shared/src/theme-presets.ts; light is synthesized via synthLightColors.
            # Portal's --portal-skin-window must NOT leak into mono.
            mono = tokens["skins"]["mono"]
            self.assertTrue(mono["synthesized_light"])
            mp = mono["palette"]
            self.assertEqual(mp["background"], (0xFFFFFFFF, 0x0E0E0EFF))
            self.assertEqual(mp["window"], (0xFEFEFEFF, 0x0E0E0EFF))
            self.assertEqual(mp["canvas"], (0xFEFEFEFF, 0x0E0E0EFF))
            self.assertEqual(mp["sidebar"], (0xF5F5F5FF, 0x0A0A0AFF))
            self.assertEqual(mp["card"], (0xFFFFFFFF, 0x141414FF))
            self.assertEqual(mp["popover"], (0xFFFFFFFF, 0x181818FF))
            self.assertEqual(mp["foreground"], (0x161616FF, 0xEAEAEAFF))
            self.assertEqual(mp["muted"], (0xF9F9F9FF, 0x1E1E1EFF))
            self.assertEqual(mp["muted_foreground"], (0x737377FF, 0x808080FF))
            self.assertEqual(mp["border"], (0xE1E1E3FF, 0x2A2A2AFF))
            self.assertEqual(mp["input"], (0xD5D5D8FF, 0x2A2A2AFF))
            self.assertEqual(mp["ring"], (0x9A9A9AFF, 0x9A9A9AFF))
            self.assertEqual(mp["primary"], (0x9A9A9AFF, 0xEAEAEAFF))
            self.assertEqual(mp["primary_foreground"], (0x161616FF, 0x0E0E0EFF))
            self.assertEqual(mp["surface_tint"], (0x00000000, 0x00000000))

            # Rendered Rust emits pub mod skins with exact 0xRRGGBBAA constants.
            rs = gd.render_tokens_rs(tokens, "519585b780", baseline="519585b")
            self.assertIn("pub const SKIN_NAMES: &[&str] = &[", rs)
            self.assertIn('"portal", "noir", "mono",', rs)
            self.assertIn("pub mod noir {", rs)
            self.assertIn("pub mod mono {", rs)
            self.assertIn("pub const WINDOW: ColorPair = ColorPair { light: 0xffffffff, dark: 0x000000ff };", rs)
            self.assertIn("pub const CARD: ColorPair = ColorPair { light: 0xffffffff, dark: 0x101010ff };", rs)
            self.assertIn("pub const POPOVER: ColorPair = ColorPair { light: 0xffffffff, dark: 0x141416ff };", rs)
            self.assertIn("pub const BACKGROUND: ColorPair = ColorPair { light: 0xffffffff, dark: 0x0e0e0eff };", rs)
            self.assertIn("pub const PORTAL_ARTWORK_GROUND_VANILLA: ColorPair = ColorPair { light: 0x06060aff, dark: 0x06060aff };", rs)

    def test_committed_generated_rs_contains_519585b_skins(self) -> None:
        repo_root = Path(__file__).resolve().parent.parent
        gen_rs = (repo_root / "crates/wings-tokens/src/generated.rs").read_text(encoding="utf-8")
        self.assertIn("pub mod skins {", gen_rs)
        self.assertIn('"portal", "noir", "mono",', gen_rs)
        self.assertIn("pub const PORTAL_ARTWORK_GROUND_VANILLA: ColorPair = ColorPair { light: 0x06060aff, dark: 0x06060aff };", gen_rs)
        self.assertIn("pub const WINDOW: ColorPair = ColorPair { light: 0xffffffff, dark: 0x000000ff };", gen_rs)
        self.assertIn("pub const BACKGROUND: ColorPair = ColorPair { light: 0xfafafaff, dark: 0x09090bff };", gen_rs)
        self.assertIn("pub const CARD: ColorPair = ColorPair { light: 0xffffffff, dark: 0x101010ff };", gen_rs)
        self.assertIn("pub const POPOVER: ColorPair = ColorPair { light: 0xffffffff, dark: 0x141416ff };", gen_rs)
        self.assertIn("pub const BACKGROUND: ColorPair = ColorPair { light: 0xffffffff, dark: 0x0e0e0eff };", gen_rs)
        self.assertIn("pub const SURFACE_TINT: ColorPair = ColorPair { light: 0x00000000, dark: 0x00000000 };", gen_rs)


class TranscriptTypeScaleTests(unittest.TestCase):
    ROOT = (
        ":root { --conversation-text-base-size: 0.8125rem; --conversation-tool-base-size: 0.6875rem;"
        " --conversation-caption-base-size: 0.75rem; --conversation-base-line-height: 1.125rem;"
        " --conversation-text-font-size: var(--conversation-text-base-size);"
        " --conversation-line-height: var(--conversation-base-line-height); }"
    )

    def _dims(self, thread_css: str | None) -> dict[str, dict[str, float]]:
        with tempfile.TemporaryDirectory() as tmp:
            desktop = Path(tmp)
            (desktop / "src/components/assistant-ui/thread").mkdir(parents=True)
            (desktop / "src/styles.css").write_text(self.ROOT, encoding="utf-8")
            if thread_css is not None:
                path = desktop / "src/components/assistant-ui/thread/redesign.css"
                path.write_text(thread_css, encoding="utf-8")
            return gd.extract_tokens(desktop)["dims"]

    def test_portal_transcript_scope_beats_the_classic_root(self) -> None:
        scope = gd.TRANSCRIPT_SCOPE
        dims = self._dims(
            f"{scope} {{ --conversation-text-base-size: 0.875rem; --conversation-tool-base-size: 0.75rem;"
            " --conversation-caption-base-size: 0.75rem; --conversation-base-line-height: 1.05rem;"
            " --dt-line-height: 1.6; }\n"
            f"{scope} [data-tool-summary] {{ --conversation-text-base-size: 9rem; }}"
        )
        self.assertAlmostEqual(dims["font_sizes_px"]["conversation-text-font-size"], 14.0)
        self.assertAlmostEqual(dims["font_sizes_px"]["conversation-tool-base-size"], 12.0)
        self.assertAlmostEqual(dims["line_heights_px"]["conversation-line-height"], 16.8)
        self.assertNotIn("dt-line-height", dims["line_heights_ratio"])

    def test_a_moved_scope_fails_instead_of_falling_back_to_classic(self) -> None:
        with self.assertRaisesRegex(ValueError, "conversation-base-line-height"):
            self._dims(":root[data-shell='portal'] .moved { --conversation-text-base-size: 1rem; }")
        self.assertAlmostEqual(
            self._dims(None)["font_sizes_px"]["conversation-text-font-size"], 13.0
        )


class LuminanceCutoutMaskTests(unittest.TestCase):
    def test_rewrites_relative_moveto_and_preserves_implicit_lineto(self) -> None:
        src = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="78.1" height="156.92" fill="none">'
            '<g fill-rule="evenodd">'
            '<path fill="#F2F2F2" d="M74.42 0h-10v10zM57.55 68.75l.1.1-.1.1z"/>'
            '<path fill="#0000F2" d="M74.42 0h-10v10zm-63.5 146.43'
            '.14.14v.43zm1 2h2v2z"/>'
            '<path fill="#000" fill-opacity=".8" d="M74.42 0h-10v10zm-63.5 146.43'
            '.14.14v.43zm1 2h2v2z"/>'
            "</g>"
            '<defs><clipPath id="a"><path d="M0 0h78.1v156.92H0z"/></clipPath></defs>'
            "</svg>"
        )
        out = gd.svg_luminance_cutout_mask(src)
        self.assertEqual(
            out,
            '<svg xmlns="http://www.w3.org/2000/svg" width="78.1" height="156.92" '
            'viewBox="0 0 78.1 156.92"><path fill="currentColor" fill-rule="evenodd" '
            'd="M10.92 146.43l.14.14v.43zm1 2h2v2z"/></svg>\n',
        )

    def test_preserves_explicit_command_and_absolute_moveto(self) -> None:
        explicit = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">'
            '<path fill="#fff" d="M2 3h10v10z"/>'
            '<path fill="#000" fill-rule="evenodd" d="M2 3h10v10zm3-5h4v4z"/>'
            "</svg>"
        )
        self.assertIn('d="M5-2h4v4z"', gd.svg_luminance_cutout_mask(explicit))

        already_abs = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">'
            '<path fill="#fff" d="M0 0h20v20z"/>'
            '<path fill="#000" fill-rule="evenodd" d="M0 0h20v20zM4 4h2v2z"/>'
            "</svg>"
        )
        self.assertIn('d="M4 4h2v2z"', gd.svg_luminance_cutout_mask(already_abs))

    def test_rejects_mismatched_or_unclosed_outer_subpath(self) -> None:
        bad_prefix = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">'
            '<path fill="#fff" d="M0 0h10v10z"/>'
            '<path fill="#000" fill-rule="evenodd" d="M1 0h9v10zm1 1h2z"/>'
            "</svg>"
        )
        with self.assertRaises(ValueError):
            gd.svg_luminance_cutout_mask(bad_prefix)

        unclosed = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">'
            '<path fill="#fff" d="M0 0h10v10"/>'
            '<path fill="#000" fill-rule="evenodd" d="M0 0h10v10m1 1h2z"/>'
            "</svg>"
        )
        with self.assertRaises(ValueError):
            gd.svg_luminance_cutout_mask(unclosed)

        bad_rule = (
            '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">'
            '<path fill="#fff" d="M0 0h10v10z"/>'
            '<path fill="#000" d="M0 0h10v10zm1 1h2z"/>'
            "</svg>"
        )
        with self.assertRaises(ValueError):
            gd.svg_luminance_cutout_mask(bad_rule)

    def test_committed_hermes_wing_mask_matches_transform_and_check_passes(self) -> None:
        repo_root = Path(__file__).resolve().parent.parent
        svg_dir = repo_root / "crates/wings-icons/assets/svg"
        wing_text = (svg_dir / "hermes-wing.svg").read_text(encoding="utf-8")
        mask_path = svg_dir / "hermes-wing-mask.svg"
        mask_bytes = mask_path.read_bytes()
        mask_text = mask_bytes.decode("utf-8")

        self.assertEqual(mask_text, gd.normalize_svg_whitespace(gd.svg_luminance_cutout_mask(wing_text)))
        self.assertLess(len(mask_bytes), len(wing_text.encode("utf-8")))

        root = ET.fromstring(mask_text)
        self.assertEqual(root.attrib.get("width"), "78.1")
        self.assertEqual(root.attrib.get("height"), "156.92")
        self.assertEqual(root.attrib.get("viewBox"), "0 0 78.1 156.92")
        paths = list(root)
        self.assertEqual(len(paths), 1)
        self.assertEqual(paths[0].attrib.get("fill"), "currentColor")
        self.assertEqual(paths[0].attrib.get("fill-rule"), "evenodd")
        d = paths[0].attrib["d"]
        self.assertTrue(d.startswith("M10.92 146.43l.14.14"))
        self.assertEqual(len(re.findall(r"[Mm]", d)), 1839)

        # WINGS_DESKTOP_SRC names an `apps/desktop` whose clone holds the pinned commit.
        desktop = Path(os.environ.get("WINGS_DESKTOP_SRC", gd.DEFAULT_DESKTOP))
        manifest = gd.layout_for_repo(repo_root).manifest_json
        ref = json.loads(manifest.read_text(encoding="utf-8"))["source"]["baseline"]
        if desktop.is_dir():
            probe = ["git", "-C", str(desktop), "cat-file", "-e", f"{ref}^{{commit}}"]
            env = {**os.environ, "GIT_NO_LAZY_FETCH": "1"}
            if subprocess.run(probe, env=env, capture_output=True, check=False).returncode != 0:
                self.skipTest(f"{desktop} does not contain the pinned commit {ref}; set WINGS_DESKTOP_SRC")
            buf = io.StringIO()
            args = ["--check", "--copy-assets", "--quiet", "--repo-root", str(repo_root)]
            with contextlib.redirect_stdout(buf):
                rc = gd.main([*args, "--desktop", str(desktop), "--ref", ref])
            self.assertEqual(rc, 0, buf.getvalue())
            self.assertIn("icons=189", buf.getvalue().split())


class SecurityHardeningTests(unittest.TestCase):
    def test_collect_base_decls_ignores_commented_import_and_rejects_escape(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-css-import-") as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps/desktop"
            tokens_dir = desktop / "src/app/redesign/tokens"
            tokens_dir.mkdir(parents=True)
            (tokens_dir / "active.css").write_text(":root { --ok: #112233; }\n", encoding="utf-8")
            (tokens_dir / "commented.css").write_text(":root { --commented: #445566; }\n", encoding="utf-8")
            (tokens_dir / "mismatched.css").write_text(":root { --mismatch: #556677; }\n", encoding="utf-8")
            (desktop / "src/secret.css").write_text(":root { --leaked: #778899; }\n", encoding="utf-8")
            (tokens_dir / "index.css").write_text(
                "/* @import './commented.css'; */\n"
                "@import './active.css';\n"
                "@import './mismatched.css\";\n",
                encoding="utf-8",
            )
            decls, _, _ = gd._collect_base_decls(desktop)
            names = {d.name for d in decls}
            self.assertIn("--ok", names)
            self.assertNotIn("--commented", names)
            self.assertNotIn("--mismatch", names)

            (tokens_dir / "index.css").write_text("@import './../../secret.css';\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                gd._collect_base_decls(desktop)

            outside = root / "outside.css"
            outside.write_text(":root { --outside: #abcdef; }\n", encoding="utf-8")
            os.symlink(outside, tokens_dir / "escape.css")
            (tokens_dir / "index.css").write_text("@import './escape.css';\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                gd._collect_base_decls(desktop)

    def test_write_files_rejects_symlink_and_writes_atomically(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-write-files-") as tmp:
            root = Path(tmp).resolve()
            out = root / "out"
            layout = gd.layout_for_out(out)
            victim = root / "victim.txt"
            victim.write_bytes(b"KEEP")
            link = out / "tokens" / "generated.rs"
            link.parent.mkdir(parents=True)
            os.symlink(victim, link)
            with self.assertRaises(OSError):
                gd.write_files({link: b"CLOBBER"}, layout)
            self.assertEqual(victim.read_bytes(), b"KEEP")
            self.assertEqual([p.name for p in link.parent.iterdir()], ["generated.rs"])

            dangling_target = root / "absent.txt"
            dangling = out / "tokens" / "dangling.rs"
            os.symlink(dangling_target, dangling)
            with self.assertRaises(OSError):
                gd.write_files({dangling: b"CLOBBER"}, layout)
            self.assertFalse(dangling_target.exists())

            regular = out / "tokens" / "ok.rs"
            gd.write_files({regular: b"v1"}, layout)
            gd.write_files({regular: b"v2"}, layout)
            self.assertEqual(regular.read_bytes(), b"v2")

    def test_store_blob_percent_encodes_hash_in_db_path_and_stays_readonly(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-store-uri-") as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps/desktop"
            desktop.mkdir(parents=True)
            (desktop / "package.json").write_text(
                json.dumps({"dependencies": {"demo": "1.0.0"}}),
                encoding="utf-8",
            )
            store = root / "dir#hash?q"
            store.mkdir(parents=True)
            db_path = store / "index.db"
            conn = sqlite3.connect(db_path)
            conn.execute("CREATE TABLE package_index (key TEXT PRIMARY KEY, data BLOB)")
            conn.execute("CREATE TABLE package_index_alias (key TEXT PRIMARY KEY, target TEXT)")
            conn.execute("INSERT INTO package_index VALUES (?, ?)", ("sha512-abc\tdemo@1.0.0", b"PAYLOAD"))
            conn.commit()
            conn.close()

            resolver = gd.PackageResolver(desktop, [], store)
            try:
                self.assertEqual(resolver._get_store_blob("demo"), b"PAYLOAD")
                self.assertIsNotNone(resolver._store_conn)
                with self.assertRaises(sqlite3.OperationalError):
                    assert resolver._store_conn is not None
                    resolver._store_conn.execute("INSERT INTO package_index VALUES (?, ?)", ("k", b"v"))
            finally:
                resolver.close()
            self.assertFalse((root / "dir").exists())

    def test_extract_icons_validates_variant_identifier(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-icon-variant-") as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps/desktop"
            (desktop / "src/assets").mkdir(parents=True)
            (desktop / "package.json").write_text('{"name": "test"}\n', encoding="utf-8")
            (desktop / "src/assets/a.svg").write_text(
                '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M0 0h1"/></svg>',
                encoding="utf-8",
            )
            resolver = gd.PackageResolver(desktop, [], root / "empty-store")
            try:
                bad_variants = (
                    "A, } pub fn pwn() {}",
                    "",
                    "   ",
                    "1LeadingDigit",
                    "_LeadingUnderscore",
                    "Has-Hyphen",
                    "Has Space",
                    "Has.Dot",
                    "Line1\nLine2",
                    "Foo::Bar",
                )
                for bad in bad_variants:
                    with self.subTest(variant=bad):
                        spec = [{"name": "ok", "variant": bad, "source": "file", "icon": "src/assets/a.svg"}]
                        with self.assertRaisesRegex(ValueError, "invalid icon enum variant"):
                            gd.extract_icons(desktop, resolver, spec)

                for good in ("A", "Valid", "Icon_2", "fooBar_9"):
                    with self.subTest(variant=good):
                        spec = [{"name": "ok", "variant": good, "source": "file", "icon": "src/assets/a.svg"}]
                        out = gd.extract_icons(desktop, resolver, spec)
                        self.assertEqual(out["items"][0]["variant"], good)
            finally:
                resolver.close()

    def test_fmt_f32_rejects_non_finite_values(self) -> None:
        for bad in (float("inf"), float("-inf"), float("nan"), float("-nan")):
            with self.subTest(value=bad):
                with self.assertRaises(ValueError):
                    gd.fmt_f32(bad)
        calc_overflow = gd.eval_css_calc("calc(1e300 * 1e300)")
        if calc_overflow is not None:
            with self.assertRaises(ValueError):
                gd.fmt_f32(calc_overflow[0])
        self.assertEqual(gd.fmt_f32(0.0), "0.0")
        self.assertEqual(gd.fmt_f32(-0.0), "0.0")
        self.assertEqual(gd.fmt_f32(1.5), "1.5")
        self.assertEqual(gd.fmt_f32(12.0), "12.0")
        self.assertEqual(gd.fmt_f32(-2.25), "-2.25")

    def test_export_git_ref_validates_tar_hardlink_against_extract_dir(self) -> None:
        def _run_export(tmp_root: Path, entries: Sequence[tuple[str, bytes | str | None, bytes]]) -> Path:
            def _fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                tar_out = Path(cmd[cmd.index("-o") + 1])
                with tarfile.open(tar_out, "w:") as tf:
                    for name, payload, kind in entries:
                        info = tarfile.TarInfo(name=name)
                        info.type = kind
                        if kind in (tarfile.LNKTYPE, tarfile.SYMTYPE):
                            assert isinstance(payload, str)
                            info.linkname = payload
                            tf.addfile(info)
                        elif kind == tarfile.DIRTYPE:
                            tf.addfile(info)
                        else:
                            assert isinstance(payload, bytes)
                            info.size = len(payload)
                            tf.addfile(info, io.BytesIO(payload))
                return subprocess.CompletedProcess(cmd, 0, "", "")

            with (
                mock.patch.object(gd, "_list_git_archive_paths", return_value=["apps/desktop"]),
                mock.patch.object(gd.subprocess, "run", side_effect=_fake_run),
            ):
                return gd.export_git_ref(tmp_root / "repo", "HEAD", tmp_root)

        with tempfile.TemporaryDirectory(prefix="wings-tar-hardlink-") as tmp:
            root = Path(tmp).resolve()
            # Hardlink from nested directory whose linkname escapes extract_dir (would look safe relative to mpath.parent).
            escape_cases = (
                ("nested_parent_escape", [("apps/desktop/a/b/evil.txt", "../outside.txt", tarfile.LNKTYPE)]),
                ("root_dotdot_escape", [("apps/desktop/sub/evil.txt", "apps/../../outside.txt", tarfile.LNKTYPE)]),
                ("absolute_hardlink", [("apps/desktop/a/abs.txt", "/abs/outside.txt", tarfile.LNKTYPE)]),
                ("escaping_symlink", [("apps/desktop/bad_sym.txt", "../../../outside.txt", tarfile.SYMTYPE)]),
            )
            for label, entries in escape_cases:
                with self.subTest(case=label):
                    case_dir = root / label
                    case_dir.mkdir()
                    with self.assertRaisesRegex(RuntimeError, "Refusing unsafe archive link"):
                        _run_export(case_dir, entries)

            # Valid archive-root-relative hardlink and parent-relative symlink staying within extract_dir.
            ok_dir = root / "valid"
            ok_dir.mkdir()
            extracted = _run_export(
                ok_dir,
                [
                    ("apps/desktop", None, tarfile.DIRTYPE),
                    ("apps/desktop/sub", None, tarfile.DIRTYPE),
                    ("apps/desktop/target.txt", b"hello", tarfile.REGTYPE),
                    ("apps/desktop/sub/hard.txt", "apps/desktop/target.txt", tarfile.LNKTYPE),
                    ("apps/desktop/sub/sym.txt", "../target.txt", tarfile.SYMTYPE),
                ],
            )
            self.assertEqual((extracted / "sub/hard.txt").read_bytes(), b"hello")
            self.assertEqual((extracted / "sub/sym.txt").read_bytes(), b"hello")

    def test_extract_i18n_passes_timeout_120(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-i18n-timeout-") as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps/desktop"
            desktop.mkdir(parents=True)
            (desktop / "package.json").write_text('{"name": "test"}\n', encoding="utf-8")
            resolver = gd.PackageResolver(desktop, [], root / "empty-store")
            fake_proc = subprocess.CompletedProcess(["node"], 0, '{"strings": {}}', "")
            try:
                with (
                    mock.patch.object(gd.shutil, "which", return_value=str(root / "fake-node")),
                    mock.patch.object(gd.subprocess, "run", return_value=fake_proc) as mock_run,
                ):
                    result = gd.extract_i18n(desktop, resolver)
                self.assertEqual(result, {"strings": {}})
                self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 120)
            finally:
                resolver.close()

    def test_store_blob_escapes_like_wildcards(self) -> None:
        with tempfile.TemporaryDirectory(prefix="wings-store-like-") as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps/desktop"
            desktop.mkdir(parents=True)
            (desktop / "package.json").write_text(
                json.dumps(
                    {
                        "dependencies": {
                            "pkg_a": "1.0.0",
                            "pkg%b": "1.0.0",
                            "pkg\\c": "1.0.0",
                            "pkg\\_d": "1.0.0",
                        }
                    }
                ),
                encoding="utf-8",
            )
            store = root / "store"
            store.mkdir(parents=True)
            db_path = store / "index.db"
            conn = sqlite3.connect(db_path)
            conn.execute("CREATE TABLE package_index (key TEXT PRIMARY KEY, data BLOB)")
            conn.execute("CREATE TABLE package_index_alias (key TEXT PRIMARY KEY, target TEXT)")
            conn.executemany(
                "INSERT INTO package_index VALUES (?, ?)",
                [
                    ("sha512-000\tpkgXa@1.0.0", b"WRONG_UNDERSCORE"),
                    ("sha512-000\tpkgXYZb@1.0.0", b"WRONG_PERCENT"),
                    ("sha512-000\tpkgc@1.0.0", b"WRONG_BACKSLASH"),
                    ("sha512-000\tpkg\\Xd@1.0.0", b"WRONG_BS_UNDERSCORE"),
                    ("sha512-000\tpkg_d@1.0.0", b"WRONG_BS_UNDERSCORE_2"),
                ],
            )
            conn.commit()
            conn.close()

            resolver = gd.PackageResolver(desktop, [], store)
            try:
                for pkg in ("pkg_a", "pkg%b", "pkg\\c", "pkg\\_d"):
                    with self.subTest(phase="decoy_only", pkg=pkg):
                        self.assertIsNone(resolver._get_store_blob(pkg))
            finally:
                resolver.close()

            conn = sqlite3.connect(db_path)
            conn.executemany(
                "INSERT INTO package_index VALUES (?, ?)",
                [
                    ("sha512-zzz\tpkg_a@1.0.0", b"OK_UNDERSCORE"),
                    ("sha512-zzz\tpkg%b@1.0.0", b"OK_PERCENT"),
                    ("sha512-zzz\tpkg\\c@1.0.0", b"OK_BACKSLASH"),
                    ("sha512-zzz\tpkg\\_d@1.0.0", b"OK_BS_UNDERSCORE"),
                ],
            )
            conn.commit()
            conn.close()

            resolver2 = gd.PackageResolver(desktop, [], store)
            try:
                self.assertEqual(resolver2._get_store_blob("pkg_a"), b"OK_UNDERSCORE")
                self.assertEqual(resolver2._get_store_blob("pkg%b"), b"OK_PERCENT")
                self.assertEqual(resolver2._get_store_blob("pkg\\c"), b"OK_BACKSLASH")
                self.assertEqual(resolver2._get_store_blob("pkg\\_d"), b"OK_BS_UNDERSCORE")
            finally:
                resolver2.close()


class DesignFileCommentTests(unittest.TestCase):
    def test_strips_only_design_file_comments_from_svg_brand_assets(self) -> None:
        svg = (
            b'<svg viewBox="0 0 2 2">\n<!-- Figma AbC123, node 1:2; original geometry. -->\n'
            b'<!-- Copyright Example -->\n<rect width="1"/>\n</svg>\n'
        )
        want = b'<svg viewBox="0 0 2 2">\n<!-- Copyright Example -->\n<rect width="1"/>\n</svg>\n'
        self.assertEqual(gd.strip_design_file_comments(svg), want)
        with tempfile.TemporaryDirectory() as td:
            asset = Path(td) / "robot.svg"
            asset.write_bytes(svg)
            self.assertEqual(gd.read_brand_asset(asset), want)
            raw = Path(td) / "robot.png"
            raw.write_bytes(svg)
            self.assertEqual(gd.read_brand_asset(raw), svg)


class ResolveDefaultRefTests(unittest.TestCase):
    def test_reads_manifest_baseline_then_protocol_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            layout = gd.layout_for_repo(root)
            proto = root / "crates" / "wings-protocol" / "src" / "lib.rs"
            proto.parent.mkdir(parents=True)
            proto.write_text('pub const BASELINE_REV: &str = "abcdef1";\n', encoding="utf-8")

            # Custom --desktop never resolves a default ref.
            self.assertIsNone(gd._resolve_default_ref(layout, root, root / "other", True))
            self.assertIsNone(gd._resolve_default_ref(layout, root, root / "other", False))

            # Without design-manifest.json, falls back to BASELINE_REV.
            self.assertEqual(gd._resolve_default_ref(layout, root, gd.DEFAULT_DESKTOP, True), "abcdef1")
            self.assertEqual(gd._resolve_default_ref(layout, root, gd.DEFAULT_DESKTOP, False), "abcdef1")

            # With design-manifest.json, source.baseline wins for both check and write.
            layout.manifest_json.parent.mkdir(parents=True)
            layout.manifest_json.write_text(
                json.dumps({"source": {"baseline": "6ecdb1f"}}), encoding="utf-8"
            )
            self.assertEqual(gd._resolve_default_ref(layout, root, gd.DEFAULT_DESKTOP, True), "6ecdb1f")
            self.assertEqual(gd._resolve_default_ref(layout, root, gd.DEFAULT_DESKTOP, False), "6ecdb1f")


if __name__ == "__main__":
    unittest.main()
