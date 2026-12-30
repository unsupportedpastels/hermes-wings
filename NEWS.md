# What's new in Hermes Wings

Newest first. Add a new numbered section when publishing changes under `crates/`.

## Update 8 — 2026-12-30

- You can now open the layout editor from the View menu, from the command palette, or by pressing Cmd+Shift+\ on macOS (Ctrl+Shift+\ on Windows and Linux).
- The floating Layouts card can be dragged around to switch between Simple and Advanced modes, show or hide the chats sidebar, right panel, and status bar, flip sidebar sides, pick a built-in layout, or save and delete your own templates.
- Choose New grid layout to split, merge, and resize zones on a grid canvas and apply the arrangement to your open chats; interlocking layouts that cannot be made from nested splits are flagged before saving.
- Press Reset in the Layouts card or run Reset layout from the command palette to collapse splits back to one pane and restore default panel visibility and widths without closing your chats or losing drafts.
- Narrow trailing split panes keep their tab names readable by placing Windows window buttons in a dedicated band above split headers and moving sidebar and overview toggles into the View menu when a trailing pane is narrow.
- Restarting with tabs from multiple agents brings back the chat that was in front instead of switching to the start agent's last chat, unless you chose another chat while connecting.

## Update 7 — 2026-12-30

- The update window now tells you what is new in plain words; the technical list is one click away under Show all changes.
- It also shows how many changes there are, has a visible scroll bar, and follows your zoom setting while it is open.
- An update that reuses files from the last one needs less free disk space; if there is not enough, Wings tells you how much is free, how much is needed and where.
- When Hermes is slow or the connection drops, attachments, handoffs, group chats, renames and other actions now say so in plain words, and tell you when it is not known whether something was done.

## Update 6 — 2026-12-30

- You can now open multiple chats side by side or stacked in the same window.
- Drag any tab or chat from the list to an edge of the window, or right-click New chat and choose Open in split, then drag the divider to resize panes.
- Press Cmd+Shift+H on macOS (or Ctrl+Shift+H on Windows and Linux) to open a compact floating HUD for your active chat over other apps; Escape keeps it open, and pressing the shortcut again returns to your window.
- Unfinished drafts across split panes and the HUD are saved when you close the last window, quit, or restart for an update, and update or quit prompts no longer hide behind the HUD.
- Notice banners such as "Couldn't go to that message" clear per pane instead of sticking when you click elsewhere in that pane.
- Closing a pane or clicking a chat keeps the cursor ready to type in the message box.

## Update 5 — 2026-12-30

- Hermes Wings now checks for public updates automatically and lets you download, build, and install them from a native update window.
- Before building, the update window shows the required free disk space, explains that building can take 20 minutes or longer, and lets you keep working until you choose to restart.
- Restarting for an update saves your open tabs and drafts first, warns about active chats, unsaved file edits, or running terminals, and keeps your previous copy of the app as a backup.
- Failed update checks stay separate from build errors and retry automatically, while build failures leave your installed app unchanged and offer Open log for details.
- The update window scales with your interface zoom setting.

## Update 4 — 2026-12-30

- Closing the last window now saves your open tabs, pinned chats, drafts, and window size so they return when you reopen Hermes Wings.
- Reopening a window while the app is still running restores your saved tabs and pins.
- Disconnecting and reconnecting to the same server no longer clears your saved tabs.

## Update 3 — 2026-12-30

- The Files panel now lists files inside linked or aliased folders and keeps track of their changes.
- The subagents tray above the message box clears finished tasks right away instead of waiting for the next background refresh.
- Timeline jump notices now clear when you click another marker, reach the message, or switch chats.
- Jumping to the last message from a quote reply with multiple agents scrolls all the way to the bottom.

## Update 2 — 2026-12-30

- You can now read recent messages and start typing right away while a chat finishes opening.
- A message you send while opening waits for that chat, sends once, and can be taken back with Stop; switching to another agent or machine pauses it for review.
- An open file preview stays open when the chat finishes loading its folder.
- When Hermes is slow to send the model list, the picker keeps your last known list with a note that it may be out of date and lets you pick a model or try again.
- When no model list has arrived yet, the picker tells you plainly, shows the model in use, and offers Try again.
- Clicking a timeline marker now finds the message even after a chat has been compacted, or tells you plainly if it cannot be reached; switching chats no longer carries an older jump over.

## Update 1 — 2026-12-29

- Files your agent delivers now open beside the chat.
- You can download delivered files from that chat's own machine, and Hide takes you back to what you had open.
- Click a changed file to see its own changes, even if it is in another repository, already committed, or outside any repository.
- The sidebar shows how many subagents are running while a chat works.
- Subagent rows are compact and show the branch each one works on.
- On Windows, Open containing folder works for more paths, and one link that fails to open no longer stops the next ones.
