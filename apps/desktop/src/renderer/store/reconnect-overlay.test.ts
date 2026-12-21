import assert from 'node:assert/strict'
import { test } from 'node:test'
import { reconnectOverlay, type ReconnectTimeline } from './reconnect-overlay.ts'

test('a reconnect overlay waits 1500 ms for the first failure and clears immediately on recovery', () => {
  let timeline: ReconnectTimeline = reconnectOverlay(null, { kind: 'offline', message: 'lost' }, { shown: false, dropAt: null }, 0)
  assert.deepEqual(timeline, { shown: false, dropAt: 0 }, 'the first failure starts the overlay timer')
  assert.equal(reconnectOverlay({ kind: 'offline', message: 'lost' }, { kind: 'offline', message: 'lost' }, timeline, 1499).shown, false)
  assert.equal(reconnectOverlay({ kind: 'offline', message: 'lost' }, { kind: 'offline', message: 'lost' }, timeline, 1500).shown, true)

  timeline = reconnectOverlay({ kind: 'online' }, { kind: 'offline', message: 'lost' }, { shown: false, dropAt: null }, 1000)
  assert.deepEqual(timeline, { shown: false, dropAt: 1000 })
  assert.equal(reconnectOverlay({ kind: 'offline', message: 'lost' }, { kind: 'offline', message: 'lost' }, timeline, 1000 + 1499).shown, false)
  assert.equal(reconnectOverlay({ kind: 'offline', message: 'lost' }, { kind: 'offline', message: 'lost' }, timeline, 1000 + 1500).shown, true)
  assert.deepEqual(reconnectOverlay({ kind: 'offline', message: 'lost' }, { kind: 'online' }, timeline, 1000 + 1501), { shown: false, dropAt: null })
})

test('a pending overlay is canceled when the link recovers before the deadline', () => {
  let timeline: ReconnectTimeline = { shown: false, dropAt: 100 }
  timeline = reconnectOverlay({ kind: 'online' }, { kind: 'online' }, timeline)
  assert.deepEqual(timeline, { shown: false, dropAt: null })
})

test('displayed connection grace does not delay or cancel the raw overlay', () => {
  const timeline: ReconnectTimeline = { shown: false, dropAt: null }
  assert.equal(reconnectOverlay(null, { kind: 'computerOffline', lastSeen: null }, timeline, 0).dropAt, 0)
  assert.equal(reconnectOverlay(null, { kind: 'connecting' }, { shown: false, dropAt: 0 }, 10).dropAt, null)
})
