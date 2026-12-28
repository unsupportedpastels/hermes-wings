/** Read-only projections of the synthetic chat store. No provider or filesystem reads. */
import { createHash } from 'node:crypto'

const record = (value) => value !== null && typeof value === 'object' && !Array.isArray(value)
const text = (value) => typeof value === 'string'
const integer = Number.isInteger
const number = Number.isFinite

// Session ids in this fixture's transcript and runtime indexes are global. Don't
// guess the owner when a synthetic case supplies two rows with the same id.
function sessionTip(store, ambiguous, sessionId, profile, refuse) {
  const row = store.findSession(sessionId)
  if (!row) throw refuse('not_found')
  if (row.profile !== profile || ambiguous.has(row.id)) throw refuse('profile_mismatch')
  // Ancillary polling must not open a cold chat. The existing snapshot path
  // registers the runtime on create/resume; a fixture may also start live.
  if (!store.chatViews.isOpen(row) && !store.liveSessions.some((s) =>
    s.profile === profile && (s.stored_session_id || s.id) === row.id)) throw refuse('not_found')

  // Ordinary mock compression replaces rows in place. For split fixtures only
  // follow explicit continuations, never a branch or a sibling agent's copy.
  let tip = row
  const seen = new Set()
  while (tip.end_reason === 'compression') {
    if (seen.has(tip.id)) throw refuse('storage_unavailable')
    seen.add(tip.id)
    const next = store.sessions.filter((s) => s.profile === profile && s.parent_session_id === tip.id &&
      s.continuation_kind === 'compression')
    if (next.length !== 1 || ambiguous.has(next[0].id)) throw refuse('storage_unavailable')
    tip = next[0]
  }
  return tip
}

// A rough local estimate over the generated fixture's text and tool messages.
// Use the model-facing body, not row ids, timestamps, rendered previews or the
// cumulative input counter on the sidebar row. Files named in text stay text.
function estimate(value) {
  const rest = value.replace(/[\u1100-\u11ff\u2e80-\u9fff\ua960-\ua97f\uac00-\ud7af\uf900-\ufaff\uff00-\uffef]/g, '')
  return value.length - rest.length + Math.ceil(Buffer.byteLength(rest) / 4)
}

function breakdown(store, row) {
  const model = row.model || store.models.model
  const provider = store.models.providers.find((p) => p.slug === (row.provider || store.models.provider))
  const max = provider?.capabilities?.[model]?.context_window ?? 0
  const categories = []
  if (row.system_prompt) categories.push({ id: 'system_prompt', label: 'System prompt',
    color: 'var(--context-usage-system)', tokens: estimate(row.system_prompt) })
  let tokens = 0
  for (const m of store.getMessages(row.id)) {
    if ((m.active != null && !m.active) || m.role === 'session_meta') continue
    const { role, content, api_content, tool_calls, tool_call_id, name, reasoning_content } = m
    const sidecar = (role === 'user' || role === 'assistant') && text(api_content) && api_content && !Array.isArray(content)
    tokens += estimate(JSON.stringify({ role, content: sidecar ? api_content : content, tool_calls, tool_call_id, name, reasoning_content }))
  }
  categories.push({ id: 'conversation', label: 'Conversation', color: 'var(--context-usage-conversation)', tokens })
  const total = categories.reduce((sum, c) => sum + c.tokens, 0)
  const used = max ? Math.min(total, max) : total
  // The gateway rounds exact half percentages to the nearest even integer.
  const percent = max ? used / max * 100 : 0
  const lower = Math.floor(percent)
  const rounded = percent - lower === 0.5 && lower % 2 === 0 ? lower : Math.round(percent)
  return { categories, estimated_total: total, context_used: used, context_max: max, context_percent: rounded,
    context_estimated: true, context_source: 'local_estimate', model }
}

// Only visible control fields belong in a fixture. Validate the whole shape:
// malformed state isn't an empty card, and unknown keys must not reach a client.
function fields(value, required, optional = {}) {
  return record(value) && Object.entries(required).every(([key, check]) => check(value[key])) &&
    Object.keys(value).every((key) => Object.hasOwn(required, key) || (Object.hasOwn(optional, key) && optional[key](value[key])))
}
const status = (s) => ['active', 'paused', 'done'].includes(s)
const contract = (c) => fields(c, { outcome: text, verification: text, constraints: text, boundaries: text, stop_when: text })
const gate = (g) => fields(g, { command: text, attempts: integer, max_retries: integer, timeout_seconds: integer,
  last_exit_code: (n) => n === null || integer(n) })
