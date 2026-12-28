#!/usr/bin/env python3
"""Automated per-panel RGB and shell-geometry verifier for Hermes Wings.

Compares a Wings screenshot against a reference capture (either 1x logical
baseline PNGs or 2x Retina captures), normalizing Retina 2x images to 1x
logical coordinates without stretching aspect ratio so divider widths and the
brand tile bounding box remain exact.

Measures per-panel median RGB, mode RGB, B-R cast, and Euclidean RGB delta
across:
  - nav_rail
  - sidebar
  - tab_bar
  - center_stage
  - composer
  - overview_panel
  - status_bar
  - frame_border_top
  - pane_divider_vert
  - composer_edge_2px

Automatically detects:
  - nav_rail_divider_x
  - sidebar_divider_x
  - tab_bar_divider_y
  - overview_divider_x
  - status_bar_floor_height
  - brand_blue_tile_bbox

Exits:
  0  Comparison completed cleanly
  1  I/O, decode, or missing-dependency error
  2  Solid-black / solid-color (blank) Wings capture, or CLI usage error
  4  One or more non-edge core panels exceeded --fail-above
"""

from __future__ import annotations

import argparse
import io
import json
import math
import sys
from collections import deque
from pathlib import Path
from typing import Any

try:
    import numpy as np
    from PIL import Image
except ImportError as exc:
    sys.stderr.write(f"panel_diff: Pillow and NumPy are required ({exc})\n")
    raise SystemExit(1)

BOX_FILTER = Image.Resampling.BOX
LANCZOS_FILTER = Image.Resampling.LANCZOS

MAX_FULL_JPEG_BYTES = 60 * 1024
MAX_ZONE_JPEG_BYTES = 60 * 1024

CORE_PANEL_NAMES: tuple[str, ...] = (
    "nav_rail",
    "sidebar",
    "tab_bar",
    "center_stage",
    "composer",
    "overview_panel",
    "status_bar",
)

PANEL_NAMES: tuple[str, ...] = (
    "nav_rail",
    "sidebar",
    "tab_bar",
    "center_stage",
    "composer",
    "overview_panel",
    "status_bar",
    "frame_border_top",
    "pane_divider_vert",
    "composer_edge_2px",
)


def _clamp(val: int, lo: int, hi: int) -> int:
    return max(lo, min(hi, val))


def _choose_scales(wings_size: tuple[int, int], ref_size: tuple[int, int]) -> tuple[int, int]:
    """Infer integer Retina downscale factors (1 or 2) for (wings, ref)."""
    ww, wh = wings_size
    rw, rh = ref_size
    if ww >= int(rw * 1.75) and wh >= int(rh * 1.75):
        return (2, 1)
    if rw >= int(ww * 1.75) and rh >= int(wh * 1.75):
        return (1, 2)
    if ww >= 2000 and rw >= 2000:
        return (2, 2)
    if ww >= 2400 and rw < 2000:
        return (2, 1)
    if rw >= 2400 and ww < 2000:
        return (1, 2)
    return (1, 1)


