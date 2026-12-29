# Known gaps and deferred work

This list compares Wings with Hermes Desktop at `584faaea58acf567bf1df268a33c3773f515804f`. It also records platform checks that still need a device or account. Closed numbers are never reused. `tools/parity_scan.py` reads the identifiers in this file, including the full dotted method names.

**Item count:** 21 entries.

## Platform support and verification

### 1. Microphone capture, dictation and wake words

Linux capture, cancellation and 1,280-sample `VoiceStream` frames were tested with `parec` and a synthetic PulseAudio monitor. That does not test a physical microphone, `pw-record`, `arecord`, transcription or `wake.feed`. Windows WASAPI capture, cancellation and streaming still need a test input. Check dictation and wake-word behavior end to end on both systems.

### 2. Embedded pages on native Wayland

On Wayland, Wings automatically selects XWayland when it can connect to the X display and load WebKitGTK 4.1. Embedded pages require X11 or XWayland and a working WebKit sandbox. On Sway, XWayland text was softer at 150% and pixelated at 200%. Set `WINGS_NATIVE_WAYLAND=1` for sharp native chat without embedded pages.

Settings, Inbox, Library, Market, focus and idle eviction were tested in a Linux VM. GNOME, KDE, a physical graphics card, input methods and the online Market catalog were not verified.

### 7. Windows signing and MSIX

Unsigned, per-user Inno Setup 6 installation, upgrade and removal were tested on Windows 11 x64 with the bundled pages. User settings and the dictionary survived removal. Signing needs a trusted signing identity. MSIX packaging is deferred. Windows device tools do not require a bundled `node.exe` at this pin.

### 25. Linux spelling dictionaries

Spelling suggestions require Enchant 2, Hunspell or Aspell and an installed dictionary. Wings does not bundle a dictionary. With the providers hidden in a test, chat still worked but there were no suggestions.

### 27. Native notifications and embedded focus

Check notification action callbacks and DOM window focus in the macOS webview. Focus events were observed in WebView2 and WebKitGTK, and inline preview messages reached the Windows InPrivate handler. These checks did not exercise a real vault account. See item 1 for audio.

## Native UI and playback

### 5. Window zoom

`Window::set_rem_size` scales `rems()` but not fixed `px()` dimensions. Native controls and text that use fixed sizes do not all follow zoom. Convert those sizes and test multiple zoom levels.

### 13. Detached pet window and page backend switches

Wings has no detached `petOverlay` window. The page bridge deliberately omits `setProfileBackend`, `confirmSetProfileBackend`, `clearProfileBackend` and `confirmClearProfileBackend`. Pages and plugins cannot change an agent’s backend through those APIs.

### 15. Duplicate pause messages

`crates/wings-protocol/src/core/detached_hold_state.rs` still defines nine pause and progress strings locally. Their English text matches the generated `composer.worker*` entries in `wings-i18n`, but changes to the catalog will not update the local copies.

### 16. Layout editor and HUD commands

Wings has no layout editor or floating HUD window. The editor belongs in View and the command palette (`layout.editMode`, `layout.reset`). The HUD uses the desktop host, not a built-in palette entry. View and the palette toggle the embedded gateway terminal; the local sidebar launcher is separate.

### 17. Split chats and surface-specific shortcuts

Wings shows one chat at a time per window, with a single tab strip. It does not yet compose independent chat panes. `layout.editMode` (Mod+Shift+backslash), `view.toggleHud` (Mod+Shift+H) and `hud.snapToPointer` need their respective surfaces. `view.cycleSidebarGrouping` has no default chord and no native grouping implementation. Worktree, review, history, browser, terminal and pane-flip shortcuts already have handlers. Matching default bindings does not prove every platform’s keyboard behavior.

### 19. MP3 speech fallback

Speech playback uses PCM over `WS /api/audio/speak-stream`. Using `POST /api/audio/speak` as a fallback requires approval for an MP3 decoder dependency.

### 35. Previews of delivered and changed files

Delivered documents and plain file links open beside the chat, or in a sheet in narrow windows. Download uses that chat’s gateway and asks where to save; files on this computer offer the file manager instead. PDF and Office files have no native renderer and can be saved or revealed. HTML is shown as source.

A changed-file row opens its own Git diff, its read-only tool changes or the file in Files. Review keeps the turn’s files together across repositories.

### 36. Subagent counts in the sidebar

Sidebar rows show the number of running subagents while the chat works. Agents without an open connection, and most chats on other machines, show Working without a number.

## Intentionally held or outside the client’s scope

### 11. Gateway events

Wings does not show `tool.output_risk` or `session.resume_progress`. They occur in the terminal gateway code, not as named events in the pinned desktop gateway authority. Revisit if the desktop event contract changes.

### 20. Relay and HTTP methods

The pinned desktop UI has no callers for `bot_relay.cancel` or `bot_relay.settle`. Wings does not send them. `HttpProxyClient` does not offer `HEAD`. Ordinary requests have a 30-second timeout and a 4 MiB body limit, with separate limits for file operations. Extend these only for a concrete caller.

### 22. Operator commands and session aliases

The desktop UI does not need the replication commands `groups.promote`, `groups.demote`, `groups.replicate` or `groups.replica_state`, or the session aliases `session.activate`, `session.branch_stored`, `session.branch_whole`, `session.close` and `session.delete`.

### 23. Advanced key settings

The embedded Settings page owns `desktop.settings.keys.show_advanced`. Native controls do not read or change it.

### 28. Syntax highlighting

Dark-mode string literals in fenced code keep their full opacity (`fade_out == None`). Revisit only if the reference theme changes or the visual baselines are updated.

### 30. Numeric icon badge

Wings does not put an unread number on the dock or taskbar icon. The pinned desktop client has no numeric badge contract.

### 31. Windows Python updater

Wings does not bundle a gateway. Updating a bundled Python runtime is outside the client’s scope.

### 32. Lost-turn settlement

The server settles interrupted turns. Wings displays `failed_turn`; it does not run its own recovery process.
