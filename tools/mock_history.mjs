/** Fixtures hold the display transcript in order, not raw generations of the database. */
function integer(query, name, fallback, min, max = Number.MAX_SAFE_INTEGER) {
  const raw = query.get(name)?.trim()
  if (raw === undefined && fallback !== undefined) return fallback
  const n = Number(raw)
  if (!/^[+-]?\d+(?:\.0+)?$/.test(raw) || !Number.isSafeInteger(n) || n < min || n > max) {
    throw Object.assign(new Error(`Invalid ${name}`), { status: 422 })
  }
  return n
}

const rowId = (m) => m.row_id ?? m.id
const notice = /^(?:\[IMPORTANT: (?:Background process |Shell hook wake\.)|\[ASYNC (?:DELEGATION )?(?:BATCH )?COMPLETE\b|A background (?:fan-out of \d+ subagent\(s\)|subagent) you dispatched earlier has finished\.)/i

// A non-prompt still occupies a display slot, but cannot be a jump destination.
function prompt(m) {
  if (m.role !== 'user' || (m.display_kind && m.display_kind !== 'steer')) return ''
  if (m._compressed_summary && !m.display_content) return ''
  // Steer words projected from api_content are visible, but only an inline marker is indexed.
  const steer = m.display_kind === 'steer'
  const content = steer ? m.content : (m.display_content ?? m.content)
  let text = Array.isArray(content)
    ? content.map((p) => typeof p === 'string' ? p : p?.text).join(' ')
    : content
  if (typeof text !== 'string') return ''
  if (steer) {
    text = /\[OUT-OF-BAND USER MESSAGE[^\]]*\]([\s\S]*?)\[\/OUT-OF-BAND USER MESSAGE\]/.exec(text)?.[1] ?? ''
  }
  text = text.trim().replace(/\s+/g, ' ')
  return notice.test(text) ? '' : text
}

function preview(text) {
  if (text.length <= 120) return text
  const chars = [...text.slice(0, 241)] // Only need to distinguish 120 Unicode code points from 121.
  return chars.length <= 120 ? text : chars.slice(0, 119).join('').trimEnd() + '…'
}

function timeline(messages, limit, after, firstIds, rotated) {
  // A replacement keeps the first occurrence's cursor. Only the current row_id is addressable.
  const cursor = (id) => firstIds?.[id] ?? id
  const at = after ? messages.findIndex((m) => cursor(rowId(m)) === after && prompt(m)) : -1
  // A lost lineage cursor restarts the index. Single segments instead use a lower bound
  // on first-row ids. Never sort representatives, even when their ids run backward.
  const lowerBound = at < 0 && !rotated ? after : 0
  const entries = []
  let total = 0
  let has_more = false
  for (const [i, m] of messages.entries()) {
    const text = prompt(m)
    if (!text) continue
    total++
    if (i <= at || cursor(rowId(m)) <= lowerBound) continue
    if (entries.length === limit) has_more = true
    else entries.push({ row_id: rowId(m), preview: preview(text), timestamp: m.timestamp })
  }
  return {
    entries,
    pagination: {
      limit, after_row_id: after, returned: entries.length, total, has_more,
      next_cursor: has_more ? cursor(entries.at(-1).row_id) : null,
    },
  }
}

// Slice generic tool results, keeping the benchmark's JSON envelopes parseable and cards whole.
const terminal = [['output', 'stdout', 'stderr'], ['exit_code', 'success', 'ok', 'status', 'duration_s', 'duration_seconds']]
const search = [['matches_text', 'snapshot'], ['total_count', 'count', 'truncated', 'url', 'title']]
const envelopes = new Map([
  ['terminal', terminal], ['execute_code', terminal], ['search_files', search], ['browser_snapshot', search],
  ['read_file', [['content'], ['total_lines', 'file_size', 'path', 'truncated', 'next_offset', 'is_binary']]],
])
const plainTools = new Set(['list_files', 'web_extract', 'browser_exec', 'skill_view', 'session_search'])
const prefix = (s, n) => [...s].slice(0, n).join('')

function toolPreview(m, limit) {
  if (m.role !== 'tool' || typeof m.content !== 'string' || m.content.length <= limit || m.content.includes('MEDIA:')) return m
  const envelope = envelopes.get(m.tool_name)
  if (!envelope && !plainTools.has(m.tool_name)) return m
  const chars = [...m.content]
  if (chars.length <= limit) return m
  let content = chars.slice(0, limit).join('')
  if (envelope && m.content.trimStart().startsWith('{')) {
    const [body, scalars] = envelope
    let data
    try { data = JSON.parse(m.content) } catch { /* plain text starting with a brace */ }
    if (data && body.some((key) => typeof data[key] === 'string')) {
      const out = {}
      const split = typeof data.stdout === 'string' && typeof data.stderr === 'string'
      for (const key of [...body, 'error', ...scalars]) {
        const cap = split && (key === 'stdout' || key === 'stderr') ? Math.max(1, Math.floor(limit / 2)) : limit
        const value = data[key]
        if (typeof value === 'string') out[key] = prefix(value, scalars.includes(key) ? 256 : cap)
        else if (!body.includes(key) && ['number', 'boolean'].includes(typeof value)) out[key] = value
      }
      content = JSON.stringify(out)
    }
  }
  return { ...m, content, content_truncated: true, content_chars: chars.length, content_bytes: Buffer.byteLength(m.content) }
}

export const toolPreviewLimit = (query) => integer(query, 'tool_preview_chars', null, 1, 65536)

export function previewTools(page, limit) {
  return limit ? page.map((m) => toolPreview(m, limit)) : page
}

export function promptHistory(store, sid, route, query) {
  const index = route === 'timeline'
  const max = index ? 500 : 120
  const limit = integer(query, 'limit', max, 1, max)
  const id = index ? integer(query, 'after_row_id', 0, 0) : integer(query, 'row_id', undefined, 1)
  const toolLimit = index ? null : toolPreviewLimit(query)
  const profile = store.resolveProfile(query.get('profile')?.toLowerCase())
  const row = store.sessionsById.get(sid)
  if (!row || !store.hasProfile(profile) || store.resolveProfile(row.profile) !== profile) {
    throw Object.assign(new Error('Session not found'), { status: 404 })
  }
  const owner = { session_id: sid, profile }
  const messages = store.getMessages(sid)
  if (index) {
    return { ...owner, ...timeline(messages, limit, id, store.timelineFirstIds?.[sid], row._lineage_ids?.length > 1) }
  }
  const offset = messages.findIndex((m) => rowId(m) === id)
  if (offset < 0 || !prompt(messages[offset])) {
    throw Object.assign(new Error('Prompt not found'), { status: 404 })
  }
  const page = messages.slice(offset, offset + limit)
  return {
    ...owner,
    messages: previewTools(page, toolLimit),
    pagination: {
      row_id: id, limit, returned: page.length, order: 'oldest', offset, total: messages.length,
      has_older: offset > 0, has_newer: offset + page.length < messages.length,
    },
  }
}
