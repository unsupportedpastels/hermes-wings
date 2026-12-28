"""Turns runs.jsonl into the Desktop / Wings / factor table: median, with the worst run in brackets."""

import json
import statistics
import sys

from turn_meter import OPEN_CHATS, TURN_SLOTS, check_open, turn_row_error

MB, KB = 1e6, 1e3
# scenario, title, [(field, label, divisor, unit, carries over to the Mac)]
TIME = lambda field, label: (field, label, 1, "ms", "no")
NET = [("requests", "HTTP requests", 1, "", "yes"), ("calls", "socket calls", 1, "", "yes"), ("down", "downloaded", KB, "KB", "yes"), ("body", "text to parse", KB, "KB", "yes")]
CPU = ("cpu_app", "processor, without drawing", 1, "s", "roughly")
MEM = ("memory", "memory", 1, "MB", "no")
TURN = [("seconds", "whole turn incl. sync", 1, "s", "no"), *NET, CPU,
        ("fixed.seconds", "timing window only", 1, "s", "no"),
        ("fixed.cpu_app", "processor in timing window", 1, "s", "roughly")]
ROWS = [
    ("start", "Start, app used before", [TIME("window", "window"), TIME("first_list", "chat list"), TIME("usable", "usable"), ("connects", "connects", 1, "", "yes"), *NET, CPU, MEM]),
    ("open_cold", "Open a chat, first time", [TIME("first", "first change"), TIME("done", "finished"), *NET, CPU]),
    ("open_warm", "Open the same chat again", [TIME("first", "first change"), TIME("done", "finished"), *NET, CPU]),
    ("open_long", "Open the 2,000-message chat", [TIME("first", "first change"), TIME("done", "finished"), *NET, CPU]),
    ("switch_ten", "Switch through 10 opened chats", [TIME("done", "per chat"), TIME("worst", "slowest chat"), *NET, CPU]),
    ("scroll", "Scroll the long chat", [TIME("response", "wheel to screen"), TIME("response_worst", "slowest"), ("updates", "screen updates", 1, "/s", "no"), *NET, CPU]),
    ("typing", "Type 200 letters during a reply", [TIME("response", "key to screen"), TIME("response_p95", "95th percentile"), *TURN]),
    ("stream", "Reply", [("updates", "screen updates (fixed)", 1, "/s", "no"), TIME("gap", "longest pause (fixed)"), *TURN, MEM, ("grown", "memory added", 1, "MB", "no")]),
    ("subagents", "Subagents", [("updates", "screen updates (fixed)", 1, "/s", "no"), *TURN, MEM]),
    ("idle_visible", "Idle 5 min, visible", [*NET, CPU, ("wakeups", "wake-ups", 1, "/s", "roughly"), MEM]),
    ("idle_hidden", "Idle 5 min, hidden", [*NET, CPU, ("wakeups", "wake-ups", 1, "/s", "roughly"), MEM]),
    ("settings", "Open Settings", [TIME("done", "finished"), *NET, CPU]),
    ("skills", "Open Skills", [TIME("done", "finished"), *NET, CPU]),
    ("plugins", "Open Plugins", [TIME("done", "finished"), *NET, CPU]),
    ("reconnect", "After the network dropped", [TIME("back", "connected again"), *NET, CPU]),
]
HIGHER_IS_BETTER = {"updates"}


def show(value, unit):
    digits = 0 if abs(value) >= 20 or unit == "ms" else 1 if abs(value) >= 2 else 2
    text = f"{value:,.{digits}f}"
    return f"{text.rstrip('0').rstrip('.') if '.' in text else text} {unit}".strip()


def load(path):
    with open(path) as f:
        return validate(f, path)


