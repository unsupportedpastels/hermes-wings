#!/usr/bin/env python3
"""Deterministic design-system code generator for Wings.

Extracts Portal CSS tokens, exact Desktop SVG icons, exact English i18n strings
(with the Portal redesign wording overlay and redesign copy namespaces), and
font/brand-asset manifests directly from Hermes Desktop (`apps/desktop`).

Uses Python 3 stdlib only, plus an optional read-only `node` + `esbuild`
invocation to evaluate TypeScript i18n modules cleanly without writing inside
the upstream Desktop checkout.

Usage:
    python3 tools/gen_design.py --out /path/to/out_root
    python3 tools/gen_design.py --write
    python3 tools/gen_design.py --ref 584faae --write
    python3 tools/gen_design.py --check [--out /path/to/out_root | --write]
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import difflib
import fnmatch
import hashlib
import json
import math
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import xml.etree.ElementTree as ET
from decimal import Decimal
from pathlib import Path
from typing import Any, Iterator

import gen_themes

DEFAULT_DESKTOP = Path.home() / ".hermes" / "hermes-agent" / "apps" / "desktop"
PORTAL_ACCENTS: tuple[str, ...] = (
    "blue",
    "violet",
    "pink",
    "red",
    "orange",
    "yellow",
    "green",
    "cyan",
)
BUILTIN_CUSTOM_SKINS: tuple[str, ...] = ("noir", "mono")
REM_PX = 16.0

# ---------------------------------------------------------------------------
# Built-in starter icon set (verified against apps/desktop/src/)
# ---------------------------------------------------------------------------
# Every Portal UI icon cites the exact component and mapping in
# apps/desktop/src/lib/pixel-icons.ts or pixel-icon-registry.ts.

STARTER_ICONS: tuple[dict[str, str], ...] = (
    # Brand / Hermes logo marks
    {
        "name": "hermes-wing",
        "variant": "HermesWing",
        "source": "file",
        "icon": "src/assets/catalog-wing-retro.svg",
        "usage": "Global nav rail Hermes wing badge (simplified-global-nav.tsx:16,244)",
    },
    {
        "name": "hermes-wing-mask",
        "variant": "HermesWingMask",
        "source": "file-luminance-cutout",
        "icon": "src/assets/catalog-wing-retro.svg",
        "usage": "Global nav rail Hermes wing monochrome alpha mask (portal-shell.css:399 mask-mode: luminance)",
    },
    {
        "name": "nous-girl-dark",
        "variant": "NousGirlDark",
        "source": "file",
        "icon": "../../assets/nous-girl-white.svg",
        "usage": "Brand mark for dark mode (scripts/generate_icons.py:10 -> public/nous-girl-dark.png)",
    },
    {
        "name": "nous-girl-light",
        "variant": "NousGirlLight",
        "source": "file",
        "icon": "../../assets/nous-girl-black.svg",
        "usage": "Brand mark for light mode (scripts/generate_icons.py:9 -> public/nous-girl.png)",
    },
    # Left nav rail (Portal)
    {
        "name": "chats",
        "variant": "Chats",
        "source": "pixelarticons",
        "icon": "message",
        "usage": "Left nav rail Chats (simplified-global-nav.tsx:839 codicon comment-discussion -> pixel-icons.ts:236)",
    },
    {
        "name": "bot",
        "variant": "Bot",
        "source": "file",
        "icon": "src/assets/figma-rail-robot.svg",
        "usage": "Left nav rail Agents (simplified-global-nav.tsx:849,910-915 12x12 grid robot)",
    },
    {
        "name": "agent-robot",
        "variant": "AgentRobot",
        "source": "file",
        "icon": "src/assets/figma-agent-robot.svg",
        "usage": "Agent tile robot mark (src/assets/figma-agent-robot.svg 20x20 grid)",
    },
    {
        "name": "robot",
        "variant": "Robot",
        "source": "pixelarticons",
        "icon": "robot",
        "usage": "General agent/robot codicon (pixel-icons.ts:184,300,376)",
    },
    {
        "name": "connections",
        "variant": "Connections",
        "source": "pixelarticons",
        "icon": "circle-square",
        "usage": "Left nav rail Connections (simplified-global-nav.tsx:864 codicon symbol-misc -> pixel-icons.ts:406)",
    },
    {
        "name": "plug",
        "variant": "Plug",
        "source": "pixelarticons",
        "icon": "plug",
        "usage": "Left nav rail Hermes Market (simplified-global-nav.tsx:874 codicon plug -> pixel-icons.ts:358)",
    },
    {
        "name": "files",
        "variant": "Files",
        "source": "pixelarticons",
        "icon": "file",
        "usage": "Left nav rail Library / Files tab (simplified-global-nav.tsx:885, controller.tsx:317 codicon files -> pixel-icons.ts:274)",
    },
    {
        "name": "file-text",
        "variant": "FileText",
        "source": "pixelarticons",
        "icon": "file-text",
        "usage": "Composer attach files/photos and file chip (portal-attach-menu.tsx:85, pixel-icons.ts:76)",
    },
    {
        "name": "date-time",
        "variant": "DateTime",
        "source": "pixelarticons",
        "icon": "date-time",
        "usage": "Scheduled job card (approval.tsx codicon watch -> pixel-icons.ts)",
    },
    {
        "name": "clock",
        "variant": "Clock",
        "source": "pixelarticons",
        "icon": "clock",
        "usage": "Left nav rail Routines (simplified-global-nav.tsx:896 codicon clock -> pixel-icons.ts:227)",
    },
    {
        "name": "inbox",
        "variant": "Inbox",
        "source": "pixelarticons",
        "icon": "inbox",
        "usage": "Left nav rail Inbox (inbox-nav-badge.tsx:15 codicon inbox -> pixel-icons.ts:301)",
    },
    {
        "name": "updates",
        "variant": "Updates",
        "source": "pixelarticons",
        "icon": "download",
        "usage": "Left nav rail update available (portal-update-row.tsx:18 codicon cloud-download -> pixel-icons.ts:231)",
    },
    {
        "name": "flag",
        "variant": "Flag",
        "source": "pixelarticons",
        "icon": "flag",
        "usage": "Goal title and loop end condition (session-control-goal.tsx:333 codicon flag -> pixel-icons.ts:276)",
    },
    {
        "name": "stop",
        "variant": "Stop",
        "source": "pixelarticons",
        "icon": "stop",
        "usage": "Stop a goal or loop (session-control-goal.tsx:129 codicon debug-stop -> pixel-icons.ts:251,404)",
    },
    {
        "name": "joystick",
        "variant": "Joystick",
        "source": "pixelarticons",
        "icon": "joystick",
        "usage": "Steer a queued message (queue-panel.tsx:283 SteeringWheel -> pixel-icons.ts:156)",
    },
    {
        "name": "comment",
        "variant": "Comment",
        "source": "pixelarticons",
        "icon": "comment",
        "usage": "Command palette chats (lib/icons.ts MessageCircle -> pixel-icons.ts comment)",
    },
    {
        "name": "algorithm",
        "variant": "Algorithm",
        "source": "pixelarticons",
        "icon": "algorithm",
        "usage": "Command palette memory graph (command-palette/index.tsx Starmap -> pixel-icons.ts algorithm)",
    },
    {
        "name": "sliders-horizontal",
        "variant": "SlidersHorizontal",
        "source": "pixelarticons",
        "icon": "sliders-horizontal",
        "usage": "Command palette interface mode (interface-mode-rows.ts SlidersHorizontal)",
    },
    {
        "name": "dock",
        "variant": "Dock",
        "source": "pixelarticons",
        "icon": "dock",
        "usage": "Command palette status bar toggle (contrib/controller.tsx PanelBottom -> pixel-icons.ts dock)",
    },
    {
        "name": "colors-swatch",
        "variant": "ColorsSwatch",
        "source": "pixelarticons",
        "icon": "colors-swatch",
        "usage": "Command palette themes (command-palette/index.tsx Palette -> pixel-icons.ts colors-swatch)",
    },
    {
        "name": "dog",
        "variant": "Dog",
        "source": "pixelarticons",
        "icon": "dog",
        "usage": "Command palette pets (command-palette/index.tsx PawPrint -> pixel-icons.ts dog)",
    },
    {
        "name": "coins",
        "variant": "Coins",
        "source": "pixelarticons",
        "icon": "coins",
        "usage": "Command palette usage and billing (settings-destinations.ts BarChart3 -> pixel-icons.ts coins)",
    },
    {
        "name": "box",
        "variant": "Box",
        "source": "pixelarticons",
        "icon": "box",
        "usage": "Command palette model settings (settings/constants.ts Box)",
    },
    {
        "name": "updates-sync",
        "variant": "UpdatesSync",
        "source": "pixelarticons",
        "icon": "refresh",
        "usage": "Left nav rail update installing/ready (portal-update-row.tsx:19-20 codicon sync/debug-restart -> pixel-icons.ts:249,408)",
    },
    {
        "name": "bell",
        "variant": "Bell",
        "source": "pixelarticons",
        "icon": "bell",
        "usage": "Rail notification bell (notification-tray.tsx:89 codicon bell -> pixel-icons.ts:196)",
    },
    {
        "name": "bell-ring",
        "variant": "BellRing",
        "source": "pixelarticons",
        "icon": "bell-ring",
        "usage": "Notification bell with unread dot (pixel-icons.ts:197 codicon bell-dot)",
    },
    {
        "name": "bell-off",
        "variant": "BellOff",
        "source": "pixelarticons",
        "icon": "bell-off",
        "usage": "Muted notification bell (pixel-icons.ts:198 codicon bell-slash)",
    },
    {
        "name": "settings",
        "variant": "Settings",
        "source": "pixelarticons",
        "icon": "settings-cog",
        "usage": "Left nav rail Settings (portal-settings-menu.tsx:48 codicon settings-gear -> pixel-icons.ts:392)",
    },
    {
        "name": "settings-agent",
        "variant": "SettingsAgent",
        "source": "pixelarticons",
        "icon": "settings-2",
        "usage": "Agent settings trigger (pixel-icons.ts:144,389 codicon settings)",
    },
    {
        "name": "skills",
        "variant": "Skills",
        "source": "pixelarticons",
        "icon": "zap",
        "usage": "Skills reference kind (reference-kinds.ts:107 codicon zap -> pixel-icons.ts:430)",
    },
    {
        "name": "sparkle",
        "variant": "Sparkle",
        "source": "pixelarticons",
        "icon": "sparkle",
        "usage": "Capability/skills banner (agent-capability.tsx:24 codicon sparkle -> pixel-icons.ts:399)",
    },
    # Sidebar & navigation
    {
        "name": "folder",
        "variant": "Folder",
        "source": "pixelarticons",
        "icon": "folder",
        "usage": "Project/folder rows (pixel-icons.ts:79,279,281)",
    },
    {
        "name": "folder-plus",
        "variant": "FolderPlus",
        "source": "pixelarticons",
        "icon": "folder-plus",
        "usage": "New folder/project (pixel-icons.ts:342 codicon new-folder)",
    },
    {
        "name": "book-open",
        "variant": "BookOpen",
        "source": "pixelarticons",
        "icon": "book-open",
        "usage": "Project/docs book icon (project-appearance.tsx:35, pixel-icons.ts:36,200 codicon book -> book-open)",
    },
    {
        "name": "layout",
        "variant": "Layout",
        "source": "pixelarticons",
        "icon": "layout",
        "usage": "Project/layout icon (pixel-icons.ts:124,310-311 codicon layout -> layout)",
    },
    # Remaining curated project picker icons (project-appearance.tsx:14-43)
    {
        "name": "notebook",
        "variant": "Notebook",
        "source": "pixelarticons",
        "icon": "notebook",
        "usage": "Project repo icon (project-appearance.tsx:16, pixel-icons.ts:119,374 codicon repo -> notebook)",
    },
    {
        "name": "test-tube",
        "variant": "TestTube",
        "source": "pixelarticons",
        "icon": "test-tube",
        "usage": "Project beaker icon (project-appearance.tsx:18, pixel-icons.ts:195 codicon beaker -> test-tube)",
    },
    {
        "name": "fire",
        "variant": "Fire",
        "source": "pixelarticons",
        "icon": "fire",
        "usage": "Project flame icon (project-appearance.tsx:19, pixel-icons.ts:78,277 codicon flame -> fire)",
    },
    {
        "name": "heart",
        "variant": "Heart",
        "source": "pixelarticons",
        "icon": "heart",
        "usage": "Project heart icon (project-appearance.tsx:21, pixel-icons.ts:297 codicon heart -> heart)",
    },
    {
        "name": "target",
        "variant": "Target",
        "source": "pixelarticons",
        "icon": "target",
        "usage": "Project target icon (project-appearance.tsx:23, pixel-icons.ts:410 codicon target -> target)",
    },
    {
        "name": "smartphone",
        "variant": "Smartphone",
        "source": "pixelarticons",
        "icon": "smartphone",
        "usage": "Project device-mobile icon (project-appearance.tsx:27, pixel-icons.ts:254 codicon device-mobile -> smartphone)",
    },
    {
        "name": "radio",
        "variant": "Radio",
        "source": "pixelarticons",
        "icon": "radio",
        "usage": "Project broadcast icon (project-appearance.tsx:31, pixel-icons.ts:203 codicon broadcast -> radio)",
    },
    {
        "name": "database",
        "variant": "Database",
        "source": "pixelarticons",
        "icon": "database",
        "usage": "Project database icon (project-appearance.tsx:33, pixel-icons.ts:66,243 codicon database -> database)",
    },
    {
        "name": "package",
        "variant": "Package",
        "source": "pixelarticons",
        "icon": "package",
        "usage": "Project package icon (project-appearance.tsx:34, pixel-icons.ts:120,349 codicon package -> package)",
    },
    {
        "name": "bug",
        "variant": "Bug",
        "source": "pixelarticons",
        "icon": "bug",
        "usage": "Project bug icon (project-appearance.tsx:37, pixel-icons.ts:41,205 codicon bug -> bug)",
    },
    {
        "name": "key",
        "variant": "Key",
        "source": "pixelarticons",
        "icon": "key",
        "usage": "Project key icon (project-appearance.tsx:39, pixel-icons.ts:91,307 codicon key -> key)",
    },
    {
        "name": "gift",
        "variant": "Gift",
        "source": "pixelarticons",
        "icon": "gift",
        "usage": "Project gift icon (project-appearance.tsx:40, pixel-icons.ts:284 codicon gift -> gift)",
    },
    {
        "name": "home",
        "variant": "Home",
        "source": "pixelarticons",
        "icon": "home",
        "usage": "Project home icon (project-appearance.tsx:42, pixel-icons.ts:299 codicon home -> home)",
    },
    {
        "name": "chevron-down",
        "variant": "ChevronDown",
        "source": "pixelarticons",
        "icon": "chevron-down",
        "usage": "Disclosure chevron down (pixel-icons.ts:46,211)",
    },
    {
        "name": "chevron-left",
        "variant": "ChevronLeft",
        "source": "pixelarticons",
        "icon": "chevron-left",
        "usage": "Chevron left (pixel-icons.ts:48,212)",
    },
    {
        "name": "chevron-right",
        "variant": "ChevronRight",
        "source": "pixelarticons",
        "icon": "chevron-right",
        "usage": "Chevron right (pixel-icons.ts:50,213)",
    },
    {
        "name": "chevron-up",
        "variant": "ChevronUp",
        "source": "pixelarticons",
        "icon": "chevron-up",
        "usage": "Chevron up (pixel-icons.ts:52,214)",
    },
    {
        "name": "plus",
        "variant": "Plus",
        "source": "pixelarticons",
        "icon": "plus",
        "usage": "Add / attach / new button (portal-attach-menu.tsx:76, pixel-icons.ts:133,183)",
    },
    {
        "name": "search",
        "variant": "Search",
        "source": "pixelarticons",
        "icon": "search",
        "usage": "Search trigger (simplified-global-nav.tsx:1005, pixel-icons.ts:141,384)",
    },
    {
        "name": "zoom-in",
        "variant": "ZoomIn",
        "source": "pixelarticons",
        "icon": "zoom-in",
        "usage": "Image lightbox zoom in (zoomable-image.tsx:10,301, icons.ts:293, pixel-icons.ts:172)",
    },
    {
        "name": "zoom-out",
        "variant": "ZoomOut",
        "source": "pixelarticons",
        "icon": "zoom-out",
        "usage": "Image lightbox zoom out (zoomable-image.tsx:10,290, icons.ts:294, pixel-icons.ts:173)",
    },
    {
        "name": "close",
        "variant": "Close",
        "source": "pixelarticons",
        "icon": "close",
        "usage": "Close / dismiss / window close (pixel-icons.ts:168,216,228,429)",
    },
    {
        "name": "check",
        "variant": "Check",
        "source": "pixelarticons",
        "icon": "check",
        "usage": "Selected / complete check (pixel-icons.ts:43,208)",
    },
    {
        "name": "check-double",
        "variant": "CheckDouble",
        "source": "pixelarticons",
        "icon": "check-double",
        "usage": "Mark all read (portal-sidebar-head.tsx:104, pixel-icons.ts:209)",
    },
    {
        "name": "checkbox-on",
        "variant": "CheckboxOn",
        "source": "pixelarticons",
        "icon": "checkbox-on",
        "usage": "Checked circle / verified (pixel-icons.ts:44,210,351)",
    },
    {
        "name": "pen-square",
        "variant": "PenSquare",
        "source": "pixelarticons",
        "icon": "pen-square",
        "usage": "New session/chat button (pixel-icons.ts:343 codicon new-session)",
    },
    {
        "name": "message-plus",
        "variant": "MessagePlus",
        "source": "pixelarticons-inline",
        "icon": "message-plus",
        "usage": "New group chat (pixel-icon-registry.ts:214)",
    },
    {
        "name": "mail",
        "variant": "Mail",
        "source": "pixelarticons",
        "icon": "mail",
        "usage": "Sidebar chat context menu Mark as unread (session-actions-menu.tsx:677 codicon mail -> pixel-icons.ts:331)",
    },
    {
        "name": "mail-open",
        "variant": "MailOpen",
        "source": "pixelarticons",
        "icon": "mail-open",
        "usage": "Sidebar chat context menu Mark as read (session-actions-menu.tsx:677 codicon mail-read -> pixel-icons.ts:332)",
    },
    {
        "name": "circle-outline",
        "variant": "CircleOutline",
        "source": "pixelarticons",
        "icon": "circle",
        "usage": "New chat picker blank-chat tile (simplified-new-session.tsx:328 codicon circle-outline -> pixel-icons.ts:222)",
    },
    {
        "name": "pin",
        "variant": "Pin",
        "source": "pixelarticons",
        "icon": "map-pin",
        "usage": "Pinned chat row (pixel-icons.ts:130,354-355)",
    },
    {
        "name": "more-horizontal",
        "variant": "MoreHorizontal",
        "source": "pixelarticons",
        "icon": "more-horizontal",
        "usage": "Overflow ellipsis menu (pixel-icons.ts:115,263)",
    },
    {
        "name": "more-vertical",
        "variant": "MoreVertical",
        "source": "pixelarticons",
        "icon": "more-vertical",
        "usage": "Vertical menu / gripper (pixel-icons.ts:117,296)",
    },
    {
        "name": "filter",
        "variant": "Filter",
        "source": "pixelarticons",
        "icon": "filter",
        "usage": "Filter menu (pixel-icons.ts:77,275)",
    },
    {
        "name": "archive",
        "variant": "Archive",
        "source": "pixelarticons",
        "icon": "archive",
        "usage": "Archive session (pixel-icons.ts:25,186)",
    },
    {
        "name": "trash",
        "variant": "Trash",
        "source": "pixelarticons",
        "icon": "trash",
        "usage": "Delete item (pixel-icons.ts:160,417)",
    },
    {
        "name": "pencil",
        "variant": "Pencil",
        "source": "pixelarticons",
        "icon": "pencil",
        "usage": "Rename / edit (pixel-icons.ts:127,262)",
    },
    {
        "name": "eye",
        "variant": "Eye",
        "source": "pixelarticons",
        "icon": "eye",
        "usage": "Show / preview (pixel-icons.ts:73,269)",
    },
    {
        "name": "eye-off",
        "variant": "EyeOff",
        "source": "pixelarticons",
        "icon": "eye-off",
        "usage": "Hide agent/secret (pixel-icons.ts:74,270)",
    },
    {
        "name": "server",
        "variant": "Server",
        "source": "pixelarticons",
        "icon": "server",
        "usage": "Gateway / machine row (pixel-icons.ts:80,387)",
    },
    {
        "name": "monitor",
        "variant": "Monitor",
        "source": "pixelarticons",
        "icon": "monitor",
        "usage": "Desktop device (pixel-icons.ts:112,253)",
    },
    {
        "name": "cloud",
        "variant": "Cloud",
        "source": "pixelarticons",
        "icon": "cloud",
        "usage": "Cloud machine (pixel-icons.ts:57,230)",
    },
    {
        "name": "sidebar-left",
        "variant": "SidebarLeft",
        "source": "pixelarticons",
        "icon": "arrow-bar-left",
        "usage": "Collapse left sidebar (pixel-icons.ts:28,312)",
    },
    {
        "name": "sidebar-left-off",
        "variant": "SidebarLeftOff",
        "source": "pixelarticons",
        "icon": "arrow-bar-right",
        "usage": "Expand left sidebar (pixel-icons.ts:314)",
    },
    {
        "name": "sidebar-right",
        "variant": "SidebarRight",
        "source": "pixelarticons-inline",
        "icon": "sidebar-right",
        "usage": "Toggle right panel (pixel-icon-registry.ts:196, pixel-icons.ts:315)",
    },
    {
        "name": "corner-down-right",
        "variant": "CornerDownRight",
        "source": "pixelarticons",
        "icon": "corner-down-right",
        "usage": "Branched chat indicator (pixel-icons.ts:63)",
    },
    {
        "name": "arrow-left",
        "variant": "ArrowLeft",
        "source": "pixelarticons",
        "icon": "arrow-left",
        "usage": "History back (pixel-icons.ts:188)",
    },
    {
        "name": "arrow-right",
        "variant": "ArrowRight",
        "source": "pixelarticons",
        "icon": "arrow-right",
        "usage": "History forward (pixel-icons.ts:189)",
    },
    {
        "name": "arrow-down",
        "variant": "ArrowDown",
        "source": "pixelarticons",
        "icon": "arrow-down",
        "usage": "Scroll to bottom / arrow down (pixel-icons.ts:187)",
    },
    {
        "name": "status-bar-toggle",
        "variant": "StatusBarToggle",
        "source": "file",
        "icon": "src/assets/portal-status-bar-toggle.svg",
        "usage": "Status bar footer toggle (src/assets/portal-status-bar-toggle.svg)",
    },
    {
        "name": "hash",
        "variant": "Hash",
        "source": "pixelarticons",
        "icon": "hash",
        "usage": "Status-bar version pill icon (use-statusbar-items.tsx:133, pixel-icons.ts:86)",
    },
    # Composer
    {
        "name": "paperclip",
        "variant": "Paperclip",
        "source": "pixelarticons",
        "icon": "attachment",
        "usage": "Attach paperclip glyph (pixel-icons.ts:194 codicon attach -> attachment)",
    },
    {
        "name": "mic",
        "variant": "Mic",
        "source": "pixelarticons",
        "icon": "mic",
        "usage": "Composer dictation mic (portal-mic-button.tsx:56, pixel-icons.ts:110)",
    },
    {
        "name": "mic-off",
        "variant": "MicOff",
        "source": "pixelarticons",
        "icon": "mic-off",
        "usage": "Muted mic (pixel-icons.ts:111,338)",
    },
    {
        "name": "send",
        "variant": "Send",
        "source": "pixelarticons",
        "icon": "arrow-up",
        "usage": "Portal composer send CTA (portal-actions.tsx:126 codicon arrow-up -> pixel-icons.ts:192)",
    },
    {
        "name": "send-plane",
        "variant": "SendPlane",
        "source": "pixelarticons",
        "icon": "send",
        "usage": "Send alias glyph (pixel-icons.ts:143,386)",
    },
    {
        "name": "stop-solid",
        "variant": "StopSolid",
        "source": "pixelarticons-inline",
        "icon": "stop-solid",
        "usage": "Composer stop streaming button (pixel-icon-registry.ts:294, portal-actions.tsx:108)",
    },
    {
        "name": "audio-waveform",
        "variant": "AudioWaveform",
        "source": "pixelarticons",
        "icon": "audio-waveform",
        "usage": "Talk to Hermes voice button (portal-actions.tsx:148, pixel-icons.ts:33)",
    },
    {
        "name": "cpu",
        "variant": "Cpu",
        "source": "pixelarticons",
        "icon": "cpu",
        "usage": "Composer More menu Change model row (portal-more-menu.tsx:92 codicon chip -> pixel-icons.ts:215, pixel-icon-registry.ts:65,374)",
    },
    {
        "name": "headphone",
        "variant": "Headphone",
        "source": "pixelarticons",
        "icon": "headphone",
        "usage": "Composer More menu Wake word active row (portal-more-menu.tsx:121 Ear -> pixel-icons.ts:68, pixel-icon-registry.ts:96,405)",
    },
    {
        "name": "volume-2",
        "variant": "Volume2",
        "source": "pixelarticons",
        "icon": "volume-2",
        "usage": "Composer More menu Read replies aloud active row (portal-more-menu.tsx:146 Volume2 -> pixel-icons.ts:163, pixel-icon-registry.ts:186,499)",
    },
    {
        "name": "volume-x",
        "variant": "VolumeX",
        "source": "pixelarticons",
        "icon": "volume-x",
        "usage": "Composer More menu Wake word idle and Read replies aloud muted rows (portal-more-menu.tsx:121,146 EarOff/VolumeX -> pixel-icons.ts:69,165, pixel-icon-registry.ts:187,500)",
    },
    {
        "name": "layers",
        "variant": "Layers",
        "source": "pixelarticons",
        "icon": "section-copy",
        "usage": "Queue message while busy (portal-actions.tsx:92 Layers3 -> pixel-icons.ts:92)",
    },
    {
        "name": "link",
        "variant": "Link",
        "source": "pixelarticons",
        "icon": "link",
        "usage": "Attach link menu item (portal-attach-menu.tsx:89, pixel-icons.ts:94)",
    },
    {
        "name": "globe",
        "variant": "Globe",
        "source": "pixelarticons",
        "icon": "globe",
        "usage": "Web link row (chat-items-pane.tsx:126, pixel-icons.ts:85)",
    },
    {
        "name": "shield",
        "variant": "Shield",
        "source": "pixelarticons",
        "icon": "shield",
        "usage": "Approval mode pill (pixel-icons.ts:146-148)",
    },
    {
        "name": "power",
        "variant": "Power",
        "source": "pixelarticons",
        "icon": "power",
        "usage": "Approval mode off (pixel-icons.ts:134)",
    },
    {
        "name": "redo",
        "variant": "Redo",
        "source": "pixelarticons",
        "icon": "redo",
        "usage": "Steer live turn (portal-actions.tsx:72 codicon debug-step-over -> pixel-icons.ts:250)",
    },
    {
        "name": "corner-down-left",
        "variant": "CornerDownLeft",
        "source": "pixelarticons",
        "icon": "corner-down-left",
        "usage": "Return/newline glyph (pixel-icons.ts:62,344)",
    },
    {
        "name": "corner-up-left",
        "variant": "CornerUpLeft",
        "source": "pixelarticons",
        "icon": "corner-up-left",
        "usage": "Quote-reply glyph (reply-bar.tsx:37, user-reply-header.tsx:116,146 codicon reply -> pixel-icons.ts:373)",
    },
    {
        "name": "activity",
        "variant": "Activity",
        "source": "pixelarticons",
        "icon": "chart-line",
        "usage": "Plan-usage and system-resources status glyph (use-statusbar-items.tsx:841, system-resources-statusbar.tsx:148 Activity -> pixel-icons.ts:21)",
    },
    # Transcript & overview
    {
        "name": "grid-2x2-2",
        "variant": "Grid2x22",
        "source": "pixelarticons",
        "icon": "grid-2x2-2",
        "usage": "Overview tab / chat items button (pixel-icons.ts:93,242 dashboard -> grid-2x2-2, chat-items-button.tsx:30)",
    },
    {
        "name": "copy",
        "variant": "Copy",
        "source": "pixelarticons",
        "icon": "copy",
        "usage": "Copy text / code / path (pixel-icons.ts:60,239)",
    },
    {
        "name": "terminal",
        "variant": "Terminal",
        "source": "pixelarticons",
        "icon": "terminal",
        "usage": "Terminal tool / pane (pixel-icons.ts:159,412)",
    },
    {
        "name": "code",
        "variant": "Code",
        "source": "pixelarticons",
        "icon": "code",
        "usage": "Code artifact (overview-pane.tsx:67, pixel-icons.ts:233)",
    },
    {
        "name": "app-windows",
        "variant": "AppWindows",
        "source": "pixelarticons",
        "icon": "app-windows",
        "usage": "HTML artifact (overview-pane.tsx:68, pixel-icons.ts:341)",
    },
    {
        "name": "window-frame",
        "variant": "WindowFrame",
        "source": "pixelarticons",
        "icon": "window-frame",
        "usage": "New window (codicon empty-window -> pixel-icons.ts:264)",
    },
    {
        "name": "image",
        "variant": "Image",
        "source": "pixelarticons",
        "icon": "image",
        "usage": "SVG/image artifact (overview-pane.tsx:69, pixel-icons.ts:75,272)",
    },
    {
        "name": "external-link",
        "variant": "ExternalLink",
        "source": "pixelarticons",
        "icon": "external-link",
        "usage": "Open external link (chat-items-pane.tsx:129, pixel-icons.ts:72,321)",
    },
    {
        "name": "lightbulb",
        "variant": "Lightbulb",
        "source": "pixelarticons",
        "icon": "lightbulb",
        "usage": "Thinking block (pixel-icons.ts:40,414)",
    },
    {
        "name": "tools",
        "variant": "Tools",
        "source": "pixelarticons",
        "icon": "tools",
        "usage": "Tool call / build (pixel-icons.ts:167,416)",
    },
    {
        "name": "loader",
        "variant": "Loader",
        "source": "pixelarticons",
        "icon": "loader",
        "usage": "Loading spinner (pixel-icons.ts:97,328)",
    },
    {
        "name": "status-spinner",
        "variant": "StatusSpinner",
        "source": "portal-status-glyph",
        "icon": "spinner",
        "usage": "Portal working/stalled 90-degree arc spinner (portal-status-glyph.tsx:27-38)",
    },
    {
        "name": "status-orbit",
        "variant": "StatusOrbit",
        "source": "portal-status-glyph",
        "icon": "orbit",
        "usage": "Portal delegating/background dashed orbit ring (portal-status-glyph.tsx:42-61)",
    },
    {
        "name": "warning",
        "variant": "Warning",
        "source": "pixelarticons",
        "icon": "warning-diamond",
        "usage": "Warning alert (pixel-icons.ts:23,425)",
    },
    {
        "name": "error",
        "variant": "Error",
        "source": "pixelarticons",
        "icon": "square-alert",
        "usage": "Error card / alert (pixel-icons.ts:22,265)",
    },
    {
        "name": "info",
        "variant": "Info",
        "source": "pixelarticons",
        "icon": "circle-info",
        "usage": "Info / about (pixel-icons.ts:89,302)",
    },
    {
        "name": "circle-question",
        "variant": "CircleQuestion",
        "source": "pixelarticons",
        "icon": "circle-question",
        "usage": "Clarify / help question icon (fallback-model/index.ts:176, pixel-icons.ts:87,193,363)",
    },
    {
        "name": "git-branch",
        "variant": "GitBranch",
        "source": "pixelarticons",
        "icon": "git-branch",
        "usage": "Git branch / fork (pixel-icons.ts:81-84,285)",
    },
    {
        "name": "star",
        "variant": "Star",
        "source": "pixelarticons",
        "icon": "star",
        "usage": "Favorite outline (pixel-icons.ts:150,401)",
    },
    {
        "name": "star-filled",
        "variant": "StarFilled",
        "source": "pixelarticons-inline",
        "icon": "star-filled",
        "usage": "Favorite filled (pixel-icon-registry.ts:273, pixel-icons.ts:402)",
    },
    {
        "name": "bookmark",
        "variant": "Bookmark",
        "source": "pixelarticons",
        "icon": "bookmark",
        "usage": "Bookmark outline (pixel-icons.ts:37,201)",
    },
    {
        "name": "bookmark-filled",
        "variant": "BookmarkFilled",
        "source": "pixelarticons-inline",
        "icon": "bookmark-filled",
        "usage": "Bookmark filled (pixel-icon-registry.ts:233, pixel-icons.ts:38)",
    },
    {
        "name": "zap-filled",
        "variant": "ZapFilled",
        "source": "pixelarticons-inline",
        "icon": "zap-filled",
        "usage": "Active zap filled (pixel-icon-registry.ts:252, pixel-icons.ts:171)",
    },
    {
        "name": "sun",
        "variant": "Sun",
        "source": "pixelarticons",
        "icon": "sun",
        "usage": "Light theme (pixel-icons.ts:158)",
    },
    {
        "name": "moon",
        "variant": "Moon",
        "source": "pixelarticons",
        "icon": "moon",
        "usage": "Dark theme (pixel-icons.ts:114)",
    },
    {
        "name": "play",
        "variant": "Play",
        "source": "pixelarticons",
        "icon": "play",
        "usage": "Run / play (pixel-icons.ts:131,356)",
    },
    {
        "name": "pause",
        "variant": "Pause",
        "source": "pixelarticons",
        "icon": "pause",
        "usage": "Pause (pixel-icons.ts:125,248)",
    },
    {
        "name": "users",
        "variant": "Users",
        "source": "pixelarticons",
        "icon": "users",
        "usage": "Group chat / organization (pixel-icons.ts:162,347)",
    },
    {
        "name": "user",
        "variant": "User",
        "source": "pixelarticons",
        "icon": "user",
        "usage": "Account avatar (pixel-icons.ts:182)",
    },
    {
        "name": "lock",
        "variant": "Lock",
        "source": "pixelarticons",
        "icon": "lock",
        "usage": "Locked vault / secret (pixel-icons.ts:99,330)",
    },
    {
        "name": "unlock",
        "variant": "Unlock",
        "source": "pixelarticons",
        "icon": "unlock",
        "usage": "Unlocked vault (pixel-icons.ts:100,420)",
    },
    {
        "name": "upload",
        "variant": "Upload",
        "source": "pixelarticons",
        "icon": "upload",
        "usage": "Upload / export (pixel-icons.ts:161,232)",
    },
    {
        "name": "blocks",
        "variant": "Blocks",
        "source": "pixelarticons",
        "icon": "blocks",
        "usage": "Extensions / plugins (pixel-icons.ts:135,268)",
    },
    {
        "name": "library",
        "variant": "Library",
        "source": "pixelarticons",
        "icon": "library",
        "usage": "Library folder (pixel-icons.ts:280,318)",
    },
    {
        "name": "minus",
        "variant": "Minus",
        "source": "pixelarticons",
        "icon": "minus",
        "usage": "Window minimize / minus (pixel-icons.ts:218,241)",
    },
    {
        "name": "square",
        "variant": "Square",
        "source": "pixelarticons",
        "icon": "square",
        "usage": "Window maximize (pixel-icons.ts:217)",
    },
    # Added for Portal icon-parity sweep at 584faae (all from pixelarticons 2.4.2, MIT)
    {
        "name": "arrow-right-box",
        "variant": "ArrowRightBox",
        "source": "pixelarticons",
        "icon": "arrow-right-box",
        "usage": "Review diff renamed file (review/file-tree.tsx:70 codicon diff-renamed -> pixel-icons.ts:259)",
    },
    {
        "name": "arrows-horizontal",
        "variant": "ArrowsHorizontal",
        "source": "pixelarticons",
        "icon": "arrows-horizontal",
        "usage": "Right panel Review tab (portal-tab-overflow.tsx:319 codicon git-compare -> pixel-icons.ts:286)",
    },
    {
        "name": "bulletlist",
        "variant": "Bulletlist",
        "source": "pixelarticons",
        "icon": "bulletlist",
        "usage": "Review flat-list layout toggle (review/index.tsx:116 codicon list-flat -> pixel-icons.ts:323)",
    },
    {
        "name": "cancel",
        "variant": "Cancel",
        "source": "pixelarticons",
        "icon": "cancel",
        "usage": "Cancelled todo and clear-color/active-project rows (codicon circle-slash -> pixel-icons.ts:223)",
    },
    {
        "name": "clipboard",
        "variant": "Clipboard",
        "source": "pixelarticons",
        "icon": "clipboard",
        "usage": "Composer context menu Paste image (context-menu.tsx:87 Clipboard -> pixel-icons.ts:55)",
    },
    {
        "name": "copy-x",
        "variant": "CopyX",
        "source": "pixelarticons",
        "icon": "copy-x",
        "usage": "Tab context menu Close others (session-actions-menu.tsx:774 codicon close-all -> pixel-icons.ts:229)",
    },
    {
        "name": "credit-card",
        "variant": "CreditCard",
        "source": "pixelarticons",
        "icon": "credit-card",
        "usage": "Sidebar filter Cost ordering (portal-filter-menu.tsx:97 codicon credit-card -> pixel-icons.ts:240)",
    },
    {
        "name": "delete",
        "variant": "Delete",
        "source": "pixelarticons",
        "icon": "delete",
        "usage": "Tab context menu Close all (session-actions-menu.tsx:792 codicon clear-all -> pixel-icons.ts:225)",
    },
    {
        "name": "git-commit",
        "variant": "GitCommit",
        "source": "pixelarticons",
        "icon": "git-commit",
        "usage": "Composer @diff completion row (reference-kinds.ts:104 codicon diff -> pixel-icons.ts:255)",
    },
    {
        "name": "git-pull-request-px",
        "variant": "GitPullRequestPx",
        "source": "pixelarticons",
        "icon": "git-pull-request",
        "usage": "Review ship-bar PR action (review/ship-bar.tsx:171 codicon git-pull-request -> pixel-icons.ts:288)",
    },
    {
        "name": "menu",
        "variant": "Menu",
        "source": "pixelarticons",
        "icon": "menu",
        "usage": "Files panel collapse-all action (right-sidebar/index.tsx:237 codicon three-bars -> pixel-icons.ts:415)",
    },
    {
        "name": "message-text",
        "variant": "MessageText",
        "source": "pixelarticons",
        "icon": "message-text",
        "usage": "Composer Prompt snippets menu & dialog (context-menu.tsx:98,154 MessageSquareText -> pixel-icons.ts:109)",
    },
    {
        "name": "minus-box",
        "variant": "MinusBox",
        "source": "pixelarticons",
        "icon": "minus-box",
        "usage": "Review diff deleted file (review/file-tree.tsx:68 codicon diff-removed -> pixel-icons.ts:258)",
    },
    {
        "name": "plus-box",
        "variant": "PlusBox",
        "source": "pixelarticons",
        "icon": "plus-box",
        "usage": "Review diff added file & @staged completion (codicon diff-added -> pixel-icons.ts:256)",
    },
    {
        "name": "save",
        "variant": "Save",
        "source": "pixelarticons",
        "icon": "save",
        "usage": "Image context menu Save image as (app-context-menu.tsx:279 codicon save -> pixel-icons.ts:382)",
    },
    {
        "name": "smile",
        "variant": "Smile",
        "source": "pixelarticons",
        "icon": "smile",
        "usage": "Assistant message React button (assistant-message.tsx:1734 SmilePlusIcon -> pixel-icons.ts:152)",
    },
    {
        "name": "undo",
        "variant": "Undo",
        "source": "pixelarticons",
        "icon": "undo",
        "usage": "Restore checkpoint & Review discard actions (codicon discard -> pixel-icons.ts:260)",
    },
    # Classic-kept Tabler glyphs (KEEP_CLASSIC in pixel-icons.ts)
    {
        "name": "command",
        "variant": "Command",
        "source": "@tabler/icons-react",
        "icon": "IconCommand",
        "usage": "Command keycap (pixel-icons.ts:59 KEEP_CLASSIC, icons.ts:39)",
    },
    {
        "name": "shield-off",
        "variant": "ShieldOff",
        "source": "@tabler/icons-react",
        "icon": "IconShieldOff",
        "usage": "Shield off (pixel-icons.ts:149 KEEP_CLASSIC, icons.ts:117)",
    },
    {
        "name": "snowflake",
        "variant": "Snowflake",
        "source": "@tabler/icons-react",
        "icon": "IconSnowflake",
        "usage": "Prompt-cache cold status glyph (prompt-cache-statusbar.tsx:20 Snowflake -> pixel-icons.ts:153 KEEP_CLASSIC, icons.ts:118,274)",
    },
    # Direct @tabler/icons-react glyphs (github-pr-link.tsx & linear-issue-link.tsx; stroke={2})
    {
        "name": "git-merge",
        "variant": "GitMerge",
        "source": "@tabler/icons-react",
        "icon": "IconGitMerge",
        "usage": "GitHub PR merged state (github-pr-link.tsx:6,57)",
    },
    {
        "name": "git-pull-request",
        "variant": "GitPullRequest",
        "source": "@tabler/icons-react",
        "icon": "IconGitPullRequest",
        "usage": "GitHub PR open state and default chip glyph (github-pr-link.tsx:7,58,449)",
    },
    {
        "name": "git-pull-request-closed",
        "variant": "GitPullRequestClosed",
        "source": "@tabler/icons-react",
        "icon": "IconGitPullRequestClosed",
        "usage": "GitHub PR closed state (github-pr-link.tsx:8,55)",
    },
    {
        "name": "git-pull-request-draft",
        "variant": "GitPullRequestDraft",
        "source": "@tabler/icons-react",
        "icon": "IconGitPullRequestDraft",
        "usage": "GitHub PR draft state (github-pr-link.tsx:9,56)",
    },
    {
        "name": "circle-dashed",
        "variant": "CircleDashed",
        "source": "@tabler/icons-react",
        "icon": "IconCircleDashed",
        "usage": "Linear backlog and unloaded issue state (linear-issue-link.tsx:11,67,526)",
    },
    {
        "name": "circle-x",
        "variant": "CircleX",
        "source": "@tabler/icons-react",
        "icon": "IconCircleX",
        "usage": "Linear canceled issue state (linear-issue-link.tsx:13,68)",
    },
    {
        "name": "circle-check",
        "variant": "CircleCheck",
        "source": "@tabler/icons-react",
        "icon": "IconCircleCheck",
        "usage": "Linear completed issue state (linear-issue-link.tsx:10,69)",
    },
    {
        "name": "progress",
        "variant": "Progress",
        "source": "@tabler/icons-react",
        "icon": "IconProgress",
        "usage": "Linear started issue state (linear-issue-link.tsx:14,70)",
    },
    {
        "name": "circle-dot",
        "variant": "CircleDot",
        "source": "@tabler/icons-react",
        "icon": "IconCircleDot",
        "usage": "Linear triage issue state (linear-issue-link.tsx:12,71)",
    },
    {
        "name": "circle",
        "variant": "Circle",
        "source": "@tabler/icons-react",
        "icon": "IconCircle",
        "usage": "Linear unstarted issue state (linear-issue-link.tsx:9,72)",
    },
    {
        "name": "alert-square-rounded",
        "variant": "AlertSquareRounded",
        "source": "@tabler/icons-react",
        "icon": "IconAlertSquareRounded",
        "usage": "Linear priority 1 urgent (linear-issue-link.tsx:5,76)",
    },
    {
        "name": "antenna-bars-5",
        "variant": "AntennaBars5",
        "source": "@tabler/icons-react",
        "icon": "IconAntennaBars5",
        "usage": "Linear priority 2 high (linear-issue-link.tsx:8,77)",
    },
    {
        "name": "antenna-bars-4",
        "variant": "AntennaBars4",
        "source": "@tabler/icons-react",
        "icon": "IconAntennaBars4",
        "usage": "Linear priority 3 medium (linear-issue-link.tsx:7,78)",
    },
    {
        "name": "download",
        "variant": "Download",
        "source": "@tabler/icons-react",
        "icon": "IconDownload",
        "usage": "Export a report (report-export-menu.tsx:172,209)",
    },
    {
        "name": "arrow-back-up",
        "variant": "ArrowBackUp",
        "source": "@tabler/icons-react",
        "icon": "IconArrowBackUp",
        "usage": "Way back from a footnote; the character is an emoji in many system fonts",
    },
    # References in sent messages (reference-kinds.ts; Tabler outlines at stroke 2)
    {
        "name": "bolt",
        "variant": "Bolt",
        "source": "@tabler/icons-react",
        "icon": "IconBolt",
        "usage": "Skill reference in a sent message",
    },
    {
        "name": "folder-open",
        "variant": "FolderOpen",
        "source": "@tabler/icons-react",
        "icon": "IconFolderOpen",
        "usage": "Folder reference in a sent message",
    },
    {
        "name": "link-chain",
        "variant": "LinkChain",
        "source": "@tabler/icons-react",
        "icon": "IconLink",
        "usage": "Web reference in a sent message",
    },
    {
        "name": "antenna-bars-3",
        "variant": "AntennaBars3",
        "source": "@tabler/icons-react",
        "icon": "IconAntennaBars3",
        "usage": "Linear priority 4 low (linear-issue-link.tsx:6,79)",
    },
    # Inline delegate card status glyphs (delegate.tsx:40,44; lucide-react)
    {
        "name": "refresh-cw",
        "variant": "RefreshCw",
        "source": "lucide-react",
        "icon": "refresh-cw",
        "usage": "Inline delegate card static live status glyph (delegate.tsx:40)",
    },
    {
        "name": "alert-circle",
        "variant": "AlertCircle",
        "source": "lucide-react",
        "icon": "circle-alert",
        "usage": "Inline delegate card failed/interrupted status glyph (delegate.tsx:44; alert-circle.js re-exports circle-alert.js)",
    },
    # Direct lucide-react glyph (model-picker/filter-controls.tsx:4,329)
    {
        "name": "list-filter",
        "variant": "ListFilter",
        "source": "lucide-react",
        "icon": "list-filter",
        "usage": "Model picker task filter trigger (model-picker/filter-controls.tsx:4,329; lucide-react)",
    },
    # Ordinary external-link brand icon (lib/brand-icon.ts:187-189,408-429; @icons-pack/react-simple-icons)
    {
        "name": "github",
        "variant": "Github",
        "source": "@icons-pack/react-simple-icons",
        "icon": "SiGithub",
        "usage": "GitHub external-link brand mark (lib/brand-icon.ts:187-189,408-429)",
    },
)

ICON_PACKAGE_NAMES: tuple[str, ...] = (
    "pixelarticons",
    "lucide-react",
    "@tabler/icons-react",
    "@vscode/codicons",
    "@icons-pack/react-simple-icons",
)

# ---------------------------------------------------------------------------
# Helpers: Rust formatting, hashing, identifiers
# ---------------------------------------------------------------------------


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def rust_escape_str(value: str) -> str:
    out: list[str] = ['"']
    for ch in value:
        code = ord(ch)
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\0":
            out.append("\\0")
        elif code < 0x20 or code == 0x7F:
            out.append(f"\\u{{{code:x}}}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def fmt_f32(value: float) -> str:
    if not math.isfinite(value):
        raise ValueError(f"non-finite f32 value: {value!r}")
    if value == 0.0:
        return "0.0"
    # Round to 6 decimal places to keep literals crisp and deterministic.
    rounded = round(value, 6)
    if rounded == 0.0:
        return "0.0"
    text = f"{rounded:.6f}".rstrip("0")
    if text.endswith("."):
        text += "0"
    return text


def to_pascal_case(name: str) -> str:
    parts = re.split(r"[^A-Za-z0-9]+", name)
    joined = "".join(p[:1].upper() + p[1:] for p in parts if p)
    if not joined or joined[0].isdigit():
        joined = "Icon" + joined
    return joined


def to_screaming_snake(name: str) -> str:
    # Split camelCase boundaries before replacing punctuation.
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name)
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", s)
    s = re.sub(r"[^A-Za-z0-9]+", "_", s).strip("_").upper()
    if not s or s[0].isdigit():
        s = "K_" + s
    return s


def make_unique_const_names(keys: list[str]) -> tuple[dict[str, str], list[dict[str, str]]]:
    used: dict[str, str] = {}
    mapping: dict[str, str] = {}
    collisions: list[dict[str, str]] = []
    for key in keys:
        base = to_screaming_snake(key)
        candidate = base
        if candidate in used:
            n = 2
            while f"{base}_{n}" in used:
                n += 1
            candidate = f"{base}_{n}"
            collisions.append({"key": key, "collides_with": used[base], "assigned": candidate})
        used[candidate] = key
        mapping[key] = candidate
    return mapping, collisions


# ---------------------------------------------------------------------------
# Color math (CSS Color 4 / 5) -> 8-bit sRGB u32 (0xRRGGBBAA)
# ---------------------------------------------------------------------------

RGBA = tuple[float, float, float, float]  # (r, g, b, a) each in [0, 1] (or extended during math)

NAMED_COLORS: dict[str, RGBA] = {
    "transparent": (0.0, 0.0, 0.0, 0.0),
    "black": (0.0, 0.0, 0.0, 1.0),
    "white": (1.0, 1.0, 1.0, 1.0),
    "red": (1.0, 0.0, 0.0, 1.0),
    "green": (0.0, 128.0 / 255.0, 0.0, 1.0),
    "blue": (0.0, 0.0, 1.0, 1.0),
    "yellow": (1.0, 1.0, 0.0, 1.0),
    "cyan": (0.0, 1.0, 1.0, 1.0),
    "aqua": (0.0, 1.0, 1.0, 1.0),
    "magenta": (1.0, 0.0, 1.0, 1.0),
    "fuchsia": (1.0, 0.0, 1.0, 1.0),
    "gray": (128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0),
    "grey": (128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0),
    "silver": (192.0 / 255.0, 192.0 / 255.0, 192.0 / 255.0, 1.0),
    "maroon": (128.0 / 255.0, 0.0, 0.0, 1.0),
    "olive": (128.0 / 255.0, 128.0 / 255.0, 0.0, 1.0),
    "lime": (0.0, 1.0, 0.0, 1.0),
    "teal": (0.0, 128.0 / 255.0, 128.0 / 255.0, 1.0),
    "navy": (0.0, 0.0, 128.0 / 255.0, 1.0),
    "purple": (128.0 / 255.0, 0.0, 128.0 / 255.0, 1.0),
    "orange": (1.0, 165.0 / 255.0, 0.0, 1.0),
    "rebeccapurple": (102.0 / 255.0, 51.0 / 255.0, 153.0 / 255.0, 1.0),
}


def clamp01(v: float) -> float:
    return 0.0 if v <= 0.0 else (1.0 if v >= 1.0 else v)


def round_u8(v: float) -> int:
    # Half-away-from-zero matching CSS / Blink lroundf; 1e-12 guards IEEE-754
    # drift when an exact decimal half (e.g. 217*0.86 + 242*0.14 = 220.5) lands
    # at 220.49999999999997 in binary float64.
    return int(math.floor(clamp01(v) * 255.0 + 0.5 + 1e-12))


def rgba_to_u32(c: RGBA) -> int:
    r, g, b, a = c
    return (round_u8(r) << 24) | (round_u8(g) << 16) | (round_u8(b) << 8) | round_u8(a)


def srgb_to_linear(c: float) -> float:
    sign = -1.0 if c < 0.0 else 1.0
    a = abs(c)
    if a <= 0.04045:
        return c / 12.92
    return sign * (((a + 0.055) / 1.055) ** 2.4)


def linear_to_srgb(c: float) -> float:
    sign = -1.0 if c < 0.0 else 1.0
    a = abs(c)
    if a <= 0.0031308:
        return c * 12.92
    return sign * (1.055 * (a ** (1.0 / 2.4)) - 0.055)


def linear_srgb_to_oklab(r: float, g: float, b: float) -> tuple[float, float, float]:
    l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b
    m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b
    s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b
    l_ = math.copysign(abs(l) ** (1.0 / 3.0), l)
    m_ = math.copysign(abs(m) ** (1.0 / 3.0), m)
    s_ = math.copysign(abs(s) ** (1.0 / 3.0), s)
    L = 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_
    a = 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_
    b_ = 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_
    return (L, a, b_)


def oklab_to_linear_srgb(L: float, a: float, b: float) -> tuple[float, float, float]:
    l_ = L + 0.3963377774 * a + 0.2158037573 * b
    m_ = L - 0.1055613458 * a - 0.0638541728 * b
    s_ = L - 0.0894841775 * a - 1.2914855480 * b
    l = l_ * l_ * l_
    m = m_ * m_ * m_
    s = s_ * s_ * s_
    r = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s
    g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s
    b_ = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    return (r, g, b_)


def srgb_to_oklab(r: float, g: float, b: float) -> tuple[float, float, float]:
    return linear_srgb_to_oklab(srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b))


def oklab_to_srgb(L: float, a: float, b: float) -> tuple[float, float, float]:
    lr, lg, lb = oklab_to_linear_srgb(L, a, b)
    return (clamp01(linear_to_srgb(lr)), clamp01(linear_to_srgb(lg)), clamp01(linear_to_srgb(lb)))


def oklab_to_oklch(L: float, a: float, b: float) -> tuple[float, float, float | None]:
    C = math.hypot(a, b)
    if C < 1e-6:
        return (L, 0.0, None)
    h = math.degrees(math.atan2(b, a)) % 360.0
    return (L, C, h)


def oklch_to_oklab(L: float, C: float, h: float | None) -> tuple[float, float, float]:
    if h is None or C <= 0.0:
        return (L, 0.0, 0.0)
    rad = math.radians(h)
    return (L, C * math.cos(rad), C * math.sin(rad))


def hsl_to_srgb(h_deg: float, s: float, l: float) -> tuple[float, float, float]:
    h = h_deg % 360.0
    s = clamp01(s)
    l = clamp01(l)
    c = (1.0 - abs(2.0 * l - 1.0)) * s
    x = c * (1.0 - abs((h / 60.0) % 2.0 - 1.0))
    m = l - c / 2.0
    if h < 60.0:
        rp, gp, bp = c, x, 0.0
    elif h < 120.0:
        rp, gp, bp = x, c, 0.0
    elif h < 180.0:
        rp, gp, bp = 0.0, c, x
    elif h < 240.0:
        rp, gp, bp = 0.0, x, c
    elif h < 300.0:
        rp, gp, bp = x, 0.0, c
    else:
        rp, gp, bp = c, 0.0, x
    return (rp + m, gp + m, bp + m)


def parse_angle_deg(token: str) -> float:
    t = token.strip().lower()
    if t.endswith("deg"):
        return float(t[:-3])
    if t.endswith("grad"):
        return float(t[:-4]) * 0.9
    if t.endswith("rad"):
        return math.degrees(float(t[:-3]))
    if t.endswith("turn"):
        return float(t[:-4]) * 360.0
    return float(t)


def parse_alpha(token: str) -> float:
    t = token.strip()
    if t.lower() == "none":
        return 0.0
    if t.endswith("%"):
        return clamp01(float(t[:-1]) / 100.0)
    return clamp01(float(t))


def parse_number_or_pct(token: str, pct_scale: float) -> float:
    t = token.strip()
    if t.lower() == "none":
        return 0.0
    if t.endswith("%"):
        return float(t[:-1]) / 100.0 * pct_scale
    return float(t)


def split_top_level(text: str, sep: str = ",") -> list[str]:
    parts: list[str] = []
    depth = 0
    quote: str | None = None
    start = 0
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if quote:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
        else:
            if ch in ("'", '"'):
                quote = ch
            elif ch == "(":
                depth += 1
            elif ch == ")":
                depth = max(0, depth - 1)
            elif ch == sep and depth == 0:
                parts.append(text[start:i].strip())
                start = i + 1
        i += 1
    parts.append(text[start:].strip())
    return [p for p in parts if p != ""]


def split_top_level_ws(text: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    quote: str | None = None
    start: int | None = None
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if quote:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
        else:
            if ch in ("'", '"'):
                quote = ch
                if start is None:
                    start = i
            elif ch == "(":
                depth += 1
                if start is None:
                    start = i
            elif ch == ")":
                depth = max(0, depth - 1)
            elif ch.isspace() and depth == 0:
                if start is not None:
                    parts.append(text[start:i])
                    start = None
            else:
                if start is None:
                    start = i
        i += 1
    if start is not None:
        parts.append(text[start:])
    return parts


def interpolate_hue(h1: float | None, h2: float | None, w1: float, w2: float, method: str) -> float | None:
    if h1 is None and h2 is None:
        return None
    if h1 is None:
        return h2
    if h2 is None:
        return h1
    a = h1 % 360.0
    b = h2 % 360.0
    diff = b - a
    if method == "shorter":
        if diff > 180.0:
            a += 360.0
        elif diff < -180.0:
            b += 360.0
    elif method == "longer":
        if 0.0 < diff < 180.0:
            a += 360.0
        elif -180.0 < diff <= 0.0:
            b += 360.0
    elif method == "increasing":
        if b < a:
            b += 360.0
    elif method == "decreasing":
        if a < b:
            a += 360.0
    else:
        raise ValueError(f"unsupported hue interpolation method: {method}")
    return (a * w1 + b * w2) % 360.0


def parse_color_mix_stop(part: str) -> tuple[RGBA, float | None]:
    tokens = split_top_level_ws(part)
    if not tokens:
        raise ValueError("empty color-mix stop")
    if len(tokens) == 1:
        return (parse_css_color(tokens[0]), None)
    # Percentage may precede or follow the color (CSS Color 5).
    for pct_idx, col_tokens in ((len(tokens) - 1, tokens[:-1]), (0, tokens[1:])):
        pct_tok = tokens[pct_idx]
        pct_val = _try_parse_pct_token(pct_tok)
        if pct_val is not None:
            return (parse_css_color(" ".join(col_tokens)), pct_val)
    return (parse_css_color(part), None)


def _try_parse_pct_token(tok: str) -> float | None:
    t = tok.strip()
    if t.endswith("%") and re.fullmatch(r"[+-]?(?:\d+\.?\d*|\.\d+)%", t):
        return float(t[:-1]) / 100.0
    if t.lower().startswith("calc(") and t.endswith(")"):
        dim = eval_css_calc(t)
        if dim is not None and dim[1] == "%":
            return dim[0] / 100.0
    return None


def eval_color_mix(inner: str) -> RGBA:
    args = split_top_level(inner, ",")
    if len(args) != 3:
        raise ValueError(f"color-mix expects 3 arguments, got {len(args)}")
    spec_tokens = args[0].lower().split()
    if len(spec_tokens) < 2 or spec_tokens[0] != "in":
        raise ValueError(f"invalid color-mix space: {args[0]}")
    space = spec_tokens[1]
    hue_method = "shorter"
    if len(spec_tokens) == 4 and spec_tokens[3] == "hue":
        hue_method = spec_tokens[2]
    elif len(spec_tokens) != 2:
        raise ValueError(f"unsupported color-mix interpolation spec: {args[0]}")

    c1, p1 = parse_color_mix_stop(args[1])
    c2, p2 = parse_color_mix_stop(args[2])

    if p1 is None and p2 is None:
        p1 = 0.5
        p2 = 0.5
    elif p1 is None:
        assert p2 is not None
        p1 = 1.0 - p2
    elif p2 is None:
        p2 = 1.0 - p1

    total = p1 + p2
    if total <= 0.0:
        raise ValueError("color-mix percentages sum to <= 0")
    if p1 < 0.0 or p2 < 0.0:
        raise ValueError("color-mix percentages must be >= 0")

    alpha_mul = 1.0
    if total < 1.0:
        alpha_mul = total
        w1 = p1 / total
        w2 = p2 / total
    else:
        w1 = p1 / total
        w2 = p2 / total

    a1 = c1[3]
    a2 = c2[3]
    a_interp = a1 * w1 + a2 * w2
    a_out = clamp01(a_interp * alpha_mul)

    if space in ("srgb", "srgb-linear", "oklab"):
        if space == "srgb":
            v1 = c1[:3]
            v2 = c2[:3]
        elif space == "srgb-linear":
            v1 = (srgb_to_linear(c1[0]), srgb_to_linear(c1[1]), srgb_to_linear(c1[2]))
            v2 = (srgb_to_linear(c2[0]), srgb_to_linear(c2[1]), srgb_to_linear(c2[2]))
        else:
            v1 = srgb_to_oklab(*c1[:3])
            v2 = srgb_to_oklab(*c2[:3])
        if a_interp <= 0.0:
            return (0.0, 0.0, 0.0, 0.0)
        mixed = tuple((v1[i] * a1 * w1 + v2[i] * a2 * w2) / a_interp for i in range(3))
        if space == "srgb":
            return (clamp01(mixed[0]), clamp01(mixed[1]), clamp01(mixed[2]), a_out)
        if space == "srgb-linear":
            return (
                clamp01(linear_to_srgb(mixed[0])),
                clamp01(linear_to_srgb(mixed[1])),
                clamp01(linear_to_srgb(mixed[2])),
                a_out,
            )
        r, g, b = oklab_to_srgb(mixed[0], mixed[1], mixed[2])
        return (r, g, b, a_out)

    if space == "oklch":
        if a_interp <= 0.0:
            return (0.0, 0.0, 0.0, 0.0)
        l1, ch1, h1 = oklab_to_oklch(*srgb_to_oklab(*c1[:3]))
        l2, ch2, h2 = oklab_to_oklch(*srgb_to_oklab(*c2[:3]))
        if a1 <= 0.0:
            h1 = None
        if a2 <= 0.0:
            h2 = None
        L = (l1 * a1 * w1 + l2 * a2 * w2) / a_interp
        C = (ch1 * a1 * w1 + ch2 * a2 * w2) / a_interp
        H = interpolate_hue(h1, h2, w1, w2, hue_method)
        r, g, b = oklab_to_srgb(*oklch_to_oklab(L, C, H))
        return (r, g, b, a_out)

    raise ValueError(f"unsupported color-mix space: {space}")


def _split_fn_call(expr: str) -> tuple[str, str] | None:
    s = expr.strip()
    m = re.match(r"^([a-zA-Z_-][a-zA-Z0-9_-]*)\(", s)
    if not m or not s.endswith(")"):
        return None
    # Verify the opening paren matches the final closing paren.
    depth = 0
    for i in range(m.end() - 1, len(s)):
        if s[i] == "(":
            depth += 1
        elif s[i] == ")":
            depth -= 1
            if depth == 0:
                if i == len(s) - 1:
                    return (m.group(1).lower(), s[m.end() : -1].strip())
                return None
    return None


def _split_slash_alpha(inner: str) -> tuple[str, str | None]:
    parts = split_top_level(inner, "/")
    if len(parts) == 1:
        return (parts[0], None)
    if len(parts) == 2:
        return (parts[0], parts[1])
    raise ValueError(f"multiple '/' in color function: {inner}")


def parse_css_color(expr: str) -> RGBA:
    """Parse a CSS Color 4/5 expression (after var() expansion) into sRGB RGBA [0,1]."""
    s = expr.strip()
    if not s:
        raise ValueError("empty color")
    low = s.lower()
    if low == "currentcolor":
        raise ValueError("depends on currentColor")
    if low in NAMED_COLORS:
        return NAMED_COLORS[low]
    if s.startswith("#"):
        h = s[1:]
        if not re.fullmatch(r"[0-9a-fA-F]+", h):
            raise ValueError(f"invalid hex color: {s}")
        if len(h) == 3:
            r, g, b = (int(ch * 2, 16) / 255.0 for ch in h)
            return (r, g, b, 1.0)
        if len(h) == 4:
            r, g, b, a = (int(ch * 2, 16) / 255.0 for ch in h)
            return (r, g, b, a)
        if len(h) == 6:
            return (int(h[0:2], 16) / 255.0, int(h[2:4], 16) / 255.0, int(h[4:6], 16) / 255.0, 1.0)
        if len(h) == 8:
            return (
                int(h[0:2], 16) / 255.0,
                int(h[2:4], 16) / 255.0,
                int(h[4:6], 16) / 255.0,
                int(h[6:8], 16) / 255.0,
            )
        raise ValueError(f"invalid hex length: {s}")

    fn = _split_fn_call(s)
    if fn is None:
        raise ValueError(f"unrecognized color syntax: {s}")
    name, inner = fn

    if name == "color-mix":
        return eval_color_mix(inner)

    if name in ("rgb", "rgba"):
        if "," in inner:
            parts = split_top_level(inner, ",")
            if len(parts) not in (3, 4):
                raise ValueError(f"invalid {name}() args: {inner}")
            r = clamp01(parse_number_or_pct(parts[0], 255.0) / 255.0)
            g = clamp01(parse_number_or_pct(parts[1], 255.0) / 255.0)
            b = clamp01(parse_number_or_pct(parts[2], 255.0) / 255.0)
            a = parse_alpha(parts[3]) if len(parts) == 4 else 1.0
            return (r, g, b, a)
        head, alpha_s = _split_slash_alpha(inner)
        parts = split_top_level_ws(head)
        if len(parts) != 3:
            raise ValueError(f"invalid {name}() args: {inner}")
        r = clamp01(parse_number_or_pct(parts[0], 255.0) / 255.0)
        g = clamp01(parse_number_or_pct(parts[1], 255.0) / 255.0)
        b = clamp01(parse_number_or_pct(parts[2], 255.0) / 255.0)
        a = parse_alpha(alpha_s) if alpha_s is not None else 1.0
        return (r, g, b, a)

    if name in ("hsl", "hsla"):
        if "," in inner:
            parts = split_top_level(inner, ",")
            if len(parts) not in (3, 4):
                raise ValueError(f"invalid {name}() args: {inner}")
            h = parse_angle_deg(parts[0])
            sat = parse_number_or_pct(parts[1], 100.0) / 100.0
            lig = parse_number_or_pct(parts[2], 100.0) / 100.0
            a = parse_alpha(parts[3]) if len(parts) == 4 else 1.0
            r, g, b = hsl_to_srgb(h, sat, lig)
            return (r, g, b, a)
        head, alpha_s = _split_slash_alpha(inner)
        parts = split_top_level_ws(head)
        if len(parts) != 3:
            raise ValueError(f"invalid {name}() args: {inner}")
        h = 0.0 if parts[0].lower() == "none" else parse_angle_deg(parts[0])
        sat = parse_number_or_pct(parts[1], 100.0) / 100.0
        lig = parse_number_or_pct(parts[2], 100.0) / 100.0
        a = parse_alpha(alpha_s) if alpha_s is not None else 1.0
        r, g, b = hsl_to_srgb(h, sat, lig)
        return (r, g, b, a)

    if name == "oklab":
        head, alpha_s = _split_slash_alpha(inner)
        parts = split_top_level_ws(head)
        if len(parts) != 3:
            raise ValueError(f"invalid oklab() args: {inner}")
        L = parse_number_or_pct(parts[0], 1.0)
        a_ch = parse_number_or_pct(parts[1], 0.4)
        b_ch = parse_number_or_pct(parts[2], 0.4)
        alpha = parse_alpha(alpha_s) if alpha_s is not None else 1.0
        r, g, b = oklab_to_srgb(L, a_ch, b_ch)
        return (r, g, b, alpha)

    if name == "oklch":
        head, alpha_s = _split_slash_alpha(inner)
        parts = split_top_level_ws(head)
        if len(parts) >= 5 and parts[0].lower() == "from":
            # Relative color syntax: oklch(from <color> L C H [/ alpha])
            origin = parse_css_color(" ".join(parts[1:-3]))
            oL, oC, oH = oklab_to_oklch(*srgb_to_oklab(*origin[:3]))
            oA = origin[3]
            env = {"l": oL, "c": oC, "h": 0.0 if oH is None else oH, "alpha": oA}
            L_tok, C_tok, H_tok = parts[-3], parts[-2], parts[-1]
            L = _eval_rel_channel(L_tok, env, 1.0)
            C = _eval_rel_channel(C_tok, env, 0.4)
            H: float | None = None if H_tok.lower() == "none" else _eval_rel_angle(H_tok, env)
            alpha = clamp01(_eval_rel_channel(alpha_s, env, 1.0)) if alpha_s is not None else oA
            r, g, b = oklab_to_srgb(*oklch_to_oklab(L, C, H))
            return (r, g, b, alpha)
        if len(parts) != 3:
            raise ValueError(f"invalid oklch() args: {inner}")
        L = parse_number_or_pct(parts[0], 1.0)
        C = parse_number_or_pct(parts[1], 0.4)
        H = None if parts[2].lower() == "none" else parse_angle_deg(parts[2])
        alpha = parse_alpha(alpha_s) if alpha_s is not None else 1.0
        r, g, b = oklab_to_srgb(*oklch_to_oklab(L, C, H))
        return (r, g, b, alpha)

    if name == "color":
        head, alpha_s = _split_slash_alpha(inner)
        parts = split_top_level_ws(head)
        if len(parts) != 4:
            raise ValueError(f"invalid color() args: {inner}")
        space = parts[0].lower()
        c0 = parse_number_or_pct(parts[1], 1.0)
        c1 = parse_number_or_pct(parts[2], 1.0)
        c2 = parse_number_or_pct(parts[3], 1.0)
        alpha = parse_alpha(alpha_s) if alpha_s is not None else 1.0
        if space == "srgb":
            return (clamp01(c0), clamp01(c1), clamp01(c2), alpha)
        if space == "srgb-linear":
            return (
                clamp01(linear_to_srgb(c0)),
                clamp01(linear_to_srgb(c1)),
                clamp01(linear_to_srgb(c2)),
                alpha,
            )
        raise ValueError(f"unsupported color() space: {space}")

    raise ValueError(f"unsupported color function: {name}()")


def _eval_rel_channel(tok: str, env: dict[str, float], pct_scale: float) -> float:
    t = tok.strip()
    if t.lower() == "none":
        return 0.0
    if t.lower() in env:
        return env[t.lower()]
    if t.lower().startswith("calc(") and t.endswith(")"):
        dim = eval_css_calc(t, symbols=env)
        if dim is not None:
            return dim[0] / 100.0 * pct_scale if dim[1] == "%" else dim[0]
    return parse_number_or_pct(t, pct_scale)


def _eval_rel_angle(tok: str, env: dict[str, float]) -> float:
    t = tok.strip()
    if t.lower() in env:
        return env[t.lower()]
    if t.lower().startswith("calc(") and t.endswith(")"):
        dim = eval_css_calc(t, symbols=env)
        if dim is not None:
            return dim[0]
    return parse_angle_deg(t)


def looks_like_color(name: str, value: str) -> bool:
    v = value.strip().lower()
    if v.startswith(("#", "rgb(", "rgba(", "hsl(", "hsla(", "oklch(", "oklab(", "color-mix(", "color(")):
        return True
    if v in NAMED_COLORS or v == "currentcolor":
        return True
    # Clearly non-single-color expanded values (gradients, shadows, percentages, layout math, env).
    if v.startswith(("linear-gradient(", "radial-gradient(", "conic-gradient(", "inset ", "clamp(", "min(", "max(", "env(", "cubic-bezier(", "steps(")):
        return False
    if re.fullmatch(r"[+-]?(?:\d+\.?\d*|\.\d+)%", v):
        return False
    if re.match(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:px|rem|em)?\s+[+-]?(?:\d+\.?\d*|\.\d+)", v):
        return False
    # Only flag tokens whose names indicate color if value was unresolved var() or similar.
    n = name.lower()
    if any(k in n for k in ("shadow", "accent-mix", "-mix-", "mix-chrome", "mix-sidebar", "mix-card", "mix-elevated", "mix-bubble")):
        return False
    if any(
        k in n
        for k in (
            "gradient",
            "font",
            "size",
            "width",
            "height",
            "gap",
            "pad",
            "inset",
            "radius",
            "weight",
            "line",
            "tracking",
            "spacing",
            "opacity",
            "motion",
            "ease",
            "layer",
            "blend",
            "filter",
            "channels",
            "scalar",
            "strength",
            "darken",
            "mul",
            "indent",
            "clearance",
            "slot",
            "offset",
            "bleed",
            "gutter",
            "rhythm",
            "trim",
            "dot",
            "row",
        )
    ):
        if not any(ck in n for ck in ("color", "background", "ink", "fill", "rule", "selected", "hover", "press")):
            return False
    return any(ck in n for ck in ("color", "background", "foreground", "border", "stroke", "ink", "fill", "surface", "scrim", "rim", "tint", "glow"))


# ---------------------------------------------------------------------------
# Safe CSS calc() and scalar/dimension parser (no eval)
# ---------------------------------------------------------------------------

_CALC_TOK_RE = re.compile(
    r"\s*(?:([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(px|rem|em|ms|s|%|deg|vw|vh|dvh|dvw|cqi|cqw|ch|vmin|vmax)?|([a-zA-Z_][a-zA-Z0-9_-]*)|([()+\-*/]))",
    re.I,
)


def _normalize_dim(val: float, unit: str) -> tuple[float, str] | None:
    u = unit.lower()
    if u in ("", "deg"):
        return (val, "")
    if u == "px":
        return (val, "px")
    if u == "rem":
        return (val * REM_PX, "px")
    if u == "em":
        return (val, "em")
    if u == "ms":
        return (val, "ms")
    if u == "s":
        return (val * 1000.0, "ms")
    if u == "%":
        return (val, "%")
    return None  # viewport / container unit cannot be resolved statically


def eval_css_calc(expr: str, symbols: dict[str, float] | None = None) -> tuple[float, str] | None:
    s = expr.strip()
    if not (s.lower().startswith("calc(") and s.endswith(")")):
        return None
    body = s[5:-1].strip()
    tokens: list[tuple[str, Any]] = []
    pos = 0
    while pos < len(body):
        m = _CALC_TOK_RE.match(body, pos)
        if not m:
            return None
        if m.group(1) is not None:
            # Handle binary '-' or '+' glued to a number after a value or ')'.
            num_str = m.group(1)
            unit = m.group(2) or ""
            if num_str[0] in "+-" and tokens and tokens[-1][0] in ("DIM", ")"):
                tokens.append((num_str[0], num_str[0]))
                num_str = num_str[1:]
            dim = _normalize_dim(float(num_str), unit)
            if dim is None:
                return None
            tokens.append(("DIM", dim))
        elif m.group(3) is not None:
            ident = m.group(3).lower()
            if ident == "calc":
                tokens.append(("CALC", "calc"))
            elif symbols and ident in symbols:
                tokens.append(("DIM", (symbols[ident], "")))
            else:
                return None
        else:
            op = m.group(4)
            tokens.append((op, op))
        pos = m.end()
    if not tokens:
        return None
    idx = 0

    def parse_expr() -> tuple[float, str] | None:
        nonlocal idx
        left = parse_term()
        if left is None:
            return None
        while idx < len(tokens) and tokens[idx][0] in ("+", "-"):
            op = tokens[idx][0]
            idx += 1
            right = parse_term()
            if right is None:
                return None
            if left[1] != right[1]:
                if left[0] == 0.0 and left[1] == "":
                    left = (0.0, right[1])
                elif right[0] == 0.0 and right[1] == "":
                    right = (0.0, left[1])
                else:
                    return None
            left = (left[0] + right[0] if op == "+" else left[0] - right[0], left[1])
        return left

    def parse_term() -> tuple[float, str] | None:
        nonlocal idx
        left = parse_unary()
        if left is None:
            return None
        while idx < len(tokens) and tokens[idx][0] in ("*", "/"):
            op = tokens[idx][0]
            idx += 1
            right = parse_unary()
            if right is None:
                return None
            if op == "*":
                if left[1] and right[1]:
                    return None
                left = (left[0] * right[0], left[1] or right[1])
            else:
                if right[0] == 0.0:
                    return None
                if right[1] == "":
                    left = (left[0] / right[0], left[1])
                elif left[1] == right[1]:
                    left = (left[0] / right[0], "")
                else:
                    return None
        return left

    def parse_unary() -> tuple[float, str] | None:
        nonlocal idx
        if idx >= len(tokens):
            return None
        if tokens[idx][0] == "+":
            idx += 1
            return parse_unary()
        if tokens[idx][0] == "-":
            idx += 1
            val = parse_unary()
            return None if val is None else (-val[0], val[1])
        return parse_primary()

    def parse_primary() -> tuple[float, str] | None:
        nonlocal idx
        if idx >= len(tokens):
            return None
        kind, val = tokens[idx]
        if kind == "DIM":
            idx += 1
            return val
        if kind == "CALC":
            idx += 1
            if idx >= len(tokens) or tokens[idx][0] != "(":
                return None
            idx += 1
            inner = parse_expr()
            if inner is None or idx >= len(tokens) or tokens[idx][0] != ")":
                return None
            idx += 1
            return inner
        if kind == "(":
            idx += 1
            inner = parse_expr()
            if inner is None or idx >= len(tokens) or tokens[idx][0] != ")":
                return None
            idx += 1
            return inner
        return None

    res = parse_expr()
    if res is None or idx != len(tokens):
        return None
    return res


def parse_scalar_dim(expr: str) -> tuple[float, str] | None:
    s = expr.strip()
    if not s:
        return None
    if s.lower().startswith("calc(") and s.endswith(")"):
        return eval_css_calc(s)
    # env(safe-area-inset-*, <fallback>) -> statically report as dynamic/unresolved, not silently 0.
    m = re.fullmatch(r"([+-]?(?:\d+\.?\d*|\.\d+))(px|rem|em|ms|s|%)?", s, re.I)
    if not m:
        return None
    return _normalize_dim(float(m.group(1)), m.group(2) or "")


# ---------------------------------------------------------------------------
# WCAG / Portal skin seeding (mirrors themes/context.tsx applyTheme)
# ---------------------------------------------------------------------------


def _channel_lum(v255: int) -> float:
    n = v255 / 255.0
    return n / 12.92 if n <= 0.03928 else ((n + 0.055) / 1.055) ** 2.4


def _rel_lum(hex_str: str) -> float:
    c = parse_css_color(hex_str)
    r, g, b = round_u8(c[0]), round_u8(c[1]), round_u8(c[2])
    return 0.2126 * _channel_lum(r) + 0.7152 * _channel_lum(g) + 0.0722 * _channel_lum(b)


def _contrast(a: str, b: str) -> float:
    la, lb = _rel_lum(a), _rel_lum(b)
    hi, lo = (la, lb) if la >= lb else (lb, la)
    return (hi + 0.05) / (lo + 0.05)


def _readable_ink(bg: str) -> str:
    inks = ("#161616", "#ffffff")
    best = inks[-1]
    best_ratio = -1.0
    for ink in inks:
        ratio = _contrast(bg, ink)
        if ratio >= best_ratio:
            best = ink
            best_ratio = ratio
    return best


def _mix_hex(a: str, b: str, t: float) -> str:
    """sRGB lerp a -> b by t (mirrors apps/shared/src/color.ts `mix`)."""
    ca = parse_css_color(a)
    cb = parse_css_color(b)
    pa = (round_u8(ca[0]), round_u8(ca[1]), round_u8(ca[2]))
    pb = (round_u8(cb[0]), round_u8(cb[1]), round_u8(cb[2]))
    rgb = tuple(max(0, min(255, int(math.floor(pa[i] + (pb[i] - pa[i]) * t + 0.5)))) for i in range(3))
    return f"#{rgb[0]:02x}{rgb[1]:02x}{rgb[2]:02x}"


def _ensure_contrast(color: str, bg: str, minimum: float = 4.5, step: float = 0.2) -> str:
    if _contrast(color, bg) >= minimum:
        return color
    pole = "#ffffff" if _rel_lum(bg) < 0.5 else "#000000"
    best = color
    amount = step
    while amount <= 1.0001:
        best = _mix_hex(color, pole, min(amount, 1.0))
        if _contrast(best, bg) >= minimum:
            return best
        amount += step
    return best


def _synth_light_colors(colors: dict[str, str]) -> dict[str, str]:
    """Synthesize a light palette for a dark-only skin (mirrors themes/context.tsx `synthLightColors`)."""
    accent = colors.get("ring") or colors["primary"]
    soft = _mix_hex("#ffffff", accent, 0.1)
    softer = _mix_hex("#ffffff", accent, 0.06)
    border = _mix_hex("#ececef", accent, 0.14)
    midground = colors.get("midground") or accent
    return {
        "background": "#ffffff",
        "foreground": "#161616",
        "card": "#ffffff",
        "cardForeground": "#161616",
        "muted": softer,
        "mutedForeground": _mix_hex("#6b6b70", accent, 0.16),
        "popover": "#ffffff",
        "popoverForeground": "#161616",
        "primary": accent,
        "primaryForeground": _readable_ink(accent),
        "secondary": soft,
        "secondaryForeground": _mix_hex("#2a2a2a", accent, 0.34),
        "accent": soft,
        "accentForeground": _mix_hex("#2a2a2a", accent, 0.34),
        "border": border,
        "input": _mix_hex("#e2e2e6", accent, 0.18),
        "ring": accent,
        "midground": midground,
        "midgroundForeground": _readable_ink(midground),
        "destructive": "#b94a3a",
        "destructiveForeground": "#ffffff",
        "sidebarBackground": _mix_hex("#fafafa", accent, 0.05),
        "sidebarBorder": border,
        "userBubble": soft,
        "userBubbleBorder": border,
    }


def _build_theme_seeds(c: dict[str, str], is_dark: bool) -> dict[str, str]:
    """Build inline `:root` CSS custom properties matching themes/context.tsx `applyTheme`."""
    midground = c.get("midground") or c["ring"]
    return {
        "--theme-foreground": c["foreground"],
        "--theme-primary": c["primary"],
        "--theme-secondary": c["secondary"],
        "--theme-accent-soft": c["accent"],
        "--theme-midground": midground,
        "--theme-warm": c["primary"],
        "--theme-background-seed": c["background"],
        "--theme-sidebar-seed": c.get("sidebarBackground", c["background"]),
        "--theme-card-seed": c["card"],
        "--theme-elevated-seed": c["popover"],
        "--theme-bubble-seed": c.get("userBubble", c["popover"]),
        "--theme-mix-chrome": "74%" if is_dark else "92%",
        "--theme-mix-sidebar": "100%",
        "--theme-mix-card": "38%" if is_dark else "22%",
        "--theme-mix-elevated": "46%" if is_dark else "28%",
        "--theme-mix-bubble": "46%" if is_dark else "0%",
        "--dt-primary-foreground": c["primaryForeground"],
        "--dt-secondary-foreground": c["secondaryForeground"],
        "--dt-accent-foreground": c["accentForeground"],
        "--dt-border": c["border"],
        "--dt-input": c["input"],
        "--dt-ring": c["ring"],
        "--dt-muted": c["muted"],
        "--dt-midground-foreground": c.get("midgroundForeground", _readable_ink(midground)),
        "--dt-primary-solid": _ensure_contrast(c["primary"], "#fcfcfc", 4.5),
        "--dt-primary-solid-foreground": "#fcfcfc",
        "--dt-composer-ring": c.get("composerRing", midground),
        "--dt-destructive": c["destructive"],
        "--dt-destructive-foreground": c["destructiveForeground"],
        "--dt-sidebar-border": c.get("sidebarBorder", c["border"]),
        "--dt-user-bubble-border": c.get("userBubbleBorder", c["border"]),
        "--dt-line-height": "1.5",
        "--dt-letter-spacing": "0",
        "--noise-opacity-mul": "calc(0.04 / 0.21)" if is_dark else "calc(0.34 / 0.21)",
    }


def _extract_ts_object_body(text: str, open_brace_idx: int) -> str:
    """Return the interior of the `{ ... }` object starting at `open_brace_idx`."""
    n = len(text)
    if open_brace_idx >= n or text[open_brace_idx] != "{":
        raise ValueError("expected '{' at object start")
    depth = 1
    i = open_brace_idx + 1
    quote: str | None = None
    while i < n and depth > 0:
        ch = text[i]
        if quote:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            nl = text.find("\n", i + 2)
            i = n if nl < 0 else nl + 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            end = text.find("*/", i + 2)
            i = n if end < 0 else end + 2
            continue
        if ch in ("'", '"', "`"):
            quote = ch
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[open_brace_idx + 1 : i]
        i += 1
    raise ValueError("unclosed '{' in TypeScript object literal")


def _find_top_level_ts_prop_obj(body: str, prop_name: str) -> str | None:
    """Find a direct `prop_name: { ... }` property inside a TypeScript object body."""
    n = len(body)
    i = 0
    depth = 0
    quote: str | None = None
    key_re = re.compile(
        rf"(?:'{re.escape(prop_name)}'|\"{re.escape(prop_name)}\"|{re.escape(prop_name)}(?![A-Za-z0-9_$]))\s*:\s*\{{"
    )
    while i < n:
        ch = body[i]
        if quote:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch == "/" and i + 1 < n and body[i + 1] == "/":
            nl = body.find("\n", i + 2)
            i = n if nl < 0 else nl + 1
            continue
        if ch == "/" and i + 1 < n and body[i + 1] == "*":
            end = body.find("*/", i + 2)
            i = n if end < 0 else end + 2
            continue
        if depth == 0 and (i == 0 or body[i - 1] in " \t\r\n,{;"):
            km = key_re.match(body, i)
            if km:
                return _extract_ts_object_body(body, km.end() - 1)
        if ch in ("'", '"', "`"):
            quote = ch
        elif ch in "{([":
            depth += 1
        elif ch in "})]":
            depth = max(0, depth - 1)
        i += 1
    return None


def _parse_ts_string_map(body: str) -> dict[str, str]:
    """Parse `key: 'value'` / `key: \"value\"` pairs from a flat TypeScript object body."""
    out: dict[str, str] = {}
    for pm in re.finditer(r"([a-zA-Z0-9_]+)\s*:\s*(['\"])([^'\"]*)\2", body):
        out[pm.group(1)] = pm.group(3)
    return out


def parse_portal_ts(portal_path: Path) -> tuple[dict[str, str], dict[str, str], str]:
    text = portal_path.read_text(encoding="utf-8")
    colors_body = _find_top_level_ts_prop_obj(text, "colors")
    dark_body = _find_top_level_ts_prop_obj(text, "darkColors")
    if colors_body is None or dark_body is None:
        m = re.search(r"\bportalTheme(?:\s*:\s*[^=]+)?\s*=\s*\{", text)
        if not m:
            raise ValueError(f"colors/darkColors not found in {portal_path}")
        obj_body = _extract_ts_object_body(text, m.end() - 1)
        colors_body = _find_top_level_ts_prop_obj(obj_body, "colors")
        dark_body = _find_top_level_ts_prop_obj(obj_body, "darkColors")
        if colors_body is None or dark_body is None:
            raise ValueError(f"colors/darkColors not found in {portal_path}")
    colors = _parse_ts_string_map(colors_body)
    dark_colors = _parse_ts_string_map(dark_body)
    cm = re.search(r"\bcustomCSS\s*:\s*`([\s\S]*?)`", text)
    custom_css = cm.group(1) if cm else ""
    return colors, dark_colors, custom_css


def parse_shared_theme_preset(
    theme_presets_path: Path, preset_name: str
) -> tuple[dict[str, str], dict[str, str] | None]:
    """Extract `colors` and optional `darkColors` for `preset_name` from `THEME_PRESET_PALETTES`."""
    text = theme_presets_path.read_text(encoding="utf-8")
    m = re.search(r"\bTHEME_PRESET_PALETTES\s*=\s*\{", text)
    if not m:
        raise ValueError(f"THEME_PRESET_PALETTES not found in {theme_presets_path}")
    palettes_body = _extract_ts_object_body(text, m.end() - 1)
    preset_body = _find_top_level_ts_prop_obj(palettes_body, preset_name)
    if preset_body is None:
        raise ValueError(f"preset {preset_name!r} not found in {theme_presets_path}")
    colors_body = _find_top_level_ts_prop_obj(preset_body, "colors")
    if colors_body is None:
        raise ValueError(f"preset {preset_name!r} missing colors in {theme_presets_path}")
    dark_body = _find_top_level_ts_prop_obj(preset_body, "darkColors")
    return (
        _parse_ts_string_map(colors_body),
        _parse_ts_string_map(dark_body) if dark_body is not None else None,
    )


def parse_builtin_skin_preset(
    desktop: Path, skin_name: str
) -> tuple[dict[str, str], dict[str, str], str, str, bool] | None:
    """Extract `(light_colors, dark_colors, custom_css, source, synthesized_light)` for a built-in skin."""
    presets_path = desktop / "src/themes/presets.ts"
    if not presets_path.is_file():
        return None
    text = presets_path.read_text(encoding="utf-8")
    theme_body: str | None = None
    theme_ident = ""
    for m in re.finditer(r"export\s+const\s+([A-Za-z0-9_]+)\s*(?::\s*DesktopTheme\s*)?=\s*\{", text):
        candidate = _extract_ts_object_body(text, m.end() - 1)
        nm = re.search(r"(?:^|[\n,{])\s*name\s*:\s*(['\"])([^'\"]*)\1", candidate)
        if nm and nm.group(2) == skin_name:
            theme_body = candidate
            theme_ident = m.group(1)
            break
    if theme_body is None:
        return None

    raw_colors: dict[str, str] | None = None
    raw_dark: dict[str, str] | None = None
    sources = [f"themes/presets.ts({theme_ident})"]

    spread_m = re.search(
        r"\.\.\.THEME_PRESET_PALETTES(?:\.([A-Za-z0-9_]+)|\[\s*(['\"])([^'\"]+)\2\s*\])",
        theme_body,
    )
    if spread_m:
        shared_key = spread_m.group(1) or spread_m.group(3)
        repo_root = desktop.parent.parent if desktop.parent.name == "apps" else desktop.parent
        shared_path = repo_root / "apps/shared/src/theme-presets.ts"
        raw_colors, raw_dark = parse_shared_theme_preset(shared_path, shared_key)
        sources.append(f"shared/src/theme-presets.ts({shared_key})")

    inline_colors = _find_top_level_ts_prop_obj(theme_body, "colors")
    if inline_colors is not None:
        raw_colors = _parse_ts_string_map(inline_colors)
    inline_dark = _find_top_level_ts_prop_obj(theme_body, "darkColors")
    if inline_dark is not None:
        raw_dark = _parse_ts_string_map(inline_dark)

    if raw_colors is None:
        raise ValueError(f"skin {skin_name!r} has no colors in {presets_path}")

    cm = re.search(r"\bcustomCSS\s*:\s*`([\s\S]*?)`", theme_body)
    custom_css = cm.group(1) if cm else ""

    if raw_dark is not None:
        light_colors = raw_colors
        dark_colors = raw_dark
        synthesized_light = False
    else:
        light_colors = _synth_light_colors(raw_colors)
        dark_colors = raw_colors
        synthesized_light = True
        sources.append("themes/context.tsx(synthLightColors)")

    return light_colors, dark_colors, custom_css, " + ".join(sources), synthesized_light


# ---------------------------------------------------------------------------
# CSS stylesheet parser (supports @layer, @theme, @media, comments, nesting)
# ---------------------------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class CssDecl:
    name: str
    value: str
    source: str
    selector: str
    is_inline: int  # 0 stylesheet, 1 :root inline, 2 body portal override
    is_unlayered: int  # 0 layered, 1 unlayered
    layer_order: int
    specificity: tuple[int, int, int]
    order: int


def strip_css_comments_preserve_lines(text: str) -> str:
    def repl(m: re.Match[str]) -> str:
        return "\n" * m.group(0).count("\n")

    return re.sub(r"/\*[\s\S]*?\*/", repl, text)


def _selector_specificity(sel: str) -> tuple[int, int, int]:
    # Minimal accurate selector specificity for :root / html / .class / [attr] / :not(...)
    s = sel.strip()
    ids = 0
    classes = 0
    types = 0
    # Unwrap :not(...) and :is(...) (take max branch specificity for :is)
    for pseudo in re.finditer(r":(not|is)\(([^()]*)\)", s):
        kind, inner = pseudo.group(1), pseudo.group(2)
        if kind == "not":
            sub = _selector_specificity(inner)
            ids += sub[0]
            classes += sub[1]
            types += sub[2]
        else:
            branches = [_selector_specificity(b) for b in inner.split(",") if b.strip()]
            if branches:
                best = max(branches)
                ids += best[0]
                classes += best[1]
                types += best[2]
    stripped = re.sub(r":(?:not|is)\([^()]*\)", "", s)
    stripped = re.sub(r"::[a-zA-Z0-9_-]+", "", stripped)
    # Remove attribute selectors after counting them.
    attrs = re.findall(r"\[[^\]]+\]", stripped)
    classes += len(attrs)
    stripped = re.sub(r"\[[^\]]+\]", "", stripped)
    # Count IDs
    ids += len(re.findall(r"#[a-zA-Z0-9_-]+", stripped))
    stripped = re.sub(r"#[a-zA-Z0-9_-]+", "", stripped)
    # Count classes
    classes += len(re.findall(r"\.[a-zA-Z0-9_-]+", stripped))
    stripped = re.sub(r"\.[a-zA-Z0-9_-]+", "", stripped)
    # Count pseudo-classes (e.g. :root)
    classes += len(re.findall(r":[a-zA-Z0-9_-]+", stripped))
    stripped = re.sub(r":[a-zA-Z0-9_-]+", "", stripped)
    # Count type selectors (html, body, etc.)
    for tok in re.findall(r"[a-zA-Z][a-zA-Z0-9_-]*", stripped):
        if tok != "*":
            types += 1
    return (ids, classes, types)


def parse_css_declarations(
    text: str,
    label: str,
    order_counter: list[int],
    layer_registry: dict[str, int],
    in_layer: str | None = None,
    in_media: bool = False,
    in_theme: bool = False,
    base_line: int = 1,
) -> list[CssDecl]:
    clean = strip_css_comments_preserve_lines(text)
    decls: list[CssDecl] = []
    i = 0
    n = len(clean)
    line = base_line

    def advance_lines(chunk: str) -> None:
        nonlocal line
        line += chunk.count("\n")

    while i < n:
        # Skip whitespace and stray semicolons.
        while i < n and (clean[i].isspace() or clean[i] == ";"):
            if clean[i] == "\n":
                line += 1
            i += 1
        if i >= n:
            break
        start = i
        start_line = line
        quote: str | None = None
        paren = 0
        while i < n:
            ch = clean[i]
            if quote:
                if ch == "\\" and i + 1 < n:
                    advance_lines(clean[i : i + 2])
                    i += 2
                    continue
                if ch == quote:
                    quote = None
            else:
                if ch in ("'", '"'):
                    quote = ch
                elif ch == "(":
                    paren += 1
                elif ch == ")":
                    paren = max(0, paren - 1)
                elif ch == ";" and paren == 0:
                    i += 1
                    break
                elif ch == "{" and paren == 0:
                    break
            if ch == "\n":
                line += 1
            i += 1

        if i >= n or clean[i] != "{":
            # Statement at-rule (e.g. @import, @plugin, @custom-variant) — ignore here.
            continue

        prelude = " ".join(clean[start:i].split())
        # Find matching '}'
        i += 1  # consume '{'
        body_start = i
        body_line = line
        depth = 1
        quote = None
        while i < n and depth > 0:
            ch = clean[i]
            if quote:
                if ch == "\\" and i + 1 < n:
                    advance_lines(clean[i : i + 2])
                    i += 2
                    continue
                if ch == quote:
                    quote = None
            else:
                if ch in ("'", '"'):
                    quote = ch
                elif ch == "{":
                    depth += 1
                elif ch == "}":
                    depth -= 1
            if ch == "\n":
                line += 1
            i += 1
        body = clean[body_start : i - 1]

        low_prelude = prelude.lower()
        if low_prelude.startswith("@media") or low_prelude.startswith("@supports") or low_prelude.startswith("@keyframes") or low_prelude.startswith("@container") or low_prelude.startswith("@font-face") or low_prelude.startswith("@property"):
            # Skip responsive/media/keyframes/font-face/property blocks when collecting default desktop tokens.
            continue
        if low_prelude.startswith("@layer"):
            layer_name = prelude[6:].strip() or "__anon__"
            if layer_name not in layer_registry:
                layer_registry[layer_name] = len(layer_registry)
            decls.extend(
                parse_css_declarations(
                    body,
                    label,
                    order_counter,
                    layer_registry,
                    in_layer=layer_name,
                    in_media=in_media,
                    in_theme=in_theme,
                    base_line=body_line,
                )
            )
            continue
        if low_prelude.startswith("@theme"):
            decls.extend(
                _extract_custom_props(
                    body,
                    label,
                    "@theme",
                    body_line,
                    order_counter,
                    is_inline=0,
                    is_unlayered=1 if in_layer is None else 0,
                    layer_order=layer_registry.get(in_layer, 0) if in_layer else 0,
                    specificity=(0, 1, 0),
                )
            )
            continue
        if low_prelude.startswith("@"):
            continue

        # Regular style rule: inspect each comma-separated selector.
        if in_media:
            continue
        for sel in split_top_level(prelude, ","):
            sel_norm = " ".join(sel.split())
            decls.extend(
                _extract_custom_props(
                    body,
                    label,
                    sel_norm,
                    body_line,
                    order_counter,
                    is_inline=0,
                    is_unlayered=1 if in_layer is None else 0,
                    layer_order=layer_registry.get(in_layer, 0) if in_layer else 0,
                    specificity=_selector_specificity(sel_norm),
                )
            )
    return decls


def _extract_custom_props(
    body: str,
    label: str,
    selector: str,
    base_line: int,
    order_counter: list[int],
    is_inline: int,
    is_unlayered: int,
    layer_order: int,
    specificity: tuple[int, int, int],
) -> list[CssDecl]:
    decls: list[CssDecl] = []
    # Split body on top-level ';' while tracking line numbers and skipping nested blocks.
    i = 0
    n = len(body)
    line = base_line
    while i < n:
        while i < n and (body[i].isspace() or body[i] == ";"):
            if body[i] == "\n":
                line += 1
            i += 1
        if i >= n:
            break
        stmt_start = i
        stmt_line = line
        paren = 0
        brace = 0
        quote: str | None = None
        while i < n:
            ch = body[i]
            if quote:
                if ch == "\\" and i + 1 < n:
                    line += body[i : i + 2].count("\n")
                    i += 2
                    continue
                if ch == quote:
                    quote = None
            else:
                if ch in ("'", '"'):
                    quote = ch
                elif ch == "(":
                    paren += 1
                elif ch == ")":
                    paren = max(0, paren - 1)
                elif ch == "{":
                    brace += 1
                elif ch == "}":
                    brace = max(0, brace - 1)
                    if brace == 0:
                        i += 1
                        break
                elif ch == ";" and paren == 0 and brace == 0:
                    i += 1
                    break
            if ch == "\n":
                line += 1
            i += 1
        stmt = body[stmt_start:i].strip().rstrip(";").strip()
        if not stmt.startswith("--") or "{" in stmt:
            continue
        colon = stmt.find(":")
        if colon < 0:
            continue
        prop = stmt[:colon].strip()
        val = " ".join(stmt[colon + 1 :].split())
        if val.endswith("!important"):
            val = val[:-10].strip()
        order_counter[0] += 1
        decls.append(
            CssDecl(
                name=prop,
                value=val,
                source=f"{label}:{stmt_line}",
                selector=selector,
                is_inline=is_inline,
                is_unlayered=is_unlayered,
                layer_order=layer_order,
                specificity=specificity,
                order=order_counter[0],
            )
        )
    return decls


def selector_matches_portal(
    selector: str, dark: bool, accent: str, custom_skin: bool = False
) -> tuple[bool, bool]:
    """Return (matches, is_body_override) for Portal root context."""
    sel = " ".join(selector.split())
    if sel == "@theme":
        return (True, False)
    if sel in (":root[data-shell='portal'] body", ':root[data-shell="portal"] body'):
        return (True, True)
    # Reject any selector with descendant/child combinators or pseudo-elements.
    # First ignore whitespace inside [...] or :not(...) / :is(...).
    if _has_combinator_outside_parens(sel):
        return (False, False)
    # Strip :not(...) and verify every inner compound does NOT match our state.
    for nm in re.finditer(r":not\(([^()]*)\)", sel):
        inner = nm.group(1).strip()
        # Any branch matching means :not(...) fails.
        for branch in inner.split(","):
            b = branch.strip()
            if _compound_matches(b, dark, accent, custom_skin=custom_skin):
                return (False, False)
    base = re.sub(r":not\([^()]*\)", "", sel)
    if ":is(" in base or ":has(" in base or ":where(" in base or "::" in base:
        return (False, False)
    return (_compound_matches(base, dark, accent, custom_skin=custom_skin), False)


def _has_combinator_outside_parens(sel: str) -> bool:
    depth_p = 0
    depth_b = 0
    for ch in sel:
        if ch == "(":
            depth_p += 1
        elif ch == ")":
            depth_p = max(0, depth_p - 1)
        elif ch == "[":
            depth_b += 1
        elif ch == "]":
            depth_b = max(0, depth_b - 1)
        elif depth_p == 0 and depth_b == 0 and (ch.isspace() or ch in ">+~"):
            return True
    return False


def _compound_matches(
    compound: str, dark: bool, accent: str, custom_skin: bool = False
) -> bool:
    # Portal root attributes: <html class="dark?" data-shell="portal" data-portal-accent="...?" data-custom-skin?>
    attrs: dict[str, str] = {"data-shell": "portal"}
    if accent != "blue":
        attrs["data-portal-accent"] = accent
    if custom_skin:
        attrs["data-custom-skin"] = ""
    classes = {"dark"} if dark else set()
    # Validate attribute selectors.
    for am in re.finditer(r"\[\s*([a-zA-Z0-9_-]+)\s*(?:=\s*(['\"])(.*?)\2)?\s*\]", compound):
        key, _, expected = am.group(1), am.group(2), am.group(3)
        if key not in attrs:
            return False
        if expected is not None and attrs[key] != expected:
            return False
    rem = re.sub(r"\[[^\]]+\]", "", compound)
    # Unsupported attribute operator (e.g. *=, ^=)
    if "[" in rem or "]" in rem:
        return False
    # Check IDs (root has no ID)
    if "#" in rem:
        return False
    # Check classes
    for cm in re.finditer(r"\.([a-zA-Z0-9_-]+)", rem):
        if cm.group(1) not in classes:
            return False
    rem = re.sub(r"\.[a-zA-Z0-9_-]+", "", rem)
    # Check pseudo-classes (only :root matches)
    for pm in re.finditer(r":([a-zA-Z0-9_-]+)", rem):
        if pm.group(1) != "root":
            return False
    rem = re.sub(r":[a-zA-Z0-9_-]+", "", rem)
    # Remaining type selector: must be empty or 'html'
    rem = rem.strip()
    return rem in ("", "html")


def resolve_var_expr(
    expr: str,
    env: dict[str, str],
    stack: frozenset[str] = frozenset(),
) -> tuple[str, list[str]]:
    """Expand CSS var(--name[, fallback]) chains with cycle guard and fallback.

    Returns (expanded_text, missing_or_cycle_reasons).
    """
    out: list[str] = []
    reasons: list[str] = []
    i = 0
    n = len(expr)
    while i < n:
        idx = expr.find("var(", i)
        if idx < 0:
            out.append(expr[i:])
            break
        # Ensure 'var(' isn't part of a longer identifier like 'myvar('.
        if idx > 0 and (expr[idx - 1].isalnum() or expr[idx - 1] in ("-", "_")):
            out.append(expr[i : idx + 4])
            i = idx + 4
            continue
        out.append(expr[i:idx])
        depth = 1
        j = idx + 4
        while j < n and depth > 0:
            if expr[j] == "(":
                depth += 1
            elif expr[j] == ")":
                depth -= 1
            j += 1
        if depth != 0:
            out.append(expr[idx:])
            reasons.append("unclosed var(")
            break
        inner = expr[idx + 4 : j - 1]
        comma_parts = _split_first_top_level_comma(inner)
        var_name = comma_parts[0].strip()
        fallback = comma_parts[1].strip() if len(comma_parts) == 2 else None
        if var_name in stack:
            reasons.append(f"cycle on {var_name}")
            out.append(f"var({inner})")
        elif var_name in env and env[var_name] != "":
            expanded, sub_reasons = resolve_var_expr(env[var_name], env, stack | {var_name})
            if sub_reasons and fallback is not None:
                # Try fallback only if the var was undefined; keep CSS behavior (cycle/invalid-at-computed-value).
                fb_exp, fb_reasons = resolve_var_expr(fallback, env, stack | {var_name})
                out.append(fb_exp)
                reasons.extend(fb_reasons)
            else:
                out.append(expanded)
                reasons.extend(sub_reasons)
        elif fallback is not None:
            fb_exp, fb_reasons = resolve_var_expr(fallback, env, stack | {var_name})
            out.append(fb_exp)
            reasons.extend(fb_reasons)
        else:
            reasons.append(f"undefined {var_name}")
            out.append(f"var({var_name})")
        i = j
    return ("".join(out), reasons)


def _split_first_top_level_comma(text: str) -> list[str]:
    depth = 0
    for i, ch in enumerate(text):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            return [text[:i], text[i + 1 :]]
    return [text]


# ---------------------------------------------------------------------------
# Token extraction pipeline
# ---------------------------------------------------------------------------


# The Portal transcript re-declares the conversation type scale on its own column, so the root
# cascade alone resolves the classic sizes. Each name must be found there when the file exists.
TRANSCRIPT_SCOPE = (
    ":root[data-shell='portal'] :is([data-slot='aui_thread-content'], [data-room-transcript])"
)
TRANSCRIPT_TYPE_PROPS = (
    "--conversation-text-base-size",
    "--conversation-tool-base-size",
    "--conversation-caption-base-size",
    "--conversation-base-line-height",
)


def _transcript_type_decls(
    desktop: Path, order_counter: list[int], layer_registry: dict[str, int]
) -> list[CssDecl]:
    """Lift the transcript's own type scale to the Portal root, where the tokens are resolved."""
    path = desktop / "src/components/assistant-ui/thread/redesign.css"
    if not path.is_file():
        return []
    decls = parse_css_declarations(
        path.read_text(encoding="utf-8"), "thread/redesign.css", order_counter, layer_registry
    )
    lifted = [
        dataclasses.replace(d, selector=":root[data-shell='portal']")
        for d in decls
        if d.name in TRANSCRIPT_TYPE_PROPS and " ".join(d.selector.split()) == TRANSCRIPT_SCOPE
    ]
    missing = set(TRANSCRIPT_TYPE_PROPS) - {d.name for d in lifted}
    if missing:
        raise ValueError(f"thread/redesign.css: transcript scope lacks {', '.join(sorted(missing))}")
    return lifted


