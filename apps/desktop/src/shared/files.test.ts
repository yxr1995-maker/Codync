import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createHash, randomUUID } from 'node:crypto'
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { FileSink } from '../main/file-sink.ts'
import { DragTempCache, MAX_DRAG_FILES, MAX_DRAG_TOTAL_BYTES, validateWorkspaceRelPath } from '../main/drag-temp-cache.ts'
import { decodeFileChunk, FILE_CHUNK_SIZE, readSharedFile, saveName } from './files.ts'

test('verified downloads preserve binary and empty files and replace only on success', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'codync-download-'))
  try {
    for (const data of [Buffer.alloc(0), Buffer.alloc(FILE_CHUNK_SIZE + 11, 255)]) {
      const destination = join(directory, 'output')
      await writeFile(destination, 'original')
      const sink = await FileSink.create(destination, { id: 'id', name: 'file', size: data.length, sha256: createHash('sha256').update(data).digest('hex') }, randomUUID())
      for (let offset = 0; offset < data.length; offset += FILE_CHUNK_SIZE) await sink.write(offset, data.subarray(offset, offset + FILE_CHUNK_SIZE))
      const original = await readFile(destination, 'utf8')
      assert.equal(original, 'original')
      await sink.finish()
      const saved = await readFile(destination)
      assert.deepEqual(saved, data)
      const remaining = await readdir(directory)
      assert.deepEqual(remaining, ['output'])
    }
  } finally { await rm(directory, { recursive: true, force: true }) }
})

test('cancelled and corrupt downloads preserve existing destinations and remove partial files', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'codync-download-'))
  try {
    const destination = join(directory, 'output')
    await writeFile(destination, 'original')
    for (const corrupt of [false, true]) {
      const sink = await FileSink.create(destination, { id: 'id', name: '.hidden', size: 1, sha256: '0'.repeat(64) }, randomUUID())
      await sink.write(0, new Uint8Array([42]))
      if (corrupt) await assert.rejects(sink.finish(), /integrity/)
      await sink.cancel()
      const original = await readFile(destination, 'utf8')
      assert.equal(original, 'original')
      const remaining = await readdir(directory)
      assert.deepEqual(remaining, ['output'])
    }
  } finally { await rm(directory, { recursive: true, force: true }) }
})

test('rejects changed, truncated and oversized chunks and provides portable save suggestions', () => {
  assert.throws(() => decodeFileChunk({ data: '', size: 1 }, 1, 0), /truncated/)
  assert.throws(() => decodeFileChunk({ data: 'AA==', size: 2 }, 1, 0), /Invalid/)
  assert.throws(() => decodeFileChunk({ data: 'A'.repeat(FILE_CHUNK_SIZE * 2), size: 1 }, 1, 0), /Invalid/)
  assert.equal(saveName('CON.txt'), 'file-CON.txt')
  assert.equal(saveName('file:report?.pdf'), 'file_report_.pdf')
  assert.equal(saveName('.hidden'), '.hidden')
})

test('retiring a computer while Save is pending cancels its handle without fetching bytes', async () => {
  const { FileDownloads } = await import('../renderer/store/file-downloads.ts')
  let resolve!: (value: string) => void
  const pending = new Promise<string>((done) => { resolve = done })
  const cancelled: string[] = []
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { codync: { files: {
    begin: () => pending, cancel: async (id: string) => { cancelled.push(id) },
  } } } })
  const downloads = new FileDownloads(() => {})
  let calls = 0
  const client = { readFile: async () => { calls++; return { data: '', size: 0 } } }
  const task = downloads.save(client as never, 'entry', { id: 'id', name: 'empty', size: 0, sha256: createHash('sha256').digest('hex') })
  downloads.retire()
  resolve('handle')
  await task
  assert.equal(calls, 0)
  assert.deepEqual(cancelled, ['handle'])
  assert.equal(downloads.states.has('id'), false)
})

test('cancelling an outstanding chunk cannot write or commit a late response', async () => {
  const { FileDownloads } = await import('../renderer/store/file-downloads.ts')
  let resolve!: (value: { data: string; size: number }) => void
  const pending = new Promise<{ data: string; size: number }>((done) => { resolve = done })
  let writes = 0, commits = 0
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { codync: { files: {
    begin: async () => 'handle', cancel: async () => {}, write: async () => { writes++ }, finish: async () => { commits++ },
  } } } })
  const downloads = new FileDownloads(() => {})
  const task = downloads.save({ readFile: () => pending } as never, 'entry', { id: 'id', name: 'empty', size: 0, sha256: createHash('sha256').digest('hex') })
  await new Promise((done) => setImmediate(done))
  downloads.cancel('id')
  resolve({ data: '', size: 0 })
  await task
  assert.equal(writes, 0)
  assert.equal(commits, 0)
  assert.equal(downloads.states.has('id'), false)
})

test('a shared file read whole is checked against its digest', async () => {
  const data = Buffer.alloc(FILE_CHUNK_SIZE + 5, 7)
  const file = { id: 'id', name: 'picture.png', size: data.length, sha256: createHash('sha256').update(data).digest('hex') }
  const read = async (offset: number) => ({ data: data.subarray(offset, offset + FILE_CHUNK_SIZE).toString('base64'), size: data.length })
  assert.deepEqual(Buffer.from(await readSharedFile(file, read)), data)
  await assert.rejects(readSharedFile({ ...file, sha256: '0'.repeat(64) }, read), /integrity/)
})

