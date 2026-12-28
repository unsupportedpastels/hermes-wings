# Known Open Gaps and Deferred Items

This file lists what is currently open, partial, deferred, or intentionally held in Wings relative to Hermes Desktop baseline `01d014a` and target-platform readiness. Resolved items and historical change logs are omitted.

`tools/parity_scan.py` reads this file at its exact path and extracts identifier tokens matching `[A-Za-z_][A-Za-z0-9_.]*` to tag upstream remote procedure call (RPC) and bridge differences as known gaps. Keep exact dotted method and identifier names inline (without brace expansion).

The Gate 2 import-graph files (`hotpath-graph.json` and `hotpath-summary.md`) are not committed. Regenerate them on demand from an upstream Hermes Agent checkout:

```bash
node tools/audit_desktop_graph.mjs --upstream /path/to/hermes-agent --out docs/audit
```

**Item count:** 32 entries total (2 open/partial, 12 deferred architecture/UI items, 10 deferred shortcuts/commands/RPCs, 3 platform verification/environment items, 5 intentionally held or out-of-scope items). Numbers of closed items (3 and 4) are not used again.

---

## Open and Partial

### 1. Non-macOS microphone capture and live voice verification
- **Impact:** Voice dictation and wake-word streaming are implemented, but live hardware capture on Linux and Windows has not been verified end to end. Other targets use the stub backend.
- **Why:** Capture backends (`crates/wings-platform/src/audio_in/{macos,linux,windows,stub}.rs`), 1,280-sample `VoiceStream`, cooperative cancel in `crates/wings-protocol/src/voice.rs`, wake-word `wake.feed` streaming, `voice.auto_tts` import, and pulse-code modulation (PCM) `WS /api/audio/speak-stream` are all in place; only real-microphone verification on non-macOS hosts remains open.
- **What would close it:** Run and record live microphone capture, dictation cancel, and wake-word streaming checks on Linux (`pw-record` / `parec` / `arecord`) and Windows (WASAPI).

### 2. Linux embedded webview availability gate
- **Impact:** Secondary Portal pages, in-app browser panes, and inline webview previews are reported as unavailable on Linux.
- **Why:** `crates/wings-webview/src/linux/` implements a runtime-loaded (`dlopen`) `WebKitGTK` 4.1 backend, and `new_web_view_with_options` dispatches to it, but `wings_webview::guards::backend_available()` (`crates/wings-webview/src/guards.rs`) currently returns `false` on Linux, causing `WebViewHost::ensure_surface_with_options` to return `UnsupportedPlatform`.
- **What would close it:** Wire `crates/wings-webview/src/linux/env.rs` (`backend_available()`) into `guards::backend_available()` and verify secondary Portal routes, idle eviction, and focus/input handling on X11 and Wayland.

---

## Deferred Architecture and User-Interface (UI) Work

### 5. Native `px()` to `rems()` window-zoom scaling
- **Impact:** Changing zoom via `Window::set_rem_size` (`crates/wings-app/src/window_zoom.rs`) does not rescale elements sized with `px()`.
- **Why:** GPUI `0.3.0`'s `Window::set_rem_size` scales only `AbsoluteLength::Rems`, leaving `Pixels` untouched. At last count there are 5,716 `px(` calls across 272 `.rs` files in `crates/` (4,439 matching lines), so converting them requires a dedicated sweep.
- **What would close it:** Convert layout and typography `px()` call sites in UI crates to scaled `rems()` units (or a shared helper) and add zoom regression tests.

### 6. Remaining `const _:` hook anchors in `crates/`
- **Impact:** Minor dead-code/lint maintenance noise; no runtime effect.
- **Why:** Five compile-time `const _:` anchor lines remain from earlier incremental wiring: `crates/wings-app/src/bridge_ops_worker_sidecar.rs:60`, `crates/wings-app/src/live_rest_ext.rs:776`, `crates/wings-app/src/subagent_sidebar_sync.rs:44`, `crates/wings-app/src/timeline_glue.rs:48`, and `crates/wings-transcript/src/raw_html.rs:786`.
- **What would close it:** Wire each referenced helper directly into production callers or remove unused helpers so the `const _:` anchors are no longer needed under `warnings = "deny"`.