def _collect_base_decls(desktop: Path) -> tuple[list[CssDecl], list[int], dict[str, int]]:
    """Collect CSS declarations from styles.css and redesign tokens (excluding skin customCSS)."""
    src = desktop / "src"
    order_counter = [0]
    layer_registry: dict[str, int] = {}
    base_decls: list[CssDecl] = []

    styles_path = src / "styles.css"
    if styles_path.is_file():
        base_decls.extend(
            parse_css_declarations(styles_path.read_text(encoding="utf-8"), "styles.css", order_counter, layer_registry)
        )

    tokens_dir = src / "app/redesign/tokens"
    tailwind_path = tokens_dir / "tailwind.css"
    if tailwind_path.is_file():
        base_decls.extend(
            parse_css_declarations(
                tailwind_path.read_text(encoding="utf-8"), "tokens/tailwind.css", order_counter, layer_registry
            )
        )

    index_path = tokens_dir / "index.css"
    token_files: list[Path] = []
    if index_path.is_file():
        tokens_root = tokens_dir.resolve()
        index_css = strip_css_comments_preserve_lines(index_path.read_text(encoding="utf-8"))
        for m in re.finditer(r"@import\s+(['\"])\.\/([^'\"]+\.css)\1\s*;", index_css):
            rel = m.group(2)
            p = (tokens_dir / rel).resolve()
            try:
                p.relative_to(tokens_root)
            except ValueError as exc:
                raise ValueError(f"CSS @import path escapes tokens directory: ./{rel}") from exc
            if p.is_file():
                token_files.append(p)
    else:
        token_files = sorted(tokens_dir.glob("*.css")) if tokens_dir.is_dir() else []

    for tf in token_files:
        base_decls.extend(
            parse_css_declarations(
                tf.read_text(encoding="utf-8"), f"tokens/{tf.name}", order_counter, layer_registry
            )
        )

    base_decls.extend(_transcript_type_decls(desktop, order_counter, layer_registry))
    return base_decls, order_counter, layer_registry


