"""A private virtual display: real pointer and key events in, pixels out.

Both apps are driven and watched in exactly the same way, from outside.
"""

import ctypes
import ctypes.util
import os
import struct
import subprocess
import time

import numpy as np

WIDTH, HEIGHT = 1536, 930
BLOCK = 16


def _lib(name):
    return ctypes.CDLL(ctypes.util.find_library(name) or f"lib{name}.so")


class Attributes(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_int), ("y", ctypes.c_int), ("width", ctypes.c_int), ("height", ctypes.c_int),
        ("border_width", ctypes.c_int), ("depth", ctypes.c_int), ("visual", ctypes.c_void_p), ("root", ctypes.c_ulong),
        ("klass", ctypes.c_int), ("bit_gravity", ctypes.c_int), ("win_gravity", ctypes.c_int),
        ("backing_store", ctypes.c_int), ("backing_planes", ctypes.c_ulong), ("backing_pixel", ctypes.c_ulong),
        ("save_under", ctypes.c_int), ("colormap", ctypes.c_ulong), ("map_installed", ctypes.c_int),
        ("map_state", ctypes.c_int), ("all_event_masks", ctypes.c_long), ("your_event_mask", ctypes.c_long),
        ("do_not_propagate_mask", ctypes.c_long), ("override_redirect", ctypes.c_int), ("screen", ctypes.c_void_p),
    ]


