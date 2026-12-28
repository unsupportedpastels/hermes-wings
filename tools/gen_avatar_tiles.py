"""Cut Desktop's agent avatar sheet into one WebP per avatar for the Overview pane.

The Overview shows a single 88 px avatar, so it reads only that tile at the sheet's full detail
(160 px) instead of decoding all 256.

Usage: python3 tools/gen_avatar_tiles.py <desktop>/src/assets/agent-avatars-sheet.avif <out.bin>

Output: 257 little-endian u32 offsets, then the 256 WebP files in row order.
"""

import io
import struct
import sys

from PIL import Image

GRID = 16
QUALITY = 82


def main() -> None:
    source, target = sys.argv[1:]
    sheet = Image.open(source).convert("L")
    edge = sheet.width // GRID
    if sheet.size != (edge * GRID, edge * GRID):
        raise SystemExit(f"unexpected sheet size {sheet.size}")
    tiles = []
    for slot in range(GRID * GRID):
        x, y = slot % GRID * edge, slot // GRID * edge
        out = io.BytesIO()
        tile = sheet.crop((x, y, x + edge, y + edge))
        tile.convert("RGB").save(out, "WEBP", quality=QUALITY, method=6)
        tiles.append(out.getvalue())
    offsets, at = [], 4 * (len(tiles) + 1)
    for tile in tiles:
        offsets.append(at)
        at += len(tile)
    offsets.append(at)
    with open(target, "wb") as out:
        out.write(struct.pack(f"<{len(offsets)}I", *offsets))
        out.write(b"".join(tiles))
    print(f"{len(tiles)} tiles of {edge} px, {at} bytes")


if __name__ == "__main__":
    main()
