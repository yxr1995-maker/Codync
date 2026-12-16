import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { PreviewFile } from '../../../shared/preview.ts'
import { WORKSPACE_FILES_CACHE_TTL_MS, WorkspaceFilesCache } from './workspace-files-cache.ts'

const sample = (relativePath: string): PreviewFile => ({
  name: relativePath.split('/').at(-1) ?? relativePath,
  relativePath,
  kind: 'code',
  size: 64,
})

test('WorkspaceFilesCache lazy loads once within 15s TTL and refreshes after expiry', async () => {
  let now = 1_000
  let calls = 0
  const cache = new WorkspaceFilesCache({ ttlMs: WORKSPACE_FILES_CACHE_TTL_MS, now: () => now })

  assert.equal(cache.peek('comp-1', 'bot-a'), null)

  const first = await cache.load('comp-1', 'bot-a', async () => {
    calls += 1
    return [sample('src/a.ts')]
  })
  assert.equal(calls, 1)
  assert.deepEqual(first.map((f) => f.relativePath), ['src/a.ts'])

  now += 14_999
  const cached = await cache.load('comp-1', 'bot-a', async () => {
    calls += 1
    return [sample('src/stale.ts')]
  })
  assert.equal(calls, 1, 'within 15s TTL, no second RPC runs')
  assert.deepEqual(cached.map((f) => f.relativePath), ['src/a.ts'])

  now += 1
  assert.equal(cache.peek('comp-1', 'bot-a'), null)
  const refreshed = await cache.load('comp-1', 'bot-a', async () => {
    calls += 1
    return [sample('src/b.ts')]
  })
  assert.equal(calls, 2)
  assert.deepEqual(refreshed.map((f) => f.relativePath), ['src/b.ts'])
})

test('WorkspaceFilesCache deduplicates concurrent loads and isolates caches across bots and computers', async () => {
  const cache = new WorkspaceFilesCache({ now: () => 5_000 })
  let botACalls = 0
  let resolveBotA!: (files: PreviewFile[]) => void
  const botAPromise = new Promise<PreviewFile[]>((resolve) => { resolveBotA = resolve })

  const p1 = cache.load('comp-1', 'bot-a', () => {
    botACalls += 1
    return botAPromise
  })
  const p2 = cache.load('comp-1', 'bot-a', () => {
    botACalls += 1
    return Promise.resolve([sample('should-not-run.ts')])
  })
  resolveBotA([sample('bot-a/file.ts')])

  const [r1, r2] = await Promise.all([p1, p2])
  assert.equal(botACalls, 1)
  assert.deepEqual(r1, r2)

  // Different bot and different computer scopes stay strictly isolated
  const botB = await cache.load('comp-1', 'bot-b', async () => [sample('bot-b/other.ts')])
  const comp2BotA = await cache.load('comp-2', 'bot-a', async () => [sample('comp-2/file.ts')])
  assert.deepEqual(cache.peek('comp-1', 'bot-a')?.map((f) => f.relativePath), ['bot-a/file.ts'])
  assert.deepEqual(botB.map((f) => f.relativePath), ['bot-b/other.ts'])
  assert.deepEqual(comp2BotA.map((f) => f.relativePath), ['comp-2/file.ts'])
})

test('WorkspaceFilesCache degrades gracefully to empty list when host errors and does not poison retries', async () => {
  const cache = new WorkspaceFilesCache({ now: () => 1_000 })
  const failed = await cache.load('comp-1', 'bot-err', async () => {
    throw new Error('unsupported method')
  })
  assert.deepEqual(failed, [])
  assert.equal(cache.peek('comp-1', 'bot-err'), null)

  const recovered = await cache.load('comp-1', 'bot-err', async () => [sample('recovered.ts')])
  assert.deepEqual(recovered.map((f) => f.relativePath), ['recovered.ts'])
})