### 7. Windows installer compilation, signed MSIX, and bundled `node.exe`
- **Impact:** Windows users can run the portable zip staged by `tools/win-build-wings.ps1`, but there is no compiled installer, signed MSIX package, or bundled Windows Node.js device helper (`node.exe`, referenced by `crates/wings-platform/src/services/worker.rs`).
- **Why:** `packaging/windows/wings.iss` (Inno Setup 6) has not been compiled because `iscc.exe` is not installed on the build environment. Signed MSIX packaging and bundling `node.exe` are deferred (unbundled device worker startup is gated safely).
- **What would close it:** Compile and test `packaging/windows/wings.iss` with Inno Setup 6 in CI or release tooling, package and sign an MSIX if distributing via Store/enterprise channels, and bundle a signed `node.exe` for local Windows device tools.

### 8. Windows `longPathAware` and `activeCodePage=UTF-8` manifest entries
- **Impact:** Windows paths longer than `MAX_PATH` or legacy non-UTF-8 code pages are not explicitly opted into in the embedded PE manifest.
- **Why:** `Cargo.toml` enables `gpui` with `features = ["windows-manifest"]` (providing `PerMonitorV2` DPI awareness), and merging custom `longPathAware` and `activeCodePage` settings without conflicting with GPUI's embedded manifest is deferred.
- **What would close it:** Merge `longPathAware` and `activeCodePage=UTF-8` into the Windows application manifest (via `crates/wings-app/build.rs` or upstream GPUI support) and assert them with `mt.exe` in `.github/workflows/ci.yml`.

### 9. Full project-sharing picker UI
- **Impact:** Users cannot edit which agents share a project from the native sidebar UI.
- **Why:** `PortalProject.agents` deserialization, the `projects_set_agents` RPC, and shared-agent filtering in `active_portal_projects` exist, but the native `SidebarAction` and sharing picker dialog are deferred.
- **What would close it:** Add a project-sharing picker component in `crates/wings-sidebar`, add the corresponding `SidebarAction` variant, and wire it to `projects_set_agents` in `crates/wings-app`.

### 10. Notification tray backend RPCs
- **Impact:** `FreeTierNotice` and `MobileApp` cards exist in `crates/wings-shell`, but live account status is not fetched to populate or act on them.
- **Why:** Backend RPC fetchers for `free_tier.status` and `subscription.state` and wiring in `crates/wings-app/src/notif_actions.rs` are deferred.
- **What would close it:** Implement `free_tier.status` and `subscription.state` calls in `crates/wings-protocol`, populate the tray cards from live responses, and wire card actions in `crates/wings-app/src/notif_actions.rs`.

### 11. Deferred gateway events (`tool.output_risk`, `session.resume_progress`)
- **Impact:** Wings ignores `tool.output_risk` and `session.resume_progress` gateway events.
- **Why:** `tool.output_risk` is not emitted by the upstream `gateway/` authority WebSocket, and `session.resume_progress` exists only on the legacy `tui_gateway`.
- **What would close it:** Once upstream emits either event on the current gateway WebSocket contract, parse it in `crates/wings-protocol` and display the corresponding indicator in the UI.

### 12. Optional `profile` field on `SidebarAction`
- **Impact:** None at runtime; `DeleteSessionState` already pins the profile for delete confirmations.
- **Why:** Adding an explicit optional `profile` field on `SidebarAction::DeleteSession`, `SidebarAction::ArchiveSession`, and `SidebarAction::UnarchiveSession` (`crates/wings-sidebar/src/model.rs`) is an optional follow-up cleanup.
- **What would close it:** Add the `profile: Option<String>` field to those variants and propagate it from `crates/wings-sidebar` callers into `crates/wings-app`.

### 13. Remaining deferred desktop plugin and bridge stubs
- **Impact:** Guest pages or plugins calling profile-backend override methods or overlay/relay APIs receive stubbed/unsupported behavior.
- **Why:** Low-priority `window.hermesDesktop` entries remain deferred: `setProfileBackend`, `confirmSetProfileBackend`, `clearProfileBackend`, `confirmClearProfileBackend`, `petOverlay`, and `windowRelay`. (`getProfileRoutes` and `spellcheckDictionary` are already implemented.)
- **What would close it:** Implement native backing handlers in `crates/wings-app` and `crates/wings-webview`, expose them in `script_stubs.rs`, and add contract tests.

