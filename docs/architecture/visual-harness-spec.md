# Visual Capture and Diff-Gallery Specification (Gate 4)

## 1. Purpose

Gate 4 validates visual parity between Wings (`hermes-wings`) and the Hermes Desktop Portal React webapp across **32 canonical interactive states** covering all five native core surfaces (`crates/wings-protocol/src/lib.rs` pins `BASELINE_REV = "01d014a"`; note that `fixtures/states.json` currently records `"baseline_commit": "28e866a"`):

1. `wings-shell` — idle shell (dark/light, 1440x900 and 1200x800), zoomed navigation rail, command palette, toast region, full light-mode chat, narrow-width chat
2. `wings-sidebar` — default collapsed projects with nested `Working` child, expanded project folder, zoomed pinned shelf, session row context menu
3. `wings-transcript` — rich Markdown (dark/light), GitHub pull request (PR) hover card, Linear issue hover card, scroll-to-bottom pill, expanded tool row drawer, clarify card
4. `wings-composer` — focused empty (dark/light), focused with attachments, effort picker (dark/light), model picker (dark/light), overflow more menu
5. `wings-overview` — plain agent with 1 item (must not render `Screen`), plain agent with 36 items (`All`/`Files`/`Web` filter pills), bot agent with `Screen` section in off state

Artifacts in this repository:

| Path | Role |
| --- | --- |
| `fixtures/states.json` | Canonical list of 32 states, viewports, themes, `interactive_steps`, `color_probes`, and structural assertions |
| `tools/capture_reference.mjs` | Headless Chromium capture runner for Hermes Desktop's `dist-webapp/` |
| `tools/run-render-states.sh` | Wrapper for the standalone `tools/render-states` offline GPUI headless renderer (no display server) |
| `tools/mac-capture-wings.sh` | macOS window capture runner using isolated `HOME` and `HERMES_HOME` directories |
| `tools/panel_diff.py` | Single-pair RGB panel diff tool (writes optional JSON report) |
| `tools/diff_gallery.py` | 3-up composite generator, pixel and CIE76 Delta-E (`ΔE`) diff calculator, `diff-report.json`, and self-contained `gallery.html` |

All states use anonymized synthetic data only. Do not commit captured PNGs; write outputs to a scratch directory outside the repository or under git-ignored `fixtures/captures/`.

---

## 2. Runtime Dependencies

- **Node.js:** 22 or newer.
- **Playwright and Chromium** (for `tools/capture_reference.mjs`): `playwright-core` or `playwright` plus a Chromium binary. `capture_reference.mjs` resolves standard module imports first, checks `PLAYWRIGHT_MODULE` and `~/.hermes/hermes-agent/node_modules` / `~/hermes-agent/node_modules`, and accepts `--playwright <path>` and `--browser-exe <path>`.
- **Python diff backend** (for `tools/diff_gallery.py` and `tools/panel_diff.py`): Python 3 with Pillow and NumPy recommended for speed and labeled 3-up headers. `diff_gallery.py` includes a pure-Python standard-library PNG fallback (8-bit non-interlaced RGB/RGBA) when Pillow or NumPy is absent.
- **Offline GPUI headless rendering** (for `tools/run-render-states.sh`): Vulkan installable client driver (ICD) such as Lavapipe (`/usr/share/vulkan/icd.d/lvp_icd.json`, the default) or a hardware GPU driver (`/usr/share/vulkan/icd.d/nvidia_icd.json`). No X11 or Wayland display server is required.

---

## 3. Running Reference Captures (`tools/capture_reference.mjs`)

Reference captures run headless Chromium against the built Portal React webapp (`dist-webapp/`).

### Smoke test (no gateway)

```bash
node tools/capture_reference.mjs \
  --webapp /path/to/dist-webapp \
  --smoke \
  --out /tmp/wings-capture-test
```

### Full suite against `mock_gateway.mjs`

Two serving modes are supported:

