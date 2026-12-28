#!/usr/bin/env python3
"""Convert the Hermes Desktop agent-card CRT texture into a format GPUI decodes.

Desktop ships `apps/desktop/src/assets/sidebar-agent-crt.avif` (612x1329, 8-bit gray,
`portal-sidebar.css:1660`). GPUI 0.3.0 has no AVIF decoder, so this step decodes the source and
re-encodes the same pixels as lossless WebP. Nothing is resized, cropped, or recolored.

    python3 -B tools/convert_card_texture.py --desktop <hermes>/apps/desktop           # write
    python3 -B tools/convert_card_texture.py --desktop <hermes>/apps/desktop --check   # verify

`--check` compares decoded pixels, not bytes, so a different WebP encoder build stays green.
Requires Pillow with AVIF and WebP support (build-time only; never a runtime dependency).
"""

from __future__ import annotations

import argparse
import hashlib
import io
import sys
from pathlib import Path

SOURCE_REL = "src/assets/sidebar-agent-crt.avif"
OUTPUT_REL = "crates/wings-icons/assets/texture/sidebar-agent-crt.webp"
SOURCE_SHA256 = "793f54ec6deee89a0b75b5dba0584a9360c2b2a875372569dfe4aef6e812e895"
EXPECTED_SIZE = (612, 1329)


def decode_source(desktop: Path):
    from PIL import Image

    data = (desktop / SOURCE_REL).read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if digest != SOURCE_SHA256:
        raise SystemExit(
            f"{SOURCE_REL}: sha256 {digest} != pinned {SOURCE_SHA256}; review the new art, then update the pin"
        )
    with Image.open(io.BytesIO(data)) as image:
        gray = image.convert("L")
    if gray.size != EXPECTED_SIZE:
        raise SystemExit(f"{SOURCE_REL}: size {gray.size} != {EXPECTED_SIZE}")
    return gray


def main(argv: list[str] | None = None) -> int:
    from PIL import Image

    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--desktop", type=Path, required=True, help="Path to the apps/desktop source tree")
    parser.add_argument("--check", action="store_true", help="Fail when the committed asset differs from the source")
    args = parser.parse_args(argv)

    output = Path(__file__).resolve().parent.parent / OUTPUT_REL
    gray = decode_source(args.desktop)
    if args.check:
        with Image.open(output) as image:
            same = image.size == gray.size and image.convert("L").tobytes() == gray.tobytes()
        print(f"{OUTPUT_REL}: {'OK' if same else 'STALE'}")
        return 0 if same else 1
    output.parent.mkdir(parents=True, exist_ok=True)
    gray.convert("RGB").save(output, "WEBP", lossless=True, method=6, exact=True)
    print(f"wrote {OUTPUT_REL} ({output.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