test('DragTempCache verifies workspace and shared sources, sanitizes filenames, and deduplicates', async () => {
  const root = await mkdtemp(join(tmpdir(), 'codync-drag-test-'))
  const cache = new DragTempCache(root)
  try {
    await cache.init()
    const payload = Buffer.from('hello docx drag')
    const sha = createHash('sha256').update(payload).digest('hex')

    const prepared = await cache.prepare({
      kind: 'workspace',
      relativePath: 'docs/quarterly/CON.pdf',
      sha256: sha,
      bytes: payload,
    })
    assert.equal(prepared.filename, '_CON.pdf')
    assert.equal(prepared.size, payload.length)
    assert.equal(prepared.sha256, sha)

    const dedup = await cache.prepare({
      kind: 'workspace',
      relativePath: 'docs/quarterly/CON.pdf',
      sha256: sha,
      bytes: payload,
    })
    assert.equal(dedup.dragId, prepared.dragId)

    const entry = await cache.get(prepared.dragId)
    assert.ok(entry)
    assert.deepEqual(await readFile(entry.filePath), payload)
    assert.equal(await cache.get('missing-drag-id'), null)

    const sharedPayload = Buffer.from('shared attachment pdf')
    const sharedSha = createHash('sha256').update(sharedPayload).digest('hex')
    const sharedPrepared = await cache.prepare({
      kind: 'shared',
      file: { id: 'att-1', name: 'report:2026?.pdf', size: sharedPayload.length, sha256: sharedSha },
      bytes: sharedPayload,
    })
    assert.equal(sharedPrepared.filename, 'report_2026_.pdf')
    assert.equal(cache.stats().count, 2)
  } finally {
    await cache.clear()
    await rm(root, { recursive: true, force: true })
  }
})

test('DragTempCache rejects unverified digests, unsafe relative paths, and > 90 MiB payloads', async () => {
  const root = await mkdtemp(join(tmpdir(), 'codync-drag-reject-'))
  const cache = new DragTempCache(root)
  try {
    await cache.init()
    const payload = Buffer.from('tampered')
    const goodSha = createHash('sha256').update(payload).digest('hex')

    assert.throws(() => validateWorkspaceRelPath('../etc/passwd'), /Invalid workspace/)
    assert.throws(() => validateWorkspaceRelPath('/abs/path.txt'), /Invalid workspace/)
    assert.throws(() => validateWorkspaceRelPath('a\\b.txt'), /Invalid workspace/)

    await assert.rejects(
      cache.prepare({ kind: 'workspace', relativePath: '../secret.txt', sha256: goodSha, bytes: payload }),
      /Invalid workspace/,
    )
    await assert.rejects(
      cache.prepare({ kind: 'workspace', relativePath: 'ok.txt', sha256: '0'.repeat(64), bytes: payload }),
      /integrity/,
    )
    await assert.rejects(
      cache.prepare({
        kind: 'shared',
        file: { id: 'att-bad', name: 'ok.pdf', size: payload.length + 1, sha256: goodSha },
        bytes: payload,
      }),
      /size/,
    )

    // 90 MiB cap constant & small byte-budget rejection check without allocating 90+ MiB in unit test
    assert.equal(MAX_DRAG_TOTAL_BYTES, 90 * 1024 * 1024)
    const smallBudgetCache = new DragTempCache(join(root, 'budget'), MAX_DRAG_FILES, 10)
    await smallBudgetCache.init()
    const big = Buffer.alloc(16, 1)
    const bigSha = createHash('sha256').update(big).digest('hex')
    await assert.rejects(
      smallBudgetCache.prepare({ kind: 'workspace', relativePath: 'a.bin', sha256: bigSha, bytes: big }),
      /size limit/,
    )
  } finally {
    await cache.clear()
    await rm(root, { recursive: true, force: true })
  }
})

test('DragTempCache evicts LRU entries past 8-file limit and byte cap and removes evicted files', async () => {
  const root = await mkdtemp(join(tmpdir(), 'codync-drag-lru-'))
  const cache = new DragTempCache(root, MAX_DRAG_FILES, 200)
  try {
    await cache.init()
    const items: Array<{ dragId: string }> = []
    for (let i = 0; i < MAX_DRAG_FILES; i += 1) {
      const data = Buffer.from(`file-${i}-payload`)
      const sha = createHash('sha256').update(data).digest('hex')
      items.push(await cache.prepare({ kind: 'workspace', relativePath: `f${i}.txt`, sha256: sha, bytes: data }))
    }
    assert.equal(cache.stats().count, 8)
    // Touch item 0 so item 1 becomes least recently used
    assert.ok(await cache.get(items[0].dragId))

    const ninth = Buffer.from('ninth-file')
    const ninthSha = createHash('sha256').update(ninth).digest('hex')
    await cache.prepare({ kind: 'workspace', relativePath: 'f8.txt', sha256: ninthSha, bytes: ninth })

    assert.equal(cache.stats().count, 8)
    assert.ok(await cache.get(items[0].dragId))
    assert.equal(await cache.get(items[1].dragId), null)

    // Byte cap (200 bytes): adding a 160-byte file must evict older entries until <= 200 bytes
    const heavy = Buffer.alloc(160, 9)
    const heavySha = createHash('sha256').update(heavy).digest('hex')
    await cache.prepare({ kind: 'workspace', relativePath: 'heavy.bin', sha256: heavySha, bytes: heavy })
    assert.ok(cache.stats().totalBytes <= 200)
    assert.ok((await readdir(root)).length <= cache.stats().count)
  } finally {
    await cache.clear()
    await rm(root, { recursive: true, force: true })
  }
})
