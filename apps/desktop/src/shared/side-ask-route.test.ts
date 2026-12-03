import assert from 'node:assert/strict'
import { test } from 'node:test'
import { shouldRetryLocally, sideAskFallbackBody } from './side-ask-route.ts'

test('a remote bot or group falls back to this computer on an unsupported-host reply', () => {
  assert.equal(shouldRetryLocally({ status: 404 }, { botId: 'chief@oracle', remote: true, group: false }), true)
  assert.equal(shouldRetryLocally(new Error('unsupported-host'), { botId: 'g', remote: false, group: true }), true)
  assert.equal(shouldRetryLocally(new Error('connection reset'), { botId: 'chief@oracle', remote: true, group: false }), false)
  assert.equal(shouldRetryLocally({ status: 404 }, { botId: 'local', remote: false, group: false }), false)
})

test('the local retry carries the snapshot and history without mutating them', () => {
  const context = [{ who: 'User', text: 'hello' }]
  const history = [{ question: 'q', answer: 'a' }]
  const body = sideAskFallbackBody('chief@oracle', 'why?', context, history)
  assert.deepEqual(body, { botId: 'chief@oracle', question: 'why?', context, history })
  body.context.push({ who: 'Bot', text: 'changed' })
  assert.equal(context.length, 1)
})
