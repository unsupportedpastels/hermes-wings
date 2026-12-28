# Plugin host runtime

The page that runs Hermes desktop plugins in Wings. `build.mjs` bundles it from the Desktop sources
and writes `runtime.js` and `runtime.css` to
`crates/wings-webview/src/embed/plugin_host_assets/`. Those two files are checked in and are never
edited by hand.

## Why a separate runtime

Desktop's compiled bundle starts the whole app, so its plugin loader cannot be used alone. This
runtime takes Desktop's own `contrib/` registry and loader, React, and the parts of the SDK that work
without the app. `src/` holds the native channel and the replacements for app stores;
`shims.json` maps the Desktop modules they stand in for.

## Rebuild

    node tools/plugin-host-runtime/build.mjs \
      --desktop <hermes-agent>/apps/desktop \
      --modules <directory whose node_modules has Desktop's dependencies> \
      --esbuild <path to esbuild/lib/main.js>

`--check` compares with the checked-in files instead of writing them. `sdk-coverage.json` lists which
of Desktop's SDK exports exist here. Run it after every Desktop SDK change.

## Test

    node tools/test_plugin_host.mjs --playwright <path to a playwright package>

The header of that file lists the environment variables for WebKit, a real plugin file, and the chat
overlay module.

## Life of the document

- Native looks at the plugin folder after the window opens. With no plugin that may be on, no web view
  is created. A new file counts as "may be on", because only running it reveals its id and default.
- One document exists per app, in the window that started it. Another open window takes over when that
  one closes. It is not the settings page's web view and the idle timer does not touch it.
- On macOS the document lives in the transparent layer above the chat. For a plugin's own page the
  layer takes the page's place on screen, accepts every click there, and the page paints itself
  opaque. Elsewhere it is an ordinary web view that is only shown for pages.
- It is pinged every 20 seconds. When it stops answering it is replaced, with a longer wait each time,
  and given up after repeated failures.
- When it ends, everything its plugins contributed leaves the native UI.
- **A plugin never runs twice.** While this document runs, the settings page's loader receives a
  stand-in for each plugin: its name, on/off state, load error and shortcuts, and none of its code.

## Closed and replaced

The page is closed when its plugins only add settings pages, and opened again for the time such a page is shown.
`src/quiet.ts` decides that from what it sees, 30 seconds after the last change: no other contribution, no gateway event
listener, and nothing in `src/pending.ts`, which notes every timer, request, listener, socket or observer started with
plugin code on the call stack. Any doubt keeps the page. Native remembers the finding per plugin file in
`plugin-host.json`, together with the saved plugin data, settings, gateway and profile it was made under; if any of them
differs, the plugins run again and messages wait until their handlers are known.

The settings page lists the pages plugins register, with stand-ins that draw nothing of the plugin. Opening one leads
to the full page here (`plugin_host_settings.rs`), and leaving it leads back to its row in the settings.

A plugin that is switched off stops at once, but its code and pictures stay in the page. So native asks the page to
`leave`, which saves and waits for half-typed text, and then starts a new one. That waits while a message is with a
handler or a plugin page is open. Messages sent meanwhile are held until the new page is ready.

## Out of sight

While nothing of this page is on screen (a dialog or menu above the chat, another chat without an
overlay, a plugin page closed, a minimized window) `frames.ts` turns `requestAnimationFrame` down to
one frame a second and pauses CSS motion. Frames never stop completely, so a message handler that
waits for one still answers. Timers and messages are not touched. The overlay module also moves its
layer out of the viewport, so an overlay's own `IntersectionObserver` tells it to stop drawing.

## Sending a message

`wings-protocol/src/core/send_gate.rs` holds every message until the handlers of
`composer.middleware` have answered. There is no time limit. The message is shown above the composer
as "Sending…" with a Cancel button, and the composer is free for the next one.

- While plugins are still starting, messages wait until it is known whether a handler exists.
- Without a handler nothing is asked and nothing waits.
- If the page crashes or stops answering, the messages it was asked about return to the user unsent.
  If it cannot be restarted, sending stays refused until a plugin choice changes, unless its plugins
  had no handler.