class Pixels:
    """What is on the screen now, whichever app draws it. `pixels` is a (height, width, 4) BGRX view."""

    def blocks(self, box):
        """The mean color of every 16-pixel block in `box`, which hides a blinking caret's exact shape."""
        x0, y0, x1, y1 = box
        x1, y1 = x0 + (x1 - x0) // BLOCK * BLOCK, y0 + (y1 - y0) // BLOCK * BLOCK
        part = self.pixels[y0:y1:2, x0:x1:2, 1].astype(np.uint16)
        h, w = part.shape
        half = BLOCK // 2
        return (part.reshape(h // half, half, w // half, half).sum((1, 3)) // 8).astype(np.uint8)

    def watch(self, box, seconds, quiet=None, period=0.004):
        """Samples `box`. Returns [(time, blocks)] with one entry per visible change."""
        t0 = time.perf_counter()
        last = self.blocks(box)
        out = [(0.0, last)]
        while (now := time.perf_counter() - t0) < seconds:
            cur = self.blocks(box)
            if not np.array_equal(cur, last):
                out.append((now, cur))
                last = cur
            elif quiet and len(out) > 1 and now - out[-1][0] > quiet:
                break
            time.sleep(period)
        return out

    def png(self, path):
        from PIL import Image

        Image.fromarray(np.array(self.pixels[:, :WIDTH, 2::-1])).save(path)


class Screen(Pixels):
    """One Xvfb with its frame buffer mapped into this process, driven by real X11 input events."""

    def __init__(self, folder):
        os.makedirs(folder, exist_ok=True)
        read, write = os.pipe()
        self.proc = subprocess.Popen(
            ["Xvfb", "-displayfd", str(write), "-screen", "0", f"{WIDTH}x{HEIGHT}x24", "-fbdir", folder, "-nolisten", "tcp", "-noreset"],
            pass_fds=[write], stderr=subprocess.DEVNULL,
        )
        os.close(write)
        self.name = ":" + os.read(read, 16).decode().strip()
        os.close(read)
        path = os.path.join(folder, "Xvfb_screen0")
        with open(path, "rb") as f:
            head = struct.unpack(">25I", f.read(100))
        offset, line, colors = head[0], head[12], head[19]
        self.pixels = np.memmap(path, np.uint8, "r", offset + colors * 12, (HEIGHT, line // 4, 4))
        self.x, self.xtst = _lib("X11"), _lib("Xtst")
        self.x.XOpenDisplay.restype = ctypes.c_void_p
        self.x.XDefaultRootWindow.restype = ctypes.c_ulong
        self.x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self.x.XKeysymToKeycode.restype = ctypes.c_ubyte
        self.d = ctypes.c_void_p(self.x.XOpenDisplay(self.name.encode()))
        self.root = self.x.XDefaultRootWindow(self.d)
        self._handler = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(lambda *_: 0)
        self.x.XSetErrorHandler(self._handler)

    def close(self):
        self.x.XCloseDisplay(self.d)
        self.proc.terminate()
        self.proc.wait()

    def window(self):
        """The largest mapped window, or None."""
        root, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
        kids = ctypes.POINTER(ctypes.c_ulong)()
        self.x.XQueryTree(self.d, ctypes.c_ulong(self.root), ctypes.byref(root), ctypes.byref(parent), ctypes.byref(kids), ctypes.byref(count))
        best = None
        for i in range(count.value):
            attr = Attributes()
            if self.x.XGetWindowAttributes(self.d, ctypes.c_ulong(kids[i]), ctypes.byref(attr)) and attr.map_state == 2:
                area = attr.width * attr.height
                if area > 200_000 and (best is None or area > best[0]):
                    best = (area, kids[i], attr.width, attr.height)
        return best

    def fit(self, window):
        """No window manager runs, so placing and focusing the window is ours to do."""
        w = ctypes.c_ulong(window)
        self.x.XMoveResizeWindow(self.d, w, 0, 0, WIDTH, HEIGHT)
        self.x.XSetInputFocus(self.d, w, 2, ctypes.c_ulong(0))
        self.x.XSync(self.d, 0)

    def hide(self, window):
        """What a window manager does to minimize: unmap, then mark as hidden."""
        w, atom = ctypes.c_ulong(window), lambda n: ctypes.c_ulong(self.x.XInternAtom(self.d, n, 0))
        self.x.XUnmapWindow(self.d, w)
        for prop, kind, value in ((b"_NET_WM_STATE", 4, atom(b"_NET_WM_STATE_HIDDEN").value), (b"WM_STATE", None, 3)):
            data = (ctypes.c_ulong * 2)(value, 0)
            self.x.XChangeProperty(self.d, w, atom(prop), ctypes.c_ulong(kind) if kind else atom(prop), 32, 0, data, 1 if kind else 2)
        self.x.XSync(self.d, 0)

    def move(self, x, y):
        self.xtst.XTestFakeMotionEvent(self.d, -1, int(x), int(y), ctypes.c_ulong(0))
        self.x.XFlush(self.d)

    def button(self, number=1):
        self.xtst.XTestFakeButtonEvent(self.d, number, 1, ctypes.c_ulong(0))
        self.xtst.XTestFakeButtonEvent(self.d, number, 0, ctypes.c_ulong(0))
        self.x.XFlush(self.d)

    def click(self, x, y):
        self.move(x, y)
        time.sleep(0.03)
        self.button()

    def key(self, sym, *mods):
        codes = [self.x.XKeysymToKeycode(self.d, ctypes.c_ulong(s)) for s in (*mods, sym)]
        for code in codes:
            self.xtst.XTestFakeKeyEvent(self.d, code, 1, ctypes.c_ulong(0))
        for code in reversed(codes):
            self.xtst.XTestFakeKeyEvent(self.d, code, 0, ctypes.c_ulong(0))
        self.x.XFlush(self.d)

    def type(self, text):
        for ch in text:
            self.key(ord(ch))

    def press(self, name):
        """`name` as in `enter`, `escape` or `secondary-,`."""
        *mods, key = name.split("-") if len(name) > 1 else [name]
        named = {"enter": 0xFF0D, "escape": 0xFF1B, "end": 0xFF57, "backspace": 0xFF08}
        self.key(named.get(key) or ord(key), *([0xFFE3] if mods else []))

    def wheel(self, x, y, down):
        """One wheel notch."""
        self.move(x, y)
        self.button(5 if down else 4)


class DriverScreen(Pixels):
    """The Wings bench driver: commands on its stdin, frames in a file."""

    def __init__(self, path, visible):
        self.proc = None
        with open(path, "wb") as f:
            f.truncate(WIDTH * HEIGHT * 4)
        self.path = path if visible else None
        self.pixels = np.memmap(path, np.uint8, "r", 0, (HEIGHT, WIDTH, 4))

    def send(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def window(self):
        """Wings has a window once it drew something."""
        seen = self.pixels[::50, ::50].any() if self.path else self.frames()
        return (0, 0) if seen else None

    def fit(self, _window):
        pass

    def close(self):
        pass

    def frames(self):
        self.send("frames")
        return int(self.proc.stdout.readline())

    def hide(self, _window):
        self.send("hide")

    def move(self, x, y):
        self.send(f"move {x} {y}")

    def click(self, x, y):
        self.send(f"click {x} {y}")

    def type(self, text):
        self.send(f"type {text}")

    def press(self, name):
        self.send(f"key {name.replace('secondary', 'ctrl')}")

    def wheel(self, x, y, down):
        self.send(f"wheel {x} {y} {-120 if down else 120}")


def settled(frames, spare=6, step=4):
    """(first change, last real change) in ms. Up to `spare` blocks may still move, such as a caret or a spinner."""
    if len(frames) < 2:
        return None, None
    start, final = frames[0][1].astype(int), frames[-1][1].astype(int)
    differs = lambda a, b: int((abs(a.astype(int) - b) > step).sum())
    first = next((t for t, f in frames[1:] if differs(f, start) > spare), None)
    done = frames[-1][0]
    for i in range(len(frames) - 1, 0, -1):
        if differs(frames[i - 1][1], final) > spare:
            done = frames[i][0]
            break
    else:
        done = None
    return (None if first is None else first * 1000), (None if done is None else done * 1000)
