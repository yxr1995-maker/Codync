import assert from 'node:assert/strict'
import { test } from 'node:test'
import { connectorCardAction, requestTargetConnectorId, shouldShowReconnect } from './connection-request.ts'
import type { InstalledConnector } from './market-models.ts'

const makeConnector = (extra: Partial<InstalledConnector> = {}): InstalledConnector => ({
  id: 'linear',
  name: 'Linear',
  description: '',
  kind: 'remote',
  keys: [],
  auth: 'signedIn',
  needsReconnect: false,
  ...extra,
})

test('connectorCardAction triggers OAuth sign-in when signed-in connector needsReconnect', () => {
  const action = connectorCardAction('linear', makeConnector({ auth: 'signedIn', needsReconnect: true }))
  assert.deepEqual(action, { kind: 'signIn', connectorId: 'linear' })
})

test('connectorCardAction triggers OAuth sign-in when connector is signedOut', () => {
  const withFlag = connectorCardAction('linear', makeConnector({ auth: 'signedOut', needsReconnect: true }))
  const withoutFlag = connectorCardAction('linear', makeConnector({ auth: 'signedOut', needsReconnect: undefined }))
  assert.deepEqual(withFlag, { kind: 'signIn', connectorId: 'linear' })
  assert.deepEqual(withoutFlag, { kind: 'signIn', connectorId: 'linear' })
})

test('connectorCardAction opens credential editor for refused header-key remote connector', () => {
  const connector = makeConnector({
    id: 'posthog',
    name: 'PostHog',
    auth: 'none',
    keys: ['Authorization'],
    needsReconnect: true,
  })
  assert.deepEqual(connectorCardAction('posthog', connector), { kind: 'replaceKey', connector })
})

test('connectorCardAction opens credential editor for refused env-key local connector', () => {
  const connector = makeConnector({
    id: 'github-local',
    name: 'GitHub',
    kind: 'local',
    auth: 'none',
    keys: ['GITHUB_TOKEN'],
    needsReconnect: true,
  })
  assert.deepEqual(connectorCardAction('github-local', connector), { kind: 'replaceKey', connector })
})

test('connectorCardAction opens Composio connect sheet for inactive Composio connector', () => {
  const connector = makeConnector({
    id: 'composio-gmail',
    name: 'Gmail',
    description: 'Gmail through Composio',
    kind: 'composio',
    auth: 'signedOut',
    needsReconnect: true,
    logo: 'https://example.com/gmail.png',
  })
  assert.deepEqual(connectorCardAction('composio-gmail', connector), {
    kind: 'composio',
    app: {
      slug: 'gmail',
      name: 'Gmail',
      description: 'Gmail through Composio',
      logo: 'https://example.com/gmail.png',
    },
  })
})

test('connectorCardAction finishes directly when healthy, no-auth, or missing', () => {
  assert.deepEqual(connectorCardAction('linear', makeConnector({ needsReconnect: false })), {
    kind: 'finish',
    connectorId: 'linear',
  })
  assert.deepEqual(
    connectorCardAction('posthog', makeConnector({ id: 'posthog', auth: 'none', keys: ['X-Key'], needsReconnect: false })),
    { kind: 'finish', connectorId: 'posthog' },
  )
  assert.deepEqual(
    connectorCardAction('plain', makeConnector({ id: 'plain', auth: 'none', keys: [], needsReconnect: true })),
    { kind: 'finish', connectorId: 'plain' },
  )
  assert.deepEqual(connectorCardAction('missing', undefined), { kind: 'finish', connectorId: 'missing' })
})

test('shouldShowReconnect includes inactive Composio app cards as well as installed connector cards', () => {
  const brokenComposio = makeConnector({
    id: 'composio-gmail',
    name: 'Gmail',
    kind: 'composio',
    auth: 'signedOut',
    needsReconnect: true,
  })
  const healthyComposio = makeConnector({
    id: 'composio-slack',
    name: 'Slack',
    kind: 'composio',
    auth: 'signedIn',
    needsReconnect: false,
  })
  const brokenRemote = makeConnector({
    id: 'linear',
    name: 'Linear',
    kind: 'remote',
    auth: 'signedIn',
    needsReconnect: true,
  })
  const installed = [brokenComposio, healthyComposio, brokenRemote]

  assert.equal(requestTargetConnectorId({ kind: 'app', toolkit: 'gmail', connectorId: 'composio-gmail' }), 'composio-gmail')
  assert.equal(requestTargetConnectorId({ kind: 'app', toolkit: 'gmail', connectorId: null }), 'composio-gmail')
  assert.equal(shouldShowReconnect({ kind: 'app', toolkit: 'gmail', connectorId: 'composio-gmail' }, installed), true)
  assert.equal(shouldShowReconnect({ kind: 'app', toolkit: 'gmail', connectorId: null }, installed), true)
  assert.equal(shouldShowReconnect({ kind: 'app', toolkit: 'slack', connectorId: 'composio-slack' }, installed), false)
  assert.equal(shouldShowReconnect({ kind: 'app', toolkit: 'notion', connectorId: 'composio-notion' }, installed), false)

  assert.equal(shouldShowReconnect({ kind: 'connection', connectorId: 'linear' }, installed), true)
  assert.equal(shouldShowReconnect({ kind: 'connection', connectorId: 'other' }, installed), false)

  for (const nonTarget of [
    { kind: 'secret', connectorId: 'linear' },
    { kind: 'login', connectorId: 'linear' },
    { kind: 'agent', connectorId: 'linear' },
    { kind: 'connection', connectorId: 'linear', custom: { url: 'https://example.com/mcp' } },
  ]) {
    assert.equal(requestTargetConnectorId(nonTarget), null)
    assert.equal(shouldShowReconnect(nonTarget, installed), false)
  }
})
