#!/usr/bin/env python3
"""Gate 4 visual diff and self-contained HTML gallery generator for Wings.

Primary backend: Pillow (PIL) + NumPy (works in a virtualenv or system
Python when installed). Falls back to a pure-Python stdlib PNG codec
(8-bit non-interlaced RGB/RGBA) if Pillow or NumPy is unavailable.

For each matched state:
  - Builds a 3-up composite: Reference | Wings | Amplified Diff Heatmap
  - Computes pixel diff %, RMSE (0..255 and normalized 0..1), max channel diff,
    and bounding box of differing pixels
  - Computes per-probe sRGB -> CIE XYZ (D65) -> CIE L*a*b* -> CIE76 Delta-E
    whenever matching `<id>.meta.json` files exist
  - Emits `diff-report.json` (sorted worst-first, with `triage_queue` for
    vision-model inspection) and a self-contained `gallery.html`
  - Exits 0 if every state passes all thresholds and assertions, else 1.
"""

from __future__ import annotations

import argparse
import base64
import errno
import html
import io
import json
import math
import os
import stat
import statistics
import struct
import sys
import tempfile
import urllib.parse
import zlib
from pathlib import Path
from typing import Any, BinaryIO

try:
    import numpy as np
    from PIL import Image, ImageDraw, ImageFont

    HAS_PIL_NUMPY = True
except ImportError:
    np = None
    Image = None
    ImageDraw = None
    ImageFont = None
    HAS_PIL_NUMPY = False

PNG_SIG = b"\x89PNG\r\n\x1a\n"
HEADER_H = 28
FOOTER_H = 24
DIVIDER_W = 2
MAX_IMAGE_PIXELS = 89_478_485
MAX_HEATMAP_GAIN = 1_000_000.0
MULTI_TOLERANCES: tuple[int, ...] = (2, 8, 20)

STATUS_SEVERITY = {
    "decode-error": 0,
    "size-mismatch": 1,
    "missing-both": 2,
    "missing-ref": 3,
    "missing-wings": 4,
    "fail": 5,
    "pass": 6,
}


# ---------------------------------------------------------------------------
# Color math: sRGB (0..255) -> CIE XYZ (D65) -> CIE L*a*b* -> CIE76 Delta-E
# ---------------------------------------------------------------------------

def _srgb_channel_to_linear(c: float) -> float:
    v = max(0.0, min(1.0, c / 255.0))
    return v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4


def srgb_to_lab(r: float, g: float, b: float) -> tuple[float, float, float]:
    rl = _srgb_channel_to_linear(r)
    gl = _srgb_channel_to_linear(g)
    bl = _srgb_channel_to_linear(b)

    # sRGB to CIE XYZ (D65 reference white)
    x = (0.4124564 * rl + 0.3575761 * gl + 0.1804375 * bl) / 0.95047
    y = (0.2126729 * rl + 0.7151522 * gl + 0.0721750 * bl) / 1.00000
    z = (0.0193339 * rl + 0.1191920 * gl + 0.9503041 * bl) / 1.08883

    eps = 216.0 / 24389.0
    kappa = 24389.0 / 27.0

    def f(t: float) -> float:
        return t ** (1.0 / 3.0) if t > eps else (kappa * t + 16.0) / 116.0

    fx, fy, fz = f(x), f(y), f(z)
    return (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))


def delta_e_cie76(rgb1: tuple[float, float, float], rgb2: tuple[float, float, float]) -> float:
    l1, a1, b1 = srgb_to_lab(*rgb1)
    l2, a2, b2 = srgb_to_lab(*rgb2)
    return math.sqrt((l1 - l2) ** 2 + (a1 - a2) ** 2 + (b1 - b2) ** 2)


# ---------------------------------------------------------------------------
# Pure-Python minimal PNG fallback (8-bit non-interlaced RGB/RGBA)
# ---------------------------------------------------------------------------

