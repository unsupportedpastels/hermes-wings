#!/usr/bin/env python3
"""Tests for tools/convert_px.py."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOL = Path(__file__).resolve().parent / "convert_px.py"
VIEW = "crates/wings-transcript/src/view.rs"
SIDEBAR = "crates/wings-sidebar/src/view.rs"


class ConvertPxTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def write(self, rel: str, text: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def read(self, rel: str) -> str:
        return (self.root / rel).read_text(encoding="utf-8")

    def run_tool(self, *args: str) -> str:
        command = [sys.executable, "-B", str(TOOL), "--root", str(self.root), *args]
        done = subprocess.run(command, check=True, capture_output=True, encoding="utf-8")
        return done.stdout

    def commit(self) -> str:
        git = ["git", "-C", str(self.root), "-c", "user.name=t", "-c", "user.email=t@example.test"]
        subprocess.run([*git, "init", "-q"], check=True)
        subprocess.run([*git, "add", "."], check=True)
        subprocess.run([*git, "commit", "-qm", "reviewed"], check=True)
        return "HEAD"

    def test_sizes_reads_and_fonts_convert_and_a_second_run_changes_nothing(self) -> None:
        self.write(
            SIDEBAR,
            "use gpui::{Bounds, Pixels, div, px};\n"
            "use wings_ui::{Theme, theme::{FONT_BODY, FONT_MONO}};\n"
            "fn view(b: Bounds<Pixels>, n: u8, w: Pixels, t: &Theme) {\n"
            "    let wide = f32::from(b.size.width) + f32::from(w) + f32::from(n);\n"
            "    let all = [b.origin.x, b.origin.y].map(f32::from);\n"
            '    div().w(px(wide)).font_family(FONT_BODY).child("px( f32::from(w)").font_family(FONT_MONO)\n'
            "}\n"
            "#[cfg(test)]\nmod tests {\n    use super::*;\n"
            "    fn check(b: Bounds<Pixels>) { assert_eq!((px(1.0), FONT_BODY), f32::from(b.size.width)); }\n}\n",
        )
        out = self.run_tool()
        text = self.read(SIDEBAR)
        self.assertIn("use gpui::{Bounds, Pixels, div};", text)
        self.assertIn("use wings_ui::scale::{design, px};", text)
        self.assertIn("use wings_ui::{Theme, theme::FONT_MONO};", text)
        self.assertIn("design(b.size.width) + design(w) + f32::from(n)", text)
        self.assertIn("[b.origin.x, b.origin.y].map(design)", text)
        self.assertIn('font_family(wings_ui::faces::body()).child("px( f32::from(w)")', text)
        # Tests keep their code and get back the name they saw through `super::*`.
        self.assertIn("use super::*;\nuse wings_ui::theme::FONT_BODY;", text)
        self.assertIn("assert_eq!((px(1.0), FONT_BODY), f32::from(b.size.width))", text)
        self.assertIn("`faces::signal()` for words (1)", out)
        self.assertIn("rewritten: nothing", self.run_tool())
        self.assertEqual(self.read(SIDEBAR), text)

    def test_a_test_file_keeps_the_names_it_saw_in_its_parent(self) -> None:
        self.write(
            SIDEBAR,
            "use gpui::{div, px};\nuse wings_ui::theme::FONT_BODY;\n"
            "fn view() { div().font_family(FONT_BODY).w(width()) }\n"
            '#[cfg(test)]\n#[path = "view_tests.rs"]\nmod tests;\n',
        )
        tests = "crates/wings-sidebar/src/view_tests.rs"
        self.write(tests, "use super::*;\nfn check() { assert_eq!(font(), FONT_BODY); size(px(1.0)); }\n")
        self.run_tool()
        self.assertNotIn("FONT_BODY", self.read(SIDEBAR))
        self.assertIn("use super::*;\nuse gpui::px;\nuse wings_ui::theme::FONT_BODY;\n", self.read(tests))
        self.assertIn("files changed: 0", self.run_tool())

    def test_choices_come_from_the_reviewed_commit(self) -> None:
        body = (
            "use gpui::{div, px};\n"
            "fn message() { div().id(1).flex().w_full().text_size(%s(SIZE_A)).child(message_text()) }\n"
            "fn stamp() { div().id(2).flex().w_full().text_size(px(SIZE_A)).child(stamp_text()) }\n"
            "fn code() { div().id(3).overflow_hidden().w_full().text_size(px(13.0)).child(code_text()) }\n"
        )
        self.write(VIEW, body % "chat_px")
        rev = self.commit()
        self.write(VIEW, body % "px" + "fn added() { div().text_size(px(9.0)) }\n")
        out = self.run_tool("--reviewed", rev)
        text = self.read(VIEW)
        self.assertIn("text_size(chat_px(SIZE_A)).child(message_text())", text)
        self.assertIn("text_size(px(SIZE_A)).child(stamp_text())", text)
        self.assertIn("text_size(px(13.0)).child(code_text())", text)
        self.assertIn("use wings_ui::scale::{chat_px, px};", text)
        self.assertIn("follow the chat text size (1)\n  " + VIEW + ":5:", out)

    def test_a_reviewed_read_is_repeated_and_a_reviewed_exception_kept(self) -> None:
        body = (
            "use wings_ui::scale::design;\nuse wings_webview::Page;\n"
            "fn sent(b: Bounds<Pixels>) { page.width(f32::from(b.size.width)); }\n"
            "fn drawn(b: Bounds<Pixels>) { self.room = %s(b.size.width); }\n"
        )
        self.write(SIDEBAR, body % "design")
        rev = self.commit()
        self.write(SIDEBAR, body % "f32::from")
        self.assertIn("left for a person: 0", self.run_tool("--reviewed", rev))
        self.assertEqual(self.read(SIDEBAR), body % "design")

    def test_conversation_sizes_scale_and_a_line_height_waits_for_its_text_size(self) -> None:
        self.write(
            VIEW,
            "use gpui::px;\n"
            "fn a() { div().text_size(px(fs::CONVERSATION_TEXT)).line_height(px(lh::CONVERSATION_LINE)) }\n"
            "fn b() { div().text_size(px(SMALL)).line_height(px(lh::CONVERSATION_LINE)) }\n"
            "fn retry_button() { div().text_size(px(SMALL)) }\n",
        )
        out = self.run_tool()
        text = self.read(VIEW)
        self.assertIn("text_size(chat_px(fs::CONVERSATION_TEXT)).line_height(chat_px(lh::", text)
        self.assertIn("text_size(px(SMALL)).line_height(px(lh::CONVERSATION_LINE))", text)
        self.assertIn("follow the chat text size (2)", out)

    def test_unsure_lines_stay_and_are_printed(self) -> None:
        body = (
            "use wings_webview::Layer;\n"
            "const GAP: Pixels = gpui::px(8.0);\n"
            "fn view(ws: &Ws, window: &Window, b: Bounds<Pixels>) {\n"
            "    let a = f32::from(ws.saved);\n"
            "    let c = f32::from(b.size.width);\n"
            "    let d = 2.0 * window.scale_factor();\n"
            "    div().gap_2();\n"
            "}\n"
        )
        self.write(SIDEBAR, body)
        out = self.run_tool()
        self.assertEqual(self.read(SIDEBAR).replace(" px(8.0)", " gpui::px(8.0)").replace("use wings_ui::scale::px;\n", ""), body)
        for reason in ("measured size?", "web page", "device scale", "GPUI size helper", "a constant cannot scale"):
            self.assertIn(reason, out)

    def test_a_name_added_by_hand_gets_its_import(self) -> None:
        self.write(VIEW, "use wings_ui::scale::px;\nfn a() { div().w(px(1.0)).text_size(chat_px(9.0)) }\n")
        self.run_tool()
        self.assertIn("use wings_ui::scale::chat_px;\n", self.read(VIEW))
        self.assertIn("files changed: 0", self.run_tool())


if __name__ == "__main__":
    unittest.main()
