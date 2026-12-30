#!/usr/bin/env python3
"""Permanent regression tests for Python tool hardening."""

from __future__ import annotations

import base64
import binascii
import contextlib
import fcntl
import io
import json
import math
import os
import re
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import warnings
import zlib
from pathlib import Path
from typing import Any, Callable

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_gates  # noqa: E402
import diff_gallery  # noqa: E402
import gen_design  # noqa: E402
import gen_golden_fixture  # noqa: E402


def _run_cli(fn: Callable[[list[str]], int], argv: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = fn(argv)
    return rc, out.getvalue(), err.getvalue()


def _minimal_gallery_report(probes: list[dict[str, Any]]) -> dict[str, Any]:
    return {
        "schema_version": 1, "backend": "stdlib-png", "config": {"max_diff_pct": 1.0, "max_delta_e": 3.0},
        "summary": {
            "total": 1, "passed": 1, "failed": 0, "missing_ref": 0, "missing_wings": 0,
            "missing_both": 0, "size_mismatch": 0, "decode_error": 0,
            "overall_status": "pass", "multi_tolerance": {},
        },
        "triage_queue": [],
        "states": [{
            "id": "state-one", "status": "pass", "surface": "shell", "theme": "dark",
            "description": "", "composite_path": None, "diff_pct": 0.0, "rmse": 0.0,
            "max_probe_delta_e": 0.0, "probes": probes, "reasons": [],
        }],
    }


class _TempDirTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.addCleanup(self._tmp.cleanup)


class DiffGalleryHardeningTests(_TempDirTestCase):
    def test_is_safe_state_id_rejects_traversal_and_invalid(self) -> None:
        bad_ids: list[Any] = [
            "../../pwn", "../escape", ".", "..", "/", "a/b", "/abs",
            "\\", "a\\b", "a\x00b", "\x00", "", None, 123, True, ["ok"],
        ]
        for sid in bad_ids:
            with self.subTest(sid=sid):
                self.assertFalse(diff_gallery._is_safe_state_id(sid))
        for sid in ("portal-dark", "state_01.v2", "chat-empty"):
            with self.subTest(valid=sid):
                self.assertTrue(diff_gallery._is_safe_state_id(sid))

    def test_load_meta_rejects_non_dict_and_unsafe_id(self) -> None:
        meta_dir = self.root / "captures"
        meta_dir.mkdir()
        (self.root / "outside.meta.json").write_text('{"probes": {}}', encoding="utf-8")
        self.assertIsNone(diff_gallery._load_meta(meta_dir, "../outside"))
        self.assertIsNone(diff_gallery._load_meta(meta_dir, "a\x00b"))
        self.assertIsNone(diff_gallery._load_meta(meta_dir, "missing"))

        for payload in ("[]", "123", '"text"', "true", "null", "{bad"):
            (meta_dir / "s.meta.json").write_text(payload, encoding="utf-8")
            with self.subTest(payload=payload):
                self.assertIsNone(diff_gallery._load_meta(meta_dir, "s"))

        (meta_dir / "s.meta.json").write_text('{"theme": "dark"}', encoding="utf-8")
        self.assertEqual(diff_gallery._load_meta(meta_dir, "s"), {"theme": "dark"})

    def test_main_rejects_malformed_states_and_traversal(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "nested" / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "ok.png", 1, 1, b"\x00\x00\x00")
        states = self.root / "states.json"

        bad_payloads = (
            "{not-json", "[]", '{"states": {}}', '{"states": ["not-a-dict"]}',
            '{"states": [{}]}', '{"states": [{"id": "../../pwn"}]}',
            '{"states": [{"id": "a\\\\b"}]}', '{"states": [{"id": ".."}]}',
            '{"states": [{"id": "a\\u0000b"}]}',
        )
        for payload in bad_payloads:
            states.write_text(payload, encoding="utf-8")
            with self.subTest(payload=payload):
                rc, _, stderr = _run_cli(
                    diff_gallery.main,
                    ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(states)],
                )
                self.assertEqual(rc, 1)
                self.assertIn("[diff_gallery] error:", stderr)
        self.assertFalse((self.root / "pwn.png").exists())

    def test_main_ignores_non_dict_meta_and_thresholds(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "ok.png", 1, 1, b"\x10\x20\x30")
        (ref / "ok.meta.json").write_text('["not", "a", "dict"]', encoding="utf-8")
        (wings / "ok.meta.json").write_text('{"counts": "bad", "probes": []}', encoding="utf-8")
        states = self.root / "states.json"
        states.write_text('{"states": [{"id": "ok", "thresholds": "bad"}]}', encoding="utf-8")

        rc, _, stderr = _run_cli(
            diff_gallery.main,
            ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(states)],
        )
        self.assertEqual(rc, 0, stderr)
        report = json.loads((out / "diff-report.json").read_text(encoding="utf-8"))
        self.assertEqual(report["summary"]["passed"], 1)

    def test_finite_float_and_compare_probes_guard_bad_channels(self) -> None:
        for bad in (True, False, None, math.nan, math.inf, -math.inf, "1", [], {}):
            with self.subTest(bad=bad):
                self.assertIsNone(diff_gallery._finite_float(bad))
        self.assertEqual((diff_gallery._finite_float(0), diff_gallery._finite_float(-1.5)), (0.0, -1.5))

        good = {"r": 10, "g": 20, "b": 30, "a": 1.0}
        bad_colors = (
            {**good, "r": math.nan}, {**good, "g": math.inf}, {**good, "b": -math.inf},
            {**good, "r": True}, {**good, "g": False}, {**good, "b": None},
            {**good, "a": None}, {**good, "a": True},
        )
        for bad_col in bad_colors:
            ref_meta = {"probes": {"p": {"found": True, "colors": {"color": bad_col}}}}
            wings_meta = {"probes": {"p": {"found": True, "colors": {"color": good}}}}
            with self.subTest(bad_col=bad_col):
                self.assertEqual(diff_gallery._compare_probes(ref_meta, wings_meta, 3.0), ([], None, 0))
                res_w, worst_w, fail_w = diff_gallery._compare_probes(wings_meta, ref_meta, 3.0)
                self.assertEqual((worst_w, fail_w, len(res_w)), (None, 1, 1))
                self.assertEqual(res_w[0]["status"], "missing_probe")
                self.assertIsNone(res_w[0]["wings_rgba"])

        # Non-finite rect channel drops rect_delta while preserving valid color probe.
        ref_meta = {"probes": {"p": {
            "found": True, "colors": {"color": good, "bad": "nope"},
            "rect": {"x": 1, "y": math.nan, "width": 4, "height": 4},
        }}}
        wings_meta = {"probes": {"p": {
            "found": True, "colors": {"color": good},
            "rect": {"x": 2, "y": 3, "width": 4, "height": 4},
        }}}
        results, worst, failing = diff_gallery._compare_probes(ref_meta, wings_meta, 3.0)
        self.assertEqual((len(results), worst, failing), (1, 0.0, 0))
        self.assertIsNone(results[0]["rect_delta"])

    def test_render_gallery_rgba_swatch_escapes_quotes_and_tags(self) -> None:
        report = _minimal_gallery_report([{
            "probe": "bg", "property": "backgroundColor",
            "ref_rgba": ["1' onmouseover='alert(1)", "<script>evil</script>", '3"<b>', "4&5"],
            "wings_rgba": None, "delta_e": 0.0, "status": "pass",
        }])
        rendered = diff_gallery._render_gallery(report, self.root, embed_images=False)
        match = re.search(r"<tbody>(.*?)</tbody>", rendered, re.S)
        self.assertIsNotNone(match)
        tbody = match.group(1) if match else ""
        self.assertNotIn("onmouseover='", tbody)
        self.assertNotIn("<script>evil</script>", tbody)
        self.assertNotIn("<b>", tbody)
        self.assertIn(
            "style='background:rgba(1&#x27; onmouseover=&#x27;alert(1),&lt;script&gt;evil&lt;/script&gt;,3&quot;&lt;b&gt;,4&amp;5)'",
            tbody,
        )
        self.assertIn("<td>-</td>", tbody)


