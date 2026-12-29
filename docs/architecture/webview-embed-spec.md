# Wings Lazy WebView Embed Specification

**Crate:** `crates/wings-webview`  
**Pinned Hermes Desktop baseline:** `01d014a` (`crates/wings-protocol/src/lib.rs`)

## 1. Overview

Wings renders its five core chat and workspace surfaces natively in GPUI and hosts 11 secondary Hermes Desktop Portal pages inside a single shared, lazily created, idle-evictable operating-system (OS) webview per window. Zero webviews and zero loopback sockets exist at startup or after eviction.

Three design rules shape the crate:

1. **Pre-installed native-contract bridge (`window.hermesDesktop`):** The host injects an `AtDocumentStart` script (`crates/wings-webview/src/embed/script.rs`) defining `window.hermesDesktop` before Hermes Desktop's `main.tsx` loads, without setting browser-hosted globals (`__HERMES_AUTH_REQUIRED__`, `__HERMES_UI_SURFACE__`, or `data-hermes-desktop-host="browser"`). Hermes Desktop's built-in browser bridge (`installBrowserDesktopBridge()`) skips installation when `window.hermesDesktop` already exists.
2. **Ephemeral loopback HTTP and WebSocket server (`127.0.0.1:0`):** `PortalLoopbackServer` (aliased as `PortalEmbedServer` in `crates/wings-webview/src/embed/server.rs`) serves the compiled `dist-webapp` bundle over a same-origin ephemeral port. Serving from `127.0.0.1:0` gives standard ES module and font loading, a W3C Secure Context, HTTP/1.1 keep-alive, and native WebSocket upgrades without granting filesystem read access or relying on per-OS custom schemes.
3. **No long-lived gateway credentials inside the webview:** HTTP API calls (`window.hermesDesktop.api`) travel over the JS-to-Rust bridge (`guest.api`) into `wings-protocol` (with no browser `Origin` header). WebSocket connections dial `ws://127.0.0.1:<port>/__wings_ws/<socket>` using single-use 256-bit tickets; Rust opens the real upstream WebSocket with the real credential and no `Origin` header.

This allows the embedded bundle to work against local, tunneled, and remote `https://` gateways without requiring Hermes Desktop's `webapp`-only routes or arbitrary loopback Cross-Origin Resource Sharing (CORS) changes on `hermes serve`.

---

## 2. Secondary Surfaces

`SecondarySurface::ALL` (`crates/wings-webview/src/host.rs`) defines the 11 secondary routes hosted in the shared webview slot:

| Variant | Slug | Default Route |
| --- | --- | --- |
| `Settings` | `settings` | `/settings` |
| `Marketplace` | `marketplace` | `/capabilities` |
| `AccountBilling` | `account-billing` | `/settings?tab=billing` |
| `Onboarding` | `onboarding` | `/settings?tab=gateway` |
| `Inbox` | `inbox` | `/inbox` |
| `Routines` | `routines` | `/cron` |
| `Library` | `library` | `/artifacts` |
| `ConnectorsMcp` | `connectors-mcp` | `/connections` |
| `Plugins` | `plugins` | `/capabilities?tab=plugins` |
| `Kanban` | `kanban` | `/kanban` |
| `LocalModels` | `local-models` | `/settings?tab=providers&pview=local` |

Switching between secondary surfaces calls `WebViewHost::navigate_surface` and sends `host.navigate` over the React `HashRouter` instead of creating a second webview.

---

## 3. Platform Backends and Preview Hosts

| Target | Module | Implementation |
| --- | --- | --- |
| macOS | `crates/wings-webview/src/macos/` | `WKWebView` via `objc2` and `block2`, attached to GPUI via `gpui::NativeView` |
| Windows | `crates/wings-webview/src/windows/` | Evergreen Microsoft Edge `WebView2` hosted in a child `HWND` via `webview2-com` (static loader on MSVC) |
| Linux | `crates/wings-webview/src/linux/` | `WebKitGTK` 4.1 loaded at runtime via `dlopen` (currently returns `false` from `guards::backend_available()`, so `WebViewHost` treats it as unavailable until wired) |
| Other | `crates/wings-webview/src/stub.rs` | Stub backend returning unsupported |
| Tests | `crates/wings-webview/src/recording/` | `RecordingWebView` mock backend |

