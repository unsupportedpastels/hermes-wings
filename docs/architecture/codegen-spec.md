# Wings Design-System Codegen Specification

`tools/gen_design.py` is Wings' deterministic, Python standard-library-only design-system generator. It extracts Portal Cascading Style Sheets (CSS) tokens, exact Hermes Desktop Scalable Vector Graphics (SVG) icons, exact English internationalization (i18n) strings, and font and brand-asset metadata directly from Hermes Desktop (`apps/desktop`) so Wings never hand-copies hex colors, SVGs, or user-facing strings.

No timestamps, random values, process IDs (PIDs), or absolute host paths are written into any generated artifact. All JSON maps use `sort_keys=True` and all Rust lookup tables are sorted lexicographically for deterministic output and `O(log n)` binary search.

## Runtime Requirements

- Python 3 (standard library only; no third-party Python packages).
- `node` (used solely to evaluate TypeScript i18n modules; pairs with the workspace `esbuild` package when `@/` or `@hermes/shared/*` path aliases are present, writing temporary bundles strictly inside `tempfile.TemporaryDirectory()`).
- Optional: `git` on `PATH` to record the source `apps/desktop` commit hash.
- Read-only access to the upstream `apps/desktop` checkout (the generator never writes into `apps/desktop`).

## CLI Interface

```bash
# Dry run into a scratch directory
python3 tools/gen_design.py --out /path/to/out_root

# Write directly into the Wings workspace crates
python3 tools/gen_design.py --write

# Verify target matches freshly regenerated output (exits nonzero with diff on drift)
python3 tools/gen_design.py --check --out /path/to/out_root
python3 tools/gen_design.py --check --write
```

| Flag | Default | Description |
| --- | --- | --- |
| `--desktop PATH` | `~/.hermes/hermes-agent/apps/desktop` | Path to upstream `apps/desktop`. |
| `--ref REF` | auto on `--check` | Git commit or ref in the upstream repo to extract read-only via `git archive` into a temporary directory. Against the default `--desktop`, `--check` reads `source.baseline` from `crates/wings-tokens/design-manifest.json`; pass `--ref 6ecdb1f` (or the target commit) explicitly with `--write`. |
| `--out PATH` | none | Output root (`tokens/generated.rs`, `icons/generated.rs`, `icons/svg/*.svg`, `i18n/generated.rs`, `manifest.json`). Mutually exclusive with `--write`. |
| `--write` | false | Writes directly into `crates/wings-{tokens,icons,i18n}/`. Mutually exclusive with `--out`. |
| `--check` | false | Regenerates into a temporary directory and exits nonzero with a diff summary if any file is missing, changed, or extra (`*.svg`). |
| `--icon-list PATH` | built-in set (149) | Optional JSON array (or `{"icons": [...]}`) of icon specs. |
| `--node-modules PATH` | auto | Repeatable extra `node_modules` root to search before falling back to the pnpm store. |
| `--pnpm-store PATH` | auto | Optional pnpm v11 store path containing `index.db` and `files/` (opened read-only). |
| `--copy-assets` | false | Also copy discovered font files, license texts, and brand assets. |
| `--repo-root PATH` | `Path(__file__).parent.parent` | Repository root used by `--write` and `--check` (without `--out`). |
| `--quiet` | false | Suppress stderr warnings for unresolved color tokens (still recorded in `manifest.json`). |

## Output Layout

| Artifact | `--out <dir>` | `--write` (`<repo>`) |
| --- | --- | --- |
| Tokens Rust module | `<dir>/tokens/generated.rs` | `crates/wings-tokens/src/generated.rs` |
| Icons Rust module | `<dir>/icons/generated.rs` | `crates/wings-icons/src/generated.rs` |
| Raw SVG files | `<dir>/icons/svg/*.svg` | `crates/wings-icons/assets/svg/*.svg` |
| i18n Rust module | `<dir>/i18n/generated.rs` | `crates/wings-i18n/src/generated.rs` |
| Manifest JSON | `<dir>/manifest.json` | `crates/wings-tokens/design-manifest.json` |
| Copied fonts (`--copy-assets`) | `<dir>/fonts/*` | `crates/wings-icons/assets/fonts/*` |
| Copied brand assets (`--copy-assets`) | `<dir>/brand/*` | `crates/wings-icons/assets/brand/*` |

