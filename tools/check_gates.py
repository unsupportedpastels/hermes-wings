#!/usr/bin/env python3
"""Static lint gate (Gate 1b) for the Wings desktop client workspace.

Checks rules R1-R14 using Python 3 stdlib only.

Test-only exemptions are isolated cleanly via `TEST_EXEMPT_RULES` (R1, R3, R4, R11, R13, R14):
Rust files under `tests/`, `tests.rs`, or items annotated with `#[cfg(test)]` /
`#[test]` (excluding `#[cfg(not(test))]`) are treated as test code so test
fixtures can hold mock literals without bypassing production hygiene.

Rules R2, R5, R6, R7, R8, R9, and R10 apply without `#[cfg(test)]` exemptions
(R2 permits an adjacent `// wings:loopback-only` on `::std::net::TcpStream`
inside explicit test-attribute scopes in `wings-app`; R10 excludes `tests/`,
`check_gates.py`, and `test_check_gates.py`).
"""

from __future__ import annotations

import argparse
import bisect
import dataclasses
import ipaddress
import json
import os
import re
import stat
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any, Callable, Iterable

RULE_NAMES: dict[str, str] = {
    "R1": "deferred-overlay",
    "R2": "single-transport",
    "R3": "no-hardcoded-colors",
    "R4": "no-hardcoded-svg",
    "R5": "no-lint-suppressions",
    "R6": "unsafe-boundary",
    "R7": "file-size-cap",
    "R8": "privacy-and-hygiene",
    "R9": "crate-graph",
    "R10": "no-other-codebases",
    "R11": "gpui-measure-text-style",
    "R13": "scaled-sizes",
    "R14": "static-group-names",
    "R15": "news-entry",
}

UI_CRATES: frozenset[str] = frozenset(
    {
        "wings-ui",
        "wings-shell",
        "wings-sidebar",
        "wings-transcript",
        "wings-composer",
        "wings-overview",
    }
)

UI_LEAF_CRATES: frozenset[str] = frozenset(
    {
        "wings-shell",
        "wings-sidebar",
        "wings-transcript",
        "wings-composer",
        "wings-overview",
    }
)

PROTOCOL_CRATES: frozenset[str] = frozenset({"wings-protocol"})
LOOPBACK_CRATES: frozenset[str] = frozenset({"wings-webview"})
UNSAFE_ALLOWED_CRATES: frozenset[str] = frozenset({"wings-webview", "wings-platform"})
TEST_EXEMPT_RULES: frozenset[str] = frozenset({"R1", "R3", "R4", "R11", "R13", "R14"})
# Explicit exception list for R14: `(repo_rel_path, ident)` pairs whose identifier ends in
# `id` / `_id` yet is strictly bounded to a tiny fixed set of static literal group names.
STATIC_GROUP_EXCEPTIONS: dict[tuple[str, str], str] = {
    ("crates/wings-app/src/status_card/worktree_view.rs", "id"): (
        "bounded to 2 static literals: worktree-project / worktree-base"
    ),
    ("crates/wings-composer/src/attachments.rs", "group_id"): (
        "parameter passed SharedString::new_static(\"composer-attachment-remove\")"
    ),
    ("crates/wings-shell/src/tab_strip.rs", "id"): (
        "bounded to 2 static literals: portal-tab-scroll-left / portal-tab-scroll-right"
    ),
    ("crates/wings-shell/src/window_controls.rs", "id"): (
        "bounded to 3 static literals: minimize / maximize / close"
    ),
}
# Files that work in window pixels on purpose: the conversion itself, OS window geometry and
# device-pixel snapping. Everything else in a native view crate goes through `wings_ui::scale`.
RAW_PIXEL_FILES: frozenset[str] = frozenset(
    {
        "crates/wings-ui/src/scale.rs",
        "crates/wings-ui/src/window.rs",
        "crates/wings-composer/src/input_wrap.rs",
        "crates/wings-app/src/bootstrap.rs",
        "crates/wings-app/src/window_bounds.rs",
        "crates/wings-app/src/window_zoom.rs",
    }
)

SKIP_DIRS: frozenset[str] = frozenset(
    {
        ".git",
        "target",
        "node_modules",
        "__pycache__",
        ".venv",
        "venv",
    }
)
# Skipped only at repo root or crate root (`crates/<crate>/{assets,build,dist}`),
# never inside `crates/<crate>/src/` where Rust modules may share those names.
ROOT_SKIP_DIRS: frozenset[str] = frozenset({"assets", "build", "dist"})

BINARY_EXTENSIONS: frozenset[str] = frozenset(
    {
        ".png",
        ".jpg",
        ".jpeg",
        ".gif",
        ".webp",
        ".bmp",
        ".ico",
        ".icns",
        ".woff",
        ".woff2",
        ".ttf",
        ".otf",
        ".eot",
        ".wasm",
        ".pdf",
        ".zip",
        ".tar",
        ".gz",
        ".bz2",
        ".xz",
        ".zst",
        ".7z",
        ".so",
        ".dylib",
        ".dll",
        ".exe",
        ".a",
        ".rlib",
        ".o",
        ".obj",
        ".pyc",
        ".pyo",
        ".sqlite",
        ".db",
        ".mp3",
        ".mp4",
        ".wav",
        ".ogg",
        ".mov",
    }
)

ALLOW_ABSOLUTE_MAX = 10
FILE_SIZE_WARN = 800
FILE_SIZE_ERROR = 1200

OVERLAY_TOKENS: frozenset[str] = frozenset(
    {
        "popup",
        "popover",
        "menu",
        "dropdown",
        "tooltip",
        "picker",
        "modal",
        "scrim",
        "toast",
        "sheet",
        "dialog",
        "submenu",
        "hovercard",
    }
)

OVERLAY_SUFFIXES: tuple[str, ...] = (
    "popup",
    "popover",
    "menu",
    "dropdown",
    "tooltip",
    "picker",
    "modal",
    "toast",
    "dialog",
)

OVERLAY_BIGRAMS: frozenset[tuple[str, str]] = frozenset(
    {
        ("hover", "card"),
        ("context", "menu"),
        ("effort", "menu"),
        ("model", "menu"),
    }
)

# Configurable lowercase patterns for disallowed external project references (R10).
EXTERNAL_PROJECT_CONFIG: dict[str, list[str]] = {
    "disallowed": [
        "zed",
        "zed-industries",
        "vscode",
        "vs code",
        "visual studio code",
        "windsurf",
        "ghostty",
        "alacritty",
        "wezterm",
        "lapce",
        "neovim",
        "neovide",
        "sublimetext",
        "jetbrains",
        "intellij",
        "raycast",
        "opencode",
        "openclaw",
        "claude code",
        "claude-code",
        "claude desktop",
        "claude-desktop",
        "chatgpt",
        "tauri",
        "aider",
        "cline",
    ],
}

# Patterns constructed to avoid matching their own literals during self-scans.
DEFAULT_PRIVACY_DENYLIST = ".privacy-denylist.local"
HOME_HERMES_RE = re.compile(
    r"(?:/(?:home|Users)/[A-Za-z0-9._-]+/\." + "hermes" + r"(?![A-Za-z0-9_.-])"
    r"|\b[A-Za-z]:[/\\]Users[/\\][A-Za-z0-9._-]+[/\\]\." + "hermes" + r"(?![A-Za-z0-9_.-]))"
)
# General absolute user home paths (excluding synthetic placeholder usernames below).
HOME_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9._-])(?:/(?:home|Users)/([A-Za-z0-9._-]+)"
    r"|\b[A-Za-z]:[/\\]{1,2}Users[/\\]{1,2}([A-Za-z0-9._-]+))"
)
ALLOWED_PLACEHOLDER_USERS: frozenset[str] = frozenset(
    {
        "acct",
        "alice",
        "ana",
        "bob",
        "carol",
        "demo",
        "dev",
        "me",
        "nobody",
        "sample",
        "user",
        "username",
    }
)
# Non-reserved private overlay, LAN, and tunnel host suffixes in URLs or bare references.
URL_HOST_RE = re.compile(
    r"(?:https?|wss?)://(?:[^/@\s\"'`()<>]+@)?([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)",
    re.IGNORECASE,
)
PRIVATE_HOST_SUFFIXES: tuple[str, ...] = (
    "." + "ts.net",
    "." + "home.arpa",
    "." + "localdomain",
    "." + "lan",
    "." + "home",
    "." + "corp",
    "." + "intranet",
    "." + "duckdns.org",
    "." + "ngrok.io",
    "." + "ngrok-free.app",
    "." + "trycloudflare.com",
)
BARE_PRIVATE_HOST_RE = re.compile(
    r"(?<![A-Za-z0-9.-])([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.(?:"
    + "ts\\.net|home\\.arpa|duckdns\\.org|ngrok\\.io|ngrok-free\\.app|trycloudflare\\.com"
    + r"))(?![A-Za-z0-9.-])",
    re.IGNORECASE,
)
NOREPLY_EMAIL_RE = re.compile(
    r"(?:[A-Za-z0-9._%+-]*" + "no" + "reply" + "@" + r"[A-Za-z0-9.-]+\.[A-Za-z]{2,}"
    r"|[A-Za-z0-9._%+-]+@(?:[A-Za-z0-9-]+\.)*" + "no" + "reply" + r"\.[A-Za-z0-9.-]+\.[A-Za-z]{2,})",
    re.IGNORECASE,
)
IPV4_RE = re.compile(r"(?<![0-9.vV])(\d{1,3}(?:\.\d{1,3}){3})(?![0-9.])")

ALLOWED_IPV4_EXACT: frozenset[str] = frozenset(
    {"127.0.0.1", "0.0.0.0", "255.255.255.255"}
)
ALLOWED_IPV4_NETS: tuple[ipaddress.IPv4Network, ...] = (
    ipaddress.IPv4Network("192.0.2.0/24"),
    ipaddress.IPv4Network("198.51.100.0/24"),
    ipaddress.IPv4Network("203.0.113.0/24"),
)

SECRET_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("github-token", re.compile(r"\b(?:gh" + r"[pousr]_[A-Za-z0-9]{36}|github_" + r"pat_[A-Za-z0-9_]{22,})\b")),
    ("aws-access-key", re.compile(r"\b(?:AK" + r"IA|AS" + r"IA)[0-9A-Z]{16}\b")),
    (
        "api-secret-key",
        re.compile(r"\bsk" + r"-(?:proj-|ant-api\d+-|or-v1-|live-|test-|svcacct-)?[A-Za-z0-9_-]{20,}\b"),
    ),
    ("google-api-key", re.compile(r"\bAI" + r"za[0-9A-Za-z_-]{35}\b")),
    ("slack-token", re.compile(r"\bxox" + r"[baprs]-[0-9A-Za-z-]{10,}\b")),
    ("hf-token", re.compile(r"\bhf" + r"_[A-Za-z0-9]{30,}\b")),
    (
        "private-key-pem",
        re.compile(r"-----BEGIN " + r"(?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE " + r"KEY-----"),
    ),
)

ALLOW_ABSOLUTE_RE = re.compile(r"//\s*wings:allow-absolute:(\s*\S.*)?$")
ALLOW_COLOR_RE = re.compile(r"//\s*wings:allow-color:(\s*\S.*)?$")
ALLOW_LINT_RE = re.compile(r"//\s*wings:allow-lint:(\s*\S.*)?$")
ALLOW_GROUP_RE = re.compile(r"//\s*wings:allow-group:(\s*\S.*)?$")
LOOPBACK_ONLY_RE = re.compile(r"//\s*wings:loopback-only\b")
SAFETY_RE = re.compile(r"//\s*SAFETY:\s*\S")

ABSOLUTE_CALL_RE = re.compile(r"\.\s*absolute\s*\(\s*\)")
TRANSPORT_RE = re.compile(
    r"\b(?:reqwest|tokio_tungstenite|tungstenite|TcpStream|UdpSocket|hyper)\b"
    r"|\btransport\s*::\s*start\b"
)
LOOPBACK_PERMITTED_RE = re.compile(r"\b(?:TcpStream|hyper)\b")
TRANSPORT_CARGO_DEPS: frozenset[str] = frozenset(
    {"reqwest", "tokio-tungstenite", "tokio_tungstenite", "tungstenite", "hyper"}
)
LOOPBACK_CARGO_DEPS: frozenset[str] = frozenset({"hyper"})
RGB_HEX_CALL_RE = re.compile(r"\brgba?\s*\(\s*0[xX][0-9a-fA-F_]+")
HEX_COLOR_RE = re.compile(r"(?<![A-Za-z0-9_])#[0-9a-fA-F]{3,8}(?![0-9a-fA-F])")
INCLUDE_SVG_RE = re.compile(
    r"\binclude_(?:bytes|str)\s*!\s*(?:"
    r'\((?:[^()]|\([^()]*\))*?\.svg["#]'
    r'|\[(?:[^\[\]]|\[[^\[\]]*\])*?\.svg["#]'
    r'|\{(?:[^{}]|\{[^{}]*\})*?\.svg["#]'
    r")",
    re.IGNORECASE | re.DOTALL,
)
INLINE_SVG_RE = re.compile(r"<\s*svg\b", re.IGNORECASE)
LINT_ATTR_RE = re.compile(r"#\s*!?\s*\[\s*(?:allow|expect|cfg_attr)\s*\(")
_DIRECT_LINT_RE = re.compile(r"^(?:allow|expect)\s*\(", re.DOTALL)
_CFG_ATTR_HEAD_RE = re.compile(r"^cfg_attr\s*\(", re.DOTALL)
UNSAFE_KW_RE = re.compile(r"\bunsafe\b")
IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
SUBTOKEN_SPLIT_RE = re.compile(r"[^A-Za-z0-9]+")
CAMEL_SPLIT_RE = re.compile(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])")
LET_BIND_RE = re.compile(r"\blet\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?::[^=]+)?=")
FN_OR_IMPL_RE = re.compile(r"\b(?:fn|impl|struct|enum|mod|if)\b")
CFG_ATTR_RE = re.compile(r"^cfg\s*\((.*)\)$", re.DOTALL)
TEST_ATTR_RE = re.compile(r"^(?:(?:[A-Za-z_][A-Za-z0-9_]*::)*test|rstest)(?:\s*\(.*\))?$", re.DOTALL)
STRICT_TEST_ATTR_RE = re.compile(
    r"^(?:test|::\s*(?:gpui|tokio)\s*::\s*test(?:\s*\(.*\))?)$",
    re.DOTALL,
)
R10_SKIP_NAMES: frozenset[str] = frozenset({"check_gates.py", "test_check_gates.py"})
# Exact shipped Hermes Desktop dependency/font names permitted under R10.
R10_ALLOWED_RE = re.compile(
    r"(?<![A-Za-z0-9_-])@vscode/codicons(?![A-Za-z0-9_-])"
    r"|(?<![A-Za-z0-9])JetBrains ?Mono(?![A-Za-z0-9])",
    re.IGNORECASE,
)
GENERATED_MARKERS: tuple[str, ...] = (
    "// @generated",
    "// DO NOT EDIT",
    "//! @generated",
)


