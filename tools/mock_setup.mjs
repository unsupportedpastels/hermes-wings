/**
 * A Hermes without a model provider, for `mock_gateway.mjs`.
 *
 * `POST /__wings__/setup` turns it on and sets what the gateway answers; `GET` returns the state and
 * the requests seen, so a test can count them. Off by default: the fixture gateway has a provider.
 * Synthetic data only. A saved key is recorded as its length, never as its text.
 */
const PROVIDERS = [
  { id: 'nous', name: 'Nous Portal', flow: 'device_code', cli_command: 'hermes auth add nous', docs_url: 'https://portal.example.test' },
  { id: 'openai-codex', name: 'OpenAI Codex', flow: 'device_code', cli_command: 'hermes auth add openai-codex', docs_url: 'https://codex.example.test' },
  { id: 'anthropic', name: 'Anthropic', flow: 'pkce', cli_command: 'hermes auth add anthropic', docs_url: 'https://anthropic.example.test' },
  { id: 'qwen-oauth', name: 'Qwen', flow: 'external', cli_command: 'qwen auth login', docs_url: 'https://qwen.example.test' }
]

const START = {
  configured: false,
  // `answer: false`: the readiness questions fail, as on a gateway that is still starting.
  answer: true,
  errorCode: null,
  route: null,
  run: { run: true, eligible: false, step: 'preferences', started: false },
  free: { enabled: false, has_guest: false, available: false, notice_pending: false, model: 'nous/welcome', label: '' },
  freeError: null,
  denied: false,
  signIn: 'approved',
  models: ['example/large', 'example/small']
}

const plain = v => v !== null && typeof v === 'object' && !Array.isArray(v)

export function createSetup(patch = {}) {
  const state = structuredClone(START)
  applySetup(state, patch)
  return { state, seen: [], sessions: new Map(), saved: [], nextSession: 0 }
}

function applySetup(state, patch) {
  for (const [key, value] of Object.entries(patch)) {
    if (!(key in state)) throw new Error(`Unknown setup field: ${key}`)
    state[key] = plain(value) && plain(state[key]) ? { ...state[key], ...value } : value
  }
}

export const patchSetup = (setup, patch) => applySetup(setup.state, patch)

const freeStatus = ({ free, freeError }) => ({ ...free, ...(freeError || {}) })

/** The answer to one setup RPC, or undefined when `method` is not about setup. Throws a refusal. */
export function setupRpc(setup, method, params) {
  const { state } = setup
  const known = ['setup.status', 'setup.runtime_check', 'free_tier.status', 'free_tier.provision', 'free_tier.ack_notice', 'onboarding.state', 'onboarding.set_run', 'reload.env']
  if (!known.includes(method)) return undefined
  setup.seen.push(`rpc ${method}`)
  if ((!state.answer || state.denied) && method.startsWith('setup.')) {
    return { refused: state.denied ? 'permission_denied' : 'The gateway is still starting' }
  }
  switch (method) {
    case 'setup.status':
      return { provider_configured: state.configured }
    case 'setup.runtime_check':
      return state.configured
        ? { ok: true, provider: state.route?.provider || 'example', model: state.route?.model || state.models[0], free_tier_route: state.route?.free === true }
        : { ok: false, error: 'No inference provider is configured.', ...(state.errorCode ? { error_code: state.errorCode } : {}) }
    case 'free_tier.status':
      return freeStatus(state)
    case 'free_tier.provision':
      state.freeError = null
      Object.assign(state.free, { has_guest: true, available: true, notice_pending: true })
      state.configured = true
      state.route = { provider: 'nous', model: state.free.model, free: true }
      return { ok: true }
    case 'free_tier.ack_notice':
      state.free.notice_pending = false
      return { acked: true }
    case 'onboarding.state':
      return state.run
    case 'onboarding.set_run':
      state.run = { ...state.run, run: params.run === true, started: params.run === true, ...(params.step ? { step: params.step } : {}) }
      return state.run
    default:
      return { ok: true }
  }
}

