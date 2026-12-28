#!/usr/bin/env python3
"""Moves native views to `wings_ui::scale` and `wings_ui::faces` (gate rule R13).

    python3 tools/convert_px.py --root . [--reviewed REV] [--dry-run] [PATH ...]
    cargo fmt --all

- `gpui::px` becomes `scale::px`, and a measured `f32::from(pixels)` becomes `design(pixels)`.
- `FONT_BODY` and `FONT_DISPLAY` become `faces::body()` and `faces::display()`.
- Text sizes and line heights in a conversation become `chat_px` where that is known.

Two choices cannot be read off a line: `px` or `chat_px`, and `FONT_MONO` or `faces::signal()`.
They are copied from the same place in `REV`, a commit (or several) where a person already made
them, or from a size constant that `REV` always treats one way. Whatever stays undecided is left as
it is and printed with the reason. Running it again changes nothing. `design` takes only `Pixels`,
so a wrong guess there does not compile.
"""

from __future__ import annotations

import argparse
import collections
import re
import subprocess
import sys
from pathlib import Path

from check_gates import RAW_PIXEL_FILES, UI_CRATES, _find_matching_close, scan_rust

SCALE_NAMES = ("chat_px", "design", "device_scale", "px")
FACES = {"FONT_BODY": "body", "FONT_DISPLAY": "display"}
# Text in these places follows the chat text size, unless it is a control or a caption.
CONVERSATION = re.compile(r"crates/(wings-(transcript|composer)/src/|wings-app/src/group_chat_room)")
CONTROL_FN = re.compile(r"tooltip|button|badge|chip|timestamp|reaction|keycap|menu|pill")
TEXT_CALL = re.compile(r"\.\s*(text_size|line_height)\s*\(\s*((?:gpui\s*::\s*)?px|chat_px)\s*\(")
FONT_CALL = re.compile(r"\.\s*font_family\s*\(")
FROM_CALL = re.compile(r"\bf32\s*::\s*from\b\s*(\()?|(?<![\w.:])design\s*(\()")
FACE_NAME = re.compile(r"\b(?:\w+\s*::\s*)*(FONT_BODY|FONT_DISPLAY)\b")
NUMBER_TYPE = r"(?:u8|u16|i8|i16|bool)"
PIXEL_TYPE = r"(?:gpui\s*::\s*)?(?:Pixels|(?:Bounds|Point|Size|Edges|Corners)\s*<\s*(?:gpui\s*::\s*)?Pixels\s*>)"
# Parts that only pixel-valued GPUI types have.
MEASURED = re.compile(
    r"\b(viewport_size|mouse_position|max_offset|layout_bounds|x_for_index|sanitize_\w*px)\s*\("
    r"|\.\s*(size|origin|position|bounds|bubble_bounds)\b\s*(\(\s*\))?\s*\.\s*(width|height|x|y)\b"
    r"|\.\s*(ascent|descent|line_height|font_size|blur_radius|spread_radius)\b"
    r"|\.\s*(top|bottom|left|right|width)\s*\(\s*\)"
    r"|\.\s*offset\s*\(\s*\)\s*\.\s*[xy]\b"
)
WEB_PAGE = re.compile(r"\buse\s+wings_webview\b")
ODD = [
    (re.compile(r"\bwindow_bounds\s*:(?!:)|\bwindow\s*\.\s*resize\s*\("), "size of a system window; decide if it grows with its content"),
    (re.compile(r"\bscale_factor\s*\(\s*\)"), "device scale; `device_scale(window)` if it multiplies a plain `f32`"),
    (re.compile(r"\bPixels\s*::\s*from\b|\brems\s*\("), "size made without `px`; it ignores the interface size"),
    (
        re.compile(
            r"\.\s*(?:[hwpm]|min_[wh]|max_[wh]|[pm][xytblr]|gap(?:_[xy])?|size|text|rounded|top|left|right|bottom)"
            r"_(?:0p5|[1-9]\d*(?:p5)?|xs|sm|base|md|lg|\d?xl)\s*\(\s*\)"
        ),
        "GPUI size helper; it ignores the interface size, write the size with `px`",
    ),
]