@dataclasses.dataclass(frozen=True)
class Finding:
    rule: str
    severity: str  # "ERROR" | "WARNING"
    file: str
    line: int
    message: str

    def to_dict(self) -> dict[str, object]:
        return {
            "rule": self.rule,
            "name": RULE_NAMES[self.rule],
            "severity": self.severity,
            "file": self.file,
            "line": self.line,
            "message": self.message,
        }


@dataclasses.dataclass(frozen=True)
class GateConfig:
    allow_lint_files: frozenset[str] = frozenset()
    allow_absolute_max: int = ALLOW_ABSOLUTE_MAX
    file_size_warn: int = FILE_SIZE_WARN
    file_size_error: int = FILE_SIZE_ERROR
    external_names: tuple[str, ...] = tuple(EXTERNAL_PROJECT_CONFIG["disallowed"])
    privacy_denylist: tuple[str, ...] | None = None
    news_base: str | None = None


@dataclasses.dataclass
class RustScan:
    raw: str
    lines: list[str]
    line_starts: list[int]
    code_only: str
    code_with_strings: str
    string_chunks: list[tuple[int, str]]  # (char_offset, single-line slice)
    is_test: bytearray
    line_comments: dict[int, str] = dataclasses.field(default_factory=dict)

    def offset_to_line(self, offset: int) -> int:
        return bisect.bisect_right(self.line_starts, offset)


def _compute_line_starts(text: str) -> list[int]:
    starts = [0]
    idx = text.find("\n")
    while idx != -1:
        starts.append(idx + 1)
        idx = text.find("\n", idx + 1)
    return starts


def _split_lf_lines(text: str) -> list[str]:
    """Split strictly on `\\n` (stripping trailing `\\r`) to stay aligned with `line_starts`."""
    if not text:
        return []
    parts = text.split("\n")
    if parts and parts[-1] == "":
        parts.pop()
    return [line[:-1] if line.endswith("\r") else line for line in parts]


def _is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def _try_char_literal(text: str, start: int) -> int | None:
    """Return end index (exclusive) if text[start] starts a Rust char literal."""
    n = len(text)
    if start + 1 >= n or text[start] != "'":
        return None
    i = start + 1
    ch = text[i]
    if ch == "\n" or ch == "'":
        return None
    if ch == "\\":
        i += 1
        if i >= n:
            return None
        esc = text[i]
        if esc == "u" and i + 1 < n and text[i + 1] == "{":
            close = text.find("}", i + 2)
            if close == -1 or close + 1 >= n or text[close + 1] != "'":
                return None
            return close + 2
        if esc == "x":
            if i + 3 < n and text[i + 3] == "'":
                return i + 4
            return None
        if i + 1 < n and text[i + 1] == "'":
            return i + 2
        return None
    if i + 1 < n and text[i + 1] == "'":
        return i + 2
    return None


def _try_raw_string(text: str, start: int) -> tuple[int, int] | None:
    """Return (open_quote_idx, end_idx) if text[start] begins a Rust raw string."""
    n = len(text)
    i = start
    if i < n and text[i] in ("b", "c"):
        i += 1
    if i >= n or text[i] != "r":
        return None
    if start > 0 and _is_ident_char(text[start - 1]):
        return None
    i += 1
    hashes = 0
    while i < n and text[i] == "#":
        hashes += 1
        i += 1
    if i >= n or text[i] != '"':
        return None
    open_q = i
    i += 1
    closing = '"' + "#" * hashes
    end = text.find(closing, i)
    if end == -1:
        return (open_q, n)
    return (open_q, end + len(closing))


def _record_string_chunks(
    text: str, start: int, end: int, out: list[tuple[int, str]]
) -> None:
    pos = start
    while pos < end:
        nl = text.find("\n", pos, end)
        if nl == -1:
            out.append((pos, text[pos:end]))
            return
        out.append((pos, text[pos:nl]))
        pos = nl + 1


_CFG_MAX_DEPTH = 64
_ITEM_KEYWORDS: frozenset[str] = frozenset(
    {"struct", "enum", "union", "trait", "impl", "mod", "type", "static", "use", "let"}
)
_ITEM_QUALIFIERS: frozenset[str] = frozenset({"default", "async", "unsafe"})
_LINT_LEVELS: frozenset[str] = frozenset({"allow", "warn", "deny", "forbid"})


def _tokenize_cfg(expr: str) -> list[tuple[str, str]] | None:
    """Tokenize a Rust `cfg(...)` predicate; return None on malformed input."""
    tokens: list[tuple[str, str]] = []
    n = len(expr)
    i = 0
    while i < n:
        ch = expr[i]
        if ch.isspace():
            i += 1
            continue
        if ch in "(),=":
            tokens.append((ch, ch))
            i += 1
            continue
        if ch == ":" and i + 1 < n and expr[i + 1] == ":":
            tokens.append(("::", "::"))
            i += 2
            continue
        if ch in ("r", "b", "c"):
            raw_span = _try_raw_string(expr, i)
            if raw_span is not None:
                tokens.append(("STR", expr[i : raw_span[1]]))
                i = raw_span[1]
                continue
            if ch in ("b", "c") and i + 1 < n and expr[i + 1] == '"':
                start = i
                i += 2
                closed = False
                while i < n:
                    if expr[i] == "\\" and i + 1 < n:
                        i += 2
                    elif expr[i] == '"':
                        i += 1
                        closed = True
                        break
                    else:
                        i += 1
                if not closed:
                    return None
                tokens.append(("STR", expr[start:i]))
                continue
        if ch == '"':
            start = i
            i += 1
            closed = False
            while i < n:
                if expr[i] == "\\" and i + 1 < n:
                    i += 2
                elif expr[i] == '"':
                    i += 1
                    closed = True
                    break
                else:
                    i += 1
            if not closed:
                return None
            tokens.append(("STR", expr[start:i]))
            continue
        if ch.isalpha() or ch == "_":
            start = i
            i += 1
            while i < n and _is_ident_char(expr[i]):
                i += 1
            tokens.append(("IDENT", expr[start:i]))
            continue
        return None
    return tokens


def _parse_cfg_pred(
    tokens: list[tuple[str, str]], pos: int, depth: int = 0
) -> tuple[tuple[Any, ...], int] | None:
    if depth > _CFG_MAX_DEPTH or pos >= len(tokens):
        return None
    kind, val = tokens[pos]
    if kind == "IDENT" and val in ("all", "any", "not") and pos + 1 < len(tokens) and tokens[pos + 1][0] == "(":
        pos += 2
        args: list[tuple[Any, ...]] = []
        if pos < len(tokens) and tokens[pos][0] == ")":
            if val == "not":
                return None
            return ((val, ()), pos + 1)
        while pos < len(tokens):
            parsed = _parse_cfg_pred(tokens, pos, depth + 1)
            if parsed is None:
                return None
            node, pos = parsed
            args.append(node)
            if pos >= len(tokens):
                return None
            if tokens[pos][0] == ")":
                if val == "not" and len(args) != 1:
                    return None
                return ((val, tuple(args)), pos + 1)
            if tokens[pos][0] != ",":
                return None
            pos += 1
            if pos < len(tokens) and tokens[pos][0] == ")":
                if val == "not":
                    return None
                return ((val, tuple(args)), pos + 1)
        return None

    # Configuration option: optional leading `::`, path segments, optional `= literal`.
    # Note that `code_only` strips string literals to spaces, so `feature = "x"` appears
    # as `feature =` followed by `,`, `)`, or EOF.
    parts: list[str] = []
    if kind == "::":
        parts.append("")
        pos += 1
    if pos >= len(tokens) or tokens[pos][0] != "IDENT":
        return None
    parts.append(tokens[pos][1])
    pos += 1
    while pos + 1 < len(tokens) and tokens[pos][0] == "::" and tokens[pos + 1][0] == "IDENT":
        parts.append(tokens[pos + 1][1])
        pos += 2
    if pos < len(tokens) and tokens[pos][0] == "(":
        return None
    has_eq = False
    if pos < len(tokens) and tokens[pos][0] == "=":
        has_eq = True
        pos += 1
        if pos < len(tokens) and tokens[pos][0] in ("STR", "IDENT"):
            pos += 1
    if not has_eq and len(parts) == 1:
        name = parts[0]
        if name == "test":
            return (("test",), pos)
        if name == "true":
            return (("bool", True), pos)
        if name == "false":
            return (("bool", False), pos)
    return (("unknown",), pos)


def _eval_cfg_pred(node: tuple[Any, ...], test_val: bool) -> tuple[bool, bool]:
    """Return `(can_be_true, can_be_false)` under 3-valued logic for a fixed `test_val`."""
    tag = node[0]
    if tag == "test":
        return (test_val, not test_val)
    if tag == "bool":
        v = bool(node[1])
        return (v, not v)
    if tag == "unknown":
        return (True, True)
    if tag == "not":
        ct, cf = _eval_cfg_pred(node[1][0], test_val)
        return (cf, ct)
    if tag == "all":
        can_true = True
        can_false = False
        for child in node[1]:
            ct, cf = _eval_cfg_pred(child, test_val)
            can_true = can_true and ct
            can_false = can_false or cf
        return (can_true, can_false)
    # `any`
    can_true = False
    can_false = True
    for child in node[1]:
        ct, cf = _eval_cfg_pred(child, test_val)
        can_true = can_true or ct
        can_false = can_false and cf
    return (can_true, can_false)


def _is_test_cfg(body: str) -> bool:
    m = CFG_ATTR_RE.match(body)
    if not m:
        return False
    tokens = _tokenize_cfg(m.group(1))
    if tokens is None:
        return False
    parsed = _parse_cfg_pred(tokens, 0)
    if parsed is None or parsed[1] != len(tokens):
        return False
    ast = parsed[0]
    can_true_without_test, _ = _eval_cfg_pred(ast, False)
    can_true_with_test, _ = _eval_cfg_pred(ast, True)
    return (not can_true_without_test) and can_true_with_test


def _is_test_attr(attr_body: str) -> bool:
    body = attr_body.strip()
    if TEST_ATTR_RE.match(body):
        return True
    return _is_test_cfg(body)


def _is_strict_test_attr(attr_body: str) -> bool:
    """Match explicit test attributes only (root-anchored `::gpui::test`/`::tokio::test`)."""
    body = attr_body.strip()
    if STRICT_TEST_ATTR_RE.match(body):
        return True
    return _is_test_cfg(body)


_ANGLE_DECL_KEYWORDS: frozenset[str] = frozenset(
    {"fn", "struct", "enum", "union", "trait", "type"}
)
_ANGLE_ITEM_KEYWORDS: frozenset[str] = frozenset({"impl", "for", "use"})
_ANGLE_QPATH_PREV_OPS: frozenset[str] = frozenset(
    {":", "->", "=>", "=", ",", "(", "[", "<", "{", ";", "+", "&", "&&", "*", "!"}
)
_ANGLE_QPATH_PREV_KEYWORDS: frozenset[str] = frozenset(
    {
        "where",
        "as",
        "return",
        "break",
        "match",
        "if",
        "while",
        "in",
        "else",
        "dyn",
        "mut",
        "const",
        "move",
        "ref",
        "unsafe",
        "yield",
    }
)
_ANGLE_NON_TYPE_KEYWORDS: frozenset[str] = frozenset(
    {
        "as",
        "async",
        "await",
        "break",
        "const",
        "continue",
        "crate",
        "dyn",
        "else",
        "enum",
        "extern",
        "false",
        "fn",
        "for",
        "if",
        "impl",
        "in",
        "let",
        "loop",
        "match",
        "mod",
        "move",
        "mut",
        "pub",
        "ref",
        "return",
        "self",
        "static",
        "struct",
        "super",
        "trait",
        "true",
        "type",
        "unsafe",
        "use",
        "where",
        "while",
        "yield",
    }
)
_ANGLE_REJECT_BEFORE_TYPE_KEYWORDS: frozenset[str] = frozenset(
    {"if", "while", "match", "return", "break", "continue", "let", "in", "else"}
)
_ANGLE_REJECT_BEFORE_TYPE_OPS: frozenset[str] = frozenset(
    {"==", "!=", "||", "<=", ">=", ">", "-", "/", "%", "^", "|", "..", "..=", "!", "."}
)
_ANGLE_TYPE_PREFIX_OPS: frozenset[str] = frozenset({":", "::", "->", "&", "*"})
_ANGLE_TYPE_PREFIX_KEYWORDS: frozenset[str] = frozenset({"dyn", "as", "impl", "for"})
_ANGLE_FLUSH_KEYWORDS: frozenset[str] = frozenset(
    {
        "let",
        "return",
        "break",
        "continue",
        "match",
        "if",
        "else",
        "while",
        "loop",
        "pub",
        "struct",
        "enum",
        "union",
        "trait",
        "mod",
        "static",
        "type",
        "where",
        "in",
        "ref",
    }
)
_ANGLE_FLUSH_TWO_CHAR_OPS: frozenset[str] = frozenset({"=>", "==", "!=", "||", ".."})
_ANGLE_AND_AND_EXPR_PREV_OPS: frozenset[str] = frozenset({")", "]", "}", ">"})
_ANGLE_AND_AND_TYPE_PREV_KEYWORDS: frozenset[str] = frozenset(
    {"where", "as", "for", "dyn", "const", "mut", "impl", "return", "break"}
)
_ANGLE_CLOSE_ITEM_KW_OPS: frozenset[str] = frozenset(
    {"(", "[", "&", "*", "&&", "{", ";", ",", ")", "]", "+", "=", "::", "?", ">", ">>", ">=", ">>=", "->"}
)
_ANGLE_CLOSE_DECL_OPS: frozenset[str] = frozenset({"(", "{", ";", ":", "=", ","})
_ANGLE_CLOSE_TURBO_OPS: frozenset[str] = frozenset(
    {"(", "::", ".", "?", ";", ",", ")", "]", "}", "{", "=", ">", ">>", ">=", ">>=", "->", "+", ":"}
)
_ANGLE_CLOSE_TYPE_OPS: frozenset[str] = frozenset(
    {",", ">", ">>", ">=", ">>=", ")", "]", "}", ";", ":", "::", "+", "=", "{", "?", "->"}
)


