# Golden Fixture Specification (Gate 3)

Deterministic, synthetic fixture and mock gateway implementing the `hermes serve` and Webapp HTTP Representational State Transfer (REST) and WebSocket (WS) JSON-RPC contracts exercised by the five core surfaces of Hermes Desktop (Sidebar, Transcript, Overview, Composer/Model picker, and Auth/Gateway bootstrap).

All hostnames, emails, identifiers, repositories, file paths, and message bodies are synthetic placeholders (RFC 2606 `.example.test`, `acme/widget-app`, `/srv/workspaces/...`, `/var/lib/hermes-sample/...`, `user@example.test`, `dev-one`).

## Artifacts and Runtime Requirements

| Path | Role | Runtime Requirement |
| --- | --- | --- |
| `tools/gen_golden_fixture.py` | Deterministic generator (`SEED = 20261218`) | Python 3 standard library only |
| `fixtures/golden-state.json` | Generated compact UTF-8 golden fixture | Regenerated via `python3 tools/gen_golden_fixture.py` |
| `tools/mock_gateway.mjs` | Authenticated mock REST and RFC 6455 WS server | Node.js >= 22.0.0, zero external npm dependencies |

`mock_gateway.mjs` implements RFC 6455 WebSocket framing directly over `node:http` and `node:crypto` so it requires no external packages.

### Regenerating and Launching

```bash
python3 tools/gen_golden_fixture.py

# Headless REST + WS gateway on an ephemeral loopback port:
node tools/mock_gateway.mjs --port 0

# With a built dist-webapp static route and one-use launch URL:
node tools/mock_gateway.mjs --port 0 --serve-webapp /path/to/dist-webapp
```

When ready, `mock_gateway.mjs` prints one JSON line to `stdout`:

```json
{"port":41234,"token":"<base64url-32B>","url":"http://127.0.0.1:41234","ws_url":"ws://127.0.0.1:41234/api/ws"}
```

When `--serve-webapp` is passed, `launch_url` (`http://127.0.0.1:<port>/webapp/launch#ticket=<43-char-ticket>`) is included. The served `index.html` injects only the non-secret host globals (`__HERMES_UI_SURFACE__="webapp"`, `__HERMES_AUTH_REQUIRED__=false`, `__HERMES_BASE_PATH__=""`, `__HERMES_DASHBOARD_PROFILE__="primary-agent"`, `__HERMES_INITIAL_PROFILE__="primary-agent"`, `__HERMES_DASHBOARD_EMBEDDED_CHAT__=true`); it never embeds the session token in anonymous HTML.

## Reference Clock and Host

- **Reference timestamp:** `2026-12-18T00:00:00Z` (`1797552000` Unix seconds).
- **Host:** `studio.example.test` (`connection_id: "local"`, status `connected`, `gateway_running: true`, `gateway_state: "running"`).
- **Agents (profiles):**
  - `primary-agent` (`display_name: "Hermes"`, `is_default: true`) — **no display capability** (`display.status.supported = false`).
  - `bot-agent` (`display_name: "Atlas"`, `is_default: false`) — **has display capability**, currently stopped (`supported: true, installed: true, running: false`).
  - `secondary-agent` (`display_name: "Scout"`, `is_default: false`) — minimal (`supported: false`).
- `mock_gateway.mjs` resolves omitted profile, `"current"`, and `"default"` to `primary-agent` so both explicit (`?profile=primary-agent`) and fallback (`?profile=default`) callers behave consistently.

## Top-Level Schema (`fixtures/golden-state.json`)

```text
{
  "meta": {
    "schema_version": 1,
    "seed": 20261218,
    "reference_timestamp": "2026-12-18T00:00:00Z",
    "reference_epoch_s": 1797552000,
    "generator": "tools/gen_golden_fixture.py",
    "host": { hostname, connection_id, label, status, install_id, version, display_version, release_date, commit },
    "expected_counts": { ... }
  },
  "agents":            [ ProfileInfo, ... ],          // 3 entries
  "display_status":    { "<profile>": DisplayStatus },
  "projects":          [ ProjectInfo, ... ],          // 5 entries
  "routines":          [ CronJob, ... ],              // 1 entry
  "sessions":          [ StoredSessionRow, ... ],     // 2,949 entries (2,946 primary + 2 bot + 1 secondary)
  "messages":          { "<session_id>": [SessionMessage, ...] },
  "live_sessions":     [ SessionActiveItem, ... ],    // 1 working session (chat-branch-child-working)
  "live_work_roster":  [ SubagentRosterEntry, ... ],  // 1 background job session (chat-bg-job)
  "pending_approvals": { "<session_id>": PendingApproval },
  "github_prs":        { "owner/repo#n": GithubPrPreview },
  "linear_issues":     { "workspace/KEY-N": LinearIssuePreview },
  "models":            ModelOptionsResult,
  "files":             { "/srv/workspaces/...": { mime, size, mtime, text|base64 } }
}
```

