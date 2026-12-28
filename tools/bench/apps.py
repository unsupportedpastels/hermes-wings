"""Starts the mock gateway and one of the two apps, each in its own throwaway home."""

import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
import urllib.request

import procs
from screen import HEIGHT, WIDTH, DriverScreen, Screen

HERE = os.path.dirname(os.path.abspath(__file__))
TOKEN = "synthetic-bench-token"


def bench_host():
    """An address of this machine that is not loopback, so Desktop asks for gzip as it does with a remote gateway."""
    if os.environ.get("WINGS_BENCH_HOST"):
        return os.environ["WINGS_BENCH_HOST"]
    shown = subprocess.run(["ip", "-4", "-o", "addr", "show", "dev", "docker0"], capture_output=True, text=True).stdout.split()
    return shown[shown.index("inet") + 1].split("/")[0] if "inet" in shown else "127.0.0.1"


class Gateway:
    def __init__(self, fixture, plain=False):
        self.proc = subprocess.Popen(
            ["node", os.path.join(HERE, "../mock_gateway.mjs"), "--fixture", fixture, "--token", TOKEN, "--host", bench_host(), "--bench-plain" if plain else "--bench"],
            stdout=subprocess.PIPE,
        )
        self.ready = json.loads(self.proc.stdout.readline())
        self.url = self.ready["url"]

    def ask(self, path):
        with urllib.request.urlopen(f"{self.ready['control']}/{path}", timeout=20) as r:
            return json.load(r)

    def close(self):
        self.proc.terminate()
        self.proc.wait()


def _env(home, display):
    keep = {k: os.environ[k] for k in ("PATH", "LANG", "USER", "LOGNAME") if k in os.environ}
    # Nothing but the mock gateway may be reached: a dead proxy takes everything else.
    return keep | {
        "HOME": home, "DISPLAY": display, "TMPDIR": os.path.join(home, "tmp"), "XDG_RUNTIME_DIR": os.path.join(home, "run"),
        "HERMES_HOME": os.path.join(home, ".hermes"), "HERMES_GATEWAY_LOCK_DIR": os.path.join(home, "locks"),
        "HTTP_PROXY": "http://127.0.0.1:9", "HTTPS_PROXY": "http://127.0.0.1:9", "NO_PROXY": f"{bench_host()},127.0.0.1,localhost",
        "DBUS_SESSION_BUS_ADDRESS": "disabled:", "TZ": "UTC", "HERMES_BENCH_TOKEN": TOKEN,
    }


SEEN = {"hermes.desktop.agentShell.v1": "true", "hermes-desktop-mode-v1": "dark", "hermes-desktop-theme-v2": "portal",
        "hermes.desktop.guidance.v1": json.dumps({"firstTimeSplash": "seen", "renameSplash": "not_applicable"})}


class App:
    """One run of one app. `where` holds the pixel positions of the controls in that app's layout."""

    name = ""
    where = {}

    def __init__(self, gateway, home=None, draw=True):
        self.home = home or tempfile.mkdtemp(prefix="wings-bench-")
        for folder in (".hermes", "tmp", "run", "locks", "fb", "bin"):
            os.makedirs(os.path.join(self.home, folder), mode=0o700, exist_ok=True)
        self.gateway, self.drawn = gateway, draw
        self.screen = self.display(draw)
        self.log = open(os.path.join(self.home, "app.log"), "ab")
        self.t0 = time.perf_counter()
        self.proc = self.launch(_env(self.home, getattr(self.screen, "name", "")))
        self.tree = procs.Tree(self.proc.pid)
        self.window = None

    def display(self, draw):
        return Screen(os.path.join(self.home, "fb"))

    def wait_window(self, seconds=60):
        while time.perf_counter() - self.t0 < seconds:
            found = self.screen.window()
            if found:
                self.window = found[1]
                at = time.perf_counter() - self.t0
                self.screen.fit(self.window)
                return at * 1000
            if self.proc.poll() is not None:
                break
            time.sleep(0.004)
        raise RuntimeError(f"{self.name}: no window; see {self.home}/app.log")

    def close(self, keep_home=False):
        pids = procs.tree(self.proc.pid)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        self.proc.wait()
        self.log.close()
        self.screen.close()
        if not keep_home:
            shutil.rmtree(self.home, ignore_errors=True)


