#!/usr/bin/env python3
"""List public leaf-crate functions, pub(crate)/pub wings-app functions, enum
variants, and saved-but-unread or unallowlisted settings that have no uses
outside tests and demo/fixture/bench code.

Heuristic scanner (stdlib only; no rustc/syn). Strips comments, strings, and
#[cfg(test)] items, then compares definitions against production identifiers.
Verify every hit by reading the source before connecting or removing it.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

SKIP_DEF_CRATES = {"wings-i18n", "wings-icons", "wings-tokens"}
DEMO_SUBSTRS = (
    "state_presets",
    "fixture_loader",
    "fixture_parse",
    "fixture_settle",
    "fixture_state",
    "golden_state",
    "render_state",
    "render_states",
    "refetch_test_harness",
    "bench",
)
DEMO_DIRS = {"benches", "examples", "fixtures", "tests", "bench"}
TEST_FILE_RE = re.compile(r"(^tests?\.rs$|_tests?\.rs$|^test_.*\.rs$)")
NON_APP_BIN_PREFIX = "crates/wings-app/src/bin/"
IDENT_RE = re.compile(r"\b[A-Za-z_][A-Za-z0-9_]*\b")
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
PATH_ATTR_RE = re.compile(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]')
FN_DEF_RE = re.compile(
    r"(?P<vis>pub(?:\s*\(\s*crate\s*\))?)\s+"
    r"(?:(?:default|const|async|unsafe)\s+)*"
    r"(?:extern\s+)*fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\b"
)
ENUM_DEF_RE = re.compile(
    r"(?P<vis>pub(?:\s*\(\s*crate\s*\))?)\s+enum\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\b"
)
VARIANT_RE = re.compile(r"^\s*(?:(?:#\s*\[[^\]]*\]\s*)*)(?P<name>[A-Z][A-Za-z0-9_]*)\b")
SHARED_PREF_PREFIX = "hermes.desktop.sidebar.gatewayGroups.v1."
BRIDGED_SHARED_KEYS = {
    "hermes.desktop.statusbarVisible.v2",
    "hermes.desktop.statusbarHidden.v2",
}


def strip_comments_and_strings(src: str) -> str:
    """Replace comments and string/char literals with spaces, preserving newlines."""
    out: list[str] = []
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                i += 1
            continue
        if c == "/" and i + 1 < n and src[i + 1] == "*":
            depth, i = 1, i + 2
            while i < n and depth > 0:
                if src[i] == "\n":
                    out.append("\n")
                    i += 1
                elif src[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif src[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            out.append(" ")
            continue
        prev_ident = i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_")
        if not prev_ident and c in ("r", "b", "c") and i + 1 < n:
            j = i + 1 if (c in ("b", "c") and src[i + 1] == "r") else i
            if src[j] == "r":
                k = j + 1
                while k < n and src[k] == "#":
                    k += 1
                if k < n and src[k] == '"':
                    end_seq = '"' + "#" * (k - j - 1)
                    k += 1
                    while k < n and not src.startswith(end_seq, k):
                        if src[k] == "\n":
                            out.append("\n")
                        k += 1
                    out.append(" ")
                    i = min(n, k + len(end_seq))
                    continue
        if not prev_ident and c in ("b", "c") and i + 1 < n and src[i + 1] == '"':
            i += 2
            while i < n and src[i] != '"':
                if src[i] == "\\":
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            out.append(" ")
            i = min(n, i + 1)
            continue
        if c == '"':
            i += 1
            while i < n and src[i] != '"':
                if src[i] == "\\":
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            out.append(" ")
            i = min(n, i + 1)
            continue
        if c == "'" and i + 1 < n:
            if src[i + 1] == "\\":
                end = src.find("'", i + 2)
                if end != -1 and end - i <= 12:
                    out.append(" ")
                    i = end + 1
                    continue
            elif i + 2 < n and src[i + 2] == "'":
                out.append(" ")
                i += 3
                continue
        out.append(c)
        i += 1
    return "".join(out)


def find_cfg_test_paths(raw: str, parent: Path) -> set[Path]:
    found: set[Path] = set()
    for m in CFG_TEST_RE.finditer(raw):
        pm = PATH_ATTR_RE.match(raw[m.end() : m.end() + 260].lstrip())
        if pm:
            found.add((parent / pm.group(1)).resolve())
    return found


def strip_cfg_test_items(code: str) -> tuple[str, str]:
    prod: list[str] = []
    test: list[str] = []
    i, n = 0, len(code)
    while i < n:
        m = CFG_TEST_RE.search(code, i)
        if not m:
            prod.append(code[i:])
            break
        prod.append(code[i : m.start()])
        j = m.end()
        while j < n:
            while j < n and code[j].isspace():
                j += 1
            if j < n and code[j] == "#":
                b = code.find("[", j)
                if b == -1:
                    break
                depth, j = 1, b + 1
                while j < n and depth > 0:
                    depth += 1 if code[j] == "[" else (-1 if code[j] == "]" else 0)
                    j += 1
            else:
                break
        depth, saw_brace = 0, False
        while j < n:
            ch = code[j]
            if ch == "{":
                depth += 1
                saw_brace = True
            elif ch == "}":
                depth -= 1
                if saw_brace and depth == 0:
                    j += 1
                    break
            elif ch == ";" and depth == 0 and not saw_brace:
                j += 1
                break
            j += 1
        chunk = code[m.start() : j]
        prod.append(re.sub(r"[^\n]", " ", chunk))
        test.append(chunk)
        i = j
    return "".join(prod), "".join(test)


def non_prod_kind(rel: str, abs_path: Path, cfg_test_paths: set[Path]) -> str | None:
    if abs_path in cfg_test_paths:
        return "test"
    parts = rel.split("/")
    for part in parts[:-1]:
        if part in DEMO_DIRS:
            return "test" if part == "tests" else "demo"
    name = parts[-1]
    if TEST_FILE_RE.search(name):
        return "test"
    if rel.startswith(NON_APP_BIN_PREFIX) or any(s in name for s in DEMO_SUBSTRS):
        return "demo"
    return None


def trait_impl_spans(code: str) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    n = len(code)
    for m in re.finditer(r"\bimpl\b", code):
        j, angle, paren, body_start = m.end(), 0, 0, -1
        while j < n:
            ch = code[j]
            if ch == "<":
                angle += 1
            elif ch == ">" and angle > 0:
                angle -= 1
            elif ch == "(":
                paren += 1
            elif ch == ")" and paren > 0:
                paren -= 1
            elif ch == "{" and angle == 0 and paren == 0:
                body_start = j
                break
            elif ch == ";" and angle == 0 and paren == 0:
                break
            j += 1
        if body_start == -1:
            continue
        header = re.split(r"\bwhere\b", code[m.end() : body_start], maxsplit=1)[0]
        flat, d = [], 0
        for ch in header:
            if ch == "<":
                d += 1
            elif ch == ">":
                d = max(0, d - 1)
            elif d == 0:
                flat.append(ch)
        if re.search(r"\bfor\b", "".join(flat)):
            depth, k = 1, body_start + 1
            while k < n and depth > 0:
                depth += 1 if code[k] == "{" else (-1 if code[k] == "}" else 0)
                k += 1
            spans.append((body_start, k))
    return spans


def line_of(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def extract_variants(code: str, raw: str, rel: str, crate: str) -> list[dict]:
    out: list[dict] = []
    n = len(code)
    for m in ENUM_DEF_RE.finditer(code):
        vis = m.group("vis").replace(" ", "")
        if crate != "wings-app" and vis != "pub":
            continue
        j = m.end()
        while j < n and code[j] not in "{;":
            j += 1
        if j >= n or code[j] != "{":
            continue
        depth, k = 1, j + 1
        while k < n and depth > 0:
            depth += 1 if code[k] == "{" else (-1 if code[k] == "}" else 0)
            k += 1
        pre = raw[max(0, m.start() - 600) : m.start()]
        serde = "Deserialize" in pre and "derive" in pre
        body = code[j + 1 : k - 1]
        start = bd = pd = sd = 0
        for idx, ch in enumerate(body + ","):
            if ch == "{":
                bd += 1
            elif ch == "}":
                bd -= 1
            elif ch == "(":
                pd += 1
            elif ch == ")":
                pd -= 1
            elif ch == "[":
                sd += 1
            elif ch == "]":
                sd -= 1
            elif ch == "," and bd == 0 and pd == 0 and sd == 0:
                vm = VARIANT_RE.match(body[start:idx])
                if vm:
                    out.append(
                        {
                            "crate": crate,
                            "file": rel,
                            "line": line_of(code, j + 1 + start + vm.start("name")),
                            "enum": m.group("name"),
                            "variant": vm.group("name"),
                            "vis": vis,
                            "serde": serde,
                        }
                    )
                start = idx + 1
    return out


def raw_before_mod_tests(raw: str) -> str:
    cm = CFG_TEST_RE.search(raw)
    if cm and "mod tests" in raw[cm.end() : cm.end() + 40]:
        return raw[: cm.start()]
    return raw


def scan_settings(root: Path, prod_files: list[tuple[Path, str, str]]) -> dict:
    saved: dict[str, list[str]] = defaultdict(list)
    read: set[str] = set()
    consts: dict[str, str] = {}
    const_re = re.compile(r'\bconst\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"')
    ins_lit = re.compile(r'\.insert\(\s*"([^"]+)"(?:\.to_owned\(\)|\.into\(\))?\s*,')
    ins_c = re.compile(r"\.insert\(\s*([A-Z][A-Z0-9_]+)(?:\.to_owned\(\)|\.into\(\))?\s*,")
    get_lit = re.compile(r'\.(?:get|get_mut|contains_key)\(\s*"([^"]+)"\s*\)')
    get_c = re.compile(r"\.(?:get|get_mut|contains_key)\(\s*([A-Z][A-Z0-9_]+)\s*\)")

    for abs_p, rel, _ in prod_files:
        if "pref" in rel.lower():
            raw = raw_before_mod_tests(abs_p.read_text(encoding="utf-8", errors="replace"))
            consts.update(const_re.findall(raw))
    for abs_p, rel, _ in prod_files:
        if "pref" not in rel.lower():
            continue
        raw = raw_before_mod_tests(abs_p.read_text(encoding="utf-8", errors="replace"))
        for m in ins_lit.finditer(raw):
            saved[m.group(1)].append(f"{rel}:{line_of(raw, m.start())}")
        for m in ins_c.finditer(raw):
            saved[consts.get(m.group(1), m.group(1))].append(f"{rel}:{line_of(raw, m.start())}")
        read.update(get_lit.findall(raw))
        read.update(consts.get(k, k) for k in get_c.findall(raw))

    allowed: set[str] = set()
    ps_path = root / "crates/wings-app/src/prefs_shared.rs"
    if ps_path.is_file():
        ps = raw_before_mod_tests(ps_path.read_text(encoding="utf-8", errors="replace"))
        am = re.search(r"ALLOWED_SHARED_UI_PREF_KEYS:\s*&\[&str\]\s*=\s*&\[(.*?)\];", ps, re.S)
        if am:
            allowed.update(re.findall(r'"([^"]+)"', am.group(1)))

    unallowlisted: list[dict] = []
    for abs_p, rel, crate in prod_files:
        if crate != "wings-app" or rel.endswith("prefs_shared.rs"):
            continue
        raw = raw_before_mod_tests(abs_p.read_text(encoding="utf-8", errors="replace"))
        if not any(t in raw for t in ("schedule_shared_ui_prefs_update", "set_entry(", "load_shared_ui_prefs")):
            continue
        for cname, val in const_re.findall(raw):
            if (
                val.startswith("hermes.")
                and val not in allowed
                and val not in BRIDGED_SHARED_KEYS
                and not val.startswith(SHARED_PREF_PREFIX)
            ):
                unallowlisted.append({"key": val, "const": cname, "file": rel})

    return {
        "unread_pref_keys": [{"key": k, "saved_at": v} for k, v in sorted(saved.items()) if k not in read],
        "unallowlisted_shared_keys": sorted(unallowlisted, key=lambda x: (x["key"], x["file"])),
    }


def scan_branches(root: Path, base: str, branches: list[str], names: set[str]) -> dict[str, list[str]]:
    hits: dict[str, set[str]] = defaultdict(set)
    for b in branches:
        chk = subprocess.run(["git", "-C", str(root), "rev-parse", "--verify", b], capture_output=True)
        if chk.returncode != 0:
            continue
        diff = subprocess.run(
            ["git", "-C", str(root), "diff", "-U0", f"{base}...{b}", "--", "crates/"],
            capture_output=True,
            text=True,
            errors="replace",
        ).stdout
        added = "\n".join(ln[1:] for ln in diff.splitlines() if ln.startswith("+") and not ln.startswith("+++"))
        for tok in set(IDENT_RE.findall(added)) & names:
            hits[tok].add(b)
    return {k: sorted(v) for k, v in hits.items()}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--root", default=".")
    ap.add_argument("--base", default="HEAD~0")
    ap.add_argument("--branches", default="", help="Comma-separated git refs to tag symbol references against.")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()
    root = Path(args.root).resolve()

    all_rs = sorted((root / "crates").rglob("*.rs"))
    cfg_test_paths: set[Path] = set()
    for p in all_rs:
        cfg_test_paths |= find_cfg_test_paths(p.read_text(encoding="utf-8", errors="replace"), p.parent)

    prod_files: list[tuple[Path, str, str]] = []
    by_crate: dict[str, list[tuple[str, str, str]]] = defaultdict(list)
    prod_ids: Counter[str] = Counter()
    app_ids: Counter[str] = Counter()
    test_ids: Counter[str] = Counter()

    for p in all_rs:
        rel = p.relative_to(root).as_posix()
        crate = rel.split("/")[1]
        raw = p.read_text(encoding="utf-8", errors="replace")
        stripped = strip_comments_and_strings(raw)
        if non_prod_kind(rel, p.resolve(), cfg_test_paths) is not None:
            test_ids.update(IDENT_RE.findall(stripped))
            continue
        pc, tc = strip_cfg_test_items(stripped)
        test_ids.update(IDENT_RE.findall(tc))
        ids = IDENT_RE.findall(pc)
        prod_ids.update(ids)
        if crate == "wings-app":
            app_ids.update(ids)
        prod_files.append((p, rel, crate))
        by_crate[crate].append((rel, pc, raw))

    reexports: Counter[str] = Counter()
    for items in by_crate.values():
        for _, pc, _ in items:
            for m in re.finditer(r"\bpub\s+use\b[^;]+;", pc):
                reexports.update(IDENT_RE.findall(m.group(0)))

    fn_defs, variants = [], []
    for crate, items in sorted(by_crate.items()):
        if crate in SKIP_DEF_CRATES:
            continue
        for rel, pc, raw in items:
            if rel.endswith("/generated.rs"):
                continue
            tspans = trait_impl_spans(pc)
            for m in FN_DEF_RE.finditer(pc):
                vis = m.group("vis").replace(" ", "")
                name = m.group("name")
                if name == "main" or (crate != "wings-app" and vis != "pub"):
                    continue
                if any(a <= m.start() < b for a, b in tspans):
                    continue
                pre = raw[max(0, m.start() - 120) : m.start()]
                if any(t in pre for t in ("no_mangle", "#[test]", "gpui::test")):
                    continue
                semi, brace = pc.find(";", m.end()), pc.find("{", m.end())
                if semi != -1 and (brace == -1 or semi < brace):
                    continue
                fn_defs.append((crate, rel, line_of(pc, m.start("name")), vis, name))
            variants.extend(extract_variants(pc, raw, rel, crate))

    unused_fns = []
    for crate, rel, line, vis, name in fn_defs:
        total = app_ids[name] if (crate == "wings-app" and vis == "pub(crate)") else prod_ids[name]
        other = total - 1
        reexp = reexports[name] if vis == "pub" else 0
        if other == 0 or (0 < other <= reexp and crate != "wings-app"):
            unused_fns.append(
                {
                    "crate": crate,
                    "file": rel,
                    "line": line,
                    "vis": vis,
                    "name": name,
                    "prod_uses": other,
                    "reexports": reexp,
                    "test_demo_uses": test_ids[name],
                }
            )

    branches = [b.strip() for b in args.branches.split(",") if b.strip()]
    if branches and unused_fns:
        bhits = scan_branches(root, args.base, branches, {f["name"] for f in unused_fns})
        for f in unused_fns:
            if f["name"] in bhits:
                f["branches"] = bhits[f["name"]]

    unused_variants = []
    for ev in variants:
        if ev["serde"]:
            continue
        total = app_ids[ev["variant"]] if (ev["crate"] == "wings-app" and ev["vis"] == "pub(crate)") else prod_ids[ev["variant"]]
        if total - 1 == 0:
            unused_variants.append({**ev, "test_demo_uses": test_ids[ev["variant"]]})

    report = {
        "prod_files": len(prod_files),
        "fn_defs_checked": len(fn_defs),
        "unused_fns": unused_fns,
        "unused_variants": unused_variants,
        "settings": scan_settings(root, prod_files),
    }
    if args.json:
        print(json.dumps(report, indent=2))
        return 0
    print(
        f"prod_files={len(prod_files)} fn_defs={len(fn_defs)} "
        f"unused_fns={len(unused_fns)} unused_variants={len(unused_variants)}"
    )
    for f in unused_fns:
        br = f" branches={','.join(f['branches'])}" if "branches" in f else ""
        print(f"FN  {f['crate']:16s} {f['vis']:10s} {f['name']}  {f['file']}:{f['line']}  t={f['test_demo_uses']}{br}")
    for v in unused_variants:
        print(f"VAR {v['crate']:16s} {v['enum']}::{v['variant']}  {v['file']}:{v['line']}  t={v['test_demo_uses']}")
    for s in report["settings"]["unread_pref_keys"]:
        print(f"SET unread {s['key']}  {s['saved_at']}")
    for s in report["settings"]["unallowlisted_shared_keys"]:
        print(f"SET unallowlisted {s['key']}  ({s['const']} in {s['file']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
