"""Tests for tools/install.ps1, using stand-ins for downloads, tools and both builds. Windows only."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
import zipfile
from io import BytesIO
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
ROOT = TOOLS_DIR.parent
APP = "Hermes Wings"
EXE = "hermes-wings.exe"
MANIFEST = Path("crates/wings-tokens/design-manifest.json")
WORKFLOW = Path(".github/workflows/ci.yml")

# One program that plays the part its file name says.
STAND_IN = r"""
using System; using System.IO; using System.Threading;
public static class P {
  static string Env(string n) { return Environment.GetEnvironmentVariable(n) ?? ""; }
  static void Log(string s) { File.AppendAllText(Env("CALLS"), s + "\n"); }
  public static int Main(string[] a) {
    string me = System.Reflection.Assembly.GetEntryAssembly().Location, dir = Path.GetDirectoryName(me);
    switch (Path.GetFileNameWithoutExtension(me).ToLowerInvariant()) {
      case "vswhere": Console.WriteLine(@"C:\compiler"); return 0;
      case "curl":
        string url = a[a.Length - 1]; Log("curl " + url);
        File.Copy(Path.Combine(Env("ARCHIVES"), url.Substring(url.LastIndexOf('/') + 1)), a[Array.IndexOf(a, "--output") + 1]);
        return 0;
      case "node":
        Log("pages " + me + " " + a[0] + " HOME=" + Env("USERPROFILE") + " PATH=" + Env("PATH"));
        if (Env("PAGES_FAIL") != "") { Console.Error.WriteLine("page build broke"); return 7; }
        Directory.CreateDirectory(@"apps\desktop\dist-webapp");
        File.Copy(@"apps\desktop\page.txt", @"apps\desktop\dist-webapp\index.html"); return 0;
      case "hermes-wings":
        if (a.Length == 0) { Thread.Sleep(60000); return 0; }
        if (Env("CHECK_PID_FILE") != "") { File.WriteAllText(Env("CHECK_PID_FILE"), System.Diagnostics.Process.GetCurrentProcess().Id.ToString()); }
        if (Env("CHECK_FAST") != "") { return int.Parse(Env("CHECK_FAST")); }
        if (Env("CHECK_SLEEP_MS") != "") { Thread.Sleep(int.Parse(Env("CHECK_SLEEP_MS"))); return 0; }
        if (Env("CHECK_FLOOD_KB") != "") {
          int n = int.Parse(Env("CHECK_FLOOD_KB")) * 16;
          string ol = new string('o', 63), el = new string('e', 63);
          Console.Error.WriteLine("ERR-BEGIN"); for (int i = 0; i < n; i++) Console.Error.WriteLine(el);
          Console.WriteLine("OUT-BEGIN"); for (int i = 0; i < n * 2; i++) Console.WriteLine(ol); Console.WriteLine("OUT-END");
          for (int i = 0; i < n; i++) Console.Error.WriteLine(el); Console.Error.WriteLine("ERR-END");
          return 0;
        }
        if (Env("CHECK_UTF8") != "") {
          byte[] bo = System.Text.Encoding.UTF8.GetBytes("caf\u00e9-out\n"), be = System.Text.Encoding.UTF8.GetBytes("caf\u00e9-err\n");
          var so = Console.OpenStandardOutput(); so.Write(bo, 0, bo.Length); so.Flush();
          var se = Console.OpenStandardError(); se.Write(be, 0, be.Length); se.Flush();
          return 0;
        }
        if (Env("CHECK_META") != "") {
          Console.WriteLine("ARGS=" + string.Join("|", a));
          Console.WriteLine("CWD=" + Environment.CurrentDirectory);
          Console.WriteLine("HOME=" + Env("USERPROFILE"));
          return 0;
        }
        Console.WriteLine("checked " + File.ReadAllText(Path.Combine(dir, "version.txt")) + " HOME=" + Env("USERPROFILE"));
        return Env("FAIL_CHECK_IN") != "" && dir.EndsWith(Env("FAIL_CHECK_IN")) ? 3 : 0;
    }
    return 0;
  }
}
"""
APP_BUILD = r"""
param($CargoTargetDir, $OutDir, $WebAppDir)
Add-Content $env:CALLS "app $CargoTargetDir cargo=$((Get-Command cargo.exe).Source)"
if ($env:APP_FAIL) { 'compiler broke'; exit 9 }
if (Test-Path $OutDir) { Remove-Item -Recurse -Force $OutDir }
New-Item -ItemType Directory "$OutDir\fonts" | Out-Null
Copy-Item -Recurse -Force $WebAppDir "$OutDir\dist-webapp"
Copy-Item $env:STAND_IN "$OutDir\hermes-wings.exe"
Set-Content "$OutDir\version.txt" new -NoNewline
if ($env:STARTS_DURING_BUILD) { Start-Process $env:STARTS_DURING_BUILD -WindowStyle Hidden }
exit 0
"""


def ps_quote(value: object) -> str:
    return "'" + str(value).replace("'", "''") + "'"


def tgz(path: Path, names: list[str]) -> None:
    with tarfile.open(path, "w:gz") as tar:
        for name in names:
            tar.addfile(tarfile.TarInfo(name), BytesIO())


def remove(path: Path) -> None:
    """Deletes a folder with the read-only files git makes."""
    def writable(function, name, _error):  # type: ignore[no-untyped-def]
        os.chmod(name, stat.S_IWRITE)
        function(name)
    shutil.rmtree(path, onerror=writable)


@unittest.skipUnless(sys.platform == "win32", "tools/install.ps1 runs on Windows")
class InstallWindowsTests(unittest.TestCase):
    shell = "powershell.exe"

    @classmethod
    def setUpClass(cls) -> None:
        if shutil.which(cls.shell) is None:
            raise unittest.SkipTest(f"{cls.shell} is not installed")
        cls.shared = Path(tempfile.mkdtemp()).resolve()
        cls.addClassCleanup(remove, cls.shared)
        cls.stand_in = cls.shared / "stand-in.exe"
        source = cls.shared / "stand-in.cs"
        source.write_text(STAND_IN, encoding="utf-8")
        make = f"Add-Type -Path '{source}' -OutputType ConsoleApplication -OutputAssembly '{cls.stand_in}'"
        subprocess.run(["powershell.exe", "-NoProfile", "-Command", make], check=True)

    def setUp(self) -> None:
        self.root = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(remove, self.root)
        self.clone = self.root / "a clone"
        self.dest = self.root / "my apps"
        self.app = self.dest / APP
        self.build = self.clone / "target" / "install"
        self.calls = self.root / "calls.log"
        self.calls.touch()
        self.menu = self.root / "menu"
        self.rust = self.root / "rustup" / "toolchains" / "1.2.3-x86_64-pc-windows-msvc" / "bin"
        self.archives = self.root / "archives"
        installer = self.root / "x86" / "Microsoft Visual Studio" / "Installer"
        # What PowerShell itself makes when it starts.
        cache = "home/AppData/Local/Microsoft"
        for folder in ("home/AppData/Roaming", f"{cache}/PowerShell", f"{cache}/Windows/PowerShell", "bin", "local"):
            (self.root / folder).mkdir(parents=True)
        for folder in (self.dest, self.menu, self.rust, self.archives, installer, self.clone / "tools"):
            folder.mkdir(parents=True)
        for path in (self.root / "bin" / "curl.exe", installer / "vswhere.exe", self.rust / "cargo.exe", self.rust / "rustc.exe"):
            shutil.copy(self.stand_in, path)
        shutil.copy(TOOLS_DIR / "install.ps1", self.clone / "tools")
        (self.clone / "tools" / "win-build-wings.ps1").write_text(APP_BUILD, encoding="utf-8")
        (self.clone / WORKFLOW).parent.mkdir(parents=True)
        (self.clone / WORKFLOW).write_text('env:\n  RUST_TOOLCHAIN: "1.2.3"\n', encoding="utf-8")
        git = shutil.which("git")
        assert git is not None
        system = os.environ["SystemRoot"]
        self.env = {
            **os.environ,
            "USERPROFILE": str(self.root / "home"),
            "LOCALAPPDATA": str(self.root / "local"),
            "HERMES_HOME": "",
            "CARGO_HOME": "",
            "RUSTUP_HOME": str(self.root / "rustup"),
            "ProgramFiles(x86)": str(self.root / "x86"),
            "PATH": os.pathsep.join([str(self.root / "bin"), str(Path(git).parent), rf"{system}\System32",
                                     rf"{system}\System32\WindowsPowerShell\v1.0"]),
            "CALLS": str(self.calls),
            "ARCHIVES": str(self.archives),
            "STAND_IN": str(self.stand_in),
            "WINGS_HERMES_REPO": str(self.root / "hermes-agent"),
            "WINGS_START_MENU_DIR": str(self.menu),
            "WINGS_TEST_FREE_GB": "100",
        }
        with zipfile.ZipFile(self.archives / "node.zip", "w") as node:
            node.write(self.stand_in, "node-v1/node.exe")
        tgz(self.archives / "exe.tgz", ["package/pnpm.exe", "package/package.json"])
        tgz(self.archives / "pnpm.tgz", ["package/dist/a.js", "package/README.md"])
        self.sums = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in self.archives.iterdir()}
        self.pin_hermes(self.sums)

    def pin_hermes(self, sums: dict[str, str]) -> None:
        """Commits a lock file with these checksums and pins that commit."""
        repo = self.root / "hermes-agent"
        if repo.exists():
            remove(repo)
        entry = {name: {"sha256": value, "url": f"https://files.example.test/{name}"} for name, value in sums.items()}
        lock = {"packages": {
            "node": {"version": "1", "artifacts": {"win32-x64": entry["node.zip"]}},
            "pnpm": {"version": "2", "artifacts": {"win32-x64": [entry["exe.tgz"], entry["pnpm.tgz"]]}},
        }}
        files = {name: "x\n" for name in ("apps/shared/a", "package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml",
                                          ".npmrc", "scripts/build/a")}
        for name, text in {**files, "apps/desktop/page.txt": "pages\n", "pm/lock.json": json.dumps(lock)}.items():
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_bytes(text.encode())
        git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "core.autocrlf=false"]
        for args in (["init", "-q"], ["add", "."], ["commit", "-q", "-m", "lock"]):
            subprocess.run([*git, *args], check=True, capture_output=True)
        head = subprocess.run([*git, "rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
        (self.clone / MANIFEST).parent.mkdir(parents=True, exist_ok=True)
        (self.clone / MANIFEST).write_text(json.dumps({"source": {"commit_full": head}}), encoding="utf-8")

    def install(self, *args: str, dest: bool = True, **env: str) -> subprocess.CompletedProcess[str]:
        where = ["-Dest", str(self.dest)] if dest else []
        script = str(self.clone / "tools" / "install.ps1")
        res = subprocess.run(
            [self.shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script, *where, *args],
            env={**self.env, **env}, cwd=self.root, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, errors="replace", check=False, timeout=180,
        )
        # The console breaks long lines; the tests look for whole sentences.
        res.stderr = res.stderr.replace("\r\n", "\n")
        return res

    def modules_of_version_7(self) -> str:
        """The module path that a program started from PowerShell 7 hands on. Version 5.1 looks there
        first, finds these commands in a module it cannot load, and does without them."""
        name = "Microsoft.PowerShell.Utility"
        folder = self.root / "seven" / "Modules"
        (folder / name).mkdir(parents=True)
        commands = "', '".join(("Add-Type", "ConvertFrom-Json", "Get-FileHash", "New-Object", "Select-Object", "Sort-Object",
                                "Write-Output", "Write-Warning"))
        (folder / name / f"{name}.psd1").write_text(
            "@{ ModuleVersion = '7.0'; PowerShellVersion = '3.0'; CompatiblePSEditions = @('Core'); "
            f"FunctionsToExport = @(); CmdletsToExport = @('{commands}') }}", encoding="utf-8")
        return str(folder)

    def old_app(self, folder: Path | None = None) -> None:
        folder = folder or self.app
        (folder / "dist-webapp").mkdir(parents=True)
        (folder / "fonts").mkdir()
        (folder / "dist-webapp" / "index.html").write_text("old pages", encoding="utf-8")
        (folder / "version.txt").write_text("old", encoding="utf-8")
        shutil.copy(self.stand_in, folder / EXE)

    def tree(self) -> set[str]:
        return {str(p.relative_to(self.root)) for p in self.root.rglob("*")
                if "hermes-agent" not in p.parts and not p.name.startswith("StartupProfileData")}

    def called(self) -> str:
        return self.calls.read_text(encoding="utf-8")

    def assert_app(self, which: str) -> None:
        self.assertEqual(os.listdir(self.dest), [APP])
        self.assertEqual((self.app / "version.txt").read_text(encoding="utf-8"), which)

    def test_stage_does_not_replace_an_existing_destination(self) -> None:
        self.dest = self.root / "fresh staging folder"
        self.app = self.dest / APP
        res = self.install("-StageOnly")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        self.assertNotEqual(self.install("-StageOnly").returncode, 0)
        self.assert_app("new")
        self.assertFalse((self.menu / f"{APP}.lnk").exists())

    def test_installs_and_writes_only_to_the_build_and_destination_folders(self) -> None:
        before = self.tree()
        res = self.install("-KeepBuild")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        self.assertIn(f"DONE: {self.app}", res.stdout)
        self.assertEqual((self.app / "dist-webapp" / "index.html").read_text(encoding="utf-8"), "pages\n")
        inside = ("a clone\\target", f"my apps\\{APP}", f"menu\\{APP}.lnk")
        self.assertEqual({p for p in self.tree() - before if not p.startswith(inside)}, set())
        self.assertIn(str(self.app / EXE).encode(), (self.menu / f"{APP}.lnk").read_bytes())
        node, pnpm, home = (self.build / name for name in ("tools\\node", "tools\\pnpm", "home"))
        self.assertIn(f"pages {node}\\node.exe apps/desktop/scripts/build-webapp.mjs HOME={home} PATH={node};{pnpm};", self.called())
        self.assertIn(f"app {self.build}\\app cargo={self.rust}\\cargo.exe", self.called())
        self.assertIn(f"checked new HOME={home}", res.stdout)

        # The next run reuses the pages; a run without -KeepBuild cleans up behind itself.
        self.calls.write_text("", encoding="utf-8")
        res = self.install()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")
        self.assertNotIn("curl", self.called())
        self.assertNotIn("pages ", self.called())
        self.assertFalse((self.clone / "target").exists())

    def test_a_start_from_a_program_of_powershell_7_works(self) -> None:
        modules = self.modules_of_version_7()
        res = self.install(PSModulePath=modules)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")

        # The build script is also run on its own.
        shutil.copytree(self.app, self.root / "target" / "release")
        res = subprocess.run(
            [self.shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(TOOLS_DIR / "win-build-wings.ps1"),
             "-SkipBuild", "-Zip", "-CargoTargetDir", str(self.root / "target"), "-OutDir", str(self.root / "out")],
            env={**self.env, "PSModulePath": modules}, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, errors="replace", check=False, timeout=180,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        exe = hashlib.sha256(self.stand_in.read_bytes()).hexdigest()
        self.assertIn(f"{exe}  {EXE}\n", (self.root / "out" / "SHA256SUMS.txt").read_text(encoding="utf-8"))
        self.assertEqual(len(list(self.root.glob("HermesWings-*.zip.sha256"))), 1)

    def test_everything_missing_is_listed_before_any_work(self) -> None:
        remove(self.root / "rustup")
        before = self.tree()
        system = os.environ["SystemRoot"]
        # Windows fills ProgramFiles of every new process from ProgramW6432.
        res = self.install(**{
            "ProgramFiles(x86)": str(self.root / "none"), "ProgramW6432": str(self.root / "none"), "WINGS_TEST_FREE_GB": "1",
            "PATH": rf"{system}\System32;{system}\System32\WindowsPowerShell\v1.0",
        })
        self.assertEqual(res.returncode, 1)
        for text in ("--id Git.Git", "VisualStudio.Workload.VCTools", "https://win.rustup.rs/x86_64",
                     "--default-toolchain 1.2.3-x86_64-pc-windows-msvc", "free disk space", "\n4. ", "nothing was changed"):
            self.assertIn(text, res.stderr)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.called(), "")

    def test_disk_check_counts_reusable_build_and_emits_marker(self) -> None:
        res = self.install("-DryRun", WINGS_TEST_FREE_GB="3")
        self.assertEqual(res.returncode, 1)
        self.assertIn("install: DISK_SPACE", res.stderr)
        self.assertIn("reusable_kb=0", res.stderr)

        ok = self.install("-DryRun", WINGS_TEST_FREE_GB="3", WINGS_TEST_REUSABLE_GB="4")
        self.assertEqual(ok.returncode, 0, ok.stderr)

        self.dest = self.root / "staged"
        clear = self.install(
            "-StageOnly", "-DryRun",
            WINGS_TEST_FREE_GB="0", WINGS_TEST_REUSABLE_GB="7",
        )
        self.assertEqual(clear.returncode, 0, clear.stderr)
        self.assertIn("install: DISK_SPACE_CLEAR", clear.stderr)

    def test_an_existing_rustup_is_asked_for_the_version(self) -> None:
        remove(self.root / "rustup")
        rustup = self.root / "home" / ".cargo" / "bin" / "rustup.exe"
        rustup.parent.mkdir(parents=True)
        shutil.copy(self.stand_in, rustup)
        res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn(f'& "{rustup}" toolchain install 1.2.3-x86_64-pc-windows-msvc --profile minimal', res.stderr)

    def test_a_wrong_checksum_stops_the_install(self) -> None:
        for name in self.sums:
            with self.subTest(name=name):
                self.pin_hermes({**self.sums, name: "0" * 64})
                res = self.install()
                self.assertEqual(res.returncode, 1)
                self.assertIn(f"wrong checksum for https://files.example.test/{name}", res.stderr)
                self.assertFalse((self.build / name.replace("exe", "pnpm-exe")).exists())
                self.assertNotIn("pages ", self.called())
                self.assertEqual(os.listdir(self.dest), [])
                remove(self.build)

    def test_a_running_app_is_never_replaced(self) -> None:
        self.old_app()
        before = self.tree()
        with subprocess.Popen([self.app / EXE], env=self.env) as running:
            res = self.install()
            running.kill()
        self.assertEqual(res.returncode, 1)
        self.assertIn(f"Hermes Wings is running (process {running.pid}). Quit it", res.stderr)
        self.assertIn("Nothing was changed", res.stderr)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.called(), "")

        res = self.install(STARTS_DURING_BUILD=str(self.app / EXE))
        pid = re.search(r"is running \(process (\d+)\)", res.stderr)
        assert pid is not None, res.stderr
        subprocess.run(["taskkill", "/f", "/pid", pid.group(1)], check=True, capture_output=True)
        self.assertEqual(res.returncode, 1)
        self.assert_app("old")

    def test_the_old_app_comes_back_when_the_new_one_fails(self) -> None:
        self.old_app()
        for where, text in ((f".{APP}.new", "Nothing was replaced"), (f"\\{APP}", "the previous app is back")):
            with self.subTest(where=where):
                res = self.install(FAIL_CHECK_IN=where)
                self.assertEqual(res.returncode, 1)
                self.assertIn(text, res.stderr)
                self.assert_app("old")
        with (self.app / "version.txt").open(encoding="utf-8"):  # Windows moves no folder with an open file
            res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn("cannot move the old app aside", res.stderr)
        self.assert_app("old")
        self.assertEqual(self.install().returncode, 0)
        self.assert_app("new")

        # Without an old app, a failed one is not left behind.
        remove(self.app)
        self.assertEqual(self.install(FAIL_CHECK_IN=f"\\{APP}").returncode, 1)
        self.assertEqual(os.listdir(self.dest), [])

    def test_a_run_killed_during_the_swap_is_repaired_by_the_next_one(self) -> None:
        backup = self.dest / f".{APP}.previous"
        self.old_app(backup)
        self.assertEqual(self.install(APP_FAIL="1").returncode, 1)
        self.assert_app("old")
        # The new app was in place already, and the backup only half deleted.
        (backup / "fonts").mkdir(parents=True)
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
        self.assertIn("exit code 9", res.stderr)
        self.assertEqual(os.listdir(self.dest), [])
        self.assertEqual(self.called().count("curl"), 3)
        self.calls.write_text("", encoding="utf-8")
        self.assertEqual(self.install().returncode, 0)
        self.assert_app("new")
        self.assertNotIn("curl", self.called())

    def test_an_update_after_a_failure_does_not_use_the_old_downloads(self) -> None:
        self.assertEqual(self.install(PAGES_FAIL="1").returncode, 1)
        with zipfile.ZipFile(self.archives / "node.zip", "a") as node:
            node.writestr("node-v1/README.md", "a newer version")
        self.sums["node.zip"] = hashlib.sha256((self.archives / "node.zip").read_bytes()).hexdigest()
        self.pin_hermes(self.sums)
        res = self.install()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assert_app("new")

    def test_page_patches_are_applied_in_order(self) -> None:
        patches = self.clone / "tools" / "webapp-patches"
        patches.mkdir()

        def patch(name: str, old: str, new: str, end: str) -> None:
            path = "apps/desktop/page.txt"
            lines = [f"diff --git a/{path} b/{path}", f"--- a/{path}", f"+++ b/{path}", "@@ -1 +1 @@", f"-{old}", f"+{new}", ""]
            (patches / name).write_bytes(end.join(lines).encode())

        self.assertEqual(self.install("-KeepBuild").returncode, 0)
        # An update that brings patches does not reuse the pages built without them.
        patch("9.patch", "one", "two", "\n")
        patch("10.patch", "pages", "one", "\r\n")
        (patches / "README.md").write_text("not a patch", encoding="utf-8")
        res = self.install("-KeepBuild")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual((self.app / "dist-webapp" / "index.html").read_text(encoding="utf-8"), "two\n")
        self.assertEqual(len(list(self.build.glob("pages-*"))), 1)

        self.calls.write_text("", encoding="utf-8")
        self.assertEqual(self.install("-KeepBuild").returncode, 0)
        self.assertNotIn("pages ", self.called())
        patch("9.patch", "something else", "two", "\n")
        res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn("patch does not apply", res.stderr)
        self.assertNotIn("pages ", self.called())

    def test_only_one_run_at_a_time(self) -> None:
        self.build.mkdir(parents=True)
        hold = f"$f = [IO.File]::Open('{self.build}\\lock', 'OpenOrCreate', 'ReadWrite', 'None'); 'held'; Start-Sleep 120"
        with subprocess.Popen(["powershell.exe", "-NoProfile", "-Command", hold], stdout=subprocess.PIPE) as other:
            assert other.stdout is not None
            self.assertIn(b"held", other.stdout.readline())
            res = self.install()
            other.kill()
        self.assertEqual(res.returncode, 1)
        self.assertIn("already running in this folder", res.stderr)
        self.assertEqual(self.called(), "")
        # The lock of a run that was killed does not count.
        self.assertEqual(self.install().returncode, 0)

    def test_a_folder_that_is_not_the_app_is_left_alone(self) -> None:
        self.app.mkdir()
        (self.app / "notes.txt").write_text("mine", encoding="utf-8")
        before = self.tree()
        res = self.install()
        self.assertEqual(res.returncode, 1)
        self.assertIn("It was not touched", res.stderr)
        self.assertEqual(self.tree(), before)

    def test_a_clone_inside_the_hermes_data_is_refused(self) -> None:
        res = self.install("-DryRun", HERMES_HOME=str(self.root))
        self.assertEqual(res.returncode, 1)
        self.assertIn("keeps away from your Hermes data", res.stderr)

    def test_destination_without_a_choice(self) -> None:
        res = self.install("-DryRun", dest=False)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn(f"installs to:  {self.root}\\local\\Programs\\{APP}", res.stdout)

    def test_dry_run_changes_nothing(self) -> None:
        self.old_app()
        before = self.tree()
        res = self.install("-DryRun")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("dry run: nothing was changed", res.stdout)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.called(), "")

    def test_wrong_usage(self) -> None:
        for args in (["-Dest", ""], ["-Nope"], ["extra", "words"]):
            with self.subTest(args=args):
                self.assertEqual(self.install(*args, dest=False).returncode, 2)
        self.assertEqual(self.install("-Help").returncode, 0)

    def test_versions_come_from_the_files_that_own_them(self) -> None:
        for path in (MANIFEST, WORKFLOW):
            shutil.copy(ROOT / path, self.clone / path)
        pin = json.loads((ROOT / MANIFEST).read_text(encoding="utf-8"))["source"]["commit_full"]
        rust = re.search(r'RUST_TOOLCHAIN: "?([\d.]+)', (ROOT / WORKFLOW).read_text(encoding="utf-8"))
        assert rust is not None
        self.rust.parent.rename(self.rust.parent.with_name(f"{rust.group(1)}-x86_64-pc-windows-msvc"))
        res = self.install("-DryRun")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn(f"Rust {rust.group(1)}:", res.stdout)
        self.assertIn(f"hermes-agent {pin} ", res.stdout)

    def run_ps_functions(
        self, script: Path, names: tuple[str, ...], body: str, *, strict: str = "Latest", **env: str
    ) -> subprocess.CompletedProcess[str]:
        wanted = ", ".join(ps_quote(name) for name in names)
        driver = (
            f"Set-StrictMode -Version {strict}\n"
            "$ErrorActionPreference = 'Stop'\n"
            "$utf8 = New-Object System.Text.UTF8Encoding($false)\n"
            "[Console]::OutputEncoding = $utf8\n"
            "$tokens = $null; $errors = $null\n"
            f"$ast = [System.Management.Automation.Language.Parser]::ParseFile({ps_quote(script)}, [ref]$tokens, [ref]$errors)\n"
            "if ($errors.Count -gt 0) { throw \"parse errors: $errors\" }\n"
            f"$wanted = @({wanted})\n"
            "$defs = @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $wanted -contains $n.Name }, $false))\n"
            "if ($defs.Count -ne $wanted.Count) { throw \"expected $($wanted.Count) functions, found $($defs.Count)\" }\n"
            "foreach ($d in $defs) { . ([scriptblock]::Create($d.Extent.Text)) }\n"
            f"{body}\n"
        )
        driver_file = self.root / "driver.ps1"
        driver_file.write_text(driver, encoding="utf-8")
        res = subprocess.run(
            [self.shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(driver_file)],
            env={**self.env, **env}, cwd=self.root, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, encoding="utf-8", errors="replace", check=False, timeout=180,
        )
        res.stdout = res.stdout.replace("\r\n", "\n")
        res.stderr = res.stderr.replace("\r\n", "\n")
        return res

    def make_app_dir(self, name: str, *, kind: str = "stand_in") -> Path:
        folder = self.root / name
        (folder / "dist-webapp").mkdir(parents=True)
        (folder / "fonts").mkdir()
        (folder / "dist-webapp" / "index.html").write_text("pages", encoding="utf-8")
        if kind == "stand_in":
            shutil.copy(self.stand_in, folder / EXE)
        elif kind == "bad":
            (folder / EXE).write_bytes(b"not a valid windows executable")
        return folder

    def test_startup_check_install_ps1(self) -> None:
        script = TOOLS_DIR / "install.ps1"
        app_dir = self.make_app_dir("app 'quoted' dir")
        missing_dir = self.make_app_dir("missing 'quoted' dir", kind="none")
        bad_dir = self.make_app_dir("bad 'quoted' dir", kind="bad")
        work_dir = self.root / "work 'quoted' dir"
        work_dir.mkdir()
        prelude = f"$Exe = {ps_quote(EXE)}\n$Build = {ps_quote(work_dir)}\n"

        race = self.run_ps_functions(
            script, ("Warn", "Test-App"),
            prelude + (
                f"$env:CHECK_FAST = '0'; for ($i = 0; $i -lt 30; $i++) {{ $r = Test-App {ps_quote(app_dir)}; if (-not ($r -is [bool] -and $r)) {{ throw \"zero #$i -> $r\" }} }}\n"
                f"$env:CHECK_FAST = '3'; for ($i = 0; $i -lt 30; $i++) {{ $r = Test-App {ps_quote(app_dir)}; if (-not ($r -is [bool] -and -not $r)) {{ throw \"three #$i -> $r\" }} }}\n"
                "Remove-Item Env:CHECK_FAST\n"
                f"for ($i = 0; $i -lt 30; $i++) {{ $r = Test-App {ps_quote(bad_dir)}; if (-not ($r -is [bool] -and -not $r)) {{ throw \"bad #$i -> $r\" }} }}\n"
                f"$r = Test-App {ps_quote(missing_dir)}; if (-not ($r -is [bool] -and -not $r)) {{ throw \"missing -> $r\" }}\n"
                "Write-Output 'RACE-OK'\n"
            ),
            strict="2",
        )
        self.assertEqual(race.returncode, 0, race.stdout + race.stderr)
        self.assertIn("RACE-OK", race.stdout)
        self.assertEqual(len(re.findall(r"does not start: .+", race.stderr)), 30, race.stderr)
        self.assertIn(f"install: {EXE} is missing in {missing_dir}", race.stderr)

        flood = self.run_ps_functions(
            script, ("Warn", "Test-App"),
            prelude + f"$r = Test-App {ps_quote(app_dir)}; if (-not $r) {{ throw 'flood failed' }}\n",
            strict="2", CHECK_FLOOD_KB="70",
        )
        self.assertEqual(flood.returncode, 0, flood.stderr)
        self.assertIn("OUT-BEGIN", flood.stdout)
        self.assertIn("OUT-END", flood.stdout)
        self.assertGreater(flood.stdout.count("o"), 65536)
        self.assertIn("ERR-BEGIN", flood.stderr)
        self.assertIn("ERR-END", flood.stderr)
        self.assertGreater(flood.stderr.count("e"), 65536)

        utf8 = self.run_ps_functions(
            script, ("Warn", "Test-App"),
            prelude + f"$r = Test-App {ps_quote(app_dir)}; if (-not $r) {{ throw 'utf8 failed' }}\n",
            strict="2", CHECK_UTF8="1",
        )
        self.assertEqual(utf8.returncode, 0, utf8.stderr)
        self.assertIn("caf\u00e9-out", utf8.stdout)
        self.assertIn("caf\u00e9-err", utf8.stderr)

        meta = self.run_ps_functions(
            script, ("Warn", "Test-App"),
            prelude + f"$r = Test-App {ps_quote(app_dir)}; if (-not $r) {{ throw 'meta failed' }}\n",
            strict="2", CHECK_META="1",
        )
        self.assertEqual(meta.returncode, 0, meta.stderr)
        self.assertIn("ARGS=--check-startup\n", meta.stdout)
        self.assertIn(f"CWD={work_dir}\n", meta.stdout)
        self.assertIn(f"HOME={self.env['USERPROFILE']}\n", meta.stdout)

        pid_file = self.root / "hang.pid"
        started = time.monotonic()
        hang = self.run_ps_functions(
            script, ("Warn", "Test-App"),
            prelude + f"$r = Test-App {ps_quote(app_dir)}; if ($r) {{ throw 'hang unexpectedly passed' }}; Write-Output 'HANG-OK'\n",
            strict="2", CHECK_SLEEP_MS="60000", CHECK_PID_FILE=str(pid_file), WINGS_TEST_STARTUP_TIMEOUT_MS="1500",
        )
        elapsed = time.monotonic() - started
        self.assertEqual(hang.returncode, 0, hang.stdout + hang.stderr)
        self.assertIn("HANG-OK", hang.stdout)
        self.assertIn("install: the startup check took too long", hang.stderr)
        self.assertLess(elapsed, 20.0)
        self.assertTrue(pid_file.exists(), "hanging child never started before timeout")
        child_pid = int(pid_file.read_text(encoding="utf-8").strip())
        alive = subprocess.run(
            [self.shell, "-NoProfile", "-Command", f"if (Get-Process -Id {child_pid} -ErrorAction SilentlyContinue) {{ Stop-Process -Id {child_pid} -Force; exit 1 }}"],
            capture_output=True, text=True, check=False, timeout=30,
        )
        self.assertEqual(alive.returncode, 0, f"hanging child {child_pid} survived timeout")

    def test_startup_check_win_build_wings_ps1(self) -> None:
        script = TOOLS_DIR / "win-build-wings.ps1"
        smoke_dir = self.root / "smoke 'quoted' dir"
        smoke_dir.mkdir()
        exe = smoke_dir / EXE
        shutil.copy(self.stand_in, exe)
        missing_exe = smoke_dir / "missing.exe"
        bad_exe = smoke_dir / "bad.exe"
        bad_exe.write_bytes(b"not a valid windows executable")

        race = self.run_ps_functions(
            script, ("Invoke-IsolatedSmoke",),
            (
                f"$env:CHECK_FAST = '0'; for ($i = 0; $i -lt 30; $i++) {{ Invoke-IsolatedSmoke -ExePath {ps_quote(exe)} | Out-Null }}\n"
                f"$env:CHECK_FAST = '3'; for ($i = 0; $i -lt 30; $i++) {{ $ok = $false; try {{ Invoke-IsolatedSmoke -ExePath {ps_quote(exe)} | Out-Null }} catch {{ if ($_.Exception.Message -match 'exit code 3') {{ $ok = $true }} else {{ throw }} }}; if (-not $ok) {{ throw \"three #$i passed\" }} }}\n"
                "Remove-Item Env:CHECK_FAST\n"
                f"for ($i = 0; $i -lt 30; $i++) {{ $ok = $false; try {{ Invoke-IsolatedSmoke -ExePath {ps_quote(missing_exe)} | Out-Null }} catch {{ if ($_.Exception.Message -match 'failed to start smoke process .+: .+') {{ $ok = $true }} else {{ throw }} }}; if (-not $ok) {{ throw \"missing #$i passed\" }} }}\n"
                f"$ok = $false; try {{ Invoke-IsolatedSmoke -ExePath {ps_quote(bad_exe)} | Out-Null }} catch {{ if ($_.Exception.Message -match 'failed to start smoke process .+: .+') {{ $ok = $true }} else {{ throw }} }}; if (-not $ok) {{ throw 'bad passed' }}\n"
                "Write-Output 'RACE-OK'\n"
            ),
        )
        self.assertEqual(race.returncode, 0, race.stdout + race.stderr)
        self.assertIn("RACE-OK", race.stdout)

        flood = self.run_ps_functions(
            script, ("Invoke-IsolatedSmoke",),
            f"Invoke-IsolatedSmoke -ExePath {ps_quote(exe)}\n",
            CHECK_FLOOD_KB="70",
        )
        self.assertEqual(flood.returncode, 0, flood.stderr)
        self.assertIn("OUT-BEGIN", flood.stdout)
        self.assertIn("OUT-END", flood.stdout)
        self.assertGreater(flood.stdout.count("o"), 65536)
        self.assertIn("ERR-BEGIN", flood.stdout)
        self.assertIn("ERR-END", flood.stdout)
        self.assertGreater(flood.stdout.count("e"), 65536)

        utf8 = self.run_ps_functions(
            script, ("Invoke-IsolatedSmoke",),
            f"Invoke-IsolatedSmoke -ExePath {ps_quote(exe)}\n",
            CHECK_UTF8="1",
        )
        self.assertEqual(utf8.returncode, 0, utf8.stderr)
        self.assertIn("caf\u00e9-out", utf8.stdout)
        self.assertIn("caf\u00e9-err", utf8.stdout)

        orig_home = self.env["USERPROFILE"]
        meta = self.run_ps_functions(
            script, ("Invoke-IsolatedSmoke",),
            f"$out = (Invoke-IsolatedSmoke -ExePath {ps_quote(exe)}) | Out-String -Width 4096\n"
            "[Console]::Out.Write($out)\n"
            f"if ($env:USERPROFILE -ne {ps_quote(orig_home)}) {{ throw \"USERPROFILE not restored: $env:USERPROFILE\" }}\n",
            CHECK_META="1",
        )
        self.assertEqual(meta.returncode, 0, meta.stderr)
        self.assertIn("ARGS=--check-startup\n", meta.stdout)
        self.assertIn(f"CWD={smoke_dir}\n", meta.stdout)
        home_line = next((line for line in meta.stdout.splitlines() if line.startswith("HOME=")), "")
        self.assertIn("wings-smoke-", home_line, meta.stdout)
        self.assertNotEqual(home_line, f"HOME={orig_home}")

        rel = self.root / "tgt" / "release"
        rel.mkdir(parents=True)
        shutil.copy(self.stand_in, rel / EXE)
        out_dir = self.root / "out 'q'"
        e2e = subprocess.run(
            [self.shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
             "-SkipBuild", "-Smoke", "-CargoTargetDir", str(self.root / "tgt"), "-OutDir", str(out_dir)],
            env={**self.env, "CHECK_FAST": "0"}, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, errors="replace", check=False, timeout=180,
        )
        self.assertEqual(e2e.returncode, 0, e2e.stdout + e2e.stderr)
        self.assertIn(f"READY {out_dir}", e2e.stdout)


class InstallPowerShell7Tests(InstallWindowsTests):
    """The same under PowerShell 7, where that is installed."""

    shell = "pwsh.exe"


if __name__ == "__main__":
    unittest.main()