def squeeze(code: str) -> tuple[str, list[int]]:
    """`code` without spaces and trailing commas, and the place of each character left."""
    out, at = [], []
    for i, ch in enumerate(code):
        if ch.isspace():
            continue
        if ch in ")]}" and out and out[-1] == ",":
            out.pop()
            at.pop()
        out.append(ch)
        at.append(i)
    return "".join(out), at


def neutral(text: str) -> str:
    """Squeezed code with converted and unconverted spellings made equal."""
    text = re.sub(r"\b(?:gpui::|wings_ui::scale::)?(?:chat_)?px\(", "px(", text)
    text = re.sub(r"(?<![\w.:])design\b|\bf32::from\b", "F", text)
    text = re.sub(r"(?:\w+::)*faces::signal\(\)|\b(?:\w+::)*FONT_MONO\b", "MONO", text)
    text = re.sub(r"(?:\w+::)*faces::(body|display)\(\)|\b(?:\w+::)*FONT_(BODY|DISPLAY)\b", "FACE", text)
    return text


class Source:
    def __init__(self, rel: str, raw: str) -> None:
        self.rel, self.raw = rel, raw
        self.scan = scan_rust(raw, whole_file_is_test="/tests/" in rel or rel.endswith("tests.rs"))
        self.code = self.scan.code_only
        self.edits: dict[tuple[int, int], str] = {}
        self.uses = [
            (m.start(), self.code.index(";", m.start()) + 1)
            for m in re.finditer(r"(?m)(?:^|(?<=[\s{};]))(?:pub(?:\([^)]*\))?\s+)?use\s+[\w:{]", self.code)
        ]
        self.squeezed, self.places = squeeze(self.code)

    def live(self, at: int) -> bool:
        """Whether `at` is code the app runs, and not an import."""
        return not self.scan.is_test[at] and not any(a <= at < b for a, b in self.uses)

    def line(self, at: int) -> int:
        return self.scan.offset_to_line(at)

    def text(self, at: int) -> str:
        return self.scan.lines[self.line(at) - 1].strip()

    def close(self, open_at: int) -> int:
        """Place of the bracket that closes the one at `open_at`."""
        end = _find_matching_close(self.code, open_at)
        return end - 1 if end is not None and end > 0 else len(self.code) - 1

    def around(self, start: int, end: int) -> tuple[str, str]:
        """What stands before and after a call, as neutral text."""
        lo = bisect(self.places, start)
        hi = bisect(self.places, end)
        return neutral(self.squeezed[max(0, lo - 400) : lo])[-160:], neutral(self.squeezed[hi : hi + 400])[:160]

    def function(self, at: int) -> tuple[str, str]:
        """Name of the function around `at`, and its text up to there."""
        best = None
        for m in re.finditer(r"\bfn\s+(\w+)", self.code[:at]):
            best = m
        return (best[1], self.code[best.start() : at]) if best else ("", self.code[:at])

    def result(self) -> str:
        out, at = [], 0
        for (start, end), new in sorted(self.edits.items()):
            out += [self.raw[at:start], new]
            at = end
        return "".join(out) + self.raw[at:]


def bisect(places: list[int], at: int) -> int:
    lo, hi = 0, len(places)
    while lo < hi:
        mid = (lo + hi) // 2
        lo, hi = (mid + 1, hi) if places[mid] < at else (lo, mid)
    return lo


def text_sites(src: Source):
    """`(kind, start, end, name span, argument, follows chat size)` for each text size."""
    for m in TEXT_CALL.finditer(src.code):
        if src.live(m.start()):
            end = src.close(m.end() - 1)
            arg = squeeze(src.code[m.end() : end])[0]
            yield m[1], m.start(), end, m.span(2), arg, m[2] == "chat_px"


