import assert from 'node:assert/strict'
import { test } from 'node:test'
import { shouldRetryLocally, sideAskFallbackBody } from './side-ask-route.ts'

test('a remote bot or group falls back to this computer on an unsupported-host reply', () => {
  assert.equal(shouldRetryLocally({ status: 404 }, { botId: 'chief@oracle', remote: true, group: false }), true)
  assert.equal(shouldRetryLocally(new Error('unsupported-host'), { botId: 'g', remote: false, group: true }), true)
  assert.equal(shouldRetryLocally(new Error('connection reset'), { botId: 'chief@oracle', remote: true, group: false }), false)
  assert.equal(shouldRetryLocally({ status: 404 }, { botId: 'local', remote: false, group: false }), false)
})

test('the local retry carries the snapshot, history and optional quote without mutating them', () => {
  const context = [{ who: 'User', text: 'hello' }]
  const history = [{ question: 'q', answer: 'a' }]
  const quote = { id: 'e1', author: 'Tester', text: 'error text' }
  const body = sideAskFallbackBody('chief@oracle', 'why?', context, history, quote)
  assert.deepEqual(body, { botId: 'chief@oracle', question: 'why?', context, history, quote })
  body.context.push({ who: 'Bot', text: 'changed' })
  assert.equal(context.length, 1)

  assert.equal(
    shouldRetryLocally(new Error('Hermes has no mode that holds it read only'), { botId: 'chief@oracle', remote: true, group: false }),
    true,
  )
})

test('an SSH-managed computer bot retries on this computer even though it is in that store', () => {
  assert.equal(
    shouldRetryLocally({ status: 404 }, { botId: 'oracle-bot', remote: false, group: false, foreignHost: true }),
    true,
  )
  assert.equal(
    shouldRetryLocally(new Error('unknown method'), { botId: 'oracle-bot', remote: false, group: false, foreignHost: true }),
    true,
  )
  assert.equal(
    shouldRetryLocally({ status: 404 }, { botId: 'local-bot', remote: false, group: false, foreignHost: false }),
    false,
    'a bot on this computer does not retry itself',
  )
})
