import assert from 'node:assert/strict'
import test from 'node:test'
import {
  getPluginUiState,
  MAX_ACTIVE_FRAMES,
  MAX_UI_STATE_BYTES,
  pluginFrameKey,
  pluginFramePool,
  resetPluginFramePoolForTests,
  setPluginUiState,
} from './plugin-frame-pool.ts'

test('pluginFramePool enforces MAX_ACTIVE_FRAMES=4 with LRU eviction', () => {
  resetPluginFramePoolForTests()
  const evicted: string[] = []
  const keys = Array.from({ length: 5 }, (_, i) => pluginFrameKey('c1', `b${i}`, 'plug', 'slot'))
  for (const key of keys.slice(0, 4)) {
    pluginFramePool.onEvict(key, (k) => evicted.push(k))
    pluginFramePool.acquire(key)
  }
  assert.equal(pluginFramePool.size(), MAX_ACTIVE_FRAMES)
  pluginFramePool.touch(keys[0]!)
  pluginFramePool.onEvict(keys[4]!, () => undefined)
  const victims = pluginFramePool.acquire(keys[4]!)
  assert.ok(victims.includes(keys[1]!))
  assert.equal(pluginFramePool.size(), MAX_ACTIVE_FRAMES)
  assert.ok(!pluginFramePool.list().includes(keys[1]!))
  assert.ok(pluginFramePool.list().includes(keys[0]!))
  assert.ok(evicted.includes(keys[1]!))
})

test('ui getState/setState enforces 64 KiB limit and round-trips', () => {
  resetPluginFramePoolForTests()
  const key = pluginFrameKey('c1', 'b1', 'plug')
  setPluginUiState(key, { scroll: 12, filter: 'csv' })
  assert.deepEqual(getPluginUiState(key), { scroll: 12, filter: 'csv' })
  assert.throws(() => setPluginUiState(key, { blob: 'x'.repeat(MAX_UI_STATE_BYTES) }))
})
