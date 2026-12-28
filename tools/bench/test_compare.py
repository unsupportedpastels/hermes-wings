"""Driver control flow only: no clients, sockets, or performance measurements."""

import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import compare


def opened(chat):
    return {"method": "session.resume", "primary_owner": True, "fixture_chat": chat,
            "owner_connected": True, "subscription_current": True, "generation_current": True}


class CompareTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
        self.rows = self.out / "runs.jsonl"
        self.table = self.out / "table.md"

    def invoke(self, group, apps="wings", runs=1, group_name="control"):
        argv = ["compare.py", "--out", str(self.out), "--runs", str(runs), "--apps", apps, "--groups", group_name]
        with (patch.object(sys, "argv", argv), patch.object(sys, "stderr", io.StringIO()) as err,
              patch.object(sys, "stdout", io.StringIO()) as stdout, patch.object(compare.subprocess, "run"),
              patch.dict(compare.os.environ, WINGS_BENCH_LOCK=""), patch.object(compare, "Gateway") as gateway,
              patch.dict(compare.GROUPS, {group_name: group})):
            try:
                compare.main()
                status = 0
            except SystemExit as exit:
                status = exit.code
        self.summaries = stdout.getvalue().splitlines()
        if status and runs == 1:
            self.assertEqual(stdout.getvalue(), "")
        self.assertEqual(gateway.return_value.close.call_count, len(apps.split(",")) * runs)
        self.assertFalse(Path(gateway.call_args.args[0]).parent.exists())
        return status, err.getvalue()

    def test_partial_round_not_pooled_even_when_next_round_succeeds(self):
        calls = []

        def group(name, gateway, record):
            calls.append(name)
            record({"control": {}})
            if len(calls) == 2:
                raise RuntimeError("missing completion")

        status, err = self.invoke(group, "wings,desktop", runs=2)
        self.assertIn("desktop control run 0 failed: RuntimeError('missing completion')", err)
        self.assertEqual(status, 1)
        rows = [json.loads(line) for line in self.rows.read_text().splitlines()]
        self.assertEqual([(r["app"], r["run"]) for r in rows], [("wings", 1), ("desktop", 1)])

    def test_split_arms_publish_only_after_the_full_run_set_matches(self):
        def quiet(name, gateway, record):
            record({"idle_visible": {"cpu_app": 1, "open": opened("first")},
                    "idle_hidden": {"cpu_app": 2, "open": opened("first")}})

        self.assertEqual(self.invoke(quiet, "wings", 2, "quiet")[0], 0)
        before = self.rows.read_bytes(), self.table.read_bytes()
        self.assertEqual(self.invoke(quiet, "desktop", 1, "quiet")[0], 1)
        self.assertEqual((self.rows.read_bytes(), self.table.read_bytes()), before)
        self.assertEqual(self.invoke(quiet, "desktop", 2, "quiet")[0], 0)
        self.assertEqual(len(self.summaries), 4)
        self.assertEqual(len(self.rows.read_text().splitlines()), 8)
        self.assertIn("same", self.table.read_text())

    def test_longer_second_arm_cannot_publish_just_the_matching_prefix(self):
        group = lambda name, gateway, record: record({"control": {}})
        self.assertEqual(self.invoke(group)[0], 0)
        before = self.rows.read_bytes(), self.table.read_bytes()
        self.assertEqual(self.invoke(group, "desktop", 2)[0], 1)
        self.assertEqual(self.summaries, [])
        self.assertEqual((self.rows.read_bytes(), self.table.read_bytes()), before)

    def test_bad_receipt_does_not_discard_an_independent_complete_round(self):
        steps = iter([{"stream": {}}, {"control": {}}])
        self.assertEqual(self.invoke(lambda name, gateway, record: record(next(steps)), runs=2)[0], 1)
        self.assertEqual(len(self.summaries), 1)
        self.assertEqual(json.loads(self.rows.read_text())["run"], 1)

    def test_report_rejection_never_publishes_buffered_lines(self):
        def compact(name, gateway, record):
            record({"control": {}})
            record({"stream": {"calls": 0}})

        self.assertEqual(self.invoke(compact)[0], 1)
        self.assertFalse(self.rows.exists() or self.table.exists())

        def good(name, gateway, record):
            record({"control": {}})

        self.assertEqual(self.invoke(good)[0], 0)
        for group, app in ((good, "wings"), (compact, "desktop")):  # Duplicate, then invalid receipt.
            before = self.rows.read_bytes(), self.table.read_bytes()
            self.assertEqual(self.invoke(group, app)[0], 1)
            self.assertEqual((self.rows.read_bytes(), self.table.read_bytes()), before)
        self.rows.write_text('{"app":"wings","scenario":"stream","plain":false,"run":1}\n')
        before = self.rows.read_bytes(), self.table.read_bytes()
        self.assertEqual(self.invoke(good, "desktop")[0], 1)
        self.assertEqual((self.rows.read_bytes(), self.table.read_bytes()), before)

    def test_no_rows_for_one_requested_app_rejects_the_pair(self):
        def group(name, gateway, record):
            if name == "wings":
                record({"control": {}})

        self.assertEqual(self.invoke(group, "wings,desktop")[0], 1)
        self.assertFalse(self.rows.exists() or self.table.exists())

    def test_normal_return_requires_every_declared_step_for_each_arm(self):
        def partial(name, gateway, record):
            record({"idle_visible": {"open": opened("first")}})
            if name == "wings":
                record({"idle_hidden": {"open": opened("first")}})

        status, err = self.invoke(partial, "wings,desktop", group_name="quiet")
        self.assertEqual(status, 1)
        self.assertIn("idle_hidden", err)
        self.assertFalse(self.rows.exists() or self.table.exists())
        self.assertEqual(self.invoke(partial, group_name="quiet")[0], 0)

    def test_busy_and_undrawn_cannot_omit_a_workload(self):
        for group, step in (("busy", "stream"), ("undrawn", "stream_undrawn")):
            with self.subTest(group=group):
                status, err = self.invoke(lambda name, gateway, record: record({step: {}}), group_name=group)
                self.assertEqual(status, 1)
                self.assertIn("subagents", err)
                self.assertFalse(self.rows.exists() or self.table.exists())

    def test_everyday_requires_pages_only_on_desktop(self):
        def everyday(name, gateway, record):
            record({key: {} for key in ("start", "open_cold", "open_warm", "open_long", "switch_ten", "reconnect")})
            record({"scroll": {"open": opened("long")}})

        status, err = self.invoke(everyday, "wings,desktop", group_name="everyday")
        self.assertEqual(status, 1)
        self.assertIn("settings", err)
        self.assertFalse(self.rows.exists() or self.table.exists())
        self.assertEqual(self.invoke(everyday, group_name="everyday")[0], 0)

    def test_require_accepted_open_before_scoring_or_appending(self):
        def line(scenario, proof):
            return json.dumps(dict(app="wings", run=0, scenario=scenario, plain=False, cpu_app=1, open=proof)) + "\n"

        self.table.write_text("previous")
        legacy_sub = opened("first")
        del legacy_sub["subscription_current"]
        legacy_gen = opened("first")
        del legacy_gen["generation_current"]
        legacy_four = dict(legacy_gen)
        del legacy_four["subscription_current"]
        for scenario, proof in [
            ("idle_hidden", legacy_sub), ("idle_hidden", legacy_gen), ("idle_hidden", legacy_four),
            ("scroll", dict(opened("long"), subscription_current=False)),
            ("scroll_undrawn", dict(opened("long"), subscription_current=1)),
            ("scroll", dict(opened("long"), generation_current=False)),
            ("scroll_undrawn", dict(opened("long"), generation_current=1)),
            ("idle_visible", dict(opened("first"), generation_current="true")),
            ("scroll", dict(opened("long"), execution_generation=1)),
            ("idle_visible", opened("other")), ("idle_hidden", opened("long")), ("scroll", opened("first")),
            ("scroll_undrawn", opened("first")), ("scroll", None), ("scroll", dict(opened("long"), primary_owner=1)),
            ("idle_hidden", dict(opened("first"), owner_connected=False)),
            ("scroll", dict(opened("long"), method="session.history")),
            ("scroll", dict(opened("long"), session_id="unredacted")),
        ]:
            self.rows.write_text(line(scenario, proof))
            with self.subTest(scenario=scenario, proof=proof), patch.object(compare.report, "table") as score:
                with self.assertRaisesRegex(ValueError, "open"):
                    compare.report.write(self.rows, self.table)
                self.assertEqual(self.invoke(lambda name, gateway, record: record({"control": {}}), "desktop")[0], 1)
                score.assert_not_called()
                self.assertEqual(self.rows.read_text(), line(scenario, proof))
                self.assertEqual(self.table.read_text(), "previous")

    def test_mismatched_prior_runs_never_replace_either_file(self):
        def line(name, run, scenario):
            return json.dumps(dict(app=name, run=run, scenario=scenario, plain=False, cpu_app=1, open=opened("long"))) + "\n"

        before = line("desktop", 0, "scroll")
        self.rows.write_text(before)
        self.table.write_text("prior")
        for scenario in ("scroll", "scroll_undrawn"):
            with self.subTest(scenario=scenario), self.assertRaisesRegex(ValueError, "unmatched"):
                compare.publish(self.out, [line("wings", 1, scenario)])
            self.assertEqual((self.rows.read_text(), self.table.read_text()), (before, "prior"))
        compare.publish(self.out, [line("wings", 0, "scroll"), line("wings", 0, "scroll_undrawn")])
        self.assertIn("same", self.table.read_text())

    def test_failed_table_replace_rolls_back_new_and_previous_rows(self):
        self.table.mkdir()  # Cannot replace a directory with a file.
        for previous in (None, '{"app":"desktop","scenario":"control","plain":true,"run":0}'):
            if previous:
                self.rows.write_text(previous)
            self.assertEqual(self.invoke(lambda name, gateway, record: record({"control": {}}))[0], 1)
            self.assertEqual(self.rows.read_text() if self.rows.exists() else None, previous)
            self.assertTrue(self.table.is_dir())

    def test_single_client_subset_then_failure_preserves_previous_results(self):
        self.assertEqual(self.invoke(lambda name, gateway, record: record({"control": {}}))[0], 0)
        self.assertIn("## Gateway with gzip", self.table.read_text())
        self.table.write_text("previous report")
        before = self.rows.read_bytes(), self.table.read_bytes()

        def fail(name, gateway, record):
            record({"partial": {}})
            raise ValueError("incomplete")

        status, _ = self.invoke(fail)
        self.assertEqual((self.rows.read_bytes(), self.table.read_bytes()), before)
        self.assertEqual(status, 1)