const catalog = state => ({
  provider: state.route?.provider || '',
  model: state.route?.model || '',
  providers: PROVIDERS.slice(0, 3).map(({ id, name }) => ({ slug: id, name, auth_type: 'oauth', authenticated: state.configured, models: state.models, is_current: state.route?.provider === id }))
    .concat([{ slug: 'openrouter', name: 'OpenRouter', auth_type: 'api_key', key_env: 'OPENROUTER_API_KEY', authenticated: state.configured, models: state.models, is_current: state.route?.provider === 'openrouter' }])
})

const OAUTH = /^\/api\/providers\/oauth(?:\/([^/]+)\/(start|submit|poll\/[^/]+))?$/
const SESSION = /^\/api\/providers\/oauth\/sessions\/([^/]+)$/
const PATHS = ['/api/env', '/api/model/options', '/api/model/set', '/api/model/recommended-default', '/api/providers/validate']

/** Whether `setupHttp` answers this path. */
export const isSetupPath = pathname => OAUTH.test(pathname) || SESSION.test(pathname) || PATHS.includes(pathname)

/** `[status, body]` for one setup request on a path `isSetupPath` knows. */
export function setupHttp(setup, method, pathname, body) {
  const { state } = setup
  const oauth = OAUTH.exec(pathname)
  const session = SESSION.exec(pathname)
  setup.seen.push(`${method} ${pathname}`)
  if (state.denied && method !== 'GET') return [403, { detail: 'You cannot change this Hermes.' }]
  if (session) {
    setup.sessions.delete(session[1])
    return [200, { ok: true }]
  }
  if (oauth && !oauth[1]) {
    return [200, { providers: PROVIDERS.map(p => ({ ...p, status: { logged_in: state.route?.provider === p.id } })) }]
  }
  if (oauth) {
    const [, provider, step] = oauth
    const row = PROVIDERS.find(p => p.id === provider)
    if (!row) return [404, { detail: 'Unknown provider' }]
    if (step === 'start') {
      const id = `setup-${(setup.nextSession += 1)}`
      setup.sessions.set(id, provider)
      const page = `https://signin.example.test/${provider}`
      return [200, row.flow === 'pkce'
        ? { flow: 'pkce', session_id: id, auth_url: page, expires_in: 600 }
        : { flow: 'device_code', session_id: id, user_code: 'WING-2468', verification_url: page, expires_in: 600, poll_interval: 1 }]
    }
    const signed = state.signIn === 'approved'
    if (signed) {
      state.configured = true
      // Signing in only fills in a missing default; one that is set stays.
      state.route ??= { provider, model: state.models[0] }
    }
    const result = signed
      ? { ok: true, status: 'approved', account_email: 'tester@example.test' }
      : { ok: false, status: state.signIn, error_message: 'The sign-in page said no.', message: 'The sign-in page said no.' }
    return [200, { session_id: 'setup', ...result }]
  }
  if (pathname === '/api/env' && method === 'PUT') {
    setup.saved.push({ key: String(body?.key || ''), length: String(body?.value || '').length })
    state.configured = true
    state.route = { provider: String(body?.key || '').replace(/_API_KEY$/, '').toLowerCase(), model: state.models[0] }
    return [200, { ok: true }]
  }
  if (pathname === '/api/env') return [200, {}]
  if (pathname === '/api/model/options') return [200, catalog(state)]
  if (pathname === '/api/model/recommended-default') return [200, { model: state.models[0], free_tier: false }]
  if (pathname === '/api/providers/validate') return [200, { ok: true, reachable: true, message: '', models: state.models }]
  state.route = { provider: String(body?.provider || ''), model: String(body?.model || '') }
  return [200, { ok: true, provider: state.route.provider, model: state.route.model, gateway_tools: [] }]
}
