# HUD: design note (not built)

**What it is on main (`fefaa46`).** A transparent, frameless, always-on-top window that shows only the composer, with the reply under it. It is a second full app window with its own gateway connection, not a small helper. It stays usable while another app is in front. Sources: `src/app/hud/`, `electron/hud*.ts`, about 3,100 lines without tests.

**Why it is not a larger Quick Entry.** Quick Entry (`quick_entry.rs`) is one line that closes after sending. The HUD needs the real composer (files, slash commands, queue, voice, model) and the real transcript.

## Proposed shape

One new window type that holds a `WingsWorkspace` in a `hud` layout. It draws the existing composer and transcript and leaves out the sidebar, tabs and right panel. It uses the one gateway client the other windows share, so opening it downloads nothing new: the chat is already loaded, and `focus_displayed_view_guard` already lets two windows show different chats.

| Part | How | Size |
|---|---|---|
| Window: 620 x 320, transparent, always on top, 72 px above the bottom, remembers its place | GPUI `WindowKind::PopUp`, a file beside `window_bounds.rs` | Medium |
| Layout: composer on top, transcript below, no other chrome | New layout branch in `workspace.rs` and `frame.rs` | Medium |
| Transcript shows during a turn or while typing, then fades after 1.1 s | Timer in the HUD view, no gateway reads | Small |
| Hand the current chat and draft over and back | Existing draft store and view guards | Medium |
| Clicks pass through the empty area | Native per platform: `setIgnoresMouseEvents`, `WS_EX_TRANSPARENT`; not possible on X11 | Large |
| Blurred background | Native per platform | Medium |
| Steps back over a fullscreen game | Reads other apps' windows; Windows and macOS only | Medium |
| Double-tap a modifier key to open | Global key listener; needs a macOS permission | Large |

Order: window, layout, fade and hand-over first. That is a useful HUD without the last four rows.

**Open question.** Whether GPUI keeps a pop-up window above fullscreen apps on macOS. Test that before anything else, because it decides whether the window can be GPUI's own.

Until then `hud` and `hudModifier` stay missing from the bridge, so the page hides their settings.