### 14. Operating-system `System` idle clock for `client.activity`
- **Impact:** `client.activity` reports page-level focus activity only, not OS-wide idle time.
- **Why:** `Page`-basis reporting via `PresenceTracker` is implemented; polling OS `System` idle time (macOS IOKit, Windows `GetLastInputInfo`, Linux Wayland/X11) is deferred.
- **What would close it:** Add a platform idle-duration helper in `crates/wings-platform` and feed it into `PresenceTracker` in `crates/wings-app`.

### 34. Find and select all in a rendered Markdown preview
- **Impact:** In the Files panel, Find, Find Next, Select All and Copy work on a file's source text. With Markdown shown as `PREVIEW`, Find opens the chat's search, and Select All and Copy do nothing to the file.
- **Why:** `crates/wings-app/src/right_panel/files/find.rs` works on the lines of a file. Rendered blocks have no text selection or match marks outside the transcript.
- **What would close it:** Search and select over the parsed blocks in `crates/wings-app/src/right_panel/files/markdown.rs`, or switch to `SOURCE` when Find opens.

### 33. Prompt-cache miss details
- **Impact:** The status bar's prompt-cache chip names the last miss, its probable cause and the counts in its tooltip, but a click opens nothing. The time of the miss, the tokens read and written, the subagents' own misses and the scope are not shown.
- **Why:** The panel (`PromptCacheMissPanel` in `apps/desktop/src/app/shell/prompt-cache-statusbar.tsx`) is not built. Its data (`StatusBarModel::cache_miss`) and all its texts (`shell.statusbar.promptCache.*`) are in place.
- **What would close it:** Add a chip menu for the panel in `crates/wings-shell/src/chip_menu.rs` and open it from the chip with `opens_menu` (`crates/wings-shell/src/status_chip.rs`).

---

## Deferred Shortcuts, Commands, RPCs, and Upstream Alignment

### 15. Post-`6ecdb1f` webview UI and detached-worker pause copy
- **Impact:** Settings UI for worker sidecar (`worker-sidecar-setting.tsx`), `hermes-bots` React UI, and vault lock semantics (`vault-settings.tsx`) require a newer externally built `dist-webapp` (past upstream `ad70762428e`). Detached-worker pause copy uses local constants instead of generated `wings-i18n` entries.
- **Why:** Native host and protocol support is already in place, while `dist-webapp` is supplied externally and `tools/gen_design.py` remains pinned to `6ecdb1f` (detached-worker pause strings were added at upstream `en.ts:3791-3799`).
- **What would close it:** Ship a `dist-webapp` built past `ad70762428e` and bump the `tools/gen_design.py` pinned baseline from `6ecdb1f`, then replace the local pause copy constants with generated `wings-i18n` constants.

### 16. Embedded terminal, Layout editor, and HUD mode commands
- **Impact:** `Layout editor` and `HUD mode` do not appear in the command palette or header View menu. `Terminal` opens an external terminal on local connections rather than an embedded pane.
- **Why:** `CMD_VIEW_TERMINAL`, `CMD_VIEW_LAYOUT_EDITOR`, and `CMD_VIEW_HUD` (`crates/wings-shell/src/tab_bar.rs`, `crates/wings-app/src/session_move_fallback.rs`) are capability-gated because Wings does not yet have native embedded terminal, layout-editor, or HUD surfaces. `Terminal` registers only on local connections with a usable session and calls `crates/wings-app/src/open_terminal_glue.rs`.
- **What would close it:** Implement native (or embedded-webview) terminal, layout-editor, and HUD surfaces and enable their command registrations.

