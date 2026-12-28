"""Tests for tools/mac-build-wings.sh test runs, using stand-ins for macOS tools."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
SCRIPT = TOOLS_DIR / "mac-build-wings.sh"

STUBS = {
    "uname": 'if [[ "${1:-}" == -m ]]; then echo arm64; else echo Darwin; fi',
    "xcrun": '[[ "${NO_METAL:-0}" == 0 ]]',
    "sysctl": "echo 6",
    "rustc": "echo /nonexistent/rust",
    "getconf": "exit 1",
    # Drops the profile arguments, then runs the command itself.
    "sandbox-exec": 'while [[ "$1" == -f || "$1" == -D ]]; do shift 2; done\nexec "$@"',
    # Records its arguments, and acts like `cargo test` over two test programs.
    "cargo": (
        'echo "$*" >> "$CALLS"\n'
        '[[ "$1" == test ]] || exit 0\n'
        "command -v node >> \"$CALLS\" || true\n"
        "rc=0\n"
        'for program in $PROGRAMS; do "$CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER" "$program" || rc=101; done\n'
        "exit $rc"
    ),
}
FAILING = (
    "echo 'test a::ok ... ok'; echo 'test a::bad ... FAILED'\n"
    "printf '\\nfailures:\\n\\n---- a::bad stdout ----\\nboom\\n\\nfailures:\\n    a::bad\\n\\ntest result: FAILED\\n'\n"
    "exit 101"
)
HANGING = "echo 'test b::ok ... ok'; printf 'test b::stuck ... '; sleep 60 & wait"


def write_exec(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/bash\n{body}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


class MacBuildTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.src = self.root / "a clone"
        self.src.mkdir()
        (self.src / "Cargo.toml").write_text('[workspace.package]\nversion = "0.2.0"\n', encoding="utf-8")
        for name, body in STUBS.items():
            write_exec(self.root / "bin" / name, body)
        self.calls = self.root / "calls.log"
        # The usual system tools, without any Node.js this host may have.
        system = self.root / "system"
        system.mkdir()
        for folder in ("/usr/bin", "/bin"):
            for tool in Path(folder).iterdir():
                link = system / tool.name
                if tool.name != "node" and not link.is_symlink():
                    link.symlink_to(tool)
        self.env = {
            "HOME": str(self.root / "home"),
            "PATH": f"{self.root / 'bin'}:{system}",
            "CALLS": str(self.calls),
            "PROGRAMS": "",
        }
        (self.root / "home").mkdir()

    def build(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(SCRIPT), "--src-dir", str(self.src), *args],
            env={**self.env, **env}, capture_output=True, text=True, check=False, timeout=60,
        )

    def test_check_only_compiles_the_tests_too(self) -> None:
        res = self.build("--check-only")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(
            self.calls.read_text(encoding="utf-8").strip(),
            "check --target aarch64-apple-darwin -j 6 --workspace --all-targets",
        )

    def test_every_program_runs_and_every_failure_is_listed(self) -> None:
        programs = [
            write_exec(self.root / "p" / "hang-0123456789abcdef", HANGING),
            write_exec(self.root / "p" / "fail-0123456789abcdef", FAILING),
            write_exec(self.root / "p" / "crash", "kill -SEGV $$"),
            write_exec(self.root / "p" / "good", "echo 'test c::ok ... ok'"),
        ]
        started = time.monotonic()
        res = self.build("--test", "--test-timeout", "2", PROGRAMS=" ".join(map(str, programs)))
        self.assertLess(time.monotonic() - started, 40)
        self.assertEqual(res.returncode, 101, res.stderr)
        summary = res.stderr.rsplit("good", 1)[-1]
        self.assertIn("TIMED OUT after 2 s: hang in b::stuck", summary)
        self.assertIn("FAILED: fail: a::bad\n", summary)
        self.assertIn("FAILED: crash: signal 11", summary)
        self.assertIn("test c::ok ... ok", res.stdout)
        self.assertIn("--no-fail-fast", self.calls.read_text(encoding="utf-8"))

    @unittest.skipIf(
        any(Path(p).exists() for p in ("/opt/homebrew/bin/node", "/usr/local/bin/node")),
        "this host has Node.js in a place the script always checks",
    )
    def test_without_node_uses_the_bundled_one_or_says_what_is_skipped(self) -> None:
        res = self.build("--test")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("SKIPPED: node was not found", res.stdout)
        self.assertIn("--skip live_client::refetch_tests::repair_tests::", self.calls.read_text(encoding="utf-8"))

        self.calls.write_text("", encoding="utf-8")
        helper = write_exec(self.root / "helper", "echo v22.0.0")
        res = self.build("--test", "--helper-bin", str(helper))
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertNotIn("SKIPPED", res.stdout)
        calls = self.calls.read_text(encoding="utf-8")
        self.assertNotIn("--skip", calls)
        self.assertRegex(calls, r"/node-bin/node\n")

    def test_node_only_test_names_exist(self) -> None:
        text = (TOOLS_DIR / "mac-build" / "test.sh").read_text(encoding="utf-8")
        names = re.search(r"NODE_ONLY_TESTS=\((.*?)\)", text, re.S)
        assert names is not None
        app = TOOLS_DIR.parent / "crates" / "wings-app" / "src"
        source = (app / "refetch_tests.rs").read_text(encoding="utf-8")
        for name in names.group(1).split():
            last = name.removesuffix("::").rsplit("::", 1)[-1]
            self.assertRegex(source, rf"\b(mod|fn) {last}\b")

    def test_missing_metal_compiler_is_explained(self) -> None:
        res = self.build("--check-only", NO_METAL="1")
        if res.returncode == 0:
            self.skipTest("this Mac has a mounted Metal toolchain")
        self.assertIn("xcodebuild -downloadComponent MetalToolchain", res.stderr)

    def test_never_signs_deep(self) -> None:
        for path in [SCRIPT, *(TOOLS_DIR / "mac-build").glob("*.sh")]:
            self.assertNotRegex(path.read_text(encoding="utf-8"), r"codesign[^\n]*--deep")

    @unittest.skipUnless(sys.platform == "darwin", "needs sandbox-exec")
    def test_sandbox_allows_a_build_under_a_denied_folder_only(self) -> None:
        home = Path(os.path.realpath(self.root)) / "home"
        work = home / ".cache" / "build"
        for name in ("src", "target", "scratch", "iso", "cargo"):
            (work / name).mkdir(parents=True)
        (work / "src" / "ok.txt").write_text("ok", encoding="utf-8")
        (home / ".cache" / "other.txt").write_text("private", encoding="utf-8")
        params = {
            "ROOT": work / "src", "TARGET": work / "target", "SCRATCH": work / "scratch",
            "HOME_ISO": work / "iso", "CARGO_HOME": work / "cargo", "REAL_HOME": home,
            "REAL_HERMES": home / ".hermes", "REAL_KEYCHAIN": home / "Library" / "Keychains",
        }
        base = ["/usr/bin/sandbox-exec", "-f", str(TOOLS_DIR / "wings-test.sb")]
        for key, value in params.items():
            base += ["-D", f"{key}={value}"]

        def run(*cmd: str) -> int:
            return subprocess.run([*base, *cmd], capture_output=True, check=False, timeout=20).returncode

        self.assertEqual(run("/usr/bin/stat", str(home / ".cache")), 0)
        self.assertEqual(run("/bin/cat", str(work / "src" / "ok.txt")), 0)
        self.assertEqual(run("/usr/bin/touch", str(work / "target" / "new")), 0)
        self.assertNotEqual(run("/usr/bin/touch", str(work / "src" / "new")), 0)
        self.assertNotEqual(run("/bin/cat", str(home / ".cache" / "other.txt")), 0)
        self.assertNotEqual(run("/bin/ls", str(home / ".cache")), 0)

        # The wrapper still passes output on when the log itself is in a denied folder.
        log = home / ".cache" / "run.log"
        wrapper = work / "scratch" / "run-test"
        wrapper.write_bytes((TOOLS_DIR / "mac-build" / "run_test_program.py").read_bytes())
        wrapper.chmod(0o755)
        settings = ["WINGS_TEST_TIMEOUT=20", f"WINGS_TEST_SUMMARY={work / 'scratch' / 'summary.txt'}"]
        with log.open("wb") as out:
            subprocess.run(
                [*base, "/usr/bin/env", *settings, str(wrapper), "/bin/echo", "hello"],
                stdout=out, stderr=out, check=True, timeout=40,
            )
        self.assertEqual(log.read_text(encoding="utf-8"), "hello\n")


if __name__ == "__main__":
    unittest.main()
