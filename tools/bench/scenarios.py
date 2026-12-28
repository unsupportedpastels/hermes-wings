"""The measured scenarios. Each takes a running app and returns {name: numbers}."""

import statistics
import time

import numpy as np

from screen import settled
from turn_meter import SETTLE_MS, TURN_SLOTS, check_open, turn_error, wire_totals

CHAT = (552, 60, 1520, 770)
PAGE = (210, 60, 1520, 880)

LONG, FIRST, TEN = 0, 1, list(range(1, 11))


class Meter:
    """Traffic, processor time and memory between two moments."""

    def __init__(self, app, *, reset=True, view=None, continued=False):
        self.app = app
        self.view = view
        if view:
            phase = "continue" if continued else "start"
            check_open(app.gateway.ask(f"reset?open={phase}").get("open"), view)
        elif reset:
            app.gateway.ask("reset")
        # The narrower timing window must not erase a submit already on the wire.
        self.offset = {} if reset else self.totals(app.gateway.ask("traffic"))
        self.cpu, self.t0 = app.tree.cpu(), time.perf_counter()

    totals = staticmethod(wire_totals)

    def read(self, traffic=None):
        now, cpu = time.perf_counter() - self.t0, self.app.tree.cpu()
        if traffic is None:
            traffic = self.app.gateway.ask("traffic")
        used = {k: cpu[k] - self.cpu[k] for k in cpu}
        net = {k: v - self.offset.get(k, 0) for k, v in self.totals(traffic).items()}
        if self.view:
            check_open(traffic.get("open"), self.view)
            net["open"] = traffic["open"]
        return net | {
            "seconds": now,
            "cpu_all": used["total"], "cpu_app": used["total"] - used["raster"],
            "memory": sum(self.app.tree.memory().values()),
        }, traffic


def frames_of(app, seconds, box):
    """Watches `box` for `seconds`. Returns (updates per second, longest gap in ms)."""
    seen = app.screen.watch(box, seconds)
    times = [t for t, _ in seen[1:]]
    gaps = [b - a for a, b in zip(times, times[1:])]
    return len(times) / seconds, max(gaps, default=0) * 1000


