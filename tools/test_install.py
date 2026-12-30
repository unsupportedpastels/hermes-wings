"""Tests for tools/install.sh, using stand-ins for macOS tools, downloads and both builds."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from io import BytesIO
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
ROOT = TOOLS_DIR.parent
APP = "Hermes Wings.app"
EXE = Path("Contents") / "MacOS" / "hermes-wings"

STUBS = {
    "uname": 'if [[ "${1:-}" == -m ]]; then echo arm64; else echo Darwin; fi',
    "id": "echo 501",
    "sysctl": "echo 1",
    "sw_vers": 'echo "${MACOS:-15.5}"',
    "xcode-select": '[[ "${NO_XCODE:-0}" == 0 ]]',
    "xcodebuild": 'if [[ -n "${XCODE_ERROR:-}" ]]; then echo "$XCODE_ERROR" >&2; exit 69; fi; echo Xcode 26.0',
    "xcrun": '[[ "${NO_METAL:-0}" == 0 ]]',
    "df": 'echo header; echo "disk 0 0 $((${FREE_GB:-100} * 1048576)) 0% /"',
    "codesign": "exit 0",
    "open": 'echo "open $*" >> "$CALLS"',
    "ps": "exit 0",
    "lsof": '[[ ! -e "$RUNNING" ]] || echo 4242',
    "rustc": 'echo "rustc ${RUSTC_VERSION:-1.2.3} (0000 2026-01-01)"',
    "cargo": "exit 0",
    # Serves the archives the test prepared, by file name.
    "curl": (
        'echo "curl ${@: -1}" >> "$CALLS"\n'
        'while [[ "$1" != --output ]]; do shift; done\n'
        'cp "$ARCHIVES/$(basename "$3")" "$2"'
    ),
    "plutil": (
        f"exec '{sys.executable}' -I -c '\n"
        "import json, sys\n"
        "value = json.load(open(sys.argv[2]))\n"
        'for part in sys.argv[1].split("."):\n'
        "    value = value[int(part)] if isinstance(value, list) else value[part]\n"
        "print(value)' \"$2\" \"$6\""
    ),
    # Refuses to move the old app aside when asked to, as macOS can do.
    "mv": 'if [[ "${NO_MOVE:-0}" == 1 && "$2" == *.previous ]]; then exit 1; fi\nexec /bin/mv "$@"',
}
BUILD_WEBAPP = """
echo "args $*" >> "$CALLS"
echo "pages node=$(command -v node) pnpm=$(command -v pnpm) HOME=$HOME" >> "$CALLS"
while [[ "$1" != --out ]]; do shift; done
echo "root=$(git -C "$(dirname "$2")" rev-parse --show-toplevel)" >> "$CALLS"
[[ "${PAGES_FAIL:-0}" == 0 ]] || { echo "page build broke"; exit 7; }
mkdir -p "$2"; echo pages > "$2/index.html"
"""
MAC_BUILD = """
MIN_MACOS_VERSION="${WINGS_MIN_MACOS_VERSION:-14.0}"
echo "app $*" >> "$CALLS"
[[ "${APP_FAIL:-0}" == 0 ]] || { echo "compiler broke"; exit 9; }
[[ "${STARTS_DURING_BUILD:-0}" == 0 ]] || touch "$RUNNING"
while [[ $# -gt 0 ]]; do
  case "$1" in --out-dir) out="$2" ;; --webapp-dir) pages="$2" ;; esac
  shift
