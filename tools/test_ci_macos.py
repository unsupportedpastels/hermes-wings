"""Tests for the macOS checks: which events run them, and that the workflow and the script agree."""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools/ci-macos.sh"
PART = ROOT / "tools/app-test-part.sh"
WORKFLOW = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
EVENTS = ("push", "pull_request", "workflow_dispatch")
FIRST = ["menu_gate::", "approval_glue::", "right_panel::"]
SECOND = ["workspace::", "live_client::", "live_project::"]


def skip(names: list[str]) -> list[str]:
    return [word for name in names for word in ("--skip", name)]


FILTERS = {
    1: FIRST,
    2: SECOND + skip(FIRST),
    3: skip(FIRST + SECOND),
}


def jobs() -> dict[str, str]:
    """The text of each job, by its id."""
    body = WORKFLOW.split("\njobs:\n", 1)[1]
    parts = re.split(r"^  ([a-z][a-z-]*):\n", body, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def steps(job: str) -> list[str]:
    return re.split(r"^      - ", job.split("    steps:\n", 1)[1], flags=re.M)[1:]


def evaluate(expression: str, event: str) -> object:
    """Evaluate the small part of GitHub's expression language that ci.yml uses here."""
    tokens = re.findall(r"'(?:[^']|'')*'|==|!=|&&|\|\||[()]|[\w.-]+", expression)
    if "".join(tokens) != re.sub(r"\s+(?=(?:[^']*'[^']*')*[^']*$)", "", expression):
        raise ValueError(f"cannot read: {expression}")

    def atom() -> object:
        token = tokens.pop(0)
        if token == "(":
            value = either()
        elif token == "fromJSON":
            tokens.pop(0)
            value = json.loads(str(either()))
        elif token.startswith("'"):
            return token[1:-1].replace("''", "'")
        elif token == "github.event_name":
            return event
        else:
            raise ValueError(f"unknown name: {token}")
        if tokens.pop(0) != ")":
            raise ValueError("missing )")
        return value

    def compare() -> object:
        left = atom()
        if tokens and tokens[0] in ("==", "!="):
            equal = tokens.pop(0) == "=="
            return (left == atom()) is equal
        return left

    def both() -> object:
        value = compare()
        while tokens and tokens[0] == "&&":
            tokens.pop(0)
            right = compare()
            value = right if value else value
        return value

    def either() -> object:
        value = both()
        while tokens and tokens[0] == "||":
            tokens.pop(0)
            right = both()
            value = value or right
        return value

    result = either()
    if tokens:
        raise ValueError(f"left over: {tokens}")
    return result


class WorkflowTests(unittest.TestCase):
    def test_app_test_jobs_of_each_event(self) -> None:
        job = jobs()["app-tests"]
        systems = re.search(r"^        os: \$\{\{ (.+) \}\}$", job, re.M)
        parts = re.search(r"^        part: (\[.+\])$", job, re.M)
        assert systems and parts
        self.assertNotRegex(job, r"(?m)^    if:")
        for event in EVENTS:
            with self.subTest(event=event):
                found = [(name, part) for name in evaluate(systems[1], event) for part in json.loads(parts[1])]
                wanted = ["windows-latest", "ubuntu-24.04"]
                if event != "push":
                    wanted.insert(0, "macos-15")
                self.assertEqual(found, [(name, part) for name in wanted for part in (1, 2, 3)])

    def test_only_the_macos_job_depends_on_the_event(self) -> None:
        for name, job in jobs().items():
            condition = re.search(r"^    if: (.+)$", job, re.M)
            for event in EVENTS:
                with self.subTest(job=name, event=event):
                    runs = evaluate(condition[1], event) if condition else True
                    self.assertEqual(runs, name != "macos" or event != "push")
            # A job that waits for a skipped one would be skipped as well.
            self.assertNotRegex(job, r"(?m)^    needs:")

    def test_workflow_stays_read_only(self) -> None:
        self.assertEqual(re.findall(r"^ *permissions:\n((?: +.+\n)+)", WORKFLOW, re.M), ["  contents: read\n"])
        self.assertNotIn("self-hosted", WORKFLOW)
        self.assertNotIn("secrets.", WORKFLOW)
        self.assertNotIn("pull_request_target", WORKFLOW)

    def test_macos_steps_and_limits_match_the_script(self) -> None:
        listed = subprocess.run([SCRIPT, "--list"], check=True, capture_output=True, text=True).stdout
        table = {step: (int(limit), name) for step, limit, name in (row.split("|") for row in listed.splitlines())}
        used: dict[str, tuple[int, str]] = {}
        for name in ("macos", "app-tests"):
            job = jobs()[name]
            whole = int(re.search(r"^    timeout-minutes: (\d+)$", job, re.M)[1])
            for step in steps(job):
                call = re.search(r"^        run: tools/ci-macos\.sh (.+)$", step, re.M)
                if not call:
                    self.assertFalse(name == "macos" and "run:" in step, step)
                    continue
                own = re.search(r"^        timeout-minutes: (\d+)$", step, re.M)
                title = re.search(r"^name: (.+)$", step, re.M)[1]
                limit = int(own[1]) if own else whole
                if name == "macos":
                    used[call[1]] = (limit, title)
                else:
                    self.assertEqual(call[1], "app-tests-${{ matrix.part }}")
                    self.assertIn("        if: runner.os == 'macOS'\n", step)
                    for part in (1, 2, 3):
                        used[f"app-tests-{part}"] = (limit, f"Test wings-app, part {part} of 3")
        self.assertEqual(list(used), list(table))
        self.assertEqual(used, table)

    def test_filters_are_only_in_the_part_script(self) -> None:
        self.assertNotIn("menu_gate", WORKFLOW)
        self.assertNotIn("menu_gate", SCRIPT.read_text(encoding="utf-8"))
        job = jobs()["app-tests"]
        self.assertIn('tests="$(bash tools/app-test-part.sh ${{ matrix.part }})"', job)
        self.assertIn("-- --test-threads=1 ${{ steps.part.outputs.tests }}\n", job)


class ScriptTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.calls = self.tmp / "calls"
        self.stub("bin/cargo", 'echo "cargo files=$(ulimit -Sn) docs=${RUSTDOCFLAGS:-} $*" >> "$CALLS"')
        self.stub("target/release/hermes-wings", 'echo "app home=$(ls "$HOME" | wc -l | tr -d " ") $*" >> "$CALLS"\nexit "${APP_RC:-0}"')

    def stub(self, name: str, body: str) -> None:
        path = self.tmp / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/bash\n{body}\n", encoding="utf-8")
        path.chmod(0o755)

    def run_step(self, *args: str, **env: str) -> tuple[int, list[str]]:
        self.calls.write_text("", encoding="utf-8")
        environment = {
            **os.environ,
            "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}",
            "CALLS": str(self.calls),
            "CARGO_TARGET_DIR": str(self.tmp / "target"),
            "TMPDIR": str(self.tmp),
            **env,
        }
        environment.pop("RUSTDOCFLAGS", None)
        done = subprocess.run(
            ["bash", "-c", 'ulimit -Sn 512; exec "$@"', "-", str(SCRIPT), *args],
            env=environment, cwd=self.tmp, capture_output=True, text=True,
        )
        return done.returncode, self.calls.read_text(encoding="utf-8").splitlines()

    def test_each_step_runs_its_command(self) -> None:
        plain = "cargo files=512 docs= "
        expected = {
            "fmt": plain + "fmt --all -- --check",
            "clippy": plain + "clippy --workspace --all-targets --no-deps --locked -- -D warnings",
            "docs": "cargo files=512 docs=-D warnings doc --workspace --no-deps --locked",
            "lib-tests": "cargo files=2048 docs= test --workspace --exclude wings-app --locked --no-fail-fast",
            "build": plain + "build --release -p wings-app --locked",
        }
        for part, filters in FILTERS.items():
            command = "test -p wings-app --locked --no-fail-fast -- --test-threads=1 "
            expected[f"app-tests-{part}"] = plain + command + " ".join(filters)
        for step, command in expected.items():
            with self.subTest(step=step):
                self.assertEqual(self.run_step(step), (0, [command]))

    def test_smoke_starts_the_app_twice_with_an_empty_home(self) -> None:
        fixture = "--check-startup --fixture fixtures/golden-state.json --state transcript-rich-dark"
        self.assertEqual(self.run_step("smoke"), (0, ["app home=0 --check-startup", f"app home=0 {fixture}"]))
        self.assertEqual(self.run_step("smoke", APP_RC="3"), (3, ["app home=0 --check-startup"]))
        self.assertEqual([p.name for p in self.tmp.glob("tmp.*")], [])

    def test_a_failed_command_and_an_unknown_step_fail(self) -> None:
        self.stub("bin/cargo", "exit 101")
        self.assertEqual(self.run_step("clippy")[0], 101)
        self.assertEqual(self.run_step("app-tests-2")[0], 101)
        for args in ([], ["app-tests-4"], ["tests"]):
            self.assertEqual(self.run_step(*args)[0], 2)

    def test_every_test_is_in_exactly_one_part(self) -> None:
        names = [f"{prefix}case" for prefix in FIRST + SECOND] + ["workspace::right_panel::case", "sidebar::case"]
        hits = dict.fromkeys(names, 0)
        for part, filters in FILTERS.items():
            out = subprocess.run([PART, str(part)], check=True, capture_output=True, text=True).stdout
            self.assertEqual(out.split(), filters)
            words = out.split()
            skipped = [words[i + 1] for i, word in enumerate(words) if word == "--skip"]
            chosen = words[: words.index("--skip")] if skipped else words
            for name in names:
                if (not chosen or any(f in name for f in chosen)) and not any(f in name for f in skipped):
                    hits[name] += 1
        self.assertEqual(set(hits.values()), {1})


if __name__ == "__main__":
    unittest.main()