def _peek_angle_token(code_only: str, pos: int) -> tuple[str, str] | None:
    """Return the next lexical token at or after `pos` in comment/string-stripped Rust."""
    n = len(code_only)
    while pos < n and code_only[pos].isspace():
        pos += 1
    if pos >= n:
        return None
    ch = code_only[pos]
    if ch.isalpha() or ch == "_":
        start = pos
        pos += 1
        while pos < n and _is_ident_char(code_only[pos]):
            pos += 1
        tok = code_only[start:pos]
        if (
            tok == "r"
            and pos + 1 < n
            and code_only[pos] == "#"
            and (code_only[pos + 1].isalpha() or code_only[pos + 1] == "_")
        ):
            pos += 2
            while pos < n and _is_ident_char(code_only[pos]):
                pos += 1
            return ("RAW_IDENT", code_only[start:pos])
        return ("IDENT", tok)
    if ch.isdigit():
        return ("INT", "0")
    if ch == "'":
        return ("LIFETIME", "'")
    if pos + 2 < n and code_only[pos : pos + 3] in ("..=", "<<=", ">>="):
        return ("OP", code_only[pos : pos + 3])
    if pos + 1 < n and code_only[pos : pos + 2] in (
        "::",
        "->",
        "=>",
        "==",
        "!=",
        "&&",
        "||",
        "..",
        "<=",
        ">=",
        "<<",
        ">>",
    ):
        return ("OP", code_only[pos : pos + 2])
    return ("OP", ch)


def _classify_angle_open(
    prev_prev_tok: tuple[str, str] | None,
    prev_tok: tuple[str, str] | None,
    cur_delim: tuple[int, int, int],
    cand_stack: list[tuple[int, str, tuple[int, int, int], int, bool, bool]],
    had_space: bool,
    is_lshift_pair: bool,
) -> str | None:
    if prev_tok is None:
        return "qpath"
    pk, pv = prev_tok
    if pk == "OP":
        if pv == "::":
            return "turbo"
        if pv in _ANGLE_QPATH_PREV_OPS:
            return "qpath"
        return None
    if pk == "LIFETIME":
        return "qpath"
    if pk not in ("IDENT", "RAW_IDENT"):
        return None
    if pk == "IDENT":
        if pv in _ANGLE_ITEM_KEYWORDS:
            return "item_kw"
        if pv in _ANGLE_QPATH_PREV_KEYWORDS:
            return "qpath"
        if pv in _ANGLE_NON_TYPE_KEYWORDS:
            return None
    if (
        prev_prev_tok is not None
        and prev_prev_tok[0] == "IDENT"
        and prev_prev_tok[1] in _ANGLE_DECL_KEYWORDS
    ):
        return "decl"
    in_generic = bool(cand_stack and cand_stack[-1][2] == cur_delim)
    in_decl_or_item = in_generic and cand_stack[-1][4]
    if is_lshift_pair and had_space and not in_decl_or_item:
        return None
    if prev_prev_tok is not None:
        ppk, ppv = prev_prev_tok
        if ppk == "IDENT" and ppv in _ANGLE_REJECT_BEFORE_TYPE_KEYWORDS:
            return None
        if ppk == "OP" and ppv in _ANGLE_REJECT_BEFORE_TYPE_OPS:
            return None
    has_type_prefix = prev_prev_tok is not None and (
        (prev_prev_tok[0] == "OP" and prev_prev_tok[1] in _ANGLE_TYPE_PREFIX_OPS)
        or prev_prev_tok[0] == "LIFETIME"
        or (prev_prev_tok[0] == "IDENT" and prev_prev_tok[1] in _ANGLE_TYPE_PREFIX_KEYWORDS)
    )
    if (pk == "IDENT" and pv[0].isupper()) or in_generic or has_type_prefix:
        return "type"
    return None


def _angle_close_allowed(kind: str, next_tok: tuple[str, str] | None) -> bool:
    if next_tok is None:
        return False
    nk, nv = next_tok
    if kind == "qpath":
        return nk == "OP" and nv == "::"
    if kind == "item_kw":
        return nk in ("IDENT", "RAW_IDENT") or (nk == "OP" and nv in _ANGLE_CLOSE_ITEM_KW_OPS)
    if kind == "decl":
        return (nk == "OP" and nv in _ANGLE_CLOSE_DECL_OPS) or (nk == "IDENT" and nv == "where")
    if kind == "turbo":
        return (nk == "OP" and nv in _ANGLE_CLOSE_TURBO_OPS) or (
            nk == "IDENT" and nv in ("as", "where")
        )
    return (nk == "OP" and nv in _ANGLE_CLOSE_TYPE_OPS) or (
        nk == "IDENT" and nv in ("where", "as", "for")
    )


def _find_matching_angles(code_only: str) -> tuple[set[int], set[int]]:
    """Return `(open_indices, close_indices)` for generic/turbofish/qualified-path `<...>` in O(N)."""
    if "<" not in code_only or ">" not in code_only:
        return (set(), set())

    n = len(code_only)
    angle_opens: set[int] = set()
    angle_closes: set[int] = set()
    # (open_pos, kind, cur_delim, run_at_delim, in_decl_or_item, is_lshift_open)
    cand_stack: list[tuple[int, str, tuple[int, int, int], int, bool, bool]] = []
    brace_depth = 0
    paren_depth = 0
    bracket_depth = 0
    prev_prev_tok: tuple[str, str] | None = None
    prev_tok: tuple[str, str] | None = None
    had_space = False
    i = 0

    def flush_delim(delim: tuple[int, int, int]) -> None:
        while cand_stack and cand_stack[-1][2] == delim:
            cand_stack.pop()

    def drop_stale_qpaths(delim: tuple[int, int, int]) -> None:
        while cand_stack and cand_stack[-1][2] == delim and cand_stack[-1][1] == "qpath":
            qpath_pos = cand_stack.pop()[0]
            if (
                cand_stack
                and cand_stack[-1][2] == delim
                and cand_stack[-1][5]
                and cand_stack[-1][0] == qpath_pos - 1
            ):
                cand_stack.pop()

    while i < n:
        ch = code_only[i]
        if ch.isspace():
            had_space = True
            i += 1
            continue

        cur_delim = (brace_depth, paren_depth, bracket_depth)

        if ch == "#":
            j = i + 1
            while j < n and code_only[j].isspace():
                j += 1
            if j < n and code_only[j] == "!":
                j += 1
            while j < n and code_only[j].isspace():
                j += 1
            if j < n and code_only[j] == "[":
                bracket_scan = 1
                k = j + 1
                while k < n and bracket_scan > 0:
                    if code_only[k] == "[":
                        bracket_scan += 1
                    elif code_only[k] == "]":
                        bracket_scan -= 1
                    k += 1
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "]")
                i = k
                had_space = False
                continue
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "#")
            i += 1
            had_space = False
            continue

        if ch == "{":
            brace_depth += 1
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "{")
            i += 1
            had_space = False
            continue

        if ch == "}":
            flush_delim(cur_delim)
            brace_depth = max(0, brace_depth - 1)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "}")
            i += 1
            had_space = False
            continue

        if ch == "(":
            paren_depth += 1
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "(")
            i += 1
            had_space = False
            continue

        if ch == ")":
            flush_delim(cur_delim)
            paren_depth = max(0, paren_depth - 1)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", ")")
            i += 1
            had_space = False
            continue

        if ch == "[":
            bracket_depth += 1
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "[")
            i += 1
            had_space = False
            continue

        if ch == "]":
            flush_delim(cur_delim)
            bracket_depth = max(0, bracket_depth - 1)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "]")
            i += 1
            had_space = False
            continue

        if ch == ";":
            flush_delim(cur_delim)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", ";")
            i += 1
            had_space = False
            continue

        if ch == ",":
            # A qualified path `<T as Trait>` cannot contain a top-level `,` at its own
            # delimiter depth; unwind stale `qpath` candidates and coupled `<<` opens.
            drop_stale_qpaths(cur_delim)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", ",")
            i += 1
            had_space = False
            continue

        if ch == "<":
            if i + 2 < n and code_only[i + 1 : i + 3] == "<=":
                flush_delim(cur_delim)
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "<<=")
                i += 3
                had_space = False
                continue
            if i + 1 < n and code_only[i + 1] == "=":
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "<=")
                i += 2
                had_space = False
                continue
            is_lshift_pair = i + 1 < n and code_only[i + 1] == "<"
            kind = _classify_angle_open(
                prev_prev_tok, prev_tok, cur_delim, cand_stack, had_space, is_lshift_pair
            )
            if kind is not None:
                same_delim = bool(cand_stack and cand_stack[-1][2] == cur_delim)
                run_at_delim = cand_stack[-1][3] + 1 if same_delim else 1
                in_decl = kind in ("decl", "item_kw") or (same_delim and cand_stack[-1][4])
                is_lshift_open = kind == "type" and is_lshift_pair
                cand_stack.append((i, kind, cur_delim, run_at_delim, in_decl, is_lshift_open))
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "<")
                i += 1
            elif is_lshift_pair:
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "<<")
                i += 2
            else:
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "<")
                i += 1
            had_space = False
            continue

        if ch == ">":
            run_len = 1
            while i + run_len < n and code_only[i + run_len] == ">":
                run_len += 1
            has_eq = i + run_len < n and code_only[i + run_len] == "="
            next_tok = (
                _peek_angle_token(code_only, i + run_len)
                if cand_stack and cand_stack[-1][2] == cur_delim
                else None
            )
            if not (next_tok is not None and next_tok[0] == "OP" and next_tok[1] == "::"):
                drop_stale_qpaths(cur_delim)
            avail = cand_stack[-1][3] if cand_stack and cand_stack[-1][2] == cur_delim else 0
            if avail >= run_len:
                outer = cand_stack[-run_len]
                outer_kind = outer[1]
                outer_in_decl = outer[4]
                if not (has_eq and had_space and not outer_in_decl):
                    inner_ok = all(cand_stack[-k][1] != "qpath" for k in range(1, run_len))
                    if inner_ok and _angle_close_allowed(outer_kind, next_tok):
                        for offset in range(run_len):
                            open_pos = cand_stack.pop()[0]
                            angle_opens.add(open_pos)
                            angle_closes.add(i + offset)
                        prev_prev_tok = prev_tok
                        prev_tok = ("ANGLE_CLOSE", ">")
                        i += run_len
                        had_space = False
                        continue
            if has_eq:
                prev_prev_tok = prev_tok
                prev_tok = ("OP", ">" * run_len + "=")
                i += run_len + 1
            else:
                prev_prev_tok = prev_tok
                prev_tok = ("OP", ">" * run_len)
                i += run_len
            had_space = False
            continue

        if ch == "'":
            i += 1
            while i < n and _is_ident_char(code_only[i]):
                i += 1
            prev_prev_tok = prev_tok
            prev_tok = ("LIFETIME", "'")
            had_space = False
            continue

        if ch.isdigit():
            i += 1
            while i < n and (
                _is_ident_char(code_only[i])
                or (code_only[i] == "." and i + 1 < n and code_only[i + 1].isdigit())
            ):
                i += 1
            prev_prev_tok = prev_tok
            prev_tok = ("INT", "0")
            had_space = False
            continue

        if ch.isalpha() or ch == "_":
            start = i
            i += 1
            while i < n and _is_ident_char(code_only[i]):
                i += 1
            tok = code_only[start:i]
            if (
                tok == "r"
                and i + 1 < n
                and code_only[i] == "#"
                and (code_only[i + 1].isalpha() or code_only[i + 1] == "_")
            ):
                i += 2
                while i < n and _is_ident_char(code_only[i]):
                    i += 1
                prev_prev_tok = prev_tok
                prev_tok = ("RAW_IDENT", code_only[start:i])
                had_space = False
                continue
            if tok in _ANGLE_FLUSH_KEYWORDS:
                flush_delim(cur_delim)
            prev_prev_tok = prev_tok
            prev_tok = ("IDENT", tok)
            had_space = False
            continue

        if i + 2 < n and code_only[i : i + 3] == "..=":
            flush_delim(cur_delim)
            prev_prev_tok = prev_tok
            prev_tok = ("OP", "..=")
            i += 3
            had_space = False
            continue

        if i + 1 < n:
            two = code_only[i : i + 2]
            if two in ("::", "->"):
                prev_prev_tok = prev_tok
                prev_tok = ("OP", two)
                i += 2
                had_space = False
                continue
            if two in _ANGLE_FLUSH_TWO_CHAR_OPS:
                flush_delim(cur_delim)
                prev_prev_tok = prev_tok
                prev_tok = ("OP", two)
                i += 2
                had_space = False
                continue
            if two == "&&":
                if prev_tok is not None and (
                    prev_tok[0] in ("RAW_IDENT", "INT", "ANGLE_CLOSE")
                    or (
                        prev_tok[0] == "IDENT"
                        and prev_tok[1] not in _ANGLE_AND_AND_TYPE_PREV_KEYWORDS
                    )
                    or (prev_tok[0] == "OP" and prev_tok[1] in _ANGLE_AND_AND_EXPR_PREV_OPS)
                ):
                    flush_delim(cur_delim)
                prev_prev_tok = prev_tok
                prev_tok = ("OP", "&&")
                i += 2
                had_space = False
                continue

        prev_prev_tok = prev_tok
        prev_tok = ("OP", ch)
        i += 1
        had_space = False

    return (angle_opens, angle_closes)