def validate(lines, path):
    """Index complete rows without rendering or publishing any scores."""
    out = {}
    scripts = {}
    seen = set()
    for number, line in enumerate(lines, 1):
        r = json.loads(line)
        where = f"{path}:{number}"
        if (not isinstance(r, dict) or type(r.get("plain")) is not bool or
                not all(isinstance(r.get(k), str) and r[k] for k in ("app", "scenario"))):
            raise ValueError(f"{where}: incomplete row identity")
        scenario = r["scenario"].removesuffix("_undrawn")
        if scenario in OPEN_CHATS:
            try:
                check_open(r.get("open"), scenario)
            except ValueError as exc:
                raise ValueError(f"{where}: {exc}; use a fresh results directory") from exc
        if scenario in TURN_SLOTS:
            try:
                error = turn_row_error(r, scenario)
            except (KeyError, AttributeError, TypeError, OverflowError) as exc:
                raise ValueError(f"{where}: incomplete turn receipt") from exc
            if error:
                raise ValueError(f"{where}: invalid turn: {error}; use a fresh results directory")
            if scripts.setdefault((scenario, r["plain"]), r["script"]) != r["script"]:
                raise ValueError(f"{where}: mixed turn workloads for {scenario}")
        key = r["app"], r["scenario"], r["plain"]
        if type(r.get("run")) is not int or r["run"] < 0:
            raise ValueError(f"{where}: missing or invalid run")
        if (key, r["run"]) in seen:
            raise ValueError(f"{where}: duplicate row for {key}, run {r['run']}")
        seen.add((key, r["run"]))
        out.setdefault(key, []).append(r)
    if not out:
        raise ValueError(f"{path}: empty report")
    # Undrawn processor time may substitute for the drawn sample. Its run IDs
    # must match too. Compare only arms present for this scenario and mode.
    rounds = {}
    for (app, scenario, plain), rows in out.items():
        key = scenario.removesuffix("_undrawn"), plain
        ids = {row["run"] for row in rows}
        if rounds.setdefault(key, ids) != ids:
            raise ValueError(f"{path}: unmatched runs for {app} {scenario}, plain={plain}")
    return out


def undrawn(runs, app, scenario, field, plain):
    """Wings draws in software here, so its own processor time comes from the run without drawing, if there is one."""
    return app == "wings" and field in ("cpu_app", "fixed.cpu_app") and ("wings", scenario + "_undrawn", plain) in runs


def pick(runs, app, scenario, field, plain):
    if undrawn(runs, app, scenario, field, plain):
        scenario += "_undrawn"
    rows = runs.get((app, scenario, plain), [])
    if field.startswith("fixed."):
        rows = [r["fixed"] for r in rows]
        field = field.removeprefix("fixed.")
    values = [r[field] for r in rows if isinstance(r.get(field), (int, float)) and r[field] == r[field]]
    if not values:
        return None
    worst = min(values) if field in HIGHER_IS_BETTER else max(values)
    return statistics.median(values), worst, len(values)


def table(runs, plain=False):
    lines = ["| What | Desktop | Wings | Wings is | Holds on the Mac |", "|---|---:|---:|---:|---|"]
    for scenario, title, fields in ROWS:
        cells = []
        for field, label, by, unit, mac in fields:
            d, w = (pick(runs, app, scenario, field, plain) for app in ("desktop", "wings"))
            if not d and not w:
                continue
            text = lambda v: f"{show(v[0] / by, unit)} ({show(v[1] / by, unit)})" if v else "not measured"
            # The idle runs never draw; every other one without an undrawn twin includes copying finished frames.
            copied = w and field in ("cpu_app", "fixed.cpu_app") and not scenario.startswith("idle") and not undrawn(runs, "wings", scenario, field, plain)
            # Scheduled intervals are not latency scores.
            compare = d and w and field not in ("seconds", "fixed.seconds")
            factor = ""
            if compare and d[0] > 0 and w[0] > 0:
                gain = w[0] / d[0] if field in HIGHER_IS_BETTER else d[0] / w[0]
                word = "more" if field in HIGHER_IS_BETTER else "less"
                factor = "same" if 0.95 < gain < 1.05 else f"{gain:.1f}x {word}" if gain > 1 else f"**{1 / gain:.1f}x {'less' if word == 'more' else 'more'}**"
            elif compare and d[0] >= 0 and w[0] >= 0:
                factor = "same" if d[0] == w[0] else ("none" if w[0] == 0 else "**only Wings**")
            cells.append(f"| {label} | {text(d)} | {text(w)}{'*' if copied else ''} | {factor} | {mac} |")
        if cells:
            if scenario in TURN_SLOTS:
                sample = next(rows[0] for (_, key, mode), rows in runs.items()
                              if key.removesuffix("_undrawn") == scenario and mode == plain)
                title += f" (`{sample['script']}`, whole turn)"
                if "schedule" in sample:
                    title += ", " + sample["schedule"]
            lines += [f"| **{title}** | | | | |", *cells]
    if any(key.removesuffix("_undrawn") in OPEN_CHATS and mode == plain for _, key, mode in runs):
        lines += ["", "Idle and scroll verify the gateway open, not the visible tab, transcript or wheel movement."]
    return "\n".join(lines)


def write(path, out):
    runs = load(path)
    sections = []
    for plain in (False, True):
        if any(key[2] == plain for key in runs):
            sections.append(f"## Gateway {'without' if plain else 'with'} gzip, ETag and socket compression\n\n{table(runs, plain)}\n\n")
    with open(out, "w") as f:
        f.writelines(sections)


if __name__ == "__main__":
    write(sys.argv[1], sys.argv[2])
