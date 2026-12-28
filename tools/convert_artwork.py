#!/usr/bin/env python3
"""Convert Hermes Desktop's background plates and card art into a format GPUI decodes.

GPUI 0.3.0 has no AVIF decoder, so each plate is decoded and stored as WebP at the same pixel size.
Quality 95 keeps the plates above 41 dB PSNR against main's own (already lossy) files, and the wing
is stored without loss.

    python3 -B tools/convert_artwork.py --desktop <hermes>/apps/desktop           # write
    python3 -B tools/convert_artwork.py --desktop <hermes>/apps/desktop --check   # verify

`--check` compares decoded pixels within a tolerance, so another WebP encoder build stays green.
Requires Pillow with AVIF and WebP support (build-time only; never a runtime dependency).
"""

from __future__ import annotations

import argparse
import hashlib
import io
import math
import sys
from pathlib import Path

SOURCE_DIR = "src/assets"
OUTPUT_DIR = "crates/wings-icons/assets/artwork"
MIN_PSNR = 40.0
# The wing is saturated blue, which WebP's halved color resolution visibly softens (36 dB).
LOSSLESS = 100
# Name, WebP quality, SHA-256 of main's AVIF.
PLATES = {
    "artwork-angel": (95, "ff88d6ea5b4b922f3ed2ca43181e061f5d80b6e9584205496f72501d32bdc9ef"),
    "artwork-ascend": (95, "82c7c756c605fce3aff5f4dcde072ab1e8f8a1b4ef0f67bc2d96b7e0f5323e4e"),
    "artwork-cathedral": (95, "c21acb9f03e75abd4bcc7f90707b41b7e364055e408df984421cc9bb674a2eb3"),
    "artwork-forest": (95, "aa9c6344e4ed1d67ac7cf797d336412de124857dba0783f4a6d5eb6deeb65d4f"),
    "artwork-karborn": (90, "fcd1b7484c16cb81157a0780f9a1b51a5d7ec3966565fcf6f7a6da6dd4551b6f"),
    "artwork-lattice": (95, "fd566c12c9b27f10f404786441493bb35519f77c8b77ac2ae7b9aeed2b9ea414"),
    "artwork-sword": (95, "8569228384b3ff688619d0709153a35254c9efab3951c6d80e7e0a90daef9533"),
    "artwork-throne": (95, "5366f8ea14650433a07885c4f368eb00dce1f32508e18d732f30a7f0ccbfbc11"),
    "artwork-wing": (LOSSLESS, "292f9666ed33d289152ff7d09197a3ec1f7e64e23a75e0c4196446ab9eec3c5b"),
    "artwork-wing-ghost": (95, "36e55bc7341c3122f15e65a6a8af236d133bdfee7cc63422e7a066369aae0c47"),
    "settings-agent-lattice": (95, "9c28cb6f436d3b8087b8d348ff8f655ec8e3456ab30b8b4cb053c9e5e4b8f155"),
}


def psnr(a, b) -> float:
    """Peak signal to noise over black, so color hidden by full transparency does not count."""
    from PIL import Image, ImageChops, ImageStat

    def flat(image):
        base = Image.new("RGBA", image.size, (0, 0, 0, 255))
        return Image.alpha_composite(base, image.convert("RGBA")).convert("RGB")

    stat = ImageStat.Stat(ImageChops.difference(flat(a), flat(b)))
    mean = sum(stat.sum2) / sum(stat.count)
    return 10 * math.log10(255 * 255 / mean) if mean else math.inf


def main(argv: list[str] | None = None) -> int:
    from PIL import Image

    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--desktop", type=Path, required=True, help="Path to the apps/desktop source tree")
    parser.add_argument("--check", action="store_true", help="Fail when a committed plate differs from its source")
    args = parser.parse_args(argv)

    output_dir = Path(__file__).resolve().parent.parent / OUTPUT_DIR
    failed = False
    total = 0
    for name, (quality, pin) in PLATES.items():
        data = (args.desktop / SOURCE_DIR / f"{name}.avif").read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        if digest != pin:
            raise SystemExit(f"{name}: sha256 {digest} != pinned {pin}; review the new art, then update the pin")
        source = Image.open(io.BytesIO(data))
        source.load()
        output = output_dir / f"{name}.webp"
        if not args.check:
            output.parent.mkdir(parents=True, exist_ok=True)
            source.save(output, "WEBP", quality=quality, lossless=quality == LOSSLESS, method=6, alpha_quality=95)
        with Image.open(output) as image:
            same_size = image.size == source.size
            quality_db = psnr(source, image) if same_size else 0.0
        ok = quality_db >= MIN_PSNR
        failed |= not ok
        total += output.stat().st_size
        print(f"{name}: {source.size[0]}x{source.size[1]} {output.stat().st_size} bytes {quality_db:.1f} dB {'OK' if ok else 'STALE'}")
    print(f"total {total} bytes")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