def mono_sites(src: Source):
    for m in FONT_CALL.finditer(src.code):
        if not src.live(m.start()):
            continue
        end = src.close(m.end() - 1)
        arg = squeeze(src.code[m.end() : end])[0]
        if re.fullmatch(r"(?:\w+::)*FONT_MONO", arg) or re.fullmatch(r"(?:\w+::)*faces::signal\(\)", arg):
            yield "font", m.start(), end, (m.end(), end), "MONO", "signal" in arg


class Reviewed:
    """Choices made by a person in earlier commits."""

    def __init__(self, root: Path, revs: list[str]) -> None:
        self.sites = collections.defaultdict(list)
        self.constants = collections.defaultdict(collections.Counter)
        self.lines = collections.defaultdict(set)
        for rev in revs:
            tree = f"{rev}^{{commit}}"
            names = self._git(root, "ls-tree", "-r", "--name-only", tree, "crates/").splitlines()
            for rel in filter(in_scope, names):
                self._read(Source(rel, self._git(root, "show", f"{rev}:{rel}")))

    @staticmethod
    def _git(root: Path, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(root), *args], check=True, capture_output=True, encoding="utf-8"
        ).stdout

    def _read(self, src: Source) -> None:
        for line in src.code.splitlines():
            self.lines[src.rel, neutral(squeeze(line)[0])].add(spelling(line))
        for sites in (text_sites(src), mono_sites(src)):
            for kind, start, end, _, arg, chosen in sites:
                self.sites[src.rel, kind, arg].append((*src.around(start, end), chosen))
                if re.search(r"[A-Z]{3}", arg) and arg != "MONO":
                    self.constants[src.rel.split("/")[1], kind, last_name(arg)][chosen] += 1

    def choice(self, src: Source, kind: str, start: int, end: int, arg: str) -> bool | None:
        """The choice made at this place, or for this constant everywhere."""
        known = self.sites.get((src.rel, kind, arg), [])
        if known:
            before, after = src.around(start, end)
            scored = collections.defaultdict(int)
            for b, a, chosen in known:
                score = shared(before[::-1], b[::-1]) + shared(after, a)
                scored[chosen] = max(scored[chosen], score)
            best = sorted(scored.items(), key=lambda kv: -kv[1])
            if best[0][1] >= 24 and (len(best) == 1 or best[0][1] > best[1][1]):
                return best[0][0]
        if kind == "font" or not re.search(r"[A-Z]{3}", arg):
            return None
        if src.rel.startswith("crates/wings-transcript/") and last_name(arg).startswith("CONVERSATION_"):
            return True  # Hermes Desktop's `--conversation-*` sizes follow the setting by definition
        seen = self.constants.get((src.rel.split("/")[1], kind, last_name(arg)))
        return next(iter(seen)) if seen and len(seen) == 1 and sum(seen.values()) >= 3 else None

    def has_line(self, src: Source, at: int) -> bool:
        line = src.code.splitlines()[src.line(at) - 1]
        return (src.rel, neutral(squeeze(line)[0])) in self.lines

    def read(self, src: Source, at: int) -> bool | None:
        """Whether this same line reads its sizes with `design` in the reviewed file."""
        line = src.code.splitlines()[src.line(at) - 1]
        seen = self.lines.get((src.rel, neutral(squeeze(line)[0])), set())
        return next(iter(seen)) if len(seen) == 1 else None


def spelling(line: str) -> bool | None:
    """How a line turns pixels into numbers: `design`, `f32::from`, or both or neither."""
    new, old = re.search(r"(?<![\w.:])design\b", line), re.search(r"\bf32\s*::\s*from\b", line)
    return bool(new) if bool(new) != bool(old) else None


def last_name(arg: str) -> str:
    return re.sub(r"\b(?:\w+::)+", "", arg)


def shared(a: str, b: str) -> int:
    n = 0
    for x, y in zip(a, b):
        if x != y:
            break
        n += 1
    return n