def _pending_allows_comma(code_only: str, start: int, in_generic: bool = False) -> bool:
    """Return False when `start` introduces a Rust item/statement that ends at `{` or `;`."""
    n = len(code_only)
    i = start
    while True:
        while i < n and code_only[i].isspace():
            i += 1
        if i >= n:
            return True
        # Skip stacked outer attributes.
        if code_only[i] == "#":
            j = i + 1
            while j < n and code_only[j].isspace():
                j += 1
            if j < n and code_only[j] == "!":
                return True
            if j < n and code_only[j] == "[":
                i = _find_matching_close(code_only, j)
                continue
            return True
        if not (code_only[i].isalpha() or code_only[i] == "_"):
            return True
        tok_start = i
        i += 1
        while i < n and _is_ident_char(code_only[i]):
            i += 1
        tok = code_only[tok_start:i]
        # Raw identifier (e.g. `r#type`).
        if tok == "r" and i < n and code_only[i] == "#":
            return True
        while i < n and code_only[i].isspace():
            i += 1
        if tok == "pub":
            if i < n and code_only[i] == "(":
                i = _find_matching_close(code_only, i)
            continue
        if tok in _ITEM_QUALIFIERS:
            continue
        if tok == "extern":
            # `extern "C" { ... }` has its ABI string blanked to spaces in `code_only`.
            if i < n and code_only[i] == "{":
                return False
            if code_only.startswith("crate", i) and (i + 5 == n or not _is_ident_char(code_only[i + 5])):
                return False
            continue
        if tok == "const":
            if in_generic:
                # Const generic parameter (`const N: usize`) terminates at `,` or `>`.
                return True
            # Inline `const { ... }` block expression vs `const NAME` / `const fn`.
            if i < n and code_only[i] == "{":
                return True
            if i < n and (code_only[i].isalpha() or code_only[i] == "_"):
                return False
            return True
        if tok == "fn":
            # `fn(T) -> U` is a function-pointer type (e.g. tuple field), not a `fn` item.
            return not (i < n and (code_only[i].isalpha() or code_only[i] == "_"))
        if tok in _ITEM_KEYWORDS:
            return False
        return True


def _compute_test_mask(
    code_only: str,
    whole_file_is_test: bool,
    attr_predicate: Callable[[str], bool] = _is_test_attr,
) -> bytearray:
    n = len(code_only)
    if whole_file_is_test:
        return bytearray(b"\x01") * n

    mask = bytearray(n)
    if "#" not in code_only:
        return mask

    angle_opens, angle_closes = _find_matching_angles(code_only)
    brace_depth = 0
    paren_depth = 0
    bracket_depth = 0
    angle_stack: list[tuple[int, int, int]] = []
    test_depths: list[int] = []
    pending_test = False
    pending_depth = (0, 0, 0, 0)
    pending_allows_comma = True
    i = 0

    while i < n:
        ch = code_only[i]
        if ch == "#":
            j = i + 1
            while j < n and code_only[j].isspace():
                j += 1
            is_inner = False
            if j < n and code_only[j] == "!":
                is_inner = True
                j += 1
            while j < n and code_only[j].isspace():
                j += 1
            if j < n and code_only[j] == "[":
                bracket_scan = 1
                k = j + 1
                while k < n and bracket_scan > 0:
                    if code_only[k] == "[":
                        bracket_scan += 1
                    elif code_only[k] == "]":
                        bracket_scan -= 1
                    k += 1
                if (
                    bracket_scan == 0
                    and not is_inner
                    and not test_depths
                    and not pending_test
                    and attr_predicate(code_only[j + 1 : k - 1])
                ):
                    cur_delim = (brace_depth, paren_depth, bracket_depth)
                    in_generic = bool(angle_stack and angle_stack[-1] == cur_delim)
                    pending_test = True
                    pending_depth = (brace_depth, paren_depth, bracket_depth, len(angle_stack))
                    pending_allows_comma = _pending_allows_comma(
                        code_only, k, in_generic=in_generic
                    )
                if test_depths or pending_test:
                    mask[i:k] = b"\x01" * (k - i)
                i = k
                continue

        if ch == "{":
            if (
                pending_test
                and (brace_depth, paren_depth, bracket_depth, len(angle_stack)) == pending_depth
            ):
                test_depths.append(brace_depth)
                pending_test = False
            if test_depths or pending_test:
                mask[i] = 1
            brace_depth += 1
            i += 1
            continue

        if ch == "}":
            brace_depth = max(0, brace_depth - 1)
            if pending_test and brace_depth < pending_depth[0]:
                pending_test = False
            if test_depths or pending_test:
                mask[i] = 1
            while test_depths and test_depths[-1] == brace_depth:
                test_depths.pop()
            i += 1
            continue

        if ch == "(":
            if test_depths or pending_test:
                mask[i] = 1
            paren_depth += 1
            i += 1
            continue

        if ch == ")":
            paren_depth = max(0, paren_depth - 1)
            if pending_test and paren_depth < pending_depth[1]:
                pending_test = False
            if test_depths or pending_test:
                mask[i] = 1
            i += 1
            continue

        if ch == "[":
            if test_depths or pending_test:
                mask[i] = 1
            bracket_depth += 1
            i += 1
            continue

        if ch == "]":
            bracket_depth = max(0, bracket_depth - 1)
            if pending_test and bracket_depth < pending_depth[2]:
                pending_test = False
            if test_depths or pending_test:
                mask[i] = 1
            i += 1
            continue

        if ch == "<" and i in angle_opens:
            if test_depths or pending_test:
                mask[i] = 1
            angle_stack.append((brace_depth, paren_depth, bracket_depth))
            i += 1
            continue

        if ch == ">" and i in angle_closes:
            if angle_stack:
                angle_stack.pop()
            if pending_test and len(angle_stack) < pending_depth[3]:
                pending_test = False
            if test_depths or pending_test:
                mask[i] = 1
            i += 1
            continue

        if ch == ";":
            if test_depths or pending_test:
                mask[i] = 1
            if (
                pending_test
                and (brace_depth, paren_depth, bracket_depth, len(angle_stack)) == pending_depth
            ):
                pending_test = False
            i += 1
            continue

        if ch == ",":
            if test_depths or pending_test:
                mask[i] = 1
            if (
                pending_test
                and pending_allows_comma
                and (brace_depth, paren_depth, bracket_depth, len(angle_stack)) == pending_depth
            ):
                pending_test = False
            i += 1
            continue

        if test_depths or pending_test:
            mask[i] = 1
        i += 1

    return mask


def scan_rust(raw: str, whole_file_is_test: bool = False) -> RustScan:
    """Lex Rust source while preserving exact 1-to-1 character offsets."""
    n = len(raw)
    code_only = [" "] * n
    code_with_strings = [" "] * n
    string_chunks: list[tuple[int, str]] = []
    raw_line_comments: list[tuple[int, str]] = []
    i = 0
    block_depth = 0

    while i < n:
        ch = raw[i]
        if block_depth > 0:
            if ch == "/" and i + 1 < n and raw[i + 1] == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and i + 1 < n and raw[i + 1] == "/":
                block_depth -= 1
                i += 2
            else:
                if ch == "\n":
                    code_only[i] = "\n"
                    code_with_strings[i] = "\n"
                i += 1
            continue

        if ch == "/" and i + 1 < n and raw[i + 1] == "/":
            nl = raw.find("\n", i + 2)
            is_doc = i + 2 < n and raw[i + 2] in ("/", "!")
            if nl == -1:
                if not is_doc:
                    raw_line_comments.append((i, raw[i:].rstrip("\r")))
                break
            if not is_doc:
                raw_line_comments.append((i, raw[i:nl].rstrip("\r")))
            code_only[nl] = "\n"
            code_with_strings[nl] = "\n"
            i = nl + 1
            continue

        if ch == "/" and i + 1 < n and raw[i + 1] == "*":
            block_depth = 1
            i += 2
            continue

        if ch in ("r", "b", "c"):
            raw_span = _try_raw_string(raw, i)
            if raw_span is not None:
                _, end = raw_span
                for k in range(i, end):
                    code_with_strings[k] = raw[k]
                    if raw[k] == "\n":
                        code_only[k] = "\n"
                _record_string_chunks(raw, i, end, string_chunks)
                i = end
                continue
            if (
                ch in ("b", "c")
                and i + 1 < n
                and raw[i + 1] == '"'
                and (i == 0 or not _is_ident_char(raw[i - 1]))
            ):
                code_with_strings[i] = ch
                code_with_strings[i + 1] = '"'
                start = i
                i += 2
                while i < n:
                    c = raw[i]
                    code_with_strings[i] = c
                    if c == "\n":
                        code_only[i] = "\n"
                    elif c == "\\" and i + 1 < n:
                        i += 1
                        code_with_strings[i] = raw[i]
                        if raw[i] == "\n":
                            code_only[i] = "\n"
                    elif c == '"':
                        i += 1
                        break
                    i += 1
                _record_string_chunks(raw, start, i, string_chunks)
                continue
            if (
                ch == "b"
                and i + 1 < n
                and raw[i + 1] == "'"
                and (i == 0 or not _is_ident_char(raw[i - 1]))
            ):
                char_end = _try_char_literal(raw, i + 1)
                if char_end is not None:
                    for k in range(i, char_end):
                        code_with_strings[k] = raw[k]
                        if raw[k] == "\n":
                            code_only[k] = "\n"
                    i = char_end
                    continue

        if ch == '"':
            start = i
            code_with_strings[i] = '"'
            i += 1
            while i < n:
                c = raw[i]
                code_with_strings[i] = c
                if c == "\n":
                    code_only[i] = "\n"
                elif c == "\\" and i + 1 < n:
                    i += 1
                    code_with_strings[i] = raw[i]
                    if raw[i] == "\n":
                        code_only[i] = "\n"
                elif c == '"':
                    i += 1
                    break
                i += 1
            _record_string_chunks(raw, start, i, string_chunks)
            continue

        if ch == "'":
            char_end = _try_char_literal(raw, i)
            if char_end is not None:
                for k in range(i, char_end):
                    code_with_strings[k] = raw[k]
                    if raw[k] == "\n":
                        code_only[k] = "\n"
                i = char_end
                continue

        code_only[i] = ch
        code_with_strings[i] = ch
        i += 1

    code_only_str = "".join(code_only)
    code_with_strings_str = "".join(code_with_strings)
    line_starts = _compute_line_starts(raw)
    line_comments = {
        bisect.bisect_right(line_starts, off) - 1: comment
        for off, comment in raw_line_comments
    }
    return RustScan(
        raw=raw,
        lines=_split_lf_lines(raw),
        line_starts=line_starts,
        code_only=code_only_str,
        code_with_strings=code_with_strings_str,
        string_chunks=string_chunks,
        is_test=_compute_test_mask(code_only_str, whole_file_is_test),
        line_comments=line_comments,
    )


def _is_generated_rust(path: Path, text: str) -> bool:
    if path.name == "generated.rs" or path.name.endswith(".generated.rs"):
        return True
    for idx, line in enumerate(_split_lf_lines(text)[:5]):
        if idx == 0 and line.startswith("\ufeff"):
            line = line[1:]
        stripped = line.lstrip()
        if not stripped:
            continue
        if not stripped.startswith("//"):
            break
        if stripped.startswith(GENERATED_MARKERS):
            return True
    return False


def _is_binary_file(path: Path) -> bool:
    if path.suffix.lower() in BINARY_EXTENSIONS:
        return True
    try:
        with path.open("rb") as fh:
            sample = fh.read(4096)
    except OSError:
        return True
    return b"\x00" in sample


def _is_real_dir(path: Path) -> bool:
    try:
        return stat.S_ISDIR(os.lstat(path).st_mode)
    except OSError:
        return False


def _is_real_file(path: Path) -> bool:
    try:
        return stat.S_ISREG(os.lstat(path).st_mode)
    except OSError:
        return False


def _should_skip_dir(dir_path: Path, root: Path) -> bool:
    name = dir_path.name
    try:
        rel_parts = dir_path.relative_to(root).parts
    except ValueError:
        return name in SKIP_DIRS
    if name in SKIP_DIRS:
        # Inside `crates/<crate>/src/`, keep valid Rust module names like `target`/`node_modules`.
        if len(rel_parts) >= 4 and rel_parts[0] == "crates" and rel_parts[2] == "src":
            return name not in ("target", "node_modules")
        return True
    if name in ROOT_SKIP_DIRS:
        if len(rel_parts) == 1:
            return True
        if len(rel_parts) == 3 and rel_parts[0] == "crates":
            return True
    return False