In GPUI `0.3.0`, `gpui::NativeView` is macOS-only; Windows and Linux parent their webviews via `raw-window-handle` and return `None` for the optional `NativeView`.

All backends default to non-inspectable (`policy::INSPECTABLE_BY_DEFAULT = false`).

In addition to the shared Portal `WebViewHost`, `crates/wings-webview` provides two isolated hosts that never share the Portal partition or `wingsBridge`:

- **`PreviewHost` (`preview_host.rs`):** In-app browser right pane using `persist:hermes-preview*` partitions.
- **`InlinePreviewHost` (`inline_preview_host.rs`):** Ephemeral inline HTML and embed preview frames for transcript directives.

Local preview files are served strictly through the `hermes-preview:` custom scheme (`policy::scheme`, `policy::stream`, `macos/scheme.rs`, `windows/scheme.rs`, `linux/scheme.rs`) with one opaque origin per `FilePin`, capability tokens (`_hcap`), and chunked reads capped at `OPEN_RANGE_CHUNK` (8 MiB). macOS never uses `loadFileURL:allowingReadAccessToURL:`, because `file://` read grants break sibling `fetch` requests, fail links before navigation delegates run, and accumulate across re-pins.

---

## 4. Loopback Server, Origin Isolation, and CSP

`PortalLoopbackServer` binds strictly to `127.0.0.1:0` (never `0.0.0.0` or `::`) when a secondary surface opens, and shuts down cleanly on `Drop`.

### Request Validation and Headers (`embed/http.rs`, `embed/server.rs`)