def collect_desktop_decls(desktop: Path) -> tuple[list[CssDecl], dict[str, dict[str, str]], dict[str, str]]:
    """Collect CSS declarations from styles.css, redesign tokens, and portal.ts."""
    base_decls, order_counter, layer_registry = _collect_base_decls(desktop)
    all_decls = list(base_decls)

    portal_path = desktop / "src/themes/portal.ts"
    portal_seeds: dict[str, dict[str, str]] = {"light": {}, "dark": {}}
    portal_seed_sources: dict[str, str] = {}
    if portal_path.is_file():
        light_c, dark_c, custom_css = parse_portal_ts(portal_path)
        if custom_css.strip():
            all_decls.extend(
                parse_css_declarations(custom_css, "themes/portal.ts(customCSS)", order_counter, layer_registry)
            )
        for mode_name, c, is_dark in (("light", light_c, False), ("dark", dark_c, True)):
            seeds = _build_theme_seeds(c, is_dark)
            portal_seeds[mode_name] = seeds
            for k in seeds:
                portal_seed_sources[k] = "themes/portal.ts + themes/context.tsx(applyTheme)"

    return all_decls, portal_seeds, portal_seed_sources


def cascade_tokens(
    all_decls: list[CssDecl],
    portal_seeds: dict[str, dict[str, str]],
    portal_seed_sources: dict[str, str],
    dark: bool,
    accent: str,
    custom_skin: bool = False,
) -> dict[str, CssDecl]:
    winners: dict[str, tuple[tuple[int, int, int, tuple[int, int, int], int], CssDecl]] = {}
    mode_key = "dark" if dark else "light"

    def consider(d: CssDecl) -> None:
        key = (d.is_inline, d.is_unlayered, d.layer_order, d.specificity, d.order)
        prev = winners.get(d.name)
        if prev is None or key >= prev[0]:
            winners[d.name] = (key, d)

    for d in all_decls:
        matches, is_body_override = selector_matches_portal(d.selector, dark, accent, custom_skin=custom_skin)
        if not matches:
            continue
        if is_body_override:
            # Mirrors bridge.css:49 `:root[data-shell='portal'] body { --ui-success: ... }`
            # beating inline `:root` `--ui-success` for everything inside <body>.
            d = dataclasses.replace(d, is_inline=2)
        consider(d)

    for idx, (name, val) in enumerate(portal_seeds.get(mode_key, {}).items()):
        consider(
            CssDecl(
                name=name,
                value=val,
                source=portal_seed_sources.get(name, "themes/context.tsx"),
                selector=":root(inline)",
                is_inline=1,
                is_unlayered=1,
                layer_order=0,
                specificity=(1, 0, 0),
                order=1_000_000 + idx,
            )
        )
    return {k: v[1] for k, v in winners.items()}