done
app="$out/Hermes Wings.app/Contents"
rm -rf "$out"; mkdir -p "$app/MacOS" "$app/Resources"
cp -R "$pages" "$app/Resources/dist-webapp"
cp "$NEW_EXE" "$app/MacOS/hermes-wings"
"""
NEW_EXE = '[[ "$1" == --check-startup && "$0" != *"${FAIL_CHECK_IN:-nowhere}"* ]] || exit 3\necho "hermes-wings new HOME=$HOME"'
OLD_EXE = 'echo "hermes-wings old"'


def write_exec(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/bash\n{body}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


def archive(path: Path, mode: str, names: list[str]) -> str:
    with tarfile.open(path, mode) as tar:
        for name in names:
            data = b"#!/bin/sh\n"
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), 0o755
            tar.addfile(info, BytesIO(data))
    return hashlib.sha256(path.read_bytes()).hexdigest()


class InstallTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(os.path.realpath(tmp.name))
        self.clone = self.root / "a clone"
        self.dest = self.root / "my apps"
        self.app = self.dest / APP
        self.build = self.clone / "target" / "install"
        self.calls = self.root / "calls.log"
        self.calls.touch()
        for name in ("home", "tmp", "archives", "my apps"):
            (self.root / name).mkdir()
        for name, body in STUBS.items():
            write_exec(self.root / "bin" / name, body)
        if shutil.which("shasum") is None:
            write_exec(self.root / "bin" / "shasum", 'shift 2; exec sha256sum "$@"')

        tools = self.clone / "tools"
        (tools / "mac-build").mkdir(parents=True)
        shutil.copy(TOOLS_DIR / "install.sh", tools / "install.sh")
        shutil.copy(TOOLS_DIR / "mac-build" / "common.sh", tools / "mac-build" / "common.sh")
        write_exec(tools / "build-webapp.sh", BUILD_WEBAPP)
        write_exec(tools / "mac-build-wings.sh", MAC_BUILD)
        write_exec(self.root / "new-exe", NEW_EXE)
        workflow = self.clone / ".github" / "workflows" / "ci.yml"
        workflow.parent.mkdir(parents=True)
        workflow.write_text('env:\n  RUST_TOOLCHAIN: "1.2.3"\n', encoding="utf-8")
        self.env = {
            "HOME": str(self.root / "home"),
            "TMPDIR": str(self.root / "tmp"),
            "PATH": f"{self.root / 'bin'}:/usr/bin:/bin",
            "CALLS": str(self.calls),
            "RUNNING": str(self.root / "running"),
            "ARCHIVES": str(self.root / "archives"),
            "NEW_EXE": str(self.root / "new-exe"),
            "WINGS_HERMES_REPO": str(self.root / "hermes-agent"),
            "WINGS_APPLICATIONS_DIR": str(self.root / "no such folder"),
        }
        archives = self.root / "archives"
        self.sums = {
            "node.tar.xz": archive(archives / "node.tar.xz", "w:xz", ["node-v1/bin/node"]),
            "exe.tgz": archive(archives / "exe.tgz", "w:gz", ["package/pnpm", "package/package.json"]),
            "pnpm.tgz": archive(archives / "pnpm.tgz", "w:gz", ["package/dist/a.js", "package/README.md"]),
        }
        self.pin_hermes(self.sums)

    def pin_hermes(self, sums: dict[str, str]) -> None:
        """Commits a lock file with these checksums and pins that commit."""
        repo = self.root / "hermes-agent"
        shutil.rmtree(repo, ignore_errors=True)
        entry = {name: {"sha256": value, "url": f"https://files.example.test/{name}"} for name, value in sums.items()}
        lock = {"packages": {
            "node": {"version": "1", "artifacts": {"darwin-arm64": entry["node.tar.xz"]}},
            "pnpm": {"version": "2", "artifacts": {"darwin-arm64": [entry["exe.tgz"], entry["pnpm.tgz"]]}},
        }}
        (repo / "pm").mkdir(parents=True)
        (repo / "pm" / "lock.json").write_text(json.dumps(lock), encoding="utf-8")
        git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.test"]
        for args in (["init", "-q"], ["add", "."], ["commit", "-q", "-m", "lock"]):
            subprocess.run([*git, *args], env=self.env, check=True, capture_output=True)
        head = subprocess.run([*git, "rev-parse", "HEAD"], env=self.env, check=True, capture_output=True, text=True)
        manifest = self.clone / "crates" / "wings-tokens" / "design-manifest.json"
        manifest.parent.mkdir(parents=True, exist_ok=True)
        manifest.write_text(json.dumps({"source": {"commit_full": head.stdout.strip()}}), encoding="utf-8")

    def install(self, *args: str, dest: bool = True, **env: str) -> subprocess.CompletedProcess[str]:
        where = ["--dest", str(self.dest)] if dest else []
        return subprocess.run(
            ["bash", str(self.clone / "tools" / "install.sh"), *where, *args],
            env={**self.env, **env}, cwd=self.root, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, check=False, timeout=60,
        )

    def old_app(self, folder: Path | None = None) -> None:
        write_exec((folder or self.app) / EXE, OLD_EXE)
        pages = (folder or self.app) / "Contents" / "Resources" / "dist-webapp"
        pages.mkdir(parents=True)
        (pages / "index.html").write_text("old pages", encoding="utf-8")

    def tree(self) -> set[str]:
        return {str(p.relative_to(self.root)) for p in self.root.rglob("*") if ".git" not in p.parts}

    def assert_app(self, which: str) -> None:
        self.assertEqual(os.listdir(self.dest), [APP])
        self.assertIn(f"hermes-wings {which}", (self.app / EXE).read_text(encoding="utf-8"))

    def test_stage_does_not_replace_an_existing_destination(self) -> None:
        self.dest = self.root / "fresh staging folder"
        self.app = self.dest / APP
        res = self.install("--stage-only")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        self.assertNotEqual(self.install("--stage-only").returncode, 0)
        self.assert_app("new")

    def test_installs_and_writes_only_to_the_build_and_destination_folders(self) -> None:
        before = self.tree()
        res = self.install("--keep-build")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        self.assertIn(f"DONE: {self.app}", res.stdout)
        self.assertEqual((self.app / "Contents/Resources/dist-webapp/index.html").read_text(encoding="utf-8"), "pages\n")
        new = {p for p in self.tree() - before if not p.startswith(("a clone/target", f"my apps/{APP}"))}
        self.assertEqual(new, set())
        calls = self.calls.read_text(encoding="utf-8")
        self.assertIn(f"node={self.build}/tools/node/bin/node pnpm={self.build}/tools/pnpm/pnpm", calls)
        self.assertIn(f"HOME={self.build}/home", calls)
        self.assertIn(f"hermes-wings new HOME={self.build}/home", res.stdout)
        self.assertRegex(calls, r"app --release --locked .*--toolchain-bin \S*/bin\n")
        self.assertNotIn("open ", calls)

        # The next run reuses the pages; a run without --keep-build cleans up behind itself.
        self.calls.write_text("", encoding="utf-8")
        res = self.install("--open")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        calls = self.calls.read_text(encoding="utf-8")
        self.assertNotIn("curl", calls)
        self.assertNotIn("pages ", calls)
        self.assertIn(f"open {self.app}", calls)
        self.assertFalse((self.clone / "target").exists())

    def test_everything_missing_is_listed_before_any_work(self) -> None:
        before = self.tree()
        res = self.install(MACOS="13.6", NO_XCODE="1", RUSTC_VERSION="1.2.4", FREE_GB="1")
        if Path("/Applications/Xcode.app").exists():
            self.skipTest("this Mac has Xcode in the place the script always checks")
        self.assertEqual(res.returncode, 1)
        for text in ("macOS 14.0 or newer (this Mac has 13.6)", "App Store", "--default-toolchain 1.2.3", "free disk space"):
            self.assertIn(text, res.stderr)
        self.assertIn("4. ", res.stderr)
        self.assertIn("nothing was changed", res.stderr)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.calls.read_text(encoding="utf-8"), "")

    def test_disk_check_counts_reusable_build_same_fs_only(self) -> None:
        write_exec(self.root / "bin" / "du", 'echo "${DU_KB:-0}\t${@: -1}"')
        res = self.install("--dry-run", FREE_GB="4")
        self.assertEqual(res.returncode, 1)
        self.assertIn("install: DISK_SPACE", res.stderr)
        self.assertIn("reusable_kb=0", res.stderr)

        build = self.clone / "target" / "install"
        build.mkdir(parents=True)
        ok = self.install("--dry-run", FREE_GB="4", DU_KB=str(5 * 1048576))
        self.assertEqual(ok.returncode, 0, ok.stderr)

        staged = self.root / "staged"
        clear = self.install(
            "--stage-only", "--dest", str(staged), "--dry-run", FREE_GB="0", DU_KB=str(9 * 1048576)
        )
        self.assertEqual(clear.returncode, 0, clear.stderr)
        self.assertIn("install: DISK_SPACE_CLEAR", clear.stderr)

        # Symlinked build folder is never counted as reusable.
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        shutil.rmtree(build)
        build.symlink_to(elsewhere)
        sym = self.install("--dry-run", FREE_GB="4", DU_KB=str(5 * 1048576))
        self.assertEqual(sym.returncode, 1)
        self.assertIn("reusable_kb=0", sym.stderr)

    def test_each_missing_tool_names_its_command(self) -> None:
        res = self.install(XCODE_ERROR="You have not agreed to the Xcode license agreements")
        self.assertIn("sudo xcodebuild -license accept", res.stderr)
        self.assertNotIn("App Store", res.stderr)
        res = self.install(XCODE_ERROR="tool 'xcodebuild' requires Xcode")
        self.assertIn("App Store", res.stderr)
        rustup = self.root / "home" / ".cargo" / "bin" / "rustup"
        write_exec(rustup, "exit 1")
        res = self.install(RUSTC_VERSION="1.2.4")
        self.assertIn(f'"{rustup}" toolchain install 1.2.3 --profile minimal', res.stderr)
        res = self.install(NO_METAL="1")
        if res.returncode == 0:
            self.skipTest("this Mac has a mounted Metal toolchain")
        self.assertIn("xcodebuild -downloadComponent MetalToolchain", res.stderr)

    def test_rustup_toolchain_is_used_when_another_version_is_the_default(self) -> None:
        bin_dir = self.root / "home" / ".rustup" / "toolchains" / "1.2.3-aarch64-apple-darwin" / "bin"
        for name in ("cargo", "rustc"):
            write_exec(bin_dir / name, "exit 0")
        res = self.install(RUSTC_VERSION="1.2.4")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn(f"--toolchain-bin {bin_dir}\n", self.calls.read_text(encoding="utf-8"))

    def test_a_wrong_checksum_stops_the_install(self) -> None:
        for name in self.sums:
            with self.subTest(name=name):
                self.pin_hermes({**self.sums, name: "0" * 64})
                res = self.install()
                self.assertEqual(res.returncode, 1)
                self.assertIn(f"wrong checksum for https://files.example.test/{name}", res.stderr)
                self.assertNotIn("pages ", self.calls.read_text(encoding="utf-8"))
                self.assertEqual(os.listdir(self.build / "tools" / "node"), [])
                self.assertEqual(os.listdir(self.dest), [])
                shutil.rmtree(self.build)

    def test_a_running_app_is_never_replaced(self) -> None:
        self.old_app()
        res = self.install(STARTS_DURING_BUILD="1")
        self.assertEqual(res.returncode, 1)
        self.assertIn("Hermes Wings is running (process 4242). Quit it", res.stderr)
        self.assert_app("old")

        before = self.tree()
        self.calls.write_text("", encoding="utf-8")
        res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn("Nothing was changed", res.stderr)
        self.assertEqual(self.calls.read_text(encoding="utf-8"), "")
        self.assertEqual(self.tree(), before)

    def test_the_old_app_comes_back_when_the_new_one_fails(self) -> None:
        self.old_app()
        for where, text in ((".Hermes Wings.new", "Nothing was replaced"), (APP, "the previous app is back")):
            with self.subTest(where=where):
                res = self.install(FAIL_CHECK_IN=where)
                self.assertEqual(res.returncode, 1)
                self.assertIn(text, res.stderr)
                self.assert_app("old")
        res = self.install(NO_MOVE="1")
        self.assertEqual(res.returncode, 1)
        self.assertIn("cannot move the old app aside", res.stderr)
        self.assert_app("old")
        self.assertEqual(self.install().returncode, 0)
        self.assert_app("new")

        # Without an old app, a failed one is not left behind.
        shutil.rmtree(self.app)
        self.assertEqual(self.install(FAIL_CHECK_IN=APP).returncode, 1)
        self.assertEqual(os.listdir(self.dest), [])

    def test_a_run_killed_during_the_swap_is_repaired_by_the_next_one(self) -> None:
        backup = self.dest / ".Hermes Wings.previous"
        self.old_app(backup)
        self.assertEqual(self.install(APP_FAIL="1").returncode, 1)
        self.assert_app("old")
        # The new app was in place already, and the backup only half deleted.
        (backup / "Contents").mkdir(parents=True)
        self.assertEqual(self.install(APP_FAIL="1").returncode, 1)
        self.assert_app("old")

    def test_a_second_run_continues_after_a_failure(self) -> None:
        res = self.install(PAGES_FAIL="1")
        self.assertEqual(res.returncode, 1)
        self.assertIn("page build broke", res.stderr)
        self.assertIn("exit code 7", res.stderr)
        res = self.install(APP_FAIL="1")
        self.assertEqual(res.returncode, 1)
        self.assertIn("compiler broke", res.stderr)
        self.assertEqual(os.listdir(self.dest), [])
        self.assertEqual(self.calls.read_text(encoding="utf-8").count("curl"), 3)
        self.calls.write_text("", encoding="utf-8")
        self.assertEqual(self.install().returncode, 0)
        self.assert_app("new")
        self.assertNotIn("curl", self.calls.read_text(encoding="utf-8"))

    def test_page_patches_are_passed_in_order_when_there_are_any(self) -> None:
        self.assertEqual(self.install("--keep-build").returncode, 0)
        calls = self.calls.read_text(encoding="utf-8")
        self.assertRegex(calls, r"args --repo .* --out \S.*/web/pages\n")
        self.assertNotIn("--patch", calls)

        # An update that brings patches does not reuse the pages built without them.
        patches = self.clone / "tools" / "webapp-patches"
        patches.mkdir()
        for name in ("b.patch", "a.patch", "C.patch", "README.md"):
            (patches / name).write_text(name, encoding="utf-8")
        self.calls.write_text("", encoding="utf-8")
        self.assertEqual(self.install("--keep-build").returncode, 0)
        expected = "".join(f" --patch {patches / name}" for name in ("C.patch", "a.patch", "b.patch"))
        self.assertIn(f"/web/pages{expected}\n", self.calls.read_text(encoding="utf-8"))
        self.assertEqual(len(list(self.build.glob("pages-*"))), 1)

        self.calls.write_text("", encoding="utf-8")
        self.assertEqual(self.install("--keep-build").returncode, 0)
        self.assertNotIn("args ", self.calls.read_text(encoding="utf-8"))
        (patches / "a.patch").write_text("changed", encoding="utf-8")
        self.assertEqual(self.install().returncode, 0)
        self.assertIn("args ", self.calls.read_text(encoding="utf-8"))

    def test_the_pages_are_built_in_a_repository_of_their_own(self) -> None:
        # Otherwise the ignore rules of the clone change which class names end up in the pages.
        subprocess.run(["git", "init", "-q", str(self.clone)], env=self.env, check=True)
        self.assertEqual(self.install().returncode, 0)
        self.assertIn(f"root={self.build}/web\n", self.calls.read_text(encoding="utf-8"))

    def test_only_one_run_at_a_time(self) -> None:
        lock = self.build / "lock"
        lock.mkdir(parents=True)
        (lock / "pid").write_text(str(os.getpid()), encoding="utf-8")
        res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn(f"already running in this folder (process {os.getpid()})", res.stderr)
        self.assertTrue(lock.exists())
        # The lock of a run that was killed does not count.
        gone = subprocess.Popen(["true"])
        gone.wait()
        (lock / "pid").write_text(str(gone.pid), encoding="utf-8")
        self.assertEqual(self.install().returncode, 0)

    def test_destination_without_a_choice(self) -> None:
        res = self.install("--dry-run", dest=False, WINGS_APPLICATIONS_DIR=str(self.dest))
        self.assertIn(f"installs to:  {self.app}\n", res.stdout)
        res = self.install(dest=False)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertTrue((self.root / "home" / "Applications" / APP / EXE).is_file())

    def test_dry_run_changes_nothing(self) -> None:
        self.old_app()
        before = self.tree()
        res = self.install("--dry-run")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("dry run: nothing was changed", res.stdout)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.calls.read_text(encoding="utf-8"), "")

    def test_wrong_usage(self) -> None:
        for args in (["--dest"], ["--dest", ""], ["--nope"]):
            with self.subTest(args=args):
                self.assertEqual(self.install(*args, dest=False).returncode, 2)

    def test_versions_come_from_the_files_that_own_them(self) -> None:
        manifest = Path("crates/wings-tokens/design-manifest.json")
        for path in (manifest, Path(".github/workflows/ci.yml"), Path("tools/mac-build-wings.sh")):
            shutil.copy(ROOT / path, self.clone / path)
        pin = json.loads((ROOT / manifest).read_text(encoding="utf-8"))["source"]["commit_full"]
        res = self.install("--dry-run", MACOS="1.0")
        self.assertRegex(res.stderr, r"macOS 1\d\.\d or newer")
        rust = re.search(r"--default-toolchain (\d+\.\d+\.\d+)", res.stderr)
        assert rust is not None
        self.assertIn(rust.group(1), (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
        res = self.install("--dry-run", RUSTC_VERSION=rust.group(1))
        self.assertIn(f"hermes-agent {pin} ", res.stdout)
        # The pages belong to the same Hermes Desktop version as the native code.
        source = (ROOT / "crates/wings-protocol/src/lib.rs").read_text(encoding="utf-8")
        base = re.search(r'BASELINE_REV: &str = "([0-9a-f]+)"', source)
        assert base is not None
        self.assertTrue(pin.startswith(base.group(1)))


if __name__ == "__main__":
    unittest.main()