def in_scope(rel: str) -> bool:
    parts = rel.split("/")
    crates = UI_CRATES | {"wings-app"}
    return (
        rel.endswith(".rs")
        and len(parts) > 3
        and parts[1] in crates
        and parts[2] == "src"
        and rel not in RAW_PIXEL_FILES
        and not rel.endswith("generated.rs")
    )


def measured(src: Source, at: int, arg: str) -> bool | None:
    """Whether `f32::from(arg)` reads a pixel size (`True`), a number (`False`) or neither for sure."""
    if MEASURED.search(arg):
        return True
    if re.search(rf"\b{NUMBER_TYPE}\s*::|\bas\s+{NUMBER_TYPE}\b|\.\s*[rgb]\s*$", arg):
        return False
    root = re.match(r"[\s&*(]*(?:self\s*\.\s*)?([a-z_]\w*)", arg)
    if not root:
        return None
    name, (_, body) = root[1], src.function(at)
    if re.search(rf"\bDefinite\s*\(\s*{name}\s*\)", body):
        return True
    if re.search(rf"\b{name}\s*\(", arg):
        returns = re.search(rf"\bfn\s+{name}\b[^{{;]*->\s*(?:Option\s*<\s*)?([^{{;]*)", src.code)
        kind = returns[1] if returns else ""
    else:
        # The nearest declaration wins: a local, a parameter, then a field of this file.
        typed = rf"\b{name}\s*:\s*&?\s*(?:Option\s*<\s*)?({PIXEL_TYPE}|{NUMBER_TYPE})"
        found = re.findall(typed, body) or (re.findall(typed, src.code) if "." in arg else [])
        kind = found[-1] if found else ""
        if not kind:
            value = re.findall(rf"\blet\s+(?:mut\s+)?{name}\s*=\s*([^;]*);", body)
            if value and (MEASURED.search(value[-1]) or re.match(r"\s*(?:gpui\s*::\s*)?px\s*\(", value[-1])):
                return True
            if value and re.search(r"\.\s*(size|bounds|origin)\b(\s*\(\s*\))?\s*$|viewport_size", value[-1]):
                return True
            if value and re.search(rf"\bas\s+{NUMBER_TYPE}\b", value[-1]):
                return False
    if re.match(PIXEL_TYPE, kind.strip()):
        return True
    return False if re.match(rf"{NUMBER_TYPE}\b", kind.strip()) else None


