import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  buildMiniSheetPreview,
  buildTextSnippet,
  cellRef,
  classifySheetCell,
  colLetter,
  extractDocxTextFromXml,
  formatFileCardMeta,
  formatZoomButtonLabel,
  PREVIEW_ZOOM_PRESETS,
  sanitizePreviewError,
  serializeSheetToCsv,
  stripHtmlForSnippet,
} from './file-preview-snippet.ts'

test('colLetter and cellRef format Excel coordinates accurately', () => {
  assert.equal(colLetter(0), 'A')
  assert.equal(colLetter(25), 'Z')
  assert.equal(colLetter(26), 'AA')
  assert.equal(colLetter(27), 'AB')
  assert.equal(cellRef(1, 2), 'B2')
  assert.equal(cellRef(0, 1), 'A1')
})

test('classifySheetCell differentiates numbers, booleans, dates, and text', () => {
  assert.equal(classifySheetCell('168000'), 'number')
  assert.equal(classifySheetCell('-1,234.50'), 'number')
  assert.equal(classifySheetCell('9.5%'), 'number')
  assert.equal(classifySheetCell('TRUE'), 'boolean')
  assert.equal(classifySheetCell('false'), 'boolean')
  assert.equal(classifySheetCell('2026-01-01'), 'date')
  assert.equal(classifySheetCell('2026/12/05 14:30'), 'date')
  assert.equal(classifySheetCell('Included tax'), 'text')
  assert.equal(classifySheetCell(''), 'text')
})

test('sanitizePreviewError never exposes raw xlsx.js internal loader wording', () => {
  assert.equal(sanitizePreviewError(new Error('表格解析器 xlsx.js 未加载')), 'Table parser is not ready')
  assert.equal(sanitizePreviewError('Error: xlsx.js is missing'), 'Table parser is not ready')
  assert.equal(sanitizePreviewError(new Error('Permission denied')), 'Permission denied')
})

test('zoom presets and label formatting match single-row toolbar spec', () => {
  assert.deepEqual([...PREVIEW_ZOOM_PRESETS], [0.25, 0.5, 1, 1.5, 2])
  assert.equal(formatZoomButtonLabel('fit', 0.85, 'Fit'), 'Fit')
  assert.equal(formatZoomButtonLabel('percent', 1, 'Fit'), '100%')
  assert.equal(formatZoomButtonLabel('percent', 1.5, 'Fit'), '150%')
})

test('buildMiniSheetPreview slices to 3 rows x 4 columns while keeping workbook totals', () => {
  const mini = buildMiniSheetPreview([
    {
      name: 'Lease',
      rows: [
        ['Date', 'Rent', 'Note', 'Status', 'Extra'],
        ['2026-01-01', '168000', 'Tax incl.', 'Verified', 'A'],
        ['2027-01-01', '168000', 'Tax incl.', 'Pending', 'B'],
        ['2028-01-01', '168000', 'Tax incl.', 'Pending', 'C'],
      ],
      totalRows: 42,
      totalColumns: 5,
    },
    { name: 'Params', rows: [], totalRows: 0, totalColumns: 0 },
  ])
  assert.ok(mini)
  assert.deepEqual(mini.sheetNames, ['Lease', 'Params'])
  assert.equal(mini.activeSheet, 'Lease')
  assert.equal(mini.rows.length, 3)
  assert.equal(mini.rows[0]?.length, 4)
  assert.equal(mini.totalRows, 42)
  assert.equal(mini.totalColumns, 5)
})

test('text, html, and docx XML snippet extraction produces clean readable lines', () => {
  const md = buildTextSnippet('# Lease Contract\n\nFirst paragraph line.\n- Bullet item', 'MD')
  assert.equal(md.heading, 'Lease Contract')
  assert.deepEqual(md.lines, ['First paragraph line.', 'Bullet item'])

  const html = buildTextSnippet(stripHtmlForSnippet('<style>.a{}</style><h2>Report Title</h2><p>Revenue &amp; Growth</p>'), 'HTML')
  assert.equal(html.heading, 'Report Title')
  assert.deepEqual(html.lines, ['Revenue & Growth'])

  const docxLines = extractDocxTextFromXml('<w:document><w:body><w:p><w:r><w:t>Contract Heading</w:t></w:r></w:p><w:p><w:r><w:t>Clause &amp; Terms</w:t></w:r></w:p></w:body></w:document>')
  assert.deepEqual(docxLines, ['Contract Heading', 'Clause & Terms'])
})

test('formatFileCardMeta formats single concise summary line', () => {
  assert.equal(
    formatFileCardMeta({
      sizeLabel: '6 KB',
      fileName: 'table.xlsx',
      snippet: { kind: 'sheet', sheetNames: ['S1', 'S2'], activeSheet: 'S1', rows: [['a']], totalRows: 42, totalColumns: 2 },
    }),
    '6 KB · XLSX · 2 sheets · 42 rows',
  )
  assert.equal(
    formatFileCardMeta({
      sizeLabel: '89 KB',
      fileName: 'lease.pdf',
      snippet: { kind: 'doc', badge: 'PDF', heading: 'lease.pdf', lines: [], pageCount: 12 },
    }),
    '89 KB · PDF · 12 pages',
  )
  assert.equal(
    formatFileCardMeta({
      sizeLabel: '6 KB',
      fileName: 'table.xlsx',
      detail: 'Downloading… 50%',
    }),
    'Downloading… 50%',
  )
})

test('serializeSheetToCsv escapes commas and quotes per RFC 4180', () => {
  assert.equal(
    serializeSheetToCsv([['Name', 'Note'], ['Acme, Inc.', 'He said "hi"']]),
    'Name,Note\n"Acme, Inc.","He said ""hi"""',
  )
})
