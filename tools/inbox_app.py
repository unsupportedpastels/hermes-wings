#!/usr/bin/env python3
"""Drive five unread rows in the Linux app, including two changes back to a parked agent.

Run only in a disposable desktop with WebKitGTK sandbox support, xdotool and xfwm4:
  dbus-run-session -- xvfb-run -a -s '-screen 0 1450x950x24' sh -c '
    xfwm4 --compositor=off >/dev/null 2>&1 & sleep 1
    python3 tools/inbox_app.py --app target/debug/hermes-wings --webapp dist-webapp --pause 10'

Clicks use the default 1x English layout. A missing row fails the run, never a second click.
Only the loopback fixture is used. --restart restarts it with another agent in front. --leave opens Library right after the result. --outage
stops the gateway for three seconds at each click. --drop-read loses the first read on the
wire. The wire log must show a native read over the same socket as the owner's resume.
"""

import argparse
import json
import os
import signal
import subprocess as sp
import tempfile
import time
import urllib.request
from contextlib import ExitStack
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ORDER = [
    ("secondary-agent", "Research 00"),
    ("bot-agent", "Ops 01"),
    ("secondary-agent", "Research 01"),
    ("default", "Hermes 00"),
    ("bot-agent", "Ops 00"),
]


def seed(path, fixture):
    data = json.loads(fixture.read_text().replace("primary-agent", "default"))
    expected = []
    for i, (owner, title) in enumerate(ORDER):
        sid = f"cron_{owner}_{int(i in (1, 2))}"
        expected.append((owner, sid))
        now = int(time.time()) - 300 * (i + 1)
        run = {
            "job_id": "job-" + sid,
            "job_name": title,
            "delivered_at": now,
            "preview": "Synthetic result",
        }
        data["sessions"].insert(
            0,
            {
                "id": sid,
                "profile": owner,
                "title": title,
                "preview": run["preview"],
                "source": "cron",
                "started_at": now - 10,
                "ended_at": now,
                "last_active": now,
                "last_read_at": 0,
                "message_count": 1,
                "unread": True,
                "archived": False,
                "hidden": False,
                "model_config": {"cron_inbox": run},
            },
        )
        data["messages"][sid] = []
    path.write_text(json.dumps(data))
    return expected


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(5)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait()


def click(x, y):
    print(int(time.time() * 1000), "click", x, y, flush=True)
    sp.run(
        ["xdotool", "mousemove", str(x), str(y), "sleep", "0.08", "click", "1"],
        check=True,
    )


