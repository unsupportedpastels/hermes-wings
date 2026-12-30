"""Exercise the Linux installer without touching the real desktop or package manager."""

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .test_install import BUILD_WEBAPP, STUBS, archive, write_exec
else:
    from test_install import BUILD_WEBAPP, STUBS, archive, write_exec


class LinuxInstall(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.clone = self.root / "source tree"
        self.app = self.root / "my apps" / "Wings"
        self.home = self.root / "private home"
        self.home.mkdir()
        self.desktop = (
            self.home / ".local/share/applications/ai.nousresearch.hermes.wings.desktop"
        )
        self.build = self.clone / "target/install-linux"
        self.calls = self.root / "calls"
        self.calls.touch()
        tools = self.clone / "tools"
        tools.mkdir(parents=True)
        shutil.copy(Path(__file__).with_name("install-linux.sh"), tools)
        write_exec(tools / "build-webapp.sh", BUILD_WEBAPP)
        self.file("tools/webapp-patches/sample.patch", "test patch")
        self.file(".github/workflows/ci.yml", '  RUST_TOOLCHAIN: "1.2.3"')
        self.file("crates/wings-icons/assets/fonts/font.ttf", "font")
        self.file("crates/wings-icons/assets/brand/app-icon-light-png.png", "icon")
        for name in ["Cargo.toml", "Cargo.lock", "LICENSE", "THIRD-PARTY-NOTICES.txt"]:
            self.file(name, name)
        self.env = {
            "HOME": str(self.home),
            "PATH": f"{self.root}/bin:/usr/bin:/bin",
            "TMPDIR": str(self.root),
            "CALLS": str(self.calls),
            "ARCHIVES": str(self.root),
            "WINGS_HERMES_REPO": str(self.root / "source.git"),
        }
        bins = self.root / "bin"
        for name in ("curl", "id", "df", "rustc"):
            write_exec(bins / name, STUBS[name])
        write_exec(
            bins / "uname", "if [[ $1 == -m ]]; then echo x86_64; else echo Linux; fi"
        )
        write_exec(
            bins / "dpkg-query",
            '[[ " ${MISSING_PKGS:-} " != *" ${@: -1} "* ]] || exit 1; echo "install ok installed"',
        )
        write_exec(
            bins / "cargo",
            """
set -eu
echo "app $* $HOME" >> "$CALLS"
mkdir -p "$CARGO_TARGET_DIR/release"
cp "$ARCHIVES/program" "$CARGO_TARGET_DIR/release/hermes-wings"
""",
        )
        write_exec(
            self.root / "program",
            """
[[ $1 == --check-startup && $0 != *"${FAIL_CHECK_IN:-never-match}"* ]] || exit 5
echo "checked $0 $HOME" >> "$CALLS"
""",
        )
        for cmd in ["desktop-file-validate", "update-desktop-database", "xdg-mime"]:
            write_exec(
                bins / cmd,
                'echo "$0 $* $HOME" >> "$CALLS"; [[ ${FAIL_CMD:-} != "${0##*/}" ]]',
            )
        files = {
            "node.tar.xz": ["node/bin/node"],
            "exe.tgz": ["package/pnpm"],
            "pnpm.tgz": ["package/dist/pnpm.cjs"],
        }

        def artifact(name):
            return {
                "url": f"https://example.test/{name}",
                "sha256": archive(
                    self.root / name,
                    "w:xz" if name.endswith("xz") else "w:gz",
                    files[name],
                ),
            }

        packages = {
            "node": {
                "version": "1",
                "artifacts": {"linux-x64": artifact("node.tar.xz")},
            },
            "pnpm": {
                "version": "2",
                "artifacts": {"linux-x64": [artifact("exe.tgz"), artifact("pnpm.tgz")]},
            },
        }
        repo = Path(self.env["WINGS_HERMES_REPO"])
        (repo / "pm").mkdir(parents=True)
        (repo / "pm/lock.json").write_text(json.dumps({"packages": packages}))

        def git(*args):
            return subprocess.check_output(
                ["git", "-C", str(repo), *args], env=self.env, text=True
            )

        git("init", "-q")
        git("add", ".")
        git(
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "commit",
            "-qm",
            "lock",
        )
        self.file(
            "crates/wings-tokens/design-manifest.json",
            json.dumps({"source": {"commit_full": git("rev-parse", "HEAD").strip()}}),
        )

    def file(self, path, value):
        p = self.clone / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(value)

    def install(self, *args, code=0, **env):
        p = subprocess.run(
            ["bash", str(self.clone / "tools/install-linux.sh"), *args],
            check=False,
            env={**self.env, **env},
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(p.returncode, code, p.stdout + p.stderr)
        return p.stdout + p.stderr

    def test_preflight(self):
        self.assertIn("--keep-build", self.install("--help"))
        self.install("--invalid", code=2)
        self.install("--dest", code=2)
        self.install("--dry-run")
        text = self.install(
            "--dry-run",
            code=1,
            MISSING_PKGS="git libxkbcommon-x11-dev",
            RUSTC_VERSION="1.1",
        )
        self.assertEqual(text.count("apt install"), 1)
        self.assertIn("libxkbcommon-x11-dev", text)
        self.assertIn("git", text)
        self.assertIn("1.2.3", text)
        self.assertFalse(self.build.exists())
        self.assertFalse(self.desktop.exists())
        self.assertFalse(self.calls.read_text())

    def test_stage_only_leaves_launcher_and_existing_app_alone(self):
        staged = self.root / "Üpdate only"
        args = ("--stage-only", "--dest", str(staged))
        self.install(*args, "--dry-run")
        self.assertFalse(staged.exists())
        self.install(*args)
        self.assertTrue((staged / "dist-webapp/index.html").is_file())
        self.assertFalse(self.desktop.exists())
        self.assertNotIn("xdg-mime default", self.calls.read_text())
        self.install(*args, code=1)
        self.assertTrue((staged / ".wings-install").exists())

    def test_build_register_and_reuse(self):
        self.assertIn(
            f"install: DONE: {self.app}",
            self.install("--dest", str(self.app), "--keep-build"),
        )
        self.assertIn("%u", self.desktop.read_text())
        self.assertIn("x-scheme-handler/hermes", self.desktop.read_text())
        self.assertIn(str(self.app), self.desktop.read_text())
        self.assertTrue((self.app / "dist-webapp/index.html").is_file())
        self.assertTrue((self.app / "fonts/font.ttf").is_file())
        self.assertEqual(self.build.stat().st_mode & 0o077, 0)
        self.install("--dest", str(self.app))
        self.assertFalse(self.build.exists())
        calls = self.calls.read_text()
        self.assertEqual(calls.count("curl https:"), 3)
        self.assertIn("--patch", calls)
        self.assertIn("--locked", calls)
        self.assertIn("xdg-mime default", calls)
        self.assertNotIn(f"HOME={self.home}", calls)

    def test_disk_check_counts_reusable_build_and_reports_details(self):
        write_exec(
            self.root / "bin/du",
            'echo "${DU_KB:-0}\t${@: -1}"',
        )
        # First install (no reusable build folder): strictly requires 8 GiB.
        out = self.install("--dry-run", code=1, FREE_GB="4")
        self.assertIn("4 GiB free", out)
        self.assertIn("8 GiB", out)
        self.assertIn(str(self.clone), out)
        self.assertIn(
            f"install: DISK_SPACE free_kb={4 * 1048576} reusable_kb=0 needed_kb={8 * 1048576}",
            out,
        )

        # Later update with a real Wings build folder on the same filesystem passes.
        self.build.mkdir(parents=True)
        (self.build / ".wings-build").write_text("ok")
        self.install("--dry-run", code=0, FREE_GB="4", DU_KB=str(5 * 1048576))

        # A build folder on a different filesystem is not counted.
        write_exec(
            self.root / "bin/df",
            (
                "echo header\n"
                'if [[ "${@: -1}" == *install-linux* ]]; then '
                'echo "other 0 0 $((${FREE_GB:-100} * 1048576)) 0% /other"; '
                'else echo "disk 0 0 $((${FREE_GB:-100} * 1048576)) 0% /"; fi'
            ),
        )
        out_diff = self.install("--dry-run", code=1, FREE_GB="4", DU_KB=str(5 * 1048576))
        self.assertIn("reusable_kb=0", out_diff)

        # Restored same-fs df: when free < 1 GiB but free + reusable >= 8 GiB, ask stage to clear.
        write_exec(self.root / "bin/df", STUBS["df"])
        staged = self.root / "staged"
        out_clear = self.install(
            "--stage-only",
            "--dest",
            str(staged),
            "--dry-run",
            code=0,
            FREE_GB="0",
            DU_KB=str(9 * 1048576),
        )
        self.assertIn("install: DISK_SPACE_CLEAR", out_clear)

    def test_patch_invalidates_pages_and_data_survives(self):
        user_data = self.home / ".hermes/config.yaml"
        user_data.parent.mkdir()
        user_data.write_text("existing")
        self.install("--keep-build")
        self.file("tools/webapp-patches/sample.patch", "updated")
        self.install()
        self.assertEqual(self.calls.read_text().count("pages node="), 2)
        self.assertEqual(user_data.read_text(), "existing")
        self.assertTrue(
            (self.home / ".local/share/hermes-wings-app/icon.png").is_file()
        )

    def test_checksum(self):
        (self.root / "node.tar.xz").write_bytes(b"changed")
        self.assertIn("checksum", self.install(code=1))
        self.assertNotIn("pages node=", self.calls.read_text())
        self.assertFalse(self.desktop.exists())

    def mime_handler(self):
        # Simulate a utility that can fail after saving a new default.
        write_exec(
            self.root / "bin/xdg-mime",
            r"""
set -eu
echo "xdg-mime $*" >> "$CALLS"
file="$HOME/.config/mimeapps.list"
if [[ $* == 'query default x-scheme-handler/hermes' ]]; then
    if [[ -f $file ]]; then cat "$file"; fi
else
    [[ $1 == default && $3 == x-scheme-handler/hermes ]]
    echo "$2" > "$file"
    [[ -z ${FAIL_WRITE:-} ]]
fi
""",
        )
        self.env["XDG_DATA_DIRS"] = str(self.root / "other data")
        entry = Path(self.env["XDG_DATA_DIRS"]) / "applications/other.desktop"
        entry.parent.mkdir(parents=True)
        default = self.home / ".config/mimeapps.list"
        default.parent.mkdir()
        return default, entry

    def test_keep_an_installed_handler_and_explain_how_to_switch(self):
        default, entry = self.mime_handler()
        entry.touch()
        default.write_text(entry.name)
        text = self.install("--keep-build")
        self.assertIn(f"xdg-mime default {self.desktop.name} x-scheme-handler/hermes", text)
        self.assertEqual(default.read_text(), entry.name)
        self.assertNotIn("xdg-mime default", self.calls.read_text())
        self.assertTrue(self.desktop.is_file())
        self.install(code=1, FAIL_CMD="update-desktop-database")
        self.assertEqual(default.read_text(), entry.name)

    def test_register_an_unclaimed_or_stale_handler_and_update_wings(self):
        default, entry = self.mime_handler()
        for handler in ("", self.desktop.name, entry.name):
            with self.subTest(handler=handler):
                default.write_text(handler)
                self.install("--keep-build")
                self.assertEqual(default.read_text().strip(), self.desktop.name)
        self.assertEqual(self.calls.read_text().count("xdg-mime query default"), 3)

    def test_failed_registration_restores_the_previous_choice(self):
        default, entry = self.mime_handler()
        self.install("--keep-build", code=1, FAIL_WRITE="1")
        self.assertFalse(default.exists())
        default.write_text(entry.name)
        self.install(code=1, FAIL_WRITE="1")
        self.assertEqual(default.read_text(), entry.name)
        self.assertFalse(self.desktop.exists())

    def test_rollback(self):
        args = ("--dest", str(self.app), "--keep-build")
        self.install(*args)
        exe = self.app / "hermes-wings"
        exe.write_text("old app")
        for extra in [
            {"FAIL_CHECK_IN": ".new."},
            {"FAIL_CHECK_IN": str(exe)},
            {"FAIL_CMD": "xdg-mime"},
        ]:
            self.install(*args, code=1, **extra)
            self.assertEqual(exe.read_text(), "old app")
        # bash runs under any name. Programs such as sleep can be links to one shared
        # binary that picks its command from the name, so a renamed copy exits at once.
        shutil.copy("/bin/bash", exe)
        with subprocess.Popen(
            [str(exe), "-c", "echo ready; read -r"],
            env=self.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        ) as proc:
            try:
                self.assertEqual(
                    proc.stdout.readline(), "ready\n", "the stand-in app did not start"
                )
                self.assertIsNone(proc.poll(), "the stand-in app ended too early")
                self.assertEqual(Path(f"/proc/{proc.pid}/exe").resolve(), exe)
                self.assertIn("running", self.install(*args, code=1))
            finally:
                proc.kill()

    def test_protect_data_and_unowned_folders(self):
        for folder in (self.home / ".hermes", self.app, self.build / "sub"):
            folder.mkdir(parents=True, exist_ok=True)
            (folder / "mine").write_text("untouched")
            self.install("--dest", str(folder), code=1)
            self.assertEqual((folder / "mine").read_text(), "untouched")


if __name__ == "__main__":
    unittest.main()