def start(app, seconds=9):
    """Everything until the window is quiet, on a home the app has used before."""
    meter = Meter(app)
    # The app started a moment ago; its clock and processor time count from the launch.
    meter.cpu, meter.t0 = {"total": 0, "raster": 0}, app.t0
    window = app.wait_window()
    base = (time.perf_counter() - app.t0) * 1000
    whole = app.screen.watch((208, 8, 1520, 888), seconds)
    cut = lambda x0, y0, x1, y1: [(t, f[(y0 - 8) // 16 : (y1 - 8) // 16, (x0 - 208) // 16 : (x1 - 208) // 16]) for t, f in whole]
    _, chats = settled(cut(*app.where["list"]))
    _, composer = settled(cut(704, 472, 1360, 536), spare=3)
    out, traffic = meter.read()
    out |= {
        "window": window, "first_list": base + (chats or 0), "usable": base + max(chats or 0, composer or 0),
        "connects": traffic["ws_in"].get("client.hello", {"n": 0})["n"],
    }
    return {"start": out}


def expand(app):
    """Shows all measured chats in the sidebar. Opening one also removes Desktop's row for the empty new chat."""
    app.screen.click(*app.where["more"])
    time.sleep(1.5)
    app.screen.click(*app.where["tenth"])
    time.sleep(2.5)


def open_row(app, row, seconds=6, quiet=0.7, *, witness=False):
    x, y = app.where["row"]
    meter = Meter(app)
    app.screen.move(x, y + 40 * row)
    time.sleep(0.15)
    if witness:
        app.gateway.ask("arm-open")
    app.screen.click(x, y + 40 * row)
    first, done = settled(app.screen.watch(CHAT, seconds, quiet))
    time.sleep(0.6)
    out, _ = meter.read()
    return out | {"first": first, "done": done}


def middle(rows):
    """The median of every number in a list of dicts."""
    return {k: statistics.median([r[k] for r in rows if r[k] is not None] or [float("nan")]) for k in rows[0]}


def chats(app):
    """Opening for the first time, opening again, the 2,000-message chat, and ten chats in a row."""
    out = {"open_cold": middle([open_row(app, r) for r in (1, 2, 3)])}
    out["open_warm"] = middle([open_row(app, r) for r in (1, 2, 3)])
    out["open_long"] = open_row(app, LONG)
    for row in TEN[3:9]:
        open_row(app, row)
    # The round itself: every chat has been open before.
    meter = Meter(app)
    times = [open_row_quick(app, row) for row in TEN]
    total, _ = meter.read()
    out["switch_ten"] = total | {"done": statistics.median(times), "worst": max(times)}
    return out


def open_row_quick(app, row):
    x, y = app.where["row"]
    app.screen.click(x, y + 40 * row)
    first, done = settled(app.screen.watch(CHAT, 3, 0.25))
    return done or first or 0.0


def scroll(app, notches=120):
    """Wheel up through the long chat, a notch every 33 ms, and back."""
    open_row(app, LONG, witness=True)
    app.screen.move(1030, 400)
    meter, gaps, times = Meter(app, view="scroll"), [], []
    last, t_last = app.screen.blocks(CHAT), time.perf_counter()
    drawn = 0 if app.drawn else app.screen.frames()
    for i in range(notches):
        app.screen.wheel(1030, 400, i >= notches * 2 // 3)
        until = time.perf_counter() + 0.033
        sent, moved = time.perf_counter(), None
        while time.perf_counter() < until or (app.drawn and moved is None and time.perf_counter() < sent + 0.25):
            cur = app.screen.blocks(CHAT)
            if not np.array_equal(cur, last):
                now = time.perf_counter()
                gaps.append((now - t_last) * 1000)
                moved = moved or (now - sent) * 1000
                last, t_last = cur, now
            time.sleep(0.002)
        if moved:
            times.append(moved)
    out, _ = meter.read()
    if not app.drawn:
        return {"scroll": out | {"updates": (app.screen.frames() - drawn) / out["seconds"]}}
    return {"scroll": out | {"response": statistics.median(times or [0]), "response_worst": max(times or [0]), "updates": len(gaps) / out["seconds"]}}


def send(app, text):
    app.screen.click(*app.where["composer"])
    time.sleep(0.2)
    app.screen.type(text)
    time.sleep(0.3)
    meter = Meter(app)
    app.screen.press("enter")
    return meter


def finish_turn(meter, script, seconds, fixed, scenario=None):
    """Keep the old two seconds of reaction time after the actual trailing broadcast."""
    deadline = meter.t0 + seconds + 12
    settle_at = None
    app = meter.app
    while True:
        if app.proc.poll() is not None:
            raise RuntimeError(f"{script}: app exited during turn")
        traffic = app.gateway.ask("traffic")
        now = time.perf_counter()
        if now >= deadline:
            reason = turn_error(traffic, script, scenario) or "sync did not settle in time"
            raise RuntimeError(f"{script}: turn timed out: {reason}")
        if (traffic.get("turn") or {}).get("tail_frames"):
            settle_at = settle_at or now + SETTLE_MS / 1000
            if now >= settle_at and not traffic["http_pending"]:
                break
        time.sleep(min(0.1, deadline - now))

    if error := turn_error(traffic, script, scenario):
        raise RuntimeError(f"{script}: invalid turn: {error}")
    out, _ = meter.read(traffic)
    out["top"] = sorted(((v["n"], k) for k, v in (traffic["http"] | traffic["ws_in"]).items()), reverse=True)[:6]
    # Preserve per-method counts and wire bytes, not raw request URLs.
    out["traffic"] = {k: v for k, v in traffic.items() if k != "log"}
    out["fixed"] = fixed
    out["script"] = script
    out["turn_window"] = "submit through final change + 2s and pending HTTP"
    if script.startswith("bench stream "):
        out["schedule"] = "token-paced usage, nominal fixture duration"
    return out


def typing(app, letters=200):
    """200 letters, 15 per second, while a reply streams at 75 tokens per second."""
    open_row(app, TURN_SLOTS["typing"])
    script = "bench stream 40 75"
    turn = send(app, script)
    time.sleep(1)
    # Two lines are there already, so the line being typed always sits at the same height.
    app.screen.click(*app.where["composer"])
    app.screen.type("x" * 130)
    time.sleep(3)
    meter, waits = Meter(app, reset=False), []
    words = "the quick brown fox jumps over the lazy dog and then runs back to its den "
    box = app.where["typed"]
    raw = lambda: app.screen.pixels[box[1] : box[3], box[0] : box[2], 1].copy()
    for i in range(letters):
        before, sent, shown = raw(), time.perf_counter(), None
        app.screen.type(words[i % len(words)].replace(" ", "x"))
        while time.perf_counter() < sent + 0.066 or (shown is None and time.perf_counter() < sent + 0.4):
            if shown is None and (raw() != before).any():
                shown = (time.perf_counter() - sent) * 1000
            time.sleep(0.001)
        if shown:
            waits.append(shown)
    fixed, _ = meter.read()
    waits.sort()
    time.sleep(12)
    app.screen.press("secondary-a")
    app.screen.press("backspace")
    time.sleep(8)
    out = finish_turn(turn, script, 40, fixed, "typing")
    return {"typing": out | {"response": statistics.median(waits), "response_p95": waits[int(len(waits) * 0.95)], "seen": len(waits)}}


def load(app, name, text, seconds):
    open_row(app, TURN_SLOTS[name])
    time.sleep(1)
    before = sum(app.tree.memory().values())
    turn = send(app, text)
    meter = Meter(app, reset=False)
    updates, gap = frames_of(app, seconds, CHAT) if app.drawn else (app.screen.frames(), time.sleep(seconds))
    if not app.drawn:
        updates, gap = (app.screen.frames() - updates) / seconds, 0
    fixed, _ = meter.read()
    fixed["grown"] = fixed["memory"] - before
    out = finish_turn(turn, text, seconds, fixed, name)
    out |= {"updates": updates, "gap": gap, "grown": out["memory"] - before}
    return {name: out}


def stream(app, seconds=60):
    return load(app, "stream", f"bench stream {seconds} 75", seconds)


def subagents(app, seconds=60):
    return load(app, "subagents", f"bench subagents 20 {seconds}", seconds)


def reconnect(app, seconds=12):
    """The network drops for a moment while a chat is open."""
    open_row(app, FIRST)
    time.sleep(1)
    meter = Meter(app)
    app.gateway.ask("drop")
    time.sleep(seconds)
    out, traffic = meter.read()
    hello = traffic["ws_in"].get("client.hello", {"n": 0})["n"]
    return {"reconnect": out | {"connects": hello, "back": traffic["first_hello"] or float("nan")}}


def idle(app, seconds=300, hidden=False, *, continued=False):
    name = "idle_hidden" if hidden else "idle_visible"
    # A click on an already selected chat can be entirely local. Hide the
    # verified visible session directly rather than guessing after a re-click.
    if not continued:
        open_row(app, FIRST, witness=True)
    app.screen.move(1000, 700)
    if hidden:
        app.screen.hide(app.window)
    time.sleep(5)
    meter, woken = Meter(app, view=name, continued=continued), app.tree.wakeups()
    time.sleep(seconds)
    out, traffic = meter.read()
    out["wakeups"] = (app.tree.wakeups() - woken) / seconds
    out["top"] = sorted(((v["n"], k) for k, v in (traffic["http"] | traffic["ws_in"]).items()), reverse=True)[:6]
    return {name: out}


def pages(app):
    """Settings, Skills and Plugins. Wings shows them in a system web view, which its Linux build lacks."""
    out = {}
    for name, clicks in app.where.get("pages", {}).items():
        meter = Meter(app)
        frames = []
        for spot in clicks:
            app.screen.click(*spot)
            frames = app.screen.watch(PAGE, 6, 1.2)
        first, done = settled(frames)
        time.sleep(1.5)
        numbers, _ = meter.read()
        out[name] = numbers | {"first": first, "done": done}
    return out


