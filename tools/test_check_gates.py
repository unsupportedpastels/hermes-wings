#!/usr/bin/env python3
"""Unit tests for tools/check_gates.py (Gate 1b, rules R1-R10)."""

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

import check_gates  # noqa: E402


class CheckGatesTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, rel: str, content: str) -> Path:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        return path

    def findings_for(
        self,
        rule: str,
        severity: str | None = None,
        config: check_gates.GateConfig | None = None,
    ) -> list[dict[str, object]]:
        report = check_gates.run_checks(self.root, config)
        items = report["findings"]
        assert isinstance(items, list)
        out = [f for f in items if f["rule"] == rule]
        if severity is not None:
            out = [f for f in out if f["severity"] == severity]
        return out

    # --- R1: deferred-overlay ---

    def test_r1_effort_picker_unwrapped_errors(self) -> None:
        self.write(
            "crates/wings-composer/src/effort.rs",
            """
            pub fn render_effort_picker() -> Div {
                div()
                    .id("effort-picker")
                    .absolute()
                    .bottom(px(54.))
                    .left_0()
                    .child("high")
            }
            """,
        )
        errs = self.findings_for("R1", "ERROR")
        self.assertEqual(len(errs), 1)
        self.assertEqual(errs[0]["line"], 5)

    def test_r1_effort_picker_wrapped_in_deferred_passes(self) -> None:
        self.write(
            "crates/wings-composer/src/effort.rs",
            """
            pub fn render_effort_picker() -> impl IntoElement {
                deferred(
                    div()
                        .id("effort-picker")
                        .absolute()
                        .bottom(px(54.))
                        .left_0()
                        .child("high"),
                )
                .with_priority(1)
            }
            """,
        )
        self.assertEqual(self.findings_for("R1"), [])

    def test_r1_variable_wrapped_in_deferred_same_block_passes(self) -> None:
        self.write(
            "crates/wings-composer/src/effort.rs",
            """
            pub fn render_effort_picker() -> impl IntoElement {
                let effort_menu = div()
                    .id("effort-menu")
                    .absolute()
                    .bottom(px(54.));
                deferred(effort_menu).with_priority(1)
            }
            """,
        )
        self.assertEqual(self.findings_for("R1"), [])

    def test_r1_sibling_deferred_does_not_excuse_unwrapped_overlay(self) -> None:
        self.write(
            "crates/wings-composer/src/effort.rs",
            """
            pub fn render_bar() -> impl IntoElement {
                div()
                    .child(deferred(div().id("tooltip").absolute()))
                    .child(div().id("effort-menu").absolute().bottom(px(54.)))
            }
            """,
        )
        errs = self.findings_for("R1", "ERROR")
        self.assertEqual(len(errs), 1)
        self.assertEqual(errs[0]["line"], 5)

    def test_r1_non_overlay_absolute_warns_only(self) -> None:
        self.write(
            "crates/wings-sidebar/src/badge.rs",
            """
            pub fn render_unread_dot() -> Div {
                div().id("unread-dot").absolute().top_0().right_0()
            }
            """,
        )
        self.assertEqual(self.findings_for("R1", "ERROR"), [])
        self.assertEqual(len(self.findings_for("R1", "WARNING")), 1)

    def test_r1_allow_annotation_and_repo_cap(self) -> None:
        lines = []
        for i in range(11):
            lines.append(
                f"pub fn m{i}() {{ div().id(\"modal-{i}\").absolute(); // wings:allow-absolute: pinned {i}\n}}"
            )
        self.write("crates/wings-ui/src/modals.rs", "\n".join(lines))
        report = check_gates.run_checks(self.root)
        counts = report["counts"]
        assert isinstance(counts, dict)
        self.assertEqual(counts["allow_absolute"], 11)
        self.assertEqual(counts["allow_absolute_max"], 10)
        errs = [f for f in report["findings"] if f["rule"] == "R1" and f["severity"] == "ERROR"]
        self.assertEqual(len(errs), 1)

    def test_r1_allow_annotation_requires_reason(self) -> None:
        self.write(
            "crates/wings-ui/src/popover.rs",
            "pub fn f() { div().id(\"popover\").absolute(); // wings:allow-absolute:\n}\n",
        )
        errs = self.findings_for("R1", "ERROR")
        self.assertEqual(len(errs), 1)
        self.assertIn("reason", str(errs[0]["message"]))

    def test_r1_impl_header_and_when_condition_and_test_exemption(self) -> None:
        self.write(
            "crates/wings-composer/src/menu.rs",
            """
            impl Render for EffortMenu {
                fn render(&mut self) -> Div {
                    div().absolute().bottom(px(54.))
                }
            }
            impl Render for Composer {
                fn render(&mut self) -> Div {
                    div().when(self.model_menu_open, |el| el.child(div().absolute()))
                }
            }
            #[cfg(test)]
            mod tests {
                fn helper() { let _ = div().id("modal").absolute(); }
            }
            """,
        )
        self.assertEqual(len(self.findings_for("R1", "ERROR")), 2)

    def test_r1_deferred_layer_and_unwrapped_absolute_variants(self) -> None:
        self.write(
            "crates/wings-composer/src/layer_ok.rs",
            """
            pub fn render_popover() -> impl IntoElement {
                deferred_layer(div().id("popover").absolute().bottom(px(12.)))
            }
            pub fn render_dropdown_var() -> impl IntoElement {
                let menu = div().id("dropdown").absolute().top_0();
                deferred_layer(menu)
            }
            pub fn render_allowed_modal() -> Div {
                div().id("modal").absolute().inset_0() // wings:allow-absolute: pinned scrim
            }
            pub fn render_deferred_dot() -> impl IntoElement {
                deferred_layer(div().id("dot").absolute().top_0().right_0())
            }
            """,
        )
        self.write(
            "crates/wings-composer/src/layer_bad.rs",
            """
            pub fn render_mixed() -> impl IntoElement {
                div()
                    .child(deferred_layer(div().id("tooltip").absolute()))
                    .child(div().id("model-popover").absolute().bottom(px(16.)))
            }
            pub fn render_bare_badge() -> Div {
                div().id("counter-badge").absolute().right_0()
            }
            """,
        )
        errs = self.findings_for("R1", "ERROR")
        warns = self.findings_for("R1", "WARNING")
        self.assertEqual(len(errs), 1)
        self.assertEqual(errs[0]["file"], "crates/wings-composer/src/layer_bad.rs")
        self.assertEqual(errs[0]["line"], 5)
        self.assertEqual(len(warns), 1)
        self.assertEqual(warns[0]["file"], "crates/wings-composer/src/layer_bad.rs")
        self.assertEqual(warns[0]["line"], 8)

    # --- R2: single-transport ---

    def test_r2_forbidden_outside_protocol(self) -> None:
        self.write(
            "crates/wings-ui/src/net.rs",
            "use reqwest::Client;\npub fn go() { transport::start(); }\n",
        )
        self.write(
            "crates/wings-ui/Cargo.toml",
            "[package]\nname = \"wings-ui\"\nversion = \"0.1.0\"\n[dependencies]\nreqwest = \"0.12\"\ntokio-tungstenite = \"0.24\"\n",
        )
        errs = self.findings_for("R2", "ERROR")
        self.assertEqual(len(errs), 4)

    def test_r2_allowed_in_protocol_and_webview_loopback(self) -> None:
        self.write(
            "crates/wings-protocol/Cargo.toml",
            "[package]\nname = \"wings-protocol\"\nversion = \"0.1.0\"\n[dependencies]\nreqwest = \"0.12\"\ntokio-tungstenite = \"0.24\"\n",
        )
        self.write(
            "crates/wings-protocol/src/lib.rs",
            "use reqwest::Client;\nuse tokio_tungstenite::connect_async;\npub fn start() { transport::start(); }\n",
        )
        self.write(
            "crates/wings-webview/src/server.rs",
            "// wings:loopback-only\nuse std::net::TcpStream;\nuse hyper::Request; // wings:loopback-only\n",
        )
        self.assertEqual(self.findings_for("R2"), [])

    def test_r2_webview_without_loopback_comment_errors(self) -> None:
        self.write(
            "crates/wings-webview/src/server.rs",
            "use std::net::TcpStream;\n",
        )
        self.assertEqual(len(self.findings_for("R2", "ERROR")), 1)

    def test_r2_allows_unix_ipc_and_blocks_all_forbidden_transports(self) -> None:
        self.write(
            "crates/wings-platform/src/single_instance.rs",
            "use std::os::unix::net::{UnixListener, UnixStream};\n"
            "pub fn bind() { let _ = (UnixListener::bind, UnixStream::connect); }\n",
        )
        self.assertEqual(self.findings_for("R2"), [])

        self.write(
            "crates/wings-core/src/all_bad.rs",
            "\n".join(
                [
                    "use reqwest::Client;",
                    "use tokio_tungstenite::connect_async;",
                    "use tungstenite::Message;",
                    "use std::net::TcpStream;",
                    "use std::net::UdpSocket;",
                    "use hyper::Request;",
                    "pub fn go() { transport::start(); }",
                ]
            )
            + "\n",
        )
        self.assertEqual(len(self.findings_for("R2", "ERROR")), 7)

    def test_r2_allows_transport_start_in_wings_app_only(self) -> None:
        self.write(
            "crates/wings-app/src/main.rs",
            "pub fn boot() { wings_protocol::transport::start(); }\n",
        )
        self.assertEqual(self.findings_for("R2"), [])

        self.write(
            "crates/wings-sidebar/src/list.rs",
            "pub fn boot() { transport::start(); }\n",
        )
        self.write(
            "crates/wings-app/src/bad.rs",
            "use reqwest::Client;\n",
        )
        errs = self.findings_for("R2", "ERROR")
        self.assertEqual(len(errs), 2)
        self.assertEqual(
            {str(e["file"]) for e in errs},
            {"crates/wings-sidebar/src/list.rs", "crates/wings-app/src/bad.rs"},
        )

    def test_r2_wings_app_test_tcp_stream_loopback_carveout(self) -> None:
        self.write(
            "crates/wings-app/src/ok_test.rs",
            """
            #[cfg(test)]
            mod tests {
                fn probe() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect;
                }
            }
            """,
        )
        self.assertEqual(self.findings_for("R2"), [])

        self.write(
            "crates/wings-app/src/missing_comment.rs",
            """
            #[cfg(test)]
            mod tests {
                fn probe() {
                    let _ = ::std::net::TcpStream::connect;
                }
            }
            """,
        )
        self.write(
            "crates/wings-app/src/prod_tcp.rs",
            """
            pub fn probe() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect;
            }
            """,
        )
        self.write(
            "crates/wings-app/src/other_transport.rs",
            """
            #[cfg(test)]
            mod tests {
                fn probe() {
                    // wings:loopback-only
                    let _ = std::net::UdpSocket::bind;
                    // wings:loopback-only
                    let _ = hyper::Request::builder;
                    // wings:loopback-only
                    let _ = reqwest::Client::new;
                }
            }
            """,
        )
        self.write(
            "crates/wings-ui/src/other_crate_test.rs",
            """
            #[cfg(test)]
            mod tests {
                fn probe() {
                    // wings:loopback-only
                    let _ = std::net::TcpStream::connect;
                }
            }
            """,
        )
        errs = self.findings_for("R2", "ERROR")
        self.assertEqual(
            sorted(str(e["file"]) for e in errs),
            [
                "crates/wings-app/src/missing_comment.rs",
                "crates/wings-app/src/other_transport.rs",
                "crates/wings-app/src/other_transport.rs",
                "crates/wings-app/src/other_transport.rs",
                "crates/wings-app/src/prod_tcp.rs",
                "crates/wings-ui/src/other_crate_test.rs",
            ],
        )

    # --- R3: no-hardcoded-colors ---

    def test_r3_hardcoded_colors_error_in_ui_prod(self) -> None:
        self.write(
            "crates/wings-transcript/src/row.rs",
            'pub fn a() { let _ = rgb(0x1e1e2e); let _ = rgba(0xff00aa88); let _ = "#abc"; }\n',
        )
        self.assertEqual(len(self.findings_for("R3", "ERROR")), 3)

    def test_r3_exemptions_tokens_comments_tests_generated(self) -> None:
        self.write(
            "crates/wings-transcript/src/row.rs",
            """
            // #1e1e2e rgb(0x111111)
            pub fn a() {
                let _ = rgb(0x1e1e2e); // wings:allow-color: legacy fallback
                let _ = rgb(theme_bg);
            }
            #[cfg(test)]
            mod tests {
                #[test]
                fn mock_color() {
                    let _ = "#ff00ff";
                    let _ = rgb(0xdeadbeef);
                }
            }
            """,
        )
        self.write(
            "crates/wings-transcript/src/generated.rs",
            'pub const BG: &str = "#112233";\npub fn c() { let _ = rgb(0x112233); }\n',
        )
        self.write(
            "crates/wings-tokens/src/generated.rs",
            'pub const BG: u32 = 0x112233;\npub const HEX: &str = "#112233";\n',
        )
        self.assertEqual(self.findings_for("R3"), [])

    def test_r3_cfg_not_test_is_still_checked(self) -> None:
        self.write(
            "crates/wings-ui/src/prod.rs",
            "#[cfg(not(test))]\npub fn f() { let _ = rgb(0x123456); }\n",
        )
        self.assertEqual(len(self.findings_for("R3", "ERROR")), 1)

    def test_r3_hex_lengths_case_underscores_and_missing_reason(self) -> None:
        self.write(
            "crates/wings-shell/src/chrome.rs",
            """
            pub fn palette() {
                let _ = "#112233";
                let _ = "#11223344";
                let _ = rgb(0XFF00AA);
                let _ = rgba(0x11_22_33_FF);
                let _ = "#445566"; // wings:allow-color:
            }
            """,
        )
        self.write(
            "crates/wings-core/src/non_ui.rs",
            'pub const TAG: &str = "#112233";\n',
        )
        errs = self.findings_for("R3", "ERROR")
        self.assertEqual(len(errs), 5)
        self.assertTrue(all(e["file"] == "crates/wings-shell/src/chrome.rs" for e in errs))
        self.assertIn("reason", str(errs[-1]["message"]))

    # --- R4: no-hardcoded-svg ---

    def test_r4_hardcoded_svg_errors(self) -> None:
        self.write(
            "crates/wings-overview/src/icon.rs",
            """
            const A: &[u8] = include_bytes!("../a.svg");
            const B: &str = include_str!(
                "../b.svg"
            );
            const C: &str = r#"<svg viewBox="0 0 16 16"></svg>"#;
            """,
        )
        self.assertEqual(len(self.findings_for("R4", "ERROR")), 3)

    def test_r4_wings_icons_and_tests_pass(self) -> None:
        self.write(
            "crates/wings-overview/src/icon.rs",
            """
            // <svg ignored in comment
            use wings_icons::IconName;
            pub fn icon() -> IconName { IconName::Check }
            #[cfg(test)]
            mod tests {
                const FIXTURE: &str = "<svg></svg>";
            }
            """,
        )
        self.assertEqual(self.findings_for("R4"), [])

    # --- R5: no-lint-suppressions ---

    def test_r5_allow_and_expect_error_by_default(self) -> None:
        self.write(
            "crates/wings-core/src/lib.rs",
            """
            #![allow(missing_docs)]
            #[allow(dead_code)]
            fn a() {}
            #[expect(unused_variables)]
            fn b() {}
            """,
        )
        self.assertEqual(len(self.findings_for("R5", "ERROR")), 3)

    def test_r5_allowlisted_single_file_with_annotation_passes(self) -> None:
        rel = "crates/wings-core/src/ffi.rs"
        self.write(
            rel,
            "// wings:allow-lint: abi padding\n#[allow(dead_code)]\nstruct Raw { x: u8 }\n",
        )
        cfg = check_gates.GateConfig(allow_lint_files=frozenset({rel}))
        self.assertEqual(self.findings_for("R5", config=cfg), [])

    def test_r5_multiple_allowlisted_files_rejected(self) -> None:
        cfg = check_gates.GateConfig(
            allow_lint_files=frozenset({"crates/a/src/lib.rs", "crates/b/src/lib.rs"})
        )
        self.assertEqual(len(self.findings_for("R5", "ERROR", config=cfg)), 1)

    def test_r5_allow_dead_code_in_tests_ui_and_unannotated_allowlist(self) -> None:
        self.write(
            "crates/wings-ui/src/unused.rs",
            """
            #[allow(dead_code)]
            fn helper() {}
            #[cfg(test)]
            mod tests {
                #[allow(dead_code)]
                fn fixture() {}
            }
            """,
        )
        allow_rel = "crates/wings-core/src/ffi_bad.rs"
        self.write(
            allow_rel,
            "#[allow(dead_code)]\nfn bare() {}\n// wings:allow-lint:\n#[allow(dead_code)]\nfn empty() {}\n",
        )
        cfg = check_gates.GateConfig(allow_lint_files=frozenset({allow_rel}))
        errs = self.findings_for("R5", "ERROR", config=cfg)
        self.assertEqual(len(errs), 4)
        self.assertIn("reason", str(errs[1]["message"]))

    def test_r5_cfg_attr_suppressions_caught_and_benign_attrs_allowed(self) -> None:
        self.write(
            "crates/wings-core/src/cfg_bad.rs",
            """
            #![cfg_attr(not(test), allow(missing_docs))]
            #[cfg_attr(not(test), allow(dead_code))]
            fn a() {}
            #[cfg_attr(not(test), expect(unused_variables))]
            fn b() {}
            #[cfg_attr(
                all(unix, not(test)),
                derive(Debug),
                allow(clippy::all),
            )]
            struct C;
            #[cfg_attr(unix, cfg_attr(not(test), expect(dead_code)))]
            fn d() {}
            #[cfg(test)]
            mod tests {
                #[cfg_attr(test, allow(dead_code))]
                fn helper() {}
            }
            """,
        )
        self.write(
            "crates/wings-core/src/cfg_ok.rs",
            """
            #[rustfmt::skip]
            pub mod generated {}
            #[cfg_attr(not(test), rustfmt::skip)]
            pub fn formatted() {}
            #[cfg_attr(not(test), derive(Default))]
            struct OkStruct;
            #[cfg_attr(not(test), doc = "allow(dead_code) expect(unused)")]
            fn documented() {}
            #[cfg_attr(allow_flag, derive(Debug))]
            struct PredOnly;
            #[cfg_attr(not(test), my_allow(dead_code))]
            fn custom_attr() {}
            #[cfg_attr(not(test), some_macro(allow(dead_code)))]
            fn macro_arg() {}
            // #[cfg_attr(not(test), allow(dead_code))]
            const S: &str = "#[cfg_attr(not(test), expect(dead_code))]";
            """,
        )
        allow_rel = "crates/wings-core/src/cfg_allowlisted.rs"
        self.write(
            allow_rel,
            "// wings:allow-lint: abi padding\n"
            "#[cfg_attr(not(test), allow(dead_code))]\n"
            "struct Raw { x: u8 }\n",
        )
        cfg = check_gates.GateConfig(allow_lint_files=frozenset({allow_rel}))
        errs = self.findings_for("R5", "ERROR", config=cfg)
        self.assertEqual(len(errs), 6)
        self.assertEqual([e["file"] for e in errs], ["crates/wings-core/src/cfg_bad.rs"] * 6)
        self.assertEqual([e["line"] for e in errs], [2, 3, 5, 7, 13, 17])

    # --- R6: unsafe-boundary ---

    def test_r6_unsafe_forbidden_outside_platform_and_webview(self) -> None:
        self.write("crates/wings-core/src/lib.rs", "pub fn f() { unsafe {} }\n")
        self.assertEqual(len(self.findings_for("R6", "ERROR")), 1)

    def test_r6_unsafe_in_allowed_crates_requires_safety_comment(self) -> None:
        self.write(
            "crates/wings-platform/src/bad.rs",
            "pub fn f() {\n    unsafe {}\n}\n",
        )
        self.write(
            "crates/wings-platform/src/gap.rs",
            "// SAFETY: valid\n\npub fn f() { unsafe {} }\n",
        )
        self.write(
            "crates/wings-webview/src/good.rs",
            """
            pub fn f(p: *const u8) -> u8 {
                // SAFETY: caller guarantees `p` is valid and non-null.
                unsafe { *p }
            }
            """,
        )
        self.write(
            "crates/wings-core/src/comment.rs",
            '// unsafe in comment and "unsafe" in string\npub fn is_unsafe() {}\n',
        )
        errs = self.findings_for("R6", "ERROR")
        self.assertEqual(len(errs), 2)

    def test_r6_allows_unsafe_code_allow_in_platform_and_webview_manifests(self) -> None:
        for crate in ("wings-platform", "wings-webview"):
            self.write(
                f"crates/{crate}/Cargo.toml",
                f'[package]\nname = "{crate}"\nversion = "0.1.0"\n'
                '[lints.rust]\nunsafe_code = "allow"\nwarnings = "deny"\n',
            )
            self.write(
                f"crates/{crate}/src/ffi.rs",
                "pub fn ok() {\n    // SAFETY: test invariant verified.\n    unsafe {}\n}\n",
            )
        self.assertEqual(self.findings_for("R5"), [])
        self.assertEqual(self.findings_for("R6"), [])

    def test_r6_empty_safety_doc_comment_unsafe_fn_and_cfg_test(self) -> None:
        self.write(
            "crates/wings-webview/src/edge.rs",
            """
            pub fn empty_comment() {
                // SAFETY:
                unsafe {}
            }
            pub fn doc_comment_not_accepted() {
                /// SAFETY: doc comments do not justify unsafe
                unsafe {}
            }
            pub unsafe fn missing_on_fn() {}
            #[cfg(test)]
            mod tests {
                fn in_test_not_exempt() {
                    unsafe {}
                }
            }
            pub fn multiline_valid() {
                // SAFETY: pointer validity checked by caller.
                // Additional context line stays contiguous.
                unsafe {}
            }
            """,
        )
        errs = self.findings_for("R6", "ERROR")
        self.assertEqual(len(errs), 4)
        self.assertTrue(all("SAFETY:" in str(e["message"]) for e in errs))

    # --- R7: file-size-cap ---

    def test_r7_thresholds(self) -> None:
        self.write("crates/wings-core/src/ok.rs", "const X: u8 = 0;\n" * 800)
        self.write("crates/wings-core/src/warn.rs", "const X: u8 = 0;\n" * 801)
        self.write("crates/wings-core/src/warn_max.rs", "const X: u8 = 0;\n" * 1200)
        self.write("crates/wings-core/src/err.rs", "const X: u8 = 0;\n" * 1201)
        self.write("crates/wings-core/src/generated.rs", "const X: u8 = 0;\n" * 1500)
        self.assertEqual(len(self.findings_for("R7", "WARNING")), 2)
        self.assertEqual(len(self.findings_for("R7", "ERROR")), 1)

    # --- R8: privacy-and-hygiene ---

    def test_r8_flags_private_paths_emails_ips_and_secrets(self) -> None:
        home_path = "/" + "home/" + "alice" + "/." + "hermes" + "/config.yaml"
        email = "dev@" + "users." + "no" + "reply" + ".github.com"
        direct_noreply = "no" + "reply" + "@example.org"
        lan_ip = ".".join(["10", "0", "1", "42"])
        gh_tok = "gh" + "p_" + "A" * 36
        aws_key = "AK" + "IA" + "0123456789ABCDEF"
        self.write(
            "docs/notes.md",
            "\n".join([home_path, email, direct_noreply, lan_ip, gh_tok, aws_key]),
        )
        errs = self.findings_for("R8", "ERROR")
        self.assertEqual(len(errs), 6)
        # Ensure secret values are never echoed back in finding messages.
        joined = " ".join(str(e["message"]) for e in errs)
        self.assertNotIn(gh_tok, joined)
        self.assertNotIn(aws_key, joined)

    def test_r8_allows_loopback_and_rfc5737_and_tilde(self) -> None:
        self.write(
            "docs/net.md",
            "\n".join(
                [
                    "config: ~/.hermes/config.yaml",
                    "loopback: 127.0.0.1",
                    "any: 0.0.0.0",
                    "bcast: 255.255.255.255",
                    "doc1: 192.0.2.15",
                    "doc2: 198.51.100.77",
                    "doc3: 203.0.113.200",
                    "placeholder: /home/<user>/.hermes",
                    "version: v1.2.3.4",
                    "synthetic-home: /Users/alice/project",
                    "url-path: https://example.test/Users/public",
                    "tmp-home: /tmp/home/.config",
                    "reserved-host: https://gateway.example.test/api",
                ]
            ),
        )
        self.assertEqual(self.findings_for("R8"), [])

    def test_r8_flags_personal_home_paths_private_hosts_and_denylist(self) -> None:
        personal_unix = "/" + "home/" + "j" + "doe" + "/notes.txt"
        personal_mac = "/" + "Users/" + "j" + "doe" + "/src"
        personal_md = "see `/" + "home/" + "j" + "doe`"
        personal_dot = "in /" + "Users/" + "j" + "doe."
        personal_win = "C:\\\\" + "Users\\\\" + "j" + "doe" + "\\\\app"
        tailnet_url = "https://" + "box.tail1." + "ts." + "net/api"
        lan_url = "http://" + "nas." + "lan:8080"
        tunnel_bare = "demo." + "trycloudflare." + "com"
        self.write(
            "docs/leak.md",
            "\n".join([
                    personal_unix, personal_mac, personal_md, personal_dot, personal_win,
                    tailnet_url, lan_url, tunnel_bare,
                ]),
        )
        errs = self.findings_for("R8", "ERROR")
        self.assertEqual(len(errs), 8, errs)

        # Optional git-ignored .privacy-denylist.local is auto-loaded and never echoed.
        secret_term = "acme-private-box-99"
        self.write(check_gates.DEFAULT_PRIVACY_DENYLIST, f"# local only\n{secret_term}\n")
        self.write("packaging/note.txt", f"deploy to {secret_term.upper()}\n")
        self.write(".github/note.txt", "clean line\n")
        deny_errs = [
            f for f in self.findings_for("R8", "ERROR") if f["file"] == "packaging/note.txt"
        ]
        self.assertEqual(len(deny_errs), 1, deny_errs)
        self.assertNotIn(secret_term, str(deny_errs[0]["message"]).lower())

        # state/ and crate assets are scanned; a matching path is reported without echoing it.
        self.write("state/s.json", f'"{secret_term}"\n')
        self.write("crates/wings-icons/assets/svg/a.svg", f"<!-- {secret_term} -->\n")
        self.write(f"docs/{secret_term}.md", "clean\n")
        report = check_gates.run_checks(self.root)
        self.assertNotIn(secret_term, json.dumps(report).lower())
        self.assertEqual(report["counts"]["privacy_denylist_entries"], 1)
        files = {f["file"] for f in report["findings"] if f["rule"] == "R8"}
        self.assertLessEqual(
            {"state/s.json", "crates/wings-icons/assets/svg/a.svg", "docs/[redacted].md"}, files
        )

        # A present but unreadable default list is an error, never a silent skip.
        deny_path = self.root / check_gates.DEFAULT_PRIVACY_DENYLIST
        deny_path.unlink()
        deny_path.symlink_to(self.root / "missing.txt")
        self.assertTrue(
            [f for f in self.findings_for("R8", "ERROR") if f["file"] == deny_path.name]
        )
        deny_path.unlink()

        # Explicit missing --privacy-denylist exits nonzero cleanly.
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stderr(buf):
            rc = check_gates.main(
                ["--root", str(self.root), "--privacy-denylist", str(self.root / "missing.txt")]
            )
        self.assertEqual(rc, 1)
        self.assertIn("privacy denylist file not found", buf.getvalue())

    # --- R9: crate-graph ---

    def test_r9_violations(self) -> None:
        self.write(
            "crates/wings-protocol/Cargo.toml",
            "[package]\nname = \"wings-protocol\"\nversion = \"0.1.0\"\n[dependencies]\ngpui = \"0.1\"\ngpui-macros = \"0.1\"\n",
        )
        self.write(
            "crates/wings-sidebar/Cargo.toml",
            "[package]\nname = \"wings-sidebar\"\nversion = \"0.1.0\"\n[dependencies]\nwings-composer = { path = \"../wings-composer\" }\n",
        )
        self.write(
            "crates/wings-ui/Cargo.toml",
            "[package]\nname = \"wings-ui\"\nversion = \"0.1.0\"\n[dependencies]\napp = { package = \"wings-app\", path = \"../wings-app\" }\n",
        )
        errs = self.findings_for("R9", "ERROR")
        self.assertEqual(len(errs), 4)

    def test_r9_valid_graph(self) -> None:
        self.write(
            "crates/wings-protocol/Cargo.toml",
            "[package]\nname = \"wings-protocol\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n",
        )
        self.write(
            "crates/wings-ui/Cargo.toml",
            "[package]\nname = \"wings-ui\"\nversion = \"0.1.0\"\n[dependencies]\ngpui = \"0.1\"\n",
        )
        self.write(
            "crates/wings-sidebar/Cargo.toml",
            "[package]\nname = \"wings-sidebar\"\nversion = \"0.1.0\"\n[dependencies]\nwings-ui = { path = \"../wings-ui\" }\n",
        )
        self.write(
            "crates/wings-app/Cargo.toml",
            "[package]\nname = \"wings-app\"\nversion = \"0.1.0\"\n[dependencies]\nwings-sidebar = { path = \"../wings-sidebar\" }\nwings-protocol = { path = \"../wings-protocol\" }\n",
        )
        self.assertEqual(self.findings_for("R9"), [])

    # --- R10: no-other-codebases ---

    def test_r10_flags_disallowed_and_allows_permitted(self) -> None:
        sample = check_gates.EXTERNAL_PROJECT_CONFIG["disallowed"][0]
        self.write("docs/design.md", f"Do not copy {sample.upper()} patterns.\n")
        self.write("crates/wings-core/src/lib.rs", f"// similar to {sample}_editor\n")
        self.write(
            "docs/allowed.md",
            "Hermes Wings GPUI Rust Chromium WebKit WebView2 WKWebView "
            "Electron React Node Playwright GitHub Linear macOS Linux Windows "
            "normalized resized.\n",
        )
        # tests/ and check_gates.py are skipped.
        self.write("crates/wings-core/tests/ignored.rs", f"// {sample}\n")
        self.write("docs/check_gates.py", f"# {sample}\n")
        errs = self.findings_for("R10", "ERROR")
        self.assertEqual(len(errs), 2)

    def test_r10_configurable_list(self) -> None:
        self.write("docs/design.md", "Mentions acmewidget here.\n")
        cfg = check_gates.GateConfig(external_names=("acmewidget",))
        self.assertEqual(len(self.findings_for("R10", "ERROR", config=cfg)), 1)

    def test_r10_allows_shipped_package_and_font_but_flags_standalone(self) -> None:
        self.write(
            "docs/allowed_deps.md",
            "\n".join(
                [
                    "Uses `@vscode/codicons` and `@vscode/codicons/dist/codicon.css`.",
                    "Monospace font: JetBrains Mono and JetBrainsMono-Regular.woff2.",
                ]
            )
            + "\n",
        )
        self.assertEqual(self.findings_for("R10"), [])

        pkg = "vs" + "code"
        vendor = "Jet" + "Brains"
        self.write(
            "docs/disallowed_deps.md",
            "\n".join(
                [
                    f"Do not mimic {pkg}.",
                    f"Do not mimic @{pkg}/extension.",
                    f"Do not mimic @{pkg}/codicons-fork.",
                    f"Do not mimic {vendor} IDE.",
                    f"Mixed line: @{pkg}/codicons vs {pkg}.",
                    f"Mixed font line: {vendor} Mono vs {vendor}.",
                ]
            )
            + "\n",
        )
        self.assertEqual(len(self.findings_for("R10", "ERROR")), 6)

    # --- CLI & skipping ---

    def test_skips_target_and_assets(self) -> None:
        self.write("crates/wings-core/target/debug/bad.rs", "unsafe {}\n")
        self.write("crates/wings-ui/assets/icon.rs", "let _ = rgb(0x000000);\n")
        self.assertEqual(check_gates.run_checks(self.root)["findings"], [])

    def test_cli_json_and_exit_codes(self) -> None:
        script = TOOLS_DIR / "check_gates.py"
        ok_proc = subprocess.run(
            [sys.executable, str(script), "--root", str(self.root), "--json"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(ok_proc.returncode, 0)
        payload = json.loads(ok_proc.stdout)
        self.assertTrue(payload["ok"])

        self.write("crates/wings-core/src/bad.rs", "fn f() { unsafe {} }\n")
        fail_proc = subprocess.run(
            [sys.executable, str(script), "--root", str(self.root), "--json"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(fail_proc.returncode, 1)
        payload = json.loads(fail_proc.stdout)
        self.assertFalse(payload["ok"])
        self.assertEqual(payload["counts"]["errors"], 1)

    # --- RB-2: test mask isolation & cfg(...) predicate evaluation ---

    def test_rb2_cfg_test_repros_do_not_leak_into_production(self) -> None:
        cases = {
            "struct_field": """
                pub struct S {
                    #[cfg(test)]
                    pub field: bool,
                    pub other: bool,
                }
                impl S {
                    pub fn bad() {
                        let _ = "#ff00ff";
                        let _ = div().absolute().id("popup");
                        let _ = "<svg/>";
                    }
                }
            """,
            "struct_field_no_trailing_comma": """
                pub struct S {
                    #[cfg(test)]
                    pub field: bool
                }
                impl S {
                    pub fn bad() {
                        let _ = "#ff00ff";
                        let _ = div().absolute().id("popup");
                        let _ = "<svg/>";
                    }
                }
            """,
            "enum_variant": """
                pub enum E {
                    #[cfg(test)]
                    TestOnly(u32, u32),
                    Prod,
                }
                impl E {
                    pub fn bad() {
                        let _ = "#ff00ff";
                        let _ = div().absolute().id("popup");
                        let _ = "<svg/>";
                    }
                }
            """,
            "match_arm": """
                pub fn f(x: u8) -> &'static str {
                    let _ = match x {
                        #[cfg(test)]
                        0 => "#112233",
                        #[cfg(test)]
                        n if n < 5 => "#223344",
                        _ => "#ff00ff",
                    };
                    let _ = div().absolute().id("popup");
                    "<svg/>"
                }
            """,
            "match_arm_no_trailing_comma": """
                pub fn f(x: u8) -> &'static str {
                    let _ = match x {
                        _ => "ok",
                        #[cfg(test)]
                        0 => "#112233"
                    };
                    let _ = "#ff00ff";
                    let _ = div().absolute().id("popup");
                    "<svg/>"
                }
            """,
            "cfg_any_test": """
                #[cfg(any(test, unix))]
                pub fn bad() {
                    let _ = "#ff00ff";
                    let _ = div().absolute().id("popup");
                    let _ = "<svg/>";
                }
            """,
            "cfg_not_all_test": """
                #[cfg(not(all(test)))]
                pub fn bad() {
                    let _ = "#ff00ff";
                    let _ = div().absolute().id("popup");
                    let _ = "<svg/>";
                }
            """,
            "cfg_not_any_test": """
                #[cfg(not(any(test, feature = "x")))]
                pub fn bad() {
                    let _ = "#ff00ff";
                    let _ = div().absolute().id("popup");
                    let _ = "<svg/>";
                }
            """,
        }
        for name, src in cases.items():
            with self.subTest(case=name):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    rs = root / "crates/wings-overview/src/lib.rs"
                    rs.parent.mkdir(parents=True)
                    rs.write_text(src, encoding="utf-8")
                    report = check_gates.run_checks(root)
                    rules = sorted(
                        f["rule"] for f in report["findings"] if f["severity"] == "ERROR"
                    )
                    self.assertEqual(rules, ["R1", "R3", "R4"], report["findings"])

    def test_rb2_is_test_attr_and_generic_item_masking(self) -> None:
        must_be_true = (
            "test",
            "tokio::test",
            "cfg(test)",
            "cfg(all(unix, test))",
            'cfg(all(test, feature = "x"))',
            "cfg(any(test, test))",
            "cfg(any(all(test, unix), all(test, windows)))",
            "cfg(not(not(test)))",
            "cfg(not(any(not(test), unix)))",
            "cfg(all(test, ))",
            "cfg(any(test, false))",
        )
        must_be_false = (
            "cfg(unix)",
            "cfg(any(test, unix))",
            "cfg(not(test))",
            "cfg(not(all(test)))",
            'cfg(not(any(test, feature = "x")))',
            'cfg(not(all(target_os = "macos", not(test))))',
            'cfg(feature = "test")',
            'cfg(test = "x")',
            "cfg(any())",
            "cfg(all())",
            "cfg(all(test, not(test)))",
            "cfg(any(test, not(test)))",
            "cfg(my_crate::test)",
            "cfg(all(test)",
            "cfg(not(test, unix))",
            "cfg(not())",
            "cfg()",
        )
        for attr in must_be_true:
            with self.subTest(true_attr=attr):
                self.assertTrue(check_gates._is_test_attr(attr))
        for attr in must_be_false:
            with self.subTest(false_attr=attr):
                self.assertFalse(check_gates._is_test_attr(attr))

        self.write(
            "crates/wings-overview/src/helpers.rs",
            """
            #[cfg(test)]
            fn helper<T, U>(_a: i32, _b: i32) -> Result<(), String>
            where
                T: Copy,
                U: Clone,
            {
                let _ = "#ff00ff";
                Ok(())
            }
            #[cfg(test)]
            const PALETTE: [&str; 1] = ["#112233"];
            """,
        )
        self.assertEqual(self.findings_for("R3"), [])

        # Inner `# ! [cfg(test)]` must not mask the next item as an outer attribute.
        self.write(
            "crates/wings-overview/src/inner.rs",
            '# ! [cfg(test)]\npub fn prod() { let _ = "#ff00ff"; }\n',
        )
        self.assertEqual(len(self.findings_for("R3", "ERROR")), 1)

    # --- RB-3: attribute whitespace/comments, include_* delimiters, Cargo.toml, SKIP_DIRS ---

    def test_rb3_lint_attr_whitespace_and_comments(self) -> None:
        self.write(
            "crates/wings-core/src/spaced_lints.rs",
            "# ! [allow(dead_code)]\n"
            "#/*c*/![allow(unused_variables)]\n"
            "# ! [cfg_attr(all(), allow(dead_code))]\n"
            "#/*c*/[cfg_attr(all(), expect(dead_code))]\n"
            "#\n/* c */\n!\n// c\n[allow(missing_docs)]\n"
            "fn a() {}\n",
        )
        self.assertEqual(len(self.findings_for("R5", "ERROR")), 5)

    def test_rb3_include_svg_brackets_and_braces(self) -> None:
        self.write(
            "crates/wings-overview/src/icons.rs",
            'const A: &[u8] = include_bytes!["foo.svg"];\n'
            'const B: &str = include_str!{"foo.svg"};\n'
            'const C: &[u8] = include_bytes![concat!(env!("CARGO_MANIFEST_DIR"), "/bar.SVG")];\n'
            'const OK1: &[u8] = include_bytes!["foo.png"]; const S1: &str = "bar.svg";\n'
            'const OK2: &str = include_str!{"foo.png"}; const S2: &str = "bar.svg";\n',
        )
        errs = self.findings_for("R4", "ERROR")
        self.assertEqual([e["line"] for e in errs], [1, 2, 3])

    def test_rb3_cargo_manifest_lints_and_transport_deps(self) -> None:
        # Non-FFI crate: only `[lints] workspace = true` is allowed.
        self.write(
            "crates/wings-ok/Cargo.toml",
            '[package]\nname = "wings-ok"\n[lints]\nworkspace = true\n',
        )
        self.write(
            "crates/wings-missing/Cargo.toml",
            '[package]\nname = "wings-missing"\n',
        )
        self.write(
            "crates/wings-unsafe/Cargo.toml",
            '[package]\nname = "wings-unsafe"\n[lints.rust]\nunsafe_code = "allow"\nwarnings = "deny"\n',
        )
        self.write(
            "crates/wings-dead/Cargo.toml",
            '[package]\nname = "wings-dead"\n[lints.rust]\ndead_code = "allow"\n',
        )
        self.write(
            "crates/wings-clippy/Cargo.toml",
            '[package]\nname = "wings-clippy"\n[lints.clippy]\nall = "allow"\n',
        )
        self.write(
            "crates/wings-false/Cargo.toml",
            '[package]\nname = "wings-false"\n[lints]\nworkspace = false\n',
        )
        # FFI crates: `workspace = true` or `[lints.rust]` with `unsafe_code` + `warnings = "deny"`.
        self.write(
            "crates/wings-platform/Cargo.toml",
            '[package]\nname = "wings-platform"\n[lints]\nworkspace = true\n',
        )
        self.write(
            "crates/wings-webview/Cargo.toml",
            '[package]\nname = "wings-webview"\n[lints.rust]\nunsafe_code = "allow"\n',
        )
        r5 = self.findings_for("R5", "ERROR")
        self.assertEqual(
            {str(e["file"]) for e in r5},
            {
                "crates/wings-missing/Cargo.toml",
                "crates/wings-unsafe/Cargo.toml",
                "crates/wings-dead/Cargo.toml",
                "crates/wings-clippy/Cargo.toml",
                "crates/wings-false/Cargo.toml",
                "crates/wings-webview/Cargo.toml",
            },
        )

        # Extra lint or clippy table in FFI crate is rejected.
        self.write(
            "crates/wings-platform/Cargo.toml",
            '[package]\nname = "wings-platform"\n'
            '[lints.rust]\nunsafe_code = "allow"\nwarnings = "deny"\ndead_code = "allow"\n',
        )
        self.write(
            "crates/wings-webview/Cargo.toml",
            '[package]\nname = "wings-webview"\n'
            '[lints.rust]\nunsafe_code = "allow"\nwarnings = "deny"\n'
            '[lints.clippy]\nall = "allow"\n',
        )
        r5_ffi = {
            str(e["file"])
            for e in self.findings_for("R5", "ERROR")
            if "wings-platform" in str(e["file"]) or "wings-webview" in str(e["file"])
        }
        self.assertEqual(
            r5_ffi,
            {"crates/wings-platform/Cargo.toml", "crates/wings-webview/Cargo.toml"},
        )

        # R2: tungstenite & hyper in Cargo.toml (hyper exempted in loopback crate only).
        self.write(
            "crates/wings-protocol/Cargo.toml",
            '[package]\nname = "wings-protocol"\n[lints]\nworkspace = true\n'
            '[dependencies]\ntungstenite = "0.24"\nhyper = "1"\n',
        )
        self.write(
            "crates/wings-webview/Cargo.toml",
            '[package]\nname = "wings-webview"\n[lints.rust]\nunsafe_code = "allow"\nwarnings = "deny"\n'
            '[dependencies]\nhyper = "1"\ntungstenite = "0.24"\n'
            'bad = { package = "reqwest" }\n',
        )
        self.write(
            "crates/wings-ui/Cargo.toml",
            '[package]\nname = "wings-ui"\n[lints]\nworkspace = true\n'
            '[dependencies]\ntungstenite = "0.24"\nh = { package = "hyper" }\n',
        )
        r2 = self.findings_for("R2", "ERROR")
        self.assertEqual(len(r2), 4, r2)
        self.assertEqual(
            sorted(str(e["file"]) for e in r2),
            [
                "crates/wings-ui/Cargo.toml",
                "crates/wings-ui/Cargo.toml",
                "crates/wings-webview/Cargo.toml",
                "crates/wings-webview/Cargo.toml",
            ],
        )

    def test_rb3_scans_src_assets_and_build_while_skipping_crate_root_assets(self) -> None:
        self.write("crates/wings-ui/assets/icon.rs", "let _ = rgb(0x000000);\n")
        self.write("crates/wings-ui/src/assets/mod.rs", "pub fn a() { let _ = rgb(0x112233); }\n")
        self.write("crates/wings-ui/src/build/mod.rs", "pub fn b() { let _ = rgb(0x223344); }\n")
        self.write("crates/wings-ui/src/dist/mod.rs", "pub fn c() { let _ = rgb(0x334455); }\n")
        self.write("crates/wings-ui/src/target/mod.rs", "pub fn d() { let _ = rgb(0x445566); }\n")
        r3 = self.findings_for("R3", "ERROR")
        self.assertEqual(
            sorted(str(e["file"]) for e in r3),
            [
                "crates/wings-ui/src/assets/mod.rs",
                "crates/wings-ui/src/build/mod.rs",
                "crates/wings-ui/src/dist/mod.rs",
                "crates/wings-ui/src/target/mod.rs",
            ],
        )

    # --- M-8: line-start generated marker check ---

    def test_m8_generated_rust_requires_line_start_header_comment(self) -> None:
        self.write(
            "crates/wings-ui/src/substring.rs",
            "// matches // DO NOT EDIT output\npub fn f() { let _ = rgb(0x112233); }\n",
        )
        self.write(
            "crates/wings-ui/src/in_string.rs",
            'pub const S: &str = "\n// DO NOT EDIT\n";\npub fn f() { let _ = rgb(0x112233); }\n',
        )
        self.write(
            "crates/wings-ui/src/form_feed.rs",
            "// note\x0c// DO NOT EDIT\npub fn f() { let _ = rgb(0x112233); }\n",
        )
        self.write(
            "crates/wings-ui/src/real_gen.rs",
            "// DO NOT EDIT - generated\npub fn f() { let _ = rgb(0x112233); }\n",
        )
        self.write(
            "crates/wings-ui/src/at_gen.rs",
            "//! @generated\npub fn f() { let _ = rgb(0x112233); }\n",
        )
        r3 = self.findings_for("R3", "ERROR")
        self.assertEqual(
            sorted(str(e["file"]) for e in r3),
            [
                "crates/wings-ui/src/form_feed.rs",
                "crates/wings-ui/src/in_string.rs",
                "crates/wings-ui/src/substring.rs",
            ],
        )


    # --- R-1 & M-1: generic angle tracking and wings-app R2 TcpStream tightening ---

    def test_r1_cfg_test_generic_params_do_not_leak_r2_or_r3(self) -> None:
        r2_cases = {
            "lifetime_generic": """
                pub fn f<#[cfg(test)] 'a>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
                pub fn call() { f(); }
            """,
            "const_generic_with_comma": """
                pub fn f<#[cfg(test)] const N: usize, T>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "const_generic_trailing_comma": """
                pub fn f<#[cfg(test)] const N: usize,>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "const_generic_no_comma": """
                pub fn f<#[cfg(test)] const N: usize>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "type_generic": """
                pub fn f<#[cfg(test)] T>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "nested_generics": """
                pub fn f<#[cfg(test)] T: Trait<A, B> + From<Option<Vec<u8>>>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "nested_fn_ptr_arrow": """
                pub fn f<#[cfg(test)] T: From<fn(u8, u16) -> Result<u8, u16>>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "nested_qpath_and_impl": """
                pub trait A { type B; }
                pub struct S<U>(U);
                impl<#[cfg(test)] T: A + From<Vec<<T as A>::B>>, U> S<U> {
                    pub fn bad() {
                        // wings:loopback-only
                        let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                    }
                }
            """,
            "tight_default_eq_after_gt": """
                pub struct S<#[cfg(test)] T: Tr<u8>=()>;
                pub fn bad() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "tight_default_eq_after_nested_gt": """
                pub struct S<#[cfg(test)] T: Tr<Vec<u8>>=()>;
                pub fn bad() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "const_generic_braced_shift": """
                pub struct S<#[cfg(test)] const N: usize = { 16 >> 1 }>;
                pub fn bad() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "const_generic_unbraced_shifts": """
                pub fn f<#[cfg(test)] const N: usize = 16 >> 1, #[cfg(test)] const M: usize = 1 << 2>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "const_generic_ident_lshift_and_array_rshift": """
                pub fn f<#[cfg(test)] const N: usize = A << B, #[cfg(test)] T: AsRef<[u8; 16 >> 1]>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "raw_ident_fn": """
                pub fn r#type<#[cfg(test)] 'a>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
        }
        for name, src in r2_cases.items():
            with self.subTest(r2_case=name):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    rs = root / f"crates/wings-app/src/{name}.rs"
                    rs.parent.mkdir(parents=True)
                    rs.write_text(src, encoding="utf-8")
                    report = check_gates.run_checks(root)
                    errs = [
                        f for f in report["findings"] if f["rule"] == "R2" and f["severity"] == "ERROR"
                    ]
                    self.assertEqual(len(errs), 1, errs)
                    self.assertIn("forbidden outside `wings-protocol`", str(errs[0]["message"]))

        # R3 generic leak (lifetime, const with/without comma, type, nested).
        r3_cases = {
            "r3_lt": 'pub fn f<#[cfg(test)] \'a>() { let _ = "#ff00ff"; }\n',
            "r3_cn_comma": 'pub fn f<#[cfg(test)] const N: usize, T>() { let _ = "#ff00ff"; }\n',
            "r3_cn_nocomma": 'pub fn f<#[cfg(test)] const N: usize>() { let _ = "#ff00ff"; }\n',
            "r3_t": 'pub fn f<#[cfg(test)] T>() { let _ = "#ff00ff"; }\n',
            "r3_nested": 'pub fn f<#[cfg(test)] T: Trait<Option<Vec<u8>>>>() { let _ = rgb(0x112233); }\n',
        }
        for name, src in r3_cases.items():
            with self.subTest(r3_case=name):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    rs = root / f"crates/wings-ui/src/{name}.rs"
                    rs.parent.mkdir(parents=True)
                    rs.write_text(src, encoding="utf-8")
                    report = check_gates.run_checks(root)
                    errs = [
                        f for f in report["findings"] if f["rule"] == "R3" and f["severity"] == "ERROR"
                    ]
                    self.assertEqual(len(errs), 1, errs)

    def test_r1_angles_preserve_comparisons_shifts_turbofish_and_test_items(self) -> None:
        self.write(
            "crates/wings-ui/src/preserve.rs",
            """
            #[cfg(test)]
            const fn helper<const N: usize, T: Trait<A, B>>() -> &'static str
            where
                T: Copy,
                T: Clone,
            {
                let _ = (1 << 2) + (16 >> 1);
                "#112233"
            }

            #[cfg(test)]
            fn qpath_and_turbo<T: A>() -> &'static str {
                let _ = id::<<T as A>::B>();
                let _ = Vec::<u8>::new();
                "#223344"
            }

            #[cfg(test)]
            fn shift_bound<T: AsRef<[u8; 16 >> 1]>>() -> &'static str {
                "#334455"
            }

            pub fn turbofish_array() -> [&'static str; 2] {
                [
                    #[cfg(test)]
                    pick::<u8, u16>("#445566"),
                    "#ff0001",
                ]
            }

            pub fn comparisons(a: usize, b: usize, c: usize, d: usize) -> &'static str {
                foo(#[cfg(test)] a < b, "#ff0002");
                foo(#[cfg(test)] MIN < MAX, "#ff0003");
                foo(#[cfg(test)] MIN < MAX, "#ff0006", C > D);
                foo(#[cfg(test)] a < b, "#ff0007", c > (d));
                foo(#[cfg(test)] MIN < MAX, "#ff0008", C >= D);
                let _ = match a {
                    #[cfg(test)]
                    n if n >> 1 < 5 => "#556677",
                    #[cfg(test)]
                    n if n << 1 > 2 && n >= 1 => "#667788",
                    _ => "#ff0004",
                };
                "ok"
            }

            pub struct S {
                #[cfg(test)]
                pub map: HashMap<String, Vec<u8>>,
                pub prod: &'static str,
            }

            #[cfg(test)]
            const fn nested_const_block<const N: usize = { 16 >> 1 }>() -> &'static str {
                "#778899"
            }

            pub fn after_tight_ge() {
                #[cfg(test)]
                let _x: Vec<u8>=vec![];
                let _ = "#ff0005";
            }
            """,
        )
        errs = self.findings_for("R3", "ERROR")
        messages = [str(e["message"]) for e in errs]
        self.assertEqual(len(errs), 8, errs)
        for expected in (
            "#ff0001",
            "#ff0002",
            "#ff0003",
            "#ff0004",
            "#ff0005",
            "#ff0006",
            "#ff0007",
            "#ff0008",
        ):
            self.assertTrue(any(expected in m for m in messages), (expected, messages))

    def test_m1_wings_app_r2_tcp_stream_tightening(self) -> None:
        # Allowed cases in wings-app.
        self.write(
            "crates/wings-app/src/valid.rs",
            """
            #[cfg(test)]
            mod tests {
                fn probe() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("127.0.0.1:1");
                    // wings:loopback-only
                    // stacked contiguous explanation
                    let _ = ::std::net::TcpStream::connect("127.0.0.1:2");
                    let _ = ::std::net::TcpStream::connect("127.0.0.1:3"); // wings:loopback-only
                }
                // wings:loopback-only
                fn ret() -> ::std::net::TcpStream { todo!() }
                // wings:loopback-only
                fn ret_kw() -> ::std::io::Result<::std::net::TcpStream> {
                    // wings:loopback-only
                    return ::std::net::TcpStream::connect("127.0.0.1:6");
                }
                fn typed(
                    // wings:loopback-only
                    _a: ::std::net::TcpStream,
                    // wings:loopback-only
                    _b: ::std::net::TcpStream,
                ) {}
            }
            #[test]
            fn unit_test_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:4");
            }
            #[::gpui::test]
            fn gpui_test_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:5");
            }
            #[::tokio::test(flavor = "multi_thread")]
            async fn tokio_test_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:7");
            }
            #[cfg(all(unix, test))]
            // wings:loopback-only
            fn cfg_all_test(x: ::std::net::TcpStream) {
                // wings:loopback-only
                use ::std::net::TcpStream;
                // wings:loopback-only
                let ::std::net::TcpStream { .. } = x;
            }
            """,
        )
        # Bare tests.rs WITH explicit #[cfg(test)] is allowed.
        self.write(
            "crates/wings-app/src/tests.rs",
            """
            pub fn bare_prod_fn() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:10");
            }
            #[cfg(test)]
            fn explicit_cfg_test_fn() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:11");
            }
            """,
        )
        # Nested src/**/tests/*.rs without explicit test attribute is rejected.
        self.write(
            "crates/wings-app/src/sub/tests/bare.rs",
            """
            pub fn bare_nested() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:12");
            }
            """,
        )
        # Rejected variants inside wings-app.
        self.write(
            "crates/wings-app/src/rejected.rs",
            """
            #[cfg(test)]
            mod tests {
                fn tokio_stream() {
                    // wings:loopback-only
                    let _ = tokio::net::TcpStream::connect("127.0.0.1:20");
                }
                fn unqualified_stream() {
                    // wings:loopback-only
                    let _ = TcpStream::connect("127.0.0.1:21");
                }
                fn shadowed_std() {
                    // wings:loopback-only
                    let _ = fake::std::net::TcpStream::connect("127.0.0.1:22");
                    // wings:loopback-only
                    let _ = my_std::net::TcpStream::connect("127.0.0.1:23");
                    // wings:loopback-only
                    let _ = r#std::net::TcpStream::connect("127.0.0.1:24");
                }
                fn blank_line_gap() {
                    // wings:loopback-only

                    let _ = ::std::net::TcpStream::connect("127.0.0.1:25");
                }
                fn whitespace_line_gap() {
                    // wings:loopback-only
__WS__
                    let _ = ::std::net::TcpStream::connect("127.0.0.1:26");
                }
                fn doc_comment_only() {
                    /// wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("127.0.0.1:27");
                }
            }
            #[my_crate::test]
            fn custom_test_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:28");
            }
            #[evil::tokio::test]
            fn nested_custom_test_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:29");
            }
            #[rstest]
            fn rstest_attr() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:30");
            }
            """.replace("__WS__", "    "),
        )
        # Existing wings-webview contract remains untouched (bare TcpStream + blank-line gap).
        self.write(
            "crates/wings-webview/src/loopback_ok.rs",
            "// wings:loopback-only\n\nuse std::net::{Shutdown, TcpStream};\n"
            "fn f() { let _ = TcpStream::connect; // wings:loopback-only\n}\n",
        )
        errs = self.findings_for("R2", "ERROR")
        by_file_line = sorted((str(e["file"]), int(str(e["line"]))) for e in errs)
        self.assertEqual(
            by_file_line,
            [
                ("crates/wings-app/src/rejected.rs", 6),
                ("crates/wings-app/src/rejected.rs", 10),
                ("crates/wings-app/src/rejected.rs", 14),
                ("crates/wings-app/src/rejected.rs", 16),
                ("crates/wings-app/src/rejected.rs", 18),
                ("crates/wings-app/src/rejected.rs", 23),
                ("crates/wings-app/src/rejected.rs", 28),
                ("crates/wings-app/src/rejected.rs", 32),
                ("crates/wings-app/src/rejected.rs", 38),
                ("crates/wings-app/src/rejected.rs", 43),
                ("crates/wings-app/src/rejected.rs", 48),
                ("crates/wings-app/src/sub/tests/bare.rs", 4),
                ("crates/wings-app/src/tests.rs", 4),
            ],
            errs,
        )

    # --- G1-G4: spaced `<<` qpath, spaced `>=`, root-anchored `::std`, doc-comment bridge ---

    def test_g1_g2_spaced_lshift_qpath_and_ge_do_not_leak(self) -> None:
        r2_cases = {
            "g1_space": """
                pub trait H { type O; }
                impl H for u8 { type O = u8; }
                pub fn leak_fn<#[cfg(test)] T: PartialEq <<u8 as H>::O>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_block_comment": """
                pub fn leak_fn<#[cfg(test)] T: PartialEq/* */<<u8 as H>::O>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_newline": """
                pub fn leak_fn<#[cfg(test)] T: PartialEq
                    <<u8 as H>::O>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_const_before_spaced_qpath": """
                pub fn leak_fn<#[cfg(test)] const N: usize, T: PartialEq <<u8 as H>::O>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_impl_early_close": """
                impl<T: PartialEq <<u8 as H>::O>, #[cfg(test)] const N: usize> S {
                    pub fn bad() {
                        // wings:loopback-only
                        let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                    }
                }
            """,
            "g1_triple_qpath": """
                pub fn leak_fn<#[cfg(test)] T: PartialEq <<<u8 as A>::B as H>::O>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_const_lshift_no_comma": """
                pub fn f<#[cfg(test)] const N: usize = A << B>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_const_lshift_tight": """
                pub fn f<#[cfg(test)] const N: usize = A<<B, #[cfg(test)] T>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g2_type_alias_space": """
                pub type LeakAlias<#[cfg(test)] const N: usize >=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_type_alias_lifetime": """
                pub type LeakAlias<#[cfg(test)] 'a >=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_type_alias_comment": """
                pub type LeakAlias<#[cfg(test)] const N: usize/* */>=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_type_alias_newline": """
                pub type LeakAlias<#[cfg(test)] const N: usize
                >=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_impl_gat": """
                impl Foo {
                    type Gat<#[cfg(test)] 'a >=
                    // wings:loopback-only
                    ::std::net::TcpStream;
                }
            """,
            "g2_nested_spaced_gt_ge": """
                pub type LeakAlias<#[cfg(test)] T: Tr<u8> >=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_nested_spaced_gt_gge": """
                pub type LeakAlias<#[cfg(test)] T: Tr<Vec<u8> >>=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_nested_spaced_gge": """
                pub type LeakAlias<#[cfg(test)] T: Tr<u8 >>=
                // wings:loopback-only
                ::std::net::TcpStream;
            """,
            "g2_nested_spaced_gg": """
                pub fn f<#[cfg(test)] T: Tr<Option<u8> >>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "g1_struct_literal_spaced_lshift_gt_root": """
                pub struct S { #[cfg(test)] pub a: bool, pub b: (), pub c: bool }
                pub fn f(x: usize) -> S {
                    S {
                        #[cfg(test)]
                        a: x << 1 > ::std::mem::size_of::<u8>(),
                        b: {
                            // wings:loopback-only
                            let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                        },
                        c: 1 > ::core::mem::size_of::<u8>(),
                    }
                }
            """,
            "g1_struct_literal_spaced_lshift_upper_tight_ge": """
                pub fn f(A: usize, B: usize) -> S {
                    S {
                        #[cfg(test)]
                        a: A << B > ::core::u32::MIN,
                        b: {
                            // wings:loopback-only
                            let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                        },
                        c: 1>=0,
                    }
                }
            """,
            "g1_struct_literal_spaced_lshift_path_block": """
                pub fn f() -> S {
                    S {
                        #[cfg(test)]
                        a: m::x << 1 > ::std::mem::size_of::<u8>(),
                        b: {
                            // wings:loopback-only
                            let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                        },
                        c: 1 > { 0 },
                    }
                }
            """,
            "hrtb_for_lifetime_trait_bound": """
                pub fn f<#[cfg(test)] T: for<'a> Tr<'a>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
            "hrtb_for_lifetime_spaced_qpath": """
                impl<#[cfg(test)] T: for<'a> PartialEq <<&'a u8 as H>::O>> S {
                    pub fn bad() {
                        // wings:loopback-only
                        let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                    }
                }
            """,
            "ref_lifetime_qpath_assoc": """
                pub fn f<#[cfg(test)] T: Tr<Item = &'static <u8 as A>::B>>() {
                    // wings:loopback-only
                    let _ = ::std::net::TcpStream::connect("198.51.100.1:80");
                }
            """,
        }
        for name, src in r2_cases.items():
            with self.subTest(r2_case=name):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    rs = root / f"crates/wings-app/src/{name}.rs"
                    rs.parent.mkdir(parents=True)
                    rs.write_text(src, encoding="utf-8")
                    report = check_gates.run_checks(root)
                    errs = [
                        f for f in report["findings"] if f["rule"] == "R2" and f["severity"] == "ERROR"
                    ]
                    self.assertEqual(len(errs), 1, errs)
                    self.assertIn("forbidden outside `wings-protocol`", str(errs[0]["message"]))

        r3_cases = {
            "g1_ui_fn": 'pub fn f<#[cfg(test)] T: PartialEq <<u8 as H>::O>>() -> &\'static str { "#ff00ff" }\n',
            "g1_ui_trait": 'pub trait Q<#[cfg(test)] T: PartialEq <<u8 as H>::O>> { const C: &str = "#ff00ff"; }\n',
            "g2_ui_alias_const": (
                'pub type U<#[cfg(test)] const N: usize >= '
                '[u8; { const C: &str = "#ff00ff"; C.len() }];\n'
            ),
            "g2_ui_trait_default_ge": (
                'pub trait Q<#[cfg(test)] T: Tr<u8 >= ()> { const C: &str = "#ff00ff"; }\n'
            ),
            "g1_ui_struct_lit_spaced_lshift": (
                "pub fn f(x: usize) -> S { S { #[cfg(test)] a: x << 1 > ::std::mem::size_of::<u8>(), "
                'b: "#ff00ff", c: 1 > ::core::mem::size_of::<u8>() } }\n'
            ),
            "g1_ui_hrtb": 'pub fn f<#[cfg(test)] T: for<\'a> Tr<\'a>>() { let _ = "#ff00ff"; }\n',
            "g1_ui_ref_lifetime_qpath": (
                'pub fn f<#[cfg(test)] T: Tr<Item = &\'static <u8 as A>::B>>() { let _ = "#ff00ff"; }\n'
            ),
        }
        for name, src in r3_cases.items():
            with self.subTest(r3_case=name):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    rs = root / f"crates/wings-ui/src/{name}.rs"
                    rs.parent.mkdir(parents=True)
                    rs.write_text(src, encoding="utf-8")
                    report = check_gates.run_checks(root)
                    errs = [
                        f for f in report["findings"] if f["rule"] == "R3" and f["severity"] == "ERROR"
                    ]
                    self.assertEqual(len(errs), 1, errs)

    def test_g3_g4_root_anchored_std_and_doc_comment_bridge(self) -> None:
        self.write(
            "crates/wings-app/src/g3_shadow.rs",
            """
            #[cfg(test)]
            mod shadow {
                use tokio as std;
                #[test]
                fn use_tokio() {
                    // wings:loopback-only
                    let _ = std::net::TcpStream::connect("127.0.0.1:80");
                }
            }
            #[cfg(test)]
            mod mod_shadow {
                mod std { pub use ::tokio::net; }
                fn use_mod() {
                    // wings:loopback-only
                    let _ = std::net::TcpStream::connect("127.0.0.1:81");
                    // wings:loopback-only
                    let _ = crate::std::net::TcpStream::connect("127.0.0.1:82");
                    // wings:loopback-only
                    let _ = self::std::net::TcpStream::connect("127.0.0.1:83");
                    // wings:loopback-only
                    let _ = super::std::net::TcpStream::connect("127.0.0.1:84");
                    // wings:loopback-only
                    let _ = r#use::std::net::TcpStream::connect("127.0.0.1:85");
                    // wings:loopback-only
                    let _ = :::std::net::TcpStream::connect("127.0.0.1:86");
                    // wings:loopback-only
                    let _ = foo ::std::net::TcpStream::connect("127.0.0.1:87");
                    // wings:loopback-only
                    let _ = r#let::std::net::TcpStream::connect("127.0.0.1:88");
                }
            }
            """,
        )
        self.write(
            "crates/wings-app/src/g4_doc_bridge.rs",
            """
            #[cfg(test)]
            mod tests {
                // wings:loopback-only
                /// outer doc breaks annotation adjacency
                fn bridged_outer() -> ::std::net::TcpStream { todo!() }
                // wings:loopback-only
                //! inner doc breaks annotation adjacency
                fn bridged_inner() -> ::std::net::TcpStream { todo!() }
                // wings:loopback-only
                /// outer doc
                // trailing note
                fn bridged_mixed() -> ::std::net::TcpStream { todo!() }
            }
            #[gpui::test]
            fn unanchored_gpui() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:90");
            }
            #[tokio::test]
            async fn unanchored_tokio() {
                // wings:loopback-only
                let _ = ::std::net::TcpStream::connect("127.0.0.1:91");
            }
            """,
        )
        self.write(
            "crates/wings-webview/src/g4_webview_bridge.rs",
            "// wings:loopback-only\n/// doc\nuse std::net::TcpStream;\n",
        )
        # Unanchored #[gpui::test] remains test-exempt for R3 in UI crates.
        self.write(
            "crates/wings-ui/src/g4_ui_gpui_test.rs",
            '#[gpui::test]\nfn ui_test() { let _ = "#ff00ff"; }\n',
        )
        self.assertEqual(self.findings_for("R3"), [])
        errs = self.findings_for("R2", "ERROR")
        self.assertEqual(
            sorted((str(e["file"]), int(str(e["line"]))) for e in errs),
            [
                ("crates/wings-app/src/g3_shadow.rs", 8),
                ("crates/wings-app/src/g3_shadow.rs", 16),
                ("crates/wings-app/src/g3_shadow.rs", 18),
                ("crates/wings-app/src/g3_shadow.rs", 20),
                ("crates/wings-app/src/g3_shadow.rs", 22),
                ("crates/wings-app/src/g3_shadow.rs", 24),
                ("crates/wings-app/src/g3_shadow.rs", 26),
                ("crates/wings-app/src/g3_shadow.rs", 28),
                ("crates/wings-app/src/g3_shadow.rs", 30),
                ("crates/wings-app/src/g4_doc_bridge.rs", 6),
                ("crates/wings-app/src/g4_doc_bridge.rs", 9),
                ("crates/wings-app/src/g4_doc_bridge.rs", 13),
                ("crates/wings-app/src/g4_doc_bridge.rs", 18),
                ("crates/wings-app/src/g4_doc_bridge.rs", 23),
                ("crates/wings-webview/src/g4_webview_bridge.rs", 3),
            ],
            errs,
        )

    # --- R11: gpui-measure-text-style ---

    def test_r11_measure_closure_text_style(self) -> None:
        self.write(
            "crates/wings-composer/src/bad_measure.rs",
            """
            pub fn request_layout(window: &mut Window) {
                let captured = window.text_style();
                let _ = captured;
                window.request_measured_layout(
                    Style { size: size(px(1.0), px(2.0)), ..Default::default() },
                    move |_known, _avail, win, _cx| {
                        let _s = win.text_style();
                        size(px(10.0), px(10.0))
                    },
                );
            }
            """,
        )
        self.write(
            "crates/wings-transcript/src/good_measure.rs",
            """
            pub fn request_layout(window: &mut Window) {
                let captured = window.text_style();
                window.request_measured_layout(Style::default(), move |_known, _avail, _win, _cx| {
                    // window.text_style() inside comment is ignored
                    let _hint = "window.text_style() inside string is ignored";
                    let _ = &captured;
                    size(px(10.0), px(10.0))
                });
            }
            #[cfg(test)]
            mod tests {
                fn allowed_in_test(window: &mut Window) {
                    window.request_measured_layout(Style::default(), move |_, _, w, _| {
                        let _s = w.text_style();
                    });
                }
            }
            """,
        )
        errs = self.findings_for("R11", "ERROR")
        self.assertEqual(
            [(e["file"], e["line"]) for e in errs],
            [("crates/wings-composer/src/bad_measure.rs", 8)],
            errs,
        )

    # --- R13: scaled-sizes ---

    def test_r13_sizes_and_faces_follow_settings(self) -> None:
        self.write(
            "crates/wings-sidebar/src/bad_size.rs",
            """
            use gpui::{Styled, div, px};
            fn row() -> Div {
                use gpui::{ParentElement, px};
                div().h(gpui::px(20.0)).font_family(wings_ui::theme::FONT_BODY)
            }
            fn width(b: Bounds<Pixels>) -> [f32; 1] { [b.size.width].map(f32::from) }
            """,
        )
        self.write(
            "crates/wings-sidebar/src/good_size.rs",
            """
            use gpui::{Pixels, Styled, div};
            use wings_ui::scale::{design, px};
            // gpui::px in a comment is ignored
            const HALF: f32 = f32::from(1_u8) / 2.0;
            fn row(h: Pixels) -> Div {
                div().h(px(design(h) + 2.0)).font_family(wings_ui::faces::body()).font_family(FONT_MONO)
            }
            #[cfg(test)]
            mod tests {
                use gpui::px;
            }
            """,
        )
        self.write("crates/wings-ui/src/scale.rs", "fn px(v: f32) -> Pixels { gpui::px(v) }\n")
        self.write("crates/wings-webview/src/host.rs", "use gpui::px;\n")
        errs = self.findings_for("R13", "ERROR")
        self.assertEqual(
            [(e["file"], e["line"]) for e in errs],
            [("crates/wings-sidebar/src/bad_size.rs", n) for n in (2, 4, 5, 5, 7)],
            errs,
        )

    # --- R14: static-group-names ---

    def test_r14_static_group_names(self) -> None:
        self.write(
            "crates/wings-sidebar/src/bad_groups.rs",
            """
            use gpui::{SharedString, div};
            fn bad(id: SharedString, msg_id: &str, row: Row) {
                let _ = div().group(format!("row-{msg_id}"));
                let _ = div().group_hover(SharedString::from(format!("r-{msg_id}")), |s| s);
                let _ = div().group_active(id.clone(), |s| s);
                let _ = div().group(row.id.clone());
                let g = SharedString::from(format!("bound-{msg_id}"));
                let _ = div().group(g.clone());
                let (tg, sel) = (format!("tup-{msg_id}"), "sel");
                let _ = div().group_hover(tg, |s| s);
                let _ = sel;
                let h = item_id("k", msg_id, 0);
                let _ = div().group(h);
                let (sg, _) = (format!("shadow-{msg_id}"), "x");
                let sg = SharedString::from(sg);
                let _ = div().group(sg);
                // wings:allow-group:
                let _ = div().group(format!("no-reason-{msg_id}"));
            }
            """,
        )
        self.write(
            "crates/wings-shell/src/tab_strip.rs",
            'fn ok_exc() { let id = "portal-tab-scroll-left"; let _ = div().group(id); }\n',
        )
        self.write(
            "crates/wings-sidebar/src/good_groups.rs",
            """
            use gpui::{SharedString, div};
            const ROW_GROUP: &str = "sidebar-row";
            fn good(msg_id: &str, other: &str) {
                let _ = div().group("literal-row").group_hover(ROW_GROUP, |s| s);
                let g = SharedString::new_static("static-row");
                let _ = div().group(g.clone()).group_active(g, |s| s);
                let (tg, sel) = (SharedString::new_static(ROW_GROUP), format!("sel-{msg_id}"));
                let _ = div().group(tg);
                let _ = sel;
                // Non-GPUI two-argument `.group(a, b)` helper is ignored.
                let _ = other.group(msg_id, 1);
                // wings:allow-group: fixed finite set documented here
                let _ = div().group(format!("allowed-{msg_id}"));
            }
            #[cfg(test)]
            mod tests {
                fn t(id: &str) { let _ = div().group(format!("ok-in-test-{id}")); }
            }
            """,
        )
        errs = self.findings_for("R14", "ERROR")
        self.assertEqual(
            [(e["file"], e["line"]) for e in errs],
            [("crates/wings-sidebar/src/bad_groups.rs", n) for n in (4, 5, 6, 7, 9, 11, 14, 17, 19)],
            errs,
        )
        self.assertTrue(
            all("GroupHitboxes" in e["message"] for e in errs[:-1]),
            errs,
        )

    # --- R15: news-entry ---
    def test_r15_news_entry_warns_without_failing(self) -> None:
        import subprocess

        def git(*args: str) -> str:
            res = subprocess.run(
                ["git", "-C", str(self.root), *args],
                check=True,
                capture_output=True,
                text=True,
                env={
                    **{k: v for k, v in __import__("os").environ.items() if not k.startswith("GIT_")},
                    "GIT_AUTHOR_NAME": "Test",
                    "GIT_AUTHOR_EMAIL": "test@example.invalid",
                    "GIT_COMMITTER_NAME": "Test",
                    "GIT_COMMITTER_EMAIL": "test@example.invalid",
                },
            )
            return res.stdout.strip()

        self.write("NEWS.md", "# What's new\n\n## Update 1 — 2026-12-29\n\n- Initial note.\n")
        self.write("crates/wings-ui/src/a.rs", "pub fn a() {}\n")
        git("init", "-q", "-b", "main")
        git("add", ".")
        git("commit", "-qm", "base")
        base = git("rev-parse", "HEAD")

        # 1. Changing crates/ without a new NEWS section warns, does not fail.
        self.write("crates/wings-ui/src/a.rs", "pub fn a() { let _ = 1; }\n")
        git("add", ".")
        git("commit", "-qm", "change crate")
        report = check_gates.run_checks(self.root, check_gates.GateConfig(news_base=base))
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["exit_code"], 0, report)
        warns = [f for f in report["findings"] if f["rule"] == "R15" and f["severity"] == "WARNING"]
        self.assertEqual(len(warns), 1, report["findings"])
        self.assertIn("NEWS.md", warns[0]["message"])

        # 2. Editing NEWS.md without raising the section number still warns.
        self.write("NEWS.md", "# What's new\n\n## Update 1 — 2026-12-29\n\n- Edited typo.\n")
        git("add", ".")
        git("commit", "-qm", "edit typo")
        report = check_gates.run_checks(self.root, check_gates.GateConfig(news_base=base))
        self.assertTrue(report["ok"])
        warns = [f for f in report["findings"] if f["rule"] == "R15" and f["severity"] == "WARNING"]
        self.assertEqual(len(warns), 1, report["findings"])

        # 3. Adding a higher NEWS section clears the warning.
        self.write(
            "NEWS.md",
            "# What's new\n\n## Update 2 — 2026-12-30\n\n- Second note.\n\n## Update 1 — 2026-12-29\n\n- Initial note.\n",
        )
        git("add", ".")
        git("commit", "-qm", "add update 2")
        report = check_gates.run_checks(self.root, check_gates.GateConfig(news_base=base))
        self.assertTrue(report["ok"])
        warns = [f for f in report["findings"] if f["rule"] == "R15"]
        self.assertEqual(warns, [], report["findings"])

        # 4. Changing only a non-crates file does not warn.
        base2 = git("rev-parse", "HEAD")
        self.write("tools/note.txt", "hello\n")
        git("add", ".")
        git("commit", "-qm", "change tool")
        report = check_gates.run_checks(self.root, check_gates.GateConfig(news_base=base2))
        self.assertEqual([f for f in report["findings"] if f["rule"] == "R15"], [])

        # 5. Section with more than 8 items warns without failing.
        items = "".join(f"- Item {i}.\n" for i in range(1, 10))
        self.write("NEWS.md", f"# What's new\n\n## Update 3 — 2026-12-30\n\n{items}")
        report = check_gates.run_checks(self.root, check_gates.GateConfig(news_base=base2))
        self.assertTrue(report["ok"])
        warns = [f for f in report["findings"] if f["rule"] == "R15" and f["severity"] == "WARNING"]
        self.assertTrue(any("8" in w["message"] for w in warns), warns)


if __name__ == "__main__":
    unittest.main()