def classify_dimension(name: str, val: float, unit: str) -> str | None:
    n = name.lstrip("-").lower()
    if n.startswith(("z-", "portal-layer-")) and unit == "":
        return "z_index"
    if ("weight" in n) and unit == "":
        return "font_weights"
    if "radius" in n and "scalar" not in n and unit == "px":
        return "radii_px"
    if n.endswith("-line-height") or n.endswith("-line") or n == "dt-line-height" or n == "conversation-line-height" or n == "conversation-caption-line-height":
        if unit == "px":
            return "line_heights_px"
        if unit == "":
            return "line_heights_ratio"
    if n.endswith("-letter-spacing") or "tracking" in n or n == "dt-letter-spacing":
        if unit == "px":
            return "letter_spacing_px"
        if unit == "em":
            return "letter_spacing_em"
        if unit == "" and val == 0.0:
            return "letter_spacing_px"
    if (
        (n.startswith("portal-type-") and n.endswith("-size"))
        or n.startswith("text-ds-")
        or n.endswith("-font-size")
        or n.endswith("-label-size")
        or n.endswith("-wordmark-size")
        or n.endswith("-base-size")
        or n in ("portal-sidebar-caption", "portal-type-field-touch-min")
    ) and unit == "px":
        return "font_sizes_px"
    if n.startswith("portal-motion-") and unit == "ms":
        return "durations_ms"
    if ("opacity" in n or n in ("dock-glow-scale", "radius-scalar", "composer-ring-strength", "dt-spacing-mul", "spacing-mul", "backdrop-invert-mul", "disclosure-caret-rest")) and unit == "":
        return "opacities"
    if unit == "px":
        return "spacing_px"
    return None


_SKIN_SEED_FIELDS: tuple[tuple[str, str, str | None], ...] = (
    ("background", "background", None),
    ("sidebar_border", "sidebarBorder", "border"),
    ("card", "card", None),
    ("card_foreground", "cardForeground", None),
    ("popover", "popover", None),
    ("popover_foreground", "popoverForeground", None),
    ("muted", "muted", None),
    ("muted_foreground", "mutedForeground", None),
    ("border", "border", None),
    ("foreground", "foreground", None),
    ("accent", "accent", None),
    ("accent_foreground", "accentForeground", None),
    ("primary", "primary", None),
    ("primary_foreground", "primaryForeground", None),
    ("secondary", "secondary", None),
    ("secondary_foreground", "secondaryForeground", None),
    ("input", "input", None),
    ("ring", "ring", None),
    ("destructive", "destructive", None),
    ("destructive_foreground", "destructiveForeground", None),
    ("user_bubble", "userBubble", "popover"),
    ("user_bubble_border", "userBubbleBorder", "border"),
)

# (rust_field, css_var_without_dashes, fallback_seed_key_for_minimal_fixtures_only)
_SKIN_ROLE_FIELDS: tuple[tuple[str, str, str | None], ...] = (
    ("window", "portal-surface-canvas", "background"),
    ("canvas", "portal-surface-canvas", "background"),
    ("sidebar", "portal-sidebar-background", "sidebarBackground"),
    ("stage", "portal-surface-stage", "background"),
    ("divider", "portal-stroke-divider", "border"),
    ("surface_tint", "portal-surface-tint", None),
    ("surface_card", "portal-surface-card", "card"),
    ("surface_elevated", "portal-surface-elevated", "popover"),
    ("surface_floating", "portal-surface-floating", "popover"),
    ("composer_fill", "portal-composer-fill", "popover"),
    ("surface_chrome", "portal-surface-chrome", "background"),
    ("surface_chrome_hover", "portal-surface-chrome-hover", "accent"),
    ("surface_chrome_pressed", "portal-surface-chrome-pressed", "muted"),
    ("text_chrome", "portal-text-chrome", "mutedForeground"),
    ("surface_stage_veil", "portal-surface-stage-veil", "background"),
    ("surface_stage_veil_conversation", "portal-surface-stage-veil-conversation", "background"),
    ("surface_collection", "portal-surface-collection", "card"),
    ("welcome_card", "portal-welcome-card", "card"),
    ("text_primary", "portal-text-primary", "foreground"),
    ("text_secondary", "portal-text-secondary", "mutedForeground"),
    ("text_tertiary", "portal-text-tertiary", "mutedForeground"),
    ("text_quaternary", "portal-text-quaternary", "mutedForeground"),
    ("stroke_hairline", "portal-stroke-hairline", "border"),
    ("stroke_edge", "portal-stroke-edge", "sidebarBorder"),
    ("stroke_control", "portal-stroke-control", "border"),
    ("stroke_field", "portal-stroke-field", "input"),
    ("stroke_strong", "portal-stroke-strong", "border"),
    ("sidebar_row_selected", "portal-sidebar-row-selected", "accent"),
    ("sidebar_row_selected_rule", "portal-sidebar-row-selected-rule", "border"),
)

_SKIN_PALETTE_FIELD_ORDER: tuple[str, ...] = (
    "window",
    "canvas",
    "background",
    "sidebar",
    "sidebar_border",
    "stage",
    "card",
    "card_foreground",
    "popover",
    "popover_foreground",
    "muted",
    "muted_foreground",
    "border",
    "divider",
    "foreground",
    "accent",
    "accent_foreground",
    "primary",
    "primary_foreground",
    "secondary",
    "secondary_foreground",
    "input",
    "ring",
    "destructive",
    "destructive_foreground",
    "user_bubble",
    "user_bubble_border",
    "surface_tint",
    "surface_card",
    "surface_elevated",
    "surface_floating",
    "composer_fill",
    "surface_chrome",
    "surface_chrome_hover",
    "surface_chrome_pressed",
    "text_chrome",
    "surface_stage_veil",
    "surface_stage_veil_conversation",
    "surface_collection",
    "welcome_card",
    "text_primary",
    "text_secondary",
    "text_tertiary",
    "text_quaternary",
    "stroke_hairline",
    "stroke_edge",
    "stroke_control",
    "stroke_field",
    "stroke_strong",
    "sidebar_row_selected",
    "sidebar_row_selected_rule",
)


