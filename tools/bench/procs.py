"""Processor time and memory of a whole process tree, read from /proc."""

import os

TICK = os.sysconf("SC_CLK_TCK")
# Threads that only turn finished drawing commands into pixels. On the Mac the graphics chip does this.
RASTER = ("llvmpipe", "CompositorTileW", "VizCompositor", "Compositor", "SwiftShader", "lvp", "WSI ", "ThreadPoolSingl")


def _stat(path):
    with open(path) as f:
        raw = f.read()
    name = raw[raw.index("(") + 1 : raw.rindex(")")]
    rest = raw[raw.rindex(")") + 2 :].split()
    return name, int(rest[1]), (int(rest[11]) + int(rest[12])) / TICK, (int(rest[13]) + int(rest[14])) / TICK


def tree(root):
    kids = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            kids.setdefault(_stat(f"/proc/{pid}/stat")[1], []).append(int(pid))
        except (OSError, ValueError):
            pass
    out, todo = [], [root]
    while todo:
        pid = todo.pop()
        out.append(pid)
        todo += kids.get(pid, [])
    return out


def kind(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            args = f.read().decode(errors="replace").replace("\0", " ").split(" ")
    except OSError:
        return "gone"
    named = next((a[7:] for a in args if a.startswith("--type=")), None)
    return named or ("main" if args[0] else "gone")


class Tree:
    def __init__(self, root):
        self.root = root

    def cpu(self):
        """{'total', 'raster'} seconds so far. The raster part is drawing that a graphics chip would do."""
        total = raster = 0.0
        for pid in tree(self.root):
            try:
                _, _, own, _ = _stat(f"/proc/{pid}/stat")
                total += own
                if kind(pid) == "gpu-process":
                    raster += own
                    continue
                for tid in os.listdir(f"/proc/{pid}/task"):
                    name, _, used, _ = _stat(f"/proc/{pid}/task/{tid}/stat")
                    if name.startswith(RASTER):
                        raster += used
            except (OSError, ValueError):
                pass
        return {"total": total, "raster": raster}

    def threads(self):
        """Seconds per process kind and thread name, for finding out who works."""
        out = {}
        for pid in tree(self.root):
            try:
                for tid in os.listdir(f"/proc/{pid}/task"):
                    name, _, used, _ = _stat(f"/proc/{pid}/task/{tid}/stat")
                    key = f"{kind(pid)}/{name.rstrip('0123456789-')}"
                    out[key] = out.get(key, 0) + used
            except (OSError, ValueError):
                pass
        return out

    def memory(self):
        """Proportional memory in MB, so pages shared by helpers count once."""
        out = {}
        for pid in tree(self.root):
            try:
                with open(f"/proc/{pid}/smaps_rollup") as f:
                    pss = next(int(line.split()[1]) for line in f if line.startswith("Pss:"))
                out[kind(pid)] = out.get(kind(pid), 0) + pss / 1024
            except (OSError, StopIteration, ValueError):
                pass
        return out

    def wakeups(self):
        """Voluntary context switches: how often a sleeping thread was woken."""
        total = 0
        for pid in tree(self.root):
            try:
                for tid in os.listdir(f"/proc/{pid}/task"):
                    with open(f"/proc/{pid}/task/{tid}/status") as f:
                        total += next(int(line.split()[1]) for line in f if line.startswith("voluntary"))
            except (OSError, StopIteration, ValueError):
                pass
        return total