1. **Ephemeral static server and reverse proxy (default when `--webapp` is passed):** binds `127.0.0.1:0`, serves `dist-webapp/`, injects browser-host bootstrap globals (`__HERMES_UI_SURFACE__ = 'webapp'`, `__HERMES_AUTH_REQUIRED__ = false`, `__HERMES_BASE_PATH__`, `__HERMES_DASHBOARD_PROFILE__`), and proxies `/api`, `/v1`, `/ws` (including HTTP `upgrade`), `/health`, `/ready`, `/__wings__`, and `/webapp/` to `--gateway-url`. This preserves `browser-transport.ts`'s same-origin requirement.
2. **Direct gateway serving (`--use-gateway-webapp`, alias `--serve-webapp`, or omit `--webapp`):** navigates straight to `--gateway-url` when the gateway serves the webapp itself.

```bash
node tools/capture_reference.mjs \
  --webapp /path/to/dist-webapp \
  --gateway-url http://127.0.0.1:18789 \
  --token <token> \
  --states fixtures/states.json \
  --out /tmp/wings-capture-ref
```

Use `--only <id[,id...]>` (repeatable) to capture a subset, and `--allow-step-errors` to keep running after a failing state while still exiting nonzero.

### Determinism and Seeding

- Launch flags: `--force-color-profile=srgb`, `--font-render-hinting=none`, `--disable-lcd-text`, `--disable-dev-shm-usage`, `--mute-audio`, `--hide-scrollbars` (plus `--no-sandbox` and `--disable-setuid-sandbox` on Linux).
- Context: `deviceScaleFactor: 1`, `reducedMotion: 'reduce'`, `colorScheme` matching the state's theme, `locale: 'en-US'`, `timezoneId: 'UTC'`, `serviceWorkers: 'block'`.
- Clock: installed via Playwright `page.clock.install` at `fixed_clock_iso` (`2026-12-18T00:00:00.000Z`).
- `localStorage` keys seeded before first script execution:
  - `hermes.desktop.agentShell.v1 = "true"`
  - `hermes-desktop-mode-v1 = "dark" | "light"`
  - `hermes-desktop-theme-v2 = "portal"`
  - `hermes-boot-color-scheme = "dark" | "light"`
  - `hermes-boot-background = "#07071a" | "#f2f2f2"`
  - `hermes.desktop.guidance.v1 = {"firstTimeSplash":"seen","renameSplash":"not_applicable"}`
- `sessionStorage` auth key (when `--token` is passed and ticket exchange is skipped):
  - `hermes.webapp.session.v1:${JSON.stringify([origin, basePath])}`
- Before each screenshot: waits for `networkidle` (soft timeout recorded in metadata), `document.fonts.ready`, two `requestAnimationFrame` ticks, and captures with `animations: 'disabled'` and `caret: 'hide'`.

### Scenario Hook Contract (`tools/mock_gateway.mjs`)

Before opening each state with a `fixture_scenario`, `capture_reference.mjs` sends:

```http
POST /__wings__/scenario
Content-Type: application/json
X-Hermes-Session-Token: <token>   (when provided)

{"scenario": "<fixture_scenario>", "state_id": "<id>", "theme": "dark|light"}
```

It also passes `?shell=redesign&scenario=<fixture_scenario>` on the URL and invokes `window.__WINGS_FIXTURE__.loadScenario(scenario)` if present.

### Metadata Output (`<id>.meta.json`)

Each state produces `<id>.png` and `<id>.meta.json` containing `id`, `surface`, `theme`, `viewport`, `clip`, `png_bytes`, `status`, `probes` (each with `found`, `visible`, `rect`, `text`, raw `styles`, and parsed `{r, g, b, a}` `colors`), `assertions`, `step_errors`, `console_errors`, `page_errors`, `request_failed`, and `counts`.

---

## 4. Producing Wings Captures

### Offline headless renderer (`tools/run-render-states.sh`)

The standalone `tools/render-states` crate renders presets using GPUI's `HeadlessAppContext`, `gpui_renderer_wgpu::WgpuHeadlessRenderer`, and `CosmicTextSystem` with bundled TTF/OTF fonts (`Wings Sans`, `Oswald`, `Noto Sans Thai`, `JetBrains Mono`) and `wings_ui::WingsAssets` SVGs:

```bash
tools/run-render-states.sh -- \
  --fixture fixtures/golden-state.json \
  --out /tmp/wings-capture-wings \
  --states all
```