def _iter_files(base: Path, root: Path | None = None) -> Iterable[Path]:
    if not _is_real_dir(base):
        return
    base_root = root if root is not None else base
    for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
        dir_path = Path(dirpath)
        dirnames[:] = sorted(
            d
            for d in dirnames
            if not _should_skip_dir(dir_path / d, base_root) and _is_real_dir(dir_path / d)
        )
        for name in sorted(filenames):
            candidate = dir_path / name
            if _is_real_file(candidate):
                yield candidate


def _check_annotation(
    lines: list[str],
    line_no: int,
    pattern: re.Pattern[str],
    require_reason: bool = True,
    line_comments: dict[int, str] | None = None,
    allow_blank_lines: bool = True,
) -> tuple[bool, bool]:
    """Return (has_valid_annotation, has_missing_reason) for 1-based line_no."""
    indices = [line_no - 1]
    prev = line_no - 2
    if allow_blank_lines:
        while prev >= 0 and not lines[prev].strip():
            prev -= 1
    while prev >= 0:
        stripped = lines[prev].lstrip()
        if not stripped.startswith("//") or stripped.startswith(("///", "//!")):
            break
        indices.append(prev)
        prev -= 1

    missing_reason = False
    for idx in indices:
        haystack = line_comments.get(idx) if line_comments is not None else lines[idx]
        if haystack is None:
            continue
        m = pattern.search(haystack)
        if m:
            if not require_reason:
                return (True, False)
            reason = (m.group(1) or "").strip()
            if reason:
                return (True, False)
            missing_reason = True
    return (False, missing_reason)


def _has_preceding_safety(lines: list[str], line_no: int) -> bool:
    """Require a non-empty `// SAFETY:` line in contiguous preceding comments."""
    idx = line_no - 2
    while idx >= 0:
        stripped = lines[idx].lstrip()
        if not stripped.startswith("//") or stripped.startswith(("///", "//!")):
            return False
        if SAFETY_RE.search(stripped):
            return True
        idx -= 1
    return False


def _extract_subtokens(text: str) -> list[str]:
    tokens: list[str] = []
    for chunk in SUBTOKEN_SPLIT_RE.split(text):
        if not chunk:
            continue
        for part in CAMEL_SPLIT_RE.split(chunk):
            if part:
                tokens.append(part.lower())
    return tokens


def _matches_overlay(text: str) -> str | None:
    tokens = _extract_subtokens(text)
    for tok in tokens:
        if tok in OVERLAY_TOKENS:
            return tok
        for suffix in OVERLAY_SUFFIXES:
            if tok.endswith(suffix) and len(tok) > len(suffix):
                return tok
    for i in range(len(tokens) - 1):
        pair = (tokens[i], tokens[i + 1])
        if pair in OVERLAY_BIGRAMS:
            return f"{pair[0]}_{pair[1]}"
    return None


def _preceding_ident(code_only: str, pos: int) -> str:
    i = pos - 1
    while i >= 0 and code_only[i].isspace():
        i -= 1
    end = i + 1
    while i >= 0 and _is_ident_char(code_only[i]):
        i -= 1
    return code_only[i + 1 : end]


def _delim_header(code_only: str, pos: int) -> str:
    """Extract the header immediately preceding an opening delimiter at `pos`."""
    start = max(0, pos - 240)
    i = pos - 1
    depth = 0
    while i >= start:
        ch = code_only[i]
        if ch in ")]":
            depth += 1
        elif ch in "([":
            if depth == 0:
                break
            depth -= 1
        elif depth == 0 and ch in ";{}":
            break
        i -= 1
    return code_only[i + 1 : pos]


def _enclosing_stack(code_only: str, target: int) -> list[tuple[str, int]]:
    stack: list[tuple[str, int]] = []
    pairs = {")": "(", "}": "{", "]": "["}
    for i in range(target):
        ch = code_only[i]
        if ch in "({[":
            stack.append((ch, i))
        elif ch in ")}]":
            want = pairs[ch]
            if stack and stack[-1][0] == want:
                stack.pop()
    return stack


def _find_matching_close(code_only: str, open_pos: int) -> int:
    opener = code_only[open_pos]
    closer = {"(": ")", "{": "}", "[": "]"}[opener]
    depth = 1
    i = open_pos + 1
    n = len(code_only)
    while i < n and depth > 0:
        ch = code_only[i]
        if ch == opener:
            depth += 1
        elif ch == closer:
            depth -= 1
        i += 1
    return i


def _local_expr_slice(code_only: str, pos: int, stack: list[tuple[str, int]]) -> tuple[int, int]:
    """Return the statement/argument span directly containing `pos`."""
    bound_left = stack[-1][1] + 1 if stack else 0
    bound_right = _find_matching_close(code_only, stack[-1][1]) - 1 if stack else len(code_only)

    depth = 0
    left = pos
    while left > bound_left:
        left -= 1
        ch = code_only[left]
        if ch in ")]}":
            depth += 1
        elif ch in "([{":
            if depth == 0:
                left += 1
                break
            depth -= 1
        elif depth == 0 and ch in ";,":
            left += 1
            break

    depth = 0
    right = pos
    while right < bound_right:
        ch = code_only[right]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                break
            depth -= 1
        elif depth == 0 and ch in ";,":
            break
        right += 1

    return (left, right)


def _var_wrapped_in_deferred(code_only: str, var_name: str, start: int, end: int) -> bool:
    """Return True if `var_name` is passed inside a `deferred(...)` call in [start, end)."""
    var_re = re.compile(rf"\b{re.escape(var_name)}\b")
    for m in re.finditer(r"\b(?:deferred|deferred_layer)\s*\(", code_only[start:end]):
        open_pos = start + m.end() - 1
        close_pos = min(end, _find_matching_close(code_only, open_pos))
        if var_re.search(code_only[open_pos + 1 : close_pos]):
            return True
    return False


def _is_wrapped_in_deferred(
    code_only: str,
    expr_left: int,
    expr_right: int,
    stack: list[tuple[str, int]],
) -> bool:
    for delim, pos in reversed(stack):
        if delim == "(" and _preceding_ident(code_only, pos) in ("deferred", "deferred_layer"):
            return True

    # Also allow `let menu = div().absolute()...; deferred(menu)` in the same block.
    let_match = LET_BIND_RE.match(code_only[expr_left:expr_right].lstrip())
    if let_match:
        var_name = let_match.group(1)
        block_end = len(code_only)
        for delim, pos in reversed(stack):
            if delim == "{":
                block_end = _find_matching_close(code_only, pos) - 1
                break
        if _var_wrapped_in_deferred(code_only, var_name, expr_right, block_end):
            return True
    return False


def _overlay_context_reason(
    scan: RustScan,
    expr_left: int,
    expr_right: int,
    stack: list[tuple[str, int]],
) -> str | None:
    expr_text = scan.code_with_strings[expr_left:expr_right]
    hit = _matches_overlay(expr_text)
    if hit:
        return f"expression references '{hit}'"

    for delim, pos in reversed(stack):
        if delim == "{":
            header = _delim_header(scan.code_only, pos)
            if FN_OR_IMPL_RE.search(header):
                hit = _matches_overlay(header)
                if hit:
                    return f"enclosing block header references '{hit}'"
        elif delim == "(":
            callee = _preceding_ident(scan.code_only, pos)
            if callee in ("when", "when_some", "when_none"):
                cond_end = scan.code_only.find(",", pos + 1, min(len(scan.code_only), pos + 160))
                if cond_end == -1:
                    cond_end = min(len(scan.code_only), pos + 120)
                hit = _matches_overlay(scan.code_only[pos + 1 : cond_end])
                if hit:
                    return f"enclosing `{callee}` condition references '{hit}'"
    return None


def _check_r1(
    scan: RustScan,
    rel: str,
    crate_name: str,
    config: GateConfig,
    findings: list[Finding],
    allow_absolute_counter: list[int],
) -> None:
    if crate_name not in UI_CRATES:
        return
    for m in ABSOLUTE_CALL_RE.finditer(scan.code_only):
        offset = m.start()
        if "R1" in TEST_EXEMPT_RULES and scan.is_test[offset]:
            continue
        line_no = scan.offset_to_line(offset)
        stack = _enclosing_stack(scan.code_only, offset)
        expr_left, expr_right = _local_expr_slice(scan.code_only, offset, stack)
        if _is_wrapped_in_deferred(scan.code_only, expr_left, expr_right, stack):
            continue

        allowed, missing_reason = _check_annotation(
            scan.lines, line_no, ALLOW_ABSOLUTE_RE, line_comments=scan.line_comments
        )
        if allowed:
            allow_absolute_counter[0] += 1
            if allow_absolute_counter[0] > config.allow_absolute_max:
                findings.append(
                    Finding(
                        rule="R1",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=(
                            f"wings:allow-absolute cap exceeded "
                            f"({allow_absolute_counter[0]}/{config.allow_absolute_max} repo-wide)"
                        ),
                    )
                )
            continue

        suffix = " (annotation missing non-empty reason)" if missing_reason else ""
        reason = _overlay_context_reason(scan, expr_left, expr_right, stack)
        if reason is not None:
            findings.append(
                Finding(
                    rule="R1",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message=(
                        f"`.absolute()` on floating overlay ({reason}) must be wrapped in "
                        f"`deferred(...)` or annotated with `// wings:allow-absolute: <reason>`{suffix}"
                    ),
                )
            )
        else:
            findings.append(
                Finding(
                    rule="R1",
                    severity="WARNING",
                    file=rel,
                    line=line_no,
                    message=(
                        f"`.absolute()` without `deferred(...)` or "
                        f"`// wings:allow-absolute: <reason>`{suffix}"
                    ),
                )
            )


_STD_NET_PREV_KEYWORDS: frozenset[str] = frozenset(
    {
        "as",
        "break",
        "const",
        "dyn",
        "else",
        "for",
        "if",
        "impl",
        "in",
        "let",
        "match",
        "move",
        "mut",
        "ref",
        "return",
        "use",
        "where",
        "while",
        "yield",
    }
)


def _is_std_net_qualified(code_only: str, offset: int) -> bool:
    """Return True if `offset` is immediately preceded by root-anchored `::std::net::`."""

    def skip_ws_back(pos: int) -> int:
        while pos > 0 and code_only[pos - 1].isspace():
            pos -= 1
        return pos

    def take_back(pos: int, literal: str) -> int | None:
        pos = skip_ws_back(pos)
        start = pos - len(literal)
        if start < 0 or code_only[start:pos] != literal:
            return None
        return start

    pos = take_back(offset, "::")
    if pos is None:
        return False
    pos = take_back(pos, "net")
    if pos is None:
        return False
    pos = take_back(pos, "::")
    if pos is None:
        return False
    pos = take_back(pos, "std")
    if pos is None:
        return False
    if pos > 0 and (_is_ident_char(code_only[pos - 1]) or code_only[pos - 1] == "#"):
        return False
    prev = skip_ws_back(pos)
    if prev < 2 or code_only[prev - 2 : prev] != "::":
        return False
    if prev >= 3 and code_only[prev - 3] == ":":
        return False
    # Require root-anchored `::std::net::`; reject `foo::std::net::`, `crate::std::net::`,
    # `self::std::net::`, `super::std::net::`, `r#use::std::net::`, or `<T>::std::net::`.
    before = skip_ws_back(prev - 2)
    if before == 0:
        return True
    ch = code_only[before - 1]
    if before >= 2 and code_only[before - 2 : before] == "::":
        return False
    if ch == ">" and not (before >= 2 and code_only[before - 2] in ("-", "=")):
        return False
    if _is_ident_char(ch):
        kw_start = before - 1
        while kw_start > 0 and _is_ident_char(code_only[kw_start - 1]):
            kw_start -= 1
        if kw_start >= 2 and code_only[kw_start - 2 : kw_start] == "r#":
            return False
        return code_only[kw_start:before] in _STD_NET_PREV_KEYWORDS
    return ch not in (")", "]", "}", ".")


