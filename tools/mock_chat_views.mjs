/** In-memory projections for the synthetic chat fixture. */
const text = (v) => typeof v === 'string' && v.length > 0
const index = (v) => Number.isInteger(v) && v >= 0
const failed = new Set(['failed', 'error', 'timeout', 'interrupted', 'stalled', 'unknown', 'cancelled'])
const call = (id) => id.replace(/-\d+$/, '')

function snapshot(k, refuse) {
  if (!text(k?.subagent_id) || !['running', 'queued'].includes(k.status)) throw refuse('unsupported_projection')
  return {
    subagent_id: k.subagent_id, parent_id: k.parent_id ?? null, depth: k.depth ?? null,
    goal: k.goal ?? null, delegation_id: k.delegation_id ?? null, task_index: k.task_index ?? null,
    model: k.model ?? null, started_at: k.status === 'queued' || !Number.isFinite(k.started_at) ? null : k.started_at,
    status: k.status, tool_count: k.tool_count ?? null, last_tool: k.last_tool ?? null,
    accepting_steer: k.accepting_steer ?? null, child_session_id: k.child_session_id || null,
  }
}

// One unit may be a whole batch. Do not cut it at a task boundary, or return
// fragments of a split call whose missing units are no longer running.
function finished(rows, live, refuse) {
  const recent = rows.sort((a, b) => b.completed_at - a.completed_at).slice(0, 512)
  const seen = new Map()
  function cover(id, i) {
    const key = call(id)
    if (!seen.has(key)) seen.set(key, new Set())
    seen.get(key).add(i)
  }
  for (const k of live) if (k.delegation_id && index(k.task_index)) cover(k.delegation_id, k.task_index)
  for (const unit of recent) {
    if (!text(unit.delegation_id) || !Array.isArray(unit.tasks)) throw refuse('unsupported_projection')
    for (const k of unit.tasks) {
      if (!index(k?.task_index) || !(k.status === 'completed' || failed.has(k.status))) throw refuse('unsupported_projection')
      cover(unit.delegation_id, k.task_index)
    }
  }
  const cut = new Set()
  for (const unit of recent) {
    const key = call(unit.delegation_id)
    if (unit.call_task_indexes?.some((i) => !seen.get(key)?.has(i))) cut.add(key)
  }
  const whole = recent.filter((unit) => !cut.has(call(unit.delegation_id)))
  const outcomes = whole.toReversed().flatMap(({ delegation_id, tasks }) =>
    tasks.map(({ task_index, status }) => ({ delegation_id, task_index, status })))
  const delegations = whole.slice(0, 20).flatMap(({ delegation_id, tasks, dispatched_at, completed_at, inline }) =>
    inline ? [] : tasks.filter((k) => failed.has(k.status)).map(({ task_index, status, goal, error }) => ({
      delegation_id, task_index, status, goal: goal ?? '', error: error || null,
      dispatched_at: dispatched_at ?? null, completed_at: completed_at ?? null,
    }))).slice(0, 20)
  return { delegations, outcomes }
}

