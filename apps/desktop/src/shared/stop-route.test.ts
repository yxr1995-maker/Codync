import assert from 'node:assert/strict'
import { test } from 'node:test'
import { stopTarget } from './stop-route.ts'

test('Stop routes by the surface the user is reading', () => {
  assert.deepEqual(stopTarget({ kind: 'readOnly' }), { kind: 'none' })
  assert.deepEqual(stopTarget({ kind: 'group', botId: 'g' }), { kind: 'bot', botId: 'g' })
  assert.deepEqual(stopTarget({ kind: 'chat', botId: 'b' }), { kind: 'bot', botId: 'b' })
  assert.deepEqual(stopTarget({ kind: 'agent', botId: 'b' }), { kind: 'bot', botId: 'b' })
  assert.deepEqual(stopTarget({ kind: 'work', botId: 'b', taskId: 't' }), { kind: 'work', botId: 'b', taskId: 't' })
})

test('a subagent continuation stops its agent, or its task when the thread is named', () => {
  assert.deepEqual(stopTarget({ kind: 'subagent', botId: 'b' }), { kind: 'bot', botId: 'b' })
  assert.deepEqual(stopTarget({ kind: 'subagent', botId: 'b', taskId: 't' }), { kind: 'work', botId: 'b', taskId: 't' })
})