def _check_r2_rust(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    if crate_name in PROTOCOL_CRATES:
        return
    strict_test_mask: bytearray | None = None
    for m in TRANSPORT_RE.finditer(scan.code_only):
        token = re.sub(r"\s+", "", m.group(0))
        if token == "transport::start" and crate_name == "wings-app":
            # Sole composition root; delegates socket ownership to `wings-protocol`.
            continue
        offset = m.start()
        line_no = scan.offset_to_line(offset)
        in_app_test = False
        if crate_name == "wings-app" and token == "TcpStream":
            if strict_test_mask is None:
                strict_test_mask = _compute_test_mask(
                    scan.code_only, False, attr_predicate=_is_strict_test_attr
                )
            in_app_test = bool(strict_test_mask[offset]) and _is_std_net_qualified(
                scan.code_only, offset
            )
        if (
            crate_name in LOOPBACK_CRATES and LOOPBACK_PERMITTED_RE.fullmatch(token)
        ) or in_app_test:
            ok, _ = _check_annotation(
                scan.lines,
                line_no,
                LOOPBACK_ONLY_RE,
                require_reason=False,
                line_comments=scan.line_comments,
                allow_blank_lines=not in_app_test,
            )
            if ok:
                continue
            scope = f"`{crate_name}` tests" if in_app_test else f"`{crate_name}`"
            findings.append(
                Finding(
                    rule="R2",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message=f"`{token}` in {scope} requires `// wings:loopback-only` annotation",
                )
            )
            continue
        findings.append(
            Finding(
                rule="R2",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=f"transport reference `{token}` is forbidden outside `wings-protocol`",
            )
        )


def _check_r3(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    if crate_name not in UI_CRATES:
        return
    for m in RGB_HEX_CALL_RE.finditer(scan.code_only):
        offset = m.start()
        if "R3" in TEST_EXEMPT_RULES and scan.is_test[offset]:
            continue
        line_no = scan.offset_to_line(offset)
        allowed, missing_reason = _check_annotation(
            scan.lines, line_no, ALLOW_COLOR_RE, line_comments=scan.line_comments
        )
        if allowed:
            continue
        suffix = " (annotation missing non-empty reason)" if missing_reason else ""
        findings.append(
            Finding(
                rule="R3",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=(
                    f"hardcoded color call `{m.group(0)})` in UI crate; use design tokens "
                    f"or `// wings:allow-color: <reason>`{suffix}"
                ),
            )
        )

    for chunk_offset, chunk in scan.string_chunks:
        for m in HEX_COLOR_RE.finditer(chunk):
            offset = chunk_offset + m.start()
            if "R3" in TEST_EXEMPT_RULES and scan.is_test[offset]:
                continue
            line_no = scan.offset_to_line(offset)
            allowed, missing_reason = _check_annotation(
                scan.lines, line_no, ALLOW_COLOR_RE, line_comments=scan.line_comments
            )
            if allowed:
                continue
            suffix = " (annotation missing non-empty reason)" if missing_reason else ""
            findings.append(
                Finding(
                    rule="R3",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message=(
                        f"hardcoded hex color `{m.group(0)}` in UI crate; use design tokens "
                        f"or `// wings:allow-color: <reason>`{suffix}"
                    ),
                )
            )


def _check_r4(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    if crate_name not in UI_CRATES:
        return
    for m in INCLUDE_SVG_RE.finditer(scan.code_with_strings):
        offset = m.start()
        if "R4" in TEST_EXEMPT_RULES and scan.is_test[offset]:
            continue
        line_no = scan.offset_to_line(offset)
        findings.append(
            Finding(
                rule="R4",
                severity="ERROR",
                file=rel,
                line=line_no,
                message="hardcoded SVG include in UI crate; use `wings_icons::*` instead",
            )
        )

    for chunk_offset, chunk in scan.string_chunks:
        for m in INLINE_SVG_RE.finditer(chunk):
            offset = chunk_offset + m.start()
            if "R4" in TEST_EXEMPT_RULES and scan.is_test[offset]:
                continue
            line_no = scan.offset_to_line(offset)
            findings.append(
                Finding(
                    rule="R4",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="inline `<svg` literal in UI crate; use `wings_icons::*` instead",
                )
            )


def _split_top_level_commas(text: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    start = 0
    for i, ch in enumerate(text):
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    parts.append(text[start:])
    return parts


def _attr_has_lint_suppression(body: str) -> bool:
    """Return True if an attribute body is `allow(...)`, `expect(...)`, or `cfg_attr` wrapping one."""
    trimmed = body.strip()
    if _DIRECT_LINT_RE.match(trimmed):
        return True
    m = _CFG_ATTR_HEAD_RE.match(trimmed)
    if not m:
        return False
    open_paren = m.end() - 1
    close_paren = _find_matching_close(trimmed, open_paren)
    inner_end = (
        close_paren - 1
        if close_paren > open_paren + 1 and trimmed[close_paren - 1] == ")"
        else close_paren
    )
    args = _split_top_level_commas(trimmed[open_paren + 1 : inner_end])
    # First argument is the configuration predicate; remaining arguments are attributes.
    return any(_attr_has_lint_suppression(arg) for arg in args[1:])


def _check_r5(scan: RustScan, rel: str, config: GateConfig, findings: list[Finding]) -> None:
    for m in LINT_ATTR_RE.finditer(scan.code_only):
        open_bracket = scan.code_only.index("[", m.start())
        close_bracket = _find_matching_close(scan.code_only, open_bracket)
        body_end = (
            close_bracket - 1
            if close_bracket > open_bracket + 1 and scan.code_only[close_bracket - 1] == "]"
            else close_bracket
        )
        if not _attr_has_lint_suppression(scan.code_only[open_bracket + 1 : body_end]):
            continue
        line_no = scan.offset_to_line(m.start())
        if rel in config.allow_lint_files:
            allowed, missing_reason = _check_annotation(
                scan.lines, line_no, ALLOW_LINT_RE, line_comments=scan.line_comments
            )
            if allowed:
                continue
            suffix = " (annotation missing non-empty reason)" if missing_reason else ""
            findings.append(
                Finding(
                    rule="R5",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message=(
                        f"lint suppression in allowlisted file requires "
                        f"`// wings:allow-lint: <reason>`{suffix}"
                    ),
                )
            )
            continue
        findings.append(
            Finding(
                rule="R5",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=(
                    "lint suppression (`allow`/`expect`, including via `cfg_attr`) "
                    "is forbidden outside allowlisted file"
                ),
            )
        )


def _check_r6(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    for m in UNSAFE_KW_RE.finditer(scan.code_only):
        line_no = scan.offset_to_line(m.start())
        if crate_name not in UNSAFE_ALLOWED_CRATES:
            findings.append(
                Finding(
                    rule="R6",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="`unsafe` is forbidden outside `wings-webview` and `wings-platform`",
                )
            )
        elif not _has_preceding_safety(scan.lines, line_no):
            findings.append(
                Finding(
                    rule="R6",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="`unsafe` requires a non-empty `// SAFETY:` comment on the preceding line",
                )
            )


def _check_r7(scan: RustScan, rel: str, config: GateConfig, findings: list[Finding]) -> None:
    line_count = len(scan.lines)
    if line_count > config.file_size_error:
        findings.append(
            Finding(
                rule="R7",
                severity="ERROR",
                file=rel,
                line=line_count,
                message=f"file has {line_count} lines (error cap: {config.file_size_error})",
            )
        )
    elif line_count > config.file_size_warn:
        findings.append(
            Finding(
                rule="R7",
                severity="WARNING",
                file=rel,
                line=line_count,
                message=(
                    f"file has {line_count} lines "
                    f"(warn threshold: {config.file_size_warn}, error cap: {config.file_size_error})"
                ),
            )
        )


def _is_allowed_ipv4(raw_ip: str) -> bool:
    if raw_ip in ALLOWED_IPV4_EXACT:
        return True
    try:
        addr = ipaddress.IPv4Address(raw_ip)
    except ValueError:
        return True  # Not a valid IPv4 literal (e.g. octet > 255 or leading zeros).
    return any(addr in net for net in ALLOWED_IPV4_NETS)


def _compile_privacy_regex(entries: Iterable[str]) -> re.Pattern[str] | None:
    parts: list[str] = []
    cleaned = sorted({e.strip() for e in entries if e.strip()}, key=len, reverse=True)
    for item in cleaned:
        esc = re.escape(item)
        prefix = r"(?<![A-Za-z0-9])" if item[0].isalnum() else ""
        suffix = r"(?![A-Za-z0-9])" if item[-1].isalnum() else ""
        parts.append(f"{prefix}{esc}{suffix}")
    if not parts:
        return None
    return re.compile("|".join(parts), re.IGNORECASE)


def _check_r8_text(
    text: str,
    rel: str,
    findings: list[Finding],
    privacy_re: re.Pattern[str] | None = None,
) -> None:
    # Packed SVG path coordinates (dotted number runs) are indistinguishable from IPv4 literals.
    check_ipv4 = not rel.lower().endswith(".svg")
    for line_no, line in enumerate(text.splitlines(), start=1):
        hermes_home_hit = bool(HOME_HERMES_RE.search(line))
        if hermes_home_hit:
            findings.append(
                Finding(
                    rule="R8",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="hardcoded user home config path; use `~` or `$HOME` placeholder",
                )
            )
        else:
            for m in HOME_PATH_RE.finditer(line):
                user = (m.group(1) or m.group(2)).rstrip(".")
                if user and user.lower() not in ALLOWED_PLACEHOLDER_USERS:
                    findings.append(
                        Finding(
                            rule="R8",
                            severity="ERROR",
                            file=rel,
                            line=line_no,
                            message="hardcoded personal home path; use `~`, `$HOME`, or a placeholder username",
                        )
                    )
                    break
        if NOREPLY_EMAIL_RE.search(line):
            findings.append(
                Finding(
                    rule="R8",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="hardcoded noreply email address",
                )
            )
        flagged_hosts: set[str] = set()
        for m in URL_HOST_RE.finditer(line):
            host = m.group(1).lower()
            if any(host.endswith(suf) for suf in PRIVATE_HOST_SUFFIXES) and host not in flagged_hosts:
                flagged_hosts.add(host)
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message="hardcoded private or tunnel URL host; use a reserved `.example`/`.test` name",
                    )
                )
        for m in BARE_PRIVATE_HOST_RE.finditer(line):
            host = m.group(1).lower()
            if host not in flagged_hosts:
                flagged_hosts.add(host)
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message="hardcoded private or tunnel hostname; use a reserved `.example`/`.test` name",
                    )
                )
        if privacy_re is not None and privacy_re.search(line):
            findings.append(
                Finding(
                    rule="R8",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="matched entry from privacy denylist",
                )
            )
        for m in IPV4_RE.finditer(line) if check_ipv4 else ():
            ip_str = m.group(1)
            if not _is_allowed_ipv4(ip_str):
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=(
                            f"hardcoded non-loopback IPv4 literal `{ip_str}` "
                            f"(use loopback or RFC 5737 documentation ranges)"
                        ),
                    )
                )
        for kind, pattern in SECRET_PATTERNS:
            if pattern.search(line):
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=f"possible secret token detected ({kind})",
                    )
                )


def _find_toml_dep_line(lines: list[str], dep_key: str) -> int:
    pat = re.compile(rf"^\s*['\"]?{re.escape(dep_key)}['\"]?\s*=")
    for idx, line in enumerate(lines, start=1):
        if pat.match(line):
            return idx
    return 1


def _find_toml_lints_line(lines: list[str]) -> int:
    pat = re.compile(r"^\s*(?:\[\s*lints(?:\s*[\.\]]|$)|['\"]?lints['\"]?\s*=)")
    for idx, line in enumerate(lines, start=1):
        if pat.match(line):
            return idx
    return 1


def _lint_level(value: object) -> str | None:
    if isinstance(value, str):
        return value
    if (
        isinstance(value, dict)
        and set(value.keys()).issubset({"level", "priority"})
        and isinstance(value.get("level"), str)
    ):
        return value["level"]
    return None


def _check_cargo_lints(
    data: dict[str, object],
    lines: list[str],
    rel: str,
    crate_dash: str,
    findings: list[Finding],
) -> None:
    lints = data.get("lints")
    if lints is None:
        findings.append(
            Finding(
                rule="R5",
                severity="ERROR",
                file=rel,
                line=1,
                message=(
                    f"crate `{crate_dash}` is missing `[lints]` "
                    f"(use `workspace = true` or, for FFI crates, `unsafe_code = \"allow\"` "
                    f"with `warnings = \"deny\"`)"
                ),
            )
        )
        return

    line_no = _find_toml_lints_line(lines)
    if isinstance(lints, dict) and lints.get("workspace") is True and len(lints) == 1:
        return

    if crate_dash in UNSAFE_ALLOWED_CRATES and isinstance(lints, dict):
        rust_lints = lints.get("rust")
        if (
            set(lints.keys()) == {"rust"}
            and isinstance(rust_lints, dict)
            and set(rust_lints.keys()).issubset({"unsafe_code", "warnings"})
            and _lint_level(rust_lints.get("warnings")) in ("deny", "forbid")
            and (
                "unsafe_code" not in rust_lints
                or _lint_level(rust_lints["unsafe_code"]) in _LINT_LEVELS
            )
        ):
            return
        findings.append(
            Finding(
                rule="R5",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=(
                    f"FFI crate `{crate_dash}` `[lints]` must be `workspace = true` or "
                    f"`[lints.rust]` containing only `unsafe_code` and `warnings = \"deny\"`"
                ),
            )
        )
        return

    findings.append(
        Finding(
            rule="R5",
            severity="ERROR",
            file=rel,
            line=line_no,
            message=(
                f"crate `{crate_dash}` must set `[lints] workspace = true` "
                f"(per-crate overrides are forbidden; `unsafe_code = \"allow\"` is only "
                f"permitted in `wings-platform` and `wings-webview`)"
            ),
        )
    )


def _iter_cargo_deps(data: dict[str, object]) -> Iterable[tuple[str, str, str]]:
    """Yield (section_name, dep_key, package_name) from a parsed Cargo.toml."""
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = data.get(section)
        if isinstance(table, dict):
            for key, val in table.items():
                pkg = val.get("package", key) if isinstance(val, dict) else key
                yield (section, str(key), str(pkg))

    target_table = data.get("target")
    if isinstance(target_table, dict):
        for cfg_name, cfg_val in target_table.items():
            if not isinstance(cfg_val, dict):
                continue
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                table = cfg_val.get(section)
                if isinstance(table, dict):
                    full_section = f"target.{cfg_name}.{section}"
                    for key, val in table.items():
                        pkg = val.get("package", key) if isinstance(val, dict) else key
                        yield (full_section, str(key), str(pkg))