The `include_bytes!` path prefix in `icons/generated.rs` is computed with `os.path.relpath(svg_dir, icons_rs.parent)` so both layouts compile standalone (`"svg/<name>.svg"` for `--out`, `"../assets/svg/<name>.svg"` for `--write`).

## Inputs and Extraction Rules

### 1. Tokens (`tokens/generated.rs`)

Reads CSS custom properties in Hermes Desktop's actual import and cascade order:

1. `src/styles.css` (`@layer base` `:root` / `:root.dark`, unlayered `:root` / `.dark`, `@theme inline`).
2. `src/app/redesign/tokens/tailwind.css` (`@theme inline`).
3. `src/app/redesign/tokens/index.css` imports (`raw.css`, `color.css`, `type.css`, `space.css`, `shape.css`, `motion.css`, `layers.css`, `bridge.css`, `sidebar.css`).
4. `src/themes/portal.ts` (`colors`, `darkColors`, and `customCSS`).
5. Inline root seeds mirroring `src/themes/context.tsx` (`applyTheme()`), including `--dt-primary-solid` via the 0.2-step Web Content Accessibility Guidelines (WCAG) 4.5:1 `ensureContrast` ladder against `#fcfcfc` and `--dt-midground-foreground` via `readableInk`.

Cascade precedence matches CSS Cascading Level 5 for non-`!important` author rules: `(is_inline, is_unlayered, layer_order, specificity, source_order)`. The Portal body rule `:root[data-shell='portal'] body { --ui-success: var(--portal-status-online); }` (`tokens/bridge.css`) is given `is_inline = 2` so descendants inside `<body>` inherit Portal's online green rather than the inline `:root` harmonized value.

Rules inside `@media`, `@supports`, `@keyframes`, `@container`, `@font-face`, and `@property`, as well as selectors scoped to `[data-custom-skin]`, `[data-hermes-glass]`, `[data-portal-density='compact']`, `[data-portal-sidebar='slim'|'rows']`, `[data-portal-reading-width=...]`, or non-root descendants, are excluded from the default Portal root snapshot.

Each token is evaluated for `light` and `dark` in the default `blue` accent, and then across all 8 Portal accents (`blue`, `violet`, `pink`, `red`, `orange`, `yellow`, `green`, `cyan`) via `[data-portal-accent='<name>']`. Tokens whose resolved RGBA varies across accents are emitted in `ACCENT_COLORS`. Built-in alternate skin palettes (`noir` and `mono`, yielding `SKIN_NAMES = &["portal", "noir", "mono"]`) are also generated.

#### `var()` and `calc()` Resolution

- `var(--name[, fallback])` expands recursively with a cycle guard (`frozenset` stack) and top-level comma splitting so nested `var()` and `color-mix()` fallbacks work.
- `calc(...)` uses a safe recursive-descent arithmetic evaluator (no `eval()`). `rem` converts at `1rem = 16.0px`; `s` converts to `ms`. Viewport and container units (`vw`, `vh`, `dvh`, `cqi`, `cqw`, etc.) and `env(...)` are never guessed — they remain listed under `tokens.unresolved_non_scalar` in `manifest.json`.

#### Color Math Formulas (CSS Color 4 / 5)

All resolved colors are encoded as packed 8-bit sRGB `u32` (`0xRRGGBBAA`). Channel quantization clamps to `[0, 1]` and rounds half-away-from-zero with a tiny IEEE-754 guard epsilon to match browser `lroundf` when an exact decimal half falls slightly below `.5` in binary float64 (for example, `217 * 0.86 + 242 * 0.14 = 220.5` representing `220.49999999999997` -> `221` = `0xdd`):