def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def _reject_json_constant(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant: {token}")


def _write_bytes_atomic_nofollow(path: Path, data: bytes) -> None:
    if path.is_symlink():
        raise OSError(f"refusing to write through symlink: {path}")
    if path.exists() and not path.is_file():
        raise OSError(f"refusing to overwrite non-regular file: {path}")
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
        if path.is_symlink():
            raise OSError(f"refusing to write through symlink: {path}")
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _open_regular_nofollow(path: Path) -> BinaryIO:
    if path.is_symlink():
        raise OSError(f"refusing to read symlink: {path}")
    flags = (
        os.O_RDONLY
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
        | getattr(os, "O_BINARY", 0)
    )
    try:
        fd = os.open(os.fspath(path), flags)
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise OSError(f"refusing to read symlink: {path}") from exc
        raise
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise OSError(f"refusing to read non-regular file: {path}")
        return os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise


def _read_png_stdlib(path: Path) -> tuple[int, int, bytearray]:
    with _open_regular_nofollow(path) as fh:
        data = fh.read()
    if data[:8] != PNG_SIG:
        raise ValueError("Invalid PNG signature")
    pos = 8
    w = h = 0
    bit_depth = color_type = 0
    saw_ihdr = False
    idat = bytearray()
    while pos < len(data):
        if pos + 12 > len(data):
            raise ValueError("Truncated PNG chunk header")
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        if pos + 12 + length > len(data):
            raise ValueError("Truncated PNG chunk payload")
        ctype = data[pos + 4 : pos + 8]
        chunk = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            if len(chunk) != 13:
                raise ValueError("Invalid PNG IHDR chunk length")
            w, h, bit_depth, color_type, comp, filt, interlace = struct.unpack(">IIBBBBB", chunk)
            if w == 0 or h == 0:
                raise ValueError(f"Empty PNG dimensions ({w}x{h})")
            if w * h > MAX_IMAGE_PIXELS:
                raise ValueError(f"PNG dimensions exceed limit ({w}x{h})")
            if bit_depth != 8 or color_type not in (2, 6) or comp != 0 or filt != 0 or interlace != 0:
                raise ValueError(f"Unsupported PNG format without Pillow (depth={bit_depth}, type={color_type})")
            saw_ihdr = True
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break
    if not saw_ihdr:
        raise ValueError("Missing PNG IHDR chunk")
    bpp = 4 if color_type == 6 else 3
    stride = w * bpp
    expected = h * (1 + stride)
    decomp = zlib.decompressobj()
    raw = decomp.decompress(bytes(idat), expected + 1)
    if len(raw) > expected or decomp.unconsumed_tail:
        raise ValueError("PNG image data exceeds declared dimensions")
    raw += decomp.flush()
    if not decomp.eof or len(raw) != expected:
        raise ValueError(f"Truncated PNG image data (got {len(raw)}, expected {expected})")
    rgba = bytearray(w * h * 4)
    prev = bytearray(stride)
    idx = 0
    for y in range(h):
        ftype = raw[idx]
        idx += 1
        row = bytearray(raw[idx : idx + stride])
        idx += stride
        for i in range(stride):
            a = row[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if ftype == 1:
                row[i] = (row[i] + a) & 0xFF
            elif ftype == 2:
                row[i] = (row[i] + b) & 0xFF
            elif ftype == 3:
                row[i] = (row[i] + ((a + b) >> 1)) & 0xFF
            elif ftype == 4:
                row[i] = (row[i] + _paeth(a, b, c)) & 0xFF
            elif ftype != 0:
                raise ValueError(f"Unknown PNG filter type {ftype}")
        out_row = y * w * 4
        if bpp == 4:
            rgba[out_row : out_row + w * 4] = row
        else:
            for x in range(w):
                rgba[out_row + x * 4 : out_row + x * 4 + 3] = row[x * 3 : x * 3 + 3]
                rgba[out_row + x * 4 + 3] = 255
        prev = row
    return w, h, rgba


def _write_png_stdlib(path: Path, w: int, h: int, rgb: bytes | bytearray) -> None:
    def chunk(ctype: bytes, payload: bytes) -> bytes:
        crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + ctype + payload + struct.pack(">I", crc)

    raw = bytearray()
    stride = w * 3
    for y in range(h):
        raw.append(0)
        raw.extend(rgb[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    payload = PNG_SIG + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    _write_bytes_atomic_nofollow(path, payload)


# ---------------------------------------------------------------------------
# Image comparison and 3-up composite rendering
# ---------------------------------------------------------------------------

def _heatmap_lut() -> Any:
    """256x3 LUT: black -> indigo -> magenta -> red -> yellow."""
    assert np is not None
    stops = [
        (0, (12, 12, 20)),
        (64, (98, 24, 180)),
        (128, (220, 38, 127)),
        (192, (245, 78, 30)),
        (255, (255, 240, 80)),
    ]
    lut = np.zeros((256, 3), dtype=np.uint8)
    for (x0, c0), (x1, c1) in zip(stops, stops[1:]):
        for x in range(x0, x1 + 1):
            t = (x - x0) / max(1, x1 - x0)
            lut[x] = [int(round(c0[k] + (c1[k] - c0[k]) * t)) for k in range(3)]
    return lut


HEATMAP_LUT = _heatmap_lut() if HAS_PIL_NUMPY else None


def _draw_composite_pil(
    out_path: Path,
    ref_img: Any,
    wings_img: Any,
    heat_img: Any | None,
    labels: tuple[str, str, str],
    caption: str,
    status: str,
) -> None:
    assert Image is not None and ImageDraw is not None and ImageFont is not None
    panels = [ref_img, wings_img, heat_img]
    valid = [p for p in panels if p is not None]
    pw = max((p.width for p in valid), default=320)
    ph = max((p.height for p in valid), default=180)
    total_w = pw * 3 + DIVIDER_W * 2
    total_h = HEADER_H + ph + FOOTER_H

    canvas = Image.new("RGB", (total_w, total_h), (20, 20, 26))
    draw = ImageDraw.Draw(canvas)
    font = ImageFont.load_default()

    # Header bar
    draw.rectangle([0, 0, total_w, HEADER_H], fill=(28, 28, 36))
    for i, (panel, label) in enumerate(zip(panels, labels)):
        x0 = i * (pw + DIVIDER_W)
        draw.text((x0 + 8, 8), label, fill=(232, 232, 240), font=font)
        if panel is not None:
            rgb_panel = panel.convert("RGB")
            canvas.paste(rgb_panel, (x0, HEADER_H))
        else:
            draw.rectangle([x0, HEADER_H, x0 + pw - 1, HEADER_H + ph - 1], fill=(34, 28, 32))
            draw.text((x0 + 16, HEADER_H + ph // 2 - 6), label, fill=(200, 140, 140), font=font)
        if i < 2:
            dx = x0 + pw
            draw.rectangle([dx, 0, dx + DIVIDER_W - 1, HEADER_H + ph], fill=(72, 72, 88))

    # Footer bar with status pill
    fy = HEADER_H + ph
    draw.rectangle([0, fy, total_w, total_h], fill=(24, 24, 30))
    badge_color = (22, 163, 74) if status == "pass" else ((220, 38, 38) if status == "fail" else (217, 119, 6))
    badge_text = status.upper()
    draw.rectangle([6, fy + 4, 6 + max(56, len(badge_text) * 7 + 12), total_h - 4], fill=badge_color)
    draw.text((12, fy + 7), badge_text, fill=(255, 255, 255), font=font)
    draw.text((16 + max(56, len(badge_text) * 7 + 12), fy + 7), caption, fill=(212, 212, 224), font=font)

    buf = io.BytesIO()
    canvas.save(buf, format="PNG", optimize=True)
    _write_bytes_atomic_nofollow(out_path, buf.getvalue())


def _clamp_heatmap_gain(gain: float) -> float:
    if isinstance(gain, bool) or not isinstance(gain, (int, float)) or math.isnan(gain) or gain <= 0.0:
        return 0.0
    return min(float(gain), MAX_HEATMAP_GAIN)


def _compare_images_pil(
    ref_path: Path,
    wings_path: Path,
    composite_path: Path,
    state_id: str,
    channel_tol: int,
    gain: float,
) -> tuple[dict[str, Any], str]:
    assert Image is not None and np is not None and HEATMAP_LUT is not None
    with _open_regular_nofollow(ref_path) as rf, Image.open(rf) as ri:
        ref_img = ri.convert("RGBA")
    with _open_regular_nofollow(wings_path) as wf, Image.open(wf) as wi:
        wings_img = wi.convert("RGBA")

    if ref_img.width <= 0 or ref_img.height <= 0 or wings_img.width <= 0 or wings_img.height <= 0:
        raise ValueError(f"Empty image dimensions (ref={ref_img.size}, wings={wings_img.size})")

    if ref_img.size != wings_img.size:
        metrics = {
            "ref_size": list(ref_img.size),
            "wings_size": list(wings_img.size),
            "diff_pct": None,
            "diff_pct_by_tol": None,
            "rmse": None,
            "rmse_norm": None,
            "max_channel_diff": None,
            "pixel_diff_count": None,
            "total_pixels": None,
            "bbox_of_diff": None,
        }
        _draw_composite_pil(
            composite_path,
            ref_img,
            wings_img,
            None,
            (
                f"REFERENCE ({ref_img.width}x{ref_img.height})",
                f"WINGS ({wings_img.width}x{wings_img.height})",
                "SIZE MISMATCH",
            ),
            f"{state_id} — ref {ref_img.width}x{ref_img.height} vs wings {wings_img.width}x{wings_img.height}",
            "size-mismatch",
        )
        return metrics, "size-mismatch"

    w, h = ref_img.size
    a = np.asarray(ref_img, dtype=np.int16)
    b = np.asarray(wings_img, dtype=np.int16)
    abs_diff = np.abs(a - b)
    rgb_diff = abs_diff[:, :, :3]
    per_px_max = abs_diff.max(axis=2)
    mask = per_px_max > channel_tol

    diff_count = int(mask.sum())
    total_px = int(w * h)
    diff_pct = (100.0 * diff_count / total_px) if total_px else 0.0
    diff_pct_by_tol = {
        f"tol>{tol}": (round(100.0 * int((per_px_max > tol).sum()) / total_px, 4) if total_px else 0.0)
        for tol in MULTI_TOLERANCES
    }
    rmse = float(np.sqrt(np.mean(rgb_diff.astype(np.float64) ** 2))) if total_px else 0.0
    max_ch = int(abs_diff.max()) if total_px else 0

    bbox = None
    if diff_count > 0:
        ys, xs = np.nonzero(mask)
        x0, x1 = int(xs.min()), int(xs.max())
        y0, y1 = int(ys.min()), int(ys.max())
        bbox = {"x": x0, "y": y0, "width": x1 - x0 + 1, "height": y1 - y0 + 1}

    # Build amplified heatmap blended lightly over grayscale reference so diffs stay anchored.
    safe_gain = _clamp_heatmap_gain(gain)
    mag = np.clip(rgb_diff.max(axis=2).astype(np.float32) * np.float32(safe_gain), 0, 255).astype(np.uint8)
    heat_rgb = HEATMAP_LUT[mag]
    gray = (0.299 * a[:, :, 0] + 0.587 * a[:, :, 1] + 0.114 * a[:, :, 2]).astype(np.uint8)
    underlay = np.stack([gray, gray, gray], axis=2)
    blended = np.where(mask[:, :, None], heat_rgb, (underlay * 0.25).astype(np.uint8))
    heat_img = Image.fromarray(blended, mode="RGB")

    metrics = {
        "ref_size": [w, h],
        "wings_size": [w, h],
        "diff_pct": round(diff_pct, 4),
        "_diff_pct_raw": diff_pct,
        "diff_pct_by_tol": diff_pct_by_tol,
        "rmse": round(rmse, 4),
        "rmse_norm": round(rmse / 255.0, 6),
        "max_channel_diff": max_ch,
        "pixel_diff_count": diff_count,
        "total_pixels": total_px,
        "bbox_of_diff": bbox,
        "_images": (ref_img, wings_img, heat_img),
    }
    return metrics, "matched"


def _compare_images_stdlib(
    ref_path: Path,
    wings_path: Path,
    composite_path: Path,
    channel_tol: int,
    gain: float,
) -> tuple[dict[str, Any], str]:
    rw, rh, ra = _read_png_stdlib(ref_path)
    ww, wh, wa = _read_png_stdlib(wings_path)
    if (rw, rh) != (ww, wh):
        return {
            "ref_size": [rw, rh],
            "wings_size": [ww, wh],
            "diff_pct": None,
            "diff_pct_by_tol": None,
            "rmse": None,
            "rmse_norm": None,
            "max_channel_diff": None,
            "pixel_diff_count": None,
            "total_pixels": None,
            "bbox_of_diff": None,
        }, "size-mismatch"

    total_px = rw * rh
    diff_count = 0
    tol_counts = {tol: 0 for tol in MULTI_TOLERANCES}
    sq_sum = 0.0
    max_ch = 0
    min_x, min_y, max_x, max_y = rw, rh, -1, -1
    safe_gain = _clamp_heatmap_gain(gain)
    cw = rw * 3
    comp = bytearray(cw * rh * 3)
    for y in range(rh):
        for x in range(rw):
            p = (y * rw + x) * 4
            dr = abs(ra[p] - wa[p])
            dg = abs(ra[p + 1] - wa[p + 1])
            db = abs(ra[p + 2] - wa[p + 2])
            da = abs(ra[p + 3] - wa[p + 3])
            sq_sum += dr * dr + dg * dg + db * db
            m = max(dr, dg, db, da)
            if m > max_ch:
                max_ch = m
            for tol in MULTI_TOLERANCES:
                if m > tol:
                    tol_counts[tol] += 1
            if m > channel_tol:
                diff_count += 1
                if x < min_x: min_x = x
                if y < min_y: min_y = y
                if x > max_x: max_x = x
                if y > max_y: max_y = y
                hr = min(255, int(max(dr, dg, db) * safe_gain))
                hg = min(255, int(max(dr, dg, db) * safe_gain * 0.25))
                hb = min(255, int(max(dr, dg, db) * safe_gain * 0.6))
            else:
                g = int((0.299 * ra[p] + 0.587 * ra[p + 1] + 0.114 * ra[p + 2]) * 0.25)
                hr = hg = hb = g
            o0 = (y * cw + x) * 3
            o1 = (y * cw + rw + x) * 3
            o2 = (y * cw + rw * 2 + x) * 3
            comp[o0 : o0 + 3] = ra[p : p + 3]
            comp[o1 : o1 + 3] = wa[p : p + 3]
            comp[o2 : o2 + 3] = bytes((hr, hg, hb))
    _write_png_stdlib(composite_path, cw, rh, comp)
    diff_pct = (100.0 * diff_count / total_px) if total_px else 0.0
    rmse = math.sqrt(sq_sum / (total_px * 3)) if total_px else 0.0
    bbox = {"x": min_x, "y": min_y, "width": max_x - min_x + 1, "height": max_y - min_y + 1} if diff_count else None
    return {
        "ref_size": [rw, rh],
        "wings_size": [ww, wh],
        "diff_pct": round(diff_pct, 4),
        "_diff_pct_raw": diff_pct,
        "diff_pct_by_tol": {
            f"tol>{tol}": (round(100.0 * tol_counts[tol] / total_px, 4) if total_px else 0.0)
            for tol in MULTI_TOLERANCES
        },
        "rmse": round(rmse, 4),
        "rmse_norm": round(rmse / 255.0, 6),
        "max_channel_diff": max_ch,
        "pixel_diff_count": diff_count,
        "total_pixels": total_px,
        "bbox_of_diff": bbox,
    }, "matched"


# ---------------------------------------------------------------------------
# Probe metadata comparison
# ---------------------------------------------------------------------------

def _is_safe_state_id(sid: Any) -> bool:
    return (
        isinstance(sid, str)
        and bool(sid)
        and sid not in (".", "..")
        and "/" not in sid
        and "\\" not in sid
        and "\x00" not in sid
        and Path(sid).name == sid
    )


def _finite_float(val: Any) -> float | None:
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        return None
    try:
        f = float(val)
    except OverflowError:
        return None
    return f if math.isfinite(f) else None


def _nonneg_int(val: Any) -> int:
    return val if isinstance(val, int) and not isinstance(val, bool) and val >= 0 else 0


def _load_meta(directory: Path, state_id: str) -> dict[str, Any] | None:
    if not _is_safe_state_id(state_id):
        return None
    p = directory / f"{state_id}.meta.json"
    if p.is_symlink() or not p.is_file():
        return None
    try:
        data = json.loads(p.read_text(encoding="utf-8"), parse_constant=_reject_json_constant)
    except Exception:
        return None
    return data if isinstance(data, dict) else None


def _probe_required(raw_rp: Any, raw_wp: Any) -> bool:
    if isinstance(raw_rp, dict):
        ref_req = bool(raw_rp.get("required", True))
        if isinstance(raw_wp, dict) and "required" in raw_wp:
            return ref_req or bool(raw_wp["required"])
        return ref_req
    if isinstance(raw_wp, dict):
        return bool(raw_wp.get("required", True))
    return True


def _compare_probes_raw(
    ref_meta: dict[str, Any] | None,
    wings_meta: dict[str, Any] | None,
    max_delta_e: float,
) -> tuple[list[dict[str, Any]], float | None, float | None, int]:
    if not ref_meta or not wings_meta:
        return [], None, None, 0
    raw_ref_probes = ref_meta.get("probes")
    raw_wings_probes = wings_meta.get("probes")
    ref_probes = raw_ref_probes if isinstance(raw_ref_probes, dict) else {}
    wings_probes = raw_wings_probes if isinstance(raw_wings_probes, dict) else {}
    results: list[dict[str, Any]] = []
    worst_raw: float | None = None
    failing = 0

    for name in sorted(set(ref_probes.keys()) | set(wings_probes.keys())):
        raw_rp = ref_probes.get(name)
        raw_wp = wings_probes.get(name)
        rp = raw_rp if isinstance(raw_rp, dict) else {}
        wp = raw_wp if isinstance(raw_wp, dict) else {}
        required = _probe_required(raw_rp, raw_wp)
        if not rp.get("found") or not wp.get("found"):
            if required:
                failing += 1
            results.append({
                "probe": name,
                "status": "missing_probe" if required else "skipped_optional",
                "ref_found": bool(rp.get("found")),
                "wings_found": bool(wp.get("found")),
                "delta_e": None,
            })
            continue
        raw_r_colors = rp.get("colors")
        raw_w_colors = wp.get("colors")
        r_colors = raw_r_colors if isinstance(raw_r_colors, dict) else {}
        w_colors = raw_w_colors if isinstance(raw_w_colors, dict) else {}
        for prop in sorted(set(r_colors.keys()) | set(w_colors.keys())):
            rc = r_colors.get(prop)
            wc = w_colors.get(prop)
            if not isinstance(rc, dict):
                continue
            rr, rg, rb = _finite_float(rc.get("r")), _finite_float(rc.get("g")), _finite_float(rc.get("b"))
            ra = _finite_float(rc.get("a", 1.0))
            if None in (rr, rg, rb, ra):
                continue
            wr = wg = wb = wa = None
            if isinstance(wc, dict):
                wr, wg, wb = _finite_float(wc.get("r")), _finite_float(wc.get("g")), _finite_float(wc.get("b"))
                wa = _finite_float(wc.get("a", 1.0))
            if not isinstance(wc, dict) or None in (wr, wg, wb, wa):
                if required:
                    failing += 1
                results.append({
                    "probe": name,
                    "property": prop,
                    "ref_rgba": [rc["r"], rc["g"], rc["b"], rc.get("a", 1.0)],
                    "wings_rgba": None,
                    "delta_e": None,
                    "alpha_diff": None,
                    "rect_delta": None,
                    "status": "missing_probe" if required else "skipped_optional",
                })
                continue
            assert rr is not None and rg is not None and rb is not None
            assert wr is not None and wg is not None and wb is not None
            assert ra is not None and wa is not None
            de_raw = delta_e_cie76((rr, rg, rb), (wr, wg, wb))
            alpha_diff_raw = abs(ra - wa)
            if not math.isfinite(de_raw) or not math.isfinite(alpha_diff_raw):
                continue
            de = round(de_raw, 4)
            alpha_diff = round(alpha_diff_raw, 4)
            passed = de_raw <= max_delta_e and alpha_diff_raw <= 0.05
            if not passed:
                failing += 1
            if worst_raw is None or de_raw > worst_raw:
                worst_raw = de_raw
            rect_delta = None
            r_rect = rp.get("rect")
            w_rect = wp.get("rect")
            if isinstance(r_rect, dict) and isinstance(w_rect, dict):
                deltas: dict[str, float] = {}
                for k in ("x", "y", "width", "height"):
                    rv = _finite_float(r_rect.get(k, 0))
                    wv = _finite_float(w_rect.get(k, 0))
                    if rv is None or wv is None or not math.isfinite(wv - rv):
                        deltas = {}
                        break
                    deltas[k] = round(wv - rv, 2)
                if deltas:
                    rect_delta = deltas
            results.append({
                "probe": name,
                "property": prop,
                "ref_rgba": [rc["r"], rc["g"], rc["b"], rc.get("a", 1.0)],
                "wings_rgba": [wc["r"], wc["g"], wc["b"], wc.get("a", 1.0)],
                "delta_e": de,
                "alpha_diff": alpha_diff,
                "rect_delta": rect_delta,
                "status": "pass" if passed else "fail",
            })
    worst = round(worst_raw, 4) if worst_raw is not None else None
    return results, worst, worst_raw, failing


def _compare_probes(
    ref_meta: dict[str, Any] | None,
    wings_meta: dict[str, Any] | None,
    max_delta_e: float,
) -> tuple[list[dict[str, Any]], float | None, int]:
    results, worst, _worst_raw, failing = _compare_probes_raw(ref_meta, wings_meta, max_delta_e)
    return results, worst, failing


# ---------------------------------------------------------------------------
# Multi-tolerance summary statistics
# ---------------------------------------------------------------------------

def _summarize_multi_tolerance(entries: list[dict[str, Any]]) -> dict[str, dict[str, float | int | None]]:
    """Aggregate tol>2 / tol>8 / tol>20 diff_pct across non-missing, non-size-mismatch states."""
    matched = [
        e for e in entries
        if e.get("status") in ("pass", "fail") and isinstance(e.get("diff_pct_by_tol"), dict)
    ]
    out: dict[str, dict[str, float | int | None]] = {}
    for tol in MULTI_TOLERANCES:
        key = f"tol>{tol}"
        vals = [
            float(e["diff_pct_by_tol"][key])
            for e in matched
            if e["diff_pct_by_tol"].get(key) is not None
        ]
        if vals:
            out[key] = {
                "count": len(vals),
                "median": round(float(statistics.median(vals)), 4),
                "mean": round(sum(vals) / len(vals), 4),
                "min": round(min(vals), 4),
                "max": round(max(vals), 4),
            }
        else:
            out[key] = {"count": 0, "median": None, "mean": None, "min": None, "max": None}
    return out


def _format_multi_tolerance_stdout(multi_tol: dict[str, dict[str, Any]]) -> str:
    parts: list[str] = []
    for tol in MULTI_TOLERANCES:
        key = f"tol>{tol}"
        st = multi_tol.get(key) or {}
        if st.get("count"):
            parts.append(
                f"{key}[med={st['median']:.2f}% mean={st['mean']:.2f}% "
                f"min={st['min']:.2f}% max={st['max']:.2f}%]"
            )
        else:
            parts.append(f"{key}[n/a]")
    return " ".join(parts)


# ---------------------------------------------------------------------------
# Self-contained HTML gallery
# ---------------------------------------------------------------------------

def _render_gallery(report: dict[str, Any], out_dir: Path, embed_images: bool) -> str:
    summary = report["summary"]
    resolved_out = out_dir.resolve()
    cards_html: list[str] = []

    for item in report["states"]:
        sid_raw = str(item.get("id") or "")
        sid = html.escape(sid_raw)
        status = str(item.get("status") or "")
        group = "pass" if status == "pass" else ("fail" if status in ("fail", "size-mismatch", "decode-error") else "missing")
        diff_s = f"{item['diff_pct']:.3f}%" if item.get("diff_pct") is not None else "n/a"
        rmse_s = f"{item['rmse']:.2f}" if item.get("rmse") is not None else "n/a"
        de_s = f"{item['max_probe_delta_e']:.2f}" if item.get("max_probe_delta_e") is not None else "n/a"
        desc = html.escape(str(item.get("description") or ""))
        meta_line = f"{html.escape(str(item.get('surface') or '-'))} &middot; {html.escape(str(item.get('theme') or '-'))} &middot; diff {diff_s} &middot; RMSE {rmse_s} &middot; max &Delta;E {de_s}"

        img_html = "<div class='no-img'>No composite image available.</div>"
        cpath_str = item.get("composite_path")
        if cpath_str:
            cpath = Path(cpath_str)
            try:
                rel_cpath = cpath.resolve().relative_to(resolved_out)
            except (OSError, ValueError):
                rel_cpath = None
            if rel_cpath is not None and not cpath.is_symlink() and cpath.is_file():
                if embed_images:
                    b64 = base64.b64encode(cpath.read_bytes()).decode("ascii")
                    src = f"data:image/png;base64,{b64}"
                else:
                    src = html.escape(urllib.parse.quote(rel_cpath.as_posix(), safe="/"), quote=True)
                img_html = f"<img class='comp' loading='lazy' src='{src}' alt='{sid} 3-up composite' onclick='this.classList.toggle(\"zoom\")'/>"

        probes_html = ""
        probes = item.get("probes") or []
        if probes:
            def _rgba_swatch(col: Any) -> str:
                if not isinstance(col, (list, tuple)) or len(col) < 4:
                    return "-"
                rgba = html.escape(f"rgba({col[0]},{col[1]},{col[2]},{col[3]})", quote=True)
                return f"<span class='sw' style='background:{rgba}'></span>{html.escape(str(col), quote=True)}"

            rows = []
            for p in probes:
                p_status = str(p.get("status") or "")
                cls = "p-fail" if p_status == "fail" else ("p-warn" if p_status == "missing_probe" else "p-pass")
                r_sw = _rgba_swatch(p.get("ref_rgba"))
                w_sw = _rgba_swatch(p.get("wings_rgba"))
                pde = f"{p['delta_e']:.2f}" if p.get("delta_e") is not None else "-"
                rows.append(
                    f"<tr class='{cls}'><td>{html.escape(str(p.get('probe')))}</td>"
                    f"<td>{html.escape(str(p.get('property') or '-'))}</td>"
                    f"<td>{r_sw}</td><td>{w_sw}</td><td>{pde}</td><td>{html.escape(p_status)}</td></tr>"
                )
            probes_html = (
                "<details><summary>Color probes (" + str(len(probes)) + ")</summary>"
                "<table><thead><tr><th>Probe</th><th>Property</th><th>Reference</th><th>Wings</th><th>&Delta;E (CIE76)</th><th>Status</th></tr></thead>"
                "<tbody>" + "".join(rows) + "</tbody></table></details>"
            )

        err_html = ""
        if item.get("reasons"):
            err_html = "<div class='reasons'>" + " | ".join(html.escape(str(r)) for r in item["reasons"]) + "</div>"

        tol_badge_html = ""
        by_tol = item.get("diff_pct_by_tol")
        if isinstance(by_tol, dict):
            chips = []
            for tol in MULTI_TOLERANCES:
                key = f"tol>{tol}"
                val = by_tol.get(key)
                val_s = f"{val:.2f}%" if val is not None else "n/a"
                chips.append(f"<span class='tol-chip tol-{tol}'>tol&gt;{tol} <b>{val_s}</b></span>")
            tol_badge_html = f"<span class='tol-badges'>{''.join(chips)}</span>"

        cards_html.append(
            f"<article class='card' data-group='{group}' data-id='{html.escape(sid_raw.lower())}'>"
            f"<header><span class='badge b-{group}'>{html.escape(status.upper())}</span>"
            f"<h2>{sid}</h2>{tol_badge_html}<span class='meta'>{meta_line}</span></header>"
            f"{f'<p class=\"desc\">{desc}</p>' if desc else ''}"
            f"{err_html}{img_html}{probes_html}</article>"
        )

    multi_tol = summary.get("multi_tolerance") or {}
    mt_pills: list[str] = []
    matched_count = 0
    for tol in MULTI_TOLERANCES:
        key = f"tol>{tol}"
        st = multi_tol.get(key) or {}
        if st.get("count"):
            matched_count = max(matched_count, int(st["count"]))
            mt_pills.append(
                f"<span class='mt-pill tol-{tol}'><b>tol&gt;{tol}</b> "
                f"med {st['median']:.2f}% &middot; mean {st['mean']:.2f}% &middot; "
                f"min {st['min']:.2f}% &middot; max {st['max']:.2f}%</span>"
            )
        else:
            mt_pills.append(f"<span class='mt-pill tol-{tol}'><b>tol&gt;{tol}</b> n/a</span>")
    mt_bar_html = (
        f"<div class='mt-bar'><span class='mt-label'>Multi-tolerance diff% (n={matched_count}):</span>"
        f"{''.join(mt_pills)}</div>"
    )

    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<title>Wings Gate 4 Visual Diff Gallery</title>
<style>
:root {{ color-scheme: dark; --bg:#0d0e14; --card:#151722; --line:#292c3e; --ink:#e8eaf2; --muted:#9aa0b4; }}
* {{ box-sizing:border-box; }}
body {{ margin:0; font:13px/1.45 ui-sans-serif,system-ui,-apple-system,sans-serif; background:var(--bg); color:var(--ink); padding:20px; }}
.top {{ display:flex; flex-wrap:wrap; align-items:center; justify-content:space-between; gap:12px; margin-bottom:16px; padding-bottom:12px; border-bottom:1px solid var(--line); }}
h1 {{ margin:0; font-size:18px; }}
.stats {{ display:flex; gap:10px; font-variant-numeric:tabular-nums; color:var(--muted); }}
.stats b {{ color:var(--ink); }}
.controls {{ display:flex; gap:8px; flex-wrap:wrap; align-items:center; margin-bottom:16px; }}
button {{ background:var(--card); color:var(--ink); border:1px solid var(--line); border-radius:6px; padding:5px 10px; cursor:pointer; font:inherit; }}
button.active {{ border-color:#8585ff; background:#1f2140; }}
input[type=search] {{ background:var(--card); color:var(--ink); border:1px solid var(--line); border-radius:6px; padding:5px 10px; min-width:220px; font:inherit; }}
.card {{ background:var(--card); border:1px solid var(--line); border-radius:10px; padding:12px; margin-bottom:14px; }}
.card.hidden {{ display:none; }}
.card header {{ display:flex; flex-wrap:wrap; align-items:center; gap:10px; margin-bottom:6px; }}
.card h2 {{ margin:0; font-size:14px; font-family:ui-monospace,SFMono-Regular,monospace; }}
.meta {{ color:var(--muted); margin-left:auto; font-variant-numeric:tabular-nums; }}
.desc {{ margin:0 0 8px; color:var(--muted); font-size:12px; }}
.reasons {{ background:#2a1418; border:1px solid #6b2230; color:#ffb4c0; padding:6px 8px; border-radius:6px; margin-bottom:8px; font-size:12px; }}
.badge {{ font-size:11px; font-weight:700; padding:2px 7px; border-radius:4px; color:#fff; }}
.b-pass {{ background:#16a34a; }} .b-fail {{ background:#dc2626; }} .b-missing {{ background:#d97706; }}
.mt-bar {{ flex-basis:100%; display:flex; flex-wrap:wrap; align-items:center; gap:8px; font-size:12px; font-variant-numeric:tabular-nums; padding-top:4px; }}
.mt-label {{ color:var(--muted); font-weight:600; }}
.mt-pill {{ background:var(--card); border:1px solid var(--line); border-radius:6px; padding:3px 8px; color:var(--muted); }}
.mt-pill b {{ color:var(--ink); }}
.tol-badges {{ display:inline-flex; gap:5px; align-items:center; font-size:11px; font-variant-numeric:tabular-nums; }}
.tol-chip {{ background:#1b1e2d; border:1px solid var(--line); border-radius:4px; padding:1px 6px; color:var(--muted); }}
.tol-chip b {{ color:var(--ink); }}
.tol-8 {{ border-color:#3a3f66; }}
.tol-20 {{ border-color:#2e5b4e; }}
.comp {{ width:100%; height:auto; display:block; border-radius:6px; border:1px solid var(--line); cursor:zoom-in; background:#09090e; }}
.comp.zoom {{ max-width:none; width:auto; cursor:zoom-out; }}
.no-img {{ padding:24px; text-align:center; color:var(--muted); border:1px dashed var(--line); border-radius:6px; }}
details {{ margin-top:8px; }}
summary {{ cursor:pointer; color:var(--muted); font-size:12px; }}
table {{ width:100%; border-collapse:collapse; margin-top:6px; font-size:12px; font-family:ui-monospace,monospace; }}
th,td {{ text-align:left; padding:4px 6px; border-bottom:1px solid var(--line); }}
.p-fail td {{ background:#2a1418; }} .p-warn td {{ background:#2a2210; }}
.sw {{ display:inline-block; width:10px; height:10px; border:1px solid #666; vertical-align:middle; margin-right:5px; border-radius:2px; }}
</style>
</head>
<body>
<div class="top">
  <h1>Wings Gate 4 Visual Diff Gallery</h1>
  <div class="stats">
    <span>Total: <b>{summary['total']}</b></span>
    <span>Pass: <b>{summary['passed']}</b></span>
    <span>Fail: <b>{summary['failed']}</b></span>
    <span>Missing: <b>{summary['missing_ref'] + summary['missing_wings'] + summary['missing_both']}</b></span>
    <span>Size mismatch: <b>{summary['size_mismatch']}</b></span>
    <span>Thresholds: <b>&le;{html.escape(str(report['config']['max_diff_pct']))}% diff, &le;{html.escape(str(report['config']['max_delta_e']))} &Delta;E</b></span>
  </div>
  {mt_bar_html}
</div>
<div class="controls">
  <button class="active" data-f="all">All ({summary['total']})</button>
  <button data-f="fail">Failing ({summary['failed'] + summary['size_mismatch'] + summary['decode_error']})</button>
  <button data-f="missing">Missing ({summary['missing_ref'] + summary['missing_wings'] + summary['missing_both']})</button>
  <button data-f="pass">Passing ({summary['passed']})</button>
  <input type="search" id="q" placeholder="Filter by state id..."/>
</div>
<main>{"".join(cards_html)}</main>
<script>
let mode = 'all';
const q = document.getElementById('q');
const apply = () => {{
  const term = q.value.trim().toLowerCase();
  document.querySelectorAll('.card').forEach(c => {{
    const okMode = mode === 'all' || c.dataset.group === mode;
    const okTerm = !term || c.dataset.id.includes(term);
    c.classList.toggle('hidden', !(okMode && okTerm));
  }});
}};
document.querySelectorAll('.controls button').forEach(b => b.addEventListener('click', () => {{
  document.querySelectorAll('.controls button').forEach(x => x.classList.remove('active'));
  b.classList.add('active');
  mode = b.dataset.f;
  apply();
}}));
q.addEventListener('input', apply);
</script>
</body>
</html>
"""


# ---------------------------------------------------------------------------
# Main entrypoint
# ---------------------------------------------------------------------------

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build 3-up visual diff composites and HTML gallery for Wings Gate 4.")
    parser.add_argument("--ref", required=True, type=Path, help="Reference captures directory (from capture_reference.mjs)")
    parser.add_argument("--wings", required=True, type=Path, help="Wings captures directory")
    parser.add_argument("--out", required=True, type=Path, help="Output directory for composites, diff-report.json, gallery.html")
    parser.add_argument("--states", type=Path, default=None, help="Optional fixtures/states.json for metadata & expected state list")
    parser.add_argument("--max-diff-pct", type=float, default=1.0, help="Max allowed differing pixel percentage (default: 1.0)")
    parser.add_argument("--max-delta-e", type=float, default=3.0, help="Max allowed per-probe CIE76 Delta-E (default: 3.0)")
    parser.add_argument("--channel-tolerance", type=int, default=2, help="Per-channel abs diff (0..255) ignored for diff_pct (default: 2)")
    parser.add_argument("--heatmap-gain", type=float, default=4.0, help="Amplification factor for diff heatmap (default: 4.0)")
    parser.add_argument("--no-embed", action="store_true", help="Link composite PNGs relatively instead of base64-embedding into gallery.html")
    args = parser.parse_args(argv)

    for flag, val in (
        ("--max-diff-pct", args.max_diff_pct),
        ("--max-delta-e", args.max_delta_e),
        ("--heatmap-gain", args.heatmap_gain),
    ):
        if not math.isfinite(val) or val < 0.0:
            print(f"[diff_gallery] error: {flag} must be finite and >= 0 (got {val})", file=sys.stderr)
            return 1
    if args.heatmap_gain > MAX_HEATMAP_GAIN:
        print(
            f"[diff_gallery] error: --heatmap-gain must be <= {MAX_HEATMAP_GAIN:g} (got {args.heatmap_gain})",
            file=sys.stderr,
        )
        return 1
    if not (0 <= args.channel_tolerance <= 255):
        print(
            f"[diff_gallery] error: --channel-tolerance must be in 0..255 (got {args.channel_tolerance})",
            file=sys.stderr,
        )
        return 1

    state_catalog: dict[str, dict[str, Any]] = {}
    if args.states is not None:
        if not args.states.exists():
            print(f"[diff_gallery] error: --states file does not exist: {args.states}", file=sys.stderr)
            return 1
        if not args.states.is_file():
            print(f"[diff_gallery] error: --states path is not a file: {args.states}", file=sys.stderr)
            return 1
        try:
            raw = json.loads(args.states.read_text(encoding="utf-8"), parse_constant=_reject_json_constant)
        except (OSError, json.JSONDecodeError, ValueError) as exc:
            print(f"[diff_gallery] error: failed to load --states {args.states}: {exc}", file=sys.stderr)
            return 1
        if not isinstance(raw, dict):
            print(f"[diff_gallery] error: --states root must be a JSON object: {args.states}", file=sys.stderr)
            return 1
        states_list = raw.get("states")
        if states_list is not None and not isinstance(states_list, list):
            print(f"[diff_gallery] error: --states 'states' must be a JSON array: {args.states}", file=sys.stderr)
            return 1
        for idx, entry in enumerate(states_list or []):
            if not isinstance(entry, dict) or not _is_safe_state_id(entry.get("id")):
                print(f"[diff_gallery] error: invalid state id at states[{idx}]", file=sys.stderr)
                return 1
            raw_thresh = entry.get("thresholds")
            if isinstance(raw_thresh, dict):
                for key in ("max_diff_pct", "max_delta_e"):
                    if raw_thresh.get(key) is not None:
                        parsed = _finite_float(raw_thresh[key])
                        if parsed is None or parsed < 0.0:
                            print(
                                f"[diff_gallery] error: invalid threshold {key!r} at states[{idx}]",
                                file=sys.stderr,
                            )
                            return 1
            state_catalog[entry["id"]] = entry

    ref_ids = {p.stem for p in args.ref.glob("*.png")} if args.ref.exists() else set()
    wings_ids = {p.stem for p in args.wings.glob("*.png")} if args.wings.exists() else set()
    all_ids = sorted(set(state_catalog.keys()) | ref_ids | wings_ids)
    for sid in all_ids:
        if not _is_safe_state_id(sid):
            print(f"[diff_gallery] error: unsafe state id {sid!r}", file=sys.stderr)
            return 1

    if not all_ids:
        print("[diff_gallery] error: no PNG states found in --ref, --wings, or --states", file=sys.stderr)
        return 1

    comp_dir = args.out / "composites"
    for target_dir in (args.out, comp_dir):
        if target_dir.is_symlink():
            print(f"[diff_gallery] error: refusing to write through symlink directory {target_dir}", file=sys.stderr)
            return 1
    try:
        args.out.mkdir(parents=True, exist_ok=True)
        comp_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        print(f"[diff_gallery] error: failed to prepare output directory {args.out}: {exc}", file=sys.stderr)
        return 1

    entries: list[dict[str, Any]] = []
    for sid in all_ids:
        spec = state_catalog.get(sid) or {}
        raw_thresh = spec.get("thresholds")
        thresh = raw_thresh if isinstance(raw_thresh, dict) else {}
        lim_diff = float(thresh["max_diff_pct"]) if thresh.get("max_diff_pct") is not None else float(args.max_diff_pct)
        lim_de = float(thresh["max_delta_e"]) if thresh.get("max_delta_e") is not None else float(args.max_delta_e)

        ref_png = args.ref / f"{sid}.png"
        wings_png = args.wings / f"{sid}.png"
        ref_meta = _load_meta(args.ref, sid)
        wings_meta = _load_meta(args.wings, sid)
        comp_path = comp_dir / f"{sid}.png"
        if comp_path.is_symlink():
            print(f"[diff_gallery] error: refusing to write through symlink {comp_path}", file=sys.stderr)
            return 1
        if comp_path.is_dir():
            print(f"[diff_gallery] error: refusing to overwrite directory {comp_path}", file=sys.stderr)
            return 1
        if comp_path.exists() and not comp_path.is_file():
            print(f"[diff_gallery] error: refusing to overwrite non-regular file {comp_path}", file=sys.stderr)
            return 1
        reasons: list[str] = []

        has_ref = ref_png.exists()
        has_wings = wings_png.exists()

        base: dict[str, Any] = {
            "id": sid,
            "surface": spec.get("surface") or (ref_meta or {}).get("surface") or (wings_meta or {}).get("surface"),
            "theme": spec.get("theme") or (ref_meta or {}).get("theme") or (wings_meta or {}).get("theme"),
            "description": spec.get("description") or "",
            "ref_path": str(ref_png) if has_ref else None,
            "wings_path": str(wings_png) if has_wings else None,
            "composite_path": None,
            "thresholds": {"max_diff_pct": lim_diff, "max_delta_e": lim_de},
            "probes": [],
            "max_probe_delta_e": None,
            "failing_probe_count": 0,
            "reasons": reasons,
        }

        if not has_ref and not has_wings:
            base["status"] = "missing-both"
            reasons.append("Missing PNG in both --ref and --wings")
            entries.append(base)
            continue
        if not has_ref or not has_wings:
            base["status"] = "missing-ref" if not has_ref else "missing-wings"
            reasons.append(f"Missing PNG in {'--ref' if not has_ref else '--wings'}")
            if HAS_PIL_NUMPY and Image is not None:
                try:
                    with _open_regular_nofollow(ref_png if has_ref else wings_png) as fh, Image.open(fh) as im:
                        present = im.convert("RGB")
                    _draw_composite_pil(
                        comp_path,
                        present if has_ref else None,
                        present if has_wings else None,
                        None,
                        ("REFERENCE" if has_ref else "MISSING REFERENCE", "WINGS" if has_wings else "MISSING WINGS", "NO DIFF"),
                        f"{sid} — {base['status']}",
                        base["status"],
                    )
                    base["composite_path"] = str(comp_path)
                except Exception as exc:
                    reasons.append(f"Could not render placeholder composite: {exc}")
            entries.append(base)
            continue

        try:
            if HAS_PIL_NUMPY:
                metrics, outcome = _compare_images_pil(ref_png, wings_png, comp_path, sid, args.channel_tolerance, args.heatmap_gain)
            else:
                metrics, outcome = _compare_images_stdlib(ref_png, wings_png, comp_path, args.channel_tolerance, args.heatmap_gain)
        except Exception as exc:
            base["status"] = "decode-error"
            reasons.append(f"PNG decode error: {exc}")
            entries.append(base)
            continue

        imgs = metrics.pop("_images", None)
        diff_pct_raw = metrics.pop("_diff_pct_raw", None)
        base.update(metrics)

        if outcome == "size-mismatch":
            base["status"] = "size-mismatch"
            base["composite_path"] = str(comp_path) if (HAS_PIL_NUMPY and comp_path.exists()) else None
            reasons.append(f"Size mismatch: ref={metrics['ref_size']} wings={metrics['wings_size']}")
            entries.append(base)
            continue

        probes, max_de, max_de_raw, fail_probes = _compare_probes_raw(ref_meta, wings_meta, lim_de)
        base["probes"] = probes
        base["max_probe_delta_e"] = max_de
        base["failing_probe_count"] = fail_probes

        ref_counts = (ref_meta or {}).get("counts")
        wings_counts = (wings_meta or {}).get("counts")
        ref_assert_fail = _nonneg_int(ref_counts.get("assertions_failed")) if isinstance(ref_counts, dict) else 0
        wings_assert_fail = _nonneg_int(wings_counts.get("assertions_failed")) if isinstance(wings_counts, dict) else 0
        diff_count = metrics.get("pixel_diff_count") or 0
        raw_diff_pct = float(diff_pct_raw) if isinstance(diff_pct_raw, (int, float)) else float(metrics["diff_pct"] or 0.0)
        if (lim_diff == 0.0 and diff_count > 0) or raw_diff_pct > lim_diff:
            disp_diff = f"{metrics['diff_pct']:.4f}%" if metrics["diff_pct"] > lim_diff else f"{raw_diff_pct}%"
            reasons.append(f"diff_pct {disp_diff} > {lim_diff}%")
        missing_probes = sum(1 for p in probes if p.get("status") == "missing_probe")
        if missing_probes > 0:
            reasons.append(f"{missing_probes} required probe(s) missing")
        if max_de is not None and max_de_raw is not None and max_de_raw > lim_de:
            disp_de = f"{max_de:.4f}" if max_de > lim_de else f"{max_de_raw}"
            reasons.append(f"max_probe_delta_e {disp_de} > {lim_de}")
        value_fail_probes = fail_probes - missing_probes
        if value_fail_probes > 0 and (max_de is None or max_de_raw is None or max_de_raw <= lim_de):
            reasons.append(f"{value_fail_probes} probe(s) exceeded alpha tolerance")
        if ref_assert_fail > 0:
            reasons.append(f"reference assertions failed: {ref_assert_fail}")
        if wings_assert_fail > 0:
            reasons.append(f"wings assertions failed: {wings_assert_fail}")

        status = "pass" if not reasons else "fail"
        base["status"] = status

        if HAS_PIL_NUMPY and imgs is not None:
            ref_img, wings_img, heat_img = imgs
            de_txt = f"{max_de:.2f}" if max_de is not None else "n/a"
            try:
                _draw_composite_pil(
                    comp_path,
                    ref_img,
                    wings_img,
                    heat_img,
                    (
                        f"REFERENCE ({ref_img.width}x{ref_img.height})",
                        f"WINGS ({wings_img.width}x{wings_img.height})",
                        f"DIFF HEATMAP x{args.heatmap_gain:g} ({metrics['diff_pct']:.3f}%)",
                    ),
                    f"{sid} | diff={metrics['diff_pct']:.4f}% | RMSE={metrics['rmse']:.2f} | max dE={de_txt}",
                    status,
                )
            except OSError as exc:
                print(f"[diff_gallery] error: failed to write composite {comp_path}: {exc}", file=sys.stderr)
                return 1
            base["composite_path"] = str(comp_path)
        elif comp_path.exists():
            base["composite_path"] = str(comp_path)

        entries.append(base)

    # Sort worst-first: highest severity first, then descending diff_pct, max_probe_delta_e, rmse.
    entries.sort(
        key=lambda e: (
            STATUS_SEVERITY.get(e["status"], 99),
            -(e.get("diff_pct") if e.get("diff_pct") is not None else -1.0),
            -(e.get("max_probe_delta_e") if e.get("max_probe_delta_e") is not None else -1.0),
            -(e.get("rmse") if e.get("rmse") is not None else -1.0),
            e["id"],
        )
    )

    multi_tol = _summarize_multi_tolerance(entries)
    count_of = lambda s: sum(1 for e in entries if e["status"] == s)
    summary = {
        "total": len(entries),
        "passed": count_of("pass"),
        "failed": count_of("fail"),
        "missing_ref": count_of("missing-ref"),
        "missing_wings": count_of("missing-wings"),
        "missing_both": count_of("missing-both"),
        "size_mismatch": count_of("size-mismatch"),
        "decode_error": count_of("decode-error"),
        "multi_tolerance": multi_tol,
    }
    summary["overall_status"] = "pass" if summary["passed"] == summary["total"] else "fail"

    triage_queue = [
        {
            "id": e["id"],
            "status": e["status"],
            "surface": e["surface"],
            "theme": e["theme"],
            "description": e["description"],
            "composite_path": e["composite_path"],
            "diff_pct": e.get("diff_pct"),
            "rmse": e.get("rmse"),
            "max_probe_delta_e": e.get("max_probe_delta_e"),
            "bbox_of_diff": e.get("bbox_of_diff"),
            "failing_probes": [p for p in e.get("probes", []) if p.get("status") in ("fail", "missing_probe")],
            "reasons": e["reasons"],
        }
        for e in entries
        if e["status"] != "pass"
    ]

    report = {
        "schema_version": 1,
        "backend": "pil+numpy" if HAS_PIL_NUMPY else "stdlib-png",
        "config": {
            "ref": str(args.ref),
            "wings": str(args.wings),
            "out": str(args.out),
            "max_diff_pct": args.max_diff_pct,
            "max_delta_e": args.max_delta_e,
            "channel_tolerance": args.channel_tolerance,
            "heatmap_gain": args.heatmap_gain,
            "embed_images": not args.no_embed,
        },
        "summary": summary,
        "triage_queue": triage_queue,
        "states": entries,
    }

    report_path = args.out / "diff-report.json"
    gallery_path = args.out / "gallery.html"
    try:
        report_payload = (json.dumps(report, indent=2, allow_nan=False) + "\n").encode("utf-8")
        _write_bytes_atomic_nofollow(report_path, report_payload)
        gallery_payload = _render_gallery(report, args.out, embed_images=not args.no_embed).encode("utf-8")
        _write_bytes_atomic_nofollow(gallery_path, gallery_payload)
    except (OSError, ValueError) as exc:
        print(f"[diff_gallery] error: failed to write output artifacts: {exc}", file=sys.stderr)
        return 1

    print(
        f"[diff_gallery] backend={report['backend']} overall={summary['overall_status'].upper()} "
        f"total={summary['total']} pass={summary['passed']} fail={summary['failed']} "
        f"missing={summary['missing_ref'] + summary['missing_wings'] + summary['missing_both']} "
        f"size_mismatch={summary['size_mismatch']} decode_error={summary['decode_error']} "
        f"{_format_multi_tolerance_stdout(multi_tol)}"
    )
    print(f"[diff_gallery] report={report_path}")
    print(f"[diff_gallery] gallery={gallery_path}")
    return 0 if summary["overall_status"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