class Converter:
    def __init__(self, reviewed: Reviewed) -> None:
        self.reviewed = reviewed
        self.notes: list[tuple[str, str, int, str]] = []
        self.counts = collections.Counter()

    def note(self, src: Source, at: int, reason: str) -> None:
        self.notes.append((reason, src.rel, src.line(at), src.text(at)))

    def convert(self, src: Source, children: list[str]) -> tuple[str, list[str]]:
        imports = " ".join(src.code[a:b] for a, b in src.uses if not src.scan.is_test[a])
        if any("gpui::px" in parse_use(t) for t in re.findall(r"\buse\s+([^;]*);", imports)):
            calls = re.finditer(r"(?<![\w.:])px\s*\(", src.code)
            self.counts["px"] += sum(src.live(m.start()) for m in calls)
        self._sizes(src)
        self._reads(src)
        self._fonts(src)
        self._odd(src)

        def borrowed(name: str) -> bool:
            return any(re.search(rf"\bsuper::(?:\{{[^;]*)?\b{name}\b", text) for text in children)

        return fix_imports(src.rel, src.result(), bool(src.edits), borrowed)

    def _sizes(self, src: Source) -> None:
        for m in re.finditer(r"\bgpui\s*::\s*px\b", src.code):
            if src.live(m.start()):
                src.edits[m.span()] = "px"
                self.counts["px"] += 1
        if not CONVERSATION.match(src.rel):
            return
        size_end, size_known = -1, True
        for kind, start, end, name, arg, chosen in text_sites(src):
            choice = True if chosen else self.reviewed.choice(src, kind, start, end, arg)
            if kind == "text_size":
                size_end, size_known = end, choice is not None
            elif not size_known and not src.code[size_end + 1 : start].strip(") \n"):
                choice = None  # a line height is settled together with its text size
            if chosen:
                continue
            if choice:
                src.edits[name] = "chat_px"
                self.counts["chat_px"] += 1
            elif choice is None and not CONTROL_FN.search(src.function(start)[0]):
                self.note(src, name[0], "`px` or `chat_px`? Message, code and tool text follow the chat text size")

    def _reads(self, src: Source) -> None:
        web = WEB_PAGE.search(src.code)
        for m in FROM_CALL.finditer(src.code):
            if not src.live(m.start()) or m[2]:
                continue
            name = (m.start(), m.start() + re.match(r"f32\s*::\s*from", m[0]).end())
            settled = self.reviewed.read(src, m.start())
            if settled is not None:
                if settled:
                    self._design(src, name)
                continue
            if not m[1]:
                self._passed(src, name)
                continue
            end = src.close(m.end() - 1)
            kind = measured(src, m.start(), src.code[m.end() : end])
            if kind is None and re.match(r"\)\s*/\s*(?:255|256|100)\.0", src.code[end : end + 12]):
                kind = False  # a byte or a percentage
            line = src.code.splitlines()[src.line(m.start()) - 1]
            if kind is None:
                self.note(src, m.start(), "is this a measured size? Then `design(..)`")
            elif kind and re.search(r"\*\s*(?:sf\w*|scale\w*)\b", line):
                self.note(src, m.start(), "size times a scale; `device_scale(window)` or `design`, not both plain")
            elif kind and web:
                self.note(src, m.start(), "this file talks to a web page or system layer; `design` only if the value stays in native views")
            elif kind:
                self._design(src, name)

    def _passed(self, src: Source, name: tuple[int, int]) -> None:
        """`f32::from` handed to `map` and the like."""
        start = max(src.code.rfind(";", 0, name[0]), src.code.rfind("{", 0, name[0]))
        if MEASURED.search(src.code[start : name[0]]) or re.search(r"\b(size|bounds|origin)\b", src.code[start : name[0]]):
            self._design(src, name)
        else:
            self.note(src, name[0], "is this a measured size? Then `design`, else `<f32 as From<u16>>::from`")

    def _design(self, src: Source, name: tuple[int, int]) -> None:
        src.edits[name] = "design"
        self.counts["design"] += 1

    def _fonts(self, src: Source) -> None:
        home = "crate" if src.rel.startswith("crates/wings-ui/") else "wings_ui"
        if src.rel.endswith(("wings-ui/src/faces.rs", "wings-ui/src/theme.rs")):
            return
        calls = [(m.end(), src.close(m.end() - 1)) for m in FONT_CALL.finditer(src.code)]
        for m in FACE_NAME.finditer(src.code):
            if not src.live(m.start()):
                continue
            if any(a <= m.start() < b for a, b in calls):
                src.edits[m.span()] = f"{home}::faces::{FACES[m[1]]}()"
                self.counts["faces"] += 1
            elif not self.reviewed.has_line(src, m.start()):
                self.note(src, m.start(), "fixed font outside `.font_family(..)`; use `faces` unless it is a default")
        for kind, start, end, name, arg, chosen in mono_sites(src):
            if chosen:
                continue
            choice = self.reviewed.choice(src, kind, start, end, arg)
            if choice:
                src.edits[name] = f"{home}::faces::signal()"
                self.counts["faces"] += 1
            elif choice is None:
                self.note(src, name[0], "`FONT_MONO` for code, paths and ids; `faces::signal()` for words")

    def _odd(self, src: Source) -> None:
        for pattern, reason in ODD:
            for m in pattern.finditer(src.code):
                if src.live(m.start()) and not self.reviewed.has_line(src, m.start()):
                    self.note(src, m.start(), reason)
        for m in re.finditer(r"(?<!')\b(?:const|static)\s+[A-Z]\w*\s*:[^=;]*=[^;]*?\b(?:px|chat_px)\s*\(", src.code):
            if src.live(m.start()):
                self.note(src, m.start(), "a constant cannot scale and will not compile; keep the `f32` and call `px` where used")
        for m in re.finditer(r"\blet\s+(?:mut\s+)?(px|design)\b|\bfn\s+\w+[^{;]*[(,]\s*(px|design)\s*:", src.code):
            if src.live(m.start()):
                self.note(src, m.start(), "a local hides `px` or `design`; rename it")


