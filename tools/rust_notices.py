#!/usr/bin/env python3
"""Check the linked Rust inventory. Use --write to refresh part 1 and review the diff.

Keep reviewed notices for existing versions. A new license combination or a
nonstandard license text needs a human choice, not an invented copyright.
"""

import argparse
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
NOTICE = ROOT / "THIRD-PARTY-NOTICES.txt"
SYSTEMS = {
    "Linux": "unknown-linux-gnu",
    "Windows": "pc-windows-msvc",
    "macOS": "apple-darwin",
}
HEADING = "1. Rust crates linked into the program"
SYSTEM_NOTE = (
    "WebKitGTK and other system libraries are loaded from the system and are not "
    "included in Wings."
)
ENTRY = re.compile(r"(?m)^([\w-]+ \d+\.\S+)\n(?=  License: )")
PLATFORMS = re.compile(r"(?: \(|; )only on ([^)]+)\)$")


def cargo(*args):
    return subprocess.check_output(["cargo", *args, "--locked"], cwd=ROOT, text=True)


def linked():
    """Cargo metadata includes features from tests. Intersect with the app's
    target-specific normal edges, excluding procedural macros and their trees.
    No cross-linker or target SDK is needed.
    """
    packages = {}
    platforms = defaultdict(set)
    for system, suffix in SYSTEMS.items():
        for cpu in ("x86_64", "aarch64"):
            target = f"{cpu}-{suffix}"
            data = json.loads(
                cargo("metadata", "--format-version", "1", "--filter-platform", target)
            )
            by_name = {f"{p['name']} {p['version']}": p for p in data["packages"]}
            tree = cargo(
                "tree",
                "--target",
                target,
                "-p",
                "wings-app",
                "--edges",
                "normal,no-proc-macro",
                "--prefix",
                "none",
                "--format",
                "{p}",
            )
            for line in tree.splitlines():
                name, version, *_ = line.split()
                key = name + " " + version.removeprefix("v")
                package = by_name[key]
                if package["id"] not in data["workspace_members"]:
                    packages[key] = package
                    platforms[key].add(system)
    return packages, platforms


def parse(text):
    start = text.index("\n" + HEADING) + 1
    end = text.index("Rust standard library ", start)
    count = int(re.match(re.escape(HEADING) + r" \((\d+)\)", text[start:])[1])
    entries = list(ENTRY.finditer(text, start, end))
    blocks = {}
    for i, match in enumerate(entries):
        key = match[1]
        if key in blocks:
            raise ValueError(f"duplicate notice: {key}")
        stop = entries[i + 1].start() if i + 1 < len(entries) else end
        blocks[key] = text[match.start() : stop].rstrip()
    return count, blocks


def checks(text, platforms):
    count, blocks = parse(text)
    texts = set(re.findall(r"(?m)^\[(T\d+)\] ", text))
    for key, block in blocks.items():
        for ref in re.findall(r"\bT\d+\b", block.splitlines()[1]):
            if ref not in texts:
                yield f"missing license text: {ref} for {key}"
    if count != len(blocks):
        yield f"heading says {count} crates, found {len(blocks)}"
    for key in sorted(platforms.keys() - blocks.keys()):
        yield f"missing: {key}"
    for key in sorted(blocks.keys() - platforms.keys()):
        yield f"not linked: {key}"
    for key in sorted(platforms.keys() & blocks.keys()):
        line = blocks[key].splitlines()[1]
        match = PLATFORMS.search(line)
        actual = set(match[1].split(" and ")) if match else set(SYSTEMS)
        if actual != platforms[key]:
            yield f"wrong platforms: {key}, expected {', '.join(sorted(platforms[key]))}"


# Nonstandard texts are reviewed in part 7, not inferred from an SPDX substring.
SPECIAL = {
    "encoding_rs 0.8.44": "MIT AND BSD-3-Clause [T1, T45]",
    "libloading 0.8.9": "ISC [T46]",
    "xkbcommon 0.8.0": "MIT [T1, T47]",
    "accesskit_atspi_common 0.19.1": "MIT AND BSD-3-Clause [T1, T48]",
}


