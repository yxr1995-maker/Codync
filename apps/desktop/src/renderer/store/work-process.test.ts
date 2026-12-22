import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Bot } from '../../shared/models.ts'
import { normalizeBot } from '../../shared/models.ts'
import { WorkProcessStore, type FrameScheduler } from './work-process.ts'

function fakeFrames() {
  let pending: (() => void) | null = null
  let scheduled = 0
  const schedule: FrameScheduler = (callback) => {
    scheduled++
    pending = callback
    return () => { if (pending === callback) pending = null }
  }
  return { schedule, frame: () => { const callback = pending!; pending = null; callback() }, count: () => scheduled }
}

const bot = (id: string, activity: string): Bot => normalizeBot({ id, name: id, status: 'working', activity, startedAt: 1, rev: 1 })

test('many process updates in one frame notify once and keep the latest snapshot', () => {
  const frames = fakeFrames()
  const store = new WorkProcessStore(frames.schedule)
  let notifications = 0
  store.subscribe(() => notifications++)
  const empty = store.getSnapshot()
  assert.equal(store.getSnapshot(), empty, 'getSnapshot is stable between frames')
  for (let n = 0; n < 20; n++) store.put(bot('b', `step ${n}`))
  assert.equal(notifications, 0)
  assert.equal(frames.count(), 1, 'one frame is scheduled')
  assert.equal(store.getSnapshot(), empty, 'no partial snapshot is rendered')
  frames.frame()
  assert.equal(notifications, 1)
  assert.equal(store.getSnapshot().get('b')?.activity, 'step 19')
  assert.equal(store.getSnapshot(), store.getSnapshot(), 'snapshot identity is stable')
})

test('updates arriving during a frame go to the next frame', () => {
  const frames = fakeFrames()
  const store = new WorkProcessStore(frames.schedule)
  let notifications = 0
  store.subscribe(() => {
    notifications++
    if (notifications === 1) store.put(bot('b', 'later'))
  })
  store.put(bot('b', 'first'))
  frames.frame()
  assert.equal(notifications, 1)
  assert.equal(store.getSnapshot().get('b')?.activity, 'first')
  frames.frame()
  assert.equal(notifications, 2)
  assert.equal(store.getSnapshot().get('b')?.activity, 'later')
})

test('clear and remove coalesce with other process updates', () => {
  const frames = fakeFrames()
  const store = new WorkProcessStore(frames.schedule)
  store.put(bot('a', 'A'))
  frames.frame()
  store.put(bot('b', 'B'))
  store.remove('a')
  frames.frame()
  assert.deepEqual([...store.getSnapshot().keys()], ['b'])
  store.clear()
  frames.frame()
  assert.equal(store.getSnapshot().size, 0)
})

test('the default scheduler works without a browser frame in Node', async () => {
  const store = new WorkProcessStore()
  assert.doesNotThrow(() => store.put(bot('b', 'node')))
  await Promise.resolve()
  assert.equal(store.getSnapshot().get('b')?.activity, 'node')
})
