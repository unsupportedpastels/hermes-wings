"""Synthetic counter traces only: no display, application scores or network required."""

import io
import json
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import report
import scenarios


class Trace:
    """Control port with a synchronous ACK, late finish, broadcast and delayed HTTP read."""

    now = 0
    entered = None
    draft = None
    drawn = False
    proc = SimpleNamespace(poll=lambda: None)
    where = {"composer": ()}

    def __init__(self, omit=None):
        self.omit = omit
        self.gateway = self.screen = self.tree = self

    def perf_counter(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds
        if self.now > 100:
            raise AssertionError("unbounded poll")

    def press(self, key):
        if key == "enter":
            self.entered = self.now

    def type(self, text):
        self.draft = text

    def ask(self, path):
        if path == "reset":
            self.entered = None
            return
        assert path == "traffic"
        age = -1 if self.entered is None else self.now - self.entered
        t = dict(ws_in={}, ws_out={}, http={}, http_requests=0, http_pending=0, http_304=0,
                 http_body=0, ws_calls=0, ws_plain_out=0, down=0, up=0, turn=None)
        if age < 0:
            return t
        t["ws_in"] = {"prompt.submit": {"n": 1}}
        t.update(ws_calls=1, up=10)
        counts = {"reply prompt.submit": 1, "message.start": 1, "sessions.changed": 2,
                  "message.delta": 149, "session.usage": 1}
        t.update(http_recovered=0, http_aborted=0, logged_statuses={}, rpc_errors=0)
        t["ms"] = int(age * 1000)
        t["turn"] = dict(script=self.draft, tail_frames=0, submit_ack=True, owner_connected=True,
                         owner_ordered=True, owner_tail=False, fixture_slot=2)
        if age >= 3:
            counts.update({"message.complete": 1, "message.delta": 150, "session.usage": 2})
        if age >= 5 and self.omit != "tail":
            t["turn"]["tail_frames"] = 2  # One broadcast on two sockets.
            counts["sessions.changed"] += 2
            t["turn"].update(owner_tail=True, tail_ms=5000)
        if age >= 6:
            t["http_pending"] = int(age < 7.5 or self.omit == "HTTP")
            if not t["http_pending"]:
                t.update(http_requests=1, http_body=42, logged_statuses={"200": 1})
                if self.omit == "failed HTTP":
                    t["logged_statuses"] = {"404": 1}
                if self.omit == "failed RPC":
                    t["rpc_errors"] = 1
        if self.omit in ("submit_ack", "owner_connected", "owner_tail"):
            t["turn"][self.omit] = False
        if self.omit == "target":
            t["turn"]["fixture_slot"] = 1
        if self.omit == "wrong workload":
            t["turn"]["script"] = "bench stream 1 150"
        if self.omit == "duplicate":
            counts["message.complete"] = 2
        counts.pop(self.omit, None)
        t["ws_in"].pop(self.omit, None)
        t["ws_out"] = {k: {"n": n} for k, n in counts.items()}
        t["down"] = sum(counts.values()) + t["http_body"]
        return t

    def run(self):
        with patch.object(scenarios, "time", self), patch.object(scenarios, "open_row", lambda *_: None):
            return scenarios.stream(self, 2)["stream"]

    def cpu(self):
        return {"total": 0, "raster": 0}

    def memory(self):
        return {}

    def frames(self):
        return 0

    def click(self):
        pass


class TurnTests(unittest.TestCase):
    def test_idle_and_scroll_require_the_click_open_through_the_sample(self):
        app = Trace()
        app.where = {"row": (20, 30)}
        app.window = None
        app.wheel = lambda *_: events.append("wheel")
        app.move = lambda *_: events.append("move")
        app.click = lambda *_: events.append("click")
        app.watch = lambda *_: []
        app.hide = lambda *_: events.append("hide")
        app.wakeups = app.blocks = lambda *_: 0
        original = app.ask

        def ask(path):
            events.append(path)
            if path.startswith("reset?"):
                return {"open": before}
            if path == "traffic":
                return dict(original(path), open=after)

        app.ask = ask
        with patch.object(scenarios, "time", app):
            events = []
            before = after = dict(method="session.activate", fixture_chat="first", primary_owner=True,
                                  owner_connected=True, subscription_current=True, generation_current=True)
            self.assertEqual(scenarios.idle(app, 1)["idle_visible"]["open"], after)
            self.assertEqual(events[:4], ["reset", "move", "arm-open", "click"])
            after = None
            with self.assertRaisesRegex(ValueError, "idle_hidden"):
                scenarios.idle(app, 1, hidden=True, continued=True)
            self.assertEqual(events[-3:], ["hide", "reset?open=continue", "traffic"])
            after = dict(before, fixture_chat="long")
            with self.assertRaisesRegex(ValueError, "scroll"):
                scenarios.scroll(app, 1)  # A correct final sample can't repair a wrong initial target.
            before = after
            self.assertEqual(scenarios.scroll(app, 1)["scroll"]["open"], after)
            self.assertEqual((events.count("arm-open"), events.count("wheel")), (3, 1))

    def test_early_ack_late_completion_and_sync_counted_once(self):
        trace = Trace()
        row = trace.run()
        self.assertEqual((row["calls"], row["up"], row["requests"]), (1, 10, 1))
        self.assertEqual(row["down"], trace.ask("traffic")["down"])
        self.assertEqual((row["fixed"]["seconds"], row["fixed"]["calls"]), (2, 0))
        self.assertGreaterEqual(row["seconds"], 7.5)

    def test_reject_incomplete_or_duplicate(self):
        for missing in ("prompt.submit", "reply prompt.submit", "message.start", "message.delta",
                        "session.usage", "message.complete", "tail", "sessions.changed", "duplicate", "wrong workload", "HTTP",
                        "failed HTTP", "failed RPC", "submit_ack", "owner_connected", "owner_tail", "target"):
            expected = {"duplicate": "message.complete", "wrong workload": "workload"}.get(missing, missing)
            with self.subTest(missing=missing), self.assertRaisesRegex(RuntimeError, expected):
                Trace(missing).run()

    def test_settlement_is_measured_from_owner_tail_not_submit_or_completion(self):
        trace = Trace()
        row = trace.run()
        trace.now = trace.entered + 5  # Tail observed; the delayed read hasn't started yet.
        early = trace.ask("traffic")
        self.assertIn("settle", scenarios.turn_error(early, row["script"]) or "")
        tr = row["traffic"]
        for change in ({"owner_ordered": False}, {"tail_ms": None}, {"tail_ms": tr["ms"] - 1999}):
            with self.subTest(change=change):
                self.assertIsNotNone(scenarios.turn_error(tr | {"turn": tr["turn"] | change}, row["script"]))
        self.assertIsNone(scenarios.turn_error(tr | {"ms": tr["turn"]["tail_ms"] + 2000}, row["script"]))

    def test_report_requires_the_scenario_target_even_for_one_arm_or_undrawn_cpu(self):
        row = dict(app="desktop", run=0, scenario="stream", plain=False, **Trace().run())
        for scenario, slot in [("typing", 2), ("typing", True), ("stream", None), ("stream_undrawn", 1)]:
            other = dict(row, app="wings", scenario=scenario)
            other["traffic"] = dict(row["traffic"], turn=dict(row["traffic"]["turn"], fixture_slot=slot))
            rows = [row, other] if scenario.endswith("_undrawn") else [other]
            data = io.StringIO("\n".join(map(json.dumps, rows)))
            with (self.subTest(scenario=scenario, slot=slot), patch("builtins.open", return_value=data),
                  self.assertRaisesRegex(ValueError, "target")):
                report.load("unused")

    def test_report_keeps_fixed_and_whole_turn_separate(self):
        row = dict(app="control", run=0, scenario="stream", plain=False, **Trace().run())
        with patch("builtins.open", return_value=io.StringIO(json.dumps(row))):
            runs = report.load("unused")
        self.assertEqual(report.pick(runs, "control", "stream", "fixed.seconds", False)[0], 2)
        self.assertEqual(report.pick(runs, "control", "stream", "seconds", False)[0], row["seconds"])

    def test_check_cumulative_totals_and_distinct_rounds_before_scoring(self):
        row = dict(app="control", run=0, scenario="stream", plain=False, **Trace().run())
        for label, rows in [("duplicate", [row, row]), ("fixed", [row | row["fixed"]]),
                            ("fixed timing only", [row | {"seconds": row["fixed"]["seconds"]}]),
                            ("missing timing", [row | {"fixed": {}}]), ("missing run", [row | {"run": None}]),
                            ("wrong kind", [row | {"scenario": "subagents"}]),
                            *((key, [row | {key: row[key] + 1}]) for key in scenarios.Meter.totals(row["traffic"]))]:
            data = io.StringIO("\n".join(map(json.dumps, rows)))
            with self.subTest(label=label), patch("builtins.open", return_value=data), self.assertRaises(ValueError):
                report.load("unused")

    def test_sync_checks_status_coverage_without_requiring_an_http_read(self):
        row = Trace().run()
        traffic = row["traffic"]
        for status, count, recovered in [({}, 0, 0), ({"304": 1}, 1, 0), ({"404": 1, "200": 1}, 2, 1)]:
            snapshot = traffic | dict(logged_statuses=status, http_requests=count, http_recovered=recovered,
                                      http_304=status.get("304", 0))
            self.assertIsNone(scenarios.turn_error(snapshot, row["script"]))
        for change in [dict(logged_statuses={}), dict(logged_statuses={"500": 1}), dict(http_aborted=1), dict(http_pending=1),
                       dict(logged_statuses={"404": 1, "200": 1}, http_requests=2)]:
            self.assertIsNotNone(scenarios.turn_error(traffic | change, row["script"]))

    def test_old_unverified_rows_cannot_be_reported_as_whole_turns(self):
        old = dict(app="control", scenario="stream_undrawn", plain=False, calls=0)
        with patch("builtins.open", return_value=io.StringIO(json.dumps(old))), self.assertRaisesRegex(ValueError, "turn"):
            report.load("unused")
