# Hermes Wings (`hermes-wings`)

Wings is a native Rust desktop client for Hermes Agent built on GPUI (`=0.3.0`, unpatched, not vendored). It renders the five core chat and workspace surfaces natively in GPUI and loads 11 secondary Hermes Desktop Portal pages inside a single lazy, idle-evictable operating-system (OS) webview. Zero webviews are created at startup or while idle.

Design tokens, icons, copy strings, and protocol metadata are pinned to Hermes Desktop baseline `584faae` (`crates/wings-protocol/src/lib.rs`, `crates/wings-tokens/design-manifest.json`).

## Install

### Mac

**For Macs with Apple silicon and macOS 27.** This downloads and builds everything, then puts `Hermes Wings.app` in your Applications folder:

```bash
git clone https://github.com/unsupportedpastels/hermes-wings.git
cd hermes-wings
./tools/install.sh
```

You need Xcode with Apple's Metal toolchain, Rust `1.100.1` and 8 GB of free disk space. On a new Mac, install Xcode from the App Store first, because `git` does not work without Apple's developer tools. The script checks for everything else. If something is missing, it prints the command that gets it and stops without changing anything.

It downloads about 500 MB. It took under 3 minutes on a MacBook Pro with an 18-core M5 Pro; most Macs need longer. Intel Macs and older macOS versions are not supported.