def _check_cargo_manifests(root: Path, findings: list[Finding], scanned_paths: set[Path]) -> None:
    crates_dir = root / "crates"
    if not _is_real_dir(crates_dir):
        return
    try:
        crate_entries = sorted(crates_dir.iterdir())
    except OSError:
        return
    for entry in crate_entries:
        if not _is_real_dir(entry):
            continue
        manifest = entry / "Cargo.toml"
        if not _is_real_file(manifest):
            continue
        scanned_paths.add(manifest)
        rel = manifest.relative_to(root).as_posix()
        dir_crate = manifest.parent.name
        try:
            text = manifest.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            findings.append(
                Finding("R9", "ERROR", rel, 1, f"failed to read manifest: {exc}")
            )
            continue
        lines = text.splitlines()
        try:
            data = tomllib.loads(text)
        except tomllib.TOMLDecodeError as exc:
            findings.append(
                Finding("R9", "ERROR", rel, 1, f"invalid Cargo.toml: {exc}")
            )
            continue

        pkg_table = data.get("package")
        crate_name = dir_crate
        if isinstance(pkg_table, dict) and isinstance(pkg_table.get("name"), str):
            crate_name = pkg_table["name"]
        crate_dash = crate_name.replace("_", "-")

        # R5: enforce workspace lint inheritance (only FFI crates may allow unsafe_code).
        _check_cargo_lints(data, lines, rel, crate_dash, findings)

        for section, dep_key, dep_pkg in _iter_cargo_deps(data):
            dep_dash = dep_pkg.replace("_", "-")
            dep_under = dep_pkg.replace("-", "_")
            key_dash = dep_key.replace("_", "-")
            line_no = _find_toml_dep_line(lines, dep_key)

            # R2: only wings-protocol may depend on transport crates (hyper also allowed in loopback crates).
            matched_deps = {
                name for name in (dep_dash, dep_under, key_dash) if name in TRANSPORT_CARGO_DEPS
            }
            if crate_dash != "wings-protocol" and matched_deps:
                if not (crate_dash in LOOPBACK_CRATES and matched_deps <= LOOPBACK_CARGO_DEPS):
                    findings.append(
                        Finding(
                            rule="R2",
                            severity="ERROR",
                            file=rel,
                            line=line_no,
                            message=(
                                f"dependency `{dep_pkg}` in `[{section}]` is only allowed "
                                f"in `wings-protocol`"
                            ),
                        )
                    )

            # R9(a): wings-protocol must not depend on gpui or gpui_*.
            if crate_dash == "wings-protocol" and (
                dep_under == "gpui" or dep_under.startswith("gpui_")
            ):
                findings.append(
                    Finding(
                        rule="R9",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=(
                            f"`wings-protocol` must not depend on `{dep_pkg}` (in `[{section}]`)"
                        ),
                    )
                )

            # R9(b): UI leaf crates must not depend on each other laterally.
            if (
                crate_dash in UI_LEAF_CRATES
                and dep_dash in UI_LEAF_CRATES
                and dep_dash != crate_dash
            ):
                findings.append(
                    Finding(
                        rule="R9",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=(
                            f"UI leaf crate `{crate_dash}` must not depend laterally "
                            f"on `{dep_dash}` (in `[{section}]`)"
                        ),
                    )
                )

            # R9(c): no crate may depend on wings-app.
            if dep_dash == "wings-app":
                findings.append(
                    Finding(
                        rule="R9",
                        severity="ERROR",
                        file=rel,
                        line=line_no,
                        message=f"crate `{crate_dash}` must not depend on `wings-app` (in `[{section}]`)",
                    )
                )


def _compile_external_regex(names: Iterable[str]) -> re.Pattern[str] | None:
    cleaned = [n.strip() for n in names if n.strip()]
    if not cleaned:
        return None
    cleaned.sort(key=len, reverse=True)
    joined = "|".join(re.escape(n) for n in cleaned)
    return re.compile(rf"(?<![A-Za-z0-9])(?:{joined})(?![A-Za-z0-9])", re.IGNORECASE)


def _check_r10_text(
    text: str, rel: str, path: Path, pattern: re.Pattern[str] | None, findings: list[Finding]
) -> None:
    if pattern is None:
        return
    if path.name in R10_SKIP_NAMES or "tests" in path.parts[:-1]:
        return
    for line_no, line in enumerate(text.splitlines(), start=1):
        masked = R10_ALLOWED_RE.sub(lambda match: " " * len(match.group(0)), line)
        m = pattern.search(masked)
        if m:
            findings.append(
                Finding(
                    rule="R10",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message=f"disallowed external project reference `{m.group(0)}`",
                )
            )


def _find_measure_closure_text_styles(scan: RustScan) -> list[int]:
    """Return 1-based lines where a `request_measured_layout` closure calls `.text_style()`."""
    lines: list[int] = []
    for m in re.finditer(r"\brequest_measured_layout\s*\(", scan.code_only):
        call_off = m.start()
        if scan.is_test[call_off]:
            continue
        open_paren = m.end() - 1
        close_paren = _find_matching_close(scan.code_only, open_paren)
        args_start = open_paren + 1
        args_end = close_paren - 1 if close_paren > args_start and scan.code_only[close_paren - 1] == ")" else close_paren
        depth = 0
        comma_pos = -1
        for idx in range(args_start, args_end):
            ch = scan.code_only[idx]
            if ch in "([{":
                depth += 1
            elif ch in ")]}":
                depth = max(0, depth - 1)
            elif ch == "," and depth == 0:
                comma_pos = idx
                break
        if comma_pos == -1:
            continue
        closure_start = comma_pos + 1
        closure_slice = scan.code_only[closure_start:args_end]
        for tm in re.finditer(r"\.\s*text_style\s*\(", closure_slice):
            hit_off = closure_start + tm.start()
            if not scan.is_test[hit_off]:
                lines.append(scan.offset_to_line(hit_off))
    return lines


def _check_r11(scan: RustScan, rel: str, findings: list[Finding]) -> None:
    for line_no in _find_measure_closure_text_styles(scan):
        findings.append(
            Finding(
                rule="R11",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=(
                    "measure closure inside `request_measured_layout` calls `.text_style()`; "
                    "capture `window.text_style()` before `request_measured_layout(...)`"
                ),
            )
        )


