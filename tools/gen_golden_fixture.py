#!/usr/bin/env python3
"""Generate the deterministic, 100% synthetic golden fixture (Gate 3) for Wings.

Outputs:
  fixtures/golden-state.json (compact UTF-8 JSON, sorted keys where helpful)

All identifiers, hostnames, paths, repositories, usernames, and messages are
strictly synthetic placeholders (RFC 2606 `.example.test`, `acme/widget-app`,
`/srv/workspaces/...`, `user@example.test`, `dev-one`). Stdlib only.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SEED = 20261218
REF_ISO = "2026-12-18T00:00:00Z"
REF_TS = int(datetime(2026, 12, 18, 0, 0, 0, tzinfo=timezone.utc).timestamp())

# Valid 1x1 transparent PNG (67 bytes) encoded as base64 data URI for media mocks.
TINY_PNG_B64 = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
)
# Valid 1x1 neutral gray JPEG (160 bytes) encoded as base64 for .jpg preview mocks.
TINY_JPG_B64 = (
    "/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////"
    "////////////////////////////////////////////wgALCAABAAEBAREA/8QAFBABAAAAAAAA"
    "AAAAAAAAAAAAAP/aAAgBAQABPxA="
)

PROJECTS_SPEC: list[dict[str, Any]] = [
    {
        "id": "proj-alpha-core",
        "slug": "alpha-core",
        "name": "alpha-core",
        "description": "Core runtime library and deterministic scheduler workspace.",
        "color": "#5e6ad2",
        "icon": "code",
        "primary_path": "/srv/workspaces/alpha-core",
        "chat_count": 8,
    },
    {
        "id": "proj-beta-bridge",
        "slug": "beta-bridge",
        "name": "beta-bridge",
        "description": "Transport bridge and wire framing helpers.",
        "color": "#2f9e44",
        "icon": "plug",
        "primary_path": "/srv/workspaces/beta-bridge",
        "chat_count": 10,
    },
    {
        "id": "proj-gamma-docs",
        "slug": "gamma-docs",
        "name": "gamma-docs",
        "description": "Reference documentation and architecture notes.",
        "color": "#e67700",
        "icon": "book",
        "primary_path": "/srv/workspaces/gamma-docs",
        "chat_count": 8,
    },
    {
        "id": "proj-delta-tools",
        "slug": "delta-tools",
        "name": "delta-tools",
        "description": "Command-line utilities and fixture builders.",
        "color": "#ae3ec9",
        "icon": "wrench",
        "primary_path": "/srv/workspaces/delta-tools",
        "chat_count": 1,
    },
    {
        "id": "proj-epsilon-ui",
        "slug": "epsilon-ui",
        "name": "epsilon-ui",
        "description": "Shared UI component primitives and theme tokens.",
        "color": "#1c7ed6",
        "icon": "layout",
        "primary_path": "/srv/workspaces/epsilon-ui",
        "chat_count": 2,
    },
]

EXCLUDED_COUNTS = {
    "archived": 1800,
    "subagent": 700,
    "hidden": 308,
}

TOPIC_VERBS = [
    "Review",
    "Inspect",
    "Draft",
    "Refactor",
    "Verify",
    "Profile",
    "Compare",
    "Outline",
    "Summarize",
    "Audit",
    "Trace",
    "Check",
]

TOPIC_NOUNS = [
    "queue layout",
    "retry backoff",
    "token budget",
    "cache key",
    "sidebar grouping",
    "panel spacing",
    "route schema",
    "cursor paging",
    "filter query",
    "index snapshot",
    "frame decoder",
    "header bar",
    "event stream",
    "state merge",
    "config loader",
    "diff viewer",
]

BRANCH_NAMES = [
    "main",
    "feat/layout-pass",
    "fix/cache-order",
    "chore/lint-rules",
    "docs/api-notes",
    "perf/list-window",
]

MODELS = ["mock-reasoning-pro", "mock-fast-mini", "mock-coder-std"]


def make_session(
    *,
    sid: str,
    profile: str,
    title: str,
    preview: str,
    started_at: int,
    last_active: int,
    model: str = "mock-reasoning-pro",
    source: str = "desktop",
    project_id: str | None = None,
    cwd: str | None = None,
    git_repo_root: str | None = None,
    git_branch: str | None = None,
    pinned: bool = False,
    unread: bool = False,
    archived: bool = False,
    hidden: bool = False,
    is_internal_child: bool = False,
    parent_session_id: str | None = None,
    branched_from: str | None = None,
    is_active: bool = False,
    ended_at: int | None = None,
    message_count: int = 4,
    tool_call_count: int = 1,
    input_tokens: int = 1200,
    output_tokens: int = 480,
    cost_usd: float = 0.0042,
    title_source: str | None = "user",
) -> dict[str, Any]:
    row: dict[str, Any] = {
        "id": sid,
        "profile": profile,
        "is_default_profile": profile == "primary-agent",
        "title": title,
        "preview": preview,
        "source": source,
        "model": model,
        "started_at": started_at,
        "ended_at": ended_at if is_active else (last_active if ended_at is None else ended_at),
        "last_active": last_active,
        "message_count": message_count,
        "tool_call_count": tool_call_count,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "is_active": is_active,
        "cwd": cwd if cwd is not None else "/srv/workspaces/home",
        "git_branch": git_branch,
        "git_repo_root": git_repo_root,
        "project_id": project_id,
        "parent_session_id": parent_session_id,
        "pinned": pinned,
        "unread": unread,
        "archived": archived,
        "hidden": hidden,
        "is_internal_child": is_internal_child,
        "actual_cost_usd": round(cost_usd, 6),
        "estimated_cost_usd": round(cost_usd, 6),
        "continuation_kind": None,
        "_lineage_root_id": None,
        "_lineage_ids": None,
    }
    if branched_from is not None:
        row["_branched_from"] = branched_from
    if title_source is not None:
        row["title_source"] = title_source
    return row


def make_compact_excluded_session(
    *,
    sid: str,
    title: str,
    started_at: int,
    last_active: int,
    source: str,
    archived: bool,
    hidden: bool,
    is_internal_child: bool,
    model: str,
    msg_count: int,
    in_tok: int,
    out_tok: int,
    parent_session_id: str | None = None,
) -> dict[str, Any]:
    """Compact stored session row matching StoredSessionRow for excluded DB rows."""
    row: dict[str, Any] = {
        "id": sid,
        "profile": "primary-agent",
        "is_default_profile": True,
        "title": title,
        "preview": title,
        "source": source,
        "model": model,
        "started_at": started_at,
        "ended_at": last_active,
        "last_active": last_active,
        "message_count": msg_count,
        "tool_call_count": 0,
        "input_tokens": in_tok,
        "output_tokens": out_tok,
        "is_active": False,
        "cwd": "/srv/workspaces/home",
        "project_id": None,
        "pinned": False,
        "unread": False,
        "archived": archived,
        "hidden": hidden,
        "is_internal_child": is_internal_child,
    }
    if parent_session_id is not None:
        row["parent_session_id"] = parent_session_id
    return row


def build_chat_many_items_messages() -> list[dict[str, Any]]:
    """Build messages that yield exactly 36 items (6 files + 30 links) in Desktop's item index.

    Matches `apps/desktop/src/app/artifacts/artifact-utils.ts`:
    - Bare local paths count only when preceded on the same line by a creation cue (`Saved`).
    - `.png` and `.jpg` resolve to kind `image`; `.json` and `.md` resolve to kind `file`.
    - `use-chat-items.ts` groups `image` + `file` under `files` (6) and `link` under `links` (30).
    - Keep user text and prose free of stray URLs or paths matching `PATH_RE`.
    """
    t0 = REF_TS - 900
    file_paths = [
        "/srv/workspaces/outputs/metrics-summary.json",
        "/srv/workspaces/outputs/release-manifest.json",
        "/srv/workspaces/outputs/dashboard-preview.png",
        "/srv/workspaces/outputs/sidebar-layout.png",
        "/srv/workspaces/outputs/banner-cover.jpg",
        "/srv/workspaces/outputs/architecture-notes.md",
    ]
    file_lines = "\n".join(f"- Saved {p}" for p in file_paths)

    link_lines_a = "\n".join(
        f"- [Reference topic {i:02d}](https://docs.example.test/ref/topic-{i:02d})"
        for i in range(1, 16)
    )
    link_lines_b = "\n".join(
        f"- [Reference topic {i:02d}](https://docs.example.test/ref/topic-{i:02d})"
        for i in range(16, 31)
    )

    return [
        {
            "id": 1001,
            "row_id": 1001,
            "session_id": "chat-many-items",
            "role": "user",
            "content": "Export the six release outputs and collect the thirty reference links.",
            "timestamp": t0,
        },
        {
            "id": 1002,
            "row_id": 1002,
            "session_id": "chat-many-items",
            "role": "assistant",
            "content": f"Generated the six requested output files:\n\n{file_lines}",
            "timestamp": t0 + 180,
        },
        {
            "id": 1003,
            "row_id": 1003,
            "session_id": "chat-many-items",
            "role": "assistant",
            "content": f"First batch of reference links:\n\n{link_lines_a}",
            "timestamp": t0 + 360,
        },
        {
            "id": 1004,
            "row_id": 1004,
            "session_id": "chat-many-items",
            "role": "assistant",
            "content": f"Second batch of reference links:\n\n{link_lines_b}",
            "timestamp": t0 + 600,
        },
    ]


def build_chat_one_item_messages() -> list[dict[str, Any]]:
    """Build messages yielding exactly 1 item (1 web link: `sample-design-note`)."""
    t0 = REF_TS - 720
    return [
        {
            "id": 2001,
            "row_id": 2001,
            "session_id": "chat-one-item",
            "role": "user",
            "content": "Share the single design note link for this thread.",
            "timestamp": t0,
        },
        {
            "id": 2002,
            "row_id": 2002,
            "session_id": "chat-one-item",
            "role": "assistant",
            "content": (
                "Here is the single reference link for this session: "
                "[sample-design-note](https://docs.example.test/notes/sample-design-note)"
            ),
            "timestamp": t0 + 300,
        },
    ]


def build_chat_rich_messages() -> list[dict[str, Any]]:
    """Rich transcript exercising PR previews, Linear preview, Rust fence, tools, clarify, image."""
    t0 = REF_TS - 1800
    rust_block = (
        "```rust\n"
        "pub fn is_visible_session(row: &SessionRow) -> bool {\n"
        "    !row.archived\n"
        "        && !row.hidden\n"
        "        && !row.is_internal_child\n"
        '        && row.source.as_deref() != Some("subagent")\n'
        '        && row.source.as_deref() != Some("cron")\n'
        "}\n"
        "```"
    )
    clarify_args = {
        "questions": [
            {
                "question": "Apply the filter helper to both REST and sidebar caches?",
                "choices": ["Yes, both layers", "Sidebar projection only"],
            }
        ]
    }
    return [
        {
            "id": 3001,
            "row_id": 3001,
            "session_id": "chat-rich",
            "role": "user",
            "content": [
                {
                    "type": "text",
                    "text": (
                        "Check the merged PR [acme/widget-app#252](https://github.com/acme/widget-app/pull/252), "
                        "the open follow-up [acme/widget-app#261](https://github.com/acme/widget-app/pull/261), "
                        "and Linear ticket [ENG-418](https://linear.app/acme/issue/ENG-418/stabilize-sidebar-filter-counts). "
                        "Attached is the layout snapshot before the fix."
                    ),
                },
                {
                    "type": "image_url",
                    "image_url": {
                        "url": "/api/media?path=%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png",
                    },
                    "metadata": {
                        "filename": "before-fix.png",
                        "mime_type": "image/png",
                        "width": 1280,
                        "height": 720,
                        "bytes": 24576,
                        "path": "/srv/workspaces/outputs/before-fix.png",
                    },
                },
            ],
            "timestamp": t0,
        },
        {
            "id": 3002,
            "row_id": 3002,
            "session_id": "chat-rich",
            "role": "assistant",
            "content": "Let me inspect the current filter helper before proposing a patch.",
            "tool_calls": [
                {
                    "id": "call_rich_read_1",
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "arguments": json.dumps(
                            {"path": "/srv/workspaces/alpha-core/src/filter.rs", "offset": 1, "limit": 80}
                        ),
                    },
                }
            ],
            "timestamp": t0 + 45,
        },
        {
            "id": 3003,
            "row_id": 3003,
            "session_id": "chat-rich",
            "role": "tool",
            "tool_call_id": "call_rich_read_1",
            "tool_name": "read_file",
            "name": "read_file",
            "context": "/srv/workspaces/alpha-core/src/filter.rs",
            "args": {"path": "/srv/workspaces/alpha-core/src/filter.rs", "offset": 1, "limit": 80},
            "content": json.dumps(
                {
                    "path": "/srv/workspaces/alpha-core/src/filter.rs",
                    "total_lines": 42,
                    "content": "1|// Missing archived, hidden, and subagent checks.\n2|pub fn is_visible_session(_row: &SessionRow) -> bool { true }\n",
                }
            ),
            "timestamp": t0 + 50,
        },
        {
            "id": 3004,
            "row_id": 3004,
            "session_id": "chat-rich",
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {
                    "id": "call_rich_clarify_2",
                    "type": "function",
                    "function": {
                        "name": "clarify",
                        "arguments": json.dumps(clarify_args),
                    },
                }
            ],
            "timestamp": t0 + 90,
        },
        {
            "id": 3005,
            "row_id": 3005,
            "session_id": "chat-rich",
            "role": "tool",
            "tool_call_id": "call_rich_clarify_2",
            "tool_name": "clarify",
            "name": "clarify",
            "context": "Apply the filter helper to both REST and sidebar caches?",
            "args": clarify_args,
            "content": json.dumps(
                {
                    "answers": [
                        {
                            "question": "Apply the filter helper to both REST and sidebar caches?",
                            "answer": "Yes, both layers",
                        }
                    ]
                }
            ),
            "timestamp": t0 + 180,
        },
        {
            "id": 3006,
            "row_id": 3006,
            "session_id": "chat-rich",
            "role": "assistant",
            "content": (
                "Reviewed https://github.com/acme/widget-app/pull/252 (merged 3h ago) alongside "
                "https://github.com/acme/widget-app/pull/261 (still open) and "
                "https://linear.app/acme/issue/ENG-418/stabilize-sidebar-filter-counts.\n\n"
                "Update `is_visible_session()` to mirror the sidebar predicate before calling "
                "`agent_chat_count()`:\n\n"
                f"{rust_block}\n\n"
                "Next step: approve the workspace test command (`cargo test --workspace`) below "
                "to confirm `is_visible_session()` drops archived, hidden, and delegated rows."
            ),
            "timestamp": REF_TS - 180,
        },
    ]


def build_simple_messages(sid: str, user_text: str, assistant_text: str, started_at: int, last_active: int, base_id: int) -> list[dict[str, Any]]:
    return [
        {
            "id": base_id,
            "row_id": base_id,
            "session_id": sid,
            "role": "user",
            "content": user_text,
            "timestamp": started_at,
        },
        {
            "id": base_id + 1,
            "row_id": base_id + 1,
            "session_id": sid,
            "role": "assistant",
            "content": assistant_text,
            "timestamp": last_active,
        },
    ]


def build_fixture() -> dict[str, Any]:
    rng = random.Random(SEED)

    agents: list[dict[str, Any]] = [
        {
            "name": "primary-agent",
            "path": "/var/lib/hermes-sample/default",
            "is_default": True,
            "model": "mock-reasoning-pro",
            "provider": "nous",
            "has_env": True,
            "skill_count": 6,
            "gateway_running": True,
            "description": "Primary synthetic workspace assistant (no virtual screen).",
            "description_auto": False,
            "display_name": "Hermes",
            "bot_title": "Hermes",
            "ui_meta": {},
            "distribution_name": None,
            "distribution_version": None,
            "distribution_source": None,
            "has_alias": False,
        },
        {
            "name": "bot-agent",
            "path": "/var/lib/hermes-sample/profiles/bot-agent",
            "is_default": False,
            "model": "mock-reasoning-pro",
            "provider": "nous",
            "has_env": True,
            "skill_count": 3,
            "gateway_running": True,
            "description": "Synthetic desktop-capable bot agent (screen currently off).",
            "description_auto": False,
            "display_name": "Atlas",
            "bot_title": "Atlas",
            "ui_meta": {"has_display": True},
            "distribution_name": None,
            "distribution_version": None,
            "distribution_source": None,
            "has_alias": False,
        },
        {
            "name": "secondary-agent",
            "path": "/var/lib/hermes-sample/profiles/secondary-agent",
            "is_default": False,
            "model": "mock-fast-mini",
            "provider": "nous",
            "has_env": False,
            "skill_count": 1,
            "gateway_running": True,
            "description": "Minimal secondary synthetic agent.",
            "description_auto": False,
            "display_name": "Scout",
            "bot_title": "Scout",
            "ui_meta": {},
            "distribution_name": None,
            "distribution_version": None,
            "distribution_source": None,
            "has_alias": False,
        },
    ]

    display_status: dict[str, dict[str, Any]] = {
        "primary-agent": {
            "profile": "primary-agent",
            "profile_key": "primary-agent",
            "supported": False,
            "installed": False,
            "missing": [],
            "running": False,
            "pid": None,
            "display": None,
            "socket": None,
            "geometry": "1280x720",
            "install_command": None,
            "browser": None,
            "blocker": None,
            "memory_available_mb": 8192,
            "memory_limit_mb": 16384,
            "placement": "gateway",
            "image_switch": None,
            "lease": {
                "holder": "agent",
                "viewer_id": None,
                "viewer_hash": None,
                "since": REF_TS,
                "epoch": 1,
                "reason": "",
            },
        },
        "bot-agent": {
            "profile": "bot-agent",
            "profile_key": "bot-agent",
            "supported": True,
            "installed": True,
            "missing": [],
            "running": False,
            "pid": None,
            "display": None,
            "socket": None,
            "geometry": "1280x720",
            "install_command": None,
            "browser": "chromium",
            "blocker": None,
            "memory_available_mb": 8192,
            "memory_limit_mb": 16384,
            "placement": "gateway",
            "image_switch": None,
            "lease": {
                "holder": "agent",
                "viewer_id": None,
                "viewer_hash": None,
                "since": REF_TS - 7200,
                "epoch": 2,
                "reason": "",
            },
        },
        "secondary-agent": {
            "profile": "secondary-agent",
            "profile_key": "secondary-agent",
            "supported": False,
            "installed": False,
            "missing": [],
            "running": False,
            "pid": None,
            "display": None,
            "socket": None,
            "geometry": "1280x720",
            "install_command": None,
            "browser": None,
            "blocker": None,
            "memory_available_mb": 8192,
            "memory_limit_mb": 16384,
            "placement": "gateway",
            "image_switch": None,
            "lease": {
                "holder": "agent",
                "viewer_id": None,
                "viewer_hash": None,
                "since": REF_TS,
                "epoch": 1,
                "reason": "",
            },
        },
    }

    projects: list[dict[str, Any]] = []
    for idx, spec in enumerate(PROJECTS_SPEC):
        created_at = REF_TS - (60 - idx * 5) * 86400
        projects.append(
            {
                "id": spec["id"],
                "profile": "primary-agent",
                "slug": spec["slug"],
                "name": spec["name"],
                "description": spec["description"],
                "icon": spec["icon"],
                "color": spec["color"],
                "board_slug": None,
                "primary_path": spec["primary_path"],
                "archived": False,
                "created_at": created_at,
                "folders": [
                    {
                        "path": spec["primary_path"],
                        "label": spec["name"],
                        "is_primary": True,
                        "added_at": created_at,
                    }
                ],
            }
        )

    sessions: list[dict[str, Any]] = []
    messages: dict[str, list[dict[str, Any]]] = {}

    # ── 1. Special ungrouped active chats on primary-agent (16 chats) ─────────

    # 1a. Unread top-level chat (1m ago)
    sessions.append(
        make_session(
            sid="chat-unread-top",
            profile="primary-agent",
            title="Release checklist confirmation",
            preview="All synthetic gate checks are queued for review.",
            started_at=REF_TS - 480,
            last_active=REF_TS - 60,
            unread=True,
            pinned=False,
            message_count=2,
            tool_call_count=0,
        )
    )
    messages["chat-unread-top"] = build_simple_messages(
        "chat-unread-top",
        "Let me know when the synthetic release checklist is ready.",
        "All synthetic gate checks are queued for review.",
        REF_TS - 480,
        REF_TS - 60,
        4001,
    )

    # 1b. Parent chat (11h ago) + 2 nested branch children (1 working, 1 idle 12h ago)
    sessions.append(
        make_session(
            sid="chat-branch-parent",
            profile="primary-agent",
            title="Investigate sync ordering",
            preview="Compare replay timestamps across concurrent branches.",
            started_at=REF_TS - 14 * 3600,
            last_active=REF_TS - 11 * 3600,
            pinned=False,
            unread=False,
            message_count=6,
            tool_call_count=2,
        )
    )
    messages["chat-branch-parent"] = build_simple_messages(
        "chat-branch-parent",
        "Let's investigate replay ordering across concurrent branches.",
        "Compare replay timestamps across concurrent branches. I can fork a branch to run the benchmark.",
        REF_TS - 14 * 3600,
        REF_TS - 11 * 3600,
        4101,
    )

    sessions.append(
        make_session(
            sid="chat-branch-child-working",
            profile="primary-agent",
            title="Benchmark active replay cursor",
            preview="Running deterministic replay benchmark on branch child...",
            started_at=REF_TS - 15 * 60,
            last_active=REF_TS - 120,
            parent_session_id="chat-branch-parent",
            branched_from="chat-branch-parent",
            is_active=True,
            ended_at=None,
            pinned=False,
            unread=False,
            message_count=3,
            tool_call_count=1,
        )
    )
    messages["chat-branch-child-working"] = build_simple_messages(
        "chat-branch-child-working",
        "Run the deterministic replay benchmark in this branch.",
        "Running deterministic replay benchmark on branch child...",
        REF_TS - 15 * 60,
        REF_TS - 120,
        4111,
    )

    sessions.append(
        make_session(
            sid="chat-branch-child-idle",
            profile="primary-agent",
            title="Draft fallback ordering note",
            preview="Saved rough notes on tie-breaking by session id.",
            started_at=REF_TS - 13 * 3600,
            last_active=REF_TS - 12 * 3600,
            parent_session_id="chat-branch-parent",
            branched_from="chat-branch-parent",
            pinned=False,
            unread=False,
            message_count=2,
            tool_call_count=0,
        )
    )
    messages["chat-branch-child-idle"] = build_simple_messages(
        "chat-branch-child-idle",
        "Sketch a fallback ordering note for equal timestamps.",
        "Documented tie-breaking by deterministic session identifier.",
        REF_TS - 13 * 3600,
        REF_TS - 12 * 3600,
        4121,
    )

    # 1c. Rich transcript chat
    rich_msgs = build_chat_rich_messages()
    sessions.append(
        make_session(
            sid="chat-rich",
            profile="primary-agent",
            title="PR #252 review and filter patch",
            preview="Reviewed acme/widget-app#252 alongside #261 and ENG-418.",
            started_at=REF_TS - 1800,
            last_active=REF_TS - 180,
            cwd="/srv/workspaces/home",
            git_branch="fix/sample-branch",
            pinned=False,
            unread=False,
            message_count=len(rich_msgs),
            tool_call_count=2,
            input_tokens=4820,
            output_tokens=1640,
            cost_usd=0.0184,
        )
    )
    messages["chat-rich"] = rich_msgs

    # 1d. Overview Items scoping: 36 items (6 files + 30 links)
    many_msgs = build_chat_many_items_messages()
    sessions.append(
        make_session(
            sid="chat-many-items",
            profile="primary-agent",
            title="Release bundle outputs and links",
            preview="Exported 6 output files and 30 reference links.",
            started_at=REF_TS - 900,
            last_active=REF_TS - 300,
            pinned=False,
            unread=False,
            message_count=len(many_msgs),
            tool_call_count=0,
        )
    )
    messages["chat-many-items"] = many_msgs

    # 1e. Overview Items scoping: 1 item (1 web link: sample-design-note)
    one_msgs = build_chat_one_item_messages()
    sessions.append(
        make_session(
            sid="chat-one-item",
            profile="primary-agent",
            title="Single design note reference",
            preview="Here is the single reference link for sample-design-note.",
            started_at=REF_TS - 720,
            last_active=REF_TS - 420,
            pinned=False,
            unread=False,
            message_count=len(one_msgs),
            tool_call_count=0,
        )
    )
    messages["chat-one-item"] = one_msgs

    # 1f. Background job session (linked to subagent.roster background=1)
    sessions.append(
        make_session(
            sid="chat-bg-job",
            profile="primary-agent",
            title="Nightly index compaction task",
            preview="Background index compaction is running on sample store.",
            started_at=REF_TS - 1200,
            last_active=REF_TS - 600,
            pinned=False,
            unread=False,
            message_count=2,
            tool_call_count=1,
        )
    )
    messages["chat-bg-job"] = build_simple_messages(
        "chat-bg-job",
        "Start the sample index compaction job in the background.",
        "Started background job `index-compact-01`; it is still running.",
        REF_TS - 1200,
        REF_TS - 600,
        4201,
    )

    # 1g. 8 pinned chats (3 nested branch children, 1 with unread dot)
    pinned_specs = [
        ("chat-pin-1", "Architecture roadmap Q1", True, None, REF_TS - 1800),
        ("chat-pin-2", "Protocol contract tracker", False, None, REF_TS - 2400),
        ("chat-pin-3", "Design token audit", False, None, REF_TS - 3600),
        ("chat-pin-4", "Fixture seed notes", False, None, REF_TS - 4800),
        ("chat-pin-5", "Keyboard shortcut map", False, None, REF_TS - 6000),
        ("chat-pin-branch-1", "Roadmap milestone breakdown", False, "chat-pin-1", REF_TS - 1500),
        ("chat-pin-branch-2", "WebSocket ticket flow checks", False, "chat-pin-2", REF_TS - 2100),
        ("chat-pin-branch-3", "Snapshot pagination edge cases", False, "chat-pin-2", REF_TS - 2200),
    ]
    for idx, (sid, title, is_unread, parent_id, last_act) in enumerate(pinned_specs, start=1):
        start_ts = last_act - 900 if parent_id is None else last_act - 300
        sessions.append(
            make_session(
                sid=sid,
                profile="primary-agent",
                title=title,
                preview=f"Pinned synthetic thread: {title}.",
                started_at=start_ts,
                last_active=last_act,
                pinned=True,
                unread=is_unread,
                parent_session_id=parent_id,
                branched_from=parent_id,
                message_count=4,
                tool_call_count=1 if idx % 2 == 0 else 0,
            )
        )
        messages[sid] = build_simple_messages(
            sid,
            f"Summarize the open items for {title}.",
            f"Pinned synthetic thread: {title}. All sample milestones remain on track.",
            start_ts,
            last_act,
            4300 + idx * 10,
        )

    # ── 2. 29 project chats on primary-agent (8+10+8+1+2) ─────────────────────
    proj_seq = 0
    for spec in PROJECTS_SPEC:
        slug = spec["slug"]
        pid = spec["id"]
        ppath = spec["primary_path"]
        for i in range(1, spec["chat_count"] + 1):
            proj_seq += 1
            sid = f"chat-{slug}-{i:02d}"
            # Keep project chats between 3h and 40h ago, avoiding exact ties.
            age_s = 3 * 3600 + proj_seq * 2340 + rng.randint(10, 120)
            last_act = REF_TS - age_s
            start_ts = last_act - rng.randint(300, 3600)
            verb = TOPIC_VERBS[(proj_seq + i) % len(TOPIC_VERBS)]
            noun = TOPIC_NOUNS[(proj_seq * 3 + i) % len(TOPIC_NOUNS)]
            title = f"{verb} {slug} {noun}"
            sessions.append(
                make_session(
                    sid=sid,
                    profile="primary-agent",
                    title=title,
                    preview=f"{title} — synthetic project thread {i}.",
                    started_at=start_ts,
                    last_active=last_act,
                    model=MODELS[proj_seq % len(MODELS)],
                    project_id=pid,
                    cwd=ppath,
                    git_repo_root=ppath,
                    git_branch=BRANCH_NAMES[(proj_seq + i) % len(BRANCH_NAMES)],
                    message_count=rng.randint(2, 18),
                    tool_call_count=rng.randint(0, 6),
                    input_tokens=rng.randint(600, 8000),
                    output_tokens=rng.randint(200, 3000),
                    cost_usd=rng.uniform(0.001, 0.03),
                )
            )

    # ── 3. Remaining 93 ungrouped active chats on primary-agent ───────────────
    # First 10 sit between 3h and 10h ago so `chat-branch-parent` (11h ago) has
    # newer idle siblings above it unless floated by its working child (2m ago).
    for i in range(1, 94):
        sid = f"chat-ungrouped-{i:03d}"
        if i <= 10:
            age_s = 3 * 3600 + i * 2100 + 37
        else:
            age_s = 13 * 3600 + (i - 10) * 32400 + rng.randint(1, 900)
        last_act = REF_TS - age_s
        start_ts = last_act - rng.randint(180, 2400)
        verb = TOPIC_VERBS[rng.randrange(len(TOPIC_VERBS))]
        noun = TOPIC_NOUNS[rng.randrange(len(TOPIC_NOUNS))]
        title = f"{verb} {noun} #{i:03d}"
        sessions.append(
            make_session(
                sid=sid,
                profile="primary-agent",
                title=title,
                preview=f"Synthetic ungrouped discussion: {title}.",
                started_at=start_ts,
                last_active=last_act,
                model=MODELS[rng.randrange(len(MODELS))],
                project_id=None,
                cwd="/srv/workspaces/home",
                message_count=rng.randint(2, 14),
                tool_call_count=rng.randint(0, 4),
                input_tokens=rng.randint(400, 5000),
                output_tokens=rng.randint(150, 1800),
                cost_usd=rng.uniform(0.0008, 0.015),
            )
        )

    # ── 4. 2,808 excluded sessions on primary-agent (1800 arch + 700 sub + 308 hid)
    for i in range(1, EXCLUDED_COUNTS["archived"] + 1):
        age_s = 86400 + i * 7200 + rng.randint(0, 300)
        last_act = REF_TS - age_s
        sessions.append(
            make_compact_excluded_session(
                sid=f"arch-{i:04d}",
                title=f"Archived note {i:04d}",
                started_at=last_act - 600,
                last_active=last_act,
                source="desktop",
                archived=True,
                hidden=False,
                is_internal_child=False,
                model=MODELS[i % len(MODELS)],
                msg_count=rng.randint(2, 10),
                in_tok=rng.randint(300, 2400),
                out_tok=rng.randint(100, 900),
            )
        )

    for i in range(1, EXCLUDED_COUNTS["subagent"] + 1):
        age_s = 1800 + i * 14400 + rng.randint(0, 300)
        last_act = REF_TS - age_s
        sessions.append(
            make_compact_excluded_session(
                sid=f"sub-{i:04d}",
                title=f"Delegated task {i:04d}",
                started_at=last_act - 240,
                last_active=last_act,
                source="subagent",
                archived=False,
                hidden=False,
                is_internal_child=True,
                model="mock-fast-mini",
                msg_count=rng.randint(2, 6),
                in_tok=rng.randint(200, 1500),
                out_tok=rng.randint(80, 500),
                parent_session_id="chat-branch-parent",
            )
        )

    for i in range(1, EXCLUDED_COUNTS["hidden"] + 1):
        age_s = 3600 + i * 21600 + rng.randint(0, 300)
        last_act = REF_TS - age_s
        sessions.append(
            make_compact_excluded_session(
                sid=f"hid-{i:04d}",
                title=f"Hidden scratch {i:04d}",
                started_at=last_act - 300,
                last_active=last_act,
                source="desktop",
                archived=False,
                hidden=True,
                is_internal_child=False,
                model="mock-fast-mini",
                msg_count=rng.randint(1, 4),
                in_tok=rng.randint(150, 900),
                out_tok=rng.randint(50, 300),
            )
        )

    # ── 5. Companion agents' minimal sessions (separate profiles) ─────────────
    sessions.append(
        make_session(
            sid="bot-chat-001",
            profile="bot-agent",
            title="Screen status check",
            preview="Atlas virtual screen is installed and currently stopped.",
            started_at=REF_TS - 7800,
            last_active=REF_TS - 7200,
            cwd="/srv/workspaces/bot-home",
            message_count=2,
            tool_call_count=0,
        )
    )
    messages["bot-chat-001"] = build_simple_messages(
        "bot-chat-001",
        "Check whether your virtual display is running.",
        "Atlas virtual screen is installed and currently stopped.",
        REF_TS - 7800,
        REF_TS - 7200,
        5001,
    )

    sessions.append(
        make_session(
            sid="bot-chat-002",
            profile="bot-agent",
            title="Browser smoke queue",
            preview="Standing by for the next scheduled capture.",
            started_at=REF_TS - 18000,
            last_active=REF_TS - 17400,
            cwd="/srv/workspaces/bot-home",
            message_count=2,
            tool_call_count=0,
        )
    )

    sessions.append(
        make_session(
            sid="scout-chat-001",
            profile="secondary-agent",
            title="Quick triage note",
            preview="No pending alerts on secondary agent.",
            started_at=REF_TS - 28800,
            last_active=REF_TS - 28200,
            model="mock-fast-mini",
            cwd="/srv/workspaces/scout-home",
            message_count=2,
            tool_call_count=0,
        )
    )
    messages["scout-chat-001"] = build_simple_messages(
        "scout-chat-001",
        "Any alerts to triage?",
        "No pending alerts on secondary agent.",
        REF_TS - 28800,
        REF_TS - 28200,
        6001,
    )

    # ── 6. Active routine (1 enabled routine under primary-agent) ─────────────
    routines: list[dict[str, Any]] = [
        {
            "id": "routine-daily-health-check",
            "name": "daily-health-check",
            "enabled": True,
            "profile": "primary-agent",
            "state": "active",
            "schedule": {
                "kind": "cron",
                "expr": "0 9 * * *",
                "display": "Every day at 09:00 UTC",
            },
            "schedule_display": "Every day at 09:00 UTC",
            "prompt": "Verify synthetic gateway health, disk headroom, and recent build checks.",
            "deliver": "local",
            "last_run_at": "2026-12-17T09:00:00Z",
            "next_run_at": "2026-12-18T09:00:00Z",
            "last_status": "ok",
            "last_error": None,
            "last_delivery_error": None,
            "last_run_silent": False,
            "failure_streak": 0,
            "latest_execution": {
                "id": "exec-daily-health-001",
                "status": "completed",
                "claimed_at": "2026-12-17T09:00:01Z",
                "delivery_outcome": "delivered",
                "error": None,
            },
            "live_execution": None,
            "model": "mock-reasoning-pro",
            "provider": "nous",
            "repeat": None,
            "skills": [],
        }
    ]

    # ── 7. Live runtime overlays (working branch child, background job, approval)
    live_sessions: list[dict[str, Any]] = [
        {
            "current": False,
            "id": "chat-branch-child-working",
            "stored_session_id": "chat-branch-child-working",
            "session_key": "desktop:primary-agent:chat-branch-child-working",
            "profile": "primary-agent",
            "title": "Benchmark active replay cursor",
            "preview": "Running deterministic replay benchmark on branch child...",
            "source": "desktop",
            "model": "mock-reasoning-pro",
            "started_at": REF_TS - 15 * 60,
            "last_active": REF_TS - 120,
            "turn_started_at": REF_TS - 180,
            "message_count": 3,
            "status": "working",
            "running": True,
        }
    ]

    live_work_roster: list[dict[str, Any]] = [
        {
            "session_id": "chat-bg-job",
            "profile": "primary-agent",
            "subagents": 0,
            "background": 1,
            "tasks": [],
        }
    ]

    pending_approvals: dict[str, dict[str, Any]] = {
        "chat-rich": {
            "request_id": "apr_rich_001",
            "command": "cargo test --workspace",
            "description": "Run synthetic workspace unit tests to verify filter changes.",
            "risk": "low",
            "tool_name": "terminal",
        }
    }

    # ── 8. Link previews (GitHub PR + Linear issue) ───────────────────────────
    github_prs: dict[str, dict[str, Any]] = {
        "acme/widget-app#252": {
            "owner": "acme",
            "repo": "widget-app",
            "number": 252,
            "title": "Fix layout sync across sample workspaces",
            "state": "merged",
            "draft": False,
            "merged": True,
            "headRef": "fix/sample-branch",
            "baseRef": "main",
            "author": "dev-one",
            "bodyExcerpt": "Aligns workspace cache invalidation with deterministic ordering and updates synthetic unit coverage.",
            "url": "https://github.com/acme/widget-app/pull/252",
            "isPrivate": True,
            "additions": 733,
            "deletions": 13,
            "changedFiles": 14,
            "updatedAt": "2026-12-17T21:00:00Z",
        },
        "acme/widget-app#261": {
            "owner": "acme",
            "repo": "widget-app",
            "number": 261,
            "title": "Add panel render timing counters",
            "state": "open",
            "draft": False,
            "merged": False,
            "headRef": "feat/panel-metrics",
            "baseRef": "main",
            "author": "dev-two",
            "bodyExcerpt": "Records lightweight frame timing counters for the sidebar and overview panels.",
            "url": "https://github.com/acme/widget-app/pull/261",
            "isPrivate": False,
            "additions": 128,
            "deletions": 42,
            "changedFiles": 5,
            "updatedAt": "2026-12-17T23:15:00Z",
        },
    }

    linear_issues: dict[str, dict[str, Any]] = {
        "acme/ENG-418": {
            "workspace": "acme",
            "identifier": "ENG-418",
            "title": "Stabilize sidebar filter counts for large stores",
            "stateName": "In Progress",
            "stateType": "started",
            "stateColor": "#f2c94c",
            "priority": 2,
            "priorityLabel": "High",
            "assignee": "dev-one",
            "teamKey": "ENG",
            "teamName": "Engineering",
            "projectName": "Alpha Core",
            "labels": [
                {"name": "frontend", "color": "#5e6ad2"},
                {"name": "bug", "color": "#eb5757"},
            ],
            "bodyExcerpt": "Ensure archived, hidden, and delegated subagent sessions are excluded before rendering per-agent chat totals.",
            "url": "https://linear.app/acme/issue/ENG-418/stabilize-sidebar-filter-counts",
            "updatedAt": "2026-12-17T22:30:00Z",
        }
    }

    # ── 9. Models & reasoning effort options ──────────────────────────────────
    models_payload: dict[str, Any] = {
        "model": "mock-reasoning-pro",
        "provider": "nous",
        "providers": [
            {
                "slug": "nous",
                "name": "Nous Sample",
                "models": ["mock-reasoning-pro", "mock-fast-mini", "mock-coder-std"],
                "total_models": 3,
                "is_current": True,
                "authenticated": True,
                "auth_type": "api_key",
                "featured_models": ["mock-reasoning-pro", "mock-fast-mini"],
                "capabilities": {
                    "mock-reasoning-pro": {
                        "fast": False,
                        "ultrafast": False,
                        "context_window": 200000,
                        "reasoning": True,
                        "can_disable_reasoning": True,
                        "reasoning_efforts": ["none", "low", "medium", "high"],
                    },
                    "mock-fast-mini": {
                        "fast": True,
                        "ultrafast": False,
                        "context_window": 128000,
                        "reasoning": False,
                        "can_disable_reasoning": False,
                        "reasoning_efforts": None,
                    },
                    "mock-coder-std": {
                        "fast": False,
                        "ultrafast": False,
                        "context_window": 256000,
                        "reasoning": True,
                        "can_disable_reasoning": True,
                        "reasoning_efforts": ["low", "medium", "high"],
                    },
                },
                "pricing": {
                    "mock-reasoning-pro": {"input": "$2.50", "output": "$10.00", "cache": "$0.60", "free": False},
                    "mock-fast-mini": {"input": "$0.25", "output": "$1.00", "cache": "$0.05", "free": False},
                    "mock-coder-std": {"input": "$1.50", "output": "$6.00", "cache": "$0.30", "free": False},
                },
            }
        ],
    }

    # ── 10. Virtual synthetic files (for /api/files, /api/fs/*, /api/media) ───
    files: dict[str, dict[str, Any]] = {
        "/srv/workspaces/outputs/metrics-summary.json": {
            "mime": "application/json",
            "text": json.dumps({"active_chats": 138, "projects": 5, "total_db": 2946}, indent=2),
            "size": 68,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/release-manifest.json": {
            "mime": "application/json",
            "text": json.dumps({"version": "0.20.0", "reference_ts": REF_ISO}, indent=2),
            "size": 62,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/dashboard-preview.png": {
            "mime": "image/png",
            "base64": TINY_PNG_B64,
            "size": 67,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/sidebar-layout.png": {
            "mime": "image/png",
            "base64": TINY_PNG_B64,
            "size": 67,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/banner-cover.jpg": {
            "mime": "image/jpeg",
            "base64": TINY_JPG_B64,
            "size": 120,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/architecture-notes.md": {
            "mime": "text/markdown",
            "text": "# Architecture Notes\n\nSynthetic placeholder document for golden fixture item preview.\n",
            "size": 88,
            "mtime": REF_TS - 720,
        },
        "/srv/workspaces/outputs/before-fix.png": {
            "mime": "image/png",
            "base64": TINY_PNG_B64,
            "size": 24576,
            "mtime": REF_TS - 1800,
        },
        "/srv/workspaces/alpha-core/src/filter.rs": {
            "mime": "text/x-rust",
            "text": "pub fn is_visible_session(_row: &SessionRow) -> bool { true }\n",
            "size": 62,
            "mtime": REF_TS - 3600,
        },
    }

    # ── Verify invariants before returning ────────────────────────────────────
    primary_rows = [s for s in sessions if s["profile"] == "primary-agent"]
    primary_active = [
        s
        for s in primary_rows
        if not s["archived"] and not s["hidden"] and not s["is_internal_child"] and s["source"] != "subagent"
    ]
    assert len(primary_rows) == 2946, f"expected 2946 primary rows, got {len(primary_rows)}"
    assert len(primary_active) == 138, f"expected 138 primary active rows, got {len(primary_active)}"
    proj_counts = {
        spec["slug"]: sum(1 for s in primary_active if s["project_id"] == spec["id"])
        for spec in PROJECTS_SPEC
    }
    assert proj_counts == {
        "alpha-core": 8,
        "beta-bridge": 10,
        "gamma-docs": 8,
        "delta-tools": 1,
        "epsilon-ui": 2,
    }, f"unexpected project counts: {proj_counts}"
    assert sum(1 for s in primary_active if s["project_id"] is None) == 109
    pinned_rows = [s for s in primary_active if s["pinned"]]
    assert len(pinned_rows) == 8
    assert sum(1 for s in pinned_rows if s.get("_branched_from")) == 3
    assert sum(1 for s in pinned_rows if s["unread"]) == 1
    assert sum(1 for s in primary_active if not s["pinned"] and s["unread"]) == 1
    assert sum(1 for s in primary_rows if s["archived"]) == 1800
    assert sum(1 for s in primary_rows if s["is_internal_child"] and s["source"] == "subagent") == 700
    assert sum(1 for s in primary_rows if s["hidden"]) == 308

    return {
        "meta": {
            "schema_version": 1,
            "seed": SEED,
            "reference_timestamp": REF_ISO,
            "reference_epoch_s": REF_TS,
            "generator": "tools/gen_golden_fixture.py",
            "host": {
                "hostname": "studio.example.test",
                "connection_id": "local",
                "label": "studio.example.test",
                "status": "connected",
                "install_id": "00000000-0000-4000-8000-000000000001",
                "version": "0.20.0",
                "display_version": "0.20.0",
                "release_date": "2026-12-18",
                "commit": "000000000000",
            },
            "expected_counts": {
                "agents": len(agents),
                "primary_agent_projects": len(projects),
                "primary_agent_project_chats": proj_counts,
                "primary_agent_project_chats_total": 29,
                "primary_agent_ungrouped_active_chats": 109,
                "primary_agent_active_visible_chats": 138,
                "primary_agent_excluded_sessions": dict(EXCLUDED_COUNTS),
                "primary_agent_excluded_total": 2808,
                "primary_agent_total_db_sessions": 2946,
                "primary_agent_pinned_chats": 8,
                "primary_agent_pinned_branch_children": 3,
                "primary_agent_pinned_unread": 1,
                "primary_agent_unpinned_unread": 1,
                "primary_agent_active_routines": 1,
                "bot_agent_active_chats": 2,
                "secondary_agent_active_chats": 1,
                "all_profiles_total_sessions": len(sessions),
                "chat_many_items": {"files": 6, "links": 30, "total": 36},
                "chat_one_item": {"files": 0, "links": 1, "total": 1},
            },
        },
        "agents": agents,
        "display_status": display_status,
        "projects": projects,
        "routines": routines,
        "sessions": sessions,
        "messages": messages,
        "live_sessions": live_sessions,
        "live_work_roster": live_work_roster,
        "pending_approvals": pending_approvals,
        "github_prs": github_prs,
        "linear_issues": linear_issues,
        "models": models_payload,
        "files": files,
    }


def _write_text_atomic_nofollow(path: Path, payload: str) -> None:
    if path.is_symlink():
        raise OSError(f"refusing to write through symlink: {path}")
    if path.exists() and not path.is_file():
        raise OSError(f"refusing to overwrite non-regular file: {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(payload)
        if path.is_symlink():
            raise OSError(f"refusing to write through symlink: {path}")
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate fixtures/golden-state.json deterministically.")
    default_out = Path(__file__).resolve().parent.parent / "fixtures" / "golden-state.json"
    parser.add_argument("--output", "-o", type=Path, default=default_out, help="Output JSON path")
    parser.add_argument("--pretty", action="store_true", help="Pretty-print JSON (larger file size)")
    args = parser.parse_args(argv)

    fixture = build_fixture()
    if args.pretty:
        payload = json.dumps(fixture, ensure_ascii=False, indent=2, allow_nan=False) + "\n"
    else:
        payload = json.dumps(fixture, ensure_ascii=False, separators=(",", ":"), allow_nan=False) + "\n"
    try:
        _write_text_atomic_nofollow(args.output, payload)
    except OSError as exc:
        print(f"[gen_golden_fixture] error: failed to write {args.output}: {exc}", file=sys.stderr)
        return 1

    counts = fixture["meta"]["expected_counts"]
    print(f"Wrote {args.output} ({len(payload.encode('utf-8'))} bytes)")
    print(json.dumps(counts, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
