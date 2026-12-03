import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  ATTACHMENT_PDF_LIMIT,
  attachmentPreviewFromBytes,
  loadAttachmentPreview,
  parseXlsx,
  pdfBlobUrl,
} from './attachment-preview.ts'

const bytes = (value: string) => new TextEncoder().encode(value)

test('the current host parses a local PDF, markdown, csv and tsv attachment', async () => {
  assert.equal((await attachmentPreviewFromBytes('a.pdf', bytes('%PDF-1.4'))).kind, 'pdf')
  assert.equal((await attachmentPreviewFromBytes('a.md', bytes('# Hi'))).kind, 'document')
  const csv = await attachmentPreviewFromBytes('a.csv', bytes('a,b\n1,2'))
  assert.equal(csv.kind, 'sheet')
  if (!('sheets' in csv)) return
  assert.deepEqual(csv.sheets[0]?.rows, [['a', 'b'], ['1', '2']])
  const tsv = await attachmentPreviewFromBytes('a.tsv', bytes('a\tb\n1\t2'))
  if (!('sheets' in tsv)) return
  assert.deepEqual(tsv.sheets[0]?.rows, [['a', 'b'], ['1', '2']])
})

test('a 2.55 host that answers unknown method falls back to universal bytes for a PDF', async () => {
  const pdf = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x01])
  const result = await loadAttachmentPreview(
    'report.pdf',
    () => Promise.reject({ status: 404, message: 'unknown method' }),
    () => Promise.resolve(pdf),
  )
  assert.equal(result.kind, 'pdf')
  if (result.kind !== 'pdf') return
  const url = pdfBlobUrl(result.data)
  assert.match(url, /^blob:/)
  assert.equal(await (await fetch(url)).text(), '%PDF-\u0001')
  URL.revokeObjectURL(url)
})

test('a remote network member unknown to the local host falls back for markdown and csv', async () => {
  const md = await loadAttachmentPreview(
    'notes.md',
    () => Promise.reject(new Error('unknown bot')),
    () => Promise.resolve(bytes('# Ship notes\nDone')),
  )
  assert.equal(md.kind, 'document')
  if (md.kind !== 'document') return
  assert.equal(md.content, '# Ship notes\nDone')

  const csv = await loadAttachmentPreview(
    'quoted.csv',
    () => Promise.reject(new Error('unknown bot')),
    () => Promise.resolve(bytes('name,note\r\nA,"a, b"\r\n')),
  )
  if (!('sheets' in csv)) return
  assert.deepEqual(csv.sheets[0]?.rows, [['name', 'note'], ['A', 'a, b']])
})

test('the fallback enforces the PDF and text size caps', async () => {
  await assert.rejects(
    attachmentPreviewFromBytes('big.pdf', new Uint8Array(ATTACHMENT_PDF_LIMIT + 1)),
    /16 MB preview limit/,
  )
  await assert.rejects(attachmentPreviewFromBytes('big.txt', new Uint8Array(16 * 1024 * 1024 + 1)), /16 MB preview limit/)
})

test('a stored or deflated xlsx opens locally when the remote host is too old', async () => {
  const files = new Map<string, Uint8Array>([
    ['xl/workbook.xml', bytes('<workbook><sheets><sheet name="Data" r:id="rId1"/></sheets></workbook>')],
    ['xl/_rels/workbook.xml.rels', bytes('<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>')],
    ['xl/worksheets/sheet1.xml', bytes('<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1"><v>3</v></c></row></sheetData></worksheet>')],
  ])
  const workbook = await loadAttachmentPreview(
    'data.xlsx',
    () => Promise.reject(new Error('unknown method')),
    () => Promise.resolve(zip(files)),
  )
  assert.equal(workbook.kind, 'sheet')
  if (!('sheets' in workbook)) return
  assert.equal(workbook.sheets[0]?.name, 'Data')
  assert.deepEqual(workbook.sheets[0]?.rows, [['Name', '3']])
})

test('a zip bomb cannot expand past the 32 MB sheet budget', async () => {
  const bomb = zip(new Map([['xl/worksheets/sheet1.xml', new Uint8Array(33 * 1024 * 1024)]]))
  await assert.rejects(parseXlsx(bomb), /32 MB preview limit/)
})

function zip(files: Map<string, Uint8Array>): Uint8Array {
  const chunks: Uint8Array[] = []
  const central: Uint8Array[] = []
  let offset = 0
  for (const [name, body] of files) {
    const nameBytes = bytes(name)
    const local = new Uint8Array(30 + nameBytes.length + body.length)
    const view = new DataView(local.buffer)
    view.setUint32(0, 0x04034b50, true)
    view.setUint16(4, 20, true)
    view.setUint16(6, 0, true)
    view.setUint16(8, 0, true)
    view.setUint32(18, body.length, true)
    view.setUint32(22, body.length, true)
    view.setUint16(26, nameBytes.length, true)
    local.set(nameBytes, 30)
    local.set(body, 30 + nameBytes.length)
    chunks.push(local)
    const entry = new Uint8Array(46 + nameBytes.length)
    const entryView = new DataView(entry.buffer)
    entryView.setUint32(0, 0x02014b50, true)
    entryView.setUint16(4, 20, true)
    entryView.setUint16(6, 20, true)
    entryView.setUint32(20, body.length, true)
    entryView.setUint32(24, body.length, true)
    entryView.setUint16(28, nameBytes.length, true)
    entryView.setUint32(42, offset, true)
    entry.set(nameBytes, 46)
    central.push(entry)
    offset += local.length
  }
  const centralSize = central.reduce((sum, part) => sum + part.length, 0)
  const end = new Uint8Array(22)
  const endView = new DataView(end.buffer)
  endView.setUint32(0, 0x06054b50, true)
  endView.setUint16(8, files.size, true)
  endView.setUint16(10, files.size, true)
  endView.setUint32(12, centralSize, true)
  endView.setUint32(16, offset, true)
  return new Uint8Array([...chunks.flatMap((part) => [...part]), ...central.flatMap((part) => [...part]), ...end])
}
