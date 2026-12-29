// Chromium supplies the page, not Wings. Model the native side with a separate, owner-bound
// loopback socket. The whole-app test checks that the real host uses its chat socket instead.
export async function confirmInbox(gateway, state, send, calls, profile, sessionId, ok) {
  const click = state.events.findLast(e => e.type === 'guest.navigateToChatSession')?.payload
  if (!click?.inboxRead || click.profile !== profile || click.sessionId !== sessionId || click.connectionId !== 'local') {
    throw new Error('No matching native Inbox request')
  }
  const detail = { ...click, ok, read: false }
  if (ok) {
    const ticket = await fetch(`${gateway.url}/api/auth/ws-ticket?profile=${encodeURIComponent(profile)}`, {
      method: 'POST', headers: { 'x-hermes-session-token': gateway.token }
    }).then(r => r.json())
    const url = new URL('/api/ws', gateway.url)
    url.protocol = 'ws:'
    const ws = new WebSocket(url, ['hermes-gateway-v1', `hermes-gateway-ticket.${ticket.ticket}`])
    try {
      const reply = await new Promise((resolve, reject) => {
        ws.onerror = ws.onclose = () => reject(new Error('Native test socket failed'))
        ws.onopen = () => {
          const method = 'inbox.read', params = { profile, session_id: sessionId, read: true }
          ws.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }))
          calls.push({ native: true, method, named: profile, ...params })
        }
        ws.onmessage = event => {
          const msg = JSON.parse(event.data)
          if (msg.id === 1) resolve(msg.result)
        }
      })
      detail.read = reply?.session_id === sessionId && reply.unread === false
    } finally { ws.close() }
  }
  await send({ type: 'host.nativeEvent', payload: { name: 'wings.chatOpened', detail } })
}