class PackageResolverHardeningTests(_TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.desktop = self.root / "repo" / "apps" / "desktop"
        self.nm = self.desktop / "node_modules"
        self.nm.mkdir(parents=True)
        self.outside_dir = self.root / "outside"
        self.outside_dir.mkdir()
        self.secret = self.outside_dir / "secret.txt"
        self.secret.write_bytes(b"SECRET")
        self.empty_store = self.root / "empty-pnpm-store"
        (self.desktop / "package.json").write_text(
            json.dumps({"dependencies": {"demo": "1.0.0", "pnpm-pkg": "2.0.0"}}),
            encoding="utf-8",
        )

    def _resolver(self) -> gen_design.PackageResolver:
        res = gen_design.PackageResolver(self.desktop, [], self.empty_store)
        self.addCleanup(res.close)
        return res

    def test_read_package_file_rejects_traversal_abs_backslash_nul_and_symlink_escape(self) -> None:
        pkg = self.nm / "demo"
        (pkg / "icons").mkdir(parents=True)
        (pkg / "package.json").write_text('{"version": "1.0.0"}', encoding="utf-8")
        (pkg / "icons" / "ok.svg").write_bytes(b"<svg/>")
        os.symlink(self.secret, pkg / "icons" / "escape.svg")
        os.symlink(self.outside_dir, pkg / "icons" / "escape_dir")
        os.symlink(pkg / "icons" / "ok.svg", pkg / "icons" / "alias.svg")

        res = self._resolver()
        self.assertEqual((res.read_package_file("demo", "icons/ok.svg"), res.read_package_file("demo", "icons/alias.svg")),
                         ((b"<svg/>", "node_modules:demo/icons/ok.svg"), (b"<svg/>", "node_modules:demo/icons/alias.svg")))
        bad_paths = (
            "../secret.txt", "icons/../../../../outside/secret.txt", "..",
            str(self.secret.resolve()), "/abs/outside.txt", "icons\\ok.svg",
            "..\\secret.txt", "icons/ok.svg\x00.png", "\x00",
            "icons/escape.svg", "icons/escape_dir/secret.txt",
        )
        for rel in bad_paths:
            with self.subTest(rel=rel):
                with self.assertRaises(ValueError):
                    res.read_package_file("demo", rel)
        with self.assertRaises(FileNotFoundError):
            res.read_package_file("demo", "icons/missing.svg")

    def test_read_package_file_allows_pnpm_symlinked_pkg_dir_but_blocks_escape(self) -> None:
        store_pkg = self.nm / ".pnpm" / "pnpm-pkg@2.0.0" / "node_modules" / "pnpm-pkg"
        (store_pkg / "svg").mkdir(parents=True)
        (store_pkg / "package.json").write_text('{"version": "2.0.0"}', encoding="utf-8")
        (store_pkg / "svg" / "check.svg").write_bytes(b"<svg id='c'/>")
        sibling = self.nm / ".pnpm" / "other@1.0.0" / "secret.svg"
        sibling.parent.mkdir(parents=True)
        sibling.write_bytes(b"OTHER")
        os.symlink(sibling, store_pkg / "svg" / "escape_sibling.svg")
        os.symlink(self.secret, store_pkg / "svg" / "escape_outside.svg")
        os.symlink(Path(".pnpm/pnpm-pkg@2.0.0/node_modules/pnpm-pkg"), self.nm / "pnpm-pkg")

        res = self._resolver()
        self.assertEqual(
            res.read_package_file("pnpm-pkg", "svg/check.svg"), (b"<svg id='c'/>", "node_modules:pnpm-pkg/svg/check.svg")
        )
        for bad in ("svg/escape_sibling.svg", "svg/escape_outside.svg", "../pnpm-pkg/svg/check.svg"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    res.read_package_file("pnpm-pkg", bad)


class CaptureReferenceSyntheticPngTests(unittest.TestCase):
    def test_synthetic_png_b64_is_valid_1x1_rgba_png(self) -> None:
        source = (TOOLS_DIR / "capture_reference.mjs").read_text(encoding="utf-8")
        match = re.search(r"const\s+SYNTHETIC_PNG_B64\s*=\s*\n?\s*(['\"])([^'\"]+)\1", source)
        self.assertIsNotNone(match, "SYNTHETIC_PNG_B64 constant not found")
        b64 = match.group(2) if match else ""
        raw = base64.b64decode(b64, validate=True)
        self.assertEqual(base64.b64encode(raw).decode("ascii"), b64)
        self.assertEqual(raw[:8], b"\x89PNG\r\n\x1a\n")

        pos = 8
        chunks: list[tuple[bytes, bytes]] = []
        while pos < len(raw):
            self.assertLessEqual(pos + 12, len(raw), "truncated PNG chunk header")
            length, ctype = struct.unpack(">I4s", raw[pos : pos + 8])
            end = pos + 12 + length
            self.assertLessEqual(end, len(raw), f"truncated PNG chunk {ctype!r}")
            payload = raw[pos + 8 : pos + 8 + length]
            (stored_crc,) = struct.unpack(">I", raw[pos + 8 + length : end])
            self.assertEqual(stored_crc, binascii.crc32(ctype + payload) & 0xFFFFFFFF)
            chunks.append((ctype, payload))
            pos = end

        self.assertEqual(pos, len(raw))
        self.assertGreaterEqual(len(chunks), 3)
        self.assertEqual(chunks[0][0], b"IHDR")
        self.assertEqual(chunks[-1], (b"IEND", b""))
        self.assertEqual(len(chunks[0][1]), 13)
        self.assertEqual(struct.unpack(">IIBBBBB", chunks[0][1]), (1, 1, 8, 6, 0, 0, 0))

        idat = b"".join(payload for ctype, payload in chunks if ctype == b"IDAT")
        self.assertTrue(idat, "missing IDAT chunk")
        decomp = zlib.decompressobj()
        scanline = decomp.decompress(idat) + decomp.flush()
        self.assertTrue(decomp.eof)
        self.assertEqual(decomp.unused_data, b"")
        # Filter byte 0 (None) + 1x1 solid #3b82f6ff RGBA pixel.
        self.assertEqual(scanline, bytes((0, 0x3B, 0x82, 0xF6, 0xFF)))


class CheckGatesHardeningTests(_TempDirTestCase):
    def test_external_names_file_non_utf8_returns_exit_1_cleanly(self) -> None:
        bad = self.root / "names.txt"
        bad.write_bytes(b"valid\n\xff\xfe\n")
        rc, _, stderr = _run_cli(
            check_gates.main, ["--root", str(self.root), "--external-names-file", str(bad)]
        )
        self.assertEqual(rc, 1)
        self.assertIn("failed to read external names file", stderr)
        self.assertNotIn("Traceback", stderr)

    def test_skips_symlinks_and_fifos_and_avoids_double_count(self) -> None:
        repo = self.root / "repo"
        outside = self.root / "outside"
        (repo / "crates" / "wings-ui" / "src").mkdir(parents=True)
        (outside / "ext-crate").mkdir(parents=True)
        (outside / "secret.rs").write_text("pub fn f() { unsafe {} }\n", encoding="utf-8")
        (outside / "ext-crate" / "Cargo.toml").write_text(
            '[package]\nname = "ext"\n[dependencies]\nreqwest = "0.12"\n', encoding="utf-8"
        )
        real_rs = repo / "crates" / "wings-ui" / "src" / "real.rs"
        real_rs.write_text(
            'pub fn a() { div().id("modal").absolute(); // wings:allow-absolute: pinned\n}\n',
            encoding="utf-8",
        )
        os.symlink(outside / "secret.rs", repo / "crates" / "wings-ui" / "src" / "escape.rs")
        os.symlink(real_rs, repo / "crates" / "wings-ui" / "src" / "dup.rs")
        os.symlink(outside / "ext-crate", repo / "crates" / "ext-crate")
        os.symlink(outside, repo / "docs")
        os.symlink(outside / "ext-crate" / "Cargo.toml", repo / "crates" / "wings-ui" / "Cargo.toml")
        os.mkfifo(repo / "crates" / "wings-ui" / "src" / "pipe.rs")

        report = check_gates.run_checks(repo)
        self.assertEqual(report["findings"], [])
        self.assertEqual(report["counts"]["files_scanned"], 1)
        self.assertEqual(report["counts"]["allow_absolute"], 1)

    def test_form_feed_desync_string_annotation_and_inner_doc_safety(self) -> None:
        plat = self.root / "crates" / "wings-platform" / "src" / "p.rs"
        plat.parent.mkdir(parents=True)
        plat.write_text(
            'pub const S: &str = "\x0c// SAFETY: fake\x0c";\npub fn f() {\n    unsafe {}\n}\n',
            encoding="utf-8",
        )
        inner = self.root / "crates" / "wings-platform" / "src" / "inner.rs"
        inner.write_text(
            "// SAFETY: stale\n//! inner doc\npub fn g() { unsafe {} }\n", encoding="utf-8"
        )
        ui = self.root / "crates" / "wings-ui" / "src" / "u.rs"
        ui.parent.mkdir(parents=True)
        ui.write_text(
            'pub fn m() { div().id("modal").child("// wings:allow-absolute: fake").absolute(); }\n'
            'pub fn d() {\n    /// // wings:allow-absolute: doc\n    div().id("modal").absolute();\n}\n'
            + 'pub const X: &str = "a\u2028b";\n',
            encoding="utf-8",
        )
        report = check_gates.run_checks(self.root)
        r6 = [f for f in report["findings"] if f["rule"] == "R6" and f["severity"] == "ERROR"]
        r1 = [f for f in report["findings"] if f["rule"] == "R1" and f["severity"] == "ERROR"]
        self.assertEqual(len(r6), 2, r6)
        self.assertEqual(len(r1), 2, r1)
        self.assertEqual(report["counts"]["allow_absolute"], 0)
        self.assertEqual(len(check_gates.scan_rust("a\x0cb\u2028c\n").lines), 1)


class DiffGalleryExtraHardeningTests(_TempDirTestCase):
    @staticmethod
    def _png_chunk(ctype: bytes, payload: bytes) -> bytes:
        crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + ctype + payload + struct.pack(">I", crc)

    def test_cli_rejects_non_finite_negative_and_bad_channel_tol_without_mkdir(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "no-create"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "a.png", 1, 1, b"\x00\x00\x00")
        bad_flags = (
            ["--max-diff-pct", "nan"], ["--max-diff-pct", "inf"], ["--max-diff-pct", "-0.1"],
            ["--max-delta-e", "nan"], ["--heatmap-gain", "nan"], ["--heatmap-gain", "-1"],
            ["--channel-tolerance", "-1"], ["--channel-tolerance", "256"],
        )
        for extra in bad_flags:
            with self.subTest(extra=extra):
                rc, _, stderr = _run_cli(
                    diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out), *extra]
                )
                self.assertEqual(rc, 1)
                self.assertIn("[diff_gallery] error:", stderr)
                self.assertFalse(out.exists())

    def test_states_thresholds_assertions_and_extreme_probe_overflow(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "a.png", 1, 1, b"\x00\x00\x00")
        states = self.root / "states.json"
        for payload in (
            '{"states": [{"id": "a", "thresholds": {"max_diff_pct": "bad"}}]}',
            '{"states": [{"id": "a", "thresholds": {"max_diff_pct": true}}]}',
            '{"states": [{"id": "a", "thresholds": {"max_diff_pct": -1}}]}',
            '{"states": [{"id": "a", "thresholds": {"max_diff_pct": NaN}}]}',
            '{"states": [{"id": "a", "thresholds": {"max_delta_e": Infinity}}]}',
        ):
            states.write_text(payload, encoding="utf-8")
            with self.subTest(payload=payload):
                rc, _, stderr = _run_cli(
                    diff_gallery.main,
                    ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(states)],
                )
                self.assertEqual(rc, 1)
                self.assertIn("[diff_gallery] error:", stderr)

        states.write_text('{"states": [{"id": "a", "description": 123}]}', encoding="utf-8")
        (ref / "a.meta.json").write_text('{"counts": {"assertions_failed": "nope"}}', encoding="utf-8")
        (wings / "a.meta.json").write_text('{"counts": {"assertions_failed": true}}', encoding="utf-8")
        rc, _, stderr = _run_cli(
            diff_gallery.main,
            ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(states)],
        )
        self.assertEqual(rc, 0, stderr)

        # Extreme finite float overflow drops probe and rect_delta instead of emitting inf.
        ref_m = {"probes": {"p": {"found": True, "colors": {"c": {"r": 0, "g": 0, "b": 0, "a": 1e308}}}}}
        wings_m = {"probes": {"p": {"found": True, "colors": {"c": {"r": 0, "g": 0, "b": 0, "a": -1e308}}}}}
        self.assertEqual(diff_gallery._compare_probes(ref_m, wings_m, 3.0), ([], None, 0))

    def test_stdlib_png_rejects_empty_truncated_and_huge_and_drops_stale_composite(self) -> None:
        bad_pngs = {
            "zero": (
                diff_gallery.PNG_SIG
                + self._png_chunk(b"IHDR", struct.pack(">IIBBBBB", 0, 0, 8, 2, 0, 0, 0))
                + self._png_chunk(b"IDAT", zlib.compress(b""))
                + self._png_chunk(b"IEND", b"")
            ),
            "trunc_hdr": diff_gallery.PNG_SIG + b"\x00\x00",
            "trunc_len": diff_gallery.PNG_SIG + struct.pack(">I4s", 100, b"IHDR") + b"\x00" * 4,
            "huge": (
                diff_gallery.PNG_SIG
                + self._png_chunk(b"IHDR", struct.pack(">IIBBBBB", 100_000, 100_000, 8, 2, 0, 0, 0))
                + self._png_chunk(b"IDAT", zlib.compress(b""))
                + self._png_chunk(b"IEND", b"")
            ),
            "short_idat": (
                diff_gallery.PNG_SIG
                + self._png_chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 2, 8, 6, 0, 0, 0))
                + self._png_chunk(b"IDAT", zlib.compress(b"\x00\x00"))
                + self._png_chunk(b"IEND", b"")
            ),
        }
        for name, data in bad_pngs.items():
            p = self.root / f"{name}.png"
            p.write_bytes(data)
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    diff_gallery._read_png_stdlib(p)

        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        (out / "composites").mkdir(parents=True)
        ref.mkdir()
        wings.mkdir()
        diff_gallery._write_png_stdlib(ref / "s.png", 1, 1, b"\x00\x00\x00")
        diff_gallery._write_png_stdlib(wings / "s.png", 2, 1, b"\x00" * 6)
        (out / "composites" / "s.png").write_bytes(b"stale")
        with mock.patch.object(diff_gallery, "HAS_PIL_NUMPY", False):
            rc, _, _ = _run_cli(
                diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out)]
            )
        self.assertEqual(rc, 1)
        report = json.loads((out / "diff-report.json").read_text(encoding="utf-8"))
        self.assertEqual(report["states"][0]["status"], "size-mismatch")
        self.assertIsNone(report["states"][0]["composite_path"])

    def test_refuses_symlink_outputs_and_renders_malformed_probe_safely(self) -> None:
        ref, wings = self.root / "ref", self.root / "wings"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "a.png", 1, 1, b"\x00\x00\x00")
        victim = self.root / "victim.txt"
        victim.write_text("KEEP", encoding="utf-8")

        for rel in ("diff-report.json", "gallery.html", "composites/a.png"):
            out = self.root / f"out-{rel.replace('/', '_')}"
            (out / "composites").mkdir(parents=True)
            os.symlink(victim, out / rel)
            with self.subTest(rel=rel):
                rc, _, stderr = _run_cli(
                    diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out)]
                )
                self.assertEqual(rc, 1)
                self.assertIn("[diff_gallery] error:", stderr)
                self.assertEqual(victim.read_text(encoding="utf-8"), "KEEP")

        rep = _minimal_gallery_report([{"probe": "p", "ref_rgba": [1, 2], "status": "pass"}])
        rep["states"][0]["description"] = 42
        rep["states"][0]["composite_path"] = str(victim)
        rendered = diff_gallery._render_gallery(rep, self.root / "out-diff-report.json", embed_images=False)
        self.assertIn("42", rendered)
        self.assertIn("No composite image available.", rendered)
        self.assertNotIn("KEEP", rendered)

    def test_missing_required_probe_downgrade_and_missing_color_property_fail_gate(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "s1.png", 1, 1, b"\x00\x00\x00")

        ref_meta = {
            "probes": {
                "header": {"found": True, "required": True, "colors": {"bg": {"r": 1, "g": 2, "b": 3, "a": 1.0}}},
                "opt_both": {"found": False, "required": False},
                "opt_absent": {"found": True, "required": False},
            }
        }
        wings_meta = {
            "probes": {
                # Wings attempts to downgrade required=True to False.
                "header": {"found": False, "required": False},
                "opt_both": {"found": False, "required": False},
            }
        }
        (ref / "s1.meta.json").write_text(json.dumps(ref_meta), encoding="utf-8")
        (wings / "s1.meta.json").write_text(json.dumps(wings_meta), encoding="utf-8")

        rc, _, stderr = _run_cli(
            diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--no-embed"]
        )
        self.assertEqual(rc, 1, stderr)
        report = json.loads((out / "diff-report.json").read_text(encoding="utf-8"))
        self.assertEqual(report["summary"]["overall_status"], "fail")
        st = report["states"][0]
        self.assertEqual(st["status"], "fail")
        self.assertEqual(st["failing_probe_count"], 1)
        by_name = {p["probe"]: p for p in st["probes"]}
        self.assertEqual(by_name["header"]["status"], "missing_probe")
        self.assertEqual(by_name["opt_both"]["status"], "skipped_optional")
        self.assertEqual(by_name["opt_absent"]["status"], "skipped_optional")
        self.assertTrue(any("required probe" in r for r in st["reasons"]), st["reasons"])
        self.assertEqual(len(report["triage_queue"]), 1)
        self.assertEqual(
            [p["probe"] for p in report["triage_queue"][0]["failing_probes"]],
            ["header"],
        )

        # Missing color property in wings on a found required probe fails gate and enters triage_queue.
        (ref / "s1.meta.json").write_text(
            json.dumps({"probes": {"card": {"found": True, "colors": {"bg": {"r": 10, "g": 20, "b": 30}}}}}),
            encoding="utf-8",
        )
        (wings / "s1.meta.json").write_text(
            json.dumps({"probes": {"card": {"found": True, "required": False, "colors": {}}}}),
            encoding="utf-8",
        )
        out2 = self.root / "out2"
        rc2, _, stderr2 = _run_cli(
            diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out2), "--no-embed"]
        )
        self.assertEqual(rc2, 1, stderr2)
        rep2 = json.loads((out2 / "diff-report.json").read_text(encoding="utf-8"))
        self.assertEqual(rep2["states"][0]["failing_probe_count"], 1)
        self.assertEqual(rep2["states"][0]["probes"][0]["status"], "missing_probe")
        self.assertEqual(rep2["states"][0]["probes"][0]["property"], "bg")
        self.assertEqual(len(rep2["triage_queue"][0]["failing_probes"]), 1)

    def test_unrounded_diff_pct_delta_e_and_alpha_diff_fail_thresholds(self) -> None:
        # 2 differing pixels on 2880x1800 round diff_pct to 0.0, yet must fail --max-diff-pct 0.
        if diff_gallery.HAS_PIL_NUMPY:
            assert diff_gallery.np is not None and diff_gallery.Image is not None
            ref, wings, out = self.root / "ref_hi", self.root / "wings_hi", self.root / "out_hi"
            ref.mkdir()
            wings.mkdir()
            arr = diff_gallery.np.zeros((1800, 2880, 4), dtype=diff_gallery.np.uint8)
            arr[:, :, 3] = 255
            diff_gallery.Image.fromarray(arr, mode="RGBA").save(ref / "hi.png", compress_level=1)
            arr[0, 0, :3] = 255
            arr[0, 1, :3] = 255
            diff_gallery.Image.fromarray(arr, mode="RGBA").save(wings / "hi.png", compress_level=1)

            rc, _, stderr = _run_cli(
                diff_gallery.main,
                [
                    "--ref", str(ref), "--wings", str(wings), "--out", str(out),
                    "--max-diff-pct", "0", "--channel-tolerance", "0", "--no-embed",
                ],
            )
            self.assertEqual(rc, 1, stderr)
            rep = json.loads((out / "diff-report.json").read_text(encoding="utf-8"))
            st = rep["states"][0]
            self.assertEqual(st["status"], "fail")
            self.assertEqual(st["pixel_diff_count"], 2)
            self.assertEqual(st["diff_pct"], 0.0)
            self.assertNotIn("_diff_pct_raw", st)

        # Stdlib path: 1/3 px = 33.333333...% rounds to 33.3333%, must fail --max-diff-pct 33.3333.
        ref_s, wings_s, out_s = self.root / "ref_s", self.root / "wings_s", self.root / "out_s"
        ref_s.mkdir()
        wings_s.mkdir()
        diff_gallery._write_png_stdlib(ref_s / "s.png", 3, 1, b"\x00" * 9)
        diff_gallery._write_png_stdlib(wings_s / "s.png", 3, 1, b"\xff\x00\x00" + b"\x00" * 6)
        with mock.patch.object(diff_gallery, "HAS_PIL_NUMPY", False):
            rc_s, _, stderr_s = _run_cli(
                diff_gallery.main,
                [
                    "--ref", str(ref_s), "--wings", str(wings_s), "--out", str(out_s),
                    "--max-diff-pct", "33.3333", "--channel-tolerance", "0", "--no-embed",
                ],
            )
        self.assertEqual(rc_s, 1, stderr_s)
        rep_s = json.loads((out_s / "diff-report.json").read_text(encoding="utf-8"))
        self.assertEqual(rep_s["states"][0]["diff_pct"], 33.3333)
        self.assertNotIn("_diff_pct_raw", rep_s["states"][0])

        # Unrounded delta_e and alpha_diff must fail even when their 4-decimal display equals the limit.
        r_val = next(
            r for r in range(1, 256)
            if diff_gallery.delta_e_cie76((0, 0, 0), (r, 0, 0)) > round(diff_gallery.delta_e_cie76((0, 0, 0), (r, 0, 0)), 4)
        )
        rounded_de = round(diff_gallery.delta_e_cie76((0, 0, 0), (r_val, 0, 0)), 4)
        rm = {"probes": {"p": {"found": True, "colors": {"c": {"r": 0, "g": 0, "b": 0, "a": 1.0}}}}}
        wm_de = {"probes": {"p": {"found": True, "colors": {"c": {"r": r_val, "g": 0, "b": 0, "a": 1.0}}}}}
        res_de, worst_de, fail_de = diff_gallery._compare_probes(rm, wm_de, rounded_de)
        self.assertEqual((worst_de, fail_de, res_de[0]["status"]), (rounded_de, 1, "fail"))

        wm_alpha = {"probes": {"p": {"found": True, "colors": {"c": {"r": 0, "g": 0, "b": 0, "a": 0.94996}}}}}
        res_a, _, fail_a = diff_gallery._compare_probes(rm, wm_alpha, 3.0)
        self.assertEqual((res_a[0]["alpha_diff"], fail_a, res_a[0]["status"]), (0.05, 1, "fail"))

    def test_missing_states_file_fails_nonzero(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "a.png", 1, 1, b"\x00\x00\x00")
        for bad_states in (self.root / "does-not-exist.json", self.root):
            with self.subTest(states=bad_states.name):
                rc, _, stderr = _run_cli(
                    diff_gallery.main,
                    ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(bad_states)],
                )
                self.assertEqual(rc, 1)
                self.assertIn("[diff_gallery] error:", stderr)
                self.assertFalse(out.exists())

    def test_rejects_symlink_and_non_regular_input_pngs(self) -> None:
        secret = self.root / "secret.png"
        diff_gallery._write_png_stdlib(secret, 1, 1, b"\xaa\xbb\xcc")
        secret_b64 = base64.b64encode(secret.read_bytes()).decode("ascii")

        # Paired input PNG symlink rejected in both PIL and stdlib modes.
        for use_pil in (True, False):
            if use_pil and not diff_gallery.HAS_PIL_NUMPY:
                continue
            ref = self.root / f"ref_{use_pil}"
            wings = self.root / f"wings_{use_pil}"
            out = self.root / f"out_{use_pil}"
            ref.mkdir()
            wings.mkdir()
            os.symlink(secret, ref / "s1.png")
            diff_gallery._write_png_stdlib(wings / "s1.png", 1, 1, b"\x00\x00\x00")
            with self.subTest(use_pil=use_pil), mock.patch.object(diff_gallery, "HAS_PIL_NUMPY", use_pil):
                rc, _, _ = _run_cli(
                    diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out)]
                )
            self.assertEqual(rc, 1)
            self.assertFalse((out / "composites" / "s1.png").exists())
            rep = json.loads((out / "diff-report.json").read_text(encoding="utf-8"))
            self.assertEqual(rep["states"][0]["status"], "decode-error")
            self.assertIn("symlink", " ".join(rep["states"][0]["reasons"]))
            self.assertNotIn(secret_b64, (out / "gallery.html").read_text(encoding="utf-8"))

        # Single-sided placeholder path also rejects symlinked input PNG without creating composite.
        ref_one, wings_one, out_one = self.root / "ref_one", self.root / "wings_one", self.root / "out_one"
        ref_one.mkdir()
        wings_one.mkdir()
        os.symlink(secret, ref_one / "only.png")
        rc_one, _, _ = _run_cli(
            diff_gallery.main, ["--ref", str(ref_one), "--wings", str(wings_one), "--out", str(out_one)]
        )
        self.assertEqual(rc_one, 1)
        self.assertFalse((out_one / "composites" / "only.png").exists())

        # Direct _read_png_stdlib rejects symlinks and FIFOs without blocking.
        fifo = self.root / "pipe.png"
        os.mkfifo(fifo)
        with self.assertRaises(OSError):
            diff_gallery._read_png_stdlib(ref_one / "only.png")
        with self.assertRaises(OSError):
            diff_gallery._read_png_stdlib(fifo)

    def test_finite_float_huge_int_and_composite_dir_or_oserror(self) -> None:
        self.assertIsNone(diff_gallery._finite_float(10**400))
        self.assertIsNone(diff_gallery._finite_float(-(10**400)))

        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        for d in (ref, wings):
            d.mkdir()
            diff_gallery._write_png_stdlib(d / "s1.png", 1, 1, b"\x00\x00\x00")
        states = self.root / "states.json"
        states.write_text('{"states": [{"id": "s1", "thresholds": {"max_diff_pct": ' + ("9" * 400) + "}}]}", encoding="utf-8")
        rc, _, stderr = _run_cli(
            diff_gallery.main,
            ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--states", str(states)],
        )
        self.assertEqual(rc, 1)
        self.assertIn("[diff_gallery] error:", stderr)

        # Pre-existing directory at composites/<id>.png exits 1 cleanly.
        out_dir = self.root / "out_dir"
        (out_dir / "composites" / "s1.png").mkdir(parents=True)
        rc_d, _, stderr_d = _run_cli(
            diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out_dir)]
        )
        self.assertEqual(rc_d, 1)
        self.assertIn("[diff_gallery] error:", stderr_d)
        self.assertNotIn("Traceback", stderr_d)

        # OSError during _draw_composite_pil also exits 1 cleanly without traceback.
        if diff_gallery.HAS_PIL_NUMPY:
            out_err = self.root / "out_err"
            with mock.patch.object(diff_gallery, "_draw_composite_pil", side_effect=OSError("disk full")):
                rc_e, _, stderr_e = _run_cli(
                    diff_gallery.main, ["--ref", str(ref), "--wings", str(wings), "--out", str(out_err)]
                )
            self.assertEqual(rc_e, 1)
            self.assertIn("[diff_gallery] error:", stderr_e)
            self.assertNotIn("Traceback", stderr_e)

    def test_heatmap_gain_extreme_value_rejected_and_clamped_without_warnings(self) -> None:
        ref, wings, out = self.root / "ref", self.root / "wings", self.root / "out"
        ref.mkdir()
        wings.mkdir()
        diff_gallery._write_png_stdlib(ref / "a.png", 1, 1, b"\x00\x00\x00")
        diff_gallery._write_png_stdlib(wings / "a.png", 1, 1, b"\x01\x00\x00")

        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            rc, _, stderr = _run_cli(
                diff_gallery.main,
                ["--ref", str(ref), "--wings", str(wings), "--out", str(out), "--heatmap-gain", "1e308"],
            )
            self.assertEqual(rc, 1)
            self.assertIn("[diff_gallery] error:", stderr)
            self.assertFalse(out.exists())

            comp = self.root / "comp.png"
            if diff_gallery.HAS_PIL_NUMPY:
                metrics_p, outcome_p = diff_gallery._compare_images_pil(ref / "a.png", wings / "a.png", comp, "a", 0, 1e308)
                self.assertEqual((outcome_p, metrics_p["pixel_diff_count"]), ("matched", 1))
            metrics_s, outcome_s = diff_gallery._compare_images_stdlib(ref / "a.png", wings / "a.png", comp, 0, 1e308)
            self.assertEqual((outcome_s, metrics_s["pixel_diff_count"]), ("matched", 1))
        runtime_warns = [w for w in caught if issubclass(w.category, RuntimeWarning)]
        self.assertEqual(runtime_warns, [])

    def test_probe_required_and_malformed_wings_color_dicts(self) -> None:
        cases = (
            (None, None, True),
            ({"found": True}, {"found": False}, True),
            ({"found": True, "required": False}, None, False),
            ({"found": True, "required": False}, {"found": False}, False),
            ({"found": True, "required": False}, {"found": False, "required": False}, False),
            ({"found": True, "required": False}, {"found": False, "required": True}, True),
            ({"found": True}, {"found": False, "required": False}, True),
            ({"found": True, "required": True}, {"found": False, "required": False}, True),
            (None, {"found": False, "required": False}, False),
            (None, {"found": False}, True),
            (None, {"found": False, "required": True}, True),
        )
        for raw_rp, raw_wp, expected in cases:
            with self.subTest(raw_rp=raw_rp, raw_wp=raw_wp):
                self.assertIs(diff_gallery._probe_required(raw_rp, raw_wp), expected)

        opt_ref = {"probes": {"p": {"found": True, "required": False, "colors": {"bg": {"r": 1, "g": 2, "b": 3}}}}}
        opt_wings = {"probes": {"p": {"found": False}}}
        opt_res, opt_worst, opt_fail = diff_gallery._compare_probes(opt_ref, opt_wings, 3.0)
        self.assertEqual((opt_worst, opt_fail, opt_res[0]["status"]), (None, 0, "skipped_optional"))

        good_ref = {"r": 10, "g": 20, "b": 30, "a": 1.0}
        malformed: tuple[Any, ...] = (
            {},
            {"r": "x"},
            {"r": "x", "g": 20, "b": 30},
            {"r": 10, "g": 20},
            {"r": 10, "g": 20, "b": 30, "a": "x"},
            {"r": 10**400, "g": 20, "b": 30},
            "not-a-dict",
            None,
        )
        for bad_wc in malformed:
            with self.subTest(bad_wc=bad_wc, required=True):
                rm = {"probes": {"card": {"found": True, "colors": {"bg": good_ref}}}}
                wm = {"probes": {"card": {"found": True, "colors": {"bg": bad_wc}}}}
                res, worst, fail = diff_gallery._compare_probes(rm, wm, 3.0)
                self.assertEqual((worst, fail, len(res)), (None, 1, 1))
                self.assertEqual(res[0]["status"], "missing_probe")
                self.assertIsNone(res[0]["wings_rgba"])
            with self.subTest(bad_wc=bad_wc, required=False):
                rm = {"probes": {"card": {"found": True, "required": False, "colors": {"bg": good_ref}}}}
                wm = {"probes": {"card": {"found": True, "colors": {"bg": bad_wc}}}}
                res, worst, fail = diff_gallery._compare_probes(rm, wm, 3.0)
                self.assertEqual((worst, fail, len(res)), (None, 0, 1))
                self.assertEqual(res[0]["status"], "skipped_optional")