def _extract_skin_palettes(
    desktop: Path,
    base_decls: list[CssDecl],
    base_order: int,
    base_layers: dict[str, int],
    portal_paired_colors: dict[str, tuple[int, int]],
) -> dict[str, dict[str, Any]]:
    skins: dict[str, dict[str, Any]] = {}
    for skin_name in BUILTIN_CUSTOM_SKINS:
        parsed = parse_builtin_skin_preset(desktop, skin_name)
        if parsed is None:
            continue
        light_c, dark_c, custom_css, source, synthesized_light = parsed
        skin_order = [base_order]
        skin_layers = dict(base_layers)
        skin_decls = list(base_decls)
        if custom_css.strip():
            skin_decls.extend(
                parse_css_declarations(
                    custom_css, f"themes/presets.ts({skin_name}Theme.customCSS)", skin_order, skin_layers
                )
            )
        skin_seeds = {
            "light": _build_theme_seeds(light_c, False),
            "dark": _build_theme_seeds(dark_c, True),
        }
        seed_sources = {k: source for k in skin_seeds["dark"]}

        def resolve_skin_mode(is_dark: bool) -> dict[str, int]:
            winners = cascade_tokens(skin_decls, skin_seeds, seed_sources, is_dark, "blue", custom_skin=True)
            env = {k: d.value for k, d in winners.items()}
            resolved: dict[str, int] = {}
            for name in sorted(winners):
                expanded, var_reasons = resolve_var_expr(winners[name].value, env, frozenset({name}))
                if var_reasons:
                    continue
                try:
                    resolved[name[2:]] = rgba_to_u32(parse_css_color(expanded))
                except ValueError:
                    continue
            return resolved

        light_resolved = resolve_skin_mode(False)
        dark_resolved = resolve_skin_mode(True)

        def seed_u32(cmap: dict[str, str], key: str, default_key: str | None) -> int:
            raw = cmap.get(key)
            if raw is None and default_key is not None:
                raw = cmap.get(default_key)
            if raw is None:
                if key == "sidebarBackground":
                    raw = cmap["background"]
                elif key == "sidebarBorder":
                    raw = cmap["border"]
                else:
                    raise ValueError(f"skin {skin_name!r} missing required color slot {key!r}")
            return rgba_to_u32(parse_css_color(raw))

        palette: dict[str, tuple[int, int]] = {}
        for field, seed_key, default_key in _SKIN_SEED_FIELDS:
            palette[field] = (
                seed_u32(light_c, seed_key, default_key),
                seed_u32(dark_c, seed_key, default_key),
            )

        for field, css_key, fallback_seed in _SKIN_ROLE_FIELDS:
            lv = light_resolved.get(css_key)
            dv = dark_resolved.get(css_key)
            if lv is not None and dv is not None:
                palette[field] = (lv, dv)
            elif lv is not None:
                palette[field] = (lv, lv)
            elif dv is not None:
                palette[field] = (dv, dv)
            elif css_key in portal_paired_colors:
                raise ValueError(f"skin {skin_name!r} failed to resolve CSS role --{css_key}")
            elif fallback_seed is not None:
                palette[field] = (
                    seed_u32(light_c, fallback_seed, None),
                    seed_u32(dark_c, fallback_seed, None),
                )
            else:
                palette[field] = (0x00000000, 0x00000000)

        all_names = sorted(set(light_resolved) | set(dark_resolved))
        overrides: dict[str, tuple[int, int]] = {}
        for cname in all_names:
            lv = light_resolved.get(cname)
            dv = dark_resolved.get(cname)
            if lv is not None and dv is not None:
                pair = (lv, dv)
            elif lv is not None:
                pair = (lv, lv)
            elif dv is not None:
                pair = (dv, dv)
            else:
                continue
            if portal_paired_colors.get(cname) != pair:
                overrides[cname] = pair

        skins[skin_name] = {
            "source": source,
            "synthesized_light": synthesized_light,
            "palette": palette,
            "overrides": overrides,
        }
    return skins


def extract_tokens(desktop: Path) -> dict[str, Any]:
    base_decls, base_order_counter, base_layers = _collect_base_decls(desktop)
    all_decls = list(base_decls)
    portal_order = [base_order_counter[0]]
    portal_layers = dict(base_layers)
    portal_path = desktop / "src/themes/portal.ts"
    portal_seeds: dict[str, dict[str, str]] = {"light": {}, "dark": {}}
    portal_seed_sources: dict[str, str] = {}
    if portal_path.is_file():
        light_c, dark_c, custom_css = parse_portal_ts(portal_path)
        if custom_css.strip():
            all_decls.extend(
                parse_css_declarations(custom_css, "themes/portal.ts(customCSS)", portal_order, portal_layers)
            )
        for mode_name, c, is_dark in (("light", light_c, False), ("dark", dark_c, True)):
            seeds = _build_theme_seeds(c, is_dark)
            portal_seeds[mode_name] = seeds
            for k in seeds:
                portal_seed_sources[k] = "themes/portal.ts + themes/context.tsx(applyTheme)"

    def resolve_mode(dark: bool, accent: str) -> dict[str, Any]:
        winners = cascade_tokens(all_decls, portal_seeds, portal_seed_sources, dark, accent)
        env = {k: d.value for k, d in winners.items()}
        colors: dict[str, int] = {}
        color_sources: dict[str, str] = {}
        dims: dict[str, dict[str, Any]] = {
            "spacing_px": {},
            "radii_px": {},
            "font_sizes_px": {},
            "font_weights": {},
            "line_heights_px": {},
            "line_heights_ratio": {},
            "letter_spacing_px": {},
            "letter_spacing_em": {},
            "z_index": {},
            "durations_ms": {},
            "opacities": {},
        }
        unresolved_colors: list[dict[str, str]] = []
        unresolved_non_scalar: list[dict[str, str]] = []

        for name in sorted(winners):
            decl = winners[name]
            short = name[2:]
            expanded, var_reasons = resolve_var_expr(decl.value, env, frozenset({name}))
            if var_reasons:
                entry = {
                    "name": name,
                    "raw": decl.value,
                    "expanded": expanded,
                    "reason": "; ".join(sorted(set(var_reasons))),
                    "source": decl.source,
                }
                if looks_like_color(name, expanded) or looks_like_color(name, decl.value):
                    unresolved_colors.append(entry)
                else:
                    unresolved_non_scalar.append(entry)
                continue

            # Try scalar dimension first for clearly non-color values (avoids treating '0' or '1' oddly).
            color_err: str | None = None
            try:
                rgba = parse_css_color(expanded)
                colors[short] = rgba_to_u32(rgba)
                color_sources[short] = decl.source
                continue
            except ValueError as exc:
                color_err = str(exc)

            dim = parse_scalar_dim(expanded)
            if dim is not None:
                bucket = classify_dimension(name, dim[0], dim[1])
                if bucket is not None:
                    if bucket == "font_weights":
                        dims[bucket][short] = int(round(dim[0]))
                    elif bucket == "z_index":
                        dims[bucket][short] = int(round(dim[0]))
                    elif bucket == "durations_ms":
                        dims[bucket][short] = int(round(dim[0]))
                    else:
                        dims[bucket][short] = dim[0]
                    continue

            entry = {
                "name": name,
                "raw": decl.value,
                "expanded": expanded,
                "reason": color_err if looks_like_color(name, expanded) else _classify_unresolved_reason(expanded),
                "source": decl.source,
            }
            if looks_like_color(name, expanded):
                unresolved_colors.append(entry)
            else:
                unresolved_non_scalar.append(entry)

        return {
            "total": len(winners),
            "colors": colors,
            "color_sources": color_sources,
            "dims": dims,
            "unresolved_colors": unresolved_colors,
            "unresolved_non_scalar": unresolved_non_scalar,
        }

    light = resolve_mode(False, "blue")
    dark = resolve_mode(True, "blue")

    # Resolve across all 8 Portal accents to capture brand-retinted tokens.
    accent_maps: list[tuple[dict[str, int], dict[str, int]]] = [(light["colors"], dark["colors"])]
    for acc in PORTAL_ACCENTS[1:]:
        al = resolve_mode(False, acc)["colors"]
        ad = resolve_mode(True, acc)["colors"]
        accent_maps.append((al, ad))

    all_color_names = sorted(set(light["colors"]) | set(dark["colors"]))
    paired_colors: dict[str, tuple[int, int]] = {}
    for cname in all_color_names:
        lv = light["colors"].get(cname)
        dv = dark["colors"].get(cname)
        if lv is not None and dv is not None:
            paired_colors[cname] = (lv, dv)
        elif lv is not None:
            paired_colors[cname] = (lv, lv)
        elif dv is not None:
            paired_colors[cname] = (dv, dv)

    accent_colors: dict[str, list[tuple[int, int]]] = {}
    for cname in all_color_names:
        if all(cname in al and cname in ad for al, ad in accent_maps):
            row = [(al[cname], ad[cname]) for al, ad in accent_maps]
            if len(set(row)) > 1:
                accent_colors[cname] = row

    # Merge dimensions (use light/dark pairs for opacities; dark/light values match for layout scales).
    dims_out: dict[str, dict[str, Any]] = {}
    for bucket in (
        "spacing_px",
        "radii_px",
        "font_sizes_px",
        "font_weights",
        "line_heights_px",
        "line_heights_ratio",
        "letter_spacing_px",
        "letter_spacing_em",
        "z_index",
        "durations_ms",
    ):
        merged = dict(dark["dims"][bucket])
        for k, v in light["dims"][bucket].items():
            merged.setdefault(k, v)
        dims_out[bucket] = dict(sorted(merged.items()))

    op_names = sorted(set(light["dims"]["opacities"]) | set(dark["dims"]["opacities"]))
    dims_out["opacities"] = {
        k: (
            float(light["dims"]["opacities"].get(k, dark["dims"]["opacities"][k])),
            float(dark["dims"]["opacities"].get(k, light["dims"]["opacities"][k])),
        )
        for k in op_names
    }

    skins = _extract_skin_palettes(
        desktop, base_decls, base_order_counter[0], base_layers, paired_colors
    )

    return {
        "light": light,
        "dark": dark,
        "paired_colors": paired_colors,
        "accent_colors": accent_colors,
        "dims": dims_out,
        "skins": skins,
    }


def _classify_unresolved_reason(val: str) -> str:
    low = val.lower()
    if low.startswith(("linear-gradient(", "radial-gradient(", "conic-gradient(")):
        return "css gradient (non-scalar)"
    if "clamp(" in low or "min(" in low or "max(" in low or re.search(r"\d(?:vw|vh|dvh|dvw|cqi|cqw)\b", low):
        return "responsive css math function"
    if low.startswith("env("):
        return "runtime css env() inset"
    if low.startswith(("cubic-bezier(", "steps(")):
        return "css timing function"
    if "inset " in low or (re.match(r"^[+-]?\d", low) and ("rgb(" in low or "color-mix(" in low or "transparent" in low)):
        return "css box-shadow"
    if low.endswith("%"):
        return "percentage knob (non-color)"
    if re.fullmatch(r"\d+\s+\d+\s+\d+", low):
        return "bare rgb channel tuple"
    if "," in val or "'" in val or '"' in val:
        return "font-family stack or list"
    return "non-color css string"


def _generated_header_and_version(commit: str, baseline: str | None) -> tuple[str, str, str]:
    version = baseline or commit
    suffix = f" (baseline={baseline})" if baseline else ""
    rerun = (
        f"python3 tools/gen_design.py --ref {baseline} --write"
        if baseline
        else "python3 tools/gen_design.py --write"
    )
    return (
        f"// @generated by tools/gen_design.py from Hermes Desktop {commit}{suffix}.",
        f"// Do not edit by hand; rerun `{rerun}`.",
        version,
    )