def new_notice(key, package):
    directory = Path(package["manifest_path"]).parent
    files = [
        f
        for f in directory.iterdir()
        if f.is_file() and f.name.lower().startswith("license")
    ]
    choice = SPECIAL.get(key)
    if not choice:
        options = re.split(r" OR |/", package["license"] or "")
        if "MIT" in options:
            choice = "MIT [T1]"
        elif "Apache-2.0" in options:
            choice = "Apache-2.0 [T2]"
        else:
            raise ValueError(f"review the license for {key}")
    if not files:
        choice += " (the package itself holds no license text)"
    source = (
        package["repository"]
        or f"https://crates.io/crates/{package['name']}/{package['version']}"
    )
    credits = []
    for file in sorted(files):
        name = file.name.lower()
        if any(x in name for x in ("gpl", "zlib")) or (
            "apache" in name and choice.startswith("MIT")
        ):
            continue
        for line in file.read_text(encoding="utf-8").splitlines():
            if re.match(r"^Copyright (?!\[|HOLDERS|notice |license )", line.strip()):
                credits.append(line.strip().replace("`", ""))
    # Some crates ship no license file or put additional notices in source headers.
    if package["name"] in {"zed-xim-ctext", "zed-xim-parser"}:
        # Workspace license shipped in the parent crate, not its two subcrates.
        parent = directory.parent / f"zed-xim-{package['version']}" / "LICENSE"
        credits.extend(
            line
            for line in parent.read_text(encoding="utf-8").splitlines()
            if line.startswith("Copyright ")
        )
    if package["name"] in {
        "accesskit_atspi_common",
        "accesskit_unix",
        "ashpd",
        "linebender_resource_handle",
        "rustc-hash",
        "scoped-tls",
        "unicode-width",
        "x11rb",
        "xkeysym",
    }:
        for file in sorted((directory / "src").rglob("*.rs")):
            for line in file.read_text(encoding="utf-8").splitlines()[:10]:
                if re.match(r"^// +Copyright ", line):
                    credits.append(line.lstrip("/ ").split(" See the ")[0])
    if package["name"] == "is-wsl":
        for line in (directory / "src/lib.rs").read_text(encoding="utf-8").splitlines():
            if line.startswith("// Copyright "):
                credits.append(line[3:])
    result = [key, f"  License: {choice}", f"  Source: {source}"]
    result.extend("  " + line for line in dict.fromkeys(credits))
    return "\n".join(result)


def on_systems(block, systems):
    lines = block.splitlines()
    line = PLATFORMS.sub(lambda m: ")" if m[0].startswith(";") else "", lines[1])
    if systems != set(SYSTEMS):
        suffix = "only on " + " and ".join(sorted(systems)) + ")"
        line = (line[:-1] + "; " if line.endswith(")") else line + " (") + suffix
    lines[1] = line
    return "\n".join(lines)


def refresh(text, packages, platforms):
    count, blocks = parse(text)
    prefix = text[: ENTRY.search(text).start()].replace(
        f"{HEADING} ({count})", f"{HEADING} ({len(packages)})"
    )
    if SYSTEM_NOTE not in prefix:
        prefix = prefix.rstrip() + "\n" + SYSTEM_NOTE + "\n\n"
    rows = []
    for key in sorted(packages):
        entry = blocks.get(key) or new_notice(key, packages[key])
        rows.append(on_systems(entry, platforms[key]))
    return (
        prefix + "\n".join(rows) + "\n" + text[text.index("Rust standard library ") :]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="refresh the inventory")
    mode.add_argument(
        "--check", action="store_true", help="compare without writing (default)"
    )
    args = parser.parse_args()
    packages, platforms = linked()
    text = NOTICE.read_text(encoding="utf-8")
    if args.write:
        text = refresh(text, packages, platforms)
    errors = list(checks(text, platforms))
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    if args.write:
        NOTICE.write_text(text, encoding="utf-8", newline="\n")
    print(f"Rust notices: {len(platforms)} linked crates across {', '.join(SYSTEMS)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