const barrier = (b) => b?.type === 'until'
  ? fields(b, { type: text, reason: text, until_at: number })
  : fields(b, { type: (s) => ['pid', 'session'].includes(s), reason: text, target: b?.type === 'pid' ? integer : text })
const goalState = (v) => fields(v, { title: text, status, turns_used: integer, max_turns: integer, contract,
  subgoals: (a) => Array.isArray(a) && a.every(text), gates: (a) => Array.isArray(a) && a.every(gate) },
  { created_at: number, updated_at: number, paused_reason: text, last_reason: text, wait_barrier: barrier,
    last_verdict: (s) => ['blocked', 'continue', 'done', 'skipped', 'wait'].includes(s) })
const loopState = (v) => fields(v, { prompt: text, status, mode: (m) => ['interval', 'self_paced'].includes(m),
  interval_seconds: number, current_delay: number, times: integer, until: text, max_ticks: integer, ticks_fired: integer,
  created_at: number, last_fired_at: number, next_due_at: number, awaiting_response: (b) => typeof b === 'boolean' },
  { paused_reason: text, last_stop_reason: text })
const heartbeatState = (v) => fields(v, { prompt: text, status: (s) => ['active', 'paused'].includes(s),
  interval_seconds: integer, created_at: number, last_fired_at: number, fire_count: integer })

function snapshot(state, refuse, stableStringify) {
  let updated_at = 0
  function part(value, check, timestamp) {
    if (value == null) return null
    const cleared = value.status === 'cleared'
    if (cleared ? !fields(value, { status: text }, { created_at: number, [timestamp]: number }) : !check(value)) {
      throw refuse('storage_unavailable')
    }
    updated_at = Math.max(updated_at, value.created_at ?? 0, value[timestamp] ?? 0)
    return cleared ? null : value
  }
  if (!record(state) || Object.keys(state).some((k) => !['goal', 'loop', 'heartbeat'].includes(k))) {
    throw refuse('storage_unavailable')
  }
  const goal = part(state.goal, goalState, 'updated_at')
  const loop = part(state.loop, loopState, 'last_fired_at')
  const heartbeat = part(state.heartbeat, heartbeatState, 'last_fired_at')
  const deferred = loop?.status === 'active' && goal?.status === 'active' && !goal.wait_barrier
  const visible = { goal, loop: loop && { ...loop, deferred_by_goal: deferred }, heartbeat }
  const revision = goal || loop || heartbeat ? createHash('sha256').update(stableStringify(visible)).digest('hex') : ''
  return { control: { ...visible, revision, updated_at } }
}

function inbox(store, profile, limit, refuse) {
  const items = store.sessions.filter((s) => s.profile === profile && s.end_reason !== 'compression' &&
    record(s.model_config?.cron_inbox))
    .sort((a, b) => b.started_at - a.started_at).slice(0, 200).map((s) => {
      const marker = s.model_config.cron_inbox
      const continued = Boolean(s.model_config.cron_inbox_continued)
      const delivered_at = Number(marker.delivered_at || 0)
      if (!number(delivered_at)) throw refuse('storage_unavailable')
      return { session_id: s.id, job_id: String(marker.job_id || ''), job_name: String(marker.job_name || marker.job_id || ''),
        delivered_at, preview: String(marker.preview || ''),
        unread: continued ? s.last_read_at === 0 : Boolean(s.unread), running: s.ended_at == null && !continued }
    })
  items.sort((a, b) => b.delivered_at - a.delivered_at)
  return { items: items.slice(0, limit), unread_count: items.filter((item) => item.unread).length }
}

const MAX_HISTORY_ENTRIES = 1000
const MAX_HISTORY_CHARS = 2000