Pass `--vk-icd lvp|nvidia|PATH`, `--release` (default), `--debug`, `--no-build`, or `--build-only` before `--` (see `tools/run-render-states.sh --wrapper-help`). Pass `--skin portal|noir|mono`, `--states-json PATH`, `--ref-dir PATH|none`, `--collapsed-rail`, `--width N`, `--height N`, `--scale F`, or `--fonts-dir PATH` after `--`.

### Live macOS window capture (`tools/mac-capture-wings.sh`)

For macOS Metal and CoreText parity against a built `Hermes Wings.app` (built with `gpui_platform`'s `font-kit` feature), run in an isolated `HOME` and `HERMES_HOME`:

```bash
tools/mac-capture-wings.sh \
  --app "/path/to/Hermes Wings.app" \
  --out /tmp/wings-capture-mac \
  --fixture fixtures/golden-state.json \
  --states transcript-rich-dark,shell-idle-dark
```

Never point capture runs at a real `~/.hermes` directory.

---

## 5. Running Diffs and Gallery

### Single-pair diff (`tools/panel_diff.py`)

```bash
python3 tools/panel_diff.py \
  --wings /tmp/wings-capture-wings/transcript-rich-dark.png \
  --ref /tmp/wings-capture-ref/transcript-rich-dark.png \
  --out /tmp/wings-diff/transcript-rich-dark.json
```

### Multi-state diff and HTML gallery (`tools/diff_gallery.py`)

```bash
python3 tools/diff_gallery.py \
  --ref /tmp/wings-capture-ref \
  --wings /tmp/wings-capture-wings \
  --states fixtures/states.json \
  --out /tmp/wings-diff \
  --max-diff-pct 1.0 \
  --max-delta-e 3.0
```

Outputs:

- `composites/<id>.png` — labeled 3-up image (`REFERENCE | WINGS | DIFF HEATMAP x4`) with a dimmed grayscale underlay behind the amplified heatmap.
- `diff-report.json` — sorted worst-first by severity (`decode-error`, `size-mismatch`, `missing-*`, `fail`, `pass`), then descending `diff_pct`, `max_probe_delta_e`, and root mean square error (RMSE). Includes `summary` counts and `triage_queue`.
- `gallery.html` — self-contained single-file HTML viewer (composites embedded as base64 data URIs by default; pass `--no-embed` to use relative paths) with status filters, state-ID search, expandable color-probe tables, and click-to-zoom.

Exit code is `0` only when every state has `status == "pass"` (and at least one state was evaluated); otherwise `1`. Missing or size-mismatched PNGs are reported cleanly without crashing.

---

## 6. Triaging Diffs and Font-Rendering Caveats

Iterate over `triage_queue` in `diff-report.json` (sorted worst-first) and inspect each composite alongside `diff_pct`, `max_probe_delta_e`, `bbox_of_diff`, `failing_probes`, and `reasons`:

- **Real visual defect:** wrong surface or border token (`ΔE > 3.0`), missing or extra section (for example, `Screen` appearing on a plain agent), clipped or overlapping layout, missing hover card or menu, or stray strokes.
- **Expected font-metric drift:** small 1–2 px text-baseline, glyph-width, or anti-aliasing shifts confined to text runs while background and border `ΔE <= 3.0` and container bounding boxes match.

Even with bundled font files, Linux (FreeType/Skia) and macOS (CoreText) rasterize glyph stems, subpixel anti-aliasing, and kerning differently, and system fallback glyphs differ. Combine `diff_pct` (default `--channel-tolerance 2`) with per-probe CIE76 `ΔE`, bounding-box deltas, structural assertions, and visual review for Linux iteration, and run Mac-vs-Mac captures when checking macOS text rendering parity.

---

## 7. Process Hygiene

- `capture_reference.mjs` closes the Playwright browser and destroys open keep-alive sockets on its ephemeral HTTP server in a `finally` block (as well as on `SIGINT` and `SIGTERM`).
- Stop any auxiliary `mock_gateway.mjs` process by exact process ID (PID); never run `pkill` or `killall`.
