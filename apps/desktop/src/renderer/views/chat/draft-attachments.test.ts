import assert from 'node:assert/strict'
import test from 'node:test'
import {
  enqueueDraftAttachments,
  MAX_DRAFT_ATTACHMENT_BYTES,
  MAX_DRAFT_TEXT_BYTES,
  resetDraftAttachmentsForTests,
  sanitizeDraftImageFilename,
  subscribeDraftAttachments,
  validateAndDecodeDraftAttachments,
  validateDraftTextSize,
} from './draft-attachments.ts'

const PNG_B64 = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01]).toString('base64')
const JPEG_B64 = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]).toString('base64')
const FAKE_TXT_B64 = Buffer.from('not really an image').toString('base64')

test('validateAndDecodeDraftAttachments accepts valid PNG and JPEG with magic bytes', () => {
  const res = validateAndDecodeDraftAttachments([
    { name: '../../evil/../../chart.exe', mimeType: 'image/png', dataBase64: PNG_B64 },
    { name: 'photo\x07.jpeg', mimeType: 'image/jpeg', dataBase64: JPEG_B64 },
  ])
  assert.equal(res.ok, true)
  if (res.ok) {
    assert.equal(res.files.length, 2)
    assert.equal(res.files[0]?.name, 'chart.exe.png')
    assert.equal(res.files[1]?.name, 'photo.jpg')
  }
})

test('validateAndDecodeDraftAttachments rejects spoofed magic bytes, unsupported mime, >4 count, and >2 MiB', () => {
  const spoofedPng = validateAndDecodeDraftAttachments([
    { name: 'bad.png', mimeType: 'image/png', dataBase64: FAKE_TXT_B64 },
  ])
  assert.equal(spoofedPng.ok, false)
  if (!spoofedPng.ok) assert.equal(spoofedPng.status, 400)

  const spoofedJpg = validateAndDecodeDraftAttachments([
    { name: 'bad.jpg', mimeType: 'image/jpeg', dataBase64: PNG_B64 },
  ])
  assert.equal(spoofedJpg.ok, false)

  const badMime = validateAndDecodeDraftAttachments([
    { name: 'doc.pdf', mimeType: 'application/pdf', dataBase64: FAKE_TXT_B64 },
  ])
  assert.equal(badMime.ok, false)

  const tooMany = validateAndDecodeDraftAttachments(
    Array.from({ length: 5 }, (_, i) => ({ name: `p${i}.png`, mimeType: 'image/png', dataBase64: PNG_B64 })),
  )
  assert.equal(tooMany.ok, false)

  const bigBuf = Buffer.alloc(MAX_DRAFT_ATTACHMENT_BYTES + 1)
  bigBuf.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  const tooBig = validateAndDecodeDraftAttachments([
    { name: 'huge.png', mimeType: 'image/png', dataBase64: bigBuf.toString('base64') },
  ])
  assert.equal(tooBig.ok, false)
  if (!tooBig.ok) assert.equal(tooBig.status, 413)
})

test('sanitizeDraftImageFilename strips paths, traversal, and control chars and enforces extension', () => {
  assert.equal(sanitizeDraftImageFilename('../a/b/..chart.PNG', 'image/png', 0), 'chart.png')
  assert.equal(sanitizeDraftImageFilename('...\u0007', 'image/jpeg', 2), 'attachment-3.jpg')
})

test('validateDraftTextSize enforces 64 KiB cap', () => {
  assert.equal(validateDraftTextSize('a'.repeat(MAX_DRAFT_TEXT_BYTES)).ok, true)
  const over = validateDraftTextSize('a'.repeat(MAX_DRAFT_TEXT_BYTES + 1))
  assert.equal(over.ok, false)
  if (!over.ok) assert.equal(over.status, 413)
})

test('enqueueDraftAttachments buffers until composer subscribes and isolates bots', () => {
  resetDraftAttachmentsForTests()
  const data = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  enqueueDraftAttachments('bot_a', [{ name: 'chart.png', mimeType: 'image/png', data }], 'replace')

  const seenA: string[] = []
  const seenB: string[] = []
  const unsubB = subscribeDraftAttachments('bot_b', ({ files }) => seenB.push(...files.map((f) => f.name)))
  const unsubA = subscribeDraftAttachments('bot_a', ({ files }) => seenA.push(...files.map((f) => f.name)))
  unsubA()
  unsubB()
  assert.deepEqual(seenA, ['chart.png'])
  assert.deepEqual(seenB, [])
})