```text
u8(c) = floor(clamp(c, 0, 1) * 255 + 0.5 + 1e-12)
```

Supported syntaxes:

- **Hex:** `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`.
- **RGB:** `rgb(...)` / `rgba(...)` in legacy comma or modern space/slash syntax, with numeric `[0, 255]` or percentage channels and numeric or percentage alpha.
- **HSL:** `hsl(...)` / `hsla(...)` in legacy or modern syntax; hue angles support `deg`, `grad` (`× 0.9`), `rad`, and `turn` (`× 360`).
- **sRGB transfer** (CSS Color 4):
  - `to_linear(c) = c / 12.92` if `|c| <= 0.04045`, else `sign(c) * ((|c| + 0.055) / 1.055)^2.4`.
  - `from_linear(c) = c * 12.92` if `|c| <= 0.0031308`, else `sign(c) * (1.055 * |c|^(1/2.4) - 0.055)`.
- **OKLab / OKLCH** (CSS Color 4 Bjorn Ottosson matrices, D65):
  - Linear sRGB -> LMS -> cube root `(l', m', s')` -> `(L, a, b)` and exact inverse.
  - `oklch(L C H [/ A])`: percentage `L` scales `[0, 1]`, percentage `C` scales `[0, 0.4]`, `a = C cos(H)`, `b = C sin(H)`.
  - Relative syntax `oklch(from <color> L C H [/ A])`.
- **`color-mix(in <space> [<hue-method> hue], c1 [p1], c2 [p2])`** (CSS Color 5):
  - Supports `srgb`, `srgb-linear`, `oklab`, and `oklch` (`shorter`, `longer`, `increasing`, `decreasing` hue interpolation; powerless or transparent hues carry forward).
  - Percentage normalization: omitted defaults to `50%` (both omitted) or `100% - other` (one omitted); if `p1 + p2 < 100%`, `alpha_multiplier = (p1 + p2) / 100%`; weights normalize to `w_i = p_i / (p1 + p2)`.
  - Non-hue channels are interpolated premultiplied by alpha (`a_interp = a1*w1 + a2*w2`), unpremultiplied when `a_interp > 0`, and final alpha is `clamp(a_interp * alpha_multiplier, 0, 1)`.
  - Percentages may be literals or `calc(...)`.
- **`color(srgb|srgb-linear r g b [/ a])`** and standard CSS named colors (including `transparent`).
- **`currentColor`:** rejected explicitly and logged as an unresolved color token (never coerced to black or opaque).

#### Current Baseline Counts (`01d014a` / `01d014afb4`)

Recorded in `crates/wings-tokens/design-manifest.json`. Light and dark match:

| Category | Count | Notes |
| --- | ---: | --- |
| Resolved colors (`COLORS`) | 491 | `0xRRGGBBAA` (35 vary across 8 Portal accents) |
| Unresolved colors | 1 | `--stroke-nous` (`depends on currentColor`, `styles.css:219`) |
| Resolved scalar and dimension tokens | 371 | Spacing, radii, font sizes and weights, line heights, letter spacing, z-index, durations, opacities |
| Non-scalar / dynamic tokens | 75 | Shadows, gradients, font-family stacks, timing functions, responsive `clamp()` / `min()` / `max()` / `vw`, `env()`, percentage mix knobs, bare RGB tuple |

The single unresolved color token (`--stroke-nous`) emits a stderr warning on every run (unless `--quiet`) and is listed under `tokens.unresolved_colors` in `manifest.json`.

### 2. Icons (`icons/generated.rs` + `svg/*.svg`)

Package resolution order:

1. `<desktop>/node_modules/<pkg>` (direct and `.pnpm/<pkg>@<ver>*/node_modules/<pkg>`).
2. `<repo_root>/node_modules/<pkg>` (direct and `.pnpm`).
3. Extra directories supplied via `--node-modules`.
4. Read-only pnpm v11 content-addressed store (`index.db?mode=ro` + `files/<h[0:2]>/<h[2:]>`), keyed by the exact `sha512-...` integrity hash and version from `pnpm-lock.yaml` and `apps/desktop/package.json`.

