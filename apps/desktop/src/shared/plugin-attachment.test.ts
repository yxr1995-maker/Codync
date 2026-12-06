import assert from 'node:assert/strict'
import test from 'node:test'
import {
  advanceAttachmentStream,
  assembleAttachmentChunks,
  assertAttachmentHandleAccess,
  ATTACHMENT_CHUNK_BYTES,
  ATTACHMENT_PROXY_CONTENT_TYPE,
  ATTACHMENT_PROXY_CSP,
  attachmentChunkBase64,
  attachmentChunkTotalSize,
  attachmentProxyResponseHeaders,
  bridgeSessionKey,
  buildAttachmentHandleUrl,
  buildBaseCssUrl,
  isCodyncVirtualNavigation,
  matchBridgeSessionPrefix,
  MAX_ATTACHMENT_BYTES,
  mintAttachmentToken,
  parseCodyncVirtualPath,
  shouldAllowPluginFrameNavigation,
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
    pluginId: 'fixture-plugin',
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
  assert.equal(assertAttachmentHandleAccess(undefined, 'fixture-plugin').ok, false)
  assert.equal(assertAttachmentHandleAccess(base, 'other-plugin').ok, false)
  assert.equal(assertAttachmentHandleAccess({ ...base, expiresAt: Date.now() - 1 }, 'fixture-plugin').ok, false)
  assert.equal(
    assertAttachmentHandleAccess({ ...base, size: MAX_ATTACHMENT_BYTES + 1 }, 'fixture-plugin').ok,
    false,
  )
  assert.equal(assertAttachmentHandleAccess(base, 'fixture-plugin').ok, true)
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

test('attachment chunks read the host fields totalSize/dataBase64 and keep the older names working', () => {
  assert.equal(attachmentChunkBase64({ dataBase64: 'aGk=' }), 'aGk=')
  assert.equal(attachmentChunkBase64({ data: 'aGk=' }), 'aGk=')
  assert.equal(attachmentChunkTotalSize({ totalSize: 129 }), 129)
  assert.equal(attachmentChunkTotalSize({ size: 129 }), 129)
  assert.deepEqual(
    Array.from(assembleAttachmentChunks([{ dataBase64: Buffer.from('hello').toString('base64') }])),
    Array.from(Buffer.from('hello')),
  )
})

test('handle URL builders stay on codync-plugin origin', () => {
  const token = mintAttachmentToken()
  assert.match(token, /^[A-Za-z0-9_-]+$/)
  assert.equal(buildAttachmentHandleUrl('fixture-plugin', token), `codync-plugin://fixture-plugin/_codync/attachment/${token}`)
  assert.equal(buildBaseCssUrl('fixture-plugin'), 'codync-plugin://fixture-plugin/_codync/base.css')
})

test('attachment proxy headers force octet-stream even for HTML/SVG mime types', () => {
  for (const mime of ['text/html', 'image/svg+xml', 'text/html; charset=utf-8', 'application/javascript']) {
    const headers = attachmentProxyResponseHeaders(mime)
    assert.equal(headers['content-type'], ATTACHMENT_PROXY_CONTENT_TYPE)
    assert.equal(headers['content-disposition'], 'attachment')
    assert.equal(headers['x-content-type-options'], 'nosniff')
    assert.equal(headers['content-security-policy'], ATTACHMENT_PROXY_CSP)
    assert.match(headers['content-security-policy']!, /default-src 'none'/)
    assert.match(headers['content-security-policy']!, /sandbox/)
    assert.notEqual(headers['content-type'], mime)
  }
})

test('plugin frame navigation rejects /_codync/attachment and other /_codync/ routes', () => {
  const page = 'codync-plugin://fixture-plugin/deadbeef/index.html'
  assert.equal(shouldAllowPluginFrameNavigation(page, 'codync-plugin://fixture-plugin/deadbeef/app.js'), true)
  assert.equal(
    shouldAllowPluginFrameNavigation(page, 'codync-plugin://fixture-plugin/_codync/attachment/tok'),
    false,
  )
  assert.equal(shouldAllowPluginFrameNavigation(page, 'codync-plugin://fixture-plugin/_codync/base.css'), false)
  assert.equal(shouldAllowPluginFrameNavigation(page, 'codync-plugin://other/deadbeef/index.html'), false)
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/_codync/attachment/x'), true)
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/deadbeef/index.html'), false)
})

test('isCodyncVirtualNavigation blocks uppercase and percent-encoded _codync paths (N-1)', () => {
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/_CODYNC/attachment/tok'), true)
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/_Codync/base.css'), true)
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/%5Fcodync/attachment/tok'), true)
  assert.equal(isCodyncVirtualNavigation('codync-plugin://fixture-plugin/%5FCODYNC/attachment/tok'), true)
  assert.equal(
    shouldAllowPluginFrameNavigation(
      'codync-plugin://fixture-plugin/deadbeef/index.html',
      'codync-plugin://fixture-plugin/_CODYNC/attachment/tok',
    ),
    false,
  )
  assert.equal(
    shouldAllowPluginFrameNavigation(
      'codync-plugin://fixture-plugin/deadbeef/index.html',
      'codync-plugin://fixture-plugin/%5Fcodync/base.css',
    ),
    false,
  )
})

test('advanceAttachmentStream ignores negative host length and stops on zero-byte non-progress', () => {
  const first = advanceAttachmentStream({
    offset: 10,
    totalBytes: 10,
    decoded: new Uint8Array([1, 2, 3]),
    recordSize: 100,
    reportedLength: -999,
  })
  assert.equal(first.kind, 'enqueue')
  if (first.kind !== 'enqueue') throw new Error('expected enqueue')
  assert.equal(first.nextOffset, 13)
  assert.equal(first.totalBytes, 13)
  assert.equal(first.done, false)

  const zero = advanceAttachmentStream({
    offset: first.nextOffset,
    totalBytes: first.totalBytes,
    decoded: new Uint8Array(),
    recordSize: 100,
    reportedLength: 384 * 1024,
    eof: false,
  })
  assert.equal(zero.kind, 'done')
  if (zero.kind !== 'done') throw new Error('expected done')
  assert.equal(zero.nextOffset, 13)
  assert.equal(zero.totalBytes, 13)

  const over = advanceAttachmentStream({
    offset: 0,
    totalBytes: MAX_ATTACHMENT_BYTES - 2,
    decoded: new Uint8Array([1, 2, 3]),
    recordSize: MAX_ATTACHMENT_BYTES,
    reportedLength: -1,
  })
  assert.equal(over.kind, 'error')
})


test('isCodyncVirtualNavigation blocks double-encoded, slash-folded, and dot-segment _codync paths', () => {
  const page = 'codync-plugin://fixture-plugin/deadbeef/index.html'
  const evasionUrls = [
    'codync-plugin://fixture-plugin/%255Fcodync/attachment/tok',
    'codync-plugin://fixture-plugin/%25255Fcodync/base.css',
    'codync-plugin://fixture-plugin//%2f_codync/attachment/tok',
    'codync-plugin://fixture-plugin/deadbeef%2f..%2f_codync/attachment/tok',
    'codync-plugin://fixture-plugin/deadbeef/%2e%2e/_codync/base.css',
    'codync-plugin://fixture-plugin/deadbeef/%252e%252e%252f_codync/attachment/tok',
    'codync-plugin://fixture-plugin/%5Fcodync/attachment/%ZZ',
  ]
  for (const url of evasionUrls) {
    assert.equal(isCodyncVirtualNavigation(url), true, `expected virtual navigation block for ${url}`)
    assert.equal(shouldAllowPluginFrameNavigation(page, url), false, `expected navigation denied for ${url}`)
  }
})