# --- imports -------------------------------------------------------------------------------------


def parse_use(tree: str) -> list[str]:
    """`a::{b, c::{d as e}}` as `[a::b, a::c::d as e]`."""
    tree = " ".join(tree.split())
    at = tree.find("{")
    if at < 0:
        return [tree] if tree else []
    head, inner = tree[:at], tree[at + 1 : tree.rindex("}")]
    out, depth, start = [], 0, 0
    for i, ch in enumerate(inner + ","):
        depth += (ch == "{") - (ch == "}")
        if ch == "," and depth == 0:
            out += [head + leaf for leaf in parse_use(inner[start:i].strip())]
            start = i + 1
    return out


def render_use(leaves: list[str]) -> str:
    """The shortest single tree for paths that share their first name."""
    if len(leaves) == 1:
        return leaves[0].removesuffix("::self")
    heads: dict[str, list[str]] = {}
    for leaf in leaves:
        head, _, rest = leaf.partition("::")
        heads.setdefault(head if rest else leaf, []).append(rest)
    parts = []
    for head, rests in heads.items():
        plain = [r for r in rests if r]
        if len(plain) < len(rests):
            parts.append(head)
        if plain:
            parts.append(f"{head}::{render_use(plain)}")
    return parts[0] if len(parts) == 1 else "{" + ", ".join(parts) + "}"


def bound(leaf: str) -> str:
    return leaf.split(" as ")[-1].split("::")[-1].strip()


def used(src: Source, name: str, test: bool) -> bool:
    for m in re.finditer(rf"(?<![\w.:]){name}\b(?!\s*:[^:])", src.code):
        if bool(src.scan.is_test[m.start()]) == test and not any(a <= m.start() < b for a, b in src.uses):
            return True
    return False


def called(src: Source, name: str) -> bool:
    """Whether app code calls `name`, or hands it to another function."""
    return any(src.live(m.start()) for m in re.finditer(rf"(?<![\w.:|]){name}\s*\(|\(\s*{name}\s*\)", src.code))


def fix_imports(rel: str, raw: str, changed: bool, borrowed=lambda name: False) -> tuple[str, list[str]]:
    """Imports what the file uses now and drops what it does not, with the names dropped.

    `borrowed` tells whether another file takes a name from this one with `use super::name`.
    """
    src = Source(rel, raw)
    raw_px = False
    groups = []
    for start, end in src.uses:
        if src.scan.is_test[start]:
            continue
        m = re.match(r"(pub(?:\([^)]*\))?\s+)?use\s+", src.code[start:end])
        leaves = parse_use(src.code[start + m.end() : end - 1])
        raw_px |= "gpui::px" in leaves
        groups.append((start, end, m[0], bool(m[1]), leaves))
    home = "crate" if rel.startswith("crates/wings-ui/") else "wings_ui"
    scale = f"{home}::scale::"
    named = [leaf for *_, leaves in groups for leaf in leaves if leaf != "gpui::px"]
    have = {bound(leaf) for leaf in named}
    lost = []
    for start, end, head, public, leaves in groups:
        keep = []
        for leaf in leaves:
            name = bound(leaf)
            tracked = leaf.split(" as ")[0].endswith(("::FONT_BODY", "::FONT_DISPLAY", "::FONT_MONO"))
            tracked |= leaf in {scale + n for n in SCALE_NAMES}
            gone = leaf == "gpui::px" or (
                not public and tracked and not used(src, name, test=False) and not borrowed(name)
            )
            if gone:
                lost.append(leaf)
            else:
                keep.append(leaf)
        if len(keep) != len(leaves):
            stop = end + 1 if not keep and src.raw[end : end + 1] == "\n" else end
            src.edits[start, stop] = f"{head}{render_use(keep)};" if keep else ""
    settle = changed or raw_px or "*" not in have
    need = [n for n in SCALE_NAMES if settle and n not in have and called(src, n) and not defines(src, n)]
    if not need and not lost:
        return raw, []
    if need:
        at = min((s for s, *_ in groups), default=0)
        src.edits[at, at] = f"use {scale}{render_use(need)};\n"
    if "px" in need or any(leaf == scale + "px" for leaf in named if leaf not in lost):
        lost = [leaf for leaf in lost if leaf != "gpui::px"]
    restore_in_tests(src, lost)
    return src.result(), lost


