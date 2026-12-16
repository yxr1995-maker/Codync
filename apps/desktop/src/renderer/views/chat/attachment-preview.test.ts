import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  ATTACHMENT_PDF_LIMIT,
  attachmentPreviewFromBytes,
  shouldFallbackAttachmentPreview,
  loadAttachmentPreview,
  parseXlsx,
  buildFileCardSnippetFromBytes,
  pdfBlobUrl,
} from './attachment-preview.ts'
import { isDocxName, isPreviewableName } from '../../../shared/preview.ts'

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

test('only compatibility and routing misses fall back to the raw attachment bytes', async () => {
  for (const error of [{ status: 404 }, new Error('Unknown method'), new Error('UNKNOWN BOT')]) {
    assert.equal(shouldFallbackAttachmentPreview(error), true)
    const content = await loadAttachmentPreview(
      'a.md',
      () => Promise.reject(error),
      () => Promise.resolve(bytes('# fallback')),
    )
    assert.equal(content.kind, 'document')
  }
  for (const error of [{ status: 500 }, { status: 403 }, new Error('network timeout')]) {
    assert.equal(shouldFallbackAttachmentPreview(error), false)
    let fetched = false
    await assert.rejects(
      loadAttachmentPreview('a.md', () => Promise.reject(error), () => {
        fetched = true
        return Promise.resolve(bytes('must not be read'))
      }),
      (reason: unknown) => reason === error,
    )
    assert.equal(fetched, false, 'a real host failure is never hidden as a legacy-host miss')
  }
})

test('a header-spoofed deflate bomb is cancelled at the 32 MB budget', async () => {
  const inflated = new Uint8Array(33 * 1024 * 1024)
  const compressed = new Uint8Array(
    await new Response(
      new Blob([inflated]).stream().pipeThrough(new CompressionStream('deflate-raw')),
    ).arrayBuffer(),
  )
  assert.ok(compressed.length < 1024 * 1024, 'the payload is tiny but expands past the cap')
  const bomb = zip(new Map([
    ['xl/workbook.xml', bytes('<workbook><sheets><sheet name="Data" r:id="rId1"/></sheets></workbook>')],
    ['xl/_rels/workbook.xml.rels', bytes('<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>')],
    ['xl/worksheets/sheet1.xml', compressed],
  ]), 1, new Set(['xl/worksheets/sheet1.xml']))
  const started = Date.now()
  await assert.rejects(parseXlsx(bomb), /32 MB preview limit/)
  assert.ok(Date.now() - started < 30_000, 'the stream is cancelled, not drained')
})

test('truncated and Zip64-sentinel headers fail as a controlled invalid workbook', async () => {
  await assert.rejects(parseXlsx(new Uint8Array([0x50, 0x4b])), /invalid workbook/)
  const zip64 = zip(new Map([['xl/workbook.xml', bytes('<workbook/>')]]))
  const view = new DataView(zip64.buffer, zip64.byteOffset, zip64.byteLength)
  const end = zip64.length - 22
  view.setUint16(end + 10, 0xffff, true)
  await assert.rejects(parseXlsx(zip64), /invalid workbook/)
  view.setUint16(end + 10, 1, true)
  view.setUint32(end + 16, 0xffffffff, true)
  await assert.rejects(parseXlsx(zip64), /invalid workbook/)
})

test('malformed XML numeric entities stay literal instead of throwing', async () => {
  const sheet = await parseXlsx(zip(new Map([
    ['xl/workbook.xml', bytes('<workbook><sheets><sheet name="&#x99999999;" r:id="rId1"/></sheets></workbook>')],
    ['xl/_rels/workbook.xml.rels', bytes('<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>')],
    ['xl/worksheets/sheet1.xml', bytes('<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>&#x99999999;</t></is></c></row></sheetData></worksheet>')],
  ])))
  assert.equal(sheet[0]?.name, '&#x99999999;')
  assert.deepEqual(sheet[0]?.rows, [['&#x99999999;']])
})

test('a .docx passes raw base64 bytes through for docx-preview and extracts comments.xml', async () => {
  const document = '<w:document><w:body><w:p><w:r><w:t>租赁合同</w:t></w:r></w:p></w:body></w:document>'
  const comments = '<w:comments><w:comment w:id="1" w:author="法务"><w:p><w:r><w:t>确认租赁期限</w:t></w:r></w:p></w:comment></w:comments>'
  const docx = zip(new Map([
    ['word/document.xml', bytes(document)],
    ['word/comments.xml', bytes(comments)],
  ]))
  const parsed = await attachmentPreviewFromBytes('合同.docx', docx)
  assert.equal(parsed.kind, 'docx')
  if (parsed.kind !== 'docx') return
  assert.equal(parsed.encoding, 'base64')
  assert.deepEqual(Buffer.from(parsed.data, 'base64'), Buffer.from(docx))
  assert.deepEqual(parsed.comments, [{ id: '1', author: '法务', text: '确认租赁期限' }])
})

