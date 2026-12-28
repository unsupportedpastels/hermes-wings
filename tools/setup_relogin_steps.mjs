// Signing in to a provider again must not change the default model.
//
//   node tools/test_embed_bridge.mjs --webapp <dist-webapp> \
//     --routes '/settings?tab=providers&pview=accounts' --steps tools/setup_relogin_steps.mjs
import assert from 'node:assert/strict'

export default async function relogin({ page, gateway }) {
  const setup = async patch => {
    const res = await fetch(`http://127.0.0.1:${gateway.port}/__wings__/setup`, {
      method: patch ? 'POST' : 'GET',
      headers: { 'x-hermes-session-token': gateway.token, 'content-type': 'application/json' },
      body: patch && JSON.stringify(patch)
    })
    assert.ok(res.ok, `setup fixture: HTTP ${res.status}`)
    return res.json()
  }
  // A default from another provider, and not the one the sign-in would recommend.
  const route = { provider: 'anthropic', model: 'example/small' }
  await setup({ configured: true, route })
  await page.reload({ waitUntil: 'domcontentloaded' })

  const start = page.getByRole('button').filter({ hasText: 'Nous Portal' }).first()
  await start.click()
  const done = page.locator('[role=dialog] button').filter({ hasText: /^(Done|\[? ?Begin)/i }).first()
  await done.waitFor()
  assert.match(await page.locator('.onboarding-v2').innerText(), /example\/small/, 'the card names the default in use')
  await done.click()
  await page.locator('.onboarding-v2').waitFor({ state: 'detached' })

  const { state, seen } = await setup()
  assert.ok(seen.some(call => call.startsWith('POST /api/providers/oauth/nous/start')), 'signed in again')
  assert.deepEqual(seen.filter(call => call.includes('/api/model/set')), [], 'no model was written')
  assert.deepEqual({ provider: state.route.provider, model: state.route.model }, route)
}