- A queued message is asked about when it is its turn, with its final text. An edit after that asks
  again. When a handler cancels it, it stays and the queue pauses; Desktop retries three times first.
- Where the gateway owns the queue it sends by itself, so the message passes the handlers before it is
  handed over, as on Desktop, and an edit there passes them again.
- Steering passes the handlers too. Desktop does not do this.

## What plugins can use

`support.json` holds this list; the build fails when Desktop has an area or `host` member it does
not name, and copies the states to `sdk-coverage.json`.

| Area | State | Notes |
|---|---|---|
| `composer.attachments` | works | rows in the Attach menu; `insertText` goes to the window that was clicked |
| `composer.middleware` | works | see above |
| `keybinds` | works | native shortcuts win; the first plugin keeps a shared combination |
| `palette` | works | label, detail, keywords, run |
| `routes` | works | drawn by this document, in the window that owns it |
| `sidebar.nav` | works | native rows |
| `sidebarNav.prefs` | works | order and hiding of the rail's movable rows |
| `chat.empty` | partly | a title and one line; no button |
| `chat.overlay` | partly | macOS only: drawn in the transparent layer above the chat |
| `composer.top` | partly | one line of text with at most one click |
| `modelMenu.row` | partly | a text icon and a text badge; React icons are not drawn |
| `sessionRow.leading`, `sessionRow.trailing` | partly | a short text or a colored dot, for the first 200 rows |
| `settings.plugins` | partly | listed in Settings and the command palette; the full page opens in the main area |
| `themes` | partly | picked from the command palette, not listed on the Appearance page |
| `titleBar.left`, `titleBar.center`, `titleBar.right`, `statusBar.left`, `statusBar.right` | partly | text, icon and click |
| `panes`, `layouts`, `appearance.extra`, `composer.leading`, `composer.actions`, `composer.bottom`, `composer.underside`, `composer.microActions`, `composer.atCompletions`, `composer.modelPill`, `composer.contextMenu`, `chat.header.identity`, `sidebar.profileGroup.header`, `workspace.pageHeader`, `kanban.card.badges`, `transcript.directives`, `transcript.toolMedia` | not supported |  |

For items inside native rows and chats, native tells this page which chats, rows and models are on
screen (`views`), the page mounts the plugin's component for each out of sight, and only plain data
comes back. Fields, pictures or several buttons cannot be drawn that way.

| `host` member | State | Notes |
|---|---|---|
| `activeConnectionId`, `composer`, `connections`, `logs`, `navigate`, `newChat`, `notify`, `notifyError`, `onEvent`, `request`, `sessions`, `settings`, `spellcheck`, `status` | works |  |
| `openSession` | partly | session and profile; other options are ignored |
| `requestProfile`, `listPersistedSessions`, `agents` | partly | active gateway only |
| `state` | partly | values about workspaces and other owners stay empty; `focusedUsage` has no `plan_gauge` |
| `clearProfileBackend`, `completeMcpOAuth`, `deleteProfile`, `dropLeftoverProfilePrefs`, `ensureAgent`, `focusOpenWorkspaceSession`, `i18n`, `openWorkspace`, `pluginDecisions`, `prepareUserOpen`, `profileBackendFeatures`, `profileRoutes`, `profiles`, `restartGateway`, `retainProfile`, `revealPane`, `setPersistedSessionHidden`, `setProfileBackend`, `setWorkspaceOwnerLabel`, `setWorkspaceScope`, `skills`, `toggleOverviewPane`, `toolsets`, `undismissPane` | not supported |  |
| `getGateway` | not supported | always null |
| `paneVisibility` | not supported | always hidden |
| `relayOwnerId` | not supported | always empty |
| `retainProfileSocket`, `traceIdentityChange`, `warmAgent`, `warmProfile` | not supported | does nothing |
| `servedByHermesCloud` | not supported | always false |

A plugin that uses an unsupported area still loads; the area is named once in the app log. A plugin
that imports an SDK name Wings lacks is refused, and the message names the export. Other plugins are
not affected.