def _to_logical_rgb(img: Image.Image, scale: int) -> tuple[Image.Image, np.ndarray]:
    rgb = img.convert("RGB")
    if scale > 1:
        lw = max(1, rgb.width // scale)
        lh = max(1, rgb.height // scale)
        rgb = rgb.resize((lw, lh), BOX_FILTER)
    return rgb, np.asarray(rgb, dtype=np.uint8)


def _is_blank_rgb(arr: np.ndarray) -> bool:
    if arr.size == 0:
        return True
    first = arr[0, 0]
    return bool(np.all(arr == first))


def _ridge_1d(profile: np.ndarray, offset: int = 3) -> np.ndarray:
    """Return thin-hairline ridge strength per index (rejects broad step edges)."""
    n = profile.shape[0]
    if n == 0:
        return np.zeros(0, dtype=np.float32)
    p = profile.astype(np.float32)
    left_idx = np.clip(np.arange(n) - offset, 0, n - 1)
    right_idx = np.clip(np.arange(n) + offset, 0, n - 1)
    dl = np.linalg.norm(p - p[left_idx], axis=1)
    dr = np.linalg.norm(p - p[right_idx], axis=1)
    return np.minimum(dl, dr)


def _pick_vertical_divider(
    arr: np.ndarray,
    x_lo: int,
    x_hi: int,
    y_lo: int,
    y_hi: int,
    min_ridge: float = 5.5,
    min_continuity: float = 0.50,
    prefer_leftmost: bool = False,
) -> int | None:
    """Find the strongest continuous 1-2px vertical hairline ridge in [x_lo, x_hi)."""
    h, w, _ = arr.shape
    x0 = _clamp(x_lo, 3, w - 4)
    x1 = _clamp(x_hi, x0, w - 3)
    y0 = _clamp(y_lo, 0, h - 1)
    y1 = _clamp(y_hi, y0 + 1, h)
    if x1 <= x0:
        return None

    band = arr[y0:y1, :, :].astype(np.float32)
    col_med = np.median(band, axis=0)
    ridge = np.maximum(_ridge_1d(col_med, offset=2), _ridge_1d(col_med, offset=4))

    # Also measure single-step transition for dividers without a bright hairline
    # (e.g. a crisp surface contrast boundary).
    step = np.zeros(w, dtype=np.float32)
    step[1:-1] = np.maximum(
        np.linalg.norm(col_med[1:-1] - col_med[:-2], axis=1),
        np.linalg.norm(col_med[1:-1] - col_med[2:], axis=1),
    )

    candidates: list[tuple[float, float, int]] = []
    for x in range(x0, x1):
        rval = float(ridge[x])
        if rval < min_ridge:
            continue
        # Local maximum within +/- 3px to collapse 2px ridges to their peak column.
        nb = ridge[max(x0, x - 3) : min(x1, x + 4)]
        if rval < float(nb.max()) - 1e-6:
            continue
        if x > x0 and abs(float(ridge[x - 1]) - rval) <= 1e-6:
            continue
        left_px = band[:, max(0, x - 3), :]
        mid_px = band[:, x, :]
        right_px = band[:, min(w - 1, x + 3), :]
        px_ridge = np.minimum(
            np.linalg.norm(mid_px - left_px, axis=1),
            np.linalg.norm(mid_px - right_px, axis=1),
        )
        cont = float(np.mean(px_ridge >= max(4.0, rval * 0.45)))
        if cont >= min_continuity:
            candidates.append((rval * cont, cont, x))

    if candidates:
        if prefer_leftmost:
            strong = [c for c in candidates if c[0] >= max(v[0] for v in candidates) * 0.55]
            strong.sort(key=lambda c: c[2])
            return strong[0][2]
        candidates.sort(key=lambda c: (c[0], c[1]), reverse=True)
        return candidates[0][2]

    # Fallback: crisp continuous step edge when a skin omits the 1px divider stroke.
    best_x: int | None = None
    best_score = 0.0
    for x in range(x0, x1):
        sval = float(step[x])
        if sval < 10.0:
            continue
        nb = step[max(x0, x - 3) : min(x1, x + 4)]
        if sval < float(nb.max()) - 1e-6:
            continue
        diff_px = np.linalg.norm(band[:, x, :] - band[:, x - 1, :], axis=1)
        cont = float(np.mean(diff_px >= 6.0))
        if cont >= 0.70 and sval * cont > best_score:
            best_score = sval * cont
            best_x = x
    return best_x


def _pick_horizontal_divider(
    arr: np.ndarray,
    y_lo: int,
    y_hi: int,
    x_lo: int,
    x_hi: int,
    min_ridge: float = 5.5,
    min_continuity: float = 0.45,
    prefer_bottommost: bool = False,
) -> int | None:
    """Find the strongest continuous 1-2px horizontal hairline ridge in [y_lo, y_hi)."""
    h, w, _ = arr.shape
    y0 = _clamp(y_lo, 0, h - 1)
    y1 = _clamp(y_hi, y0, h)
    x0 = _clamp(x_lo, 0, w - 1)
    x1 = _clamp(x_hi, x0 + 1, w)
    if y1 <= y0:
        return None

    band = arr[:, x0:x1, :].astype(np.float32)
    row_med = np.median(band, axis=1)
    ridge = np.maximum(_ridge_1d(row_med, offset=2), _ridge_1d(row_med, offset=4))

    candidates: list[tuple[float, float, int]] = []
    for y in range(y0, y1):
        rval = float(ridge[y])
        if rval < min_ridge:
            continue
        nb = ridge[max(y0, y - 3) : min(y1, y + 4)]
        if rval < float(nb.max()) - 1e-6:
            continue
        if y > y0 and abs(float(ridge[y - 1]) - rval) <= 1e-6:
            continue
        top_px = band[max(0, y - 3), :, :]
        mid_px = band[y, :, :]
        bot_px = band[min(h - 1, y + 3), :, :]
        px_ridge = np.minimum(
            np.linalg.norm(mid_px - top_px, axis=1),
            np.linalg.norm(mid_px - bot_px, axis=1),
        )
        cont = float(np.mean(px_ridge >= max(4.0, rval * 0.40)))
        if cont >= min_continuity:
            candidates.append((rval * cont, cont, y))

    if not candidates:
        return None
    if prefer_bottommost:
        candidates.sort(key=lambda c: c[2], reverse=True)
        return candidates[0][2]
    candidates.sort(key=lambda c: (c[0], c[1]), reverse=True)
    return candidates[0][2]


def _detect_brand_blue_tile(arr: np.ndarray, nav_x: int | None) -> dict[str, Any] | None:
    """Detect the largest saturated blue brand tile in the top-left nav rail."""
    h, w, _ = arr.shape
    rx = _clamp((nav_x - 1) if nav_x is not None else 100, 16, min(120, w))
    ry = _clamp(min(150, h // 3), 24, h)
    roi = arr[:ry, :rx, :].astype(np.int16)
    mask = (roi[:, :, 2] >= 100) & ((roi[:, :, 2] - roi[:, :, 0]) >= 40) & ((roi[:, :, 2] - roi[:, :, 1]) >= 20)
    if not np.any(mask):
        return None

    visited = np.zeros_like(mask, dtype=bool)
    best_bbox: tuple[int, int, int, int, int] | None = None
    best_coords: list[tuple[int, int]] = []
    ys, xs = np.nonzero(mask)
    for sy, sx in zip(ys.tolist(), xs.tolist()):
        if visited[sy, sx]:
            continue
        q: deque[tuple[int, int]] = deque([(sy, sx)])
        visited[sy, sx] = True
        min_x = max_x = sx
        min_y = max_y = sy
        coords: list[tuple[int, int]] = []
        while q:
            cy, cx = q.popleft()
            coords.append((cy, cx))
            if cx < min_x:
                min_x = cx
            if cx > max_x:
                max_x = cx
            if cy < min_y:
                min_y = cy
            if cy > max_y:
                max_y = cy
            for ny, nx in ((cy - 1, cx), (cy + 1, cx), (cy, cx - 1), (cy, cx + 1)):
                if 0 <= ny < ry and 0 <= nx < rx and mask[ny, nx] and not visited[ny, nx]:
                    visited[ny, nx] = True
                    q.append((ny, nx))
        area = len(coords)
        if best_bbox is None or area > best_bbox[4]:
            best_bbox = (min_x, min_y, max_x - min_x + 1, max_y - min_y + 1, area)
            best_coords = coords

    if best_bbox is None or best_bbox[4] < 40:
        return None
    cy_arr = np.array([c[0] for c in best_coords])
    cx_arr = np.array([c[1] for c in best_coords])
    med = np.median(arr[cy_arr, cx_arr, :], axis=0)
    return {
        "x": best_bbox[0],
        "y": best_bbox[1],
        "width": best_bbox[2],
        "height": best_bbox[3],
        "area_px": best_bbox[4],
        "median_rgb": [round(float(v), 1) for v in med],
    }


def detect_geometry(arr: np.ndarray) -> dict[str, Any]:
    """Detect shell divider coordinates, status bar floor, and brand tile bbox."""
    h, w, _ = arr.shape
    mid_y0 = int(h * 0.14)
    mid_y1 = int(h * 0.86)

    nav_x = _pick_vertical_divider(
        arr,
        x_lo=40,
        x_hi=min(280, w // 3),
        y_lo=mid_y0,
        y_hi=mid_y1,
        min_ridge=5.5,
        min_continuity=0.50,
    )
    nav_anchor = nav_x if nav_x is not None else min(200, w // 6)

    sidebar_x = _pick_vertical_divider(
        arr,
        x_lo=nav_anchor + 160,
        x_hi=min(nav_anchor + 440, int(w * 0.58)),
        y_lo=mid_y0,
        y_hi=mid_y1,
        min_ridge=5.0,
        min_continuity=0.55,
    )
    stage_x0 = sidebar_x if sidebar_x is not None else nav_anchor

    overview_x = _pick_vertical_divider(
        arr,
        x_lo=max(int(w * 0.55), stage_x0 + 240),
        x_hi=w - 180,
        y_lo=mid_y0,
        y_hi=mid_y1,
        min_ridge=5.0,
        min_continuity=0.55,
        prefer_leftmost=True,
    )
    stage_x1 = overview_x if overview_x is not None else (w - 8)

    frame_top_y = _pick_horizontal_divider(
        arr,
        y_lo=1,
        y_hi=min(18, h // 10),
        x_lo=stage_x0 + 20,
        x_hi=stage_x1 - 20,
        min_ridge=5.0,
        min_continuity=0.45,
    )
    if frame_top_y is None:
        # Handle tightly cropped frames where the border rests on row 0-2.
        top_med = np.median(arr[:8, stage_x0 + 20 : stage_x1 - 20, :].astype(np.float32), axis=1)
        top_diff = np.linalg.norm(np.diff(top_med, axis=0), axis=1)
        frame_top_y = int(np.argmax(top_diff)) if top_diff.size and float(top_diff.max()) > 5.0 else 0

    tab_bar_y = _pick_horizontal_divider(
        arr,
        y_lo=max(frame_top_y + 24, 28),
        y_hi=min(frame_top_y + 80, 100),
        x_lo=stage_x0 + 20,
        x_hi=stage_x1 - 20,
        min_ridge=5.0,
        min_continuity=0.45,
    )
    tab_anchor = tab_bar_y if tab_bar_y is not None else (frame_top_y + 48)

    status_bar_top_y = _pick_horizontal_divider(
        arr,
        y_lo=max(tab_anchor + 120, h - 60),
        y_hi=h - 18,
        x_lo=nav_anchor + 16,
        x_hi=w - 20,
        min_ridge=10.0,
        min_continuity=0.65,
        prefer_bottommost=True,
    )
    if status_bar_top_y is None:
        # Light-mode frames often use a 1px border plus a soft downward drop shadow
        # (a strong step edge rather than a symmetric dark/bright ridge).
        s_lo = _clamp(max(tab_anchor + 120, h - 60), 1, h - 2)
        s_hi = _clamp(h - 18, s_lo + 1, h - 1)
        band = arr[:, nav_anchor + 16 : w - 20, :].astype(np.float32)
        row_med = np.median(band, axis=1)
        best_y: int | None = None
        best_step = 0.0
        for y in range(s_lo, s_hi):
            sval = float(np.linalg.norm(row_med[y] - row_med[y - 1]))
            if sval < 12.0:
                continue
            cont = float(np.mean(np.linalg.norm(band[y] - band[y - 1], axis=1) >= 8.0))
            if cont >= 0.70 and sval * cont > best_step:
                best_step = sval * cont
                best_y = y
        status_bar_top_y = best_y
    if status_bar_top_y is None:
        status_bar_top_y = _pick_horizontal_divider(
            arr,
            y_lo=max(tab_anchor + 120, h - 72),
            y_hi=h - 14,
            x_lo=nav_anchor + 16,
            x_hi=w - 20,
            min_ridge=4.0,
            min_continuity=0.45,
            prefer_bottommost=True,
        )
    status_floor_h = (h - status_bar_top_y) if status_bar_top_y is not None else None
    status_anchor = status_bar_top_y if status_bar_top_y is not None else (h - 40)

    # Locate composer bottom border and its 2px accent edge immediately above.
    cx0 = _clamp(stage_x0 + 48, 0, w - 2)
    cx1 = _clamp(stage_x1 - 48, cx0 + 1, w)
    composer_bottom_y = _pick_horizontal_divider(
        arr,
        y_lo=max(tab_anchor + 80, status_anchor - 34),
        y_hi=status_anchor - 4,
        x_lo=cx0,
        x_hi=cx1,
        min_ridge=10.0,
        min_continuity=0.45,
        prefer_bottommost=True,
    )
    if composer_bottom_y is None:
        composer_bottom_y = _clamp(status_anchor - 14, tab_anchor + 60, status_anchor - 4)

    # Prefer the peak-saturation 2-row stripe near the composer bottom edge.
    edge_search_lo = _clamp(status_anchor - 28, tab_anchor + 40, status_anchor - 5)
    edge_search_hi = _clamp(status_anchor - 4, edge_search_lo + 1, status_anchor - 2)
    edge_band = np.median(arr[edge_search_lo:edge_search_hi, cx0:cx1, :].astype(np.float32), axis=1)
    sat = np.max(edge_band, axis=1) - np.min(edge_band, axis=1)
    if sat.size >= 2:
        pair_sat = sat[:-1] + sat[1:]
        best_pair = int(np.argmax(pair_sat))
        composer_edge_y = edge_search_lo + best_pair
    else:
        composer_edge_y = max(0, composer_bottom_y - 2)

    composer_top_y = _pick_horizontal_divider(
        arr,
        y_lo=max(tab_anchor + 80, composer_bottom_y - 220),
        y_hi=max(tab_anchor + 81, composer_bottom_y - 60),
        x_lo=cx0,
        x_hi=cx1,
        min_ridge=12.0,
        min_continuity=0.45,
    )
    if composer_top_y is None:
        composer_top_y = _clamp(composer_bottom_y - 110, tab_anchor + 40, composer_bottom_y - 40)

    brand_tile = _detect_brand_blue_tile(arr, nav_x)

    return {
        "nav_rail_divider_x": nav_x,
        "sidebar_divider_x": sidebar_x,
        "tab_bar_divider_y": tab_bar_y,
        "overview_divider_x": overview_x,
        "status_bar_floor_height": status_floor_h,
        "brand_blue_tile_bbox": brand_tile,
        "_internal": {
            "width": w,
            "height": h,
            "frame_top_y": frame_top_y,
            "status_bar_top_y": status_bar_top_y,
            "composer_top_y": composer_top_y,
            "composer_bottom_y": composer_bottom_y,
            "composer_edge_y": composer_edge_y,
            "stage_x0": stage_x0,
            "stage_x1": stage_x1,
        },
    }


def _sample_roi(arr: np.ndarray, rect: tuple[int, int, int, int]) -> dict[str, Any] | None:
    h, w, _ = arr.shape
    x0, y0, x1, y1 = rect
    x0 = _clamp(x0, 0, w - 1)
    y0 = _clamp(y0, 0, h - 1)
    x1 = _clamp(x1, x0, w)
    y1 = _clamp(y1, y0, h)
    if x1 <= x0 or y1 <= y0:
        return None
    patch = arr[y0:y1, x0:x1, :]
    flat = patch.reshape(-1, 3)
    med = np.median(flat, axis=0)
    packed = (
        (flat[:, 0].astype(np.uint32) << 16)
        | (flat[:, 1].astype(np.uint32) << 8)
        | flat[:, 2].astype(np.uint32)
    )
    vals, counts = np.unique(packed, return_counts=True)
    mode_val = int(vals[int(np.argmax(counts))])
    mode_rgb = [(mode_val >> 16) & 0xFF, (mode_val >> 8) & 0xFF, mode_val & 0xFF]
    med_rgb = [round(float(med[0]), 1), round(float(med[1]), 1), round(float(med[2]), 1)]
    b_minus_r = round(float(med[2] - med[0]), 1)
    return {
        "rect": [x0, y0, x1 - x0, y1 - y0],
        "pixels": int(flat.shape[0]),
        "median_rgb": med_rgb,
        "mode_rgb": mode_rgb,
        "b_minus_r": b_minus_r,
    }


def _panel_rects(geom: dict[str, Any]) -> dict[str, tuple[int, int, int, int] | None]:
    meta = geom["_internal"]
    w = meta["width"]
    h = meta["height"]
    frame_top = meta["frame_top_y"]
    nav_x = geom["nav_rail_divider_x"]
    sidebar_x = geom["sidebar_divider_x"]
    tab_y = geom["tab_bar_divider_y"] or (frame_top + 48)
    overview_x = geom["overview_divider_x"]
    status_top = meta["status_bar_top_y"] or (h - 40)
    comp_top = meta["composer_top_y"]
    comp_bot = meta["composer_bottom_y"]
    comp_edge = meta["composer_edge_y"]
    stage_x0 = meta["stage_x0"]
    stage_x1 = meta["stage_x1"]

    nav_anchor = nav_x if nav_x is not None else min(195, w // 6)

    # Choose lower interior regions of nav_rail/sidebar/center_stage so median
    # and mode reflect true surface fill rather than header widgets or avatars.
    nav_rect = (
        max(6, int(nav_anchor * 0.12)),
        max(tab_y + 80, int(h * 0.45)),
        max(12, nav_anchor - 8),
        max(tab_y + 120, status_top - 48),
    )

    sidebar_rect: tuple[int, int, int, int] | None = None
    if sidebar_x is not None and sidebar_x - nav_anchor >= 80:
        sidebar_rect = (
            nav_anchor + 14,
            max(tab_y + 60, int(h * 0.35)),
            sidebar_x - 14,
            max(tab_y + 100, status_top - 24),
        )

    tab_bar_rect = (
        stage_x0 + 24,
        frame_top + 6,
        max(stage_x0 + 60, stage_x1 - 24),
        max(frame_top + 12, tab_y - 6),
    )

    center_stage_rect = (
        stage_x0 + 24,
        tab_y + 20,
        max(stage_x0 + 80, stage_x1 - 24),
        max(tab_y + 60, comp_top - 20),
    )

    comp_h = max(20, comp_bot - comp_top)
    composer_rect = (
        stage_x0 + 48,
        comp_top + max(10, int(comp_h * 0.25)),
        max(stage_x0 + 100, stage_x1 - 48),
        max(comp_top + 20, comp_bot - max(36, int(comp_h * 0.38))),
    )

    overview_rect: tuple[int, int, int, int] | None = None
    if overview_x is not None and (w - overview_x) >= 120:
        overview_rect = (
            overview_x + 16,
            tab_y + 20,
            w - 20,
            status_top - 24,
        )

    status_bar_rect = (
        nav_anchor + 24,
        status_top + 6,
        w - 24,
        h - 6,
    )

    frame_border_top_rect = (
        stage_x0 + 24,
        frame_top,
        max(stage_x0 + 80, stage_x1 - 24),
        frame_top + 1,
    )

    div_x = sidebar_x if sidebar_x is not None else nav_x
    pane_divider_rect: tuple[int, int, int, int] | None = None
    if div_x is not None:
        pane_divider_rect = (
            div_x,
            tab_y + 12,
            div_x + 1,
            status_top - 12,
        )

    composer_edge_rect = (
        stage_x0 + 56,
        comp_edge,
        max(stage_x0 + 110, stage_x1 - 56),
        comp_edge + 2,
    )

    return {
        "nav_rail": nav_rect,
        "sidebar": sidebar_rect,
        "tab_bar": tab_bar_rect,
        "center_stage": center_stage_rect,
        "composer": composer_rect,
        "overview_panel": overview_rect,
        "status_bar": status_bar_rect,
        "frame_border_top": frame_border_top_rect,
        "pane_divider_vert": pane_divider_rect,
        "composer_edge_2px": composer_edge_rect,
    }


def _save_bounded_jpeg(img: Image.Image, out_path: Path, max_bytes: int, max_width: int) -> int:
    work = img.convert("RGB")
    if work.width > max_width:
        nh = max(1, int(round(work.height * (max_width / work.width))))
        work = work.resize((max_width, nh), LANCZOS_FILTER)

    for _ in range(8):
        for quality in (82, 76, 70, 64, 58, 52, 46, 40, 34, 28, 22):
            buf = io.BytesIO()
            work.save(buf, format="JPEG", quality=quality, optimize=True, progressive=True)
            data = buf.getvalue()
            if len(data) <= max_bytes:
                out_path.write_bytes(data)
                return len(data)
        nw = max(160, int(work.width * 0.85))
        nh = max(90, int(work.height * 0.85))
        if (nw, nh) == work.size:
            break
        work = work.resize((nw, nh), LANCZOS_FILTER)

    buf = io.BytesIO()
    work.save(buf, format="JPEG", quality=20, optimize=True)
    data = buf.getvalue()
    out_path.write_bytes(data)
    return len(data)


def _write_downscales(
    wings_logical: Image.Image,
    geom: dict[str, Any],
    downscale_dir: Path,
) -> dict[str, dict[str, Any]]:
    downscale_dir.mkdir(parents=True, exist_ok=True)
    meta = geom["_internal"]
    w = meta["width"]
    h = meta["height"]
    nav_x = geom["nav_rail_divider_x"] or min(200, w // 6)
    sidebar_x = geom["sidebar_divider_x"] or min(w, nav_x + 340)
    tab_y = geom["tab_bar_divider_y"] or (meta["frame_top_y"] + 48)
    overview_x = geom["overview_divider_x"] or max(0, w - 380)
    status_top = meta["status_bar_top_y"] or (h - 40)
    comp_top = meta["composer_top_y"]
    stage_x0 = meta["stage_x0"]
    stage_x1 = meta["stage_x1"]

    outputs: dict[str, dict[str, Any]] = {}
    full_path = downscale_dir / "full.jpg"
    full_bytes = _save_bounded_jpeg(wings_logical, full_path, MAX_FULL_JPEG_BYTES, max_width=1200)
    outputs["full"] = {"path": str(full_path), "bytes": full_bytes}

    zones = {
        "rail": (0, 0, min(w, nav_x + 16), h),
        "sidebar": (max(0, nav_x - 8), 0, min(w, sidebar_x + 16), h),
        "tabbar": (max(0, nav_x - 8), 0, w, min(h, tab_y + 28)),
        "composer": (
            max(0, stage_x0 - 8),
            max(0, comp_top - 28),
            min(w, stage_x1 + 8),
            min(h, status_top + 8),
        ),
        "overview": (max(0, overview_x - 16), 0, w, h),
    }
    for name, box in zones.items():
        x0, y0, x1, y1 = box
        if x1 <= x0 or y1 <= y0:
            continue
        crop = wings_logical.crop((x0, y0, x1, y1))
        zpath = downscale_dir / f"{name}.jpg"
        zbytes = _save_bounded_jpeg(crop, zpath, MAX_ZONE_JPEG_BYTES, max_width=960)
        outputs[name] = {
            "path": str(zpath),
            "bytes": zbytes,
            "crop": [x0, y0, x1 - x0, y1 - y0],
        }
    return outputs


def _public_geom(geom: dict[str, Any]) -> dict[str, Any]:
    return {k: v for k, v in geom.items() if not k.startswith("_")}


def _fmt_rgb(rgb: list[float] | list[int] | None) -> str:
    if rgb is None:
        return "-"
    return f"({int(round(rgb[0])):3d},{int(round(rgb[1])):3d},{int(round(rgb[2])):3d})"


def _print_summary(report: dict[str, Any]) -> None:
    imgs = report["images"]
    print(
        f"panel_diff: wings={imgs['wings_physical'][0]}x{imgs['wings_physical'][1]} "
        f"(/{imgs['wings_scale']} -> {imgs['wings_logical'][0]}x{imgs['wings_logical'][1]}) "
        f"ref={imgs['ref_physical'][0]}x{imgs['ref_physical'][1]} "
        f"(/{imgs['ref_scale']} -> {imgs['ref_logical'][0]}x{imgs['ref_logical'][1]})"
    )
    print("\nGeometry invariants (logical px):")
    print(f"  {'metric':<26} {'wings':>10} {'ref':>10} {'delta':>10}")
    wg = report["geometry"]["wings"]
    rg = report["geometry"]["ref"]
    dg = report["geometry"]["delta"]
    for key in (
        "nav_rail_divider_x",
        "sidebar_divider_x",
        "tab_bar_divider_y",
        "overview_divider_x",
        "status_bar_floor_height",
    ):
        wv = "-" if wg[key] is None else str(wg[key])
        rv = "-" if rg[key] is None else str(rg[key])
        dv = "-" if dg[key] is None else f"{dg[key]:+d}"
        print(f"  {key:<26} {wv:>10} {rv:>10} {dv:>10}")

    def fmt_bbox(bb: dict[str, Any] | None) -> str:
        if bb is None:
            return "none"
        return f"x={bb['x']} y={bb['y']} {bb['width']}x{bb['height']} med={_fmt_rgb(bb['median_rgb'])}"

    print(f"  {'brand_blue_tile_wings':<26} {fmt_bbox(wg['brand_blue_tile_bbox'])}")
    print(f"  {'brand_blue_tile_ref':<26} {fmt_bbox(rg['brand_blue_tile_bbox'])}")

    print("\nPanels (median RGB / mode RGB / B-R cast / Euclidean delta):")
    print(
        f"  {'panel':<19} {'wings_med':<15} {'ref_med':<15} "
        f"{'wings_mode':<15} {'ref_mode':<15} {'wB-R':>6} {'rB-R':>6} {'dEuc':>7}"
    )
    for name in PANEL_NAMES:
        row = report["panels"][name]
        w_s = row["wings"]
        r_s = row["ref"]
        w_br = "-" if w_s is None else f"{w_s['b_minus_r']:+5.1f}"
        r_br = "-" if r_s is None else f"{r_s['b_minus_r']:+5.1f}"
        de = "-" if row["euclidean_delta"] is None else f"{row['euclidean_delta']:7.2f}"
        print(
            f"  {name:<19} "
            f"{_fmt_rgb(w_s['median_rgb'] if w_s else None):<15} "
            f"{_fmt_rgb(r_s['median_rgb'] if r_s else None):<15} "
            f"{_fmt_rgb(w_s['mode_rgb'] if w_s else None):<15} "
            f"{_fmt_rgb(r_s['mode_rgb'] if r_s else None):<15} "
            f"{w_br:>6} {r_br:>6} {de:>7}"
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compare Wings capture RGB panels and shell geometry against a reference PNG."
    )
    parser.add_argument("--wings", required=True, type=Path, help="Path to Wings capture PNG")
    parser.add_argument("--ref", required=True, type=Path, help="Path to reference capture PNG")
    parser.add_argument("--out", type=Path, default=None, help="Optional output JSON report path")
    parser.add_argument(
        "--downscale-dir",
        type=Path,
        default=None,
        help="Optional directory for <60 KB full.jpg and cropped zone JPEGs",
    )
    parser.add_argument(
        "--fail-above",
        type=float,
        default=None,
        help="Exit 4 if any non-edge core panel dEuc exceeds this threshold",
    )
    parser.add_argument(
        "--json-stdout",
        action="store_true",
        help="Emit compact JSON report to stdout instead of the text summary",
    )
    args = parser.parse_args(argv)

    if args.fail_above is not None and (not math.isfinite(args.fail_above) or args.fail_above < 0.0):
        parser.error("--fail-above must be a finite non-negative number")

    for label, path in (("--wings", args.wings), ("--ref", args.ref)):
        if not path.is_file():
            sys.stderr.write(f"panel_diff: {label} file not found: {path}\n")
            return 1

    try:
        with Image.open(args.wings) as wi:
            wings_raw = wi.convert("RGB")
        with Image.open(args.ref) as ri:
            ref_raw = ri.convert("RGB")
    except Exception as exc:
        sys.stderr.write(f"panel_diff: failed to open image: {exc}\n")
        return 1

    wings_scale, ref_scale = _choose_scales(wings_raw.size, ref_raw.size)
    wings_logical_img, wings_arr = _to_logical_rgb(wings_raw, wings_scale)
    _, ref_arr = _to_logical_rgb(ref_raw, ref_scale)

    if _is_blank_rgb(np.asarray(wings_raw, dtype=np.uint8)):
        sys.stderr.write(f"panel_diff: BLANK_CAPTURE: {args.wings} is solid-color/blank\n")
        blank_payload = {
            "schema_version": 1,
            "status": "blank_capture",
            "wings": str(args.wings),
            "ref": str(args.ref),
        }
        if args.out is not None:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(json.dumps(blank_payload, indent=2) + "\n", encoding="utf-8")
        if args.json_stdout:
            print(json.dumps(blank_payload, separators=(",", ":")))
        return 2

    w_geom = detect_geometry(wings_arr)
    r_geom = detect_geometry(ref_arr)
    w_rects = _panel_rects(w_geom)
    r_rects = _panel_rects(r_geom)

    panels: dict[str, Any] = {}
    for name in PANEL_NAMES:
        wr = w_rects[name]
        rr = r_rects[name]
        ws = _sample_roi(wings_arr, wr) if wr is not None else None
        rs = _sample_roi(ref_arr, rr) if rr is not None else None
        delta_rgb = None
        euc = None
        delta_br = None
        if ws is not None and rs is not None:
            dr = round(ws["median_rgb"][0] - rs["median_rgb"][0], 1)
            dg = round(ws["median_rgb"][1] - rs["median_rgb"][1], 1)
            db = round(ws["median_rgb"][2] - rs["median_rgb"][2], 1)
            delta_rgb = [dr, dg, db]
            euc = round(math.sqrt(dr * dr + dg * dg + db * db), 2)
            delta_br = round(ws["b_minus_r"] - rs["b_minus_r"], 1)
        panels[name] = {
            "wings": ws,
            "ref": rs,
            "delta_rgb": delta_rgb,
            "delta_b_minus_r": delta_br,
            "euclidean_delta": euc,
        }

    w_pub = _public_geom(w_geom)
    r_pub = _public_geom(r_geom)
    geom_delta: dict[str, Any] = {}
    for key in (
        "nav_rail_divider_x",
        "sidebar_divider_x",
        "tab_bar_divider_y",
        "overview_divider_x",
        "status_bar_floor_height",
    ):
        wv = w_pub[key]
        rv = r_pub[key]
        geom_delta[key] = (wv - rv) if (wv is not None and rv is not None) else None

    w_bb = w_pub["brand_blue_tile_bbox"]
    r_bb = r_pub["brand_blue_tile_bbox"]
    geom_delta["brand_blue_tile_bbox"] = (
        {
            "dx": w_bb["x"] - r_bb["x"],
            "dy": w_bb["y"] - r_bb["y"],
            "dw": w_bb["width"] - r_bb["width"],
            "dh": w_bb["height"] - r_bb["height"],
        }
        if (w_bb is not None and r_bb is not None)
        else None
    )

    downscales = None
    if args.downscale_dir is not None:
        downscales = _write_downscales(wings_logical_img, w_geom, args.downscale_dir)

    report: dict[str, Any] = {
        "schema_version": 1,
        "status": "ok",
        "images": {
            "wings_path": str(args.wings),
            "ref_path": str(args.ref),
            "wings_physical": [wings_raw.width, wings_raw.height],
            "ref_physical": [ref_raw.width, ref_raw.height],
            "wings_scale": wings_scale,
            "ref_scale": ref_scale,
            "wings_logical": [int(wings_arr.shape[1]), int(wings_arr.shape[0])],
            "ref_logical": [int(ref_arr.shape[1]), int(ref_arr.shape[0])],
            "logical_size_delta": [
                int(wings_arr.shape[1]) - int(ref_arr.shape[1]),
                int(wings_arr.shape[0]) - int(ref_arr.shape[0]),
            ],
        },
        "geometry": {
            "wings": w_pub,
            "ref": r_pub,
            "delta": geom_delta,
        },
        "panels": panels,
        "downscales": downscales,
    }

    exit_code = 0
    exceeded: list[dict[str, Any]] = []
    if args.fail_above is not None:
        for name in CORE_PANEL_NAMES:
            euc = panels[name]["euclidean_delta"]
            if euc is not None and euc > args.fail_above:
                exceeded.append({"panel": name, "euclidean_delta": euc})
        report["threshold_check"] = {
            "fail_above": args.fail_above,
            "core_panels": list(CORE_PANEL_NAMES),
            "exceeded": exceeded,
        }
        if exceeded:
            report["status"] = "threshold_exceeded"
            exit_code = 4

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if args.json_stdout:
        print(json.dumps(report, separators=(",", ":")))
    else:
        _print_summary(report)
        if downscales is not None:
            print("\nDownscaled JPEGs:")
            for key, info in downscales.items():
                print(f"  {key:<10} {info['bytes']:>6} B  {info['path']}")

    if exceeded:
        details = ", ".join(f"{item['panel']}={item['euclidean_delta']:.2f}" for item in exceeded)
        sys.stderr.write(
            f"panel_diff: FAIL: core panel dEuc exceeded --fail-above {args.fail_above:g}: {details}\n"
        )
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