test('a .docx with no readable body and a broken archive fail as controlled errors', async () => {
  await assert.rejects(
    attachmentPreviewFromBytes('empty.docx', zip(new Map([['word/document.xml', bytes('')]]))),
    /could not be read/,
  )
  await assert.rejects(attachmentPreviewFromBytes('broken.docx', new Uint8Array([0x50, 0x4b])), /could not be read/)
})

test('the previewable list admits Word documents and nothing else new', () => {
  assert.equal(isPreviewableName('合同.docx'), true)
  assert.equal(isPreviewableName('旧合同.doc'), false, 'the old binary format is not a zip')
  assert.equal(isDocxName('A.DOCX'), true)
  assert.equal(isDocxName('a.docx.bak'), false)
})

test('attachmentPreviewFromBytes decodes image attachments with mimeType and enforces 16 MB limit', async () => {
  const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
  const png = await attachmentPreviewFromBytes('chart.png', pngBytes)
  assert.equal(png.kind, 'image')
  if (png.kind === 'image') {
    assert.equal(png.mimeType, 'image/png')
    assert.equal(Buffer.from(png.data, 'base64').toString('hex'), '89504e47')
  }

  const svg = await attachmentPreviewFromBytes('flow.svg', bytes('<svg/>'))
  assert.equal(svg.kind, 'image')
  if (svg.kind === 'image') {
    assert.equal(svg.mimeType, 'image/svg+xml')
  }

  assert.equal(isPreviewableName('photo.png'), false)
  assert.equal(await buildFileCardSnippetFromBytes('photo.png', pngBytes), null)
  await assert.rejects(
    attachmentPreviewFromBytes('huge.png', new Uint8Array(ATTACHMENT_PDF_LIMIT + 1)),
    /16 MB preview limit/,
  )
})


test('buildFileCardSnippetFromBytes builds mini sheet and docx snippets cleanly', async () => {
  const csvSnippet = await buildFileCardSnippetFromBytes('metrics.csv', bytes('Region,Revenue\nEast,168000\nWest,92000\nNorth,44000'))
  assert.equal(csvSnippet?.kind, 'sheet')
  if (csvSnippet?.kind === 'sheet') {
    assert.deepEqual(csvSnippet.sheetNames, ['metrics'])
    assert.equal(csvSnippet.totalRows, 4)
    assert.equal(csvSnippet.rows.length, 3)
  }

  const xlsxZip = zip(new Map([
    ['xl/workbook.xml', bytes('<workbook><sheets><sheet name="Summary" r:id="rId1"/><sheet name="Details" r:id="rId2"/></sheets></workbook>')],
    ['xl/_rels/workbook.xml.rels', bytes('<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/></Relationships>')],
    ['xl/worksheets/sheet1.xml', bytes('<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Date</t></is></c><c r="B1" t="inlineStr"><is><t>Rent</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>2026-01-01</t></is></c><c r="B2"><v>168000</v></c></row></sheetData></worksheet>')],
    ['xl/worksheets/sheet2.xml', bytes('<worksheet><sheetData/></worksheet>')],
  ]))
  const xlsxSnippet = await buildFileCardSnippetFromBytes('lease.xlsx', xlsxZip)
  assert.equal(xlsxSnippet?.kind, 'sheet')
  if (xlsxSnippet?.kind === 'sheet') {
    assert.deepEqual(xlsxSnippet.sheetNames, ['Summary', 'Details'])
    assert.deepEqual(xlsxSnippet.rows, [['Date', 'Rent'], ['2026-01-01', '168000']])
  }

  const docxZip = zip(new Map([
    ['word/document.xml', bytes('<w:document><w:body><w:p><w:r><w:t>Solar Lease Agreement</w:t></w:r></w:p><w:p><w:r><w:t>2400 sqm roof area</w:t></w:r></w:p></w:body></w:document>')],
  ]))
  const docxSnippet = await buildFileCardSnippetFromBytes('lease.docx', docxZip)
  assert.equal(docxSnippet?.kind, 'doc')
  if (docxSnippet?.kind === 'doc') {
    assert.equal(docxSnippet.badge, 'DOCX')
    assert.equal(docxSnippet.heading, 'Solar Lease Agreement')
    assert.deepEqual(docxSnippet.lines, ['2400 sqm roof area'])
  }
})

function zip(files: Map<string, Uint8Array>, spoofedPlainSize?: number, deflated = new Set<string>()): Uint8Array {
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
    view.setUint16(8, deflated.has(name) ? 8 : 0, true)
    view.setUint32(18, body.length, true)
    view.setUint32(22, spoofedPlainSize ?? body.length, true)
    view.setUint16(26, nameBytes.length, true)
    local.set(nameBytes, 30)
    local.set(body, 30 + nameBytes.length)
    chunks.push(local)
    const entry = new Uint8Array(46 + nameBytes.length)
    const entryView = new DataView(entry.buffer)
    entryView.setUint32(0, 0x02014b50, true)
    entryView.setUint16(4, 20, true)
    entryView.setUint16(6, 20, true)
    entryView.setUint16(10, deflated.has(name) ? 8 : 0, true)
    entryView.setUint32(20, body.length, true)
    entryView.setUint32(24, spoofedPlainSize ?? body.length, true)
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