Sessions without an explicit key in `messages` receive a deterministic 2-message synthetic transcript derived from their `title`, `preview`, `started_at`, and `last_active` when `GET /api/sessions/{id}/messages` or `session.resume` is called, keeping `golden-state.json` compact (1,499,387 bytes, about 1.43 MiB).

## Intentional Invariant Traps

### 1. Active Visible Count vs. Total Database Rows (`138` vs. `2,946`)

`primary-agent` contains **2,946** total session rows, all with `message_count >= 1` (so `min_messages=1` does not mask missing filters):

| Bucket | Count | Filter Predicate |
| --- | ---: | --- |
| Active visible project chats | 29 | `alpha-core` (8), `beta-bridge` (10), `gamma-docs` (8), `delta-tools` (1), `epsilon-ui` (2) |
| Active visible ungrouped chats | 109 | `project_id === null`, non-archived, non-hidden, non-subagent, non-cron |
| **Subtotal: active visible** | **138** | Sidebar subtitle must read `5 projects · 138 chats` |
| Archived (`archived: true`) | 1,800 | Excluded when `archived=exclude` and in `use-agent-sidebar.ts` |
| Delegated subagents (`source: "subagent"`, `is_internal_child: true`) | 700 | Excluded by `isDelegatedSubagent` (`portal-branch-groups.ts`) |
| Hidden (`hidden: true`) | 308 | Excluded by `!row.hidden` (`use-agent-sidebar.ts`) |
| **Subtotal: excluded** | **2,808** | `1,800 + 700 + 308` |
| **Total `primary-agent` rows** | **2,946** | `138 + 2,808` |

Companion profiles are stored separately (`bot-agent`: 2 active, `secondary-agent`: 1 active; **2,949** rows across all profiles in `sessions[]`).

A client omitting archived, subagent, or hidden filtering immediately shows `2,946` (or `1,146` if it filters only `archived`, or `446` if it forgets `hidden`) instead of `138`. All 8 pinned chats are ungrouped (`project_id: null`) so `mergePortalProjectView` (which excludes pinned rows from project folder counts) leaves the 5 project counts at `8, 10, 8, 1, 2`.

### 2. Overview Items Scoping (`36` vs. `1`)

Hermes Desktop computes a chat's Overview `Items` client-side by paging `GET /api/sessions/{id}/messages` and running `collectArtifactsForSession` (`apps/desktop/src/app/artifacts/artifact-utils.ts`), not via a separate `/api/items` endpoint:

- **`chat-many-items`:** 3 assistant messages containing 6 creation-cued file paths (`Saved /srv/workspaces/outputs/...` covering `.json` ×2, `.png` ×2, `.jpg` ×1, `.md` ×1) plus 30 unique links (`https://docs.example.test/ref/topic-01` .. `topic-30`). `use-chat-items.ts` combines `image` + `file` under `files` (**6**) and `link` under `links` (**30**) -> **36 items total**.
- **`chat-one-item`:** 1 assistant message containing a single link `[sample-design-note](https://docs.example.test/notes/sample-design-note)` -> **1 item total** (0 files, 1 link).
- Both sessions sit within the top 30 most recent chats (`REF - 300` and `REF - 420`) so they fall inside `INDEXED_CHAT_WINDOW = 30`.

### 3. Screen Section Visibility (`Hermes` hidden vs. `Atlas` "Screen is off")

`OverviewAgentScreenPreview` maps `display.status` via `portalTone`:

