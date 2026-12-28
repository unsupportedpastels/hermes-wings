"""Checks shared by live collection and the offline benchmark table."""

import math
import re

SETTLE_MS = 2000
TURN_SLOTS = {"typing": 1, "stream": 2, "subagents": 2}
OPEN_CHATS = {"idle_visible": "first", "idle_hidden": "first", "scroll": "long"}


def check_open(receipt, scenario):
    """Gateway attachment and workload generation evidence only; it cannot attest to client-side visibility."""
    fields = {"method", "primary_owner", "fixture_chat", "owner_connected", "subscription_current", "generation_current"}
    if (not isinstance(receipt, dict) or set(receipt) != fields
            or receipt["method"] not in ("session.resume", "session.activate")):
        raise ValueError(f"{scenario}: missing or ambiguous accepted open")
    if receipt["primary_owner"] is not True or receipt["fixture_chat"] != OPEN_CHATS[scenario]:
        raise ValueError(f"{scenario}: wrong or unverified fixture target or owner on open")
    if receipt["owner_connected"] is not True:
        raise ValueError(f"{scenario}: open connection lost or unverified")
    if receipt["subscription_current"] is not True:
        raise ValueError(f"{scenario}: open subscription lost or unverified")
    if receipt["generation_current"] is not True:
        raise ValueError(f"{scenario}: open workload generation lost or unverified")


def wire_totals(traffic):
    return {
        "requests": traffic["http_requests"], "calls": traffic["ws_calls"], "down": traffic["down"],
        "up": traffic["up"], "body": traffic["http_body"] + traffic["ws_plain_out"], "n304": traffic["http_304"],
    }


def sync_error(traffic):
    if traffic.get("http_pending") != 0:
        return "HTTP sync still pending"
    if traffic.get("rpc_errors") != 0:
        return "failed RPC or missing RPC results"
    statuses = traffic.get("logged_statuses")
    if not isinstance(statuses, dict) or any(type(n) is not int or n <= 0 for n in statuses.values()):
        return "missing or invalid HTTP statuses"
    if sum(statuses.values()) != traffic.get("http_requests") or statuses.get("304", 0) != traffic.get("http_304"):
        return "incomplete HTTP statuses"
    # Include the cost of legacy probes. Only a matching successful fallback clears a miss.
    missed = statuses.get("404", 0) + statuses.get("405", 0)
    if (traffic.get("http_aborted") != 0 or traffic.get("http_recovered") != missed or
            any(not re.fullmatch(r"2[0-9]{2}|304|404|405", key) for key in statuses)):
        return f"failed HTTP sync: {statuses}"
    return None


def turn_error(traffic, script, scenario=None):
    """Check a cumulative snapshot. Raw transport controls have no scenario;
    live workloads and scored rows must also prove their fixture target.
    """
    receipt = traffic.get("turn") or {}
    if (not isinstance(script, str) or not re.fullmatch(r"bench (stream|subagents) [1-9][0-9]* [1-9][0-9]*", script)
            or receipt.get("script") != script):
        return f"missing or wrong prompt.submit workload (expected {script!r})"
    _, kind, a, b = script.split()
    expected = {"prompt.submit": 1, "reply prompt.submit": 1, "message.start": 1, "message.complete": 1}
    if kind == "stream":
        expected.update({"message.delta": int(a) * int(b), "session.usage": int(a)})
    else:
        expected.update({"tool.start": 1, "tool.complete": 1, "subagent.spawn_requested": int(a),
                         "subagent.start": int(a), "subagent.complete": int(a)})
    for name, count in expected.items():
        frames = traffic.get("ws_in" if name == "prompt.submit" else "ws_out", {})
        seen = frames.get(name, {}).get("n", 0)
        if type(seen) is not int or seen != count:
            return f"{name}: expected {count}, saw {seen}"
    tail = receipt.get("tail_frames", 0)
    if type(tail) is not int or tail <= 0 or traffic["ws_out"].get("sessions.changed", {}).get("n", 0) <= tail:
        return "missing initial or tail sessions.changed"
    for proof in ("submit_ack", "owner_tail", "owner_connected", "owner_ordered"):
        if receipt.get(proof) is not True:
            return f"missing prompt.submit {proof}"
    tail_ms, now_ms = receipt.get("tail_ms"), traffic.get("ms")
    if type(tail_ms) is not int or type(now_ms) is not int or tail_ms <= 0 or now_ms - tail_ms < SETTLE_MS:
        return "turn did not settle after owner tail"
    if scenario is not None:
        slot = receipt.get("fixture_slot")
        if type(slot) is not int or slot != TURN_SLOTS.get(scenario):
            return "missing or wrong fixture target"
    return sync_error(traffic)


def turn_row_error(row, scenario):
    """A table must score the cumulative receipt, not a cheaper subinterval."""
    traffic, script = row.get("traffic", {}), row.get("script")
    if error := turn_error(traffic, script, scenario):
        return error
    if (scenario == "subagents") != script.startswith("bench subagents "):
        return "wrong workload for scenario"
    for key, expected in wire_totals(traffic).items():
        if type(row.get(key)) is not int or row[key] < 0 or row[key] != expected:
            return f"{key} does not match cumulative traffic"
    fixed = row.get("fixed", {})
    for interval in (row, fixed):
        for field in ("seconds", "cpu_app"):
            value = interval.get(field)
            if type(value) not in (int, float) or not math.isfinite(value):
                return f"missing or invalid {field}"
    if not 0 < fixed["seconds"] < row["seconds"]:
        return "invalid fixed interval"
    return None
