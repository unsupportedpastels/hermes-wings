#!/usr/bin/env python3
"""Unit tests for tools/parity_scan.py."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import parity_scan  # noqa: E402


class ParityScanTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.wings = self.root / "wings"
        self.upstream = self.root / "upstream"
        self.wings.mkdir()
        self.upstream.mkdir()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, base: Path, rel: str, content: str) -> Path:
        path = base / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        return path

    def test_rpc_diff_openrpc_and_ts_calls(self) -> None:
        self.write(
            self.upstream,
            "apps/shared/src/gateway-contract.openrpc.json",
            json.dumps({"methods": [{"name": "session.list"}, {"name": "session.archive"}]}, indent=2),
        )
        self.write(
            self.upstream,
            "apps/desktop/src/client.ts",
            """
            // requestGateway('ignored.comment')
            requestGateway('session.list')
            callMethod(conn, 'cron.trigger')
            request('window.size')
            """,
        )
        self.write(
            self.wings,
            "crates/wings-protocol/src/core.rs",
            """
            pub const M: &str = "session.list";
            pub const N: &str = "session.extra";
            pub const F: &str = "icon.webp";
            #[cfg(test)]
            mod tests {
                const T: &str = "session.archive";
            }
            """,
        )
        self.write(self.wings, "crates/wings-protocol/src/core_tests.rs", 'const X: &str = "cron.trigger";\n')
        self.write(self.wings, "docs/audit/known-gaps-spec.md", "Tracked: `cron.trigger`\n")

        res = parity_scan.run_scan(self.wings, self.upstream)["rpc_diff"]
        self.assertFalse(res["skipped"])
        self.assertEqual(res["counts"], {"openrpc": 2, "upstream": 3, "wings": 2, "matched": 1, "upstream_only": 2, "wings_only": 1})
        self.assertEqual([(r["method"], r["known_gap"]) for r in res["upstream_only"]], [("cron.trigger", True), ("session.archive", False)])
        self.assertEqual([r["method"] for r in res["wings_only"]], ["session.extra"])

    def test_bridge_diff(self) -> None:
        self.write(
            self.upstream,
            "apps/desktop/src/view.tsx",
            """
            window.hermesDesktop?.getVersion()
            window.hermesDesktop?.connections.list()
            window.hermesDesktop?.missingOp()
            """,
        )
        self.write(
            self.wings,
            "crates/wings-app/src/bridge_ops.rs",
            """
            fn dispatch(m: &str) {
                match m {
                    "getVersion" => {}
                    "connections.list" => {}
                    "extraBridgeCall" => {}
                    "WebKitClipboardPermissionRequest" => {}
                    "code" => {}
                    _ => {}
                }
            }
            """,
        )
        self.write(
            self.wings,
            "crates/wings-webview/src/embed/script_stubs.rs",
            'const S: &str = r#"host.init guest.ready const O = { readFileText: () => {} };"#;\n',
        )
        res = parity_scan.run_scan(self.wings, self.upstream)["bridge_diff"]
        self.assertFalse(res["skipped"])
        self.assertEqual([r["method"] for r in res["upstream_only"]], ["missingOp"])
        wings_only = [r["method"] for r in res["wings_only"]]
        self.assertIn("extraBridgeCall", wings_only)
        self.assertIn("readFileText", wings_only)
        self.assertNotIn("code", wings_only)

    def test_unused_i18n_and_icons(self) -> None:
        self.write(
            self.wings,
            "crates/wings-i18n/src/generated.rs",
            """
            pub mod strings {
                pub const USED_KEY: &str = "a";
                pub const TEST_ONLY_KEY: &str = "b";
                pub const UNUSED_KEY: &str = "c";
            }
            """,
        )
        self.write(
            self.wings,
            "crates/wings-icons/src/generated.rs",
            """
            pub enum Icon {
                UsedIcon,
                AliasedIcon,
                UnusedIcon,
            }
            """,
        )
        self.write(
            self.wings,
            "crates/wings-ui/src/lib.rs",
            """
            use wings_icons::generated::Icon as Ic;
            pub fn show() {
                let _ = (strings::USED_KEY, Icon::UsedIcon, Ic::AliasedIcon);
            }
            #[cfg(test)]
            mod tests {
                fn t() { let _ = (strings::TEST_ONLY_KEY, Icon::UnusedIcon); }
            }
            """,
        )
        ua = parity_scan.run_scan(self.wings)["unused_assets"]
        self.assertEqual([r["name"] for r in ua["strings"]["unused"]], ["TEST_ONLY_KEY", "UNUSED_KEY"])
        self.assertEqual(ua["strings"]["unused"][1]["ref"], "crates/wings-i18n/src/generated.rs:5")
        self.assertEqual([r["name"] for r in ua["icons"]["unused"]], ["UnusedIcon"])
        self.assertEqual(ua["icons"]["unused"][0]["ref"], "crates/wings-icons/src/generated.rs:5")

    def test_action_enum_test_only_and_zero_callers(self) -> None:
        self.write(
            self.wings,
            "crates/wings-shell/src/model.rs",
            """
            pub enum DemoAction {
                Used { nested: Vec<u8> },
                Aliased,
                TestOnly,
                Dead,
            }
            pub fn make() -> DemoAction { DemoAction::Used { nested: vec![] } }
            """,
        )
        self.write(
            self.wings,
            "crates/wings-app/src/wire.rs",
            """
            use wings_shell::model::DemoAction as DA;
            pub fn run() { let _ = DA::Aliased; }
            #[cfg(test)]
            mod tests { fn t() { let _ = DemoAction::TestOnly; } }
            """,
        )
        ae = parity_scan.run_scan(self.wings)["action_enums"]
        self.assertEqual(ae["enums_scanned"], 1)
        self.assertEqual(ae["variants_total"], 4)
        self.assertEqual(
            [(r["variant"], r["status"], r["test_refs"]) for r in ae["flagged"]],
            [("TestOnly", "test_only", 1), ("Dead", "zero_callers", 0)],
        )

    def test_upstream_drift_git_log(self) -> None:
        def git(*args: str) -> str:
            r = subprocess.run(["git", "-C", str(self.upstream), *args], capture_output=True, text=True, check=True)
            return r.stdout.strip()

        git("init")
        git("config", "user.name", "Tester")
        git("config", "user.email", "tester@example.com")
        self.write(self.upstream, "apps/desktop/a.ts", "1\n")
        git("add", ".")
        git("commit", "-m", "base")
        base_sha = git("rev-parse", "--short", "HEAD")
        self.write(self.upstream, "docs/note.md", "ignored\n")
        git("add", ".")
        git("commit", "-m", "docs only")
        self.write(self.upstream, "hermes_cli/gateway/g.py", "2\n")
        git("add", ".")
        git("commit", "-m", "gateway change")

        dr = parity_scan.run_scan(self.wings, self.upstream, baseline=base_sha)["upstream_drift"]
        self.assertFalse(dr["skipped"])
        self.assertEqual(dr["commit_count"], 1)
        self.assertEqual(dr["commits"][0]["subject"], "gateway change")

    def test_gpui_footguns_and_cli_exit_codes(self) -> None:
        self.write(
            self.wings,
            "crates/wings-ui/src/footguns.rs",
            """
            pub fn bad(window: &mut Window) {
                let _a = div().hover(|s| s.opacity(1.0));
                let _b = div().id("ok").hover(|s| s.opacity(1.0));
                let mut row = div().id("row");
                row = row.hover(|s| s.opacity(0.5));
                let _c = img(ImageSource::Image(src));
                let _d = img(src).id("img-ok");
                window.request_measured_layout(Style::default(), move |_, _, w, _| {
                    let _ts = w.text_style();
                });
            }
            """,
        )
        self.write(
            self.wings,
            "crates/wings-sidebar/src/orb.rs",
            "pub fn map_src(x: X) { let _ = ImageSource::Image(x); }\n",
        )
        gf = parity_scan.run_scan(self.wings)["gpui_footguns"]
        self.assertEqual(
            gf["counts"]["by_check"],
            {"hover_without_id": 1, "image_source_image": 1, "img_without_id": 1, "measure_closure_text_style": 1},
        )
        self.assertEqual(gf["counts"]["high_confidence"], 4)

        out_path = self.root / "report.md"
        rc_fail = parity_scan.main(["--wings-root", str(self.wings), "--fail-on-gpui-footgun", "--out", str(out_path)])
        self.assertEqual(rc_fail, 1)
        md = out_path.read_text(encoding="utf-8")
        self.assertIn("Skipped (upstream root omitted or missing).", md)
        self.assertIn("hover_without_id", md)

    def test_advisory_on_action_does_not_fail_flag(self) -> None:
        self.write(
            self.wings,
            "crates/wings-app/src/actions.rs",
            """
            pub fn bind(d: Div) -> Div {
                d.on_action(|_: &Act, cx| {
                    if true { return; }
                    let _ = cx;
                })
            }
            """,
        )
        gf = parity_scan.run_scan(self.wings)["gpui_footguns"]
        self.assertEqual(gf["counts"]["high_confidence"], 0)
        self.assertEqual(gf["counts"]["advisory"], 1)
        self.assertEqual(gf["findings"][0]["check"], "on_action_early_return_no_propagate")
        self.assertEqual(parity_scan.main(["--wings-root", str(self.wings), "--fail-on-gpui-footgun"]), 0)

    def test_json_output_is_deterministic_without_upstream(self) -> None:
        self.write(self.wings, "crates/wings-ui/src/lib.rs", "pub fn ok() {}\n")
        cmd = [sys.executable, "-B", str(TOOLS_DIR / "parity_scan.py"), "--wings-root", str(self.wings), "--json"]
        r1 = subprocess.run(cmd, capture_output=True, text=True, check=True)
        r2 = subprocess.run(cmd, capture_output=True, text=True, check=True)
        self.assertEqual(r1.stdout, r2.stdout)
        parsed = json.loads(r1.stdout)
        self.assertFalse(parsed["upstream_present"])
        self.assertTrue(parsed["rpc_diff"]["skipped"])
        self.assertTrue(parsed["bridge_diff"]["skipped"])
        self.assertTrue(parsed["upstream_drift"]["skipped"])


if __name__ == "__main__":
    unittest.main()