def _check_r13(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    """Sizes and interface fonts must follow the size and font settings."""
    if crate_name not in UI_CRATES and crate_name != "wings-app":
        return
    if rel.endswith("_tests.rs"):
        return
    hits: list[tuple[int, str]] = []
    if rel not in RAW_PIXEL_FILES:
        fixed = "`gpui::px` ignores the interface size; use `wings_ui::scale::px` or `chat_px`"
        for m in re.finditer(r"\bgpui\s*::\s*px\b", scan.code_only):
            hits.append((m.start(), fixed))
        for m in re.finditer(r"\buse\s+gpui\s*::\s*\{([^;]*)\}\s*;", scan.code_only):
            name = re.search(r"\bpx\b", m.group(1))
            if name:
                hits.append((m.start(1) + name.start(), fixed))
        for m in re.finditer(r"\bf32\s*::\s*from\b(?!\s*\()", scan.code_only):
            passed = "measured sizes need `wings_ui::scale::design`; for a number, `<f32 as From<u16>>::from`"
            hits.append((m.start(), passed))
    face = r"\bfont_family\s*\(\s*(?:\w+\s*::\s*)*FONT_(?:BODY|DISPLAY)\b"
    for m in re.finditer(face, scan.code_only):
        hits.append((m.start(), "fixed face; use `wings_ui::faces::body()` or `display()`"))
    for offset, message in hits:
        if not scan.is_test[offset]:
            line_no = scan.offset_to_line(offset)
            findings.append(
                Finding(rule="R13", severity="ERROR", file=rel, line=line_no, message=message)
            )


GROUP_CALL_RE = re.compile(r"\.\s*(group(?:_hover|_active)?)\s*\(")
_GROUP_WRAPPER_RE = re.compile(
    r"^(?:gpui\s*::\s*)?SharedString\s*::\s*from\s*\((.*)\)$", re.DOTALL
)
_GROUP_DYNAMIC_RE = re.compile(
    r"\b(?:format|format_args)\s*!"
    r"|\b(?:chip_element_id|item_id|scoped_id)\s*\("
    r"|\bElementId\s*::\s*Name\s*\("
    r"|\.\s*to_string\s*\("
)
_GROUP_ID_EXPR_RE = re.compile(
    r"^(?:(?:[A-Za-z_][A-Za-z0-9_]*\s*\.\s*)+)?(?:id|[A-Za-z0-9_]+_id)$"
)
_GROUP_IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_R14_REASON = (
    "GPUI 0.3.0 `GroupHitboxes::pop` keeps empty map keys for the lifetime of the app; "
    "use a static group name (`SharedString::new_static(...)` or a `&'static str` constant), "
    "or add an entry to `STATIC_GROUP_EXCEPTIONS` / `// wings:allow-group: <reason>`"
)


def _split_top_level(text: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    start = 0
    for idx, ch in enumerate(text):
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            parts.append(text[start:idx].strip())
            start = idx + 1
    tail = text[start:].strip()
    if tail or parts:
        parts.append(tail)
    return parts


def _unwrap_group_expr(expr: str) -> str:
    cur = expr.strip()
    while True:
        prev = cur
        if cur.startswith("&"):
            cur = cur[1:].strip()
        for suffix in (".clone()", ".into()", ".to_owned()"):
            if cur.endswith(suffix):
                cur = cur[: -len(suffix)].strip()
        cur = re.sub(r"\.\s*(?:clone|into|to_owned)\s*\(\s*\)$", "", cur).strip()
        if cur.startswith("(") and cur.endswith(")"):
            inner = cur[1:-1]
            if _find_matching_close(cur, 0) == len(cur):
                cur = inner.strip()
        m = _GROUP_WRAPPER_RE.match(cur)
        if m and _find_matching_close(cur, cur.index("(")) == len(cur):
            cur = m.group(1).strip()
        if cur == prev:
            return cur


def _classify_group_expr(raw: str, rel: str) -> str | None:
    core = _unwrap_group_expr(raw)
    if not core:
        return None
    if re.search(r"\bSharedString\s*::\s*new_static\s*\(", core):
        return None
    dm = _GROUP_DYNAMIC_RE.search(core)
    if dm:
        tok = re.sub(r"\s+", "", dm.group(0)).rstrip("(")
        return f"dynamic expression `{tok}`"
    if _GROUP_ID_EXPR_RE.match(core):
        if (rel, core) in STATIC_GROUP_EXCEPTIONS:
            return None
        return f"id expression `{core}`"
    return None


def _lookup_local_binding(code_only: str, offset: int, var: str) -> tuple[int, str] | None:
    # Restrict search to the enclosing function body (last `fn ` before `offset`).
    fn_matches = list(re.finditer(r"\bfn\s+[A-Za-z_][A-Za-z0-9_]*\b", code_only[:offset]))
    fn_start = fn_matches[-1].start() if fn_matches else 0
    window = code_only[fn_start:offset]
    # Direct `let [mut] var [: Type] = rhs;`
    best_pos = -1
    best_rhs: str | None = None
    for m in re.finditer(
        rf"\blet\s+(?:mut\s+)?{re.escape(var)}\b(?:\s*:[^=;]+)?\s*=\s*([^;]+);",
        window,
    ):
        best_pos = m.start()
        best_rhs = m.group(1).strip()
    # Tuple `let (..., var, ...) = (..., rhs_k, ...);`
    for m in re.finditer(
        rf"\blet\s*\(([^)]*\b{re.escape(var)}\b[^)]*)\)\s*=\s*\(([^;]+)\)\s*;",
        window,
    ):
        if m.start() <= best_pos:
            continue
        lhs_parts = [re.sub(r"^mut\s+", "", p).strip() for p in _split_top_level(m.group(1))]
        rhs_parts = _split_top_level(m.group(2))
        if var in lhs_parts:
            idx = lhs_parts.index(var)
            if idx < len(rhs_parts):
                best_pos = m.start()
                best_rhs = rhs_parts[idx]
    if best_rhs is None:
        return None
    return fn_start + best_pos, best_rhs


def _check_r14(scan: RustScan, rel: str, crate_name: str, findings: list[Finding]) -> None:
    """GPUI `.group`/`.group_hover`/`.group_active` names must be static, not built from `format!` or ids."""
    if crate_name not in UI_CRATES and crate_name != "wings-app":
        return
    if rel.endswith(("_tests.rs", "_test.rs")):
        return
    for m in GROUP_CALL_RE.finditer(scan.code_only):
        offset = m.start()
        if "R14" in TEST_EXEMPT_RULES and scan.is_test[offset]:
            continue
        method = m.group(1)
        open_paren = m.end() - 1
        close_paren = _find_matching_close(scan.code_only, open_paren)
        args_start = open_paren + 1
        args_end = (
            close_paren - 1
            if close_paren > args_start and scan.code_only[close_paren - 1] == ")"
            else close_paren
        )
        args = _split_top_level(scan.code_only[args_start:args_end])
        if not args or (method == "group" and len(args) > 1 and args[1]):
            continue
        arg0 = args[0]
        if not arg0:
            continue
        reason = _classify_group_expr(arg0, rel)
        if reason is None:
            cur_var = _unwrap_group_expr(arg0)
            cur_off = offset
            orig_var = cur_var
            for _ in range(4):
                if not _GROUP_IDENT_RE.match(cur_var) or (rel, cur_var) in STATIC_GROUP_EXCEPTIONS:
                    break
                found = _lookup_local_binding(scan.code_only, cur_off, cur_var)
                if found is None:
                    break
                bind_pos, rhs = found
                rhs_reason = _classify_group_expr(rhs, rel)
                if rhs_reason is not None:
                    reason = f"`{orig_var}` bound to {rhs_reason}"
                    break
                cur_var = _unwrap_group_expr(rhs)
                cur_off = bind_pos
        if reason is None:
            continue
        line_no = scan.offset_to_line(offset)
        allowed, missing_reason = _check_annotation(
            scan.lines, line_no, ALLOW_GROUP_RE, line_comments=scan.line_comments
        )
        if allowed:
            continue
        if missing_reason:
            findings.append(
                Finding(
                    rule="R14",
                    severity="ERROR",
                    file=rel,
                    line=line_no,
                    message="`// wings:allow-group:` requires a non-empty reason",
                )
            )
            continue
        findings.append(
            Finding(
                rule="R14",
                severity="ERROR",
                file=rel,
                line=line_no,
                message=f"`.{method}(..)` takes {reason}; {_R14_REASON}",
            )
        )


def _is_test_rust_path(rel_to_crate: Path) -> bool:
    return "tests" in rel_to_crate.parts[:-1] or rel_to_crate.name == "tests.rs"


_NEWS_HEADING_RE = re.compile(r"^## Update ([1-9][0-9]*) — (\d{4}-\d{2}-\d{2})$")
_PUBLIC_REPO_URL = "https://github.com/unsupportedpastels/hermes-wings"


def _parse_news_sections(text: str) -> list[tuple[int, str, int, int]]:
    """Return `(number, date, line_no, item_count)` tuples in file order."""
    sections: list[tuple[int, str, int, int]] = []
    cur: tuple[int, str, int] | None = None
    items = 0
    for idx, raw in enumerate(text.splitlines(), start=1):
        line = raw.rstrip("\r")
        match = _NEWS_HEADING_RE.match(line)
        if match:
            if cur is not None:
                sections.append((*cur, items))
            cur = (int(match.group(1)), match.group(2), idx)
            items = 0
            continue
        if cur is None:
            continue
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or stripped.startswith("<!--"):
            continue
        items += 1
    if cur is not None:
        sections.append((*cur, items))
    return sections


def _news_git(root: Path, *args: str) -> str | None:
    env = {k: v for k, v in os.environ.items() if k not in ("GIT_INDEX_FILE", "GIT_NO_LAZY_FETCH")}
    try:
        res = subprocess.run(
            ["git", "-C", str(root), *args],
            capture_output=True,
            text=True,
            timeout=10,
            env=env,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode != 0:
        return None
    return res.stdout.strip()


def _check_r15_news(
    root: Path,
    cfg: GateConfig,
    findings: list[Finding],
    scanned_paths: set[Path],
    r10_re: re.Pattern[str] | None,
    r8_privacy_re: re.Pattern[str] | None,
) -> None:
    """Remind the publisher when `crates/` changed without a new `NEWS.md` section (warning only)."""
    news_path = root / "NEWS.md"
    head_max = 0
    if news_path.is_file():
        try:
            text = news_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        scanned_paths.add(news_path)
        _check_r8_text(text, "NEWS.md", findings, r8_privacy_re)
        _check_r10_text(text, "NEWS.md", Path("NEWS.md"), r10_re, findings)
        sections = _parse_news_sections(text)
        prev_num: int | None = None
        for num, _date, line_no, count in sections:
            if num > head_max:
                head_max = num
            if prev_num is not None and num >= prev_num:
                findings.append(
                    Finding(
                        rule="R15",
                        severity="WARNING",
                        file="NEWS.md",
                        line=line_no,
                        message=(
                            f"Update {num} is not strictly below previous Update {prev_num}; "
                            "keep NEWS.md newest first with unique rising numbers"
                        ),
                    )
                )
            prev_num = num
            if count > 8:
                findings.append(
                    Finding(
                        rule="R15",
                        severity="WARNING",
                        file="NEWS.md",
                        line=line_no,
                        message=f"Update {num} has {count} items (keep each section at most 8 plain sentences)",
                    )
                )

    if not (root / "crates").is_dir() or not os.path.lexists(root / ".git"):
        return
    base = cfg.news_base
    if base is None:
        if _news_git(root, "rev-parse", "--verify", "-q", "refs/remotes/public/main"):
            base = "refs/remotes/public/main"
        elif _news_git(root, "rev-parse", "--verify", "-q", "refs/remotes/origin/main"):
            origin = (_news_git(root, "remote", "get-url", "origin") or "").rstrip("/")
            if origin.removesuffix(".git") == _PUBLIC_REPO_URL:
                base = "refs/remotes/origin/main"
        if base is not None:
            head_sha = _news_git(root, "rev-parse", "HEAD")
            base_sha = _news_git(root, "rev-parse", base)
            if head_sha and base_sha and head_sha == base_sha and head_max > 0:
                last_news = _news_git(root, "log", "-n", "1", "--format=%H", "--", "NEWS.md")
                if last_news and last_news != head_sha:
                    changed = _news_git(root, "diff", "--name-only", f"{last_news}..HEAD", "--", "crates/")
                    if changed:
                        findings.append(
                            Finding(
                                rule="R15",
                                severity="WARNING",
                                file="NEWS.md",
                                line=1,
                                message=(
                                    f"crates/ changed since the last NEWS.md section (Update {head_max}); "
                                    "add a new numbered section before publishing"
                                ),
                            )
                        )
                return
    if base is None:
        return
    changed = _news_git(root, "diff", "--name-only", f"{base}...HEAD", "--", "crates/")
    if not changed:
        return
    base_news = _news_git(root, "show", f"{base}:NEWS.md")
    base_max = max((s[0] for s in _parse_news_sections(base_news or "")), default=0)
    if head_max <= base_max:
        findings.append(
            Finding(
                rule="R15",
                severity="WARNING",
                file="NEWS.md",
                line=1,
                message=(
                    f"crates/ changed relative to {base} without adding a newer section to NEWS.md "
                    f"(still Update {head_max}); add a new numbered section before publishing"
                ),
            )
        )


def run_checks(root: Path, config: GateConfig | None = None) -> dict[str, Any]:
    cfg = config or GateConfig()
    root = root.resolve()
    findings: list[Finding] = []
    allow_absolute_counter = [0]
    scanned_paths: set[Path] = set()

    if len(cfg.allow_lint_files) > 1:
        findings.append(
            Finding(
                rule="R5",
                severity="ERROR",
                file=".",
                line=1,
                message=(
                    f"allow_lint_files permits at most 1 file, got {len(cfg.allow_lint_files)}"
                ),
            )
        )

    r10_re = _compile_external_regex(cfg.external_names)
    if cfg.privacy_denylist is not None:
        privacy_entries = cfg.privacy_denylist
    else:
        default_deny = root / DEFAULT_PRIVACY_DENYLIST
        privacy_entries = ()
        if os.path.lexists(default_deny):
            # A present but unreadable list (dangling symlink, directory) must fail, not skip.
            try:
                privacy_entries = _load_external_names_file(default_deny)
            except (OSError, UnicodeDecodeError) as exc:
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=DEFAULT_PRIVACY_DENYLIST,
                        line=1,
                        message=f"failed to read privacy denylist: {exc}",
                    )
                )
    r8_privacy_re = _compile_privacy_regex(privacy_entries)

    # Scan Rust files under crates/.
    crates_dir = root / "crates"
    for path in _iter_files(crates_dir, root):
        if path.suffix != ".rs":
            continue
        rel_path = path.relative_to(root)
        parts = rel_path.parts
        if len(parts) < 3:
            continue
        crate_name = parts[1].replace("_", "-")
        rel_to_crate = Path(*parts[2:])
        rel = rel_path.as_posix()
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        scanned_paths.add(path)
        if _is_generated_rust(path, text):
            continue

        scan = scan_rust(text, whole_file_is_test=_is_test_rust_path(rel_to_crate))
        _check_r1(scan, rel, crate_name, cfg, findings, allow_absolute_counter)
        _check_r2_rust(scan, rel, crate_name, findings)
        _check_r3(scan, rel, crate_name, findings)
        _check_r4(scan, rel, crate_name, findings)
        _check_r5(scan, rel, cfg, findings)
        _check_r6(scan, rel, crate_name, findings)
        _check_r7(scan, rel, cfg, findings)
        _check_r10_text(text, rel, rel_path, r10_re, findings)
        _check_r11(scan, rel, findings)
        _check_r13(scan, rel, crate_name, findings)
        _check_r14(scan, rel, crate_name, findings)

    # Scan docs/ for R10.
    for path in _iter_files(root / "docs", root):
        if _is_binary_file(path):
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        rel_path = path.relative_to(root)
        scanned_paths.add(path)
        _check_r10_text(text, rel_path.as_posix(), rel_path, r10_re, findings)

    # Scan crates/ (including crate assets), tools/, docs/, state/, packaging/, and .github/ for R8.
    r8_tops = [root / t for t in ("crates", "tools", "docs", "state", "packaging", ".github")]
    r8_tops += sorted(crates_dir.glob("*/assets"))
    for top_dir in r8_tops:
        for path in _iter_files(top_dir, root):
            rel = path.relative_to(root).as_posix()
            if r8_privacy_re is not None and r8_privacy_re.search(rel):
                findings.append(
                    Finding(
                        rule="R8",
                        severity="ERROR",
                        file=rel,
                        line=1,
                        message="file path matched entry from privacy denylist",
                    )
                )
            if _is_binary_file(path):
                continue
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            scanned_paths.add(path)
            _check_r8_text(text, rel, findings, r8_privacy_re)

    # Scan crates/*/Cargo.toml for R2, R5, and R9.
    _check_cargo_manifests(root, findings, scanned_paths)
    # Check NEWS.md hygiene and publisher reminder (R15, warning only).
    _check_r15_news(root, cfg, findings, scanned_paths, r10_re, r8_privacy_re)
    files_scanned = len(scanned_paths)

    # Never echo a denylisted term through any rule's path or message text.
    if r8_privacy_re is not None:
        findings = [
            dataclasses.replace(
                f,
                file=r8_privacy_re.sub("[redacted]", f.file),
                message=r8_privacy_re.sub("[redacted]", f.message),
            )
            for f in findings
        ]

    severity_rank = {"ERROR": 0, "WARNING": 1}
    findings.sort(
        key=lambda f: (severity_rank.get(f.severity, 9), f.rule, f.file, f.line, f.message)
    )

    rules_summary: dict[str, dict[str, Any]] = {
        rule: {"name": name, "errors": 0, "warnings": 0}
        for rule, name in RULE_NAMES.items()
    }
    errors = 0
    warnings = 0
    for f in findings:
        if f.severity == "ERROR":
            errors += 1
            rules_summary[f.rule]["errors"] += 1
        else:
            warnings += 1
            rules_summary[f.rule]["warnings"] += 1

    return {
        "root": root.as_posix(),
        "ok": errors == 0,
        "exit_code": 0 if errors == 0 else 1,
        "counts": {
            "errors": errors,
            "warnings": warnings,
            "files_scanned": files_scanned,
            "allow_absolute": allow_absolute_counter[0],
            "allow_absolute_max": cfg.allow_absolute_max,
            "privacy_denylist_entries": len(privacy_entries),
        },
        "rules": rules_summary,
        "findings": [f.to_dict() for f in findings],
    }


def _load_external_names_file(path: Path) -> tuple[str, ...]:
    names: list[str] = []
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        names.append(stripped)
    return tuple(names)


def _format_human(report: dict[str, Any]) -> str:
    out: list[str] = []
    findings = report["findings"]
    assert isinstance(findings, list)
    for item in findings:
        assert isinstance(item, dict)
        tag = "ERROR" if item["severity"] == "ERROR" else "WARN"
        out.append(
            f"[{tag}] {item['rule']} ({item['name']}) "
            f"{item['file']}:{item['line']}: {item['message']}"
        )
    counts = report["counts"]
    assert isinstance(counts, dict)
    status = "PASS" if report["ok"] else "FAIL"
    out.append(
        f"check_gates: {status} "
        f"({counts['errors']} errors, {counts['warnings']} warnings, "
        f"{counts['files_scanned']} files scanned, "
        f"allow-absolute: {counts['allow_absolute']}/{counts['allow_absolute_max']}, "
        f"privacy-denylist: {counts['privacy_denylist_entries'] or 'none'})"
    )
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    default_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Wings static lint gate (Gate 1b).")
    parser.add_argument(
        "--root",
        type=Path,
        default=default_root,
        help="Path to the Wings repository root.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output.",
    )
    parser.add_argument(
        "--external-names-file",
        type=Path,
        default=None,
        help="Optional newline-delimited override list of disallowed external project names (R10).",
    )
    parser.add_argument(
        "--privacy-denylist",
        type=Path,
        default=None,
        help=(
            f"Optional newline-delimited list of forbidden personal terms/hosts for R8 "
            f"(defaults to <root>/{DEFAULT_PRIVACY_DENYLIST} when present)."
        ),
    )
    parser.add_argument(
        "--allow-lint-file",
        type=str,
        default=None,
        help="Optional single repo-relative path where annotated lint suppressions are allowed (R5).",
    )
    parser.add_argument(
        "--news-base",
        type=str,
        default=None,
        help="Optional git ref to compare against HEAD for the NEWS.md reminder warning (R15).",
    )
    args = parser.parse_args(argv)

    if not args.root.exists() or not args.root.is_dir():
        sys.stderr.write(f"check_gates: root directory does not exist: {args.root}\n")
        return 1

    external_names = tuple(EXTERNAL_PROJECT_CONFIG["disallowed"])
    if args.external_names_file is not None:
        if not args.external_names_file.is_file():
            sys.stderr.write(
                f"check_gates: external names file not found: {args.external_names_file}\n"
            )
            return 1
        try:
            external_names = _load_external_names_file(args.external_names_file)
        except (OSError, UnicodeDecodeError) as exc:
            sys.stderr.write(
                f"check_gates: failed to read external names file {args.external_names_file}: {exc}\n"
            )
            return 1

    privacy_denylist: tuple[str, ...] | None = None
    if args.privacy_denylist is not None:
        if not args.privacy_denylist.is_file():
            sys.stderr.write(
                f"check_gates: privacy denylist file not found: {args.privacy_denylist}\n"
            )
            return 1
        try:
            privacy_denylist = _load_external_names_file(args.privacy_denylist)
        except (OSError, UnicodeDecodeError) as exc:
            sys.stderr.write(
                f"check_gates: failed to read privacy denylist {args.privacy_denylist}: {exc}\n"
            )
            return 1
        if not privacy_denylist:
            sys.stderr.write(
                f"check_gates: privacy denylist has no entries: {args.privacy_denylist}\n"
            )
            return 1

    allow_lint_files = frozenset({args.allow_lint_file}) if args.allow_lint_file else frozenset()
    cfg = GateConfig(
        allow_lint_files=allow_lint_files,
        external_names=external_names,
        privacy_denylist=privacy_denylist,
        news_base=args.news_base,
    )
    report = run_checks(args.root, cfg)

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(_format_human(report))

    return 0 if report["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