Then open **Hermes Wings**. It asks for the address of your Hermes and signs you in. You need a running [Hermes Agent](https://github.com/NousResearch/hermes-agent), on this Mac or another machine. Use Hermes `v2026.9.21` or newer: with older versions, some changes made for one agent, including erasing its memory, reach the default agent instead.

- **Update:** quit Hermes Wings, then run `git pull && ./tools/install.sh` in the same folder. Your settings stay. If the new app fails its startup check, the old one stays in place.
- **Uninstall:** delete `Hermes Wings.app`. To remove its settings too, delete `~/Library/Application Support/hermes-wings` and the `hermes-wings` entries in Keychain Access.

### Windows 11

**For Windows 11 on x64.** In PowerShell:

```powershell
git clone https://github.com/unsupportedpastels/hermes-wings.git
cd hermes-wings
powershell -ExecutionPolicy Bypass -File tools\install.ps1
```

You need Git, Microsoft's C++ build tools, Rust `1.100.1` and 6 GB of free disk space. If `git` is missing, run `winget install --id Git.Git -e --source winget` first and open a new PowerShell window. The script checks for everything else. If something is missing, it prints the command that gets it and stops without changing anything.

It downloads about 530 MB and took about 7 minutes on an 8-core computer. The script itself needs no administrator rights. Then open **Hermes Wings** from the Start menu and connect it to your Hermes, as on the Mac.

- **Update:** quit Hermes Wings, then run `git pull` and the last command again. Your settings stay.
- **Uninstall:** delete `%LOCALAPPDATA%\Programs\Hermes Wings` and the Start menu entry. To remove its settings too, delete `%APPDATA%\hermes-wings` and the `hermes-wings` entries in Credential Manager.

Windows support is more recent than the Mac version and has had less testing.

### Linux

**Tested on Ubuntu 24.04 on x86-64.** In a terminal:

```bash
git clone https://github.com/unsupportedpastels/hermes-wings.git
cd hermes-wings
./tools/install-linux.sh
```

You need Git, Rust `1.100.1`, a working Vulkan driver and 8 GiB of free disk space. Run the installer as your normal user, without `sudo`. To check first, run `./tools/install-linux.sh --dry-run`. If packages are missing, it prints one command to install them. Run that command, then run the installer again.

The installer builds Wings and its pages and adds **Hermes Wings** to your applications menu. Open it and connect to your Hermes as on the Mac. If Hermes Desktop already opens `hermes://` links, the installer leaves that setting alone.

Settings, Inbox, Library and other pages need WebKitGTK 4.1 with permission to start its sandbox. They work on X11. On Wayland, Wings automatically uses XWayland if it can open an X11 window and load WebKitGTK. On Sway, text looked softer at 150% scaling and pixelated at 200%. Set `WINGS_NATIVE_WAYLAND=1` before starting Wings for sharp text on native Wayland, but without those pages.

- **Update:** quit Hermes Wings, then run `git pull && ./tools/install-linux.sh` in the same folder. Use `--keep-build` to keep the build files for the next update.
- **Uninstall:** delete `hermes-wings-app` and `applications/ai.nousresearch.hermes.wings.desktop` from your data folder (`$XDG_DATA_HOME`, normally `.local/share` in your home folder).

Spelling suggestions need Enchant 2, Hunspell or Aspell with a dictionary. We checked the package names on Fedora and Arch, not a full install. We haven't tested GNOME, KDE, a physical graphics card, input methods or a microphone.

### Updating from inside the app

Open the command palette and choose **Update Hermes Wings**, or click the client version in the status bar. Wings checks the public `main` branch after launch and once a day. Choose **Check again** for a fresh check. This is separate from **Update Hermes**, which concerns your agent.

Review the changes, then choose **Update Hermes Wings**. This downloads and runs the new source installer on your computer, so it needs the same tools and disk space as the first install. You can keep chatting, open the build log, or cancel. After an interruption, start the update again to reuse the build files. Choose **Restart to update** when ready. Close other copies of Wings, save edits, finish terminal work and send or remove attachments before restarting. On a Mac, a locally signed build may need permission again.

Wings matches the source tree of local builds against public history. For an unmatched private build, you can choose **Install public version** and confirm replacing it. That version may be older. Updates to a known public build must descend from the installed commit. The manual commands for each system above still work. To clear cached builds, quit Wings and delete `hermes-wings-update` under `.cache` on Linux, `Library/Caches` on Mac, or `%LOCALAPPDATA%` on Windows. Do not clear it during an update.

For agents: use **Update Hermes Wings** only at the user's request. Show any missing requirements, ask before installing tools, and get confirmation before restarting. If updating manually, use the original checkout and the matching installer above, not the updater's cache.

### Installing with an agent

Tell your agent: *"Install https://github.com/unsupportedpastels/hermes-wings on this computer."*

Agents, follow these steps:

1. Check the system. If it is not one of these, explain what has been tested and stop.
   - **Mac:** Apple silicon with macOS 27 or newer (`uname -sm` prints `Darwin arm64`, `sw_vers -productVersion` starts with `27` or higher).
   - **Windows 11 on x64:** use `powershell -ExecutionPolicy Bypass -File tools\install.ps1` wherever the steps say `./tools/install.sh`, and `-DryRun` instead of `--dry-run`. Skip `xcode-select`; if `git` is missing, show the user the `winget` command above.
   - **Ubuntu 24.04 on x86-64** (check `/etc/os-release` and `uname -m`): use `./tools/install-linux.sh` wherever the steps say `./tools/install.sh`. If `git` is missing, ask before installing it with `sudo apt install git`. On Wayland, leave the [display mode](#linux) on automatic unless the user asks for native Wayland.
2. **On a Mac only,** run `xcode-select -p`. If it fails, `git` does not work yet: ask the user to install Xcode from the App Store and open it once, then continue.
3. Clone the repository into a normal folder, not inside `~/.hermes`.
4. Run `./tools/install.sh --dry-run`. It changes nothing. If it lists missing items, show the user the commands. Ask before running them; Xcode and every `sudo` command need the user.
5. Run `./tools/install.sh`. It asks no questions and can take many minutes, so allow at least 60 minutes before timing out. Do not use `sudo`.
6. It worked if the exit code is `0` and the output has a line starting with `install: DONE:`, followed by the path of the app. The script has then already run the app's own startup check.
7. Tell the user where the app is and ask them to open it. They enter the address of their Hermes and sign in **inside the app**.

Do not:

- ask for a password, token or sign-in code in the chat, or put one on the command line
- quit Hermes Wings for the user; if the script says it is running, ask them to quit it
- build with `cargo build` alone; that leaves out Settings, Inbox, Library and other pages
- change `~/.hermes` or an existing Hermes installation

If a step fails, the script prints the reason. For a build failure, look for the log path in the output. Running the same command again continues where it can. Use `./tools/install.sh --help` on Mac or `./tools/install-linux.sh --help` on Linux for options such as `--dest <folder>` (on Windows `-Help` and `-Dest <folder>`).

## Status

Wings is early software (`0.1.0`).

- **Continuous integration (CI):** `.github/workflows/ci.yml` runs formatting, Clippy, rustdoc, workspace tests, release builds, and headless `--check-startup` smoke checks on macOS (`macos-15`), Windows (`windows-latest`), and Linux (`ubuntu-24.04`), plus static gates, Python and Node tooling checks, `cargo-deny`, and `cargo-audit` on `ubuntu-latest`. The macOS jobs run for pull requests and manual runs; see [Checks on macOS](#checks-on-macos) for commits on `main`.
- **Webview backends:**
  - **macOS:** `WKWebView` attached via `gpui::NativeView`.
  - **Windows:** Microsoft Edge `WebView2` hosted in a child `HWND` (loader linked statically on Microsoft Visual C++, MSVC).
  - **Linux:** `WebKitGTK` 4.1 loaded at runtime on X11 or XWayland. Native Wayland runs without embedded pages.
  - **Other targets:** Stub backend (returns unsupported).
- **Open items:** Live hardware and runtime verification is still incomplete for some features, including physical microphone capture on Linux and notification buttons. See [docs/audit/known-gaps-spec.md](docs/audit/known-gaps-spec.md) for the full list.

## Features

- **Native chat workspace:** Window chrome, collapsible navigation rail, tabs, status bar, drag-to-resize pane sashes, command palette, notifications, and toasts.
- **Sidebar:** Agents (profiles), project folders, group chats, pinned shelf, nested branch threads, search, filters, and live session status indicators.
- **Transcript:** Virtualized message rows, Markdown, resizable tables, LaTeX math, tool rows, clarify and approval cards, inline previews and embeds, GitHub pull request (PR) and Linear issue hover cards, image lightbox, find-in-page, selection and copy, and quote-reply.
- **Composer:** Text editor, file attachments, slash and `@` completion, prompt history and suggestions, model and reasoning-effort pickers, status stack, spellcheck, voice dictation, and wake-word audio streaming.
- **Overview panel:** Capability-gated screen preview, agent routines, and chat-scoped items (files and links).
- **Secondary Portal pages (11, lazy webview):** `settings`, `marketplace`, `account-billing`, `onboarding`, `inbox`, `routines`, `library`, `connectors-mcp`, `plugins`, `kanban`, and `local-models`.
- **Themes and fonts:** `dark` and `light` modes, three built-in skins (`portal`, `noir`, `mono`), Portal accents, and bundled Open Font License (OFL) fonts (`Wings Sans`, `JetBrains Mono`, `Oswald`, `Noto Sans Thai`).
- **OS integration:** Keychain credential storage (macOS `/usr/bin/security`, Linux `secret-tool`, Windows Credential Manager), single-instance locking, native notifications, completion sound, audio input and output, keep-awake, recoverable OS trash, deep links (`hermes://`, plus `hermes-dev://` in debug builds), and an opt-in JSON Lines performance log (`WINGS_PERF_LOG`). Wings keeps its state under its own `hermes-wings` config directory so it does not collide with Hermes Desktop.

## Build and Run

This part is for development. To use the app, see [Install](#install).

### Prerequisites

- Rust toolchain (`1.100.1` in `.github/workflows/ci.yml`; Rust edition 2024, Cargo resolver 3).
- Python 3 (standard library only) for static gates and code generation checks.
- Node.js 22 or newer for mock-gateway end-to-end (E2E) scripts.
- **Portal web bundle (optional for native chat, required for secondary pages):** The compiled `dist-webapp` bundle comes from Hermes Agent (`apps/desktop`) and is not committed in this repository. Supply it with `--webapp-dir <path>` or place it in `<exe_dir>/../Resources/dist-webapp` (macOS bundle) or `<exe_dir>/dist-webapp` (Linux, Windows or portable layout).

### macOS

```bash
cargo build --release -p wings-app --locked
```

On macOS, `crates/wings-app/Cargo.toml` enables `gpui_platform`'s `font-kit` feature for native text rendering.

To run sandboxed tests or build a `Hermes Wings.app` bundle, use `tools/mac-build-wings.sh`. It uses toolchains from `PATH` and takes explicit options for inputs outside this repository (such as `dist-webapp` and signed helper artifacts). It works from a fresh clone with Rust, Xcode and Apple's Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`) installed, and signs the app ad hoc, so no certificate is needed:

```bash
tools/mac-build-wings.sh --check-only --locked   # compile everything, tests included
tools/mac-build-wings.sh --test --locked         # run every test program, then list all failures
tools/mac-build-wings.sh --release --locked      # build target/mac-build/out/Hermes Wings.app
```

Without Node.js, `--test` uses the bundled helper from `--helper-bin` or `--template-dir`, or names the tests it skips. Run `tools/mac-build-wings.sh --help` for details.

### Checks on macOS

`tools/ci-macos.sh` holds every macOS check, one step per call (`tools/ci-macos.sh --help` lists them), and the CI workflow calls the same script. GitHub's own macOS runners check pull requests and manually started runs. For commits on `main`, the same steps run on a maintainer's machine after the push, and the result appears on the commit as the status **macOS (maintainer machine)**. GitHub cannot start anything on that machine, and it never runs code from an open pull request.

### Linux (Ubuntu 24.04)

Install the build and runtime libraries:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential libfreetype-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libwayland-dev \
  libwebkit2gtk-4.1-0 libgtk-3-0t64 libvulkan1 xwayland bubblewrap xdg-dbus-proxy \
  pkg-config cmake libssl-dev libfontconfig-dev libasound2-dev
```

The Linux build enables both X11 and Wayland. To build just the native app without the page bundle:

```bash
cargo build --release -p wings-app --locked
```

If memory is tight, wrap Cargo in `systemd-run --user --scope -p MemoryMax=12G -- cargo build --release -p wings-app --locked` or set `CARGO_BUILD_JOBS=4`.

### Windows

Install the Rust MSVC toolchain and the Microsoft Edge `WebView2` Runtime, then build:

```powershell
cargo build --release -p wings-app --locked
```

To stage a portable folder and `.zip` archive with SHA-256 checksums and run an isolated startup smoke check:

```powershell
powershell -ExecutionPolicy Bypass -File tools\win-build-wings.ps1 -Zip -Smoke
```

Pass `-WebAppDir <path>` to include `dist-webapp`, `-Offline` for offline builds, or `-RegisterUrlScheme` to register `hermes://`. See `tools/win-uninstall-wings.ps1` for cleanup.

### Running

```bash
# Normal launch
./target/release/hermes-wings

# Launch with a Portal bundle and explicit gateway URL
./target/release/hermes-wings \
  --webapp-dir /path/to/dist-webapp \
  --gateway http://127.0.0.1:18789 \
  --token-env HERMES_TOKEN

# Launch against the bundled synthetic fixture (no gateway required)
./target/release/hermes-wings --fixture fixtures/golden-state.json --state transcript-rich-dark
```

## First Launch

With no saved connection, Wings shows **Set up Hermes Wings**. From there you can choose **Connect to existing Hermes** or use or install Hermes on this computer. To connect, enter the address of the machine and press the one button. Wings finds out whether it needs a session token or a browser sign-in, checks the connection, saves it and opens the workspace. An address such as `ssh://user@host` connects over SSH with your own `ssh` keys and configuration. With a saved connection, Wings opens straight into the workspace.

When `--webapp-dir` or `--fonts-dir` is omitted, Wings checks `<exe_dir>/../Resources/{dist-webapp,fonts}` first and `<exe_dir>/{dist-webapp,fonts}` second. A program that is still in this repository's `target/` directory then uses `webapp/dist-webapp` (if present) and the fonts in `crates/wings-icons/assets/fonts`. Auto-discovery requires non-symlink directories containing `index.html` (for `dist-webapp`) or at least one `WingsSans-*.ttf` file (for `fonts`).

## Command-Line Interface (CLI) Reference

```text
hermes-wings [OPTIONS] [hermes://...]
```

Inline `--flag=value` syntax is supported for value-taking options. Flags below are verified against `crates/wings-app/src/lib.rs` and `crates/wings-app/src/main.rs`.

| Flag | Description |
| --- | --- |
| `--gateway <url>` | Gateway HTTP(S) or WebSocket (WS/WSS) endpoint URL |
| `--token-env <var>` | Environment variable holding a gateway bearer token |
| `--webapp-dir <path>` | Path to bundled Portal `dist-webapp` directory |
| `--fonts-dir <path>` | Directory containing `.ttf` / `.otf` Portal fonts |
| `--theme <dark\|light>` | Initial Portal color scheme (default: `dark`) |
| `--skin <name>` | Initial Portal skin: `portal`, `noir`, or `mono` (default: `portal`) |
| `--fixture [path]` | Enable fixture mode, optionally loading a golden-state JSON file |
| `--state <id>` | Apply one of the 32 visual state presets |
| `--list-states` | Print all 32 supported state preset IDs and exit `0` |
| `--size <WxH>` | Override initial window size (from `320x240` to `16384x16384`, e.g. `1440x900`) |
| `--exit-after-ms <N>` | Exit cleanly with status `0` after `N` milliseconds |
| `--no-single-instance` | Disable per-config single-instance locking |
| `--check-startup` | Verify startup invariants headlessly and exit `0` |
| `-V`, `--version` | Print version information and exit |
| `-h`, `--help` | Print usage text and exit |
| `--register-protocol` | Register `hermes://` handler for this executable (Windows; standalone only) |
| `--force` | With `--register-protocol`, replace another handler (Windows) |
| `--unregister-protocol` | Remove `hermes://` handler if owned by this executable (Windows; standalone only) |
| `hermes://...` | Positional deep-link URL (`hermes-dev://...` is also accepted in debug builds) |
| `-psn_*` | Silently ignored (macOS LaunchServices process serial number) |

## Architecture (13 Crates)

| Crate | Layer | Role |
| --- | --- | --- |
| `crates/wings-protocol` | Core | Pure Rust gateway WS and HTTP REST transport, HTTP/WS proxy tunnels, wire types, auth, credentials, voice and text-to-speech (TTS), and deterministic reducer state (no `gpui` dependency) |
| `crates/wings-tokens` | Generated | Portal theme tokens, layout constants, and built-in `noir` and `mono` skin palettes |
| `crates/wings-icons` | Generated | Hermes Desktop Scalable Vector Graphics (SVG) icon catalog (149 icons), brand assets (12 files), and bundled fonts (10 `.ttf`, 3 `.woff2`, 4 `-OFL.txt` licenses) |
| `crates/wings-i18n` | Generated | Hermes Desktop English copy strings (internationalization, i18n) |
| `crates/wings-ui` | Shared UI | Token-driven Portal primitives, skins, z-order ladder, deferred popovers, hover cards, and window drag helpers |
| `crates/wings-shell` | Native surface | Window chrome, navigation rail, tabs, status bar, pane resize sashes, command palette, and toasts |
| `crates/wings-sidebar` | Native surface | Agents, project folders, group chats, pinned shelf, nested branch threads, search, and live statuses |
| `crates/wings-transcript` | Native surface | Virtualized rows, Markdown, resizable tables, LaTeX math, tool rows, clarify and approval cards, inline previews, hover cards, lightbox, and find-in-page |
| `crates/wings-composer` | Native surface | Text editor, attachments, completions, deferred pickers, status stack, spellcheck hooks, and voice controls |
| `crates/wings-overview` | Native surface | Compact right panel, capability-gated screen preview, agent routines, and chat-scoped items |
| `crates/wings-webview` | Hybrid host | Lazy single-slot OS webview host, loopback embed server, `/__wings_ws` proxy, `window.hermesDesktop` bridge, preview hosts, and idle eviction (default `180s`) |
| `crates/wings-platform` | Platform | OS keychain, single instance, completion sound, audio input and output, spellcheck, file identity, recoverable OS trash, keep-awake, external terminal, URL-scheme registration, local services, logging, and local time |
| `crates/wings-app` | Binary | Composition root wiring native surfaces, live gateway pump, fixture loader, 32 visual presets, and secondary webview host |

**Dependency direction:** The five native user-interface (UI) surface crates never depend on each other laterally, `wings-protocol` never depends on `gpui*`, and no crate depends on `wings-app`.

Architecture documents live under `docs/architecture/`:

- [Codegen specification](docs/architecture/codegen-spec.md)
- [Golden fixture specification](docs/architecture/golden-fixture-spec.md)
- [Visual harness specification](docs/architecture/visual-harness-spec.md)
- [Webview embed specification](docs/architecture/webview-embed-spec.md)

## Tests and Gates

```bash
# Static rules R1-R11 (dependency direction, file caps, lint bans, unsafe boundary, privacy)
PYTHONDONTWRITEBYTECODE=1 python3 -B tools/check_gates.py --root .

# Python tool unit tests
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tools -p 'test_*.py'
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tools -p '*_test.py'

# Combined static, codegen, and Cargo checks (pass --skip-cargo or --online as needed)
./tools/verify.sh

# Rust formatting, Clippy, docs, and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --no-deps --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --exclude wings-app --locked --no-fail-fast
# One at a time: these tests share process-wide state (the local gateway, caches, settings writer), and
# GPUI's test scheduler fails a test when work of another one reaches it.
cargo test -p wings-app --locked --no-fail-fast -- --test-threads=1

# Dependency license and advisory checks (configured in deny.toml)
cargo deny --locked check
cargo audit

# Mock-gateway protocol E2E (Node.js >= 22, zero npm dependencies)
node tools/e2e_live_test.mjs [--webapp /path/to/dist-webapp]

# Headless embed-bridge check (requires Playwright and Chromium)
node tools/test_embed_bridge.mjs [--webapp /path/to/dist-webapp]

# Parity and GPUI footgun scan (optional upstream checkout)
PYTHONDONTWRITEBYTECODE=1 python3 -B tools/parity_scan.py [--upstream-root /path/to/hermes-agent]

# Regenerate the upstream TSX import-graph audit (writes hotpath-graph.json and hotpath-summary.md)
node tools/audit_desktop_graph.mjs --upstream /path/to/hermes-agent --out docs/audit
```

For headless visual rendering and diffing across the 32 presets, see [docs/architecture/visual-harness-spec.md](docs/architecture/visual-harness-spec.md).

## Security Model

- **Single outbound transport:** Only `wings-protocol` opens outbound network sockets or HTTP connections.
- **No `unsafe` outside foreign-function-interface (FFI) crates:** The workspace sets `unsafe_code = "forbid"`. Only `wings-webview` and `wings-platform` allow `unsafe` (with mandatory `// SAFETY:` comments).
- **Isolated loopback embed server:** `PortalLoopbackServer` binds lazily to an ephemeral `127.0.0.1:0` port to serve `dist-webapp` and stops when the webview evicts on idle. It validates `Host`, `Origin`, and `Sec-Fetch-Site`, sends no Cross-Origin Resource Sharing (CORS) headers, confines file reads inside `dist-webapp` without following symlinks, and sets `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `X-Frame-Options: DENY`, and a strict Content Security Policy (CSP) that hashes the inline pre-paint script and restricts `connect-src` to `'self'`, `ws://127.0.0.1:<port>`, `data:`, `blob:`, `https://nousresearch.github.io`, and `https://hermes-agent.nousresearch.com`.
- **No long-lived tokens in the webview:** Loopback `/api/*` requests return `404 {"error":"not_found"}` (case-insensitive) and main-frame navigations to loopback `/api/*` are blocked. HTTP API calls go through the `window.hermesDesktop` bridge (`guest.api`) into `wings-protocol`, which attaches credentials upstream.
- **Single-use WebSocket tickets:** WebSocket proxy upgrades (`/__wings_ws/<socket>`) use single-use, scoped 256-bit random tickets (default `30s` time to live, max 256 active) stored only as SHA-256 digests and passed via `Sec-WebSocket-Protocol` (stripped on accept). Display streams use `?display_ticket=`.
- **Non-inspectable by default:** Embedded webviews default to non-inspectable (`INSPECTABLE_BY_DEFAULT = false`).
- **Test and startup guards:** `wings_app::install_test_guards()` blocks real OS keychains, real OS webviews, and real microphones in automated tests and `--check-startup`. On macOS, sandboxed tests run under `tools/wings-test.sb`.

## Contributing

Read [AGENTS.md](AGENTS.md) before making changes. Run `tools/check_gates.py`, the relevant Python or Node checks, and `cargo fmt` / `cargo clippy` / `cargo test` against isolated temporary `HOME` and `HERMES_HOME` directories. Check [docs/audit/known-gaps-spec.md](docs/audit/known-gaps-spec.md) for currently open work.

## License

MIT License.
