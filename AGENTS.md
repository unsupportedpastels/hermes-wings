# AGENTS.md — Wings (`hermes-wings`)

**Asked to install the app, not to work on its code?** Follow [Installing with an agent](README.md#installing-with-an-agent) and ignore the rest of this file.

Wings is a native Rust desktop client for Hermes Agent built on GPUI (the `gpui` UI framework). It renders five core chat and workspace surfaces natively in GPUI and hosts secondary pages inside a single lazy operating-system (OS) webview serving the Hermes Desktop Portal React bundle (`dist-webapp`).

- **Pinned Hermes Desktop baseline:** `584faae` (`crates/wings-protocol/src/lib.rs`, `crates/wings-tokens/design-manifest.json`).
- **Read-only upstream reference:** Do not modify an upstream Hermes Agent checkout from this repository without its maintainers' agreement.
- **Local overrides:** Machine-specific workflow instructions may live in a git-ignored `AGENTS.local.md` at the repository root.

## Publishing updates

A push to public `main` offers that source to people running Hermes Wings. A click runs the installer from the offered commit on their computer. Keep history fast-forward, check the lockfile, page pin, installer and startup check on each supported system, and keep commit subjects suitable for the update window. Never push an experimental build to `main` for testing.

## Architecture

### Native GPUI Core Surfaces (5)

1. `wings-shell` — window chrome, navigation rail, tabs, status bar, resize sashes, command palette, toasts
2. `wings-sidebar` — agents, project folders, group chats, pinned shelf, nested branch threads, search, live statuses
3. `wings-transcript` — virtualized rows, Markdown, tables, math, tool rows, clarify and approval cards, pull request and issue hover cards, inline previews, lightbox, find-in-page
4. `wings-composer` — text editor, attachments, slash and `@` completion, deferred pickers, status stack, voice controls, spellcheck hooks
5. `wings-overview` — compact right panel, capability-gated screen preview, routines, chat-scoped items

### Lazy System Webview Secondary Surfaces (`wings-webview`)

Secondary surfaces load lazily in one shared OS webview per window and evict when idle (default 180 seconds, deferred while dirty). Zero webviews exist at startup or while idle.

- Backends: `WKWebView` on macOS, Microsoft Edge `WebView2` on Windows, `WebKitGTK` 4.1 via `dlopen` on Linux with X11 or XWayland, and a stub backend on other targets. On Wayland, Wings automatically uses XWayland when it can connect and WebKitGTK is available. `WINGS_NATIVE_WAYLAND=1` selects native Wayland without embedded pages. See [Linux](README.md#linux). Tests use `RecordingWebView`.
- Secondary routes (11, `SecondarySurface::ALL` in `crates/wings-webview/src/host.rs`): `settings`, `marketplace`, `account-billing`, `onboarding`, `inbox`, `routines`, `library`, `connectors-mcp`, `plugins`, `kanban`, `local-models`.

### Supporting and Composition Crates

- `wings-protocol` — pure Rust with **zero `gpui` dependency**; gateway WebSocket (WS) and REST transport, HTTP and WS proxy tunnels, wire types, authentication, credential store, voice and text-to-speech (TTS) helpers, and deterministic reducer state.
- `wings-tokens` — generated Portal theme tokens, layout constants, and built-in `noir` and `mono` skin palettes.
- `wings-icons` — generated Hermes Desktop Scalable Vector Graphics (SVG) icon catalog, brand assets, and bundled fonts.
- `wings-i18n` — generated Hermes Desktop English copy strings (internationalization, i18n).
- `wings-ui` — shared Portal primitives (buttons, rows, toggles, z-order ladder, deferred popovers, hover cards, window drag helpers).
- `wings-platform` — OS keychain, single-instance lock, audio input and output, completion sound, spellcheck, recoverable OS trash, keep-awake, file identity, external terminal, URL-scheme registration, local device services, logging, and local time.
- `wings-app` — thin `hermes-wings` binary composing the workspace.

### Dependency Direction

- UI leaf crates (`wings-shell`, `wings-sidebar`, `wings-transcript`, `wings-composer`, `wings-overview`) may depend only on `wings-protocol`, `wings-tokens`, `wings-icons`, `wings-i18n`, `wings-ui`, `wings-webview`, `wings-platform`, and `gpui`.
- UI leaf crates must **never** depend on each other laterally.
- `wings-protocol` must **never** depend on `gpui` or `gpui_*`.
- No crate may depend on `wings-app`; only `wings-app` wires the UI leaf crates together.
- On macOS, `wings-app` must keep `gpui_platform`'s `font-kit` feature enabled so macOS selects a real text system rather than a no-op stub.

## Verification Gates

1. **Gate 1 — Codegen and static checks:** `tools/gen_design.py --check` confirms generated tokens, icons, and i18n match the pinned Hermes Desktop baseline. `tools/check_gates.py --root .` checks static rules R1–R11.
2. **Gate 2 — Upstream TSX import-graph audit:** `tools/audit_desktop_graph.mjs` walks the pinned Hermes Desktop baseline and writes `hotpath-graph.json` and `hotpath-summary.md` on demand (neither generated file is committed).
3. **Gate 3 — Synthetic fixture and gateway end-to-end (E2E) tests:** Deterministic replay against `fixtures/golden-state.json` and `tools/mock_gateway.mjs` (`tools/e2e_live_test.mjs` and Rust integration tests), plus real gateway verification when testing live changes.
4. **Gate 4 — Stateful visual capture and diff:** Compare rendered states from `fixtures/states.json` against Hermes Desktop captures using `tools/run-render-states.sh`, `tools/mac-capture-wings.sh`, `tools/capture_reference.mjs`, `tools/panel_diff.py`, and `tools/diff_gallery.py`.

## Static Gate Rules (`tools/check_gates.py`)

Rules R1, R3, R4, and R11 skip test code (`tests/`, `tests.rs`, `#[cfg(test)]`, `#[test]`). Rules R2, R5, R6, R7, R8, R9, and R10 apply everywhere.

- **R1 (`deferred-overlay`):** Floating `.absolute()` overlays in UI crates must use `deferred(...)` or `deferred_layer(...)`, or carry `// wings:allow-absolute: <reason>` (capped at 10 repo-wide).
- **R2 (`single-transport`):** Only `wings-protocol` may open outbound network sockets or HTTP connections (`reqwest`, `tokio-tungstenite`, `TcpStream`, `UdpSocket`, `hyper`). `wings-webview` may use `TcpStream` or `hyper` only with `// wings:loopback-only`. `wings-app` delegates via `transport::start` and has an explicit test-only `::std::net::TcpStream` carve-out with `// wings:loopback-only`. `wings-platform::single_instance` uses Unix domain sockets (`UnixListener` / `UnixStream`) for local inter-process communication (IPC), not network sockets.
- **R3 (`no-hardcoded-colors`):** No raw hex or `rgb(0x...)` / `rgba(0x...)` literals in UI crates. Use `wings-tokens` or annotate with `// wings:allow-color: <reason>`.
- **R4 (`no-hardcoded-svg`):** No inline `<svg` or `.svg` `include_bytes!` / `include_str!` in UI crates. Use `wings-icons`.
- **R5 (`no-lint-suppressions`):** No `#[allow]`, `#[expect]`, or `#[cfg_attr(..., allow/expect(...))]` in hand-written Rust files. The workspace sets `warnings = "deny"`, and crate manifests must use `[lints] workspace = true` (except the two foreign-function-interface, or FFI, crates listed under R6). The three generated files `crates/wings-{tokens,icons,i18n}/src/generated.rs` emitted by `tools/gen_design.py` are exempt.
- **R6 (`unsafe-boundary`):** The workspace sets `unsafe_code = "forbid"`. Only `wings-webview` and `wings-platform` may override `[lints.rust]` with `unsafe_code = "allow"` (keeping `warnings = "deny"`). Every `unsafe` keyword requires a contiguous preceding `// SAFETY:` comment.
- **R7 (`file-size-cap`):** Warn above 800 lines; error above 1,200 lines. Generated files are exempt.
- **R8 (`privacy-and-hygiene`):** Scans `crates/`, `tools/`, `docs/`, and `state/` (if present) for hardcoded user home `.hermes` paths, noreply emails, non-loopback / non-RFC-5737 IPv4 literals, and secret tokens (API keys, private keys).
- **R9 (`crate-graph`):** Enforces the dependency direction rules above.
- **R10 (`no-other-codebases`):** Disallows citations to unrelated external projects (permitting the shipped `@vscode/codicons` and `JetBrains Mono` / `JetBrainsMono` names).
- **R11 (`gpui-measure-text-style`):** Do not call `.text_style()` inside a `request_measured_layout` closure; capture `window.text_style()` before the call.
- **R13 (`scaled-sizes`):** In native views no `gpui::px`, fixed `FONT_BODY`/`FONT_DISPLAY`, or `f32::from` passed as a function; see "Sizes and fonts" below.

## Hard Rules

- **Privacy:** Never commit secrets, credentials, private keys, personal emails, private hostnames, or user-specific home paths. Data that reveals personal or private details must exist only in git-ignored paths (such as `AGENTS.local.md`, `.privacy-denylist.local`, `.env*`, or `fixtures/captures/`).
- **Synthetic data only:** Fixtures, captures, tests, and logs must use anonymized synthetic data only (for example RFC 2606 `.example.test` domains).
- **Codegen first:** Do not hand-copy Portal colors, SVGs, or English UI strings into UI crates. Regenerate them via `tools/gen_design.py` (see [docs/architecture/codegen-spec.md](docs/architecture/codegen-spec.md)).
- **Sizes and fonts follow the settings (R13).** In native views a plain `f32` is a design size at 100% and a `Pixels` is what the window draws. Cross between them only through `wings_ui::scale`:
  - `px(n)` replaces `gpui::px(n)`; `design(pixels)` replaces `f32::from(pixels)` for anything measured (bounds, viewport, pointer).
  - `chat_px(n)` is for text sizes and line heights inside a conversation or the composer. Tooltips, timestamps, reactions, link chips and buttons keep `px`, as on Hermes Desktop.
  - `device_scale(window)` replaces `window.scale_factor()` when snapping an `f32` to the pixel grid.
  - Fonts come from `wings_ui::faces`: `body()`, `display()`, and `signal()` for mono labels read as words (keycaps, chips, timers). Code, paths and ids keep `FONT_MONO`.
  - A height cached across frames must key on `scale::cache_key()`.
  - `tools/convert_px.py` converts merged code and prints what needs a person; it can run after every merge.
- **GPUI pin:** Keep `gpui = "=0.3.0"` and `gpui_platform = "=0.3.0"` pinned, without vendoring.
- **No external codebase citations:** Refer strictly to Wings, Hermes Desktop, GPUI, and standard OS application programming interfaces (APIs) in code, comments, commits, and documentation.
- **Config isolation:** Keep Wings state, logs, and single-instance locks under its own `hermes-wings` config directory so it does not collide with Hermes Desktop.
- **Test isolation:** Never touch real `~/.hermes` data, real OS keychains, real OS webviews, or real microphones in tests. Call `wings_app::install_test_guards()` at the start of downstream binary and integration tests (a dependency crate's `cfg(test)` flag is inactive when compiled as a dependency), and run commands with isolated disposable `HOME`, `HERMES_HOME`, `XDG_*` / `APPDATA`, and `TMPDIR` directories. On macOS, keep `TMPDIR` short because Unix domain socket `sun_path` is limited to 104 bytes.
- **macOS signing:** Never use `codesign --deep`. Deep signing overwrites pre-signed helper signatures inside `Hermes Wings.app` (such as bundled Node.js helper binaries). Sign only the outer bundle and verify with `codesign --verify --strict`.
- **Process cleanup:** Stop background test processes by exact process ID (PID). Never run `pkill` or `killall`.
- **Memory-bounded builds (optional):** If a host has tight RAM, wrap `cargo` in `systemd-run --user --scope -p MemoryMax=12G -- cargo ...` or pass `CARGO_BUILD_JOBS=4`.
- **Verify before claiming:** Back reported test results and behavior changes with real commands and outputs.

## Common Checks

```bash
# Static rules R1-R11 (no Cargo build)
PYTHONDONTWRITEBYTECODE=1 python3 -B tools/check_gates.py --root .

# Python tool unit tests
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tools -p 'test_*.py'
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tools -p '*_test.py'

# Combined static + Cargo verification (add --skip-cargo or --online as needed)
./tools/verify.sh

# Rust formatting, lints, docs, and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --no-deps --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --exclude wings-app --locked --no-fail-fast
cargo test -p wings-app --locked --no-fail-fast -- --test-threads=1  # shared process-wide state
```