def render_tokens_rs(tokens: dict[str, Any], commit: str, baseline: str | None = None) -> str:
    light = tokens["light"]
    dark = tokens["dark"]
    paired: dict[str, tuple[int, int]] = tokens["paired_colors"]
    accents: dict[str, list[tuple[int, int]]] = tokens["accent_colors"]
    dims = tokens["dims"]
    hdr_src, hdr_rerun, version = _generated_header_and_version(commit, baseline)

    lines: list[str] = [
        hdr_src,
        hdr_rerun,
        "",
        "/// Resolved light and dark 8-bit sRGB color pair encoded as `0xRRGGBBAA`.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "pub struct ColorPair {",
        "    pub light: u32,",
        "    pub dark: u32,",
        "}",
        "",
        "/// Resolved light and dark scalar pair.",
        "#[derive(Clone, Copy, Debug, PartialEq)]",
        "pub struct ScalarPair {",
        "    pub light: f32,",
        "    pub dark: f32,",
        "}",
        "",
        "#[allow(dead_code)]",
        f"pub const SOURCE_COMMIT: &str = {rust_escape_str(commit)};",
        "#[allow(dead_code)]",
        f"pub const GENERATED_VERSION: &str = {rust_escape_str(version)};",
        "#[allow(dead_code)]",
        f"pub const RESOLVED_COLOR_COUNT: usize = {len(paired)};",
        "#[allow(dead_code)]",
        f"pub const UNRESOLVED_COLOR_LIGHT_COUNT: usize = {len(light['unresolved_colors'])};",
        "#[allow(dead_code)]",
        f"pub const UNRESOLVED_COLOR_DARK_COUNT: usize = {len(dark['unresolved_colors'])};",
        "",
        "#[allow(dead_code)]",
        "pub const ACCENT_NAMES: [&str; 8] = [",
        "    " + ", ".join(rust_escape_str(a) for a in PORTAL_ACCENTS) + ",",
        "];",
        "",
        "#[inline]",
        "fn lookup<T: Copy>(table: &[(&str, T)], name: &str) -> Option<T> {",
        '    let key = name.strip_prefix("--").unwrap_or(name);',
        "    table.binary_search_by_key(&key, |&(k, _)| k).ok().map(|i| table[i].1)",
        "}",
        "",
        "/// All statically resolved color custom properties (sorted by name without `--`).",
        "#[allow(dead_code)]",
        "pub const COLORS: &[(&str, ColorPair)] = &[",
    ]
    for name in sorted(paired):
        lv, dv = paired[name]
        lines.append(
            f"    ({rust_escape_str(name)}, ColorPair {{ light: 0x{lv:08x}, dark: 0x{dv:08x} }}),"
        )
    lines.extend(
        [
            "];",
            "",
            "/// Look up a resolved color token by CSS custom property name (with or without `--`).",
            "#[allow(dead_code)]",
            "pub fn color(name: &str) -> Option<ColorPair> {",
            "    lookup(COLORS, name)",
            "}",
            "",
            "/// Color tokens that vary across the 8 Portal accents (in `ACCENT_NAMES` order).",
            "#[allow(dead_code)]",
            "pub const ACCENT_COLORS: &[(&str, [ColorPair; 8])] = &[",
        ]
    )
    for name in sorted(accents):
        row = accents[name]
        entries = ", ".join(f"ColorPair {{ light: 0x{lv:08x}, dark: 0x{dv:08x} }}" for lv, dv in row)
        lines.append(f"    ({rust_escape_str(name)}, [{entries}]),")
    lines.extend(
        [
            "];",
            "",
            "/// Look up an accent-varying color token by CSS name and accent index (`0..8`).",
            "#[allow(dead_code)]",
            "pub fn accent_color(name: &str, accent_index: usize) -> Option<ColorPair> {",
            "    if accent_index >= ACCENT_NAMES.len() {",
            "        return None;",
            "    }",
            '    let key = name.strip_prefix("--").unwrap_or(name);',
            "    ACCENT_COLORS",
            "        .binary_search_by_key(&key, |&(k, _)| k)",
            "        .ok()",
            "        .map(|i| ACCENT_COLORS[i].1[accent_index])",
            "}",
            "",
            "#[allow(dead_code)]",
            "pub mod colors {",
            "    use super::ColorPair;",
        ]
    )
    color_consts, _ = make_unique_const_names(sorted(paired))
    for name in sorted(paired):
        lv, dv = paired[name]
        lines.append(
            f"    pub const {color_consts[name]}: ColorPair = ColorPair {{ light: 0x{lv:08x}, dark: 0x{dv:08x} }};"
        )
    lines.extend(["}", ""])

    def emit_scalar_table(
        const_name: str,
        fn_name: str,
        mod_name: str,
        rust_type: str,
        data: dict[str, Any],
        formatter: Any,
    ) -> None:
        lines.append("#[allow(dead_code)]")
        lines.append(f"pub const {const_name}: &[(&str, {rust_type})] = &[")
        for k in sorted(data):
            lines.append(f"    ({rust_escape_str(k)}, {formatter(data[k])}),")
        lines.append("];")
        lines.append("")
        lines.append("#[allow(dead_code)]")
        lines.append(f"pub fn {fn_name}(name: &str) -> Option<{rust_type}> {{")
        lines.append(f"    lookup({const_name}, name)")
        lines.append("}")
        lines.append("")
        lines.append("#[allow(dead_code)]")
        lines.append(f"pub mod {mod_name} {{")
        cnames, _ = make_unique_const_names(sorted(data))
        for k in sorted(data):
            lines.append(f"    pub const {cnames[k]}: {rust_type} = {formatter(data[k])};")
        lines.append("}")
        lines.append("")

    emit_scalar_table("SPACING_PX", "spacing_px", "spacing", "f32", dims["spacing_px"], fmt_f32)
    emit_scalar_table("RADII_PX", "radius_px", "radius", "f32", dims["radii_px"], fmt_f32)
    emit_scalar_table("FONT_SIZES_PX", "font_size_px", "font_size", "f32", dims["font_sizes_px"], fmt_f32)
    emit_scalar_table("FONT_WEIGHTS", "font_weight", "font_weight", "u16", dims["font_weights"], str)
    emit_scalar_table("LINE_HEIGHTS_PX", "line_height_px", "line_height_px", "f32", dims["line_heights_px"], fmt_f32)
    emit_scalar_table("LINE_HEIGHTS_RATIO", "line_height_ratio", "line_height_ratio", "f32", dims["line_heights_ratio"], fmt_f32)
    emit_scalar_table("LETTER_SPACING_PX", "letter_spacing_px", "letter_spacing_px", "f32", dims["letter_spacing_px"], fmt_f32)
    emit_scalar_table("LETTER_SPACING_EM", "letter_spacing_em", "letter_spacing_em", "f32", dims["letter_spacing_em"], fmt_f32)
    emit_scalar_table("Z_INDEX", "z_index", "z_index", "i32", dims["z_index"], str)
    emit_scalar_table("DURATIONS_MS", "duration_ms", "duration_ms", "u32", dims["durations_ms"], str)

    lines.append("#[allow(dead_code)]")
    lines.append("pub const OPACITIES: &[(&str, ScalarPair)] = &[")
    for k in sorted(dims["opacities"]):
        lv, dv = dims["opacities"][k]
        lines.append(f"    ({rust_escape_str(k)}, ScalarPair {{ light: {fmt_f32(lv)}, dark: {fmt_f32(dv)} }}),")
    lines.append("];")
    lines.append("")
    lines.append("#[allow(dead_code)]")
    lines.append("pub fn opacity(name: &str) -> Option<ScalarPair> {")
    lines.append("    lookup(OPACITIES, name)")
    lines.append("}")
    lines.append("")

    skins: dict[str, dict[str, Any]] = tokens.get("skins", {})
    lines.extend(_render_skins_rs(skins))
    return "\n".join(lines)


def _render_skins_rs(skins: dict[str, dict[str, Any]]) -> list[str]:
    ordered_names = [name for name in BUILTIN_CUSTOM_SKINS if name in skins]
    all_names = ["portal", *ordered_names]
    out: list[str] = [
        "/// Built-in custom skin palettes (`0xRRGGBBAA`) extracted from Hermes Desktop.",
        "///",
        "/// The default `portal` skin uses the top-level `colors` module and `COLORS` table.",
        "/// Non-Portal skins (`noir`, `mono`) cascade through `:root[data-shell='portal'][data-custom-skin]`",
        "/// with `--portal-surface-tint: transparent`.",
        "#[allow(dead_code)]",
        "pub mod skins {",
        "    use super::ColorPair;",
        "",
        "    /// Registered built-in skin identifiers (default `portal` first).",
        "    pub const SKIN_NAMES: &[&str] = &[",
        "        " + ", ".join(rust_escape_str(n) for n in all_names) + ",",
        "    ];",
        "",
        "    /// Resolved light/dark palette pairs (`0xRRGGBBAA`) for a built-in custom skin.",
        "    ///",
        "    /// Preset slot fields (`background`, `card`, `popover`, `muted`, `border`,",
        "    /// `foreground`, `muted_foreground`, `accent`, `primary`, `secondary`,",
        "    /// `input`, `ring`, `destructive`, `sidebar_border`, `user_bubble`, etc.)",
        "    /// come directly from `apps/desktop/src/themes/presets.ts` (and",
        "    /// `apps/shared/src/theme-presets.ts`, with `themes/context.tsx`",
        "    /// `synthLightColors` for dark-only presets in light mode).",
        "    ///",
        "    /// Resolved shell role fields (`window`, `canvas`, `sidebar`, `stage`,",
        "    /// `divider`, `surface_tint`, `surface_*`, `composer_fill`, `text_*`,",
        "    /// `stroke_*`, `sidebar_row_selected*`) come from cascading those seeds",
        "    /// and the skin's `customCSS` through `[data-custom-skin]`.",
        "    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
        "    pub struct SkinPalette {",
    ]
    for field in _SKIN_PALETTE_FIELD_ORDER:
        out.append(f"        pub {field}: ColorPair,")
    out.extend(
        [
            "    }",
            "",
            "    /// Look up the static palette struct for a built-in custom skin by name.",
            "    pub const fn palette(name: &str) -> Option<&'static SkinPalette> {",
            "        match name.as_bytes() {",
        ]
    )
    for name in ordered_names:
        out.append(f'            b"{name}" => Some(&{name}::PALETTE),')
    out.extend(
        [
            "            _ => None,",
            "        }",
            "    }",
            "",
            "    /// Look up a skin-overridden CSS color token by skin name and CSS property name",
            "    /// (with or without `--`). For `\"portal\"`, returns the base `colors` token.",
            "    pub fn color(skin: &str, name: &str) -> Option<ColorPair> {",
            "        match skin {",
            '            "portal" => super::color(name),',
        ]
    )
    for name in ordered_names:
        out.append(f"            {rust_escape_str(name)} => {name}::color(name),")
    out.extend(
        [
            "            _ => None,",
            "        }",
            "    }",
        ]
    )

    for name in ordered_names:
        entry = skins[name]
        palette: dict[str, tuple[int, int]] = entry["palette"]
        overrides: dict[str, tuple[int, int]] = entry["overrides"]
        source = entry["source"]
        out.extend(
            [
                "",
                f"    /// `{name}` skin palette extracted from `{source}`.",
                "    #[allow(dead_code)]",
                f"    pub mod {name} {{",
                "        use super::{ColorPair, SkinPalette};",
                "",
                f"        pub const NAME: &str = {rust_escape_str(name)};",
                "        pub const IS_CUSTOM_SKIN: bool = true;",
                f"        pub const OVERRIDE_COUNT: usize = {len(overrides)};",
                "",
            ]
        )
        for field in _SKIN_PALETTE_FIELD_ORDER:
            lv, dv = palette[field]
            cname = field.upper()
            out.append(
                f"        pub const {cname}: ColorPair = ColorPair {{ light: 0x{lv:08x}, dark: 0x{dv:08x} }};"
            )
        out.extend(
            [
                "",
                "        pub const PALETTE: SkinPalette = SkinPalette {",
            ]
        )
        for field in _SKIN_PALETTE_FIELD_ORDER:
            out.append(f"            {field}: {field.upper()},")
        out.extend(
            [
                "        };",
                "",
                "        /// Resolved CSS color custom properties differing from default `portal`",
                "        /// (sorted by name without `--`).",
                "        pub const OVERRIDES: &[(&str, ColorPair)] = &[",
            ]
        )
        for cname in sorted(overrides):
            lv, dv = overrides[cname]
            out.append(
                f"            ({rust_escape_str(cname)}, ColorPair {{ light: 0x{lv:08x}, dark: 0x{dv:08x} }}),"
            )
        out.extend(
            [
                "        ];",
                "",
                "        /// Look up a resolved color override for this skin by CSS custom property name",
                "        /// (with or without `--`).",
                "        pub fn color(name: &str) -> Option<ColorPair> {",
                "            super::super::lookup(OVERRIDES, name)",
                "        }",
                "    }",
            ]
        )

    out.extend(["}", ""])
    return out


# ---------------------------------------------------------------------------
# Package resolver (node_modules -> .pnpm -> pnpm v11 read-only store)
# ---------------------------------------------------------------------------


def parse_lockfile_integrities(lock_path: Path, pkg_versions: dict[str, str]) -> dict[str, str]:
    """Read exact sha512 integrity strings for `pkg@version` from pnpm-lock.yaml."""
    out: dict[str, str] = {}
    if not lock_path.is_file():
        return out
    wanted = {f"{pkg}@{ver}": pkg for pkg, ver in pkg_versions.items() if ver}
    if not wanted:
        return out
    lines = lock_path.read_text(encoding="utf-8", errors="replace").splitlines()
    for i, line in enumerate(lines):
        stripped = line.strip()
        if not stripped.endswith(":"):
            continue
        key = stripped[:-1].strip("'\"")
        if key in wanted:
            for j in range(i + 1, min(i + 5, len(lines))):
                m = re.search(r"integrity:\s*(sha\d+-[A-Za-z0-9+/=]+)", lines[j])
                if m:
                    out[key] = m.group(1)
                    break
    return out


class PackageResolver:
    def __init__(
        self,
        desktop: Path,
        extra_node_modules: list[Path],
        pnpm_store: Path | None,
    ) -> None:
        self.desktop = desktop
        self.repo_root = desktop.parent.parent if (desktop.parent.name == "apps") else desktop.parent
        self.pkg_versions = self._load_versions()
        self.integrities = parse_lockfile_integrities(self.repo_root / "pnpm-lock.yaml", self.pkg_versions)
        self.node_modules_roots: list[Path] = []
        for candidate in [
            desktop / "node_modules",
            self.repo_root / "node_modules",
            *extra_node_modules,
        ]:
            if candidate.is_dir() and candidate not in self.node_modules_roots:
                self.node_modules_roots.append(candidate)

        self.pnpm_store = pnpm_store
        if self.pnpm_store is None:
            for env_store in (
                os.environ.get("PNPM_STORE_PATH"),
                os.environ.get("npm_config_store_dir"),
            ):
                if env_store and (Path(env_store) / "v11/index.db").is_file():
                    self.pnpm_store = Path(env_store) / "v11"
                    break
                if env_store and (Path(env_store) / "index.db").is_file():
                    self.pnpm_store = Path(env_store)
                    break
            if self.pnpm_store is None:
                default_store = Path.home() / ".local/share/pnpm/store/v11"
                if (default_store / "index.db").is_file():
                    self.pnpm_store = default_store

        self._store_conn: sqlite3.Connection | None = None
        self._store_blobs: dict[str, bytes] = {}
        self.resolution_log: dict[str, str] = {}

    def _load_versions(self) -> dict[str, str]:
        pkg_json = self.desktop / "package.json"
        if not pkg_json.is_file():
            return {}
        data = json.loads(pkg_json.read_text(encoding="utf-8"))
        out: dict[str, str] = {}
        for section in ("dependencies", "devDependencies"):
            for k, v in data.get(section, {}).items():
                if isinstance(v, str):
                    out[k] = v.lstrip("^~")
        return out

    def version_of(self, pkg: str) -> str:
        return self.pkg_versions.get(pkg, "")

    def close(self) -> None:
        if self._store_conn is not None:
            self._store_conn.close()
            self._store_conn = None

    def _find_in_node_modules(self, pkg: str) -> Path | None:
        ver = self.version_of(pkg)
        for nm in self.node_modules_roots:
            direct = nm / pkg
            if direct.is_dir():
                if ver:
                    pkg_json = direct / "package.json"
                    if pkg_json.is_file():
                        try:
                            installed = json.loads(pkg_json.read_text(encoding="utf-8")).get("version")
                            if isinstance(installed, str) and installed != ver:
                                direct = None
                        except (OSError, json.JSONDecodeError):
                            pass
                if direct is not None:
                    return direct
            pnpm_dir = nm / ".pnpm"
            if pnpm_dir.is_dir():
                escaped = pkg.replace("/", "+")
                prefix = f"{escaped}@{ver}" if ver else f"{escaped}@"
                for entry in sorted(pnpm_dir.iterdir()):
                    if entry.name == prefix or entry.name.startswith(prefix + "_") or (not ver and entry.name.startswith(prefix)):
                        cand = entry / "node_modules" / pkg
                        if cand.is_dir():
                            return cand
        return None

    def _get_store_blob(self, pkg: str) -> bytes | None:
        if self.pnpm_store is None:
            return None
        if pkg in self._store_blobs:
            return self._store_blobs[pkg]
        ver = self.version_of(pkg)
        if not ver:
            return None
        if self._store_conn is None:
            db_path = self.pnpm_store / "index.db"
            if not db_path.is_file():
                return None
            self._store_conn = sqlite3.connect(f"{db_path.resolve().as_uri()}?mode=ro", uri=True)
        pkg_ver = f"{pkg}@{ver}"
        integrity = self.integrities.get(pkg_ver)
        row = None
        if integrity:
            key = f"{integrity}\t{pkg_ver}"
            row = self._store_conn.execute("SELECT data FROM package_index WHERE key = ?", (key,)).fetchone()
            if row is None:
                alias = self._store_conn.execute(
                    "SELECT target FROM package_index_alias WHERE key = ?", (key,)
                ).fetchone()
                if alias:
                    row = self._store_conn.execute(
                        "SELECT data FROM package_index WHERE key = ?", (alias[0],)
                    ).fetchone()
        if row is None:
            escaped_pkg_ver = pkg_ver.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
            row = self._store_conn.execute(
                "SELECT data FROM package_index WHERE key LIKE ? ESCAPE '\\' ORDER BY key LIMIT 1",
                (f"%\t{escaped_pkg_ver}",),
            ).fetchone()
        if row is None:
            return None
        self._store_blobs[pkg] = row[0]
        return row[0]

    def _read_from_store(self, pkg: str, rel_path: str) -> bytes | None:
        assert self.pnpm_store is not None
        blob = self._get_store_blob(pkg)
        if blob is None:
            return None
        target = rel_path.encode("utf-8")
        n = len(target)
        pos = 0
        files_root = self.pnpm_store / "files"
        while True:
            idx = blob.find(target, pos)
            if idx < 0:
                return None
            header_ok = (
                (n <= 31 and idx >= 1 and blob[idx - 1] == 0xA0 + n)
                or (n <= 255 and idx >= 2 and blob[idx - 2] == 0xD9 and blob[idx - 1] == n)
                or (n <= 65535 and idx >= 3 and blob[idx - 3] == 0xDA and int.from_bytes(blob[idx - 2 : idx], "big") == n)
            )
            if header_ok:
                window = blob[idx + n : idx + n + 220]
                m = re.search(rb"\xd9\x80([0-9a-f]{128})", window)
                if m:
                    digest = m.group(1).decode("ascii")
                    for suffix in ("", "-exec"):
                        fpath = files_root / digest[:2] / (digest[2:] + suffix)
                        if fpath.is_file():
                            return fpath.read_bytes()
            pos = idx + 1

    def read_package_file(self, pkg: str, rel_path: str) -> tuple[bytes, str]:
        rel = Path(rel_path)
        if rel.is_absolute() or ".." in rel.parts or "\\" in rel_path or "\x00" in rel_path:
            raise ValueError(f"package file path escapes package root: {pkg}/{rel_path}")
        pkg_dir = self._find_in_node_modules(pkg)
        if pkg_dir is not None:
            pkg_root = pkg_dir.resolve()
            fpath = (pkg_dir / rel).resolve()
            try:
                fpath.relative_to(pkg_root)
            except ValueError as exc:
                raise ValueError(f"package file path escapes package root: {pkg}/{rel_path}") from exc
            if fpath.is_file():
                self.resolution_log[pkg] = "node_modules"
                return (fpath.read_bytes(), f"node_modules:{pkg}/{rel_path}")
        if self.pnpm_store is not None:
            data = self._read_from_store(pkg, rel_path)
            if data is not None:
                self.resolution_log[pkg] = "pnpm_store_v11"
                ver = self.version_of(pkg)
                return (data, f"pnpm_store:{pkg}@{ver}/{rel_path}")
        raise FileNotFoundError(
            f"Could not locate {pkg}/{rel_path} (version {self.version_of(pkg) or 'unknown'}) "
            f"in node_modules or pnpm store. Pass --node-modules or run pnpm install."
        )

    def find_esbuild_entry(self) -> Path | None:
        pkg_dir = self._find_in_node_modules("esbuild")
        if pkg_dir is None:
            return None
        for rel in ("lib/main.js", "lib/main.mjs"):
            cand = pkg_dir / rel
            if cand.is_file():
                return cand
        return None


# ---------------------------------------------------------------------------
# SVG icon extraction
# ---------------------------------------------------------------------------

SVG_ATTR_MAP = {
    "strokeWidth": "stroke-width",
    "strokeLinecap": "stroke-linecap",
    "strokeLinejoin": "stroke-linejoin",
    "strokeMiterlimit": "stroke-miterlimit",
    "strokeDasharray": "stroke-dasharray",
    "strokeDashoffset": "stroke-dashoffset",
    "strokeOpacity": "stroke-opacity",
    "fillRule": "fill-rule",
    "fillOpacity": "fill-opacity",
    "clipRule": "clip-rule",
    "clipPath": "clip-path",
    "stopColor": "stop-color",
    "stopOpacity": "stop-opacity",
    "shapeRendering": "shape-rendering",
    "textAnchor": "text-anchor",
    "fontFamily": "font-family",
    "fontSize": "font-size",
    "fontWeight": "font-weight",
    "dominantBaseline": "dominant-baseline",
    "colorInterpolationFilters": "color-interpolation-filters",
    "floodColor": "flood-color",
    "floodOpacity": "flood-opacity",
}


# Design-file provenance comments embed a private design document id; drop them from
# emitted SVGs. Every other comment (and all geometry) is preserved verbatim.
_DESIGN_FILE_COMMENT_RE = re.compile(rb"<!--\s*Figma\b(?:(?!-->).)*-->[ \t]*(?:\r?\n)?", re.DOTALL)


def strip_design_file_comments(data: bytes) -> bytes:
    """Remove `<!-- Figma <file id> ... -->` comments from SVG source bytes."""
    return _DESIGN_FILE_COMMENT_RE.sub(b"", data)


def read_brand_asset(path: Path) -> bytes:
    """Read a brand asset as emitted (SVGs lose design-file comments; other bytes are verbatim)."""
    data = path.read_bytes()
    return strip_design_file_comments(data) if path.suffix.lower() == ".svg" else data


def normalize_svg_whitespace(svg: str) -> str:
    """Normalize only whitespace outside quoted attribute values; preserve all geometry/attrs."""
    s = svg.replace("\r\n", "\n").replace("\r", "\n").strip()
    # Collapse runs of whitespace between tags into nothing, leaving attribute values untouched.
    s = re.sub(r">\s+<", "><", s)
    # Collapse internal newlines/indent inside tags (outside quotes).
    out: list[str] = []
    quote: str | None = None
    in_tag = False
    prev_space = False
    for ch in s:
        if quote:
            out.append(ch)
            if ch == quote:
                quote = None
            prev_space = False
        elif in_tag:
            if ch in ("'", '"'):
                quote = ch
                out.append(ch)
                prev_space = False
            elif ch == ">":
                if out and out[-1] == " ":
                    out.pop()
                out.append(">")
                in_tag = False
                prev_space = False
            elif ch.isspace():
                if not prev_space:
                    out.append(" ")
                    prev_space = True
            else:
                out.append(ch)
                prev_space = False
        else:
            if ch == "<":
                in_tag = True
                prev_space = False
                out.append(ch)
            elif ch.isspace():
                if not prev_space:
                    out.append(" ")
                    prev_space = True
            else:
                out.append(ch)
                prev_space = False
    return "".join(out).strip() + "\n"


def extract_view_box(svg: str) -> str:
    m = re.search(r'\bviewBox\s*=\s*(["\'])(.*?)\1', svg)
    if m:
        return m.group(2)
    mw = re.search(r'\bwidth\s*=\s*(["\'])(.*?)\1', svg)
    mh = re.search(r'\bheight\s*=\s*(["\'])(.*?)\1', svg)
    if mw and mh:
        return f"0 0 {mw.group(2)} {mh.group(2)} (implicit)"
    return ""


def _xml_attr_escape(val: Any) -> str:
    s = str(val)
    return s.replace("&", "&amp;").replace('"', "&quot;").replace("<", "&lt;").replace(">", "&gt;")


def _parse_js_icon_node(source_js: str) -> list[list[Any]]:
    m = re.search(r"const\s+__iconNode\s*=\s*(\[[\s\S]*?\])\s*;", source_js)
    if not m:
        raise ValueError("__iconNode array not found")
    raw = m.group(1)
    # Quote unquoted JS identifier keys (only outside double-quoted strings).
    raw = _quote_js_object_keys(raw)
    raw = re.sub(r",\s*([}\]])", r"\1", raw)
    return json.loads(raw)


def _quote_js_object_keys(js: str) -> str:
    out: list[str] = []
    i = 0
    n = len(js)
    while i < n:
        ch = js[i]
        if ch in ('"', "'"):
            quote = ch
            buf = ['"']
            i += 1
            while i < n:
                c = js[i]
                if c == "\\" and i + 1 < n:
                    buf.append(c)
                    buf.append(js[i + 1])
                    i += 2
                    continue
                if c == quote:
                    i += 1
                    break
                if c == '"' and quote == "'":
                    buf.append('\\"')
                else:
                    buf.append(c)
                i += 1
            buf.append('"')
            out.append("".join(buf))
            continue
        if ch in ("{", ","):
            out.append(ch)
            i += 1
            ws_start = i
            while i < n and js[i].isspace():
                i += 1
            out.append(js[ws_start:i])
            km = re.match(r"([A-Za-z_$][A-Za-z0-9_$-]*)\s*:", js[i:])
            if km:
                out.append(f'"{km.group(1)}":')
                i += km.end()
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _render_icon_nodes(root_attrs: dict[str, Any], nodes: list[list[Any]]) -> str:
    def fmt_attrs(attrs: dict[str, Any]) -> str:
        parts: list[str] = []
        for k, v in attrs.items():
            if k == "key":
                continue
            svg_k = SVG_ATTR_MAP.get(k, k)
            parts.append(f'{svg_k}="{_xml_attr_escape(v)}"')
        return " ".join(parts)

    children: list[str] = []
    for node in nodes:
        tag = node[0]
        attrs = node[1] if len(node) > 1 and isinstance(node[1], dict) else {}
        attr_s = fmt_attrs(attrs)
        if attr_s:
            children.append(f"<{tag} {attr_s}/>")
        else:
            children.append(f"<{tag}/>")
    return f"<svg {fmt_attrs(root_attrs)}>{''.join(children)}</svg>\n"


def _parse_js_object_literal(source_js: str, var_name: str) -> dict[str, Any]:
    m = re.search(rf"\b(?:var|const|let)\s+{re.escape(var_name)}\s*=\s*\{{", source_js)
    if not m:
        raise ValueError(f"{var_name} not found")
    depth = 1
    i = m.end()
    while i < len(source_js) and depth > 0:
        if source_js[i] == "{":
            depth += 1
        elif source_js[i] == "}":
            depth -= 1
        i += 1
    raw = source_js[m.end() - 1 : i]
    raw = _quote_js_object_keys(raw)
    raw = re.sub(r",\s*([}\]])", r"\1", raw)
    return json.loads(raw)


def extract_pixel_inline_icons(registry_path: Path) -> dict[str, str]:
    """Extract custom inline Pixelarticons SVGs defined in src/lib/pixel-icon-registry.ts."""
    if not registry_path.is_file():
        return {}
    text = registry_path.read_text(encoding="utf-8")
    # Map component symbol -> svg markup
    comp_svgs: dict[str, str] = {}
    for m in re.finditer(r"const\s+(Px[A-Za-z0-9_]+)\s*:[\s\S]*?createElement\(\s*'svg'\s*,\s*\{([\s\S]*?)\}\s*,([\s\S]*?)\n\s*\)", text):
        sym, svg_props, children_src = m.group(1), m.group(2), m.group(3)
        vb = re.search(r"viewBox\s*:\s*'([^']+)'", svg_props)
        fill = re.search(r"fill\s*:\s*'([^']+)'", svg_props)
        w = re.search(r"width\s*:\s*(\d+)", svg_props)
        h = re.search(r"height\s*:\s*(\d+)", svg_props)
        paths = re.findall(r"createElement\(\s*'path'\s*,\s*\{\s*d\s*:\s*'([^']+)'\s*\}\s*\)", children_src)
        if not paths:
            continue
        root = {
            "xmlns": "http://www.w3.org/2000/svg",
            "width": w.group(1) if w else "24",
            "height": h.group(1) if h else "24",
            "fill": fill.group(1) if fill else "currentColor",
            "viewBox": vb.group(1) if vb else "0 0 24 24",
        }
        nodes = [["path", {"d": d}] for d in paths]
        comp_svgs[sym] = _render_icon_nodes(root, nodes)

    # Map exported registry keys -> component svg
    out: dict[str, str] = {}
    reg_m = re.search(r"export\s+const\s+PIXEL_ICONS\s*=\s*\{([\s\S]*?)\}\s*(?:as\s+const)?", text)
    if reg_m:
        for em in re.finditer(r"(?:'([^']+)'|([a-zA-Z0-9_-]+))\s*:\s*(Px[A-Za-z0-9_]+)", reg_m.group(1)):
            key = em.group(1) or em.group(2)
            sym = em.group(3)
            if sym in comp_svgs:
                out[key] = comp_svgs[sym]
    return out


def extract_portal_status_glyphs(glyph_tsx_path: Path) -> dict[str, str]:
    """Extract inline `<svg data-glyph="...">` icons from portal-status-glyph.tsx."""
    if not glyph_tsx_path.is_file():
        return {}
    text = glyph_tsx_path.read_text(encoding="utf-8")
    out: dict[str, str] = {}
    for m in re.finditer(r"<svg\b([\s\S]*?)>([\s\S]*?)</svg>", text):
        open_attrs, body = m.group(1), m.group(2)
        gm = re.search(r'\bdata-glyph="([^"]+)"', open_attrs)
        vm = re.search(r'\bviewBox="([^"]+)"', open_attrs)
        if not gm or not vm:
            continue
        view_box = vm.group(1).strip()
        vb_parts = view_box.split()
        if len(vb_parts) != 4:
            raise ValueError(f"unexpected viewBox on data-glyph={gm.group(1)!r}: {view_box!r}")
        nodes: list[list[Any]] = []
        for cm in re.finditer(r"<([a-zA-Z][a-zA-Z0-9]*)\b([\s\S]*?)/>", body):
            attrs = dict(re.findall(r'\b([a-zA-Z][a-zA-Z0-9:-]*)="([^"]*)"', cm.group(2)))
            nodes.append([cm.group(1), attrs])
        if not nodes:
            continue
        root = {
            "xmlns": "http://www.w3.org/2000/svg",
            "width": vb_parts[2],
            "height": vb_parts[3],
            "viewBox": view_box,
        }
        out[gm.group(1)] = _render_icon_nodes(root, nodes)
    return out


_SVG_NUM_RE = re.compile(r"[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?")
_SVG_SUBPATH_RE = re.compile(r"[Mm][^Mm]*")
_SVG_CMD_CHARS = frozenset("MmZzLlHhVvCcSsQqTtAa")
_SVG_PATH_ALLOWED_RE = re.compile(r"^[MmZzLlHhVvCcSsQqTtAa0-9.+eE,\-\s]+$")
_SVG_NON_DRAWABLE_TAGS = frozenset({"defs", "clipPath", "mask", "symbol", "pattern"})


def _svg_local_tag(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _fmt_svg_decimal(value: Decimal) -> str:
    text = format(value.normalize(), "f")
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return "0" if text in ("", "-0") else text


def _skip_svg_wsp_comma(text: str, pos: int) -> int:
    n = len(text)
    while pos < n and text[pos] in " \t\r\n,":
        pos += 1
    return pos


def _parse_moveto_start(d: str) -> tuple[str, Decimal, Decimal, int]:
    if not d or d[0] not in ("M", "m"):
        raise ValueError(f"SVG subpath must start with M/m, got {d[:16]!r}")
    cmd = d[0]
    pos = _skip_svg_wsp_comma(d, 1)
    mx = _SVG_NUM_RE.match(d, pos)
    if mx is None:
        raise ValueError(f"missing x coordinate after {cmd!r}: {d[:32]!r}")
    pos = _skip_svg_wsp_comma(d, mx.end())
    my = _SVG_NUM_RE.match(d, pos)
    if my is None:
        raise ValueError(f"missing y coordinate after {cmd!r}: {d[:32]!r}")
    return (cmd, Decimal(mx.group(0)), Decimal(my.group(0)), my.end())


def _collect_drawable_paths(el: ET.Element, inherited_fill_rule: str) -> list[tuple[ET.Element, str]]:
    tag = _svg_local_tag(el.tag)
    if tag in _SVG_NON_DRAWABLE_TAGS:
        return []
    fill_rule = el.attrib.get("fill-rule", inherited_fill_rule).strip().lower()
    if tag == "path":
        return [(el, fill_rule)]
    out: list[tuple[ET.Element, str]] = []
    for child in el:
        out.extend(_collect_drawable_paths(child, fill_rule))
    return out


def svg_luminance_cutout_mask(svg_text: str) -> str:
    """Derive a monochrome evenodd alpha-mask SVG from a two-layer luminance cutout SVG.

    Upstream Portal renders `catalog-wing-retro.svg` with CSS `mask-mode: luminance`:
    a bright base silhouette (`path[0]`) overlaid by identical dark `evenodd`
    layers (`path[1]` and optional matching `path[2]`) that share `path[0]`'s
    outer contour `sub[0]` and punch out interior feather cutouts. Dropping
    `sub[0]` and anchoring the first interior subpath at `sub[0]`'s closed start
    point yields the exact monochrome alpha mask for GPUI's `svg()`.
    """
    root = ET.fromstring(svg_text)
    if _svg_local_tag(root.tag) != "svg":
        raise ValueError(f"expected <svg> root element, got <{_svg_local_tag(root.tag)}>")
    width = root.attrib.get("width", "").strip()
    height = root.attrib.get("height", "").strip()
    if not width or not height:
        raise ValueError("luminance-cutout source SVG must declare width and height")
    view_box = root.attrib.get("viewBox", "").strip() or f"0 0 {width} {height}"

    drawable = _collect_drawable_paths(root, "nonzero")
    if len(drawable) < 2:
        raise ValueError(f"expected at least 2 drawable <path> elements, got {len(drawable)}")
    base_el, _ = drawable[0]
    mask_el, mask_fill_rule = drawable[1]
    if mask_fill_rule != "evenodd":
        raise ValueError(f"expected evenodd fill-rule on cutout path, got {mask_fill_rule!r}")
    base_fill = base_el.attrib.get("fill", "").strip()
    mask_fill = mask_el.attrib.get("fill", "").strip()
    if base_fill and mask_fill and _rel_lum(base_fill) <= _rel_lum(mask_fill):
        raise ValueError(f"expected brighter base path than cutout path ({base_fill!r} vs {mask_fill!r})")

    d0 = base_el.attrib.get("d", "").strip()
    d1 = mask_el.attrib.get("d", "").strip()
    if not d0 or not d1:
        raise ValueError("luminance-cutout source paths must have non-empty d attributes")
    for extra_el, _ in drawable[2:]:
        if extra_el.attrib.get("d", "").strip() != d1:
            raise ValueError("unexpected extra drawable <path> differing from cutout path[1]")

    sub0_match = _SVG_SUBPATH_RE.match(d0)
    if sub0_match is None:
        raise ValueError("base path[0] does not start with an SVG moveto subpath")
    sub0 = sub0_match.group(0)
    if not d1.startswith(sub0):
        raise ValueError("cutout path[1] does not begin with base path[0]'s outer subpath")

    sub0_stripped = sub0.rstrip()
    if sub0_stripped.lower().count("z") != 1 or sub0_stripped[-1] not in ("z", "Z"):
        raise ValueError("outer subpath sub[0] must be closed once at its end with z/Z")

    # Closing sub[0] with z/Z restores currentpoint to its initial moveto (x0, y0);
    # an initial relative `m` starts from (0, 0) per SVG path semantics.
    _, x0, y0, _ = _parse_moveto_start(sub0_stripped)

    # Trailing micro-subpaths on path[0] (in catalog-wing-retro.svg, two specks
    # totaling 0.18275 sq units near (57.55, 68.75)) coincide with cutouts in
    # path[1] with 0.01-unit rounding drift (57.55 vs 57.56), so omit them to
    # avoid evenodd slivers and keep the exact 1,839 interior cutout subpaths.
    rest = d1[len(sub0) :].lstrip()
    if not rest:
        raise ValueError("cutout path[1] has no interior subpaths after outer sub[0]")
    if rest[0] == "M":
        mask_d = rest
    elif rest[0] == "m":
        _, dx, dy, after_dy = _parse_moveto_start(rest)
        mx = _fmt_svg_decimal(x0 + dx)
        my = _fmt_svg_decimal(y0 + dy)
        tail_start = _skip_svg_wsp_comma(rest, after_dy)
        # Implicit coordinate pairs after `m` are relative `l`, whereas after `M`
        # they are absolute `L`; emit explicit `l` when coordinates follow directly.
        implicit_l = "l" if tail_start < len(rest) and rest[tail_start] not in _SVG_CMD_CHARS else ""
        sep = "" if my.startswith("-") else " "
        mask_d = f"M{mx}{sep}{my}{implicit_l}{rest[tail_start:]}"
    else:
        raise ValueError(f"interior subpath after sub[0] must start with M/m, got {rest[:16]!r}")

    if not _SVG_PATH_ALLOWED_RE.fullmatch(mask_d):
        raise ValueError("derived mask path contains disallowed SVG path characters")

    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{_xml_attr_escape(width)}" '
        f'height="{_xml_attr_escape(height)}" viewBox="{_xml_attr_escape(view_box)}">'
        f'<path fill="currentColor" fill-rule="evenodd" d="{mask_d}"/></svg>\n'
    )


def load_icon_specs(icon_list_path: Path | None) -> list[dict[str, str]]:
    if icon_list_path is None:
        return [dict(item) for item in STARTER_ICONS]
    raw = json.loads(icon_list_path.read_text(encoding="utf-8"))
    if isinstance(raw, dict) and "icons" in raw:
        raw = raw["icons"]
    if not isinstance(raw, list):
        raise ValueError(f"--icon-list must be a JSON array (or {{'icons': [...]}}): {icon_list_path}")
    specs: list[dict[str, str]] = []
    file_sources = ("file", "file-luminance-cutout")
    for entry in raw:
        if isinstance(entry, str) and ":" in entry:
            source, icon = entry.split(":", 1)
            name = Path(icon).stem if source in file_sources else icon
            specs.append({"name": name, "variant": to_pascal_case(name), "source": source, "icon": icon, "usage": ""})
        elif isinstance(entry, dict):
            source = str(entry["source"])
            icon = str(entry["icon"])
            name = str(entry.get("name") or (Path(icon).stem if source in file_sources else icon))
            variant = str(entry.get("variant") or to_pascal_case(name))
            specs.append({"name": name, "variant": variant, "source": source, "icon": icon, "usage": str(entry.get("usage", ""))})
        else:
            raise ValueError(f"invalid icon spec entry: {entry!r}")
    return specs


def extract_icons(desktop: Path, resolver: PackageResolver, specs: list[dict[str, str]]) -> dict[str, Any]:
    inline_pixel = extract_pixel_inline_icons(desktop / "src/lib/pixel-icon-registry.ts")
    portal_status_glyphs = extract_portal_status_glyphs(desktop / "src/components/ui/portal-status-glyph.tsx")
    lucide_defaults: dict[str, Any] | None = None
    tabler_defaults: dict[str, Any] | None = None
    repo_root = desktop.parent.parent if desktop.parent.name == "apps" else desktop.parent
    repo_root_resolved = repo_root.resolve()

    svgs: dict[str, bytes] = {}
    items: list[dict[str, Any]] = []
    seen_names: set[str] = set()
    seen_variants: set[str] = set()

    for spec in specs:
        name = spec["name"].strip()
        variant = spec["variant"].strip()
        source = spec["source"].strip()
        icon = spec["icon"].strip()
        usage = spec.get("usage", "")
        if not re.fullmatch(r"[a-zA-Z0-9._-]+", name):
            raise ValueError(f"invalid icon file name: {name!r}")
        if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]*", variant):
            raise ValueError(f"invalid icon enum variant: {variant!r}")
        if name in seen_names:
            raise ValueError(f"duplicate icon name: {name}")
        if variant in seen_variants:
            raise ValueError(f"duplicate icon enum variant: {variant}")
        seen_names.add(name)
        seen_variants.add(variant)

        pkg_ver = resolver.version_of(source)
        origin = ""

        if source in ("file", "file-luminance-cutout"):
            cand = (desktop / icon).resolve()
            try:
                rel_to_repo = cand.relative_to(repo_root_resolved)
            except ValueError as exc:
                raise ValueError(f"icon file path escapes repository root: {icon}") from exc
            if not cand.is_file():
                raise FileNotFoundError(f"custom SVG not found: {cand}")
            svg_text = strip_design_file_comments(cand.read_bytes()).decode("utf-8")
            if source == "file-luminance-cutout":
                svg_text = svg_luminance_cutout_mask(svg_text)
            origin = f"repo:{rel_to_repo.as_posix()}"
            pkg_ver = "local"

        elif source == "pixelarticons":
            data, origin = resolver.read_package_file("pixelarticons", f"svg/{icon}.svg")
            svg_text = data.decode("utf-8")

        elif source == "pixelarticons-inline":
            if icon not in inline_pixel:
                raise KeyError(f"inline pixel icon not found in pixel-icon-registry.ts: {icon}")
            svg_text = inline_pixel[icon]
            origin = "desktop:src/lib/pixel-icon-registry.ts"
            pkg_ver = "local"

        elif source == "portal-status-glyph":
            if icon not in portal_status_glyphs:
                raise KeyError(f"status glyph not found in portal-status-glyph.tsx: {icon}")
            svg_text = portal_status_glyphs[icon]
            origin = "desktop:src/components/ui/portal-status-glyph.tsx"
            pkg_ver = "local"

        elif source == "@vscode/codicons":
            data, origin = resolver.read_package_file("@vscode/codicons", f"src/icons/{icon}.svg")
            svg_text = data.decode("utf-8")

        elif source == "lucide-react":
            if lucide_defaults is None:
                try:
                    dbytes, _ = resolver.read_package_file("lucide-react", "dist/esm/defaultAttributes.js")
                    lucide_defaults = _parse_js_object_literal(dbytes.decode("utf-8"), "defaultAttributes")
                except FileNotFoundError:
                    lucide_defaults = {
                        "xmlns": "http://www.w3.org/2000/svg",
                        "width": 24,
                        "height": 24,
                        "viewBox": "0 0 24 24",
                        "fill": "none",
                        "stroke": "currentColor",
                        "strokeWidth": 2,
                        "strokeLinecap": "round",
                        "strokeLinejoin": "round",
                    }
            kebab = re.sub(r"([a-z0-9])([A-Z])", r"\1-\2", icon).lower()
            data, origin = resolver.read_package_file("lucide-react", f"dist/esm/icons/{kebab}.js")
            nodes = _parse_js_icon_node(data.decode("utf-8"))
            svg_text = _render_icon_nodes(lucide_defaults, nodes)

        elif source == "@tabler/icons-react":
            if tabler_defaults is None:
                dbytes, _ = resolver.read_package_file("@tabler/icons-react", "dist/esm/defaultAttributes.mjs")
                tabler_defaults = _parse_js_object_literal(dbytes.decode("utf-8"), "defaultAttributes")
            sym = icon if icon.startswith("Icon") else "Icon" + to_pascal_case(icon)
            data, origin = resolver.read_package_file("@tabler/icons-react", f"dist/esm/icons/{sym}.mjs")
            js_text = data.decode("utf-8")
            kind_m = re.search(r'createReactComponent\(\s*"(outline|filled)"', js_text)
            kind = kind_m.group(1) if kind_m else "outline"
            nodes = _parse_js_icon_node(js_text)
            svg_text = _render_icon_nodes(tabler_defaults[kind], nodes)

        elif source == "@icons-pack/react-simple-icons":
            sym = icon if icon.startswith("Si") else "Si" + to_pascal_case(icon)
            data, origin = resolver.read_package_file("@icons-pack/react-simple-icons", f"icons/{sym}.mjs")
            js_text = data.decode("utf-8")
            vb_m = re.search(r'viewBox\s*:\s*"([^"]+)"', js_text)
            paths = re.findall(r'jsx\(\s*"path"\s*,\s*\{\s*d\s*:\s*"([^"]+)"\s*\}\s*\)', js_text)
            if not paths:
                raise ValueError(f"no <path> found in {sym}.mjs")
            root = {
                "xmlns": "http://www.w3.org/2000/svg",
                "width": 24,
                "height": 24,
                "fill": "currentColor",
                "viewBox": vb_m.group(1) if vb_m else "0 0 24 24",
            }
            svg_text = _render_icon_nodes(root, [["path", {"d": d}] for d in paths])

        else:
            raise ValueError(f"unsupported icon source: {source}")

        normalized = normalize_svg_whitespace(svg_text).encode("utf-8")
        filename = f"{name}.svg"
        svgs[filename] = normalized
        items.append(
            {
                "variant": variant,
                "name": name,
                "svg_file": filename,
                "source": source,
                "icon": icon,
                "package_version": pkg_ver,
                "origin": origin,
                "sha256": sha256_bytes(normalized),
                "bytes": len(normalized),
                "view_box": extract_view_box(svg_text),
                "usage": usage,
            }
        )

    items.sort(key=lambda x: x["variant"])
    return {
        "svgs": svgs,
        "items": items,
        "resolution_sources": dict(sorted(resolver.resolution_log.items())),
    }


