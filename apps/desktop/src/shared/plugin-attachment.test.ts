import assert from 'node:assert/strict'
import test from 'node:test'
import {
  assembleAttachmentChunks,
  assertAttachmentHandleAccess,
  ATTACHMENT_CHUNK_BYTES,
  bridgeSessionKey,
  buildAttachmentHandleUrl,
  buildBaseCssUrl,
  matchBridgeSessionPrefix,
  MAX_ATTACHMENT_BYTES,
  mintAttachmentToken,
  parseCodyncVirtualPath,
  type AttachmentHandleRecord,
} from './plugin-attachment.ts'

test('bridgeSessionKey isolates computer/plugin/bot combinations', () => {
  assert.equal(bridgeSessionKey('c1', 'org-chart', 'botA'), 'c1:org-chart:botA')
  assert.equal(bridgeSessionKey('c1', 'org-chart', 'botB'), 'c1:org-chart:botB')
  assert.equal(bridgeSessionKey('c1', 'org-chart'), 'c1:org-chart:')
  assert.notEqual(bridgeSessionKey('c1', 'org-chart', 'botA'), bridgeSessionKey('c1', 'org-chart', 'botB'))
})

test('matchBridgeSessionPrefix supports plugin-scoped and computer-scoped invalidation', () => {
  const keys = ['c1:org-chart:botA', 'c1:org-chart:botB', 'c1:other:botA', 'c2:org-chart:botA']
  assert.deepEqual(keys.filter(matchBridgeSessionPrefix('c1', 'org-chart')), [
    'c1:org-chart:botA',
    'c1:org-chart:botB',
  ])
  assert.deepEqual(keys.filter(matchBridgeSessionPrefix('c1')), [
    'c1:org-chart:botA',
    'c1:org-chart:botB',
    'c1:other:botA',
  ])
})

test('parseCodyncVirtualPath accepts attachment tokens and base.css only', () => {
  assert.deepEqual(parseCodyncVirtualPath('/_codync/base.css'), { kind: 'baseCss' })
  assert.deepEqual(parseCodyncVirtualPath('/_codync/attachment/tok_abc'), {
    kind: 'attachment',
    token: 'tok_abc',
  })
  assert.equal(parseCodyncVirtualPath('/deadbeef/index.html'), null)
  assert.equal(parseCodyncVirtualPath('/_codync/attachment/../etc/passwd'), null)
})

test('assertAttachmentHandleAccess rejects cross-plugin, expired, and oversize handles', () => {
  const base: AttachmentHandleRecord = {
    token: 't1',
    pluginId: 'data-charts',
    computerId: 'c1',
    botId: 'b1',
    source: 'uploads',
    id: 'u1',
    entryId: 'e1',
    name: 'a.csv',
    size: 12,
    mimeType: 'text/csv',
    expiresAt: Date.now() + 60_000,
  }
  assert.equal(assertAttachmentHandleAccess(undefined, 'data-charts').ok, false)
  assert.equal(assertAttachmentHandleAccess(base, 'other-plugin').ok, false)
  assert.equal(assertAttachmentHandleAccess({ ...base, expiresAt: Date.now() - 1 }, 'data-charts').ok, false)
  assert.equal(
    assertAttachmentHandleAccess({ ...base, size: MAX_ATTACHMENT_BYTES + 1 }, 'data-charts').ok,
    false,
  )
  assert.equal(assertAttachmentHandleAccess(base, 'data-charts').ok, true)
})

test('assembleAttachmentChunks rebuilds sequential 384 KiB base64 parts under 32 MiB', () => {
  const part = Buffer.alloc(ATTACHMENT_CHUNK_BYTES, 7)
  const assembled = assembleAttachmentChunks([
    { data: part.toString('base64'), length: part.byteLength, eof: false },
    { data: Buffer.from('tail').toString('base64'), length: 4, eof: true },
  ])
  assert.equal(assembled.byteLength, ATTACHMENT_CHUNK_BYTES + 4)
  assert.equal(assembled[0], 7)
  assert.throws(() =>
    assembleAttachmentChunks([
      { data: Buffer.alloc(MAX_ATTACHMENT_BYTES - 1, 1).toString('base64') },
      { data: Buffer.alloc(16, 1).toString('base64') },
    ]),
  )
})

test('handle URL builders stay on codync-plugin origin', () => {
  const token = mintAttachmentToken()
  assert.match(token, /^[A-Za-z0-9_-]+$/)
  assert.equal(buildAttachmentHandleUrl('data-charts', token), `codync-plugin://data-charts/_codync/attachment/${token}`)
  assert.equal(buildBaseCssUrl('data-charts'), 'codync-plugin://data-charts/_codync/base.css')
})
