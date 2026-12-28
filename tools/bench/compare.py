#!/usr/bin/env python3
"""Measures Hermes Wings against Hermes Desktop on one synthetic gateway.

    python3 tools/bench/compare.py --out results --runs 3

See tools/bench/README.md for what has to be built first and how to read the
numbers. Only complete runs are appended to <out>/runs.jsonl and included in
<out>/table.md. Any failed run makes the command exit nonzero.
"""

import argparse
import fcntl
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import report
import scenarios
from apps import APPS, HERE, Gateway


def everyday(name, gateway, record):
    """Start on a used home, open and switch chats, scroll, lose the network, open the pages."""
    app = APPS[name](gateway)
    app.wait_window()
    time.sleep(12)
    app.close(keep_home=True)
    # The gateway keeps its address, so whatever the app cached on disk still applies.
    app = APPS[name](gateway, home=app.home)
    try:
        record(scenarios.start(app))
        scenarios.expand(app)
        for step in (scenarios.chats, scenarios.scroll, scenarios.reconnect, scenarios.pages):
            record(step(app))
    finally:
        app.close()


def _loaded(name, gateway, steps, draw=True, tag=""):
    app = APPS[name](gateway, draw=draw)
    try:
        app.wait_window()
        time.sleep(8)
        scenarios.expand(app)
        for step in steps:
            yield {key + tag: value for key, value in step(app).items()}
    finally:
        app.close()


def busy(name, gateway, record):
    """Typing during a reply, a reply for a minute, twenty subagents for a minute."""
    steps = (scenarios.typing, scenarios.stream, scenarios.subagents)
    for numbers in _loaded(name, gateway, steps):
        record(numbers)


def quiet(name, gateway, record):
    """Nothing happens for five minutes, first on screen and then hidden."""
    steps = (scenarios.idle, lambda app: scenarios.idle(app, hidden=True, continued=True))
    for numbers in _loaded(name, gateway, steps, draw=name != "wings"):
        record(numbers)


def undrawn(name, gateway, record):
    """Wings once more without drawing: its own work only, as a graphics chip would leave it."""
    if name != "wings":
        return
    steps = (scenarios.scroll, scenarios.stream, scenarios.subagents)
    for numbers in _loaded(name, gateway, steps, draw=False, tag="_undrawn"):
        record(numbers)


GROUPS = {"everyday": everyday, "busy": busy, "undrawn": undrawn, "quiet": quiet}


def expected_steps(group, name):
    if group == "everyday":
        steps = {"start", "open_cold", "open_warm", "open_long", "switch_ten", "scroll", "reconnect"}
        if name == "desktop":
            steps.update({"settings", "plugins", "skills"})
        return steps
    if group == "busy":
        return {"typing", "stream", "subagents"}
    if group == "quiet":
        return {"idle_visible", "idle_hidden"}
    if group == "undrawn":
        return {"scroll_undrawn", "stream_undrawn", "subagents_undrawn"} if name == "wings" else set()
    return None  # An externally supplied control group has no declared steps.


def publish(out, lines):
    """Validate and render the entire candidate before replacing either previous file."""
    path, table = out / "runs.jsonl", out / "table.md"
    with tempfile.TemporaryDirectory(dir=out) as temp:
        rows, markdown = Path(temp) / path.name, Path(temp) / table.name
        previous = path.read_bytes() if path.exists() else b""
        with rows.open("wb") as f:
            f.write(previous)
            if previous and not previous.endswith(b"\n"):
                f.write(b"\n")
            f.writelines(line.encode() for line in lines)
        report.write(rows, markdown)
        # Both staged files are on the destination filesystem. Keep the old inode
        # available for rollback if replacing the table fails.
        backup = Path(temp) / "previous"
        if path.exists():
            os.link(path, backup)
        rows.replace(path)
        try:
            markdown.replace(table)
        except OSError:
            if backup.exists():
                backup.replace(path)
            else:
                path.unlink()
            raise


def main():
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    cli.add_argument("--out", required=True)
    cli.add_argument("--runs", type=int, default=3)
    cli.add_argument("--apps", default="wings,desktop")
    cli.add_argument("--groups", default=",".join(GROUPS))
    cli.add_argument("--plain", action="store_true", help="a gateway without gzip, ETag and socket compression")
    cli.add_argument("--label", default="", help="written into every record, such as the commit of the Wings build")
    args = cli.parse_args()
    os.makedirs(args.out, exist_ok=True)
    work = tempfile.mkdtemp(prefix="wings-bench-fixture-")
    fixture = os.path.join(work, "fixture.json")
    subprocess.run(["node", os.path.join(HERE, "gen_fixture.mjs"), fixture], check=True)
    failed_runs = set()
    staged_lines, staged_summaries = [], []
    # Only one Desktop may run on a shared machine.
    lock = open(os.environ.get("WINGS_BENCH_LOCK") or os.path.join(work, "lock"), "a")
    try:
        for run in range(args.runs):
            # A later step can fail after earlier steps have already called record.
            lines = []
            summaries = []
            for group in args.groups.split(","):
                for name in args.apps.split(","):
                    if name == "desktop":
                        fcntl.flock(lock, fcntl.LOCK_EX)
                    gateway = Gateway(fixture, args.plain)

                    recorded = set()

                    def record(numbers):
                        for scenario, values in numbers.items():
                            recorded.add(scenario)
                            line = {**values, "app": name, "scenario": scenario, "run": run, "plain": args.plain, "label": args.label}
                            line["load"] = os.getloadavg()[0]
                            lines.append(json.dumps(line) + "\n")
                            scores = {k: round(v, 1) for k, v in values.items() if isinstance(v, float)}
                            summaries.append((time.strftime("%H:%M:%S"), name, scenario, scores))

                    try:
                        GROUPS[group](name, gateway, record)
                        expected = expected_steps(group, name)
                        if expected is None and not recorded:
                            raise ValueError("no results recorded")
                        if expected is not None and recorded != expected:
                            raise ValueError(f"missing {sorted(expected - recorded)}, unexpected {sorted(recorded - expected)}")
                    except Exception as error:
                        failed_runs.add(run)
                        print(f"{name} {group} run {run} failed: {error!r}", file=sys.stderr, flush=True)
                    finally:
                        gateway.close()
                        fcntl.flock(lock, fcntl.LOCK_UN)
            if run in failed_runs:
                print(f"Skipping incomplete run {run} ({len(lines)} rows)", file=sys.stderr, flush=True)
                continue
            try:
                # Keep bad receipts out without discarding independent good rounds.
                report.validate(lines, f"run {run}")
            except ValueError as error:
                failed_runs.add(run)
                print(f"Skipping run {run}: {error}", file=sys.stderr, flush=True)
                continue
            staged_lines.extend(lines)
            staged_summaries.extend(summaries)
        # An earlier invocation may have collected the other arm for *all* runs.
        # Match against it once, never scoring or publishing a matching prefix.
        if staged_lines:
            try:
                publish(Path(args.out), staged_lines)
            except (ValueError, OSError) as error:
                print(f"Cannot publish runs: {error}", file=sys.stderr, flush=True)
                raise SystemExit(1) from error
            for summary in staged_summaries:
                print(*summary, flush=True)
    finally:
        lock.close()
        shutil.rmtree(work, ignore_errors=True)
    if failed_runs:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