def render_icons_rs(icons: dict[str, Any], svg_rel_prefix: str, commit: str, baseline: str | None = None) -> str:
    items = icons["items"]
    prefix = svg_rel_prefix.replace("\\", "/").rstrip("/")
    hdr_src, hdr_rerun, version = _generated_header_and_version(commit, baseline)
    lines: list[str] = [
        hdr_src,
        hdr_rerun,
        "",
        "#[allow(dead_code)]",
        f"pub const SOURCE_COMMIT: &str = {rust_escape_str(commit)};",
        "#[allow(dead_code)]",
        f"pub const GENERATED_VERSION: &str = {rust_escape_str(version)};",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]",
        "#[allow(dead_code)]",
        "pub enum Icon {",
    ]
    for it in items:
        lines.append(f"    {it['variant']},")
    lines.extend(
        [
            "}",
            "",
            "#[allow(dead_code)]",
            "impl Icon {",
            "    pub const ALL: &'static [Icon] = &[",
        ]
    )
    for it in items:
        lines.append(f"        Icon::{it['variant']},")
    lines.extend(
        [
            "    ];",
            "",
            "    pub const fn name(self) -> &'static str {",
            "        match self {",
        ]
    )
    for it in items:
        lines.append(f"            Icon::{it['variant']} => {rust_escape_str(it['name'])},")
    lines.extend(
        [
            "        }",
            "    }",
            "",
            "    pub const fn svg_path(self) -> &'static str {",
            "        match self {",
        ]
    )
    for it in items:
        rel = f"{prefix}/{it['svg_file']}" if prefix else it["svg_file"]
        lines.append(f"            Icon::{it['variant']} => {rust_escape_str(rel)},")
    lines.extend(
        [
            "        }",
            "    }",
            "",
            "    pub const fn svg_bytes(self) -> &'static [u8] {",
            "        match self {",
        ]
    )
    for it in items:
        rel = f"{prefix}/{it['svg_file']}" if prefix else it["svg_file"]
        lines.append(f"            Icon::{it['variant']} => include_bytes!({rust_escape_str(rel)}),")
    lines.extend(
        [
            "        }",
            "    }",
            "",
            "    pub fn from_name(name: &str) -> Option<Icon> {",
            "        match name {",
        ]
    )
    for it in sorted(items, key=lambda x: x["name"]):
        lines.append(f"            {rust_escape_str(it['name'])} => Some(Icon::{it['variant']}),")
    lines.extend(
        [
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# i18n extraction (Node + esbuild read-only bundle into scratch temp dir)
# ---------------------------------------------------------------------------

_NODE_I18N_DRIVER = r"""
import Module, { createRequire } from 'node:module';
import { existsSync, readFileSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [desktopDir, repoRoot, esbuildEntry, tmpDir] = process.argv.slice(2);
const req = createRequire(import.meta.url);

const makeProxy = () => {
  const fn = function () { return p; };
  const p = new Proxy(fn, {
    get: (_, k) => {
      if (k === Symbol.toPrimitive) return () => '';
      if (k === 'then') return undefined;
      if (k === '__esModule') return true;
      if (k === 'get') return () => undefined;
      if (k === 'subscribe' || k === 'listen') return () => (() => {});
      if (k === 'default') return p;
      return p;
    },
    apply: () => p,
    construct: () => p,
  });
  return p;
};
const stub = makeProxy();
const origLoad = Module._load;
Module._load = function (request) {
  try { return origLoad.apply(this, arguments); }
  catch { return stub; }
};

async function loadTs(entryFile) {
  const full = join(desktopDir, 'src/i18n', entryFile);
  if (!existsSync(full)) return null;
  if (esbuildEntry && existsSync(esbuildEntry)) {
    const esbuild = req(esbuildEntry);
    const alias = { '@': join(desktopDir, 'src') };
    const shared = join(repoRoot, 'apps/shared');
    const sharedPkg = join(shared, 'package.json');
    if (existsSync(sharedPkg)) {
      const { exports: sharedExports = {} } = JSON.parse(readFileSync(sharedPkg, 'utf8'));
      for (const [sub, file] of Object.entries(sharedExports)) {
        if (sub !== '.' && typeof file === 'string') {
          alias['@hermes/shared/' + sub.slice(2)] = join(shared, file);
        }
      }
      if (existsSync(join(shared, 'src/translucency.ts'))) {
        alias['@hermes/shared/translucency'] = join(shared, 'src/translucency.ts');
      }
      alias['@hermes/shared'] = join(shared, 'src/index.ts');
    }
    const extPlugin = {
      name: 'ext-bare',
      setup(build) {
        build.onResolve({ filter: /^[^./]/ }, args => {
          if (args.path.startsWith('node:')) return { path: args.path, external: true };
          if (args.path.startsWith('@/') || args.path === '@hermes/shared' || args.path.startsWith('@hermes/shared/')) {
            return null;
          }
          return { path: args.path, external: true };
        });
      },
    };
    const outfile = join(tmpDir, 'bundle-' + entryFile.replace(/[/\\.:]/g, '_') + '.cjs');
    await esbuild.build({
      entryPoints: [full],
      bundle: true,
      format: 'cjs',
      platform: 'node',
      target: 'node22',
      jsx: 'automatic',
      alias,
      plugins: [extPlugin],
      loader: {
        '.css': 'empty',
        '.svg': 'empty',
        '.png': 'empty',
        '.jpg': 'empty',
        '.jpeg': 'empty',
        '.avif': 'empty',
        '.webp': 'empty',
        '.woff': 'empty',
        '.woff2': 'empty',
        '.ttf': 'empty',
        '.otf': 'empty',
      },
      logLevel: 'silent',
      outfile,
    });
    try {
      return req(outfile);
    } finally {
      rmSync(outfile, { force: true });
    }
  }
  return await import(pathToFileURL(resolve(full)).href);
}

const isRecord = v => typeof v === 'object' && v !== null && !Array.isArray(v);

function mergeTrees(base, overlay) {
  if (!isRecord(overlay)) return overlay;
  const out = isRecord(base) ? { ...base } : {};
  for (const [k, v] of Object.entries(overlay)) {
    if (v === undefined) continue;
    out[k] = isRecord(v) && isRecord(out[k]) ? mergeTrees(out[k], v) : v;
  }
  return out;
}

function flatten(tree, prefix = '', out = {}) {
  if (isRecord(tree)) {
    for (const [k, v] of Object.entries(tree)) {
      flatten(v, prefix ? `${prefix}.${k}` : k, out);
    }
  } else if (prefix) {
    out[prefix] = tree;
  }
  return out;
}

function decodeJsEscapes(raw) {
  return raw.replace(
    /\\(?:\r?\n|x([0-9a-fA-F]{2})|u\{([0-9a-fA-F]+)\}|u([0-9a-fA-F]{4})|(.))/gs,
    (match, hx, ub, u4, ch) => {
      if (hx !== undefined) return String.fromCharCode(parseInt(hx, 16));
      if (ub !== undefined) {
        const cp = parseInt(ub, 16);
        return cp <= 0x10ffff ? String.fromCodePoint(cp) : match;
      }
      if (u4 !== undefined) return String.fromCharCode(parseInt(u4, 16));
      if (ch === undefined) return '';
      switch (ch) {
        case 'n': return '\n';
        case 'r': return '\r';
        case 't': return '\t';
        case '0': return '\0';
        case '\\': return '\\';
        case "'": return "'";
        case '"': return '"';
        case '`': return '`';
        case '$': return '$';
        default: return match;
      }
    }
  );
}

function templateBodyToHint(raw) {
  return raw.replace(
    /\\(?:\r?\n|x([0-9a-fA-F]{2})|u\{([0-9a-fA-F]+)\}|u([0-9a-fA-F]{4})|(.))|\$\{\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*\}/gs,
    (match, hx, ub, u4, ch, ident) => {
      if (ident !== undefined) return `{${ident}}`;
      return decodeJsEscapes(match);
    }
  );
}

function findMatchingBrace(src, openIdx) {
  let depth = 0;
  let quote = null;
  for (let i = openIdx; i < src.length; i++) {
    const ch = src[i];
    if (quote) {
      if (ch === '\\') { i++; continue; }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === '`') { quote = ch; continue; }
    if (ch === '{') depth++;
    else if (ch === '}') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findArrowBody(src) {
  let depth = 0;
  let quote = null;
  for (let i = 0; i < src.length - 1; i++) {
    const ch = src[i];
    if (quote) {
      if (ch === '\\') { i++; continue; }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === '`') { quote = ch; continue; }
    if (ch === '(' || ch === '[' || ch === '{') depth++;
    else if (ch === ')' || ch === ']' || ch === '}') depth = Math.max(0, depth - 1);
    else if (depth === 0 && ch === '=' && src[i + 1] === '>') {
      return src.slice(i + 2).trim();
    }
  }
  return null;
}

function stripOuterParens(src) {
  let s = src.trim();
  while (s.startsWith('(') && s.endsWith(')')) {
    let depth = 0;
    let quote = null;
    let closesAtEnd = true;
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      if (quote) {
        if (ch === '\\') { i++; continue; }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === "'" || ch === '"' || ch === '`') { quote = ch; continue; }
      if (ch === '(') depth++;
      else if (ch === ')') {
        depth--;
        if (depth === 0 && i < s.length - 1) { closesAtEnd = false; break; }
      }
    }
    if (!closesAtEnd || depth !== 0) break;
    s = s.slice(1, -1).trim();
  }
  return s;
}

function parseSimpleLiteralPrefix(src, pos, allowedParams) {
  if (pos >= src.length) return null;
  const q = src[pos];
  if (q === "'" || q === '"') {
    for (let i = pos + 1; i < src.length; i++) {
      if (src[i] === '\\') { i++; continue; }
      if (src[i] === q) {
        return { value: decodeJsEscapes(src.slice(pos + 1, i)), end: i + 1 };
      }
    }
    return null;
  }
  if (q === '`') {
    let out = '';
    let chunkStart = pos + 1;
    let i = pos + 1;
    while (i < src.length) {
      if (src[i] === '\\') { i += 2; continue; }
      if (src[i] === '`') {
        out += decodeJsEscapes(src.slice(chunkStart, i));
        return { value: out, end: i + 1 };
      }
      if (src[i] === '$' && src[i + 1] === '{') {
        const closeIdx = findMatchingBrace(src, i + 1);
        if (closeIdx === -1) return null;
        const expr = src.slice(i + 2, closeIdx).trim();
        if (!allowedParams.has(expr)) return null;
        out += decodeJsEscapes(src.slice(chunkStart, i)) + `{${expr}}`;
        i = closeIdx + 1;
        chunkStart = i;
        continue;
      }
      i++;
    }
    return null;
  }
  return null;
}

function parsePluralTernary(expr, countParam, allowedParams) {
  const s = stripOuterParens(expr);
  const esc = countParam.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const cm = s.match(new RegExp(`^(?:\\(\\s*)?${esc}\\s*(===|==|!==|!=)\\s*1(?:\\s*\\))?\\s*\\?\\s*`));
  if (!cm) return null;
  const op = cm[1];
  const first = parseSimpleLiteralPrefix(s, cm[0].length, allowedParams);
  if (!first) return null;
  let pos = first.end;
  while (pos < s.length && /\s/.test(s[pos])) pos++;
  if (s[pos] !== ':') return null;
  pos++;
  while (pos < s.length && /\s/.test(s[pos])) pos++;
  const second = parseSimpleLiteralPrefix(s, pos, allowedParams);
  if (!second || s.slice(second.end).trim() !== '') return null;
  return (op === '===' || op === '==')
    ? { one: first.value, other: second.value }
    : { one: second.value, other: first.value };
}

function extractPlural(src, countParam, allowedParams) {
  const rawBody = findArrowBody(src);
  if (!rawBody) return null;
  const body = stripOuterParens(rawBody.replace(/;+$/, ''));
  const direct = parsePluralTernary(body, countParam, allowedParams);
  if (direct) return direct;
  if (!body.startsWith('`')) return null;
  let one = '';
  let other = '';
  let chunkStart = 1;
  let sawPlural = false;
  let i = 1;
  while (i < body.length) {
    if (body[i] === '\\') { i += 2; continue; }
    if (body[i] === '`') {
      if (body.slice(i + 1).trim() !== '') return null;
      const tail = decodeJsEscapes(body.slice(chunkStart, i));
      one += tail;
      other += tail;
      return sawPlural ? { one, other } : null;
    }
    if (body[i] === '$' && body[i + 1] === '{') {
      const closeIdx = findMatchingBrace(body, i + 1);
      if (closeIdx === -1) return null;
      const head = decodeJsEscapes(body.slice(chunkStart, i));
      one += head;
      other += head;
      const expr = body.slice(i + 2, closeIdx).trim();
      if (allowedParams.has(expr)) {
        one += `{${expr}}`;
        other += `{${expr}}`;
      } else {
        const branch = parsePluralTernary(expr, countParam, allowedParams);
        if (!branch) return null;
        one += branch.one;
        other += branch.other;
        sawPlural = true;
      }
      i = closeIdx + 1;
      chunkStart = i;
      continue;
    }
    i++;
  }
  return null;
}

function extractZeroArgLiteral(src) {
  const rawBody = findArrowBody(src);
  if (!rawBody) return null;
  const body = stripOuterParens(rawBody.replace(/;+$/, ''));
  const lit = parseSimpleLiteralPrefix(body, 0, new Set());
  return lit && body.slice(lit.end).trim() === '' ? lit.value : null;
}

// Copy that holds `?`, `:` or `(` as plain text: its template has no conditional or call to lose,
// so the hint keeps the whole sentence.
const PLAIN_TEMPLATE_KEYS = new Set([
  'assistant.approval.alwaysDescription',
  'shell.statusbar.promptCache.missChildren',
  'shell.statusbar.promptCache.missCounts',
  'shell.statusbar.promptCache.missLastTokens',
  'shell.statusbar.promptCache.missRecached',
  'shell.statusbar.promptCache.missWritten',
]);

function inspectFn(fn, plainTemplate = false) {
  const src = Function.prototype.toString.call(fn).trim();
  let params = [];
  const pm = src.match(/^(?:async\s*)?\(([^)]*)\)\s*=>|^(?:async\s*)?([A-Za-z_$][A-Za-z0-9_$]*)\s*=>|^(?:async\s*)?function[^(]*\(([^)]*)\)/);
  if (pm) {
    const raw = (pm[1] ?? pm[2] ?? pm[3] ?? '').trim();
    if (raw) {
      params = raw.split(',').map(p => p.trim().replace(/\s*=.*$/, '').replace(/^\{.*\}$/, 'opts')).filter(Boolean);
    }
  }
  let template_hint = null;
  let plural = null;
  if (params.length === 0) {
    template_hint = extractZeroArgLiteral(src);
  } else if (params.every(p => /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(p))) {
    // Only synthesize a hint for simple single template-literal bodies with no conditionals/calls.
    const bm = src.match(/=>\s*`([^`]*)`$/s);
    if (bm && (plainTemplate || !/\?|:|\(/.test(bm[1]))) {
      template_hint = templateBodyToHint(bm[1]);
    } else {
      const allowed = new Set(params);
      if (params.length === 1) {
        plural = extractPlural(src, params[0], allowed);
        if (plural) {
          template_hint = `${plural.one} | ${plural.other}`;
        }
      } else {
        let matched = null;
        for (const p of params) {
          const cand = extractPlural(src, p, allowed);
          if (cand) {
            if (matched !== null) {
              matched = null;
              break;
            }
            matched = cand;
          }
        }
        if (matched) {
          template_hint = `${matched.one} | ${matched.other}`;
        }
      }
    }
  }
  return { params, arity: fn.length, template_hint, plural };
}

const enMod = await loadTs('en.ts');
if (!enMod || !enMod.en) {
  throw new Error('Could not load `en` export from src/i18n/en.ts');
}
const enBase = enMod.en;
const overlayMod = await loadTs('redesign/en.ts');
const enOverlay = overlayMod?.enRedesign ?? null;
const redesignKeysMod = await loadTs('redesign-copy-keys.ts');
const redesignCopy = redesignKeysMod?.redesignCopyEnglish ? redesignKeysMod.redesignCopyEnglish() : null;
const botsBase = (await loadTs('../plugins/hermes-bots/i18n.ts'))?.BOTS_LOCALES?.en ?? {};
const botsRedesign = (await loadTs('../plugins/hermes-bots/redesign-wording.ts'))?.BOTS_REDESIGN_WORDING?.en ?? {};
const botsTree = Object.keys(botsBase).length ? { bots: mergeTrees(botsBase, botsRedesign) } : {};

const baseFlat = flatten(enBase);
const redesignFlat = redesignCopy ? flatten({ redesign: redesignCopy }) : {};
const overlayFlat = enOverlay ? flatten(enOverlay) : {};

const mergedTree = enOverlay ? mergeTrees(enBase, enOverlay) : enBase;
const combinedTree = { ...mergedTree, ...(redesignCopy ? { redesign: redesignCopy } : {}), ...botsTree };
const combinedFlat = flatten(combinedTree);

const strings = {};
const string_lists = {};
const function_lists = {};
const functions = {};
const classic_overrides = {};

for (const [k, v] of Object.entries(combinedFlat)) {
  if (typeof v === 'string') {
    strings[k] = v;
  } else if (typeof v === 'function') {
    functions[k] = inspectFn(v, PLAIN_TEMPLATE_KEYS.has(k));
  } else if (Array.isArray(v)) {
    if (v.every(x => typeof x === 'string')) {
      string_lists[k] = v;
    } else if (v.every(x => typeof x === 'function')) {
      function_lists[k] = v.map(inspectFn);
    } else {
      strings[k] = JSON.stringify(v);
    }
  } else if (v !== undefined && v !== null) {
    strings[k] = String(v);
  }
}

for (const [k, ov] of Object.entries(overlayFlat)) {
  const bv = baseFlat[k];
  if (typeof bv === 'string' && typeof ov === 'string' && bv !== ov) {
    classic_overrides[k] = bv;
  }
}

const overlayAdded = Object.keys(overlayFlat).filter(k => !(k in baseFlat)).sort();

process.stdout.write(JSON.stringify({
  strings,
  string_lists,
  function_lists,
  functions,
  classic_overrides,
  counts: {
    base_en_keys: Object.keys(baseFlat).length,
    redesign_copy_keys: Object.keys(redesignFlat).length,
    redesign_overlay_entries: Object.keys(overlayFlat).length,
    redesign_overlay_added: overlayAdded.length,
    redesign_overlay_added_keys: overlayAdded,
    total_keys: Object.keys(combinedFlat).length,
  },
}));
"""


def _extract_run_summary_delegate_copy(run_summary_path: Path) -> dict[str, str]:
    """Extract `CATEGORY_COPY.delegate.{past,present}` from `run-summary.ts`."""
    if not run_summary_path.is_file():
        return {}
    text = run_summary_path.read_text(encoding="utf-8")
    m = re.search(r"\bconst\s+CATEGORY_COPY(?:\s*:[^=]+)?\s*=\s*\{", text)
    if not m:
        raise ValueError(f"CATEGORY_COPY not found in {run_summary_path}")
    depth = 1
    i = m.end()
    quote: str | None = None
    while i < len(text) and depth > 0:
        ch = text[i]
        if quote is not None:
            if ch == "\\" and i + 1 < len(text):
                i += 2
                continue
            if ch == quote:
                quote = None
        elif ch in ("'", '"'):
            quote = ch
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        i += 1
    if depth != 0:
        raise ValueError(f"unterminated CATEGORY_COPY object in {run_summary_path}")
    raw = _quote_js_object_keys(text[m.end() - 1 : i])
    raw = re.sub(r",\s*([}\]])", r"\1", raw)
    parsed = json.loads(raw)
    delegate = parsed.get("delegate")
    if not isinstance(delegate, dict):
        raise ValueError(f"CATEGORY_COPY.delegate missing in {run_summary_path}")
    out: dict[str, str] = {}
    for field in ("past", "present"):
        val = delegate.get(field)
        if not isinstance(val, str) or not val:
            raise ValueError(f"CATEGORY_COPY.delegate.{field} missing in {run_summary_path}")
        out[f"assistant.tool.runSummary.delegate.{field}"] = val
    return out


def extract_i18n(desktop: Path, resolver: PackageResolver) -> dict[str, Any]:
    node = shutil.which("node")
    if not node:
        raise RuntimeError("`node` executable is required to parse TypeScript i18n catalogs")
    repo_root = desktop.parent.parent if desktop.parent.name == "apps" else desktop.parent
    esbuild_entry = resolver.find_esbuild_entry()
    with tempfile.TemporaryDirectory(prefix="wings-i18n-") as tmp:
        driver = Path(tmp) / "extract_i18n.mjs"
        driver.write_text(_NODE_I18N_DRIVER, encoding="utf-8")
        proc = subprocess.run(
            [node, str(driver), str(desktop), str(repo_root), str(esbuild_entry or ""), tmp],
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"i18n extraction failed (exit {proc.returncode}):\n{proc.stderr.strip()}")
        data = json.loads(proc.stdout)
    extra = _extract_run_summary_delegate_copy(desktop / "src/components/assistant-ui/tool/run-summary.ts")
    for k, v in extra.items():
        if k not in data["strings"] and k not in data["functions"] and k not in data["string_lists"]:
            data["strings"][k] = v
            data["counts"]["total_keys"] += 1
    return data


def render_i18n_rs(i18n: dict[str, Any], commit: str, baseline: str | None = None) -> tuple[str, list[dict[str, str]]]:
    strings: dict[str, str] = i18n["strings"]
    string_lists: dict[str, list[str]] = i18n["string_lists"]
    functions: dict[str, dict[str, Any]] = i18n["functions"]
    classic_overrides: dict[str, str] = i18n["classic_overrides"]

    sorted_keys = sorted(strings)
    const_names, collisions = make_unique_const_names(sorted_keys)
    hdr_src, hdr_rerun, version = _generated_header_and_version(commit, baseline)

    lines: list[str] = [
        hdr_src,
        hdr_rerun,
        "//",
        "// English catalog merged with Desktop's Portal redesign wording overlay",
        "// (`src/i18n/redesign/en.ts`) plus redesign copy namespaces (`redesign.*`).",
        "// Dynamic interpolation placeholders (e.g. `{count}`) are preserved verbatim.",
        "",
        "#[allow(dead_code)]",
        f"pub const SOURCE_COMMIT: &str = {rust_escape_str(commit)};",
        "#[allow(dead_code)]",
        f"pub const GENERATED_VERSION: &str = {rust_escape_str(version)};",
        "#[allow(dead_code)]",
        'pub const LOCALE: &str = "en";',
        "#[allow(dead_code)]",
        'pub const SHELL_VARIANT: &str = "portal";',
        "#[allow(dead_code)]",
        f"pub const STRING_COUNT: usize = {len(sorted_keys)};",
        "#[allow(dead_code)]",
        f"pub const STRING_LIST_COUNT: usize = {len(string_lists)};",
        "#[allow(dead_code)]",
        f"pub const FUNCTION_COUNT: usize = {len(functions)};",
        "",
        "/// Sorted flat `(dot_key, value)` table for all static English strings.",
        "#[allow(dead_code)]",
        "pub const STRINGS: &[(&str, &str)] = &[",
    ]
    for k in sorted_keys:
        lines.append(f"    ({rust_escape_str(k)}, {rust_escape_str(strings[k])}),")
    lines.extend(
        [
            "];",
            "",
            "/// Sorted `(dot_key, &[&str])` table for string-array entries.",
            "#[allow(dead_code)]",
            "pub const STRING_LISTS: &[(&str, &[&str])] = &[",
        ]
    )
    for k in sorted(string_lists):
        items = ", ".join(rust_escape_str(v) for v in string_lists[k])
        lines.append(f"    ({rust_escape_str(k)}, &[{items}]),")
    lines.extend(
        [
            "];",
            "",
            "/// Sorted `(dot_key, signature)` table for function-valued entries in Desktop.",
            "#[allow(dead_code)]",
            "pub const FUNCTIONS: &[(&str, &str)] = &[",
        ]
    )
    for k in sorted(functions):
        info = functions[k]
        sig = f"({', '.join(info['params'])})"
        if info.get("template_hint") is not None:
            sig = f"{sig} => {info['template_hint']}"
        lines.append(f"    ({rust_escape_str(k)}, {rust_escape_str(sig)}),")
    lines.extend(
        [
            "];",
            "",
            "/// Sorted `(dot_key, param, one, other)` table for single-count plural functions in Desktop.",
            "#[allow(dead_code)]",
            "pub const PLURALS: &[(&str, &str, &str, &str)] = &[",
        ]
    )
    for k in sorted(functions):
        info = functions[k]
        plural = info.get("plural")
        if plural is not None and len(info["params"]) == 1:
            lines.append(
                f"    ({rust_escape_str(k)}, {rust_escape_str(info['params'][0])}, "
                f"{rust_escape_str(plural['one'])}, {rust_escape_str(plural['other'])}),"
            )
    lines.extend(
        [
            "];",
            "",
            "/// Base `en.ts` values that were replaced by `src/i18n/redesign/en.ts`.",
            "#[allow(dead_code)]",
            "pub const CLASSIC_OVERRIDES: &[(&str, &str)] = &[",
        ]
    )
    for k in sorted(classic_overrides):
        lines.append(f"    ({rust_escape_str(k)}, {rust_escape_str(classic_overrides[k])}),")
    lines.extend(
        [
            "];",
            "",
            "/// Look up a static Portal English string by dotted key.",
            "#[allow(dead_code)]",
            "pub fn get(key: &str) -> Option<&'static str> {",
            "    STRINGS",
            "        .binary_search_by_key(&key, |&(k, _)| k)",
            "        .ok()",
            "        .map(|i| STRINGS[i].1)",
            "}",
            "",
            "/// Look up a static string-list entry by dotted key.",
            "#[allow(dead_code)]",
            "pub fn get_list(key: &str) -> Option<&'static [&'static str]> {",
            "    STRING_LISTS",
            "        .binary_search_by_key(&key, |&(k, _)| k)",
            "        .ok()",
            "        .map(|i| STRING_LISTS[i].1)",
            "}",
            "",
            "/// Return the signature/template hint for a function-valued i18n entry, if present.",
            "#[allow(dead_code)]",
            "pub fn function_signature(key: &str) -> Option<&'static str> {",
            "    FUNCTIONS",
            "        .binary_search_by_key(&key, |&(k, _)| k)",
            "        .ok()",
            "        .map(|i| FUNCTIONS[i].1)",
            "}",
            "",
            "/// Return true if `key` is a function-valued entry in Desktop.",
            "#[allow(dead_code)]",
            "pub fn is_function_key(key: &str) -> bool {",
            "    function_signature(key).is_some()",
            "}",
            "",
            "/// Return `(param, one, other)` templates for a single-count plural function, if present.",
            "#[allow(dead_code)]",
            "pub fn plural_signature(key: &str) -> Option<(&'static str, &'static str, &'static str)> {",
            "    PLURALS",
            "        .binary_search_by_key(&key, |&(k, _, _, _)| k)",
            "        .ok()",
            "        .map(|i| (PLURALS[i].1, PLURALS[i].2, PLURALS[i].3))",
            "}",
            "",
            "/// Format a single-count function key using its singular (`count == 1`) or plural template.",
            "///",
            "/// Falls back to a simple single-parameter non-plural entry in [`FUNCTIONS`]",
            "/// (for example, `shell.statusbar.failed`).",
            "#[allow(dead_code)]",
            "pub fn format_plural(key: &str, count: usize) -> Option<String> {",
            "    let rendered = count.to_string();",
            "    if let Some((param, one, other)) = plural_signature(key) {",
            "        let template = if count == 1 { one } else { other };",
            '        let needle = format!("{{{param}}}");',
            "        return Some(template.replace(&needle, &rendered));",
            "    }",
            "    let sig = function_signature(key)?;",
            '    let (params, body) = sig.split_once("=>")?;',
            "    let param = params.trim().strip_prefix('(')?.strip_suffix(')')?.trim();",
            "    if param.is_empty() || param.contains(',') {",
            "        return None;",
            "    }",
            "    let body = body.trim();",
            '    if body.contains("${") {',
            "        return None;",
            "    }",
            '    let needle = format!("{{{param}}}");',
            "    Some(body.replace(&needle, &rendered))",
            "}",
            "",
            "/// Compile-time constants for all static Portal English strings.",
            "#[allow(dead_code)]",
            "pub mod strings {",
        ]
    )
    for k in sorted_keys:
        lines.append(f"    pub const {const_names[k]}: &str = {rust_escape_str(strings[k])};")
    lines.extend(["}", ""])
    return "\n".join(lines), collisions


# ---------------------------------------------------------------------------
# Fonts & brand assets discovery
# ---------------------------------------------------------------------------


# Legacy upstream variable MonaSans assets retired from
# crates/wings-icons/assets/fonts/ in favor of static WingsSans-*.ttf +
# WingsSans-OFL.txt. Still recorded by discover_fonts() so
# design-manifest.json stays aligned with the upstream baseline, and skipped by
# --copy-assets / --check --copy-assets.
RETIRED_FONT_ASSETS: frozenset[str] = frozenset({"MonaSans.ttf", "MonaSans-OFL.txt"})


def discover_fonts(desktop: Path) -> list[dict[str, Any]]:
    src = desktop / "src"
    faces_by_path: dict[str, dict[str, str]] = {}
    for css_rel in ("styles.css", "app/redesign/tokens/type.css"):
        css_path = src / css_rel
        if not css_path.is_file():
            continue
        css_text = strip_css_comments_preserve_lines(css_path.read_text(encoding="utf-8"))
        for fm in re.finditer(r"@font-face\s*\{([\s\S]*?)\}", css_text):
            body = fm.group(1)
            fam = re.search(r"font-family\s*:\s*['\"]?([^'\";]+)['\"]?", body)
            style = re.search(r"font-style\s*:\s*([^;]+)", body)
            weight = re.search(r"font-weight\s*:\s*([^;]+)", body)
            url = re.search(r"url\(\s*['\"]?([^'\")]+)['\"]?\s*\)", body)
            fmt = re.search(r"format\(\s*['\"]([^'\"]+)['\"]\s*\)", body)
            if not url:
                continue
            resolved = (css_path.parent / url.group(1)).resolve()
            try:
                rel = resolved.relative_to(desktop.resolve()).as_posix()
            except ValueError:
                continue
            faces_by_path[rel] = {
                "family": fam.group(1).strip() if fam else "",
                "style": style.group(1).strip() if style else "normal",
                "weight": weight.group(1).strip() if weight else "400",
                "format": fmt.group(1).strip() if fmt else resolved.suffix.lstrip("."),
                "declared_in": f"src/{css_rel}",
            }

    licenses_dir = desktop / "public/licenses/fonts"
    license_files = sorted(licenses_dir.glob("*")) if licenses_dir.is_dir() else []

    def match_license(filename: str) -> str | None:
        stem = re.sub(r"[^a-z0-9]", "", Path(filename).stem.split("-")[0].lower())
        for lf in license_files:
            if lf.is_file() and stem in re.sub(r"[^a-z0-9]", "", lf.name.lower()):
                return lf.relative_to(desktop).as_posix()
        return None

    fonts: list[dict[str, Any]] = []
    exts = {".woff2", ".woff", ".ttf", ".otf"}
    for root in (desktop / "src/fonts", desktop / "public", desktop / "assets"):
        if not root.is_dir():
            continue
        for fpath in sorted(root.rglob("*")):
            if not fpath.is_file() or fpath.suffix.lower() not in exts:
                continue
            rel = fpath.relative_to(desktop).as_posix()
            if any(f["path"] == rel for f in fonts):
                continue
            data = fpath.read_bytes()
            meta = faces_by_path.get(rel, {})
            fonts.append(
                {
                    "family": meta.get("family", Path(rel).stem.split("-")[0]),
                    "style": meta.get("style", "normal"),
                    "weight": meta.get("weight", ""),
                    "format": meta.get("format", fpath.suffix.lstrip(".")),
                    "declared_in": meta.get("declared_in", ""),
                    "path": rel,
                    "sha256": sha256_bytes(data),
                    "bytes": len(data),
                    "license": match_license(fpath.name),
                }
            )
    fonts.sort(key=lambda f: f["path"])
    return fonts


def discover_brand_assets(desktop: Path) -> list[dict[str, Any]]:
    repo_root = desktop.parent.parent if desktop.parent.name == "apps" else desktop.parent
    candidates: list[tuple[str, Path, str, str]] = [
        ("catalog-wing-retro", desktop / "src/assets/catalog-wing-retro.svg", "desktop:src/assets/catalog-wing-retro.svg", "Portal rail Hermes wing badge SVG"),
        ("figma-rail-robot", desktop / "src/assets/figma-rail-robot.svg", "desktop:src/assets/figma-rail-robot.svg", "Portal rail Agents 12x12 robot SVG"),
        ("figma-agent-robot", desktop / "src/assets/figma-agent-robot.svg", "desktop:src/assets/figma-agent-robot.svg", "Portal agent tile 20x20 robot SVG"),
        ("portal-status-bar-toggle", desktop / "src/assets/portal-status-bar-toggle.svg", "desktop:src/assets/portal-status-bar-toggle.svg", "Portal status bar toggle SVG"),
        ("nous-girl-light-png", desktop / "public/nous-girl.png", "desktop:public/nous-girl.png", "BrandMark light squircle PNG"),
        ("nous-girl-dark-png", desktop / "public/nous-girl-dark.png", "desktop:public/nous-girl-dark.png", "BrandMark dark squircle PNG"),
        ("app-icon-light-png", desktop / "assets/icon.png", "desktop:assets/icon.png", "Desktop app icon light PNG (1024x1024)"),
        ("app-icon-dark-png", desktop / "assets/icon-dark.png", "desktop:assets/icon-dark.png", "Desktop app icon dark PNG (1024x1024)"),
        ("nous-girl-black-svg", repo_root / "assets/nous-girl-black.svg", "repo:assets/nous-girl-black.svg", "Master light brand mark SVG (source of nous-girl.png)"),
        ("nous-girl-white-svg", repo_root / "assets/nous-girl-white.svg", "repo:assets/nous-girl-white.svg", "Master dark brand mark SVG (source of nous-girl-dark.png)"),
        ("icon-master-svg", repo_root / "assets/icon-master.svg", "repo:assets/icon-master.svg", "Generated light squircle master SVG"),
        ("icon-master-dark-svg", repo_root / "assets/icon-master-dark.svg", "repo:assets/icon-master-dark.svg", "Generated dark squircle master SVG"),
    ]
    out: list[dict[str, Any]] = []
    for name, fpath, rel_label, role in candidates:
        if fpath.is_file():
            data = read_brand_asset(fpath)
            out.append(
                {
                    "name": name,
                    "path": rel_label,
                    "sha256": sha256_bytes(data),
                    "bytes": len(data),
                    "role": role,
                }
            )
    out.sort(key=lambda x: x["name"])
    return out


# ---------------------------------------------------------------------------
# Git commit & target layout helpers
# ---------------------------------------------------------------------------


def detect_git_commit(repo_or_dir: Path, ref: str | None = None) -> tuple[str, str]:
    target = ref or "HEAD"
    try:
        full = subprocess.run(
            ["git", "-C", str(repo_or_dir), "rev-parse", "--verify", f"{target}^{{commit}}"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        short = subprocess.run(
            ["git", "-C", str(repo_or_dir), "rev-parse", "--short=10", full],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        return (short, full)
    except (OSError, subprocess.CalledProcessError):
        return ("unknown", "unknown")


def _find_git_repo(desktop: Path) -> Path:
    candidates = [
        desktop,
        desktop.parent.parent if desktop.parent.name == "apps" else desktop.parent,
        desktop.parent,
    ]
    for candidate in candidates:
        if not candidate.is_dir():
            continue
        try:
            top = subprocess.run(
                ["git", "-C", str(candidate), "rev-parse", "--show-toplevel"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()
            if top:
                return Path(top)
        except (OSError, subprocess.CalledProcessError):
            continue
    raise RuntimeError(f"Could not locate git repository for --ref from {desktop}")


def _list_git_archive_paths(git_repo: Path, ref: str) -> list[str]:
    paths: list[str] = ["apps/desktop"]
    opt = subprocess.run(
        ["git", "-C", str(git_repo), "ls-tree", "--name-only", ref, "--", "apps/shared", "pnpm-lock.yaml", "package.json"],
        capture_output=True,
        text=True,
        check=False,
    )
    if opt.returncode == 0:
        for line in opt.stdout.splitlines():
            item = line.strip()
            if item and item not in paths:
                paths.append(item)
    assets = subprocess.run(
        ["git", "-C", str(git_repo), "ls-tree", "--name-only", ref, "assets/"],
        capture_output=True,
        text=True,
        check=False,
    )
    if assets.returncode == 0:
        for line in sorted(assets.stdout.splitlines()):
            item = line.strip()
            name = Path(item).name
            if fnmatch.fnmatch(name, "nous-girl-*.svg") or fnmatch.fnmatch(name, "icon-master*.svg"):
                paths.append(item)
    return paths


def export_git_ref(git_repo: Path, ref: str, tmp_root: Path) -> Path:
    """Extract required upstream paths at `ref` via read-only `git archive`."""
    archive_paths = _list_git_archive_paths(git_repo, ref)
    tar_path = tmp_root / "ref-archive.tar"
    extract_dir = tmp_root / "src"
    extract_dir.mkdir(parents=True, exist_ok=True)
    proc = subprocess.run(
        ["git", "-C", str(git_repo), "archive", "--format=tar", "-o", str(tar_path), ref, "--", *archive_paths],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git archive failed for ref {ref!r}: {proc.stderr.strip()}")
    try:
        extract_root = extract_dir.resolve()
        with tarfile.open(tar_path, "r:") as tf:
            for member in tf.getmembers():
                mpath = Path(member.name)
                if mpath.is_absolute() or ".." in mpath.parts:
                    raise RuntimeError(f"Refusing unsafe archive member path: {member.name!r}")
                if member.issym() or member.islnk():
                    link_target = Path(member.linkname)
                    if link_target.is_absolute():
                        raise RuntimeError(
                            f"Refusing unsafe archive link {member.name!r} -> {member.linkname!r}"
                        )
                    link_base = extract_root if member.islnk() else (extract_root / mpath.parent)
                    resolved_target = (link_base / link_target).resolve()
                    try:
                        resolved_target.relative_to(extract_root)
                    except ValueError as exc:
                        raise RuntimeError(
                            f"Refusing unsafe archive link {member.name!r} -> {member.linkname!r}"
                        ) from exc
            if hasattr(tarfile, "data_filter"):
                tf.extractall(extract_dir, filter="data")
            else:
                tf.extractall(extract_dir)
    finally:
        tar_path.unlink(missing_ok=True)
    extracted_desktop = extract_dir / "apps" / "desktop"
    if not extracted_desktop.is_dir():
        raise RuntimeError(f"Extracted archive for ref {ref!r} is missing apps/desktop")
    return extracted_desktop


@contextlib.contextmanager
def open_desktop_source(
    desktop: Path,
    ref: str | None,
    extra_node_modules: list[Path],
) -> Iterator[tuple[Path, str, str, str | None, list[Path]]]:
    if not ref:
        resolved = desktop.resolve()
        commit_short, commit_full = detect_git_commit(resolved)
        yield (resolved, commit_short, commit_full, None, list(extra_node_modules))
        return

    git_repo = _find_git_repo(desktop)
    commit_short, commit_full = detect_git_commit(git_repo, ref)
    if commit_full == "unknown":
        raise RuntimeError(f"Could not resolve git ref {ref!r} in {git_repo}")

    nm_roots = list(extra_node_modules)
    for cand in (
        desktop / "node_modules",
        git_repo / "apps" / "desktop" / "node_modules",
        git_repo / "node_modules",
    ):
        if cand.is_dir() and cand not in nm_roots:
            nm_roots.append(cand)

    with tempfile.TemporaryDirectory(prefix="wings-ref-") as tmp:
        extracted_desktop = export_git_ref(git_repo, ref, Path(tmp))
        yield (extracted_desktop, commit_short, commit_full, ref, nm_roots)


def _resolve_default_ref(layout: OutputLayout, repo_root: Path, desktop: Path, is_check: bool) -> str | None:
    """Resolve the pinned baseline ref for repo-level runs against DEFAULT_DESKTOP."""
    del is_check
    if desktop.resolve() != DEFAULT_DESKTOP.resolve():
        return None
    if layout.manifest_json.is_file():
        try:
            manifest = json.loads(layout.manifest_json.read_text(encoding="utf-8"))
            recorded = manifest.get("source", {}).get("baseline")
            if isinstance(recorded, str) and recorded.strip():
                return recorded.strip()
        except (OSError, json.JSONDecodeError, AttributeError):
            pass
    proto_lib = repo_root / "crates" / "wings-protocol" / "src" / "lib.rs"
    if proto_lib.is_file():
        try:
            match = re.search(r'^\s*pub\s+const\s+BASELINE_REV\s*:\s*&str\s*=\s*"([^"]+)"', proto_lib.read_text(encoding="utf-8"), re.MULTILINE)
            if match and match.group(1).strip():
                return match.group(1).strip()
        except OSError:
            pass
    return None


@dataclasses.dataclass(frozen=True)
class OutputLayout:
    tokens_rs: Path
    icons_rs: Path
    svg_dir: Path
    i18n_rs: Path
    manifest_json: Path
    fonts_dir: Path
    brand_dir: Path


def layout_for_out(out_root: Path) -> OutputLayout:
    return OutputLayout(
        tokens_rs=out_root / "tokens/generated.rs",
        icons_rs=out_root / "icons/generated.rs",
        svg_dir=out_root / "icons/svg",
        i18n_rs=out_root / "i18n/generated.rs",
        manifest_json=out_root / "manifest.json",
        fonts_dir=out_root / "fonts",
        brand_dir=out_root / "brand",
    )


def layout_for_repo(repo_root: Path) -> OutputLayout:
    return OutputLayout(
        tokens_rs=repo_root / "crates/wings-tokens/src/generated.rs",
        icons_rs=repo_root / "crates/wings-icons/src/generated.rs",
        svg_dir=repo_root / "crates/wings-icons/assets/svg",
        i18n_rs=repo_root / "crates/wings-i18n/src/generated.rs",
        manifest_json=repo_root / "crates/wings-tokens/design-manifest.json",
        fonts_dir=repo_root / "crates/wings-icons/assets/fonts",
        brand_dir=repo_root / "crates/wings-icons/assets/brand",
    )


def build_artifacts(
    desktop: Path,
    layout: OutputLayout,
    icon_list: Path | None,
    extra_node_modules: list[Path],
    pnpm_store: Path | None,
    copy_assets: bool,
    quiet: bool,
    ref: str | None = None,
) -> tuple[dict[Path, bytes], dict[str, Any]]:
    with open_desktop_source(desktop, ref, extra_node_modules) as (
        src_desktop,
        commit_short,
        commit_full,
        baseline,
        effective_nm,
    ):
        resolver = PackageResolver(src_desktop, effective_nm, pnpm_store)
        try:
            tokens = extract_tokens(src_desktop)
            specs = load_icon_specs(icon_list)
            icons = extract_icons(src_desktop, resolver, specs)
            i18n = extract_i18n(src_desktop, resolver)
            fonts = discover_fonts(src_desktop)
            brand_assets = discover_brand_assets(src_desktop)
            pkg_versions = {p: resolver.version_of(p) for p in ICON_PACKAGE_NAMES}
            pkg_name = _read_pkg_name(src_desktop)
        finally:
            resolver.close()

        tokens_rs = render_tokens_rs(tokens, commit_short, baseline=baseline)
        svg_rel_prefix = os.path.relpath(layout.svg_dir, layout.icons_rs.parent)
        icons_rs = render_icons_rs(icons, svg_rel_prefix, commit_short, baseline=baseline)
        i18n_rs, i18n_collisions = render_i18n_rs(i18n, commit_short, baseline=baseline)

        light = tokens["light"]
        dark = tokens["dark"]
        dims = tokens["dims"]
        resolved_scalar_count = sum(len(dims[b]) for b in dims)

        source_meta: dict[str, Any] = {
            "commit": commit_short,
            "commit_full": commit_full,
            "icon_packages": pkg_versions,
            "package_name": pkg_name,
        }
        if baseline:
            source_meta["baseline"] = baseline

        manifest: dict[str, Any] = {
            "brand_assets": brand_assets,
            "fonts": fonts,
            "generator": "tools/gen_design.py",
            "i18n": {
                "const_collisions": i18n_collisions,
                "function_lists": {k: len(v) for k, v in sorted(i18n["function_lists"].items())},
                "functions": [
                    {
                        "arity": i18n["functions"][k]["arity"],
                        "key": k,
                        "params": i18n["functions"][k]["params"],
                        **(
                            {"plural": i18n["functions"][k]["plural"]}
                            if i18n["functions"][k].get("plural") is not None
                            else {}
                        ),
                        "template_hint": i18n["functions"][k]["template_hint"],
                    }
                    for k in sorted(i18n["functions"])
                ],
                "locale": "en",
                "shell_variant": "portal",
                "string_lists": {k: len(v) for k, v in sorted(i18n["string_lists"].items())},
                "summary": {
                    "base_en_keys": i18n["counts"]["base_en_keys"],
                    "classic_override_count": len(i18n["classic_overrides"]),
                    "const_collisions": len(i18n_collisions),
                    "empty_string_count": sum(1 for v in i18n["strings"].values() if v == ""),
                    "function_count": len(i18n["functions"]),
                    "function_list_count": len(i18n["function_lists"]),
                    "redesign_copy_keys": i18n["counts"]["redesign_copy_keys"],
                    "redesign_overlay_added": i18n["counts"]["redesign_overlay_added"],
                    "redesign_overlay_added_keys": i18n["counts"]["redesign_overlay_added_keys"],
                    "redesign_overlay_entries": i18n["counts"]["redesign_overlay_entries"],
                    "string_count": len(i18n["strings"]),
                    "string_list_count": len(i18n["string_lists"]),
                    "total_keys": i18n["counts"]["total_keys"],
                },
            },
            "icons": {
                "count": len(icons["items"]),
                "items": icons["items"],
                "resolution_sources": icons["resolution_sources"],
            },
            "source": source_meta,
            "tokens": {
                "colors": {
                    name: {
                        "dark": f"0x{tokens['paired_colors'][name][1]:08x}",
                        "light": f"0x{tokens['paired_colors'][name][0]:08x}",
                        "source_dark": dark["color_sources"].get(name, ""),
                        "source_light": light["color_sources"].get(name, ""),
                    }
                    for name in sorted(tokens["paired_colors"])
                },
                "skins": {
                    sname: {
                        "override_count": len(sdata["overrides"]),
                        "overrides": {
                            cname: {"dark": f"0x{dv:08x}", "light": f"0x{lv:08x}"}
                            for cname, (lv, dv) in sorted(sdata["overrides"].items())
                        },
                        "palette": {
                            field: {
                                "dark": f"0x{sdata['palette'][field][1]:08x}",
                                "light": f"0x{sdata['palette'][field][0]:08x}",
                            }
                            for field in _SKIN_PALETTE_FIELD_ORDER
                        },
                        "source": sdata["source"],
                        "synthesized_light": sdata["synthesized_light"],
                    }
                    for sname, sdata in sorted(tokens.get("skins", {}).items())
                },
                "summary": {
                    "accent_varying_colors": len(tokens["accent_colors"]),
                    "colors_resolved_both": len(tokens["paired_colors"]),
                    "colors_resolved_dark": len(dark["colors"]),
                    "colors_resolved_light": len(light["colors"]),
                    "colors_unresolved_dark": len(dark["unresolved_colors"]),
                    "colors_unresolved_light": len(light["unresolved_colors"]),
                    "durations_ms": len(dims["durations_ms"]),
                    "font_sizes_px": len(dims["font_sizes_px"]),
                    "font_weights": len(dims["font_weights"]),
                    "letter_spacing_em": len(dims["letter_spacing_em"]),
                    "letter_spacing_px": len(dims["letter_spacing_px"]),
                    "line_heights_px": len(dims["line_heights_px"]),
                    "line_heights_ratio": len(dims["line_heights_ratio"]),
                    "non_scalar_dark": len(dark["unresolved_non_scalar"]),
                    "non_scalar_light": len(light["unresolved_non_scalar"]),
                    "opacities": len(dims["opacities"]),
                    "radii_px": len(dims["radii_px"]),
                    "resolved_scalar_total": resolved_scalar_count,
                    "spacing_px": len(dims["spacing_px"]),
                    "total_properties_dark": dark["total"],
                    "total_properties_light": light["total"],
                    "z_index": len(dims["z_index"]),
                },
                "unresolved_colors": {
                    "dark": dark["unresolved_colors"],
                    "light": light["unresolved_colors"],
                },
                "unresolved_non_scalar": {
                    "dark": dark["unresolved_non_scalar"],
                    "light": light["unresolved_non_scalar"],
                },
            },
        }

        manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode("utf-8")

        files: dict[Path, bytes] = {
            layout.tokens_rs: tokens_rs.encode("utf-8"),
            layout.icons_rs: icons_rs.encode("utf-8"),
            layout.i18n_rs: i18n_rs.encode("utf-8"),
            layout.manifest_json: manifest_bytes,
        }
        gen_themes.add_to(files, sys.modules[__name__], src_desktop, tokens, layout.tokens_rs, commit_short, baseline)
        for fname, data in sorted(icons["svgs"].items()):
            files[layout.svg_dir / fname] = data

        if copy_assets:
            for f in fonts:
                src_f = src_desktop / f["path"]
                if src_f.name not in RETIRED_FONT_ASSETS and src_f.is_file():
                    files[layout.fonts_dir / src_f.name] = src_f.read_bytes()
                if f["license"]:
                    src_l = src_desktop / f["license"]
                    if src_l.name not in RETIRED_FONT_ASSETS and src_l.is_file():
                        files[layout.fonts_dir / src_l.name] = src_l.read_bytes()
            src_repo_root = src_desktop.parent.parent if src_desktop.parent.name == "apps" else src_desktop.parent
            for b in brand_assets:
                label = b["path"]
                if label.startswith("desktop:"):
                    src_b = src_desktop / label[len("desktop:") :]
                elif label.startswith("repo:"):
                    src_b = src_repo_root / label[len("repo:") :]
                else:
                    continue
                if src_b.is_file():
                    files[layout.brand_dir / f"{b['name']}{src_b.suffix}"] = read_brand_asset(src_b)

        if not quiet:
            for mode, entries in (("light", light["unresolved_colors"]), ("dark", dark["unresolved_colors"])):
                for e in entries:
                    print(
                        f"WARN unresolved color ({mode}): {e['name']} = {e['raw']!r} ({e['reason']}) [{e['source']}]",
                        file=sys.stderr,
                    )

        return files, manifest


def _read_pkg_name(desktop: Path) -> str:
    pj = desktop / "package.json"
    if pj.is_file():
        return str(json.loads(pj.read_text(encoding="utf-8")).get("name", ""))
    return ""


def _write_bytes_atomic_nofollow(path: Path, data: bytes) -> None:
    parent = path.parent
    if parent.is_symlink():
        raise OSError(f"refusing to write into symlink directory: {parent}")
    parent.mkdir(parents=True, exist_ok=True)
    if parent.is_symlink():
        raise OSError(f"refusing to write into symlink directory: {parent}")
    if path.is_symlink():
        raise OSError(f"refusing to write through symlink: {path}")
    if path.exists() and not path.is_file():
        raise OSError(f"refusing to overwrite non-regular file: {path}")
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(parent))
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        if path.is_symlink():
            raise OSError(f"refusing to write through symlink: {path}")
        os.replace(tmp_name, path)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def write_files(files: dict[Path, bytes], layout: OutputLayout) -> None:
    expected_svgs = {p for p in files if p.parent == layout.svg_dir}
    if layout.svg_dir.is_symlink():
        raise OSError(f"refusing to write into symlink directory: {layout.svg_dir}")
    if layout.svg_dir.is_dir():
        for existing in sorted(layout.svg_dir.glob("*.svg")):
            if existing not in expected_svgs:
                existing.unlink()
    for path in sorted(files):
        _write_bytes_atomic_nofollow(path, files[path])


def check_files(
    desktop: Path,
    target_layout: OutputLayout,
    icon_list: Path | None,
    extra_node_modules: list[Path],
    pnpm_store: Path | None,
    copy_assets: bool,
    quiet: bool,
    ref: str | None = None,
) -> tuple[bool, list[str], dict[str, Any]]:
    # Regenerate into a fresh temporary directory while keeping the exact relative
    # include_bytes! prefix expected by `target_layout`, then compare byte-for-byte.
    with tempfile.TemporaryDirectory(prefix="wings-check-") as tmp:
        target_files, manifest = build_artifacts(
            desktop, target_layout, icon_list, extra_node_modules, pnpm_store, copy_assets, quiet, ref=ref
        )
        # Materialize regenerated bytes in tmp for clear isolation before diffing.
        staging_map: dict[Path, Path] = {}
        for tpath, data in sorted(target_files.items()):
            h = sha256_bytes(str(tpath).encode("utf-8"))[:16]
            spath = Path(tmp) / "staged" / f"{h}_{tpath.name}"
            spath.parent.mkdir(parents=True, exist_ok=True)
            spath.write_bytes(data)
            staging_map[tpath] = spath

        diffs: list[str] = []
        for tpath in sorted(staging_map):
            expected = staging_map[tpath].read_bytes()
            if not tpath.is_file():
                diffs.append(f"MISSING: {tpath}")
                continue
            actual = tpath.read_bytes()
            if actual != expected:
                diffs.append(f"CHANGED: {tpath} (actual {len(actual)}B vs expected {len(expected)}B)")
                try:
                    a_lines = actual.decode("utf-8").splitlines(keepends=True)
                    e_lines = expected.decode("utf-8").splitlines(keepends=True)
                    udiff = list(
                        difflib.unified_diff(
                            a_lines, e_lines, fromfile=f"actual/{tpath.name}", tofile=f"expected/{tpath.name}", n=2
                        )
                    )
                    diffs.extend("  " + ln.rstrip("\n") for ln in udiff[:20])
                    if len(udiff) > 20:
                        diffs.append(f"  ... ({len(udiff) - 20} more diff lines)")
                except UnicodeDecodeError:
                    pass

        expected_svgs = {p for p in target_files if p.parent == target_layout.svg_dir}
        if target_layout.svg_dir.is_dir():
            for existing in sorted(target_layout.svg_dir.glob("*.svg")):
                if existing not in expected_svgs:
                    diffs.append(f"EXTRA SVG: {existing}")

        return (len(diffs) == 0, diffs, manifest)


def format_summary(manifest: dict[str, Any]) -> str:
    ts = manifest["tokens"]["summary"]
    isum = manifest["i18n"]["summary"]
    src = manifest["source"]
    src_label = f"{src['commit']} (baseline={src['baseline']})" if src.get("baseline") else src["commit"]
    return (
        f"source={src_label} "
        f"colors(light={ts['colors_resolved_light']}/{ts['colors_resolved_light'] + ts['colors_unresolved_light']}, "
        f"dark={ts['colors_resolved_dark']}/{ts['colors_resolved_dark'] + ts['colors_unresolved_dark']}, "
        f"accents={ts['accent_varying_colors']}, "
        f"unresolved_color=L{ts['colors_unresolved_light']}/D{ts['colors_unresolved_dark']}, "
        f"non_scalar=L{ts['non_scalar_light']}/D{ts['non_scalar_dark']}) "
        f"scalars={ts['resolved_scalar_total']} "
        f"icons={manifest['icons']['count']} "
        f"i18n(total={isum['total_keys']}, strings={isum['string_count']}, "
        f"lists={isum['string_list_count']}, funcs={isum['function_count']}) "
        f"fonts={len(manifest['fonts'])} "
        f"brand_assets={len(manifest['brand_assets'])}"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate Wings design-system Rust modules from Hermes Desktop.")
    parser.add_argument("--desktop", type=Path, default=DEFAULT_DESKTOP, help="Path to apps/desktop")
    parser.add_argument(
        "--ref",
        type=str,
        default=None,
        help="Git commit/ref to extract read-only via git archive (defaults to recorded baseline for repo-level runs against default --desktop)",
    )
    parser.add_argument("--out", type=Path, default=None, help="Output root directory (writes tokens/icons/i18n/manifest.json)")
    parser.add_argument("--write", action="store_true", help="Write directly into repo crates/wings-{tokens,icons,i18n}/")
    parser.add_argument("--check", action="store_true", help="Regenerate to temp dir and exit nonzero if target differs")
    parser.add_argument("--icon-list", type=Path, default=None, help="Optional JSON file listing icon specs to extract")
    parser.add_argument("--node-modules", type=Path, action="append", default=[], help="Extra node_modules root (repeatable)")
    parser.add_argument("--pnpm-store", type=Path, default=None, help="Optional pnpm v11 store path (containing index.db)")
    parser.add_argument("--copy-assets", action="store_true", help="Copy discovered font files, licenses, and brand assets")
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Wings repository root (used with --write)",
    )
    parser.add_argument("--quiet", action="store_true", help="Suppress stderr warnings for unresolved color tokens")
    args = parser.parse_args(argv)

    if args.out is not None and args.write:
        parser.error("--out and --write are mutually exclusive")
    if not args.check and args.out is None and not args.write:
        parser.error("specify one of --out PATH, --write, or --check")

    repo_root = args.repo_root.resolve()
    layout = layout_for_out(args.out.resolve()) if args.out is not None else layout_for_repo(repo_root)
    effective_ref = args.ref
    if effective_ref is None and args.out is None:
        effective_ref = _resolve_default_ref(layout, repo_root, args.desktop, args.check)

    if effective_ref is None and not args.desktop.is_dir():
        print(f"gen_design: --desktop directory not found: {args.desktop}", file=sys.stderr)
        return 1

    try:
        if args.check:
            ok, diffs, manifest = check_files(
                args.desktop, layout, args.icon_list, args.node_modules, args.pnpm_store, args.copy_assets, args.quiet, ref=effective_ref
            )
            if not ok:
                print("CHECK FAILED — generated outputs differ from target:", file=sys.stderr)
                for line in diffs:
                    print(line, file=sys.stderr)
                return 1
            print(f"CHECK OK: {format_summary(manifest)}")
            return 0

        files, manifest = build_artifacts(
            args.desktop, layout, args.icon_list, args.node_modules, args.pnpm_store, args.copy_assets, args.quiet, ref=effective_ref
        )
        write_files(files, layout)
    except OSError as exc:
        print(f"gen_design: {exc}", file=sys.stderr)
        return 1
    except RuntimeError as exc:
        if not args.desktop.is_dir():
            print(f"gen_design: {exc}", file=sys.stderr)
            return 1
        raise
    print(f"WROTE {len(files)} files: {format_summary(manifest)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