Supported icon `source` values:

- `pixelarticons`: raw `svg/<icon>.svg` (Portal's primary UI icon set, mapped from Tabler aliases and codicon names in `src/lib/pixel-icons.ts`).
- `pixelarticons-inline`: the 6 custom inline SVGs authored in `src/lib/pixel-icon-registry.ts` (`sidebar-right`, `message-plus`, `bookmark-filled`, `zap-filled`, `star-filled`, `stop-solid`).
- `lucide-react`: `dist/esm/icons/<kebab>.js` rendered with `dist/esm/defaultAttributes.js`.
- `@tabler/icons-react`: `dist/esm/icons/<IconName>.mjs` rendered with `dist/esm/defaultAttributes.mjs` (`outline` or `filled`).
- `@vscode/codicons`: raw `src/icons/<icon>.svg`.
- `@icons-pack/react-simple-icons`: `icons/<SiName>.mjs` rendered with its exact `viewBox` and `<path>`.
- `file`: custom SVG path relative to `--desktop` (containment-checked inside the upstream repo root).

Whitespace normalization collapses only whitespace between tags and outside quoted attribute values, preserving `viewBox`, `width`, `height`, `stroke-width`, `stroke-linecap`, `stroke-linejoin`, and all path data verbatim. React `key` props are stripped when converting JavaScript icon node arrays to SVG.

`icons/generated.rs` emits `pub enum Icon` (sorted by variant name; currently 149 icons) with `ALL`, `name()`, `svg_path()`, `const fn svg_bytes() -> &'static [u8]` (`include_bytes!`), and `from_name(&str) -> Option<Icon>`. `manifest.json` records every icon's variant, kebab name, source, icon identifier, package version, resolution origin, SHA-256, byte length, `viewBox`, and Hermes Desktop usage citation.

Notable navigation-rail and brand icon mappings:

- **Files / Library:** `pixelarticons` `file` (`svg/file.svg`).
- **Updates (available):** `pixelarticons` `download` (`svg/download.svg`); installing and ready states use `UpdatesSync` (`pixelarticons` `refresh`).
- **Hermes wing badge:** `src/assets/catalog-wing-retro.svg` (plus a deterministically generated `hermes-wing-mask.svg` luminance cutout for `Icon::HermesWingMask`).
- **Brand assets (12 files):** `crates/wings-icons/assets/brand/` contains 8 `.svg` and 4 `.png` files, including `nous-girl-white-svg.svg` (`NousGirlDark`) and `nous-girl-black-svg.svg` (`NousGirlLight`).
- **Agents rail icon:** `src/assets/figma-rail-robot.svg` (`Icon::Bot`).

### 3. i18n (`i18n/generated.rs`)

Mirrors `apps/desktop/scripts/i18n-keys.mjs` without writing into `apps/desktop/build/`:

- Bundles `src/i18n/en.ts`, `src/i18n/redesign/en.ts`, and `src/i18n/redesign-copy-keys.ts` with `esbuild` into a temporary directory (resolving `@/` and `@hermes/shared/*`, stubbing unrelated bare UI, icon, and store imports such as React and `nanostores`).
- Deep-merges `enRedesign` on top of `en` (matching `redesignCatalog('en', en)` so Portal wording such as `Chats`, `Agents`, `Routines`, `Library`, and `Machines` applies) and attaches `redesignCopyEnglish()` under the `redesign.*` prefix.
- Preserves template literals, escapes, UTF-8 characters, and `{placeholder}` tokens verbatim.
- Emits sorted `STRINGS`, `STRING_LISTS` (string arrays), `FUNCTIONS` (function-valued entries with parameter lists and simple single-template `{param}` hints when unambiguous), `CLASSIC_OVERRIDES` (base `en.ts` strings replaced by `enRedesign`), `get()`, `get_list()`, `function_signature()`, `is_function_key()`, and `pub mod strings` constants (collisions disambiguated deterministically with `_2`, `_3`, ... and recorded in `manifest.json`).
- Function-valued arrays (such as `composer.portalPlaceholders`) are recorded in `manifest.json` under `i18n.function_lists`.
- At baseline `01d014a`: 8,650 total keys (7,380 strings, 1,266 functions, 3 string lists, 1 function list, 1 constant collision).

### 4. Fonts and Brand Assets

Scans `src/fonts/`, `public/`, and `assets/` for `.woff2`, `.woff`, `.ttf`, and `.otf`, cross-referencing `@font-face` blocks in `src/styles.css` and `src/app/redesign/tokens/type.css` and matching license texts in `public/licenses/fonts/`. Records desktop-relative paths, family, style, weight, format, SHA-256, byte size, and license path in `manifest.json` (6 upstream entries). Brand SVGs and PNGs are recorded under `brand_assets` (12 entries). Pass `--copy-assets` to copy them into the target output layout.

The checked-in `crates/wings-icons/assets/fonts/` directory contains 10 `.ttf` files (`JetBrainsMono-{Regular,Bold,Italic}.ttf`, `Oswald.ttf`, `NotoSansThai.ttf`, and 5 static `WingsSans-{Light,Regular,Medium,SemiBold,Bold}.ttf` weights), 3 `.woff2` copies (`JetBrainsMono-*.woff2`), and 4 `-OFL.txt` licenses. Static `Wings Sans` weights are used for GPUI 0.3 text rendering and carry `WingsSans-OFL.txt` for Open Font License (OFL) 1.1 compliance.

### 5. Agent-Card Texture (`tools/convert_card_texture.py`)

`sidebar-agent-crt.avif` is re-encoded, pixel for pixel, as lossless WebP because GPUI has no AVIF
decoder. This is a separate build-time script: it needs Pillow with AVIF and WebP support, while
`gen_design.py` stays stdlib-only. The source SHA-256 is pinned in the script, so a changed upstream
texture fails loudly instead of being converted silently.

```bash
python3 -B tools/convert_card_texture.py --desktop <hermes>/apps/desktop          # write
python3 -B tools/convert_card_texture.py --desktop <hermes>/apps/desktop --check  # compare pixels
```

Output: `crates/wings-icons/assets/texture/sidebar-agent-crt.webp`, exposed as
`wings_icons::AGENT_CARD_TEXTURE_WEBP`.

### 6. Background Artwork (`tools/convert_artwork.py`)

GPUI has no AVIF decoder, so main's ten background plates and the sidebar card's lattice are stored
as WebP at the same pixel size under `crates/wings-icons/assets/artwork/`. The blend with the theme
happens at runtime (`wings-ui/src/artwork.rs`), once per plate and theme, on a background thread.

```bash
python3 -B tools/convert_artwork.py --desktop <hermes>/apps/desktop          # write
python3 -B tools/convert_artwork.py --desktop <hermes>/apps/desktop --check  # compare pixels
```

## Bumping the Pinned Hermes Desktop Commit

1. Check out the target commit in your upstream `hermes-agent` clone (or pass `--desktop /path/to/checkout/apps/desktop`).
2. Ensure either `pnpm install --frozen-lockfile` has been run in that checkout, pass `--node-modules /path/to/apps/desktop/node_modules`, or point `--pnpm-store` at a pnpm v11 store holding the versions pinned in `apps/desktop/package.json`.
3. Regenerate:
   ```bash
   python3 tools/gen_design.py --write --ref <commit>
   ```
   Add `--copy-assets` if bundled fonts or brand assets need updating under `crates/wings-icons/assets/`.
4. Inspect stderr for newly unresolved color tokens and review the diff in `crates/wings-tokens/design-manifest.json`.
5. Update `BASELINE_REV` in `crates/wings-protocol/src/lib.rs` if moving the protocol baseline, and update the counts in this document if they changed.
6. Verify determinism, unit tests, and compilation:
   ```bash
   python3 tools/gen_design.py --check --write --ref <commit>
   python3 -m unittest -v tools/gen_design_test.py
   cargo check --workspace
   ```