def restore_in_tests(src: Source, lost: list[str]) -> None:
    """Gives test code the names it saw through `use super::*`."""
    globs = (m for m in re.finditer(r"\buse\s+super\s*::\s*\*\s*;", src.code) if src.scan.is_test[m.start()])
    glob = next(globs, None)
    if not glob:
        return
    inner = src.code[glob.start() :]
    missing = [
        leaf
        for leaf in lost
        if used(src, bound(leaf), test=True) and not re.search(rf"\buse\b[^;]*\b{bound(leaf)}\b[^;]*;", inner)
    ]
    if missing:
        src.edits[glob.end(), glob.end()] = "".join(f"\nuse {leaf};" for leaf in missing)


def child_files(path: Path, raw: str) -> list[Path]:
    """Files of the modules `path` declares."""
    found = []
    for m in re.finditer(r'(?:#\[path\s*=\s*"([^"]+)"\]\s*)?(?:pub(?:\([^)]*\))?\s+)?\bmod\s+(\w+)\s*;', raw):
        near = path.parent if path.stem in ("lib", "main", "mod") else path.parent / path.stem
        names = [path.parent / m[1]] if m[1] else [near / f"{m[2]}.rs", near / m[2] / "mod.rs"]
        found += [p for p in names if p.is_file()]
    return found


def defines(src: Source, name: str) -> bool:
    return bool(re.search(rf"\bfn\s+{name}\b", src.code))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path("."))
    parser.add_argument("--reviewed", action="append", default=[], metavar="REV")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("paths", nargs="*", help="files relative to the root; all native views if empty")
    args = parser.parse_args()
    root = args.root.resolve()
    try:
        converter = Converter(Reviewed(root, args.reviewed))
    except subprocess.CalledProcessError as error:
        print(error.stderr.strip(), file=sys.stderr)
        return 2
    names = args.paths or sorted(str(p.relative_to(root)) for p in (root / "crates").rglob("*.rs"))
    changed: dict[Path, str] = {}
    for rel in filter(in_scope, names):
        path = root / rel
        raw = changed.get(path) or path.read_text(encoding="utf-8")
        children = {p: changed.get(p) or p.read_text(encoding="utf-8") for p in child_files(path, raw)}
        new, lost = converter.convert(Source(rel, raw), list(children.values()))
        if new != raw:
            changed[path] = new
        for child, text in children.items() if lost else ():
            src = Source(str(child.relative_to(root)), text)
            restore_in_tests(src, lost)
            if src.edits:
                changed[child] = src.result()
    if not args.dry_run:
        for path, text in changed.items():
            path.write_text(text, encoding="utf-8")
    by_reason = collections.defaultdict(list)
    for reason, rel, line, text in converter.notes:
        by_reason[reason].append(f"  {rel}:{line}: {text}")
    for reason, lines in sorted(by_reason.items()):
        print(f"{reason} ({len(lines)})")
        print("\n".join(lines))
    done = ", ".join(f"{n} {name}" for name, n in sorted(converter.counts.items())) or "nothing"
    print(f"files changed: {len(changed)}; rewritten: {done}; left for a person: {len(converter.notes)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