export function createChatViews(store, data, refuse) {
  const ambiguous = new Set(store.sessions.filter((s) => store.sessionsById.get(s.id) !== s).map((s) => s.id))
  const opened = new WeakSet() // Viewer departure does not retire the chat.
  const isOpen = (row) => opened.has(row)
  const config = new Map(Object.entries(data.chat_reads ?? {}))
  const failures = new Map([...config].map(([name, c]) => [name, new Set(c.fail_once)]))
  const units = [...(data.finished_delegations ?? [])]

  // The load fixture uses one batch per turn and reuses its ids on the next
  // invocation. Keep only its current incarnation, never another chat's batch.
  function event(row, turn, type, k) {
    if (type === 'subagent.start') {
      if (!turn.children) {
        turn.children = new Map()
        turn.results = []
        const old = units.findIndex((u) => u.profile === row.profile && u.session_id === row.id && u.delegation_id === k.delegation_id)
        if (old >= 0) units.splice(old, 1)
      }
      turn.children.set(k.subagent_id, snapshot(k, refuse))
    } else if (type === 'subagent.tool') {
      const child = turn.children.get(k.subagent_id)
      child.tool_count = k.tool_count
      child.last_tool = k.tool_name
    } else if (type === 'subagent.complete') {
      turn.children.delete(k.subagent_id)
      turn.results.push(k)
    }
  }

  function settle(row, turn) {
    if (!turn.results?.length) return
    const first = turn.results[0]
    units.unshift({ profile: row.profile, session_id: row.id, delegation_id: first.delegation_id,
      dispatched_at: row.last_active, completed_at: row.last_active + first.duration_seconds, tasks: turn.results })
  }

  function roster(profile) {
    const rows = new Map()
    for (const r of store.liveWorkRoster) {
      if (r.profile !== profile) continue
      const tasks = (r.tasks ?? []).filter((k) => !k.depth).map((k) => snapshot(k, refuse))
      // A seed can supply the sidebar count without individual task labels.
      const subagents = index(r.subagents) ? r.subagents : tasks.length
      rows.set(r.session_id, { session_id: r.session_id, background: r.background ?? 0, subagents, tasks })
    }
    for (const [session_id, turn] of store.activeTurns) {
      if (!turn.children || store.sessionsById.get(session_id)?.profile !== profile) continue
      const row = rows.get(session_id) ?? { session_id, background: 0, subagents: 0, tasks: [] }
      row.subagents += turn.children.size
      row.tasks.push(...turn.children.values())
      rows.set(session_id, row)
    }
    return { sessions: [...rows.values()].map(({ tasks, ...counts }) => ({
      ...counts,
      tasks: tasks.map(({ subagent_id, goal, status, started_at }) => ({ subagent_id, goal: goal ?? '', status, started_at }))
        .sort((a, b) => (a.started_at ?? Infinity) - (b.started_at ?? Infinity) || a.subagent_id.localeCompare(b.subagent_id)),
    })) }
  }

  function check(method, p, boundProfile) {
    if (p.profile != null && typeof p.profile !== 'string') throw refuse('invalid_params')
    const profile = p.profile?.trim() ? store.resolveProfile(p.profile) : boundProfile
    if (!store.hasProfile(boundProfile) || !store.hasProfile(profile)) throw refuse('profile_mismatch')
    if (config.get(profile)?.unsupported?.includes(method)) throw { code: -32601, message: `Method not found: ${method}` }
    return profile
  }

  function list(p, boundProfile) {
    const profile = check('subagent.list', p, boundProfile)
    if (!text(p.session_id) || Object.keys(p).some((k) => k !== 'session_id' && k !== 'profile')) throw refuse('invalid_params')
    const row = store.findSession(p.session_id)
    if (!row) throw refuse('not_found')
    if (row.profile !== profile || ambiguous.has(row.id)) throw refuse('profile_mismatch')
    const live = store.liveSessions.find((s) => s.profile === profile && (s.id === row.id || s.stored_session_id === row.id))
    if (!isOpen(row) && !live) throw refuse('not_found')
    if (live?.stored_session_id && live.stored_session_id !== row.id) throw refuse('stale_generation')
    if (failures.get(profile)?.delete('subagent.list')) throw { ...refuse('storage_unavailable'), code: 5001 }
    // A compressed chat keeps the tasks dispatched on its ancestors, not a
    // sibling branch or another profile's row with the same stored id.
    const ids = new Set([row.id])
    let tip = row
    while (tip.continuation_kind === 'compression' && ids.size < 200) {
      tip = store.sessionsById.get(tip.parent_session_id)
      if (!tip || tip.profile !== profile || ambiguous.has(tip.id) || ids.has(tip.id)) break
      ids.add(tip.id)
    }
    const owned = (r) => r.profile === profile && ids.has(r.session_id)
    const subagents = store.liveWorkRoster.filter(owned).flatMap((r) => {
      if (!Array.isArray(r.tasks) || r.subagents > r.tasks.length) throw refuse('unsupported_projection')
      return r.tasks.map((k) => snapshot(k, refuse))
    })
    for (const id of ids) subagents.push(...(store.activeTurns.get(id)?.children?.values() ?? []))
    return { subagents, ...finished(units.filter(owned), subagents, refuse) }
  }
  // A task's `branch` is the checkout it works in; the chat itself works in the first row.
  function worktrees(p, boundProfile) {
    const profile = check('session.worktrees', p, boundProfile)
    if (!text(p.session_id) || Object.keys(p).some((k) => k !== 'session_id' && k !== 'profile')) throw refuse('invalid_params')
    const row = store.findSession(p.session_id)
    if (!row) throw refuse('not_found')
    if (row.profile !== profile || ambiguous.has(row.id)) throw refuse('profile_mismatch')
    const repo = '/srv/workspaces/project'
    const tasks = store.liveWorkRoster.filter((r) => r.profile === profile && r.session_id === row.id).flatMap((r) => r.tasks ?? [])
    return { worktrees: [{ path: repo, repo, branch: 'main', subagent_id: null, goal: null }, ...tasks.filter((k) => k.branch)
      .map((k) => ({ path: `${repo}/${k.branch}`, repo, branch: k.branch, subagent_id: k.subagent_id, goal: k.goal ?? null }))] }
  }

  // Store one current view per socket for each synthetic chat. A send is a
  // property of the turn, not of the socket that happened to start the turn.
  function attach(row, profile, conn, sessionId) {
    if (row.profile !== profile || !store.hasProfile(profile)) throw refuse('profile_mismatch')
    opened.add(row)
    if (!store.subscriptions.has(row.id)) store.subscriptions.set(row.id, new Map())
    const views = store.subscriptions.get(row.id)
    const previous = views.get(conn)
    if (previous?.session_id === sessionId && previous.profile === profile) return previous.subscription_id
    const subscription_id = `sub:${row.id}:${++store.nextSubSeq}`
    views.set(conn, { session_id: sessionId, subscription_id, profile })
    return subscription_id
  }

  function submit(row, profile, conn, sessionId) {
    if (row.profile !== profile || ambiguous.has(row.id)) throw refuse('profile_mismatch')
    // Legacy fixture callers submit a stored id without first resuming. Only
    // that initial direct send may attach; a later send never undoes a detach.
    if (sessionId === row.id && !isOpen(row)) attach(row, profile, conn, sessionId)
    return store.subscriptions.get(row.id)?.get(conn)
  }

  function leave(id, conn) {
    const views = store.subscriptions.get(id)
    views.delete(conn)
    if (!views.size) store.subscriptions.delete(id)
  }

  function detach(p, boundProfile, conn) {
    // Only a nonempty routing selector is stripped from the strict detach body.
    if (Object.hasOwn(p, 'profile') && !text(p.profile)) throw refuse('invalid_params')
    const profile = check('session.detach', p, boundProfile)
    const { session_id, subscription_id } = p
    if (!text(session_id) || !text(subscription_id) || p.end_reason != null || p.reset_to_session_id != null ||
        Object.keys(p).some((k) => !['profile', 'session_id', 'subscription_id', 'end_reason', 'reset_to_session_id'].includes(k))) {
      throw refuse('invalid_params')
    }
    const id = session_id.replace(/^rt:/, '')
    const view = store.subscriptions.get(id)?.get(conn)
    const detached = view?.profile === profile && view.session_id === session_id && view.subscription_id === subscription_id
    if (detached) leave(id, conn)
    return { session_id, subscription_id, detached }
  }

  function close(conn) {
    for (const [id, views] of store.subscriptions) if (views.has(conn)) leave(id, conn)
  }

  function publish(id, params, { submitter, sessionId } = {}) {
    const profile = store.sessionsById.get(id)?.profile
    for (const [conn, view] of store.subscriptions.get(id) ?? []) {
      if (!conn || conn.closed || view.profile !== profile) continue
      // Only the original handle follows the submitted alias. Peers and
      // replacements keep the runtime id they received on resume.
      const session_id = view === submitter ? sessionId : view.session_id
      const { subscription_id } = view
      conn.sendJson({ jsonrpc: '2.0', method: 'event', params: { ...params, session_id, subscription_id } })
    }
  }

  return { event, settle, roster, list, worktrees, isOpen, attach, submit, detach, close, publish }
}