### 17. Deferred keyboard shortcuts and multi-pane split layout editor
- **Impact:** Several Hermes Desktop shortcuts and multi-pane split layouts are not bound or available.
- **Why:** `workspace.newWorktree` (`Mod+Shift+B`), `view.toggleHud` (`Mod+Shift+H`), `view.toggleReview` (`Mod+G`), `view.toggleTerminal` / `view.newTerminal` / `view.prevTerminal` / `view.nextTerminal` / `view.closeTerminal` (``Ctrl+` ``, ``Ctrl+Shift+` ``, `Ctrl+Shift+Up`/`Down`, `Ctrl+Shift+W`), `nav.back` and `nav.forward` (`Mod+[`/`]` on macOS, `Alt+Left`/`Right` elsewhere), optional `view.flipPanes` (`Mod+\`), and upstream-unbound `composer.reasoningUp` and `composer.reasoningDown` depend on surfaces not yet built or are optional. Multi-pane split layout editing (previously removed from `wings-shell`) remains deferred. (`Mod+.` stays Overview and `Mod+Shift+[`/`]` stays tab cycling.)
- **What would close it:** Build the backing surfaces (or navigation history stack) and register the matching keybindings and actions in `crates/wings-app/src/workspace_keys_extra.rs`.

### 18. `Export profile` action
- **Impact:** The gateway/agent menu does not offer `Export profile` (it offers `Edit SOUL.md…` and `Connect to a remote machine…`).
- **Why:** Absent from `crates/wings-sidebar/src/gateway_menu.rs` and `crates/wings-app/src/session_move_fallback.rs` because Hermes Desktop `6ecdb1f` implements profile export via `runExportProfileFlow` bridge calls rather than a standalone `/settings` export route.
- **What would close it:** Implement `runExportProfileFlow` (or invoke the upstream `/settings` route if added) and add the `Export profile` menu entry.

### 19. `POST /api/audio/speak` MP3 fallback
- **Impact:** Text-to-speech playback works only over the PCM WebSocket endpoint `WS /api/audio/speak-stream`, not the MP3 HTTP fallback `POST /api/audio/speak`.
- **Why:** Decoding MP3 requires adding a decoder crate (`symphonia` is not in `Cargo.lock`). `crates/wings-protocol/src/tts.rs` supports PCM streaming only.
- **What would close it:** Approve and add an MP3 decoder dependency, or confirm all supported gateways expose `WS /api/audio/speak-stream` and remove the fallback requirement.

### 20. Excluded `bot_relay` RPCs and `HttpProxyClient` request bounds
- **Impact:** `bot_relay.cancel` and `bot_relay.settle` are not called by Wings. REST calls routed through `crates/wings-app/src/live_rest_ext.rs` cannot use `HEAD`, are limited to a 30-second timeout, and cap non-transfer request bodies at 4 MiB.
- **Why:** `bot_relay.cancel` and `bot_relay.settle` have zero callers in Hermes Desktop `6ecdb1f` and are explicitly excluded (`crates/wings-protocol/src/core/upstream_events_tests.rs`). (`bot_relay.deliver` uses `RELAY_DELIVER_TIMEOUT` of 1,500 seconds in `crates/wings-protocol/src/transport.rs`.) `live_rest_ext.rs` inherits `HttpProxyClient` limits (`REQUEST_TIMEOUT = 30s`, `MAX_PROXY_BODY_BYTES = 4 MiB`, no `HEAD` method in `crates/wings-protocol/src/http_proxy.rs`).
- **What would close it:** Wire `bot_relay.cancel` and `bot_relay.settle` if upstream adds callers, and add explicit `HEAD` or per-route timeout/size overrides only if a caller requires them.

### 21. Multi-gateway peer room RPCs
- **Impact:** Group chats cannot invite, register, or revoke peer rooms across separate gateways.
- **Why:** `groups.peer.invite`, `groups.peer.register`, and `groups.peer.revoke` are deferred; `crates/wings-protocol/src/groups.rs` currently enforces local-only connections (`OtherConnection`).
- **What would close it:** Relax the single-connection guard with explicit cross-gateway routing and implement `groups.peer.invite`, `groups.peer.register`, and `groups.peer.revoke` in `crates/wings-protocol` and `crates/wings-app`.

### 22. Operator/CLI-only and aliased RPCs
- **Impact:** None for normal desktop user workflows.
- **Why:** Replication/admin RPCs (`groups.promote`, `groups.demote`, `groups.replicate`, `groups.replica_state`) and legacy/aliased session RPCs (`session.activate`, `session.branch_stored`, `session.branch_whole`, `session.close`, `session.delete`) are not used by the desktop client UI.
- **What would close it:** Implement only if the desktop UI introduces operator controls or requires those aliases.

### 23. Portal-only advanced key setting
- **Impact:** Wings does not expose `desktop.settings.keys.show_advanced` in native code.
- **Why:** Setting is handled inside the Portal Settings surface; there are zero references to `desktop.settings.keys.show_advanced` in `crates/`.
- **What would close it:** Wire it only if native UI needs to read or toggle it directly.

### 24. Bare `200` project-move fallback without a cached project folder
- **Impact:** When `PATCH /api/sessions/<id>` returns `2xx` without `project_id` or `project_membership` (`MovePatchOutcome::UpdatedWithoutMembership`) and no cached folder exists for the target project, Wings completes the membership move without calling `move_session_workspace`.
- **Why:** `crates/wings-app/src/session_move_fallback.rs` looks up `primary_path` or a non-empty `folders` entry in `ws.live.cached_projects`; when absent, it calls `finish_membership_move` directly (covered by `crates/wings-app/src/session_actions_tests.rs`).
- **What would close it:** Fetch the project details on cache miss before deciding whether to invoke `move_session_workspace`, or confirm all supported gateways return updated membership fields in the `PATCH` response.

---

## Platform Verification and Environment Limits

### 25. Linux spellcheck on minimal hosts
- **Impact:** Spellcheck suggestions and add-to-dictionary are unavailable on Linux systems without a supported spellcheck backend installed.
- **Why:** `crates/wings-platform/src/spellcheck_linux.rs` returns `None` when `libenchant-2.so.2`, `hunspell`, and `aspell` are all absent. No dictionary crate is bundled in `Cargo.lock`.
- **What would close it:** Document the optional system package (`enchant-2`, `hunspell`, or `aspell`), or approve and bundle a pure-Rust spellcheck crate.

### 26. Per-platform spellcheck backend verification
- **Impact:** macOS and Windows spellcheck backends may have platform-specific runtime quirks not caught by compilation and unit tests alone.
- **Why:** `crates/wings-platform/src/spellcheck_macos.rs` (`NSSpellChecker`, guarded by `pthread_main_np() == 1`) and `crates/wings-platform/src/spellcheck_windows.rs` (`ISpellChecker` COM) compile per platform, while interactive runtime verification has run on Linux only.
- **What would close it:** Exercise the composer spellcheck context menu and add-to-dictionary flow interactively on macOS and Windows.

### 27. Cross-OS live hardware and runtime verification
- **Impact:** Specific OS-boundary behaviors have not all been checked interactively on physical or VM target hosts together.
- **Why:** Pending checks include: non-macOS live microphone capture, macOS `NSSpellChecker` main-thread behavior, macOS notification action callbacks, Linux and Windows audio capture chunking, `WebView2` InPrivate `{ handler }` message envelope behavior, and embedded webview DOM `window` `focus` event delivery for `vault-settings.tsx`.
- **What would close it:** Run each check on its target OS and update or remove this item once verified.

---

## Intentionally Held or Out of Scope

### 28. Syntax token `String` `fade_out`
- **Impact:** Dark-mode string literals in fenced code blocks use `fade_out == None` instead of faded opacity.
- **Why:** `crates/wings-transcript/src/syntax_tests.rs` asserts `fade_out == None`; changing it shifts 11 dark visual presets, and Hermes Desktop's dark `String` token is `#92bee1`.
- **What would close it:** Intentional hold; revisit only if Hermes Desktop changes its dark `String` token or all affected visual presets are re-baselined.

### 29. `contextMenuEdit` on macOS and Windows
- **Impact:** Unverified on real machines: Undo, Cut, Copy, Paste and Select all from an embedded page's own menu.
- **Why:** `contextMenuEdit` runs the verbs through the platform webview, and the system menu no longer opens on top of the page's menu (`crates/wings-webview/src/embed/script_settings.rs`)..
- **What would close it:** One manual check on macOS and one on Windows.

### 30. Dock and taskbar numeric badge
- **Impact:** The app icon in the OS dock or taskbar does not display an unread count number.
- **Why:** Absent in Hermes Desktop baseline `6ecdb1f`.
- **What would close it:** Implement only if Hermes Desktop adds a numeric dock/taskbar badge contract.

### 31. Windows backend Python updater
- **Impact:** Wings does not invoke or embed Hermes Agent's Windows Python updater.
- **Why:** Backend-only updater for bundled Python gateways; Wings does not bundle a gateway.
- **What would close it:** Out of scope for the client.

### 32. Lost-turn settlement
- **Impact:** No additional client-side logic required.
- **Why:** Handled server-side in Hermes Agent (`gateway/`, `agent/`, `persistence/`); `crates/wings-protocol/src/core/history/machine_notice.rs` already renders `failed_turn`.
- **What would close it:** Out of scope for the client unless upstream adds a new client-side recovery RPC.
