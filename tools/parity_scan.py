#!/usr/bin/env python3
"""Parity drift and GPUI 0.3.0 footgun scanner for Wings (stdlib only).

Complements `tools/audit_desktop_graph.mjs` (TSX import graph) and
`tools/check_gates.py` (static lint gate R1-R11) with six checks:
  1. RPC / WS method diff (OpenRPC + TS calls vs wings-protocol)
  2. Bridge method diff (window.hermesDesktop vs bridge_ops / wings-webview)
  3. Unused wings-i18n `strings::` and wings-icons `Icon::` identifiers
  4. Test-only / zero-production-caller `*Action` enum variants
  5. Upstream drift summary (`git log --oneline <baseline>..HEAD`)
  6. GPUI 0.3.0 footgun scan (measure `.text_style()`, `.hover()` / `img()`
     without `.id()`, `ImageSource::Image()`, and advisory `.on_action()`)
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any, Callable

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_gates  # noqa: E402

TS_EXTS = frozenset({".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"})
EXCLUDED_TS_PARTS = frozenset({"__tests__", "__fixtures__", "e2e", "dist", "dist-webapp", "node_modules"})
EXCLUDED_TS_RE = re.compile(r"\.(?:test|test-d|spec|stories|story|fixture)\.[^/]+$")
SKIP_PROTOCOL_FILES = frozenset({
    "apps/shared/src/gateway-contract.generated.ts",
    "apps/shared/src/gateway-contract.openrpc.json",
})
NON_RPC_PREFIXES = frozenset({
    "hermes", "view", "composer", "ia", "sidebar", "layout", "keybinds", "zones", "strip",
    "console", "window", "document", "object", "array", "error", "import", "meta", "data",
    "aria", "text", "node", "react", "radix", "vite", "electron", "webkit", "moz",
    "application", "image", "audio", "video", "multipart", "font", "model-options", "evil",
    "example", "localhost",
})
NON_RPC_SUFFIXES = (
    ".rs", ".json", ".toml", ".md", ".txt", ".png", ".svg", ".jpg", ".jpeg", ".gif", ".webp",
    ".bmp", ".ico", ".js", ".ts", ".tsx", ".jsx", ".css", ".html", ".py", ".log", ".lock",
    ".db", ".sqlite", ".sock", ".pem", ".crt", ".key", ".mp3", ".mp4", ".wav", ".ogg", ".amr",
    ".flv", ".wmv", ".webm", ".mov", ".pdf", ".xml", ".csv", ".zip", ".tar", ".gz", ".ttf",
    ".woff", ".woff2", ".otf", ".wasm", ".app", ".exe", ".dmg", ".so", ".dylib", ".dll",
    ".com", ".org", ".net", ".io", ".dev", ".test", ".example", ".invalid", ".local",
    ".localhost", ".internal", ".arpa", ".env", ".plist", ".ini", ".cfg", ".conf", ".sh", ".ps1",
)
RPC_CALL_RE = re.compile(
    r"\b(?:request|requestGateway|requestProfile|requestForSessionProfile|"
    r"requestGatewayForAgent|displayRequest|sendRequest|gatewayRequest|rpcRequest|callMethod)"
    r"\s*(?:<[^>()]*>)?\s*\(\s*(?:(?:[A-Za-z_$][\w$.]*|'[^']*'|\"[^\"]*\")\s*,\s*)?"
    r"['\"]([a-z][a-z0-9_]*\.[a-z][a-z0-9_.]*[a-z0-9_])['\"]"
)
DOTTED_METHOD_RE = re.compile(r"^[a-z][a-z0-9_]*\.[a-z][a-z0-9_.]*[a-z0-9_]$")
STR_LITERAL_RE = re.compile(r'"([a-z][a-z0-9_]*\.[a-z][a-z0-9_.]*[a-z0-9_])"')
BRIDGE_CALL_RE = re.compile(
    r"\bhermesDesktop\s*\??\.\s*([A-Za-z_][A-Za-z0-9_]*(?:\s*\??\.\s*[A-Za-z_][A-Za-z0-9_]*)?)"
)
MATCH_ARM_RE = re.compile(r'"([a-z][a-zA-Z0-9_]*(?:\.[a-zA-Z0-9_]+)*)"\s*=>')
SCRIPT_DOTTED_RE = re.compile(r'["\']([a-z][a-zA-Z0-9_]*\.[a-zA-Z0-9_.]+)["\']')
SCRIPT_KEY_RE = re.compile(r"\b([a-z][a-zA-Z0-9_]+)\s*:\s*(?:async\s*)?(?:function|\(|wrap|call|invoke|\{)")
ACTION_ENUM_RE = re.compile(r"\bpub(?:\s*\([^)]*\))?\s+enum\s+([A-Za-z0-9_]*Action)\s*\{")
CAMEL_IDENT_RE = re.compile(r"^[a-z]+[A-Z][A-Za-z0-9_]*$")
IDENT_RE = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\b")
JS_TOKEN_RE = re.compile(r"""('(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|`(?:\\.|[^`\\])*`|//[^\n]*|/\*[\s\S]*?\*/)""")
INTERNAL_BRIDGE_PREFIXES = ("host.", "guest.", "hermes.desktop.")
SCRIPT_IGNORED_KEYS = frozenset({
    "body", "createElement", "document", "documentElement", "extra", "fn", "getElementById",
    "head", "headers", "history", "location", "messageHandlers", "op", "payload", "render",
    "style", "value", "wingsBridge",
})
UPSTREAM_DRIFT_PATHS = ("apps/desktop/", "apps/shared/", "hermes_cli/gateway/")
STATEFUL_SKIP_BASE = frozenset({"div", "row_flex", "col", "svg", "img"})
ALLOWED_IMG_PATHS = frozenset({"crates/wings-webview/src/stub.rs", "crates/wings-sidebar/src/orb.rs"})


def _is_test_rs(rel_to_crate: Path) -> bool:
    return check_gates._is_test_rust_path(rel_to_crate) or rel_to_crate.name.endswith("_tests.rs")


def _iter_wings_rs(wings_root: Path, subdir: str | None = None) -> list[tuple[Path, str, Path]]:
    out: list[tuple[Path, str, Path]] = []
    crates_dir = wings_root / "crates"
    if not crates_dir.is_dir():
        return out
    for crate_dir in sorted(crates_dir.iterdir()):
        if not crate_dir.is_dir() or not crate_dir.name.startswith("wings-"):
            continue
        if subdir is not None and crate_dir.name != subdir:
            continue
        for path in check_gates._iter_files(crate_dir / "src", wings_root):
            if path.suffix == ".rs":
                rel = path.relative_to(wings_root)
                out.append((path, rel.as_posix(), Path(*rel.parts[2:])))
    return out


def _strip_js_comments(code: str) -> str:
    return JS_TOKEN_RE.sub(lambda m: m.group(0) if m.group(0)[0] in "'\"`" else "\n" * m.group(0).count("\n"), code)


def _iter_upstream_ts(upstream_root: Path) -> list[tuple[Path, str]]:
    items: list[tuple[Path, str]] = []
    for sub in ("apps/desktop/src", "apps/shared/src"):
        base = upstream_root / sub
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*")):
            if not path.is_file() or path.suffix not in TS_EXTS:
                continue
            rel = path.relative_to(upstream_root).as_posix()
            if any(part in EXCLUDED_TS_PARTS for part in path.parts):
                continue
            if EXCLUDED_TS_RE.search(rel) or rel in SKIP_PROTOCOL_FILES or rel.startswith("apps/desktop/src/i18n/"):
                continue
            items.append((path, rel))
    return items


def _load_known_gaps_tokens(wings_root: Path) -> set[str]:
    gaps_path = wings_root / "docs" / "audit" / "known-gaps-spec.md"
    if not gaps_path.is_file():
        return set()
    try:
        return set(re.findall(r"[A-Za-z_][A-Za-z0-9_.]*", gaps_path.read_text(encoding="utf-8", errors="replace")))
    except OSError:
        return set()


def _looks_like_rpc(method: str) -> bool:
    return bool(DOTTED_METHOD_RE.fullmatch(method)) and method.split(".", 1)[0] not in NON_RPC_PREFIXES and not method.endswith(NON_RPC_SUFFIXES)


def _build_diff_result(up_refs: dict[str, str], w_refs: dict[str, str], known_gaps: set[str], extra: dict[str, int] | None = None) -> dict[str, Any]:
    up_set, w_set = set(up_refs), set(w_refs)
    up_only = [{"method": m, "ref": up_refs[m], "known_gap": m in known_gaps} for m in sorted(up_set - w_set)]
    w_only = [{"method": m, "ref": w_refs[m], "known_gap": m in known_gaps} for m in sorted(w_set - up_set)]
    counts = {"upstream": len(up_set), "wings": len(w_set), "matched": len(up_set & w_set), "upstream_only": len(up_only), "wings_only": len(w_only)}
    if extra:
        counts.update(extra)
    return {"skipped": False, "counts": counts, "upstream_only": up_only, "wings_only": w_only}


def _load_openrpc_refs(upstream_root: Path) -> dict[str, str]:
    path = upstream_root / "apps" / "shared" / "src" / "gateway-contract.openrpc.json"
    if not path.is_file():
        return {}
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
        data = json.loads(text)
    except (OSError, json.JSONDecodeError):
        return {}
    lines = text.splitlines()
    rel = "apps/shared/src/gateway-contract.openrpc.json"
    names = sorted({m["name"] for m in data.get("methods", []) if isinstance(m, dict) and isinstance(m.get("name"), str)})
    return {n: f"{rel}:{next((i for i, l in enumerate(lines, 1) if f'\"name\": \"{n}\"' in l), 1)}" for n in names}


def scan_rpc_diff(wings_root: Path, upstream_root: Path | None, known_gaps: set[str]) -> dict[str, Any]:
    if upstream_root is None or not upstream_root.is_dir():
        return {"skipped": True, "reason": "upstream root omitted or missing"}
    upstream_refs = _load_openrpc_refs(upstream_root)
    openrpc_count = len(upstream_refs)
    for path, rel in _iter_upstream_ts(upstream_root):
        try:
            stripped = _strip_js_comments(path.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            continue
        for m in RPC_CALL_RE.finditer(stripped):
            if _looks_like_rpc(m.group(1)):
                upstream_refs.setdefault(m.group(1), f"{rel}:{stripped.count(chr(10), 0, m.start()) + 1}")
    up_prefixes = {name.split(".", 1)[0] for name in upstream_refs}

    wings_refs: dict[str, str] = {}
    for path, rel, rel_c in _iter_wings_rs(wings_root, "wings-protocol"):
        if _is_test_rs(rel_c):
            continue
        scan = check_gates.scan_rust(path.read_text(encoding="utf-8", errors="replace"), whole_file_is_test=False)
        for chunk_off, chunk in scan.string_chunks:
            if not scan.is_test[chunk_off]:
                for m in STR_LITERAL_RE.finditer(chunk):
                    if _looks_like_rpc(m.group(1)):
                        wings_refs.setdefault(m.group(1), f"{rel}:{scan.offset_to_line(chunk_off + m.start())}")
    filtered_wings = {m: ref for m, ref in wings_refs.items() if m in upstream_refs or m.split(".", 1)[0] in up_prefixes}
    return _build_diff_result(upstream_refs, filtered_wings, known_gaps, {"openrpc": openrpc_count})


def _is_bridge_method_name(name: str, upstream_set: set[str]) -> bool:
    if name in upstream_set:
        return True
    if name.startswith("WebKit") or name in SCRIPT_IGNORED_KEYS or name.startswith(INTERNAL_BRIDGE_PREFIXES):
        return False
    if "." in name:
        return not name.endswith(NON_RPC_SUFFIXES) and name.split(".", 1)[0] not in NON_RPC_PREFIXES
    return bool(CAMEL_IDENT_RE.fullmatch(name))


def scan_bridge_diff(wings_root: Path, upstream_root: Path | None, known_gaps: set[str]) -> dict[str, Any]:
    if upstream_root is None or not upstream_root.is_dir():
        return {"skipped": True, "reason": "upstream root omitted or missing"}
    raw_up: dict[str, str] = {}
    for path, rel in _iter_upstream_ts(upstream_root):
        try:
            stripped = _strip_js_comments(path.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            continue
        for m in BRIDGE_CALL_RE.finditer(stripped):
            name = re.sub(r"\s*\??\.\s*", ".", m.group(1))
            raw_up.setdefault(name, f"{rel}:{stripped.count(chr(10), 0, m.start()) + 1}")
    dotted_ns = {n.split(".", 1)[0] for n in raw_up if "." in n}
    upstream_refs = {k: v for k, v in raw_up.items() if k not in dotted_ns}
    upstream_set = set(upstream_refs)

    wings_refs: dict[str, str] = {}
    for crate in ("wings-app", "wings-webview"):
        for path, rel, rel_c in _iter_wings_rs(wings_root, crate):
            if _is_test_rs(rel_c):
                continue
            in_bridge = (crate == "wings-app" and path.name.startswith("bridge_ops")) or (
                crate == "wings-webview" and (path.name.startswith("host_bridge") or "embed" in rel_c.parts)
            )
            if not in_bridge:
                continue
            scan = check_gates.scan_rust(path.read_text(encoding="utf-8", errors="replace"), whole_file_is_test=False)
            for m in MATCH_ARM_RE.finditer(scan.code_with_strings):
                if not scan.is_test[m.start()] and _is_bridge_method_name(m.group(1), upstream_set):
                    wings_refs.setdefault(m.group(1), f"{rel}:{scan.offset_to_line(m.start())}")
            if crate == "wings-webview" and path.name.startswith("script"):
                for chunk_off, chunk in scan.string_chunks:
                    if not scan.is_test[chunk_off]:
                        for pat in (SCRIPT_DOTTED_RE, SCRIPT_KEY_RE):
                            for m in pat.finditer(chunk):
                                if _is_bridge_method_name(m.group(1), upstream_set):
                                    wings_refs.setdefault(m.group(1), f"{rel}:{scan.offset_to_line(chunk_off + m.start())}")
    dotted_leaves = {k.rsplit(".", 1)[1] for k in wings_refs if "." in k}
    filtered_wings = {
        k: v for k, v in wings_refs.items()
        if k not in dotted_ns and (k in upstream_set or "." in k or k not in dotted_leaves)
    }
    return _build_diff_result(upstream_refs, filtered_wings, known_gaps)


def _parse_rust_block(wings_root: Path, rel: str, header_re: re.Pattern[str], item_re: re.Pattern[str]) -> dict[str, int]:
    path = wings_root / rel
    if not path.is_file():
        return {}
    defs: dict[str, int] = {}
    depth = 0
    for idx, line in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
        if depth == 0:
            if header_re.search(line):
                depth = max(line.count("{") - line.count("}"), 1) if "{" in line else 0
            continue
        if depth == 1 and (m := item_re.match(line)):
            defs[m.group(1)] = idx
        depth = max(0, depth + line.count("{") - line.count("}"))
    return defs


def _build_rust_cache(wings_root: Path) -> list[tuple[str, Path, bool, check_gates.RustScan]]:
    return [
        (rel, rel_c, _is_test_rs(rel_c), check_gates.scan_rust(path.read_text(encoding="utf-8", errors="replace"), whole_file_is_test=_is_test_rs(rel_c)))
        for path, rel, rel_c in _iter_wings_rs(wings_root)
    ]


def scan_unused_assets(cache: list[tuple[str, Path, bool, check_gates.RustScan]], wings_root: Path) -> dict[str, Any]:
    i18n_rel = "crates/wings-i18n/src/generated.rs"
    icon_rel = "crates/wings-icons/src/generated.rs"
    strings_defs = _parse_rust_block(wings_root, i18n_rel, re.compile(r"^\s*pub\s+mod\s+strings\s*\{"), re.compile(r"^\s*pub\s+const\s+([A-Z0-9_]+)\s*:"))
    icon_defs = _parse_rust_block(wings_root, icon_rel, re.compile(r"^\s*pub\s+enum\s+Icon\s*\{"), re.compile(r"^\s*([A-Z][A-Za-z0-9_]*)\s*,"))
    used_idents: set[str] = set()
    used_icons: set[str] = set()
    for rel, _rel_c, is_whole_test, scan in cache:
        if is_whole_test or rel in (i18n_rel, icon_rel):
            continue
        code = scan.code_only
        aliases = {"Icon", *re.findall(r"\buse\s+[^;]*\bIcon\s+as\s+([A-Za-z_][A-Za-z0-9_]*)", code)}
        alias_pat = re.compile(r"\b(?:" + "|".join(re.escape(a) for a in sorted(aliases)) + r")\s*::\s*([A-Z][A-Za-z0-9_]*)")
        used_idents.update(m.group(1) for m in IDENT_RE.finditer(code) if not scan.is_test[m.start()])
        used_icons.update(m.group(1) for m in alias_pat.finditer(code) if not scan.is_test[m.start()])
        for m in re.finditer(r"\bIcon\s*::\s*\{([^}]+)\}", code):
            if not scan.is_test[m.start()]:
                used_icons.update(re.findall(r"\b([A-Z][A-Za-z0-9_]*)\b", m.group(1)))

    unused_s = [{"name": k, "ref": f"{i18n_rel}:{strings_defs[k]}"} for k in sorted(strings_defs) if k not in used_idents]
    unused_i = [{"name": k, "ref": f"{icon_rel}:{icon_defs[k]}"} for k in sorted(icon_defs) if k not in used_icons]
    return {
        "strings": {"total": len(strings_defs), "used": len(strings_defs) - len(unused_s), "unused_count": len(unused_s), "unused": unused_s},
        "icons": {"total": len(icon_defs), "used": len(icon_defs) - len(unused_i), "unused_count": len(unused_i), "unused": unused_i},
    }


def _parse_enum_variants(code_only: str, body_start: int, body_end: int) -> list[tuple[str, int]]:
    variants: list[tuple[str, int]] = []
    depth, seg_start = 0, body_start
    for i in range(body_start, body_end + 1):
        ch = code_only[i] if i < body_end else ","
        if i < body_end and ch in "({[":
            depth += 1
        elif i < body_end and ch in ")}]":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            cleaned = re.sub(r"#\s*\[[^\]]*\]", lambda m: " " * len(m.group(0)), code_only[seg_start:i])
            if vm := re.search(r"\b([A-Z][A-Za-z0-9_]*)\b", cleaned):
                variants.append((vm.group(1), seg_start + vm.start()))
            seg_start = i + 1
    return variants


def scan_action_enums(cache: list[tuple[str, Path, bool, check_gates.RustScan]]) -> dict[str, Any]:
    enums: list[dict[str, Any]] = []
    for rel, _rel_c, is_whole_test, scan in cache:
        if is_whole_test:
            continue
        for m in ACTION_ENUM_RE.finditer(scan.code_only):
            if scan.is_test[m.start()]:
                continue
            open_b = m.end() - 1
            close_b = check_gates._find_matching_close(scan.code_only, open_b)
            raw_vars = _parse_enum_variants(scan.code_only, open_b + 1, max(open_b + 1, close_b - 1))
            enums.append({"name": m.group(1), "file": rel, "span": (m.start(), close_b), "variants": [(v, scan.offset_to_line(off)) for v, off in raw_vars]})

    flagged: list[dict[str, Any]] = []
    total_variants = 0
    for info in sorted(enums, key=lambda e: (e["file"], e["name"])):
        ename, def_file, (def_start, def_end) = info["name"], info["file"], info["span"]
        counts: dict[str, dict[str, Any]] = {v: {"prod": 0, "test": 0, "first_test": None, "line": ln} for v, ln in info["variants"]}
        total_variants += len(counts)

        def record(var: str, is_t: bool, ref: str) -> None:
            if var not in counts:
                return
            if is_t:
                counts[var]["test"] += 1
                counts[var]["first_test"] = counts[var]["first_test"] or ref
            else:
                counts[var]["prod"] += 1

        for rel, _rel_c, is_whole_test, scan in cache:
            code = scan.code_only
            aliases = {ename} | ({"Self"} if rel == def_file else set())
            aliases.update(re.findall(rf"\buse\s+[^;]*\b{re.escape(ename)}\s+as\s+([A-Za-z_][A-Za-z0-9_]*)", code))
            aliases.update(re.findall(rf"\btype\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:[A-Za-z0-9_]+::)*{re.escape(ename)}\s*;", code))
            if not any(a in code for a in aliases):
                continue
            pat = re.compile(r"\b(?:" + "|".join(re.escape(a) for a in sorted(aliases)) + r")\s*::\s*([A-Z][A-Za-z0-9_]*)")
            for m in pat.finditer(code):
                if not (rel == def_file and def_start <= m.start() < def_end):
                    record(m.group(1), is_whole_test or bool(scan.is_test[m.start()]), f"{rel}:{scan.offset_to_line(m.start())}")
            for m in re.finditer(rf"\b{re.escape(ename)}\s*::\s*\{{([^}}]+)\}}", code):
                if not (rel == def_file and def_start <= m.start() < def_end):
                    ref = f"{rel}:{scan.offset_to_line(m.start())}"
                    is_t = is_whole_test or bool(scan.is_test[m.start()])
                    for vm in re.finditer(r"\b([A-Z][A-Za-z0-9_]*)\b", m.group(1)):
                        record(vm.group(1), is_t, ref)

        flagged.extend(
            {"enum": ename, "variant": var, "ref": f"{def_file}:{c['line']}", "status": "test_only" if c["test"] > 0 else "zero_callers", "test_refs": c["test"], "first_test_ref": c["first_test"]}
            for var, c in sorted(counts.items()) if c["prod"] == 0
        )
    flagged.sort(key=lambda r: (r["ref"], r["enum"], r["variant"]))
    return {"enums_scanned": len(enums), "variants_total": total_variants, "flagged_count": len(flagged), "flagged": flagged}


def scan_upstream_drift(upstream_root: Path | None, baseline: str) -> dict[str, Any]:
    if upstream_root is None or not upstream_root.is_dir():
        return {"skipped": True, "reason": "upstream root omitted or missing"}
    try:
        head = subprocess.run(["git", "-C", str(upstream_root), "rev-parse", "--short", "HEAD"], capture_output=True, text=True, timeout=15)
        if head.returncode != 0:
            return {"skipped": True, "reason": f"upstream is not a git repo: {head.stderr.strip()}"}
        log = subprocess.run(["git", "-C", str(upstream_root), "log", "--oneline", f"{baseline}..HEAD", "--", *UPSTREAM_DRIFT_PATHS], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError) as exc:
        return {"skipped": True, "reason": str(exc)}
    if log.returncode != 0:
        return {"skipped": True, "reason": f"git log failed for {baseline}..HEAD: {log.stderr.strip()}"}
    commits = [{"sha": ln.partition(" ")[0], "subject": ln.partition(" ")[2]} for ln in log.stdout.splitlines() if ln.strip()]
    return {"skipped": False, "baseline": baseline, "upstream_head": head.stdout.strip(), "paths": list(UPSTREAM_DRIFT_PATHS), "commit_count": len(commits), "commits": commits}


def _var_has_id_before(code: str, fn_start: int, off: int, var_name: str, seen: set[str] | None = None) -> bool:
    seen = set() if seen is None else seen
    if var_name in seen:
        return False
    seen.add(var_name)
    segment = code[fn_start:off]
    if re.search(rf"\b{re.escape(var_name)}\s*:\s*[^=,;\n]*\bStateful\s*<", segment):
        return True
    for am in re.finditer(rf"(?:\blet\s+(?:mut\s+)?)?\b{re.escape(var_name)}\s*(?::[^=]+)?=\s*([^;]+);", segment):
        rhs = am.group(1)
        if ".id(" in rhs or "Stateful" in rhs:
            return True
        base = re.match(r"\s*([A-Za-z_][A-Za-z0-9_]*)\b", rhs)
        if base and base.group(1) != var_name and _var_has_id_before(code, fn_start, fn_start + am.start(), base.group(1), seen):
            return True
    return False


def _extract_chain_receiver(chain: str) -> str | None:
    tail = chain.rsplit("=>", 1)[-1]
    stripped = re.sub(r"^\s*(?:let\s+(?:mut\s+)?[A-Za-z_][A-Za-z0-9_]*\s*=\s*|[A-Za-z_][A-Za-z0-9_]*\s*=\s*)", "", tail)
    wrap = re.match(r"\s*[A-Za-z_][A-Za-z0-9_]*\s*\(\s*([A-Za-z_][A-Za-z0-9_]*)\b", stripped)
    if wrap and not stripped.lstrip().startswith(("div(", "row_flex(", "col(", "svg(", "img(")):
        return wrap.group(1)
    m = re.match(r"\s*([A-Za-z_][A-Za-z0-9_]*)", stripped)
    return m.group(1) if m else None


def _receiver_before_hover(code: str, hover_off: int) -> str | None:
    stack = check_gates._enclosing_stack(code, hover_off)
    left, right = check_gates._local_expr_slice(code, hover_off, stack)
    chain = code[left:right]
    if ".id(" in chain:
        return "__has_id__"
    for delim, pos in reversed(stack):
        if delim == "(" and check_gates._preceding_ident(code, pos) in ("when", "when_some", "when_none"):
            outer_l, outer_r = check_gates._local_expr_slice(code, pos, check_gates._enclosing_stack(code, pos))
            outer = code[outer_l:outer_r]
            if ".id(" in outer:
                return "__has_id__"
            cand = _extract_chain_receiver(outer)
            if cand and cand not in STATEFUL_SKIP_BASE:
                return cand
    return _extract_chain_receiver(chain)


def scan_gpui_footguns(cache: list[tuple[str, Path, bool, check_gates.RustScan]]) -> dict[str, Any]:
    findings: list[dict[str, Any]] = []
    for rel, rel_c, is_whole_test, scan in cache:
        if is_whole_test or check_gates._is_generated_rust(rel_c, scan.raw):
            continue
        code = scan.code_only
        for line_no in check_gates._find_measure_closure_text_styles(scan):
            findings.append({"check": "measure_closure_text_style", "advisory": False, "ref": f"{rel}:{line_no}", "message": "measure closure calls `.text_style()`; capture before `request_measured_layout(...)`"})
        for m in re.finditer(r"\.\s*hover\s*\(", code):
            off = m.start()
            if scan.is_test[off]:
                continue
            ident = _receiver_before_hover(code, off)
            if ident == "__has_id__":
                continue
            fn_matches = list(re.finditer(r"\bfn\s+[A-Za-z_][A-Za-z0-9_]*", code[:off]))
            fn_start = fn_matches[-1].start() if fn_matches else 0
            if ident and ident not in STATEFUL_SKIP_BASE and _var_has_id_before(code, fn_start, off, ident):
                continue
            findings.append({"check": "hover_without_id", "advisory": False, "ref": f"{rel}:{scan.offset_to_line(off)}", "message": "`.hover()` chain without visible `.id()` in expression or variable binding"})
        for m in re.finditer(r"\bimg\s*\(", code):
            off = m.start()
            if not scan.is_test[off]:
                _l, right = check_gates._local_expr_slice(code, off, check_gates._enclosing_stack(code, off))
                if ".id(" not in code[off:right]:
                    findings.append({"check": "img_without_id", "advisory": False, "ref": f"{rel}:{scan.offset_to_line(off)}", "message": "`img()` chain without `.id()`"})
        if rel not in ALLOWED_IMG_PATHS:
            for m in re.finditer(r"\bImageSource\s*::\s*Image\s*\(", code):
                if not scan.is_test[m.start()]:
                    findings.append({"check": "image_source_image", "advisory": False, "ref": f"{rel}:{scan.offset_to_line(m.start())}", "message": "`ImageSource::Image(...)` outside allowed/stub paths"})
        for m in re.finditer(r"\.\s*on_action\s*\(", code):
            off = m.start()
            if not scan.is_test[off]:
                body = code[off:check_gates._find_matching_close(code, m.end() - 1)]
                if re.search(r"\breturn\b", body) and not re.search(r"\bpropagate\s*\(", body):
                    findings.append({"check": "on_action_early_return_no_propagate", "advisory": True, "ref": f"{rel}:{scan.offset_to_line(off)}", "message": "advisory: `.on_action()` handler returns early without `cx.propagate()`"})

    findings.sort(key=lambda r: (r["advisory"], r["check"], r["ref"], r["message"]))
    by_check: dict[str, int] = {}
    for item in findings:
        by_check[item["check"]] = by_check.get(item["check"], 0) + 1
    high_conf = sum(1 for item in findings if not item["advisory"])
    return {"counts": {"high_confidence": high_conf, "advisory": len(findings) - high_conf, "total": len(findings), "by_check": dict(sorted(by_check.items()))}, "findings": findings}


def run_scan(wings_root: Path, upstream_root: Path | None = None, baseline: str = "01d014a") -> dict[str, Any]:
    wings_root = wings_root.resolve()
    up_resolved = upstream_root.resolve() if upstream_root is not None else None
    known_gaps = _load_known_gaps_tokens(wings_root)
    cache = _build_rust_cache(wings_root)
    return {
        "schema_version": 1, "baseline": baseline,
        "upstream_present": bool(up_resolved and up_resolved.is_dir()),
        "known_gaps_loaded": bool(known_gaps),
        "rpc_diff": scan_rpc_diff(wings_root, up_resolved, known_gaps),
        "bridge_diff": scan_bridge_diff(wings_root, up_resolved, known_gaps),
        "unused_assets": scan_unused_assets(cache, wings_root),
        "action_enums": scan_action_enums(cache),
        "upstream_drift": scan_upstream_drift(up_resolved, baseline),
        "gpui_footguns": scan_gpui_footguns(cache),
    }


def _fmt_md_list(items: list[dict[str, Any]], key: str, max_items: int, suffix_fn: Callable[[dict[str, Any]], str] | None = None) -> list[str]:
    shown = items if max_items <= 0 else items[:max_items]
    lines = [f"- `{item[key]}` ({item['ref']}){suffix_fn(item) if suffix_fn else ''}" for item in shown]
    if max_items > 0 and len(items) > max_items:
        lines.append(f"- ... ({len(items) - max_items} more; pass `--json` or `--max-md-items 0` for all)")
    return lines


def _render_diff_section(title: str, data: dict[str, Any], label: str, max_items: int) -> list[str]:
    out = [f"## {title}"]
    if data["skipped"]:
        return out + [f"Skipped ({data['reason']}).", ""]
    c = data["counts"]
    prefix = f"OpenRPC: {c['openrpc']} | " if "openrpc" in c else ""
    out.append(f"{prefix}Upstream: {c['upstream']} | Wings: {c['wings']} | Matched: {c['matched']} | Upstream-only: {c['upstream_only']} | Wings-only: {c['wings_only']}")
    gap_tag = lambda r: " [known-gap]" if r["known_gap"] else ""
    for k, heading in (("upstream_only", "Upstream-only"), ("wings_only", "Wings-only")):
        if data[k]:
            out.extend([f"\n### {heading} {label}", *_fmt_md_list(data[k], "method", max_items, gap_tag)])
    return out + [""]


def render_markdown(report: dict[str, Any], max_md_items: int = 100) -> str:
    out = ["# Wings Parity & GPUI Footgun Scan", "", f"- **Baseline:** `{report['baseline']}`", f"- **Upstream present:** `{report['upstream_present']}`", f"- **Known gaps loaded:** `{report['known_gaps_loaded']}`", ""]
    out.extend(_render_diff_section("1. RPC / WS Method Diff", report["rpc_diff"], "RPC methods", max_md_items))
    out.extend(_render_diff_section("2. Bridge Method Diff (`window.hermesDesktop`)", report["bridge_diff"], "bridge methods", max_md_items))
    ua = report["unused_assets"]
    out.extend(["## 3. Unused `wings-i18n` / `wings-icons` Identifiers", f"- `strings::`: {ua['strings']['used']}/{ua['strings']['total']} used, **{ua['strings']['unused_count']} unused**", f"- `Icon::`: {ua['icons']['used']}/{ua['icons']['total']} used, **{ua['icons']['unused_count']} unused** (note: `Icon::from_name` / `Icon::ALL` may reference dynamically)"])
    for key, heading in (("icons", "Icon:: variants"), ("strings", "strings:: constants")):
        if ua[key]["unused"]:
            out.extend([f"\n### Unused `{heading}`", *_fmt_md_list(ua[key]["unused"], "name", max_md_items)])
    ae = report["action_enums"]
    out.extend(["", "## 4. Test-Only / Zero-Production-Caller `*Action` Variants", f"Enums scanned: {ae['enums_scanned']} | Variants total: {ae['variants_total']} | Flagged: **{ae['flagged_count']}**"])
    out.extend(f"- `{r['enum']}::{r['variant']}` ({r['ref']}) — `{r['status']}`" + (f", test_refs={r['test_refs']} ({r['first_test_ref']})" if r["test_refs"] else ", test_refs=0") for r in ae["flagged"])
    dr = report["upstream_drift"]
    out.extend(["", "## 5. Upstream Drift Summary"])
    if dr["skipped"]:
        out.append(f"Skipped ({dr['reason']}).")
    else:
        out.append(f"`{dr['baseline']}..{dr['upstream_head']}` — **{dr['commit_count']} commits** touching {', '.join(f'`{p}`' for p in dr['paths'])}")
        out.extend(f"- `{c['sha']}` {c['subject']}" for c in (dr["commits"] if max_md_items <= 0 else dr["commits"][:max_md_items]))
    gf = report["gpui_footguns"]
    gc = gf["counts"]
    out.extend(["", "## 6. GPUI 0.3.0 Footgun Scan", f"High-confidence: **{gc['high_confidence']}** | Advisory: **{gc['advisory']}** | Total: **{gc['total']}**"])
    out.extend(f"- `{k}`: {v}" for k, v in gc["by_check"].items())
    if gf["findings"]:
        out.append("")
        out.extend(f"- [{'advisory' if item['advisory'] else 'footgun'}] `{item['check']}` `{item['ref']}`: {item['message']}" for item in gf["findings"])
    return "\n".join(out) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Wings parity drift and GPUI 0.3.0 footgun scanner.")
    parser.add_argument("--wings-root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--upstream-root", type=Path, default=None)
    parser.add_argument("--baseline", type=str, default="01d014a")
    parser.add_argument("--json", action="store_true", help="Emit deterministic JSON.")
    parser.add_argument("--out", type=Path, default=None, help="Write report to file path.")
    parser.add_argument("--max-md-items", type=int, default=100, help="Max list items per Markdown section (0 = unlimited).")
    parser.add_argument("--fail-on-gpui-footgun", action="store_true", help="Exit 1 if any high-confidence GPUI footgun is found.")
    args = parser.parse_args(argv)
    if not args.wings_root.is_dir():
        sys.stderr.write(f"parity_scan: wings root does not exist: {args.wings_root}\n")
        return 1
    report = run_scan(args.wings_root, args.upstream_root, args.baseline)
    rendered = json.dumps(report, indent=2, sort_keys=True) + "\n" if args.json else render_markdown(report, args.max_md_items)
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(rendered, encoding="utf-8")
    else:
        try:
            sys.stdout.write(rendered)
            sys.stdout.flush()
        except BrokenPipeError:
            pass
    return 1 if args.fail_on_gpui_footgun and report["gpui_footguns"]["counts"]["high_confidence"] > 0 else 0


if __name__ == "__main__":
    raise SystemExit(main())