// Linear-time subset of pinned credential-shape rules (gateway/session_prompt_history.py,
// apps/desktop/src/lib/browser-client-log-redaction.ts, agent/redact.py). Not the full
// backend redactor; keeps synthetic credential-shaped prompts out of in-memory history.
const URL_USERINFO_RE = /[a-z][a-z0-9+.-]*:\/\/[^/\s:@"'<>]+:[^/\s@"'<>]+@/i
const VENDOR_TOKEN_RE =
  /(?<![A-Za-z0-9_])(?:sk-[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}|ctx7sk-[A-Za-z0-9_-]{10,}|sk_(?:live|test)_[A-Za-z0-9]{10,}|sk_[A-Za-z0-9_]{10,}|rk_live_[A-Za-z0-9]{10,}|gh[pousr]_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|xoxd-[A-Za-z0-9%+/=-]{8,}|xox[a-eprs]-[A-Za-z0-9-]{8,}|xapp-\d+-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{30,}|GOCSPX-[A-Za-z0-9_-]{8,}|AKIA[A-Z0-9]{16}|hf_[A-Za-z0-9]{10,}|npm_[A-Za-z0-9]{10,}|pypi-[A-Za-z0-9_-]{10,}|eyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_=-]{4,}){1,2})/
const BEARER_RE = /\b(?:Bearer|Basic)\s+(?!(?:realm|scope|error|error_description|error_uri)=|\[REDACTED\])[A-Za-z0-9._~+/=-]{8,}/i
const SENSITIVE_ASSIGN_RE =
  /(?<![A-Za-z0-9_])(?:[A-Za-z0-9-]+_){0,4}(?:api_?key|(?:access|refresh|id|auth|session|user)_?token|ws_?ticket|client_?secret|(?:private|secret)_?key|passphrase|password|passwd|secret|token|ticket|authorization|proxy-authorization|x-api-key)\b[ \t]*[:=][ \t]*(?!\[REDACTED\](?=$|[\s,}\]"';])|(?:undefined|null|true|false)(?=$|[\r\n,}\]"';]))[^\s,}\];]+/i
const SENSITIVE_QUERY_RE =
  /[?#&;](?:access_?token|api_?key|auth(?:_?token)?|client_?secret|code|hermes_?session|id_?token|jwt|key|passw(?:or)?d|private_?key|refresh_?token|secret(?:_?key)?|security_?token|session(?:_?token)?|sig(?:nature)?|ticket|token|user_?token|ws_?ticket|x[-_]amz[-_]signature|x[-_]amz[-_]security[-_]token|x[-_]goog[-_]signature)=[^?#&;\s"'<>]+/i
const BASIC_PAIR_RE =
  /(?<![A-Za-z0-9_.-])([A-Za-z][A-Za-z0-9_.-]{0,63})=(["']?)([A-Za-z0-9._~-]{2,}):(?!\/\/)([^\s'"/:@]+)\2(?![^\s;,&|)\]}"'`])/g
const BASIC_PAIR_NAME_RE = /auth|basic|cred|login|proxy|userpass|userinfo/i
const VERSION_TAG_RE = /^[vV]?\d+(?:\.\d+)+/
const WORD_TAG_RE = /^[a-z]+(?:[.-][a-z]+)*$/
const HASH_ALGOS = new Set([
  'md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512', 'sha3-224', 'sha3-256',
  'sha3-384', 'sha3-512', 'blake2b', 'blake2s', 'ripemd160', 'crc32', 'crc32c',
])
const PEM_RE = new RegExp('-----BEGIN (?:[A-Z0-9]+ )?PRIVATE ' + 'KEY-----')

function withinCodePoints(value, max) {
  if (value.length <= max) return true
  if (value.length > max * 2) return false
  let count = 0
  for (const _ of value) if (++count > max) return false
  return true
}

function carriesCredential(value) {
  if ((value.includes('://') && URL_USERINFO_RE.test(value)) || PEM_RE.test(value) ||
      VENDOR_TOKEN_RE.test(value) || BEARER_RE.test(value) ||
      SENSITIVE_QUERY_RE.test(value) || SENSITIVE_ASSIGN_RE.test(value)) {
    return true
  }
  if (value.includes('=') && value.includes(':')) {
    for (const [, name, , user, pass] of value.matchAll(BASIC_PAIR_RE)) {
      if (BASIC_PAIR_NAME_RE.test(name) && !HASH_ALGOS.has(user.toLowerCase()) &&
          pass.length >= 8 && /[A-Za-z]/.test(pass) && !VERSION_TAG_RE.test(pass) && !WORD_TAG_RE.test(pass)) {
        return true
      }
    }
  }
  return false
}

function normalizeHistory(prompts, refuse) {
  if (!Array.isArray(prompts)) throw refuse('storage_unavailable')
  const entries = new Set()
  for (const raw of prompts) {
    if (!text(raw)) throw refuse('storage_unavailable')
    const line = raw.trim()
    if (!line || !withinCodePoints(line, MAX_HISTORY_CHARS) || carriesCredential(line)) continue
    entries.add(line)
    if (entries.size === MAX_HISTORY_ENTRIES) break
  }
  return [...entries]
}

/** Optional chat_reads[profile]: controls keyed by stored id, preselected inert
 * typed_prompts (newest first), and unsupported / fail_once method lists.
 * A new store, including a scenario reset, starts with fresh prompt history and failure controls. */
export function createChatReader(store, data, { rpcRefusal, stableStringify }) {
  const profiles = new Map(Object.entries(data.chat_reads ?? {}))
  const ambiguous = new Set()
  if (store.sessionsById.size !== store.sessions.length) {
    for (const row of store.sessions) if (store.sessionsById.get(row.id) !== row) ambiguous.add(row.id)
  }
  const failures = new Map([...profiles].map(([name, config]) => [name, new Set(config.fail_once)]))
  const promptHistories = new Map()
  const loadHistory = (profile, config) => {
    let entries = promptHistories.get(profile)
    if (!entries) {
      entries = normalizeHistory(config.typed_prompts ?? [], rpcRefusal)
      promptHistories.set(profile, entries)
    }
    return entries
  }
  return (method, params, boundProfile) => {
    const p = params ?? {}
    if (!record(p) || (p.profile != null && !text(p.profile))) throw rpcRefusal('invalid_params')
    const profile = p.profile?.trim() ? store.resolveProfile(p.profile) : boundProfile
    if (!store.hasProfile(boundProfile) || !store.hasProfile(profile)) throw rpcRefusal('profile_mismatch')
    const config = profiles.get(profile) ?? {}
    if (config.unsupported?.includes(method)) throw { code: -32601, message: `Method not found: ${method}` }
    const session = method === 'session.context_breakdown' || method === 'session.control.read'
    const addPrompt = method === 'prompt.history.add'
    const allowed = session ? ['session_id', 'profile']
      : method === 'inbox.list' ? ['profile', 'limit']
      : addPrompt ? ['profile', 'text']
      : ['profile']
    if (Object.keys(p).some((k) => !allowed.includes(k)) ||
        (session && (!text(p.session_id) || !p.session_id.trim())) ||
        (addPrompt && !text(p.text))) {
      throw rpcRefusal('invalid_params')
    }
    const { limit = 50 } = p
    if (!integer(limit) || limit < 1 || limit > 200) {
      throw rpcRefusal('invalid_params', { field: 'limit', detail: 'must be an integer 1..200' })
    }
    const row = session && sessionTip(store, ambiguous, p.session_id, profile, rpcRefusal)
    if (failures.get(profile)?.delete(method)) throw { ...rpcRefusal('storage_unavailable'), code: 5001 }
    switch (method) {
      case 'session.context_breakdown': return breakdown(store, row)
      case 'session.control.read': {
        const states = config.controls ?? {}
        if (!record(states)) throw rpcRefusal('storage_unavailable')
        return snapshot(Object.hasOwn(states, row.id) ? states[row.id] : {}, rpcRefusal, stableStringify)
      }
      case 'inbox.list': return inbox(store, profile, limit, rpcRefusal)
      case 'prompt.history.list': return { entries: [...loadHistory(profile, config)] }
      case 'prompt.history.add': {
        const entries = loadHistory(profile, config)
        const line = p.text.trim()
        // Keep in-memory state strictly bounded to list's entry/code-point caps; unlike pinned
        // session_prompt_history.py's append-only FileHistory, omit >2000-code-point prompts and
        // return remembered: false so add and list stay consistent with no backing file.
        if (!line || !withinCodePoints(line, MAX_HISTORY_CHARS) || carriesCredential(line)) {
          return { ok: true, remembered: false }
        }
        if (entries[0] !== line) {
          const existing = entries.indexOf(line)
          if (existing > 0) entries.splice(existing, 1)
          entries.unshift(line)
          if (entries.length > MAX_HISTORY_ENTRIES) entries.length = MAX_HISTORY_ENTRIES
        }
        return { ok: true, remembered: true }
      }
    }
  }
}