def run(opts, home, stack):
    wire = home / "wire.jsonl"
    db = home / "fixture.json"
    expected = seed(db, opts.fixture)
    env = {
        k: os.environ[k]
        for k in (
            "PATH",
            "DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
            "XAUTHORITY",
            "VK_DRIVER_FILES",
            "LIBGL_ALWAYS_SOFTWARE",
            "LP_NUM_THREADS",
            "NO_AT_BRIDGE",
        )
        if k in os.environ
    }
    env.update(
        HOME=str(home),
        HERMES_HOME=str(home / ".hermes"),
        LANG="C.UTF-8",
        XDG_RUNTIME_DIR=str(home),
        HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION="1",
    )
    gw = sp.Popen(
        ["node", ROOT / "tools/mock_gateway.mjs", "--port", "0", "--fixture", db],
        env=dict(env, WINGS_MOCK_INBOX_LOG=str(wire)),
        stdout=sp.PIPE,
    )
    stack.callback(stop, gw)
    info = json.loads(gw.stdout.readline())

    def post(action, body):
        req = urllib.request.Request(
            info["url"] + "/__wings__/" + action,
            data=json.dumps(body).encode(),
            headers={
                "x-hermes-session-token": info["token"],
                "Content-Type": "application/json",
            },
        )
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            req, timeout=5
        ) as res:
            assert res.status == 200

    def records():
        return (
            [json.loads(line) for line in wire.read_text().splitlines()]
            if wire.exists()
            else []
        )

    out = stack.enter_context((home / "app.log").open("w"))
    app = sp.Popen(
        [
            opts.app.resolve(),
            "--gateway",
            info["url"],
            "--token-env",
            "MOCK_TOKEN",
            "--webapp-dir",
            opts.webapp.resolve(),
            "--fonts-dir",
            opts.fonts.resolve(),
            "--theme",
            "light",
        ],
        env=dict(env, MOCK_TOKEN=info["token"]),
        stdout=out,
        stderr=sp.STDOUT,
    )
    stack.callback(stop, app)
    time.sleep(6)
    click(495, 618)  # collapse Hermes
    time.sleep(1)
    click(495, 680)  # new chat on Scout (Research)
    time.sleep(2)
    for i, (owner, sid) in enumerate(expected):
        click(67, 287)
        time.sleep(7 if not i else 4)
        if opts.drop_read and not i:
            post("inbox", {"faults": {"dropFirstRead": True}})
        if opts.outage:
            post("drop", {})
            gw.send_signal(signal.SIGSTOP)
        try:
            click(436, 175 + 72 * i)
            if opts.leave:
                click(65, 219)
            if opts.outage:
                time.sleep(3)
        finally:
            if opts.outage:
                gw.send_signal(signal.SIGCONT)
        end = time.monotonic() + (25 if opts.outage or opts.drop_read else 8)
        while time.monotonic() < end and not any(
            r["method"] == "marked" and r["id"] == sid for r in records()
        ):
            time.sleep(0.1)
        assert app.poll() is None and gw.poll() is None, "app or gateway exited"
        print(
            "opened",
            owner,
            sid,
            "marks",
            sum(r["method"] == "marked" for r in records()),
            flush=True,
        )
        if i < len(expected) - 1:
            if opts.restart and i == 1:
                # Ops is in front. No tab changes, page revivals or clicks until the rail recovers.
                # Persist the two reads when restarting the otherwise in-memory mock.
                data = json.loads(db.read_text())
                done = [
                    (r["profile"], r["id"])
                    for r in records()
                    if r["method"] == "marked"
                ]
                assert done == expected[:2], done
                for row in data["sessions"]:
                    if (row["profile"], row["id"]) in done:
                        row.update(unread=False, last_read_at=int(time.time()))
                db.write_text(json.dumps(data))
                stop(gw)
                time.sleep(5)
                offset = len(records())
                gw = sp.Popen(
                    [
                        "node",
                        ROOT / "tools/mock_gateway.mjs",
                        "--port",
                        str(info["port"]),
                        "--token",
                        info["token"],
                        "--fixture",
                        db,
                    ],
                    env=dict(env, WINGS_MOCK_INBOX_LOG=str(wire)),
                    stdout=sp.PIPE,
                )
                stack.callback(stop, gw)
                assert json.loads(gw.stdout.readline())["port"] == info["port"]
                time.sleep(15)
                restored = records()[offset:]
                for event in restored:
                    print("reconnected", event)
                agents = {
                    r["profile"]
                    for r in restored
                    if r["native"] and r["method"] == "inbox.list"
                }
                assert agents == {p for p, _ in expected}, agents
            time.sleep(opts.pause)
    click(67, 287)
    time.sleep(3)
    log = records()
    for row in log:
        print(json.dumps(row))
    reads = [r for r in log if r["method"] == "inbox.read"]
    marks = [r for r in log if r["method"] == "marked"]

    def keys(rows):
        return [(r["profile"], r["id"]) for r in rows]

    assert keys(marks) == expected and all(r["unread"] is False for r in marks), keys(
        marks
    )
    assert keys(reads) == (expected[:1] if opts.drop_read else []) + expected, keys(
        reads
    )
    for index, row in enumerate(reads):
        assert row["native"] and row["read"] is True, row
        if opts.drop_read and index == 1:
            # The retry is independent of replay: the replacement socket may resume just after it.
            assert row["port"] != reads[0]["port"]
            assert any(
                r["method"] == "closed" and r["port"] == reads[0]["port"]
                for r in log[: log.index(row)]
            )
            assert any(
                r["method"] == "session.resume"
                and r["port"] == row["port"]
                and keys([r]) == keys([row])
                for r in log
            )
            continue
        earlier = [
            r
            for r in log[: log.index(row)]
            if r["port"] == row["port"] and r["method"] == "session.resume"
        ]
        assert earlier and keys(earlier[-1:]) == keys([row]), (row, earlier)
    print("PASS", vars(opts), keys(marks), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("app", "webapp"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument(
        "--fixture", type=Path, default=ROOT / "fixtures/golden-state.json"
    )
    parser.add_argument(
        "--fonts", type=Path, default=ROOT / "crates/wings-icons/assets/fonts"
    )
    parser.add_argument("--pause", type=float, default=1)
    for key in ("leave", "outage", "drop-read", "restart"):
        parser.add_argument("--" + key, action="store_true")
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder, ExitStack() as stack:
        run(opts, Path(folder), stack)


if __name__ == "__main__":
    main()