class Wings(App):
    """The real app code on the display-less platform in `wings-driver`."""

    name = "wings"
    where = {"list": (224, 296, 512, 536), "more": (304, 523), "tenth": (340, 803), "row": (340, 403), "composer": (900, 846), "typed": (565, 800, 1505, 826)}

    def display(self, draw):
        return DriverScreen(os.path.join(self.home, "fb/frame"), draw)

    def launch(self, env):
        env |= {
            "VK_ICD_FILENAMES": "/usr/share/vulkan/icd.d/lvp_icd.json", "VK_DRIVER_FILES": "/usr/share/vulkan/icd.d/lvp_icd.json",
            "XDG_CONFIG_HOME": os.path.join(self.home, ".config"), "XDG_DATA_HOME": os.path.join(self.home, ".local/share"),
        }
        if self.screen.path:
            env["BENCH_FRAMEBUFFER"] = self.screen.path
        args = [os.environ["WINGS_BENCH_WINGS"], "--gateway", self.gateway.ready["loopback_url"], "--token-env", "HERMES_BENCH_TOKEN", "--size", f"{WIDTH}x{HEIGHT}"]
        args += ["--fonts-dir", os.path.join(HERE, "../../crates/wings-icons/assets/fonts")]
        proc = subprocess.Popen(args, env=env, cwd=self.home, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True)
        self.screen.proc = proc
        return proc


class Desktop(App):
    name = "desktop"
    where = {"list": (224, 296, 512, 488), "more": (298, 476), "tenth": (340, 758), "row": (340, 318), "composer": (900, 846), "typed": (565, 800, 1505, 826),
             "pages": {"settings": [(72, 898)], "plugins": [(97, 222)], "skills": [(392, 172)]}}

    def launch(self, env):
        source = os.environ["WINGS_BENCH_DESKTOP"]
        data = os.path.join(self.home, "user-data")
        os.makedirs(data, exist_ok=True)
        with open(os.path.join(data, "window-state.json"), "w") as f:
            json.dump({"x": 0, "y": 0, "width": WIDTH, "height": HEIGHT, "isMaximized": False}, f)
        with open(os.path.join(self.home, ".hermes/ui-preferences.json"), "w") as f:
            json.dump({"version": 1, "generation": "bench", "revision": 1, "values": SEEN}, f)
        # Desktop also starts a gateway of its own on this machine. Here it must not find one.
        for tool in ("python3", "gh", "hermes"):
            path = os.path.join(self.home, "bin", tool)
            with open(path, "w") as f:
                f.write("#!/bin/sh\nexit 1\n")
            os.chmod(path, 0o755)
        env |= {
            "PATH": f"{self.home}/bin:{env['PATH']}", "HERMES_DESKTOP_USER_DATA_DIR": data, "HERMES_DESKTOP_IGNORE_EXISTING": "1",
            "HERMES_DESKTOP_HERMES_ROOT": source, "HERMES_DESKTOP_PYTHON": f"{self.home}/bin/python3", "HERMES_DESKTOP_APP_NAME": "HermesBench",
            "HERMES_DESKTOP_SKIP_QUIT_CONFIRM": "1", "HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION": "1", "HERMES_DESKTOP_CDP_PORT": "off",
            "HERMES_DESKTOP_REMOTE_URL": self.gateway.url, "HERMES_DESKTOP_REMOTE_TOKEN": TOKEN, "GIT_NO_LAZY_FETCH": "1",
        }
        args = [os.environ["WINGS_BENCH_ELECTRON"], ".", "--no-sandbox", "--disable-gpu", "--password-store=basic", f"--user-data-dir={data}"]
        if os.environ.get("WINGS_BENCH_CDP"):
            args.append(f"--remote-debugging-port={os.environ['WINGS_BENCH_CDP']}")
        return subprocess.Popen(args, env=env, cwd=os.path.join(source, "apps/desktop"), stdout=self.log, stderr=self.log)


APPS = {"wings": Wings, "desktop": Desktop}
