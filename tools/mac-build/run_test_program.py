#!/usr/bin/python3 -IB
"""Run one test program with a time limit and note any failure in a summary file.

`cargo test` starts every test program through this wrapper (see test.sh). It
passes output straight through. Settings come from the environment:
WINGS_TEST_TIMEOUT (seconds) and WINGS_TEST_SUMMARY (file to append to).
"""
import os
import re
import signal
import subprocess
import sys
import threading

STARTED = re.compile(rb"^test (\S+)(?: - should panic)? \.\.\. ", re.M)
FAILED = re.compile(rb"^    (\S.*)$", re.M)


def write_all(fd, data):
    """Write straight to the descriptor.

    When output goes to a file in a folder the sandbox denies, Python cannot
    inspect that file and leaves sys.stdout and sys.stderr as None.
    """
    while data:
        data = data[os.write(fd, data):]


def kill_group(proc):
    """Stop the program and anything it started; it leads its own process group."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass
    proc.wait()


def describe(program, output, status, limit):
    """Return the summary line for a failed run."""
    text = b"".join(output)
    if status is None:
        started = STARTED.findall(text)
        where = f" in {started[-1].decode(errors='replace')}" if started else ""
        return f"TIMED OUT after {limit} s: {program}{where} (its remaining tests did not run)"
    names = []
    # libtest ends with a plain list of names under the last "failures:" heading.
    if b"\nfailures:\n" in text:
        tail = text.rsplit(b"\nfailures:\n", 1)[1].split(b"\ntest result:", 1)[0]
        names = [n.decode(errors="replace") for n in FAILED.findall(tail)]
    if names:
        return f"FAILED: {program}: {', '.join(names)}"
    reason = f"signal {-status}" if status < 0 else f"exit code {status}"
    started = STARTED.findall(text)
    where = f", last test started: {started[-1].decode(errors='replace')}" if started else ""
    return f"FAILED: {program}: {reason}{where}"


def main():
    limit = int(os.environ["WINGS_TEST_TIMEOUT"])
    program = re.sub(r"-[0-9a-f]{16}$", "", os.path.basename(sys.argv[1]))
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    proc = subprocess.Popen(sys.argv[1:], stdout=subprocess.PIPE, start_new_session=True)
    output = []

    def copy():
        while True:
            data = os.read(proc.stdout.fileno(), 65536)
            if not data:
                return
            output.append(data)
            write_all(1, data)

    reader = threading.Thread(target=copy, daemon=True)
    reader.start()
    try:
        status = proc.wait(timeout=limit)
    except subprocess.TimeoutExpired:
        status = None
    finally:
        # Also ends helpers a finished program left behind.
        kill_group(proc)
    reader.join(timeout=5)
    if status == 0:
        return 0
    line = describe(program, output, status, limit)
    write_all(2, f"\n{line}\n".encode())
    with open(os.environ["WINGS_TEST_SUMMARY"], "a", encoding="utf-8") as summary:
        summary.write(line + "\n")
    return 124 if status is None else (status if status > 0 else 128 - status)


if __name__ == "__main__":
    sys.exit(main())