- `primary-agent` ("Hermes"): `supported: false` -> tone `'unsupported'` -> hidden.
- `bot-agent` ("Atlas"): `supported: true, installed: true, running: false` -> tone `'off'` -> renders **`"Screen is off"`**.
- `secondary-agent` ("Scout"): `supported: false` -> tone `'unsupported'` -> hidden.

### 4. Nested Branch Child Active Sorting and Pinned Branches

- **Active-child cluster** (unpinned):
  - `chat-branch-parent`: `last_active = REF - 11h`, idle.
  - `chat-branch-child-working`: `_branched_from: "chat-branch-parent"`, `parent_session_id: "chat-branch-parent"`, `last_active = REF - 2m`, `is_active: true`, present in `session.active_list` with `status: "working"`.
  - `chat-branch-child-idle`: `_branched_from: "chat-branch-parent"`, `last_active = REF - 12h`, idle.
  - Ten ungrouped idle chats (`chat-ungrouped-001` .. `010`) sit between `3h` and `10h` ago so `chat-branch-parent` (11h ago) stays below them unless a client implements `groupPortalBranches`, which floats the parent cluster to its freshest or working branch child.
- **Pinned cluster** (8 total): `chat-pin-1` .. `chat-pin-5` (top-level; `chat-pin-1` has `unread: true`) plus 3 pinned nested branch children (`chat-pin-branch-1` under `chat-pin-1`; `chat-pin-branch-2` and `chat-pin-branch-3` under `chat-pin-2`).
- **Top-level unread:** `chat-unread-top` (`last_active = REF - 1m`, `unread: true`, `pinned: false`).
- **Background job:** `chat-bg-job` (`last_active = REF - 10m`), listed in `subagent.roster` with `{ session_id: "chat-bg-job", subagents: 0, background: 1 }`.

### 5. Rich Transcript and Link Previews (`chat-rich`)

`chat-rich` (6 messages plus 1 pending terminal approval in `session.resume`) covers:

- Merged private GitHub pull request (PR) `acme/widget-app#252` (`isPrivate: true`, `state: "merged"`, `merged: true`, `additions: 733`, `deletions: 13`, `changedFiles: 14`, `author: "dev-one"`, `headRef: "fix/sample-branch"`, `baseRef: "main"`, `updatedAt: "2026-12-17T21:00:00Z"` = 3h before `REF`).
- Open public GitHub PR `acme/widget-app#261` (`isPrivate: false`, `state: "open"`, `+128/-42`, `author: "dev-two"`).
- Linear issue `acme/ENG-418` (`stateName: "In Progress"`, `stateType: "started"`, `priority: 2`, `assignee: "dev-one"`, 2 labels).
- Fenced Rust code block, inline code spans, `read_file` tool call and result row, completed `clarify` tool call and result card, pending `approval` (`cargo test --workspace`) on `session.resume`, and multimodal user message image attachment metadata (`/api/media?path=%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png`, `1280x720`).

### 6. Authentication and Single-Use Ticket Enforcement

- All `/api/*` paths outside `PUBLIC_API_PATHS` return `401 {"detail":"Unauthorized"}` when missing or carrying an invalid credential.
- Accepted REST credentials (timing-safe comparison): `Authorization: Bearer <token>` or `X-Hermes-Session-Token: <token>`.
- `POST /api/webapp/socket-ticket?socket=gateway[&profile=...]` mints a **single-use, 30-second time-to-live (TTL)** ticket.
- `GET /api/ws` rejects upgrades missing a valid ticket or bearer/session header with pre-accept `HTTP 401` (`X-Hermes-WS-Close-Code: 4401`). When a ticket is passed via `Sec-WebSocket-Protocol: hermes-gateway-v1, hermes-gateway-ticket.<ticket>`, only `hermes-gateway-v1` is echoed back. Reusing a consumed ticket is rejected with `401`. Non-loopback `Origin` headers are rejected with `403`.

## Endpoint Contract Table

Upstream file paths refer to the `hermes-agent` repository.

### HTTP REST