- **Build markers:** `verify_webapp_markers` requires regular (non-symlink) `.hermes-product` and `hermes-build.json` files inside `dist-webapp`.
- **Host, Origin, and Fetch Metadata:** Validates `Host`, `Origin`, and `Sec-Fetch-Site` (allowing `same-origin` or `none`; rejecting cross-site/cross-origin requests with `403`). Emits zero CORS headers.
- **Path confinement:** Rejects `..`, NUL bytes, non-regular files, and symlinks escaping the canonicalized `dist-webapp` root. Static file reads are capped at `MAX_STATIC_FILE_BYTES` (64 MiB).
- **Security response headers:** `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, and `X-Frame-Options: DENY`.
- **Content Security Policy (CSP):** `build_csp_header` hashes the first inline executable `<script>` in `index.html` (the synchronous pre-paint background/theme script) and emits:

```text
default-src 'none';
script-src 'self' blob: 'wasm-unsafe-eval' 'sha256-<prepaint-hash>';
script-src-attr 'none';
style-src 'self' 'unsafe-inline';
font-src 'self' data:;
connect-src 'self' ws://127.0.0.1:<port> data: blob: https://nousresearch.github.io https://hermes-agent.nousresearch.com;
img-src 'self' data: blob: https: http:;
media-src 'self' data: blob: https: http:;
worker-src 'self' blob:;
frame-src 'self' blob: data:;
object-src 'none';
base-uri 'none';
form-action 'none';
frame-ancestors 'none'
```

The two exact HTTPS origins in `connect-src` (`CATALOG_CONNECT_ORIGINS`) allow Hermes Marketplace catalog fetches (`plugins.json` and `skills.json`) and the canonical redirect between them.

### Routes

| Path | Purpose |
| --- | --- |
| `/` and static paths | Read-only `dist-webapp` files (`GET` / `HEAD`) |
| `/__wings_ws/<socket>` | Same-origin WebSocket proxy (`display`, `gateway`, `host-terminal`, `plugin`, `relay`, `speak-stream`, `transcribe-stream`) |
| `/__wings_plugin_source` | Single-use ticketed validated desktop plugin ES module source (`embed/plugin_source.rs`) |
| `/__wings/bot-screen` | Self-contained noVNC Bot Screen viewer page (`embed/bot_screen_page.rs`, zero `'unsafe-inline'` CSP) |
| `/__wings/youtube/<id>` | Loopback HTML wrapper for `youtube-nocookie.com` iframes (`embed/youtube_embed_page.rs`, provides a valid HTTP referrer with `Referrer-Policy: strict-origin-when-cross-origin`) |
| `/api/*` (ASCII case-insensitive), `/webapp/*`, `/ws` | No SPA fallback; returns `404 {"error":"not_found"}`. Main-frame navigations to loopback `/api/*` are also blocked by `NavBlock::LoopbackApi`. |

### Single-Use WebSocket Tickets (`embed/tickets.rs`, `embed/ws_proxy.rs`)

- Tickets are 256-bit (32-byte) cryptographically random tokens encoded as unpadded base64url, stored strictly as SHA-256 digests, and consumed atomically once.
- Default time to live (TTL): `DEFAULT_TICKET_TTL = 30s`; maximum active entries: `DEFAULT_MAX_TICKETS = 256`.
- Portal and plugin sockets pass the ticket in `Sec-WebSocket-Protocol` (`hermes-gateway-ticket.<ticket>`, `hermes-plugin-ticket.<ticket>`). On accept, the proxy strips the ticket subprotocol and echoes only the public protocol. Device-worker tickets (`hermes-device-worker-ticket.`) are rejected on Portal sockets.
- `display` (Bot Desktop RFB stream) is ticket-only via `?display_ticket=` (max 256 bytes, no `Sec-WebSocket-Protocol`).
- Active proxy tunnels are bounded (`MAX_ACTIVE_TUNNELS = 32`, `MAX_PAYLOAD = 16 MiB`).

---

## 5. Chrome Hiding and `localStorage` Seeding

Because the loopback port changes on each activation, browser `localStorage` does not persist across evictions. Wings keeps state consistent by:

1. **Synchronous bootstrap seeding (`embed/script.rs`):** The `AtDocumentStart` script seeds `window.hermesDesktop.uiPreferences.snapshot` and the pre-paint palette keys (`hermes-boot-background`, `hermes-boot-color-scheme`) before `index.html`'s inline script executes.
2. **Secondary window launch URL:** Loads `http://127.0.0.1:<port>/index.html?shell=redesign&win=secondary#<route>` so Hermes Desktop omits its outer navigation surface, main-window overlays, and sidebar snapshot boot.
3. **Injected CSS (`embed/css.rs`):** Hides Hermes Desktop's outer navigation rail, session sidebar wrapper and resize sash, titlebar clusters, window controls, status bar, headerless drag strips, and outer frame borders and shadows.
4. **Route interception:** Intercepts chat-route navigations (`#/` or `#/<sessionId>`) inside the guest and forwards them to GPUI via `guest.navigateToChatSession` or `guest.closeRequested`, keeping Hermes Desktop's `ChatView` unmounted.

An optional future upstream `?embed=1` mode in `apps/desktop` (client-only, zero server changes) can replace the CSS and history hooks if selector drift becomes a burden.

---

## 6. Bidirectional Bridge Protocol (`bridge.rs`)

Messages cross the main frame (exact origin only) using versioned JSON (`BRIDGE_VERSION = 1`) on handler `PORTAL_BRIDGE_HANDLER = "wingsBridge"`.

- **macOS (`WKWebView`):** Guest calls `window.webkit.messageHandlers.wingsBridge.postMessage(...)`; host calls `evaluateJavaScript` via `encode_host_message_script`.
- **Windows (`WebView2`):** Guest calls `window.chrome.webview.postMessage(...)`; host calls `PostWebMessageAsJson`.
- **Linux (`WebKitGTK`):** Uses `webkit.messageHandlers.wingsBridge.postMessage` and JavaScript evaluation when enabled.

`encode_host_message_script` escapes `U+2028` and `U+2029` line separators and double-encodes payloads containing `"__proto__"` through `JSON.parse(...)` so `"__proto__"` keys stay plain own data properties instead of triggering the prototype setter.

**Host → Guest (`PortalBridgeToWeb`):** `host.init`, `host.navigate`, `host.themeChanged`, `host.accentChanged`, `host.scopeChanged`, `host.authRotated`, `host.fontConfig`, `host.uiPreferencesChanged`, `host.connectionsChanged`, `host.visibilityChanged`, `host.focus`, `host.queryDirty`, `host.prepareEvict`, `host.ping`, `host.apiResponse`, `host.bridgeResponse`, `host.previewFileChanged`, `host.pluginFilesChanged`, `host.deepLink`, `host.pluginInvoke`, `host.openWorkspace`, `host.revealPane`.

**Guest → Host (`PortalBridgeFromWeb`):** `guest.ready`, `guest.routeChanged`, `guest.navigateToChatSession`, `guest.closeRequested`, `guest.escapeUnhandled`, `guest.focusExited`, `guest.openExternal`, `guest.dirtyStateChanged`, `guest.resize`, `guest.themeReported`, `guest.toast`, `guest.api`, `guest.bridge`, `guest.mintWsTicket`, `guest.clipboard`, `guest.dialog`, `guest.notify`, `guest.openWorkspace`, `guest.revealPane`, `guest.pluginChromeSnapshot`.

Outbound messages sent while `Cold` or `Warming` are queued up to `MAX_PENDING_BRIDGE_MESSAGES = 128`. Blocking bridge operations are dispatched off the UI thread.

---

## 7. Lazy Lifecycle and Idle Eviction (`host.rs`)

`HostLifecycleState` has four states:

```text
Cold --(ensure_surface)--> Warming --(guest.ready)--> Active
 ^                                                     |  ^
 |                                (set_active(false))  v  | (navigate / show)
 +---(evict_idle when clean)------------------------- Hidden
```

- **`Cold`:** Zero webview instances, zero child web-content processes, zero loopback listening sockets.
- **`Warming` → `Active`:** One shared slot per window. Subsequent `ensure_surface` / `navigate_surface` calls reuse the active slot.
- **`Hidden`:** Hides the view and sends `host.visibilityChanged` with `visible: false`.
- **Started ahead (`secondary_ahead.rs`):** While the pointer rests on a page's button for 60 ms, a hidden web view opens the empty `/__wings_blank`, so the web process runs by the time of the click. It is used only when nothing its document-start script names has changed, and goes after 8 seconds without a click. The real page is never loaded ahead.
- **Eviction:** `DEFAULT_IDLE_TTL` is **180 seconds**. Eviction is deferred while `is_dirty()` is `true` (and cleared on navigation/reload when stale). On eviction, `WebViewHost` drops both the `WebViewBackend` and its `gpui::NativeView` handle, and `SecondarySurfaceHost` (`crates/wings-app/src/secondary.rs`) stops the loopback server. On macOS, WebKit's auxiliary Networking and GPU helper processes may linger briefly until `launchd` reaps them even after `WebContent` exits.

---

## 8. macOS `WKWebView` and `gpui::NativeView` Implementation Notes

- **Partition isolation:** Portal uses `PORTAL_PARTITION = "persist:wings-portal"` mapped via `WKWebsiteDataStore::dataStoreForIdentifier:` on macOS 14+ (falling back to the default or non-persistent store on older macOS). Preview views use separate partitions.
- **Stacking and hit-testing:** `gpui::NativeView` composites beneath GPUI's Metal view and punches through its element bounds. Opacity and transforms do not affect it. Any GPUI popover, modal, or dropdown painted above a webview must paint opaque pixels and call `.occlude()` or `.block_mouse_except_scroll()`. Splitter or sash drags crossing the webview must use `on_drag_move`.
- **Rounded clipping and background:** Inline preview views set `drawsBackground = NO` and rounded `CALayer` clipping (`PORTAL_CORNER_RADIUS = 14.0`, `setMasksToBounds = YES` in `macos/inline_preview.rs`). Keep `NativeView::set_background` synchronized with the page background color to avoid resize-lag flashes.
- **Global shortcuts:** `crates/wings-app/src/bootstrap.rs` calls `NativeView::reserve_action::<A>()` for concrete Wings-owned actions (`OpenSettings`, `NewChat`, `NewTab`, `NewWindow`, `ToggleCommandPalette`, `ToggleSidebar`, `ToggleOverview`, `ZoomReset`, `ZoomIn`, `ZoomOut`, `Quit`, `Hide`, `Minimize`, `CloseWindow`) so they run before `WKWebView` consumes key equivalents. Do not reserve text-editing shortcuts or `Escape` (so input-method editors and in-webview dialogs handle `Escape` first).
- **Delegates and panic safety:** `macos/delegates.rs` registers `WingsBrowserDelegate` once via `ClassBuilder` (including `webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:` for `<input type="file">` and `webViewWebContentProcessDidTerminate:`). Every Objective-C callback runs inside `catch_unwind` via `decide_guarded` so panics cannot unwind into Objective-C and decision handlers are answered exactly once.
- **Deferred re-pinned navigation:** Issuing a new load directly inside `decidePolicyForNavigationAction` while cancelling the current navigation drops the load. `macos/nav_action.rs` defers it onto `_dispatch_main_q` via `dispatch_async_f`.
- **Teardown:** `Drop` for `WkWebView` stops loading, removes all 6 Key-Value Observing (KVO) `OBSERVED_KEYS`, clears delegates, removes script message handlers from both `HANDOFF_WORLD` (`hermes-preview-guest`) and `pageWorld`, removes user scripts, and frees the state box. Callers must drop every clone of `gpui::NativeView` to detach the `NSView`.
- **Snapshots:** `takeSnapshotWithConfiguration` retains a large bitmap per call; avoid invoking it inside memory-measurement runs.
- **Test guards:** Downstream binary and integration tests must call `wings_app::install_test_guards()` (or `wings_webview::guards::deny_real_web_view()` and `wings_protocol::credentials::deny_os_keychain()`) up front because a library crate's `cfg(test)` flag is inactive when compiled as a dependency. Tests that want `backend_available()` to return `true` with `RecordingWebView` call `opt_in_recording_backend()` per thread.

## Bundle Build and Page Traffic

### Building the pinned bundle

The bundle is not committed. `tools/build-webapp.sh` builds it from one exact commit and prints its hashes:

```bash
WINGS_WEBAPP_OFFLINE=1 tools/build-webapp.sh \
  --repo /path/to/hermes-agent --ref 764e5ccd31 --out /new/dir/dist-webapp
```

- The clone is only read (`git archive`). Dependencies come from that commit's `pnpm-lock.yaml`, with install scripts off.
- Node and pnpm must match the commit's `pm/lock.json` (26.15.1 and 12.15.0 for `764e5ccd31`); the script stops if they don't.
- Leave out `WINGS_WEBAPP_OFFLINE=1` when the packages are not in the local pnpm store yet.
- Expected for `764e5ccd31`: 629 files, combined SHA-256 `609a9fb079f64f4920b81125597482c0b45051b8c7f99a69bdeee5e0291c3ec4`.
- `--patch <file>` (repeatable) applies a patch from `tools/webapp-patches` to the exported commit and prints its SHA-256; the build stops when a hunk does not fit. `agent-switch.patch` and `inbox-all-agents.patch` fit `584faaea58`. Expected with both, in this order: 630 files, `outputHash` `a39eeb0ab2a51445375fcefca1656dca88adc4dea335efb193df632bcb83cd7e`, combined SHA-256 `9d5f46ec70abab3d473a98a1634967dbd637a1e19eb22ec60e14967bd61f3aa3`.
- `tools/test_inbox_page.mjs` checks the Inbox of such a bundle with three agents in headless Chromium.
- `tools/test_page_agent.mjs` moves a window between three agents and checks that the pages show the window's agent and that everything they read or change reaches that one (`embed/script_agent.rs`).
- Pass the result to the Mac build with `tools/mac-build-wings.sh --webapp-dir <dir>`.

### Quiet pages: no hidden sidebar downloads

The bundle always mounts its chat sidebar, even when Wings hides it. `embed/script_quiet.rs` keeps that hidden sidebar from downloading, without changing the bundle:

| What the page does | What Wings does |
|---|---|
| Reads `/api/profiles/sessions/sidebar`, the creation-order chat list and the messaging list | Answers with an empty list inside the page |
| Calls `projects.tree` on the gateway socket | Answers with an empty tree inside the page |
| Receives `sessions.changed` | Delivered on `/inbox`, `/cron` and `/artifacts` only |
| Is hidden (`host.visibilityChanged`) | `document.visibilityState` becomes `hidden`, which stops the page's own polls. Change notices wait; the newest of each kind is delivered once when the page shows again |
| Opens Billing or Usage and asks for the account just before its socket opens | main fails that request and shows an error for 30 s. Wings makes the page ask again, only when the request never left |
| Asks `profiles.list` every 5 seconds | The app answers from the list it holds, re-read at most once a minute, when page and app use the same gateway. Without one, all askers share a single read a minute. After an edit on the page the next read is a real one |
| Reads `/api/profiles` while hidden | The last answer is repeated inside the page |
| Loads every other page of its sidebar, their data and the terminal once its own page is up | Dropped, `embed/script_lean.rs`. The preloads are known by their source text: after a bundle update `test_embed_bridge.mjs` fails with `spareScripts` when that text changed |
| Asks the same `GET` several times while it starts | Askers share one answer until something else is sent |
| Opens a socket per agent | `sharedPrimary` in the connection descriptor: agents of the page's own gateway share its socket, as in Hermes Desktop |
| Reads `/api/config/defaults` on every visit | Kept until the gateway connection drops (`upstream_defaults.rs`). `/api/config/schema` is not kept: the gateway builds it per request from the plugins on its disk |

Lists a page shows (the Library's recent chats, the archive, search) and all writes pass through. After a bundle update, repeat the measurement and compare the visible text:

```bash
node tools/test_embed_bridge.mjs --webapp <dir> --emit-bin <emit_embed_script> --routes /settings \
  --wait-ms 8000 --idle-ms 300000 --hidden-ms 120000 --push-ms 10000 --shots <dir> --json <file>
```

### Native desktop features

`embed/script_native.rs` adds an entry only where it has a real effect, because the page hides the control of a missing one. `host.nativeEvent { name, detail }` carries native changes to the page's `on...` listeners.

| Entry | macOS | Windows | Linux |
|---|---|---|---|
| `getMachineProfile`, `resolveFavicon`, `relaunchApp`, `transferSource` | yes | yes | yes |
| `gatewayService` (runs the installed `hermes` command, for this computer's own gateway only) | yes | yes | yes |
| `onKeepAwakeOffer` | yes | yes | never fires: no idle clock |
| `minimizeToTray` | yes | yes | hidden: needs a D-Bus client |
| `quickEntry` (settings; the window is `quick_entry.rs`) | yes | yes | hidden: needs an X11 or Wayland client |
| `setDisableF12` | hidden | yes | hidden |
| `screenshot`, `hudModifier`, `hud` | hidden | hidden | hidden |
| `profile.downloadArchive` | not needed | not needed | not needed: main offers it in the browser only; the desktop path is `selectSavePath` |