class GenGoldenAndRunnerHardeningTests(_TempDirTestCase):
    def test_gen_golden_rejects_symlink_and_dir_and_is_deterministic(self) -> None:
        victim = self.root / "victim.json"
        victim.write_text("KEEP", encoding="utf-8")
        link = self.root / "link.json"
        os.symlink(victim, link)
        dangling = self.root / "dangling.json"
        absent = self.root / "absent.json"
        os.symlink(absent, dangling)
        for target in (link, dangling, self.root):
            with self.subTest(target=target.name):
                rc, _, stderr = _run_cli(gen_golden_fixture.main, ["-o", str(target)])
                self.assertEqual(rc, 1)
                self.assertIn("[gen_golden_fixture] error:", stderr)
        self.assertEqual(victim.read_text(encoding="utf-8"), "KEEP")
        self.assertFalse(absent.exists())

        out1, out2 = self.root / "g1.json", self.root / "g2.json"
        self.assertEqual(_run_cli(gen_golden_fixture.main, ["-o", str(out1)])[0], 0)
        self.assertEqual(_run_cli(gen_golden_fixture.main, ["-o", str(out2)])[0], 0)
        self.assertEqual(out1.read_bytes(), out2.read_bytes())

    def test_run_render_states_rejects_empty_vk_icd_and_symlink_lockfile(self) -> None:
        mini = self.root / "repo"
        (mini / "tools" / "render-states").mkdir(parents=True)
        (mini / "Cargo.lock").write_text("# lock\n", encoding="utf-8")
        script = mini / "tools" / "run-render-states.sh"
        shutil.copy2(TOOLS_DIR / "run-render-states.sh", script)

        r_empty = subprocess.run(["bash", str(script), "--vk-icd="], capture_output=True, text=True, check=False)
        self.assertEqual(r_empty.returncode, 2)

        absent = self.root / "no-create-lock"
        os.symlink(absent, mini / "tools" / "render-states" / "Cargo.lock")
        r_link = subprocess.run(["bash", str(script), "--build-only"], capture_output=True, text=True, check=False)
        self.assertEqual(r_link.returncode, 1)
        self.assertIn("refusing symlink lockfile", r_link.stderr)
        self.assertFalse(absent.exists())

    def _make_runner_sandbox(self, name: str) -> tuple[Path, Path, Path, Path]:
        base = self.root / name
        mini = base / "repo"
        crate = mini / "tools" / "render-states"
        stub_bin = base / "bin"
        target = base / "target"
        crate.mkdir(parents=True)
        stub_bin.mkdir(parents=True)
        target.mkdir(parents=True)
        (mini / "Cargo.lock").write_text("# root-lock\n", encoding="utf-8")
        (crate / "Cargo.toml").write_text('[package]\nname = "wings-render-states"\n', encoding="utf-8")
        script = mini / "tools" / "run-render-states.sh"
        shutil.copy2(TOOLS_DIR / "run-render-states.sh", script)
        # Unwrap systemd-run if present so stub cargo executes directly in-process.
        systemd_stub = stub_bin / "systemd-run"
        systemd_stub.write_text(
            '#!/usr/bin/env bash\nwhile [[ $# -gt 0 && "$1" != "--" ]]; do shift; done\n[[ $# -gt 0 ]] && shift\nexec "$@"\n',
            encoding="utf-8",
        )
        systemd_stub.chmod(0o755)
        return script, crate, stub_bin, target

    @staticmethod
    def _write_exec(path: Path, body: str) -> None:
        path.write_text(body, encoding="utf-8")
        path.chmod(0o755)

    def _wait_until(self, predicate: Callable[[], bool], desc: str, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return
            time.sleep(0.005)
        self.fail(f"timed out waiting for {desc}")

    @staticmethod
    def _runner_env(stub_bin: Path, target: Path, **extra: str) -> dict[str, str]:
        py_dir = str(Path(sys.executable).resolve().parent)
        path_val = os.pathsep.join(dict.fromkeys([str(stub_bin), py_dir, "/usr/bin", "/bin"]))
        return {**os.environ, "PATH": path_val, "CARGO_TARGET_DIR": str(target), **extra}

    def _make_python_hook_stub(self, stub_bin: Path, hook_code: str) -> None:
        real_py = sys.executable
        runner = (
            "import os, sys\n"
            "args = sys.argv[1:]\n"
            "idx = args.index('-c')\n"
            "needle = 'import time\\n'\n"
            "assert needle in args[idx + 1]\n"
            f"args[idx + 1] = args[idx + 1].replace(needle, needle + {hook_code!r} + '\\n', 1)\n"
            f"os.execv({real_py!r}, [{real_py!r}, *args])\n"
        )
        self._write_exec(
            stub_bin / "python3",
            f"#!/usr/bin/env bash\nexec {shlex.quote(real_py)} -B -c {shlex.quote(runner)} \"$@\"\n",
        )

    def _assert_crate_lock_clean(self, crate: Path, *, expect_lock: bool = False) -> None:
        lock = crate / "Cargo.lock"
        self.assertEqual(lock.exists() or lock.is_symlink(), expect_lock, list(crate.iterdir()))
        self.assertEqual(list(crate.glob(".cargo-lock.*")), [])
        self.assertEqual(list(crate.glob(".Cargo.lock.*")), [])

    _STUB_ID_ENV = "_WINGS_TEST_STUB_ID"

    @staticmethod
    def _read_pid(pid_file: Path | None) -> int | None:
        if pid_file is None:
            return None
        try:
            raw = pid_file.read_text(encoding="utf-8").strip()
        except OSError:
            return None
        return int(raw) if raw.isascii() and raw.isdigit() and int(raw) > 1 else None

    @staticmethod
    def _capture_pgid(pid: int | None) -> int | None:
        if pid is None or pid <= 1:
            return None
        try:
            pgid = os.getpgid(pid)
        except OSError:
            return None
        # Stubs run via start_new_session=True (pgid == pid); never escalate to another group.
        return pgid if pgid == pid else None

    @staticmethod
    def _pid_matches_stub(pid: int, stub_id: str) -> bool:
        proc_dir = Path("/proc")
        if not proc_dir.is_dir():
            return True
        expected = os.fsencode(f"{GenGoldenAndRunnerHardeningTests._STUB_ID_ENV}={stub_id}")
        try:
            env_bytes = (proc_dir / str(pid) / "environ").read_bytes()
        except OSError:
            return False
        return expected in env_bytes.split(b"\x00")

    @staticmethod
    def _kill_and_reap_stub(
        pid: int | None,
        pgid: int | None = None,
        *,
        stub_id: str | None = None,
    ) -> bool:
        if pid is None or pid <= 1 or not stub_id:
            return False
        self_pgid = os.getpgrp()
        self_pid = os.getpid()
        if pid == self_pid or pid == self_pgid:
            return False
        if pgid is not None and pgid != pid:
            return False
        pidfd: int | None = None
        if hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal"):
            try:
                pidfd = os.pidfd_open(pid, 0)
            except OSError:
                return False
        signaled = False
        try:
            if (
                GenGoldenAndRunnerHardeningTests._capture_pgid(pid) != pid
                or not GenGoldenAndRunnerHardeningTests._pid_matches_stub(pid, stub_id)
            ):
                return False
            if pidfd is not None:
                try:
                    signal.pidfd_send_signal(pidfd, 0)
                except OSError:
                    return False
            try:
                os.killpg(pid, signal.SIGKILL)
                signaled = True
            except (ProcessLookupError, PermissionError):
                pass
            if pidfd is not None:
                try:
                    signal.pidfd_send_signal(pidfd, signal.SIGKILL)
                    signaled = True
                except (ProcessLookupError, PermissionError):
                    pass
            else:
                try:
                    os.kill(pid, signal.SIGKILL)
                    signaled = True
                except (ProcessLookupError, PermissionError):
                    pass
        finally:
            if pidfd is not None:
                os.close(pidfd)
        if signaled and pid != self_pid:
            try:
                os.waitpid(pid, 0)
            except ChildProcessError:
                pass
        return signaled

    @staticmethod
    def _stop_runner_group(proc: subprocess.Popen[str]) -> bool:
        still_running = proc.poll() is None
        if still_running:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        return still_running

    @staticmethod
    def _pg_alive(pgid: int) -> bool:
        try:
            os.killpg(pgid, 0)
        except (ProcessLookupError, PermissionError):
            return False
        return True

    def _spawn_runner(
        self,
        script: Path,
        env: dict[str, str],
        args: list[str],
        *,
        stop_file: Path | None = None,
        cargo_pid_file: Path | None = None,
        start_new_session: bool = False,
    ) -> subprocess.Popen[str]:
        stub_id = str(cargo_pid_file) if cargo_pid_file is not None else None
        spawn_env = {**env, self._STUB_ID_ENV: stub_id} if stub_id is not None else env
        proc = subprocess.Popen(
            ["bash", str(script), *args],
            env=spawn_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=start_new_session,
        )

        def _cleanup_proc() -> None:
            if stop_file is not None and stop_file.parent.exists():
                stop_file.touch()
            try:
                if start_new_session:
                    still_running = self._stop_runner_group(proc)
                else:
                    still_running = proc.poll() is None
                    if still_running:
                        proc.kill()
                        try:
                            proc.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            pass
                if still_running or (proc.returncode is not None and proc.returncode < 0):
                    stub_pid = self._read_pid(cargo_pid_file)
                    if stub_pid is not None and stub_id is not None:
                        self._kill_and_reap_stub(stub_pid, self._capture_pgid(stub_pid), stub_id=stub_id)
            finally:
                if cargo_pid_file is not None:
                    cargo_pid_file.unlink(missing_ok=True)
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.stderr is not None:
                    proc.stderr.close()

        self.addCleanup(_cleanup_proc)
        return proc

    def test_run_render_states_refuses_symlinks_and_non_regular_lockfiles(self) -> None:
        victim = self.root / "victim-lock"
        victim.write_text("KEEP\n", encoding="utf-8")
        dangling_target = self.root / "dangling-lock-target"

        for name, target_path, expected_msg in (
            ("Cargo.lock", victim, "refusing symlink lockfile"),
            ("Cargo.lock", dangling_target, "refusing symlink lockfile"),
            (".cargo-lock.ctl", victim, "refusing symlink"),
            (".cargo-lock.hold", victim, "refusing symlink"),
            (".cargo-lock.owned", victim, "refusing symlink"),
        ):
            tag = f"sym_{name}_{target_path.name}"
            with self.subTest(case=tag):
                script, crate, stub_bin, target = self._make_runner_sandbox(tag)
                cargo_ran = crate / "cargo-ran"
                self._write_exec(stub_bin / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran))}\n")
                os.symlink(target_path, crate / name)
                res = subprocess.run(
                    ["bash", str(script), "--build-only"],
                    env=self._runner_env(stub_bin, target),
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=10,
                )
                self.assertEqual(res.returncode, 1)
                self.assertIn(expected_msg, res.stderr)
                self.assertFalse(cargo_ran.exists())
                self.assertEqual(victim.read_text(encoding="utf-8"), "KEEP\n")
                self.assertFalse(dangling_target.exists())
                stray = [p for p in crate.glob(".cargo-lock.*") if not p.is_symlink()]
                self.assertEqual(stray, [])

        # Directory at Cargo.lock and FIFO at .cargo-lock.ctl fail cleanly without blocking.
        script_d, crate_d, stub_d, target_d = self._make_runner_sandbox("nonreg_dir")
        (crate_d / "Cargo.lock").mkdir()
        self._write_exec(stub_d / "cargo", "#!/usr/bin/env bash\nexit 0\n")
        res_d = subprocess.run(
            ["bash", str(script_d), "--build-only"],
            env=self._runner_env(stub_d, target_d),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual(res_d.returncode, 1)
        self.assertIn("not a regular file", res_d.stderr)
        self.assertEqual(list(crate_d.glob(".cargo-lock.*")), [])

        script_f, crate_f, stub_f, target_f = self._make_runner_sandbox("nonreg_fifo")
        os.mkfifo(crate_f / ".cargo-lock.ctl")
        self._write_exec(stub_f / "cargo", "#!/usr/bin/env bash\nexit 0\n")
        res_f = subprocess.run(
            ["bash", str(script_f), "--build-only"],
            env=self._runner_env(stub_f, target_f),
            capture_output=True,
            text=True,
            check=False,
            timeout=5,
        )
        self.assertEqual(res_f.returncode, 1)
        self.assertIn("not a regular file", res_f.stderr)

    def test_run_render_states_preserves_preexisting_lockfile_and_cleans_owned(self) -> None:
        # Pre-existing regular Cargo.lock is preserved; control/hold files are cleaned up.
        script, crate, stub_bin, target = self._make_runner_sandbox("preexisting")
        (crate / "Cargo.lock").write_text("# custom-lock\n", encoding="utf-8")
        self._write_exec(stub_bin / "cargo", "#!/usr/bin/env bash\nexit 0\n")
        res = subprocess.run(
            ["bash", str(script), "--build-only"],
            env=self._runner_env(stub_bin, target),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assertEqual((crate / "Cargo.lock").read_text(encoding="utf-8"), "# custom-lock\n")
        self._assert_crate_lock_clean(crate, expect_lock=True)

        # Owned Cargo.lock is copied from root, cleaned up on both success and cargo failure.
        for label, cargo_rc in (("ok", 0), ("fail", 42)):
            with self.subTest(label=label):
                sc, cr, sb, tg = self._make_runner_sandbox(f"owned_{label}")
                seen = cr.parent / "seen.lock"
                self._write_exec(
                    sb / "cargo",
                    f"#!/usr/bin/env bash\ncp {shlex.quote(str(cr / 'Cargo.lock'))} {shlex.quote(str(seen))}\nexit {cargo_rc}\n",
                )
                r = subprocess.run(
                    ["bash", str(sc), "--build-only"],
                    env=self._runner_env(sb, tg),
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=10,
                )
                self.assertEqual((r.returncode, r.stderr), (cargo_rc, ""))
                self.assertEqual(seen.read_text(encoding="utf-8"), "# root-lock\n")
                self._assert_crate_lock_clean(cr, expect_lock=False)

    def test_run_render_states_r2_link_failures_and_existing_regular_file(self) -> None:
        # EPERM on os.link -> fail fast without running cargo or leaving lock artifacts.
        script, crate, stub_bin, target = self._make_runner_sandbox("r2_eperm")
        cargo_ran = crate / "cargo-ran"
        self._make_python_hook_stub(
            stub_bin,
            "def _fail_link(src, dst):\n    raise PermissionError(errno.EPERM, 'Operation not permitted', dst)\nos.link = _fail_link\n",
        )
        self._write_exec(stub_bin / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran))}\n")
        res = subprocess.run(
            ["bash", str(script), "--build-only"],
            env=self._runner_env(stub_bin, target),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual(res.returncode, 1)
        self.assertIn("failed to link lockfile", res.stderr)
        self.assertFalse(cargo_ran.exists())
        self._assert_crate_lock_clean(crate, expect_lock=False)

        # EEXIST when a regular file appeared concurrently -> preserve it and succeed.
        script_b, crate_b, stub_b, target_b = self._make_runner_sandbox("r2_existing")
        self._make_python_hook_stub(
            stub_b,
            "def _race_reg(src, dst):\n"
            "    with open(dst, 'w', encoding='utf-8') as f: f.write('preexisting\\n')\n"
            "    raise FileExistsError(errno.EEXIST, 'File exists', dst)\n"
            "os.link = _race_reg\n",
        )
        self._write_exec(stub_b / "cargo", "#!/usr/bin/env bash\nexit 0\n")
        res_b = subprocess.run(
            ["bash", str(script_b), "--build-only"],
            env=self._runner_env(stub_b, target_b),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual((res_b.returncode, res_b.stderr), (0, ""))
        self.assertEqual((crate_b / "Cargo.lock").read_text(encoding="utf-8"), "preexisting\n")
        self._assert_crate_lock_clean(crate_b, expect_lock=True)

        # EEXIST when target became a directory -> fail fast without running cargo.
        script_c, crate_c, stub_c, target_c = self._make_runner_sandbox("r2_dir")
        cargo_ran_c = crate_c.parent / "cargo-ran"
        self._make_python_hook_stub(
            stub_c,
            "def _race_dir(src, dst):\n"
            "    os.mkdir(dst)\n"
            "    raise FileExistsError(errno.EEXIST, 'File exists', dst)\n"
            "os.link = _race_dir\n",
        )
        self._write_exec(stub_c / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran_c))}\n")
        res_c = subprocess.run(
            ["bash", str(script_c), "--build-only"],
            env=self._runner_env(stub_c, target_c),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual(res_c.returncode, 1)
        self.assertIn("failed to link lockfile", res_c.stderr)
        self.assertFalse(cargo_ran_c.exists())
        self.assertEqual(list(crate_c.glob(".cargo-lock.*")), [])
        self.assertEqual(list(crate_c.glob(".Cargo.lock.*")), [])

        # EEXIST when target became a symlink -> refuse and leave target untouched.
        script_s, crate_s, stub_s, target_s = self._make_runner_sandbox("r2_symlink")
        victim = self.root / "r2-victim"
        victim.write_text("KEEP\n", encoding="utf-8")
        cargo_ran_s = crate_s.parent / "cargo-ran"
        self._make_python_hook_stub(
            stub_s,
            "def _race_sym(src, dst):\n"
            f"    os.symlink({str(victim)!r}, dst)\n"
            "    raise FileExistsError(errno.EEXIST, 'File exists', dst)\n"
            "os.link = _race_sym\n",
        )
        self._write_exec(stub_s / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran_s))}\n")
        res_s = subprocess.run(
            ["bash", str(script_s), "--build-only"],
            env=self._runner_env(stub_s, target_s),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        self.assertEqual(res_s.returncode, 1)
        self.assertIn("refusing symlink lockfile", res_s.stderr)
        self.assertFalse(cargo_ran_s.exists())
        self.assertEqual(victim.read_text(encoding="utf-8"), "KEEP\n")
        self.assertEqual(list(crate_s.glob(".cargo-lock.*")), [])
        self.assertEqual(list(crate_s.glob(".Cargo.lock.*")), [])

    def test_run_render_states_eacces_fails_fast(self) -> None:
        if os.geteuid() == 0:
            self.skipTest("root bypasses read-only directory permissions")
        script, crate, stub_bin, target = self._make_runner_sandbox("eacces")
        cargo_ran = crate.parent / "cargo-ran"
        self._write_exec(stub_bin / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran))}\n")
        crate.chmod(0o555)
        try:
            t0 = time.monotonic()
            res = subprocess.run(
                ["bash", str(script), "--build-only"],
                env=self._runner_env(stub_bin, target),
                capture_output=True,
                text=True,
                check=False,
                timeout=10,
            )
            elapsed = time.monotonic() - t0
        finally:
            crate.chmod(0o755)
        self.assertLess(elapsed, 5.0)
        self.assertEqual(res.returncode, 1)
        self.assertIn("failed to open lockfile", res.stderr)
        self.assertIn("Permission denied", res.stderr)
        self.assertFalse(cargo_ran.exists())

    def test_run_render_states_concurrent_holders_and_sigkill_recovery(self) -> None:
        def write_barrier_cargo(
            bin_dir: Path,
            crate: Path,
            entered: Path,
            release: Path,
            stop: Path,
            pid_file: Path | None = None,
            max_wait_s: int = 60,
        ) -> None:
            lock_q = shlex.quote(str(crate / "Cargo.lock"))
            pid_line = ""
            if pid_file is not None:
                pid_q = shlex.quote(str(pid_file))
                tmp_q = shlex.quote(f"{pid_file}.tmp")
                pid_line = f'printf "%s\\n" "$$" > {tmp_q} && mv -f {tmp_q} {pid_q}\n'
            self._write_exec(
                bin_dir / "cargo",
                "#!/usr/bin/env bash\nset -euo pipefail\n"
                f'[[ -f {lock_q} && "$(cat {lock_q})" == "# root-lock" ]] || exit 91\n'
                f"{pid_line}"
                f": > {shlex.quote(str(entered))}\n"
                "SECONDS=0\n"
                f"while (( SECONDS < {max_wait_s} )) && [[ -d {shlex.quote(str(stop.parent))} && ! -e {shlex.quote(str(release))} && ! -e {shlex.quote(str(stop))} ]]; do sleep 0.01; done\n"
                f"(( SECONDS < {max_wait_s} )) || exit 93\n"
                f'[[ -f {lock_q} && "$(cat {lock_q})" == "# root-lock" ]] || exit 92\n',
            )

        # Two concurrent holders execute simultaneously and keep Cargo.lock until the last exits.
        with self.subTest(scenario="two_concurrent_holders"):
            script, crate, stub_bin, target = self._make_runner_sandbox("concurrent")
            ctrl = crate.parent / "ctrl"
            ctrl.mkdir()
            stop = ctrl / "stop"
            bins, entered, release, pids = [], [], [], []
            for i in (1, 2):
                b = ctrl / f"bin{i}"
                b.mkdir()
                shutil.copy2(stub_bin / "systemd-run", b / "systemd-run")
                e, r, pf = ctrl / f"entered{i}", ctrl / f"release{i}", ctrl / f"cargo{i}.pid"
                write_barrier_cargo(b, crate, e, r, stop, pid_file=pf)
                bins.append(b)
                entered.append(e)
                release.append(r)
                pids.append(pf)
            p1 = self._spawn_runner(
                script,
                self._runner_env(bins[0], target),
                ["--build-only"],
                stop_file=stop,
                cargo_pid_file=pids[0],
                start_new_session=True,
            )
            p2 = self._spawn_runner(
                script,
                self._runner_env(bins[1], target),
                ["--build-only"],
                stop_file=stop,
                cargo_pid_file=pids[1],
                start_new_session=True,
            )
            self._wait_until(lambda: entered[0].exists() and entered[1].exists(), "both holders in cargo concurrently")

            release[0].touch()
            _, err1 = p1.communicate(timeout=10)
            self.assertEqual((p1.returncode, err1), (0, ""))
            self.assertTrue((crate / "Cargo.lock").is_file(), "Cargo.lock removed while peer still running")
            self.assertEqual((crate / "Cargo.lock").read_text(encoding="utf-8"), "# root-lock\n")
            self.assertIsNone(p2.poll())

            release[1].touch()
            _, err2 = p2.communicate(timeout=10)
            self.assertEqual((p2.returncode, err2), (0, ""))
            self._assert_crate_lock_clean(crate, expect_lock=False)

        # SIGKILLed holder while a peer survives: peer finishes and removes Cargo.lock + .cargo-lock.*.
        with self.subTest(scenario="sigkill_with_surviving_peer"):
            script, crate, stub_bin, target = self._make_runner_sandbox("sigkill_peer")
            ctrl = crate.parent / "ctrl"
            ctrl.mkdir()
            stop = ctrl / "stop"
            b1, b2 = ctrl / "b1", ctrl / "b2"
            b1.mkdir()
            b2.mkdir()
            shutil.copy2(stub_bin / "systemd-run", b1 / "systemd-run")
            shutil.copy2(stub_bin / "systemd-run", b2 / "systemd-run")
            e1, r1, e2, r2 = ctrl / "e1", ctrl / "r1", ctrl / "e2", ctrl / "r2"
            pid1, pid2 = ctrl / "cargo1.pid", ctrl / "cargo2.pid"
            write_barrier_cargo(b1, crate, e1, r1, stop, pid_file=pid1)
            write_barrier_cargo(b2, crate, e2, r2, stop, pid_file=pid2)
            p1 = self._spawn_runner(
                script,
                self._runner_env(b1, target),
                ["--build-only"],
                stop_file=stop,
                cargo_pid_file=pid1,
                start_new_session=True,
            )
            p2 = self._spawn_runner(
                script,
                self._runner_env(b2, target),
                ["--build-only"],
                stop_file=stop,
                cargo_pid_file=pid2,
                start_new_session=True,
            )
            cargo1_pid: int | None = None
            cargo1_pgid: int | None = None
            cargo2_pid: int | None = None
            cargo2_pgid: int | None = None
            c1_killed = False
            try:
                self._wait_until(lambda: e1.exists() and e2.exists(), "both holders entered")
                cargo1_pid = self._read_pid(pid1)
                self.assertIsNotNone(cargo1_pid)
                cargo1_pgid = self._capture_pgid(cargo1_pid)
                self.assertIsNotNone(cargo1_pgid)
                self.assertNotIn(cargo1_pgid, (p1.pid, os.getpgrp()))
                cargo2_pid = self._read_pid(pid2)
                cargo2_pgid = self._capture_pgid(cargo2_pid)
                os.killpg(p1.pid, signal.SIGKILL)
                p1.wait(timeout=5)
                self.assertTrue((crate / "Cargo.lock").is_file())

                r2.touch()
                _, err2 = p2.communicate(timeout=10)
                self.assertEqual((p2.returncode, err2), (0, ""))
                self._assert_crate_lock_clean(crate, expect_lock=False)
            finally:
                try:
                    p1_running = self._stop_runner_group(p1)
                    c1_pid: int | None = None
                    if p1_running or (p1.returncode is not None and p1.returncode < 0):
                        c1_pid = cargo1_pid if cargo1_pid is not None else self._read_pid(pid1)
                        c1_pgid = cargo1_pgid if cargo1_pgid is not None else self._capture_pgid(c1_pid)
                        if c1_pid is not None:
                            c1_killed = self._kill_and_reap_stub(c1_pid, c1_pgid, stub_id=str(pid1))
                    p2_running = self._stop_runner_group(p2)
                    c2_pid: int | None = None
                    c2_killed = False
                    if p2_running or (p2.returncode is not None and p2.returncode < 0):
                        c2_pid = cargo2_pid if cargo2_pid is not None else self._read_pid(pid2)
                        c2_pgid = cargo2_pgid if cargo2_pgid is not None else self._capture_pgid(c2_pid)
                        if c2_pid is not None:
                            c2_killed = self._kill_and_reap_stub(c2_pid, c2_pgid, stub_id=str(pid2))
                    if stop.parent.exists():
                        stop.touch()
                    if c1_killed and c1_pid is not None:
                        dead_pgid = c1_pid
                        self._wait_until(lambda: not self._pg_alive(dead_pgid), "sigkill_peer stub cargo exited")
                    if c2_killed and c2_pid is not None:
                        dead_pgid2 = c2_pid
                        self._wait_until(lambda: not self._pg_alive(dead_pgid2), "sigkill_peer peer stub cargo exited")
                finally:
                    pid1.unlink(missing_ok=True)
                    pid2.unlink(missing_ok=True)
            self.assertTrue(c1_killed, "sigkill_peer stub cargo was not active when cleaned up")

        # SIGKILLed solo holder: next runner finishes without hanging and cleans up all leftovers.
        with self.subTest(scenario="sigkill_solo_next_cleans_up"):
            script, crate, stub_bin, target = self._make_runner_sandbox("sigkill_solo")
            ctrl = crate.parent / "ctrl"
            ctrl.mkdir()
            stop, solo_entered, solo_pid = ctrl / "stop", ctrl / "entered", ctrl / "cargo.pid"
            solo_tmp = shlex.quote(f"{solo_pid}.tmp")
            self._write_exec(
                stub_bin / "cargo",
                "#!/usr/bin/env bash\n"
                f'printf "%s\\n" "$$" > {solo_tmp} && mv -f {solo_tmp} {shlex.quote(str(solo_pid))}\n'
                f": > {shlex.quote(str(solo_entered))}\nexec sleep 30\n",
            )
            p1 = self._spawn_runner(
                script,
                self._runner_env(stub_bin, target),
                ["--build-only"],
                stop_file=stop,
                cargo_pid_file=solo_pid,
                start_new_session=True,
            )
            cargo_pid: int | None = None
            cargo_pgid: int | None = None
            c_killed = False
            try:
                self._wait_until(solo_entered.exists, "solo holder entered cargo")
                cargo_pid = self._read_pid(solo_pid)
                self.assertIsNotNone(cargo_pid)
                cargo_pgid = self._capture_pgid(cargo_pid)
                self.assertIsNotNone(cargo_pgid)
                os.killpg(p1.pid, signal.SIGKILL)
                p1.wait(timeout=5)
            finally:
                try:
                    p1_running = self._stop_runner_group(p1)
                    if p1_running or (p1.returncode is not None and p1.returncode < 0):
                        c_pid = cargo_pid if cargo_pid is not None else self._read_pid(solo_pid)
                        c_pgid = cargo_pgid if cargo_pgid is not None else self._capture_pgid(c_pid)
                        if c_pid is not None:
                            c_killed = self._kill_and_reap_stub(c_pid, c_pgid, stub_id=str(solo_pid))
                            if c_killed:
                                dead_solo_pgid = c_pid
                                self._wait_until(
                                    lambda: not self._pg_alive(dead_solo_pgid),
                                    "sigkill_solo stub cargo exited",
                                )
                finally:
                    solo_pid.unlink(missing_ok=True)
            self.assertTrue(c_killed, "sigkill_solo stub cargo was not active when cleaned up")
            self.assertTrue((crate / "Cargo.lock").is_file())
            self.assertTrue((crate / ".cargo-lock.owned").is_file())

            self._write_exec(stub_bin / "cargo", "#!/usr/bin/env bash\nexit 0\n")
            res = subprocess.run(
                ["bash", str(script), "--build-only"],
                env=self._runner_env(stub_bin, target),
                capture_output=True,
                text=True,
                check=False,
                timeout=5,
            )
            self.assertEqual((res.returncode, res.stderr), (0, ""))
            self._assert_crate_lock_clean(crate, expect_lock=False)

    def test_run_render_states_sigterm_timeout_and_cli_forwarding(self) -> None:
        # SIGTERM to the wrapper exits 143 and removes owned Cargo.lock + .cargo-lock.*.
        with self.subTest(scenario="sigterm_cleans_up"):
            script, crate, stub_bin, target = self._make_runner_sandbox("sigterm")
            entered = crate.parent / "entered"
            self._write_exec(
                stub_bin / "cargo",
                f"#!/usr/bin/env bash\n: > {shlex.quote(str(entered))}\nexec sleep 30\n",
            )
            proc = self._spawn_runner(script, self._runner_env(stub_bin, target), ["--build-only"])
            self._wait_until(entered.exists, "holder entered cargo")
            proc.terminate()
            _, err = proc.communicate(timeout=10)
            self.assertEqual((proc.returncode, err), (143, ""))
            self._assert_crate_lock_clean(crate, expect_lock=False)

        # Held exclusive ctl lock triggers a single timeout error without invoking cargo.
        with self.subTest(scenario="ctl_timeout_single_error"):
            script, crate, stub_bin, target = self._make_runner_sandbox("ctl_timeout")
            src = script.read_text(encoding="utf-8")
            self.assertIn("timeout_s: float = 60.0", src)
            script.write_text(src.replace("timeout_s: float = 60.0", "timeout_s: float = 0.08", 1), encoding="utf-8")
            script.chmod(0o755)
            ctl = crate / ".cargo-lock.ctl"
            fd = os.open(ctl, os.O_CREAT | os.O_RDWR, 0o600)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX)
                cargo_ran = crate.parent / "cargo-ran"
                self._write_exec(stub_bin / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran))}\n")
                res = subprocess.run(
                    ["bash", str(script), "--build-only"],
                    env=self._runner_env(stub_bin, target),
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=5,
                )
            finally:
                os.close(fd)
            self.assertEqual(res.returncode, 1)
            self.assertEqual(res.stderr.count("timed out waiting for lock"), 1, res.stderr)
            self.assertFalse(cargo_ran.exists())

        # --no-build never touches Cargo.lock (even a dangling symlink in a read-only dir).
        with self.subTest(scenario="no_build_untouched"):
            script, crate, stub_bin, target = self._make_runner_sandbox("no_build")
            dangling = self.root / "no-build-dangling"
            os.symlink(dangling, crate / "Cargo.lock")
            bin_dir = target / "release"
            bin_dir.mkdir(parents=True)
            argv_log = crate.parent / "bin.argv"
            self._write_exec(
                bin_dir / "wings-render-states",
                f"#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {shlex.quote(str(argv_log))}\nexit 17\n",
            )
            made_ro = os.geteuid() != 0
            if made_ro:
                crate.chmod(0o555)
            try:
                res = subprocess.run(
                    ["bash", str(script), "--no-build", "--", "--state", "demo"],
                    env=self._runner_env(stub_bin, target),
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=5,
                )
            finally:
                if made_ro:
                    crate.chmod(0o755)
            self.assertEqual((res.returncode, res.stderr), (17, ""))
            self.assertEqual(argv_log.read_text(encoding="utf-8").splitlines(), ["--state", "demo"])
            self.assertTrue((crate / "Cargo.lock").is_symlink())
            self.assertFalse(dangling.exists())
            self.assertEqual(list(crate.glob(".cargo-lock.*")), [])

        # systemd-run scope flags, lock cleanup before exec, arg forwarding, and exit-code propagation.
        with self.subTest(scenario="systemd_run_and_exec_forwarding"):
            script, crate, stub_bin, target = self._make_runner_sandbox("systemd_fwd")
            sd_log = crate.parent / "systemd.argv"
            bin_log = crate.parent / "bin.argv"
            self._write_exec(
                stub_bin / "systemd-run",
                "#!/usr/bin/env bash\n"
                f"printf '%s\\n' \"$@\" > {shlex.quote(str(sd_log))}\n"
                'while [[ $# -gt 0 && "$1" != "--" ]]; do shift; done\n'
                '[[ $# -gt 0 ]] && shift\n'
                'exec "$@"\n',
            )
            dbg_bin = target / "debug" / "wings-render-states"
            crate_q = shlex.quote(str(crate))
            self._write_exec(
                stub_bin / "cargo",
                "#!/usr/bin/env bash\nset -euo pipefail\n"
                f"mkdir -p {shlex.quote(str(dbg_bin.parent))}\n"
                f"cat <<'EOF' > {shlex.quote(str(dbg_bin))}\n"
                "#!/usr/bin/env bash\nset -euo pipefail\n"
                f"[[ ! -e {crate_q}/Cargo.lock && ! -e {crate_q}/.cargo-lock.ctl && ! -e {crate_q}/.cargo-lock.hold && ! -e {crate_q}/.cargo-lock.owned ]] || exit 88\n"
                f"printf '%s\\n' \"$@\" > {shlex.quote(str(bin_log))}\n"
                "exit 23\nEOF\n"
                f"chmod +x {shlex.quote(str(dbg_bin))}\n",
            )
            res = subprocess.run(
                ["bash", str(script), "--debug", "--", "--state", "s1"],
                env=self._runner_env(stub_bin, target, WINGS_RENDER_MEMORY_MAX="4G"),
                capture_output=True,
                text=True,
                check=False,
                timeout=10,
            )
            self.assertEqual((res.returncode, res.stderr), (23, ""))
            sd_args = sd_log.read_text(encoding="utf-8").splitlines()
            self.assertEqual(
                sd_args,
                [
                    "--user", "--scope", "--quiet", "-p", "MemoryMax=4G", "--",
                    "cargo", "build", "--manifest-path", str((crate / "Cargo.toml").resolve()), "--offline",
                ],
            )
            self.assertEqual(bin_log.read_text(encoding="utf-8").splitlines(), ["--state", "s1"])
            self._assert_crate_lock_clean(crate, expect_lock=False)

        # Without systemd-run on PATH, cargo is invoked directly with --release.
        with self.subTest(scenario="direct_cargo_without_systemd_run"):
            script, crate, stub_bin, target = self._make_runner_sandbox("no_systemd")
            (stub_bin / "systemd-run").unlink()
            for tool in ("bash", "dirname", "env"):
                resolved = shutil.which(tool)
                assert resolved is not None, f"missing {tool}"
                os.symlink(resolved, stub_bin / tool)
            os.symlink(sys.executable, stub_bin / "python3")
            cargo_log = crate.parent / "cargo.argv"
            self._write_exec(
                stub_bin / "cargo",
                f"#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {shlex.quote(str(cargo_log))}\n",
            )
            env = {**os.environ, "PATH": str(stub_bin), "CARGO_TARGET_DIR": str(target)}
            res = subprocess.run(
                ["bash", str(script), "--build-only", "--release"],
                env=env,
                capture_output=True,
                text=True,
                check=False,
                timeout=10,
            )
            self.assertEqual((res.returncode, res.stderr), (0, ""))
            self.assertEqual(
                cargo_log.read_text(encoding="utf-8").splitlines(),
                ["build", "--manifest-path", str((crate / "Cargo.toml").resolve()), "--offline", "--release"],
            )
            self._assert_crate_lock_clean(crate, expect_lock=False)

    def test_run_render_states_sigterm_during_ctl_close_keeps_peer_lock_and_no_double_close(self) -> None:
        script, crate, stub_bin, target = self._make_runner_sandbox("sigterm_ctl_close")
        src = script.read_text(encoding="utf-8")
        self.assertIn("timeout_s: float = 60.0", src)
        script.write_text(src.replace("timeout_s: float = 60.0", "timeout_s: float = 0.2", 1), encoding="utf-8")
        script.chmod(0o755)

        ctl_path = crate / ".cargo-lock.ctl"
        want_lock = crate.parent / "want-lock"
        peer_locked = crate.parent / "peer-locked"
        ebadf_log = crate.parent / "ebadf-closes"
        cargo_ran = crate.parent / "cargo-ran"
        hook = (
            "_orig_close = os.close\n"
            "_injected = False\n"
            "def _hook_close(fd):\n"
            "    global _injected\n"
            "    is_ctl = False\n"
            "    try:\n"
            "        st = os.fstat(fd)\n"
            f"        cst = os.lstat({str(ctl_path)!r})\n"
            "        is_ctl = (st.st_dev, st.st_ino) == (cst.st_dev, cst.st_ino)\n"
            "    except OSError:\n"
            "        pass\n"
            "    try:\n"
            "        _orig_close(fd)\n"
            "    except OSError as exc:\n"
            "        if exc.errno == errno.EBADF:\n"
            f"            with open({str(ebadf_log)!r}, 'a', encoding='utf-8') as f:\n"
            "                f.write(f'{fd}\\n')\n"
            "        raise\n"
            "    if is_ctl and not _injected:\n"
            "        _injected = True\n"
            f"        with open({str(want_lock)!r}, 'w', encoding='utf-8') as f:\n"
            "            f.write(str(fd))\n"
            "        deadline = time.monotonic() + 5.0\n"
            f"        while not os.path.exists({str(peer_locked)!r}) and time.monotonic() < deadline:\n"
            "            time.sleep(0.005)\n"
            "        os.kill(os.getpid(), signal.SIGTERM)\n"
            "os.close = _hook_close\n"
        )
        self._make_python_hook_stub(stub_bin, hook)
        self._write_exec(stub_bin / "cargo", f"#!/usr/bin/env bash\ntouch {shlex.quote(str(cargo_ran))}\n")

        proc = self._spawn_runner(
            script, self._runner_env(stub_bin, target), ["--build-only"], stop_file=peer_locked
        )
        self._wait_until(want_lock.exists, "runner closed ctl_fd")
        peer_fd = os.open(ctl_path, os.O_RDWR)
        try:
            fcntl.flock(peer_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            ctl_id = (os.fstat(peer_fd).st_dev, os.fstat(peer_fd).st_ino)
            lock_st = (crate / "Cargo.lock").stat()
            lock_id = (lock_st.st_dev, lock_st.st_ino)
            peer_locked.touch()
            _, err = proc.communicate(timeout=10)
            self.assertEqual(proc.returncode, 143, err)
            self.assertIn("timed out waiting for lock", err)
            self.assertTrue(ctl_path.is_file(), "peer .cargo-lock.ctl was unlinked")
            cur_ctl = ctl_path.stat()
            self.assertEqual((cur_ctl.st_dev, cur_ctl.st_ino), ctl_id)
            self.assertTrue((crate / "Cargo.lock").is_file(), "Cargo.lock was unlinked")
            cur_lock = (crate / "Cargo.lock").stat()
            self.assertEqual((cur_lock.st_dev, cur_lock.st_ino), lock_id)
            self.assertEqual((crate / "Cargo.lock").read_text(encoding="utf-8"), "# root-lock\n")
            self.assertTrue((crate / ".cargo-lock.hold").is_file())
            self.assertTrue((crate / ".cargo-lock.owned").is_file())
            self.assertFalse(ebadf_log.exists(), "ctl_fd was double-closed")
            self.assertFalse(cargo_ran.exists(), "cargo spawned after SIGTERM")
        finally:
            os.close(peer_fd)

    def test_run_render_states_popen_oserror_after_signal_returns_signal_exit(self) -> None:
        cases = (
            ("oserror_sigterm", "OSError(errno.EIO, 'boom')", signal.SIGTERM, 128 + signal.SIGTERM, "failed to execute"),
            ("enoent_sigint", "FileNotFoundError(errno.ENOENT, 'missing')", signal.SIGINT, 128 + signal.SIGINT, "command not found"),
            ("eacces_sigterm", "PermissionError(errno.EACCES, 'denied')", signal.SIGTERM, 128 + signal.SIGTERM, "cannot execute"),
            ("oserror_no_sig", "OSError(errno.EIO, 'boom')", 0, 1, "failed to execute"),
            ("enoent_no_sig", "FileNotFoundError(errno.ENOENT, 'missing')", 0, 127, "command not found"),
            ("eacces_no_sig", "PermissionError(errno.EACCES, 'denied')", 0, 126, "cannot execute"),
        )
        for name, exc_expr, sig, expected_rc, expected_err in cases:
            with self.subTest(case=name):
                script, crate, stub_bin, target = self._make_runner_sandbox(f"popen_{name}")
                kill_line = f"    os.kill(os.getpid(), {int(sig)})\n" if sig else ""
                hook = (
                    "def _hook_popen(*_args, **_kwargs):\n"
                    f"{kill_line}"
                    f"    raise {exc_expr}\n"
                    "subprocess.Popen = _hook_popen\n"
                )
                self._make_python_hook_stub(stub_bin, hook)
                res = subprocess.run(
                    ["bash", str(script), "--build-only"],
                    env=self._runner_env(stub_bin, target),
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=10,
                )
                self.assertEqual(res.returncode, expected_rc, res.stderr)
                self.assertIn(expected_err, res.stderr)
                self.assertNotIn("Traceback", res.stderr)
                self._assert_crate_lock_clean(crate, expect_lock=False)

    def test_run_render_states_sighup_and_grandchild_kill_and_gitignore(self) -> None:
        gitignore = (TOOLS_DIR / "render-states" / ".gitignore").read_text(encoding="utf-8").splitlines()
        self.assertIn("/.cargo-lock.*", gitignore)
        self.assertIn("/.Cargo.lock.*", gitignore)

        script, crate, stub_bin, target = self._make_runner_sandbox("sighup_grandchild")
        entered = crate.parent / "entered"
        grand_pid_file = crate.parent / "grand.pid"
        self._write_exec(
            stub_bin / "cargo",
            "#!/usr/bin/env bash\n"
            f"sleep 30 &\necho $! > {shlex.quote(str(grand_pid_file))}\n"
            f": > {shlex.quote(str(entered))}\nwait\n",
        )
        proc = self._spawn_runner(script, self._runner_env(stub_bin, target), ["--build-only"])
        self._wait_until(entered.exists, "holder entered cargo")
        grand_pid = int(grand_pid_file.read_text(encoding="utf-8").strip())
        try:
            proc.send_signal(signal.SIGHUP)
            _, err = proc.communicate(timeout=10)
            self.assertEqual((proc.returncode, err), (129, ""))
            self._assert_crate_lock_clean(crate, expect_lock=False)

            def _grand_gone() -> bool:
                try:
                    os.kill(grand_pid, 0)
                    return False
                except ProcessLookupError:
                    return True

            self._wait_until(_grand_gone, "grandchild exited after SIGHUP", timeout=5.0)
        finally:
            try:
                os.kill(grand_pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

        # A SIGTERM-ignoring grandchild must still be SIGKILLed when the leader exits on SIGTERM.
        script2, crate2, stub_bin2, target2 = self._make_runner_sandbox("sigterm_leader_exit")
        entered2 = crate2.parent / "entered"
        ign_pid_file = crate2.parent / "ignored.pid"
        self._write_exec(
            stub_bin2 / "cargo",
            "#!/usr/bin/env bash\n"
            f"sh -c 'trap \"\" TERM; echo $$ > \"$1\"; exec sleep 30' _ {shlex.quote(str(ign_pid_file))} &\n"
            "SECONDS=0\n"
            f"while (( SECONDS < 30 )) && [[ -d {shlex.quote(str(ign_pid_file.parent))} && ! -s {shlex.quote(str(ign_pid_file))} ]]; do sleep 0.01; done\n"
            "(( SECONDS < 30 )) || exit 93\n"
            "trap 'exit 0' TERM\n"
            f": > {shlex.quote(str(entered2))}\n"
            "sleep 30 &\nwait\n",
        )
        proc2 = self._spawn_runner(script2, self._runner_env(stub_bin2, target2), ["--build-only"])
        self._wait_until(entered2.exists, "leader entered cargo")
        ign_pid = int(ign_pid_file.read_text(encoding="utf-8").strip())
        try:
            proc2.terminate()
            _, err2 = proc2.communicate(timeout=10)
            self.assertEqual((proc2.returncode, err2), (143, ""))
            self._assert_crate_lock_clean(crate2, expect_lock=False)

            def _ign_gone() -> bool:
                try:
                    os.kill(ign_pid, 0)
                    return False
                except ProcessLookupError:
                    return True

            self._wait_until(_ign_gone, "SIGTERM-ignoring grandchild exited after leader exit", timeout=5.0)
        finally:
            try:
                os.kill(ign_pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def test_gen_design_missing_desktop_prints_clean_error(self) -> None:
        missing = str(self.root / "missing-desktop")
        for argv in (["--desktop", missing, "--check"], ["--desktop", missing, "--ref", "HEAD", "--check"]):
            with self.subTest(argv=argv):
                rc, out, err = _run_cli(gen_design.main, argv)
                self.assertEqual(rc, 1)
                self.assertEqual(out, "")
                self.assertNotIn("Traceback", err)
                self.assertEqual(len(err.strip().splitlines()), 1, err)

    def test_mac_build_wings_staging_swap_and_template_sha_checks(self) -> None:
        base = self.root / "mac_build"
        src = base / "src"
        work = base / "work"
        out = base / "out"
        seed = base / "seed"
        tpl = base / "tpl"
        tpl_app = tpl / "Template.app" / "Contents"
        stub_bin = base / "bin"
        iso_home = base / "home"
        for d in (src, work, out, seed, tpl_app / "Helpers", tpl_app / "Resources" / "client-tools", stub_bin, iso_home):
            d.mkdir(parents=True)
        (src / "Cargo.toml").write_text('[workspace.package]\nversion = "1.2.3"\n', encoding="utf-8")
        (seed / "seed-marker").write_text("new-seed\n", encoding="utf-8")
        (tpl_app / "Helpers" / "phoenix-node").write_text("helper-bytes\n", encoding="utf-8")
        (tpl_app / "Resources" / "device-mac.cjs").write_text("bridge-bytes\n", encoding="utf-8")
        (tpl_app / "Resources" / "client-tools" / "tool.txt").write_text("tool-bytes\n", encoding="utf-8")

        real_cp = shutil.which("cp")
        assert real_cp is not None
        self._write_exec(stub_bin / "uname", "#!/usr/bin/env bash\necho Darwin\n")
        self._write_exec(stub_bin / "xcrun", "#!/usr/bin/env bash\necho metal-ok\n")
        self._write_exec(
            stub_bin / "cargo",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            'mkdir -p "$CARGO_TARGET_DIR/aarch64-apple-darwin/release"\n'
            'printf bin > "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/hermes-wings"\n',
        )
        self._write_exec(
            stub_bin / "codesign",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            'if [[ -n "${STUB_MUTATE_PATH:-}" && "$*" == *"--identifier"* ]]; then printf x >> "$STUB_MUTATE_PATH"; fi\n',
        )
        if shutil.which("shasum") is None:
            self._write_exec(
                stub_bin / "shasum",
                f"#!/usr/bin/env bash\nexec {shlex.quote(sys.executable)} -B -c "
                "'import hashlib,sys\nfor p in sys.argv[2:]:\n print(hashlib.sha256(open(p,\"rb\").read()).hexdigest()+\"  \"+p)' \"$@\"\n",
            )
        self._write_exec(
            stub_bin / "cp",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            'if [[ "${STUB_FAIL_SEED_CP:-0}" == "1" && "$*" == *".cargo-stage."* ]]; then exit 1; fi\n'
            f'{shlex.quote(real_cp)} "$@"\n'
            'if [[ "${STUB_CORRUPT_HELPER:-0}" == "1" && "$*" == *"phoenix-node"* ]]; then printf bad > "${@: -1}"; fi\n',
        )

        env = {
            **os.environ,
            "HOME": str(iso_home),
            "PATH": os.pathsep.join([str(stub_bin), "/usr/bin", "/bin"]),
        }
        common = [
            "bash",
            str(TOOLS_DIR / "mac-build-wings.sh"),
            "--src-dir", str(src),
            "--work-dir", str(work),
            "--out-dir", str(out),
            "--cargo-seed", str(seed),
            "--template-dir", str(tpl),
        ]

        # Regular file at CARGO_DIR and APP_DIR is replaced cleanly; release succeeds.
        (work / "cargo").write_text("stale-file\n", encoding="utf-8")
        (out / "Hermes Wings.app").write_text("stale-app-file\n", encoding="utf-8")
        ok = subprocess.run([*common, "--release"], env=env, capture_output=True, text=True, check=False, timeout=15)
        self.assertEqual(ok.returncode, 0, ok.stderr + ok.stdout)
        self.assertEqual((work / "cargo" / "seed-marker").read_text(encoding="utf-8"), "new-seed\n")
        self.assertTrue((out / "Hermes Wings.app").is_dir())
        self.assertEqual(list(work.glob(".cargo-stage.*")), [])

        # Failed --refresh-cargo-seed preserves existing CARGO_DIR and leaves no staging dir.
        (work / "cargo" / "seed-marker").write_text("keep-old\n", encoding="utf-8")
        fail_seed = subprocess.run(
            [*common, "--check-only", "--refresh-cargo-seed"],
            env={**env, "STUB_FAIL_SEED_CP": "1"},
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertNotEqual(fail_seed.returncode, 0)
        self.assertEqual((work / "cargo" / "seed-marker").read_text(encoding="utf-8"), "keep-old\n")
        self.assertEqual(list(work.glob(".cargo-stage.*")), [])

        # Copy-time drift on phoenix-node and sign-time drift on client-tools are caught.
        corrupt = subprocess.run(
            [*common, "--release"],
            env={**env, "STUB_CORRUPT_HELPER": "1"},
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(corrupt.returncode, 1)
        self.assertIn("phoenix-node SHA-256 mismatch against template", corrupt.stderr)

        mutated = out / "Hermes Wings.app" / "Contents" / "Resources" / "client-tools" / "tool.txt"
        drift = subprocess.run(
            [*common, "--release"],
            env={**env, "STUB_MUTATE_PATH": str(mutated)},
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(drift.returncode, 1)
        self.assertIn("client-tools SHA-256 changed during signing", drift.stderr)

    def test_mac_build_wings_fresh_clone_defaults_and_sandbox_host_cache(self) -> None:
        base = self.root / "mac_fresh"
        src = base / "src"
        stub_bin = base / "bin"
        iso_home = base / "home"
        shared_cache = iso_home / ".cache" / "shared-build-cache"
        log_file = base / "calls.log"
        rustup_home = iso_home / ".rustup"
        for d in (src, stub_bin, iso_home, shared_cache, rustup_home):
            d.mkdir(parents=True)
        (src / "Cargo.toml").write_text('[workspace.package]\nversion = "0.2.0"\n', encoding="utf-8")

        self._write_exec(stub_bin / "uname", "#!/usr/bin/env bash\necho Darwin\n")
        self._write_exec(stub_bin / "xcrun", "#!/usr/bin/env bash\necho metal-ok\n")
        self._write_exec(stub_bin / "rustc", "#!/usr/bin/env bash\necho /usr/local/rust\n")
        self._write_exec(
            stub_bin / "cargo",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            f'printf "cargo offline=%s args=%s\\nrustup_home=%s home=%s\\n" "${{CARGO_NET_OFFLINE:-unset}}" "$*" "${{RUSTUP_HOME:-unset}}" "$HOME" >> {shlex.quote(str(log_file))}\n'
            'if [[ "${1:-}" == "build" ]]; then\n'
            '  mkdir -p "$CARGO_TARGET_DIR/aarch64-apple-darwin/release"\n'
            '  printf bin > "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/hermes-wings"\n'
            'fi\n',
        )
        self._write_exec(
            stub_bin / "codesign",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            f'printf "codesign %s\\n" "$*" >> {shlex.quote(str(log_file))}\n'
            'for a in "$@"; do if [[ "$a" == "--deep" ]]; then echo "forbidden --deep" >&2; exit 9; fi; done\n',
        )
        self._write_exec(
            stub_bin / "sandbox-exec",
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            f'printf "sandbox-exec %s\\n" "$*" >> {shlex.quote(str(log_file))}\n',
        )
        if shutil.which("shasum") is None:
            self._write_exec(
                stub_bin / "shasum",
                f"#!/usr/bin/env bash\nexec {shlex.quote(sys.executable)} -B -c "
                "'import hashlib,sys\nfor p in sys.argv[2:]:\n print(hashlib.sha256(open(p,\"rb\").read()).hexdigest()+\"  \"+p)' \"$@\"\n",
            )

        clean_env = {
            k: v for k, v in os.environ.items()
            if not k.startswith("WINGS_") and k not in ("CARGO_NET_OFFLINE", "RUSTUP_HOME")
        }
        clean_env["HOME"] = str(iso_home)
        clean_env["PATH"] = os.pathsep.join([str(stub_bin), "/usr/bin", "/bin"])

        # Default work-dir (<src>/target/mac-build), online cargo, standalone .app without template/helper.
        res = subprocess.run(
            ["bash", str(TOOLS_DIR / "mac-build-wings.sh"), "--src-dir", str(src), "--release"],
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        default_app = src / "target" / "mac-build" / "out" / "Hermes Wings.app"
        self.assertTrue((default_app / "Contents" / "MacOS" / "hermes-wings").is_file())
        self.assertFalse((default_app / "Contents" / "Helpers" / "phoenix-node").exists())
        calls = log_file.read_text(encoding="utf-8")
        self.assertIn("cargo offline=unset args=build --target aarch64-apple-darwin", calls)
        self.assertNotIn("--offline", calls)
        self.assertNotIn("--deep", calls)
        # rustup proxies keep the real toolchain dir while HOME itself stays isolated.
        self.assertIn(f"rustup_home={rustup_home} home={src}/target/mac-build/iso/home", calls)

        # --test pre-fetches online and passes -D HOST_CACHE when --deny-cache-dir is set.
        log_file.write_text("", encoding="utf-8")
        test_res = subprocess.run(
            [
                "bash",
                str(TOOLS_DIR / "mac-build-wings.sh"),
                "--src-dir", str(src),
                "--deny-cache-dir", str(shared_cache),
                "--test",
            ],
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(test_res.returncode, 0, test_res.stderr + test_res.stdout)
        tcalls = log_file.read_text(encoding="utf-8")
        self.assertIn("cargo offline=unset args=fetch --target aarch64-apple-darwin", tcalls)
        self.assertIn(f"-D HOST_CACHE={os.path.realpath(shared_cache)}", tcalls)

        # Partial helper pair and --refresh-cargo-seed without seed fail with clear messages.
        helper = base / "helper"
        helper.write_text("h", encoding="utf-8")
        partial = subprocess.run(
            ["bash", str(TOOLS_DIR / "mac-build-wings.sh"), "--src-dir", str(src), "--helper-bin", str(helper), "--release"],
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(partial.returncode, 1)
        self.assertIn("--device-bridge", partial.stderr)

        no_seed = subprocess.run(
            ["bash", str(TOOLS_DIR / "mac-build-wings.sh"), "--src-dir", str(src), "--refresh-cargo-seed", "--check-only"],
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
            timeout=15,
        )
        self.assertEqual(no_seed.returncode, 1)
        self.assertIn("--cargo-seed", no_seed.stderr)

    def test_mac_build_wings_cleanup_restores_cargo_prev_on_mid_swap_exit(self) -> None:
        script_text = (TOOLS_DIR / "mac-build-wings.sh").read_text(encoding="utf-8")
        match = re.search(
            r"(SHORT_TMP=\"\"\n.*?trap cleanup EXIT\ntrap 'exit 129' HUP\ntrap 'exit 130' INT\ntrap 'exit 143' TERM)",
            script_text,
            re.DOTALL,
        )
        self.assertIsNotNone(match, "cleanup and signal trap block not found in mac-build-wings.sh")
        assert match is not None
        cleanup_block = match.group(1)
        for bash4_tok in ("mapfile", "readarray", "declare -A", "declare -n", "|&", "&>>", "wait -n"):
            self.assertNotIn(bash4_tok, cleanup_block)

        for mode in ("exit_143", "sigterm", "dangling_symlink", "keep_swapped_new"):
            with self.subTest(mode=mode):
                work = self.root / f"mac_cleanup_{mode}"
                stage = work / ".cargo-stage.abc123"
                cargo_dir = work / "cargo"
                stage.mkdir(parents=True)
                prev = stage / "cargo.prev"
                if mode == "dangling_symlink":
                    os.symlink("/nonexistent/cargo-prev-target", prev)
                else:
                    prev.mkdir()
                    (prev / "marker").write_text("warm-seed\n", encoding="utf-8")
                if mode == "keep_swapped_new":
                    cargo_dir.mkdir()
                    (cargo_dir / "marker").write_text("fresh-seed\n", encoding="utf-8")
                trigger = "kill -TERM $$" if mode == "sigterm" else "exit 143"
                harness = (
                    "set -euo pipefail\n"
                    f"CARGO_DIR={shlex.quote(str(cargo_dir))}\n"
                    f"{cleanup_block}\n"
                    f"CARGO_STAGE_ROOT={shlex.quote(str(stage))}\n"
                    f"{trigger}\n"
                )
                res = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, check=False, timeout=10)
                self.assertEqual(res.returncode, 143)
                self.assertFalse(stage.exists() or stage.is_symlink())
                if mode == "dangling_symlink":
                    self.assertTrue(cargo_dir.is_symlink())
                    self.assertEqual(os.readlink(cargo_dir), "/nonexistent/cargo-prev-target")
                elif mode == "keep_swapped_new":
                    self.assertEqual((cargo_dir / "marker").read_text(encoding="utf-8"), "fresh-seed\n")
                else:
                    self.assertEqual((cargo_dir / "marker").read_text(encoding="utf-8"), "warm-seed\n")


def _strip_ps_comments_and_strings(text: str) -> tuple[str, list[tuple[int, str]]]:
    """Strip PS comments and string literals, returning code-only text and (line, ch) bracket tokens."""
    out: list[str] = []
    brackets: list[tuple[int, str]] = []
    i = 0
    n = len(text)
    line = 1

    def scan_code(stop_brace: bool = False) -> None:
        nonlocal i, line
        depth = 0
        while i < n:
            ch = text[i]
            nxt = text[i + 1] if i + 1 < n else ""
            if ch == "\n":
                line += 1
                out.append("\n")
                i += 1
            elif ch == "<" and nxt == "#":
                i += 2
                while i < n:
                    if text[i] == "\n":
                        line += 1
                        out.append("\n")
                        i += 1
                    elif text[i] == "#" and i + 1 < n and text[i + 1] == ">":
                        i += 2
                        break
                    else:
                        i += 1
                out.append(" ")
            elif ch == "#":
                while i < n and text[i] != "\n":
                    i += 1
            elif ch == "'":
                i += 1
                while i < n:
                    if text[i] == "\n":
                        line += 1
                        out.append("\n")
                        i += 1
                    elif text[i] == "'" and i + 1 < n and text[i + 1] == "'":
                        i += 2
                    elif text[i] == "'":
                        i += 1
                        break
                    else:
                        i += 1
                else:
                    raise AssertionError(f"unterminated single-quoted string near line {line}")
                out.append(" '' ")
            elif ch == '"':
                i += 1
                while i < n:
                    c = text[i]
                    if c == "\n":
                        line += 1
                        out.append("\n")
                        i += 1
                    elif c == "`" and i + 1 < n:
                        i += 2
                    elif c == "$" and i + 1 < n and text[i + 1] == "(":
                        out.append(" ")
                        brackets.append((line, "("))
                        i += 2
                        scan_code(stop_brace=True)
                    elif c == '"':
                        i += 1
                        break
                    else:
                        i += 1
                else:
                    raise AssertionError(f"unterminated double-quoted string near line {line}")
                out.append(' "" ')
            else:
                if ch in "([{":
                    brackets.append((line, ch))
                    if stop_brace and ch == "(":
                        depth += 1
                elif ch in ")]}":
                    brackets.append((line, ch))
                    if stop_brace and ch == ")":
                        if depth == 0:
                            out.append(" ")
                            i += 1
                            return
                        depth -= 1
                out.append(ch)
                i += 1

    scan_code()
    return "".join(out), brackets


class WinPackagingScriptsHardeningTests(unittest.TestCase):
    PS_SCRIPTS = ("win-build-wings.ps1", "win-test-manifest.ps1", "win-uninstall-wings.ps1")
    PS7_FORBIDDEN = (
        ("null-coalescing ??", re.compile(r"\?\?=?")),
        ("null-conditional ?.", re.compile(r"\?\.(?=\w)")),
        ("null-conditional ?[", re.compile(r"\?\[")),
        ("pipeline chain &&", re.compile(r"&&")),
        ("pipeline chain ||", re.compile(r"\|\|")),
        ("ternary operator", re.compile(r"\s\?\s+[^:\n]+\s:\s")),
        ("PS6+ OS variable", re.compile(r"\$(?:IsWindows|IsLinux|IsMacOS)\b", re.IGNORECASE)),
        ("PS6+ -AsByteStream", re.compile(r"(?<!\w)-AsByteStream\b", re.IGNORECASE)),
        ("PS6+ utf8NoBOM encoding", re.compile(r"(?<!\$)(?<!\w)utf8NoBOM\b", re.IGNORECASE)),
        ("PS7+ ForEach-Object -Parallel", re.compile(r"(?<!\w)-Parallel\b", re.IGNORECASE)),
        ("PS6+ -AsHashtable", re.compile(r"(?<!\w)-AsHashtable\b", re.IGNORECASE)),
    )

    def _read_script(self, name: str) -> str:
        return (TOOLS_DIR / name).read_text(encoding="utf-8")

    def test_win_ps1_encoding_lf_and_inventory(self) -> None:
        found = sorted(p.name for p in TOOLS_DIR.glob("win-*.ps1"))
        self.assertEqual(found, sorted(self.PS_SCRIPTS))
        for name in self.PS_SCRIPTS:
            with self.subTest(script=name):
                raw = (TOOLS_DIR / name).read_bytes()
                self.assertGreater(len(raw), 0)
                self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"{name} must not have UTF-8 BOM")
                self.assertEqual(raw.count(b"\r"), 0, f"{name} must be LF-only (0 CR/CRLF bytes)")
                self.assertEqual(sum(b > 127 for b in raw), 0, f"{name} must be pure ASCII")
                self.assertTrue(raw.endswith(b"\n"), f"{name} must end with a trailing LF")

    def test_win_ps1_51_syntax_and_help_parity(self) -> None:
        pairs = {"(": ")", "[": "]", "{": "}"}
        for name in self.PS_SCRIPTS:
            with self.subTest(script=name):
                text = self._read_script(name)
                code, brackets = _strip_ps_comments_and_strings(text)
                stack: list[tuple[int, str]] = []
                for lineno, ch in brackets:
                    if ch in pairs:
                        stack.append((lineno, ch))
                    else:
                        self.assertTrue(stack, f"{name}:{lineno}: unmatched {ch}")
                        open_line, open_ch = stack.pop()
                        self.assertEqual(
                            pairs[open_ch], ch, f"{name}:{lineno}: {ch} does not match {open_ch} at line {open_line}"
                        )
                self.assertEqual(stack, [], f"{name}: unclosed delimiters {stack}")

                for label, pattern in self.PS7_FORBIDDEN:
                    self.assertIsNone(pattern.search(code), f"{name} contains forbidden {label}")
                self.assertNotRegex(code, r"(?m)`[ \t]*$", f"{name} should avoid backtick line continuations")

                # PS 5.1 Join-Path accepts at most 2 positional arguments (no -AdditionalChildPath).
                for m in re.finditer(r"\bJoin-Path\b", code, re.IGNORECASE):
                    pos = m.end()
                    depth = 0
                    tokens = 0
                    in_tok = False
                    while pos < len(code):
                        ch = code[pos]
                        if ch == "(":
                            if depth == 0 and not in_tok:
                                tokens += 1
                                in_tok = True
                            depth += 1
                        elif ch == ")":
                            if depth == 0:
                                break
                            depth -= 1
                        elif depth == 0 and ch in "\n;{}|":
                            break
                        elif depth == 0 and ch.isspace():
                            in_tok = False
                        elif depth == 0 and not in_tok:
                            tokens += 1
                            in_tok = True
                        pos += 1
                    stmt = code[m.start():pos]
                    self.assertNotRegex(stmt, r"(?<!\w)-AdditionalChildPath\b", f"{name}: PS6+ Join-Path flag")
                    self.assertLessEqual(tokens, 2, f"{name}: Join-Path has >2 args: {stmt!r}")

                self.assertIn("Set-StrictMode -Version Latest", code)
                self.assertIn("$ErrorActionPreference = 'Stop'", text)
                self.assertIn("[System.PlatformID]::Win32NT", code)

                # A parameter attribute like [Parameter(Mandatory)] also contains ')'.
                help_match = re.match(
                    r"\s*<#(.*?)#>\s*\[CmdletBinding\(\)\]\s*param\s*\((.*?)^\)",
                    text,
                    re.DOTALL | re.MULTILINE,
                )
                self.assertIsNotNone(help_match, f"{name}: missing comment-based help before param()")
                assert help_match is not None
                help_params = re.findall(r"^\.PARAMETER\s+(\w+)\s*$", help_match.group(1), re.MULTILINE)
                decl_params = re.findall(r"\[(?:string|switch)\]\s*\$(\w+)", help_match.group(2))
                self.assertEqual(sorted(help_params), sorted(decl_params), f"{name}: help/param mismatch")

    def test_win_build_wings_wp4_contract(self) -> None:
        text = self._read_script("win-build-wings.ps1")
        self.assertNotIn("until sibling lookup is added", text)
        self.assertNotIn("bootstrap::resolve_webapp_dir", text)
        self.assertIn("bootstrap_paths::resolve_webapp_dir", text)
        self.assertIn("fonts::resolve_fonts_dir", text)

        for param in ("[switch]$IncludeFixtures", "[switch]$Zip", "[string]$ZipPath = ''", "[switch]$Force"):
            self.assertIn(param, text)
        self.assertNotIn("[switch]$IncludeFixtures = $true", text)
        self.assertNotIn("[switch]$Zip = $true", text)

        self.assertIn("$UninstallScriptName = 'win-uninstall-wings.ps1'", text)
        self.assertLess(text.index("$StagedUninstallScript"), text.index("Write-Sha256Sums -StageDir"))

        self.assertIn("if ($IncludeFixtures)", text)
        self.assertRegex(
            text, re.compile(r"if \(\$IncludeFixtures\).*?else \{\s*Remove-PathIfExists -Path \$StagedFixtures", re.DOTALL)
        )

        self.assertIn("*-OFL.txt", text)
        self.assertIn("*-MIT.txt", text)
        self.assertIn("'.ttf'", text)
        self.assertIn("'.otf'", text)
        self.assertNotRegex(text, r"\$_\.Extension\s*-ieq\s*'\.woff2'")
        fonts_dir = TOOLS_DIR.parent / "crates" / "wings-icons" / "assets" / "fonts"
        if fonts_dir.is_dir():
            names = [p.name for p in fonts_dir.iterdir() if p.is_file()]
            kept = [
                n
                for n in names
                if n.lower().endswith((".ttf", ".otf")) or n.endswith(("-OFL.txt", "-MIT.txt"))
            ]
            self.assertTrue(any(n.endswith("-OFL.txt") for n in kept))
            self.assertIn("KaTeX-MIT.txt", kept)
            self.assertEqual(sum(1 for n in kept if n.startswith("KaTeX_") and n.endswith(".ttf")), 9)
            self.assertTrue(any(n.startswith("WingsSans-") and n.endswith(".ttf") for n in kept))
            self.assertFalse(any(n.lower().endswith(".woff2") for n in kept))

        self.assertIn("function Write-PortableZip", text)
        self.assertIn("HermesWings-$pkgVersion-win-x64.zip", text)
        self.assertIn("[System.IO.Compression.ZipFile]::Open", text)
        self.assertIn("[System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile", text)
        self.assertIn("$ZipPath + '.sha256'", text)
        self.assertIn("refusing zip output overlapping -OutDir", text)

        unreg = re.search(r"function Unregister-HermesUrlScheme \{(.*?)\n\}", text, re.DOTALL)
        self.assertIsNotNone(unreg)
        assert unreg is not None
        unreg_body = unreg.group(1)
        self.assertIn("HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION", unreg_body)
        self.assertIn("if (-not $Force)", unreg_body)
        self.assertIn(r"shell\open\command", unreg_body)
        self.assertIn("Test-ProtocolOwnedByExe", unreg_body)
        self.assertLess(unreg_body.index("Test-ProtocolOwnedByExe"), unreg_body.index("Remove-Item -LiteralPath $ProtocolRegPath"))

        smoke = re.search(r"function Invoke-IsolatedSmoke \{(.*?)\n\}", text, re.DOTALL)
        self.assertIsNotNone(smoke)
        assert smoke is not None
        smoke_body = smoke.group(1)
        self.assertNotIn("Start-Process", smoke_body)
        self.assertIn("System.Diagnostics.ProcessStartInfo", smoke_body)
        self.assertIn("UseShellExecute", smoke_body)
        self.assertIn("CreateNoWindow", smoke_body)
        self.assertIn("RedirectStandardOutput", smoke_body)
        self.assertIn("RedirectStandardError", smoke_body)
        self.assertIn("ReadToEndAsync", smoke_body)
        self.assertIn("WaitForExit", smoke_body)
        self.assertIn("$proc.ExitCode", smoke_body)
        self.assertNotIn("& $ExePath", smoke_body)

    def test_win_uninstall_wings_wp4_contract(self) -> None:
        text = self._read_script("win-uninstall-wings.ps1")
        for param in ("[string]$InstallDir = ''", "[string]$AppUserModelId = ''", "[switch]$PurgeData", "[switch]$Force"):
            self.assertIn(param, text)
        self.assertNotRegex(text, r"\[switch\]\$PurgeData\s*=\s*\$true", "-PurgeData must default to false")
        self.assertNotRegex(text, r"\[switch\]\$Force\s*=\s*\$true", "-Force must default to false")

        self.assertIn(r'HKCU:\Software\Classes\$ProtocolScheme', text)
        self.assertIn("Test-ProtocolOwnedByExe", text)
        self.assertIn("[System.IO.Path]::IsPathRooted($cmdExe)", text)
        self.assertIn(r"shell\open\command", text)
        self.assertIn("HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION", text)
        unreg = re.search(r"function Unregister-HermesUrlScheme \{(.*?)\n\}", text, re.DOTALL)
        self.assertIsNotNone(unreg)
        assert unreg is not None
        self.assertLess(
            unreg.group(1).index("Test-ProtocolOwnedByExe"),
            unreg.group(1).index("Remove-Item -LiteralPath $ProtocolRegPath"),
        )

        self.assertIn(r'HKCU:\Software\Classes\AppUserModelId\$Aumid', text)
        self.assertIn("$DefaultAppUserModelId = 'ai.nousresearch.hermes.wings'", text)
        self.assertNotIn("com.nousresearch.hermes", text)
        self.assertIn("$Aumid.Contains('..')", text)

        self.assertIn("if ($PurgeData)", text)
        self.assertIn("[System.IO.FileAttributes]::ReparsePoint", text)
        self.assertIn("HERMES_HOME", text)
        self.assertIn("left shared .hermes data untouched", text)
        self.assertNotRegex(text, r"Remove-(?:Item|PurgeDirectory)[^\n]*\.hermes")


if __name__ == "__main__":
    unittest.main()