| Method and Path | Auth | Purpose | Upstream Reference |
| --- | --- | --- | --- |
| `GET /api/health` | Public | Liveness and version probe | `hermes_cli/web_routers/status.py`, `hermes_cli/dashboard_auth/public_paths.py` |
| `GET /api/status` | Public | Gateway status, profiles, components | `hermes_cli/web_routers/status.py`, `hermes_cli/web_routers/status_public.py` |
| `GET /api/model/info` | Public | Active model context and capabilities | `hermes_cli/web_routers/models.py`, `apps/desktop/src/api/models.ts` |
| `GET /api/dashboard/themes`, `/api/dashboard/plugins` | Public | Theme list and enabled dashboard plugins | `hermes_cli/web_routers/dashboard_ui.py` |
| `GET /api/auth/me` | Token | Current principal identity | `hermes_cli/dashboard_auth/routes.py` |
| `POST /api/webapp/socket-ticket` | Token | Mint single or grouped WS tickets (30 s, single-use) | `hermes_cli/web_routers/webapp.py`, `apps/desktop/src/lib/browser-transport.ts` |
| `GET /api/profiles`, `/api/profiles/active` | Token | Agent/profile roster and active profile | `hermes_cli/web_routers/profiles.py`, `apps/desktop/src/api/profiles.ts` |
| `GET /api/profiles/sessions/sidebar` | Token | Grouped `recents`/`cron`/`messaging` slices and `profiles_usage.sessions` (entity tag, ETag) | `hermes_cli/web_routers/profiles.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/profiles/sessions` | Token | Cross-profile paginated sessions (ETag) | `hermes_cli/web_routers/profiles.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/profiles/projects/tree` | Token | Cross-profile project tree | `hermes_cli/web_routers/profiles.py`, `apps/desktop/src/store/projects.ts` |
| `POST /api/profiles/sessions/pull-requests` | Token | PR links associated with session IDs | `hermes_cli/web_routers/profiles.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions` | Token | Single-profile paginated sessions (cap 100, ETag) | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/search` | Token | Search sessions (includes archived) | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/stats` | Token | Store totals (`total: 2946`, `active_store: 138`, `archived: 1800`, `hidden: 308`, `subagent: 700`) | `hermes_cli/web_routers/sessions.py` |
| `GET /api/sessions/{id}`, `PATCH`, `DELETE` | Token | Session detail and sidebar mutations | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/{id}/mutation-snapshot` | Token | Compare-and-swap (CAS) revision snapshot | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/{id}/messages` | Token | Paginated transcript (`order=latest\|oldest`, echoes `pagination.order`) | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/{id}/messages/{mid}` | Token | Single full message row | `hermes_cli/web_routers/sessions.py`, `apps/desktop/src/api/sessions.ts` |
| `GET /api/sessions/{id}/timeline` | Token | User prompt timeline entries | `hermes_cli/web_routers/sessions.py` |
| `GET /api/cron/jobs`, `POST .../pause\|resume\|trigger` | Token | Routines list (JSON array) and state toggle | `hermes_cli/web_routers/cron.py`, `apps/desktop/src/api/cron.ts` |
| `GET /api/git/github-pr` | Token | GitHub PR preview (`owner`, `repo`, `number`) | `hermes_cli/web_routers/git.py`, `apps/desktop/src/lib/github-pr-links.ts` |
| `GET /api/linear/issue` | Token | Linear issue preview (`workspace`, `identifier`) | `hermes_cli/web_routers/linear.py`, `apps/desktop/src/lib/linear-issue-links.ts` |
| `GET /api/model/options`, `/recommended-default` | Token | Model and reasoning-effort picker inventory | `hermes_cli/web_routers/models.py`, `apps/desktop/src/api/models.ts` |
| `GET /api/files`, `/api/files/read`, `/api/fs/*`, `/api/media` | Token | Synthetic file metadata, text, data URLs, and image bytes | `hermes_cli/web_routers/files.py` |
| `GET/PATCH /api/ui-preferences`, `GET /api/gateway-connections` | Token | Webapp bootstrap state and connection registry | `hermes_cli/web_routers/ui_preferences.py`, `hermes_cli/web_routers/gateway_connections.py` |
| `GET /webapp/launch`, `POST /webapp/window-session` | Ticket | One-use window-ticket exchange (only with `--serve-webapp`) | `hermes_cli/web_routers/webapp.py`, `apps/desktop/src/lib/browser-launch-session.ts` |

### WebSocket JSON-RPC (`GET /api/ws`)

On upgrade success, the server immediately pushes the `gateway.ready` notification.

| RPC Method / Event | Direction | Purpose | Upstream Reference |
| --- | --- | --- | --- |
| `event` (`gateway.ready`) | Server → Client | Initial handshake payload (`change_events`, `heartbeat`, `replay_epoch`, `resumed_handshake`, `session_authority`) | `tui_gateway/ws.py`, `apps/shared/src/json-rpc-gateway.ts` |
| `client.hello` | Client → Server | Folded post-upgrade handshake | `tui_gateway/contracts/canonical_hello.py` |
| `client.capabilities`, `gateway.capabilities`, `ping`, `client.activity` | Client → Server | Liveness and capability negotiation | `tui_gateway/contracts/liveness.py` |
| `session.list` (alias `sessions.list`) | Client → Server | Stored human-facing sessions | `tui_gateway/contracts/sessions.py` |
| `session.active_list` | Client → Server | Live running sessions (`chat-branch-child-working`) | `tui_gateway/contracts/sessions.py` |
| `session.resume`, `session.activate`, `session.most_recent`, `session.status`, `session.history`, `session.events.since` | Client → Server | Attach/snapshot and replay cursors | `tui_gateway/contracts/sessions.py` |
| `projects.list`, `projects.get`, `projects.tree`, `projects.project_sessions`, `projects.set_active`, `projects.discover_repos` | Client → Server | Per-profile projects and sidebar tree | `tui_gateway/contracts/projects_pets.py` |
| `display.status`, `display.thumbnail` | Client → Server | Per-profile virtual screen state | `tui_gateway/contracts/display.py`, `apps/desktop/src/plugins/hermes-bots/screen-connection.ts` |
| `subagent.roster`, `delegation.status` | Client → Server | Live background job (`chat-bg-job`) and subagent counts | `tui_gateway/contracts/profiles_vault_complete_foreign_subagents.py`, `apps/desktop/src/app/contrib/hooks/use-live-work-roster.ts` |
| `model.options`, `config.get` | Client → Server | Model picker and config snapshot | `tui_gateway/contracts/config_free_tier_control.py` |
| `pet.info`, `pet.info.meta`, `plugins.manage`, `skills.list`, `mcp.list`, `process.list` | Client → Server | Secondary desktop boot and status probes | `tui_gateway/contracts/projects_pets.py` |

## Expected Invariant Assertions

```json
{
  "reference_timestamp": "2026-12-18T00:00:00Z",
  "host": "studio.example.test",
  "agents": [
    { "name": "primary-agent", "display_name": "Hermes", "is_default": true, "display_supported": false, "overview_screen": "hidden" },
    { "name": "bot-agent", "display_name": "Atlas", "is_default": false, "display_supported": true, "display_running": false, "overview_screen": "Screen is off" },
    { "name": "secondary-agent", "display_name": "Scout", "is_default": false, "display_supported": false, "overview_screen": "hidden" }
  ],
  "primary_agent": {
    "projects": {
      "alpha-core": 8,
      "beta-bridge": 10,
      "gamma-docs": 8,
      "delta-tools": 1,
      "epsilon-ui": 2
    },
    "project_count": 5,
    "project_chats": 29,
    "ungrouped_active_chats": 109,
    "active_visible_chats": 138,
    "excluded": { "archived": 1800, "subagent": 700, "hidden": 308, "total": 2808 },
    "total_db_sessions": 2946,
    "pinned": { "total": 8, "branch_children": 3, "unread": 1 },
    "unpinned_unread": 1,
    "unread_top_id": "chat-unread-top",
    "working_branch_child_id": "chat-branch-child-working",
    "working_branch_parent_id": "chat-branch-parent",
    "background_job_id": "chat-bg-job",
    "active_routines": 1,
    "items_scoping": {
      "chat-many-items": { "files": 6, "links": 30, "total": 36 },
      "chat-one-item": { "files": 0, "links": 1, "total": 1 }
    }
  },
  "link_previews": {
    "github_pr_merged": { "key": "acme/widget-app#252", "state": "merged", "isPrivate": true, "additions": 733, "deletions": 13, "author": "dev-one" },
    "github_pr_open": { "key": "acme/widget-app#261", "state": "open", "isPrivate": false },
    "linear_issue": { "key": "acme/ENG-418", "stateType": "started" }
  }
}
```
