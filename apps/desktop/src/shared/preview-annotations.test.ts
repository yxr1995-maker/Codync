import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  addAnnotation,
  anchorHref,
  annotationLocation,
  annotationMarkdown,
  buildAnnotationReflow,
  decodeWireAnchor,
  draftWithAnnotations,
  encodeAnchorForWire,
  parsePreviewAnchor,
  rectPtToPercent,
  rectPxToPt,
  unionPtRects,
  type PreviewAnnotation,
  type PreviewVisualAnchor,
} from './preview-annotations.ts'

const lineNote = {
  id: 'a1',
  fileId: '发布复盘.md',
  fileName: '发布复盘.md',
  relativePath: '发布复盘.md',
  anchor: { line: 12, excerpt: '二、下周动作' },
  body: '补上具体数字。',
} as const

test('a batch of annotations enters the composer without sending anything', () => {
  const draft = draftWithAnnotations('先记下来', [lineNote])
  assert.match(draft, /^\s*先记下来/)
  assert.match(draft, /发布复盘\.md/)
  assert.match(draft, /第 12 行/)
  assert.match(draft, /补上具体数字/)
  assert.deepEqual(addAnnotation([], lineNote), [lineNote])
})

test('line, cell and page anchors round-trip from a chat message into a file location', () => {
  const cell = {
    ...lineNote,
    id: 'a2',
    anchor: { sheet: '渠道数据', row: 3, column: 4, header: '成交', value: '214' },
  }
  const page = { ...lineNote, id: 'a3', anchor: { page: 2, excerpt: '预算审批' } }
  for (const annotation of [lineNote, cell, page]) {
    assert.deepEqual(parsePreviewAnchor(anchorHref(annotation)), {
      relativePath: annotation.relativePath,
      ...(annotation === lineNote ? { line: 12 } : {}),
      ...(annotation === cell ? { sheet: '渠道数据', row: 3, column: 4 } : {}),
      ...(annotation === page ? { page: 2 } : {}),
    })
  }
  assert.equal(parsePreviewAnchor('https://example.com'), null)
})

test('a cell note keeps its sheet, header and original value in the chat draft', () => {
  const cell = {
    ...lineNote,
    anchor: { sheet: '渠道数据', row: 3, column: 4, header: '成交', value: '214' },
  }
  const draft = draftWithAnnotations('', [cell])
  assert.match(draft, /渠道数据!3 行 4 列/)
  assert.match(draft, /表头 成交，原值 214/)
  assert.match(draft, /codync-preview:/)
})

test('physical pt coordinates convert cleanly across zoom scales without drift', () => {
  const pagePt = { width: 595, height: 842 }
  // Same logical rectangle rendered at 100% (793.33x1122.67) and 150% (1190x1684)
  const ptAt100 = rectPxToPt({ x: 100, y: 200, width: 150, height: 24 }, { width: 793.3333, height: 1122.6667 }, pagePt)
  const ptAt150 = rectPxToPt({ x: 150, y: 300, width: 225, height: 36 }, { width: 1190, height: 1684 }, pagePt)
  assert.deepEqual(ptAt100, ptAt150)

  const pct = rectPtToPercent(ptAt100, pagePt)
  assert.ok(Math.abs(pct.leftPct - (100 / 793.3333) * 100) < 0.05)
  assert.ok(Math.abs(pct.topPct - (200 / 1122.6667) * 100) < 0.05)

  const union = unionPtRects([
    { x: 40, y: 100, width: 120, height: 14 },
    { x: 60, y: 116, width: 140, height: 14 },
  ])
  assert.deepEqual(union, { x: 40, y: 100, width: 160, height: 30 })
})

test('page pt-rect anchors and memory PNG screenshots round-trip into chat reflow without mutating files', () => {
  const note: PreviewAnnotation = {
    id: 'p1',
    fileId: '合同.pdf',
    fileName: '合同.pdf',
    relativePath: '合同.pdf',
    anchor: {
      page: 3,
      excerpt: '甲方应于每月 5 日前支付租金',
      selectedText: '甲方应于每月 5 日前支付租金',
      nearbyText: '第二条 租金及支付方式：甲方应于每月 5 日前支付租金，逾期按日万分之五计息。',
      pageWidthPt: 595,
      pageHeightPt: 842,
      selectionRectsPt: [{ x: 72, y: 240, width: 220, height: 14 }],
    },
    body: '改为每月 10 日前支付',
    screenshotPng: {
      mimeType: 'image/png',
      name: '合同-p3-1.png',
      dataBase64: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
      width: 260,
      height: 60,
    },
  }
  const href = anchorHref(note)
  const parsed = parsePreviewAnchor(href)
  assert.deepEqual(parsed, {
    relativePath: '合同.pdf',
    page: 3,
    selectionRectsPt: [{ x: 72, y: 240, width: 220, height: 14 }],
  })

  const reflow = buildAnnotationReflow('', [note])
  assert.match(reflow.text, /第 3 页/)
  assert.match(reflow.text, /甲方应于每月 5 日前支付租金/)
  assert.match(reflow.text, /邻近上下文/)
  assert.match(reflow.text, /附图 #1: 合同-p3-1\.png/)
  assert.equal(reflow.attachments.length, 1)
  assert.deepEqual(reflow.attachments[0], {
    name: '合同-p3-1.png',
    mimeType: 'image/png',
    dataBase64: note.screenshotPng!.dataBase64,
  })
})

test('parsePreviewAnchor returns null instead of throwing on malformed percent-encoding', () => {
  assert.equal(parsePreviewAnchor('codync-preview:%E7%A7...?line=1'), null)
})

test('visual and chart anchors round-trip through href, markdown, and wire KV encoding', () => {
  const kinds: PreviewVisualAnchor[] = [
    { visual: 'compare', target: 'cell:0:1', label: 'Postgres · Latency', excerpt: 'Latency (Postgres): 2 ms' },
    { visual: 'diagram', target: 'node:step-2', label: 'Validate Token', excerpt: 'Validate Token — Checks JWT exp' },
    { visual: 'metrics', target: 'stat:0', label: 'Build Pass Rate', excerpt: 'Build Pass Rate: 99.4%' },
    { visual: 'pick', target: 'option:canary', label: 'Canary 10%', excerpt: 'Canary 10% — Safe rollout' },
    { visual: 'chart', target: 'chart', label: 'revenue-dashboard.html', excerpt: 'revenue-dashboard.html' },
    { visual: 'image', target: 'image', label: 'arch.png', excerpt: 'arch.png' },
  ]

  for (const anchor of kinds) {
    const note: PreviewAnnotation = {
      id: `v-${anchor.visual}`,
      fileId: `bot-1:${anchor.visual}`,
      fileName: 'Architecture Overview',
      relativePath: `bot-1:${anchor.visual}`,
      anchor,
      body: 'Update threshold here.',
    }
    assert.equal(annotationLocation(note), anchor.label)
    const md = annotationMarkdown(note, 0)
    assert.match(md, /codync-preview:/)
    assert.match(md, /Update threshold here\./)
    if (anchor.excerpt === anchor.label) {
      assert.doesNotMatch(md, new RegExp(`「${anchor.label}」`))
    }

    const parsed = parsePreviewAnchor(anchorHref(note))
    assert.deepEqual(parsed, {
      relativePath: note.relativePath,
      visual: anchor.visual,
      target: anchor.target,
      label: anchor.label,
    })

    // Simulate host validate_annotation_anchor whitelist: quote, header, excerpt only.
    const wire = encodeAnchorForWire(anchor)
    const hostFiltered = {
      quote: wire.quote,
      header: wire.header,
      excerpt: wire.excerpt,
    }
    assert.deepEqual(decodeWireAnchor(hostFiltered), anchor)
  }
})

test('decodeWireAnchor prioritizes page, line, and sheet anchors over quote values starting with visual:', () => {
  assert.deepEqual(
    decodeWireAnchor({ page: 4, quote: 'visual: foo', excerpt: 'visual: foo' }),
    { page: 4, excerpt: 'visual: foo' },
  )
  assert.deepEqual(
    decodeWireAnchor({ page: 2, quote: 'visual:compare:col:0', header: 'Compare', excerpt: 'visual:compare:col:0' }),
    { page: 2, excerpt: 'visual:compare:col:0' },
  )
  assert.deepEqual(
    decodeWireAnchor({ line: 9, quote: 'visual:diagram:node:a', excerpt: 'visual:diagram:node:a' }),
    { line: 9, excerpt: 'visual:diagram:node:a' },
  )
  assert.deepEqual(
    decodeWireAnchor({
      sheet: 'Summary',
      row: 2,
      column: 3,
      header: 'Notes',
      value: 'visual: foo',
      quote: 'visual:metrics:stat:0',
    }),
    { sheet: 'Summary', row: 2, column: 3, header: 'Notes', value: 'visual: foo' },
  )
})

test('annotationLocation localizes line, cell, page, and visual fallback labels by app language', () => {
  const cellNote: PreviewAnnotation = {
    ...lineNote,
    id: 'a-cell',
    anchor: { sheet: 'Sheet1', row: 3, column: 4, header: 'Total', value: '100' },
  }
  const pageNote: PreviewAnnotation = {
    ...lineNote,
    id: 'a-page',
    anchor: { page: 5, excerpt: 'Clause 5' },
  }
  const chartFallbackNote: PreviewAnnotation = {
    ...lineNote,
    id: 'a-chart',
    anchor: { visual: 'chart', target: 'chart', label: '', excerpt: '' },
  }

  assert.equal(annotationLocation(lineNote), 'Line 12')
  assert.equal(annotationLocation(lineNote, 'en', 'zh-CN'), 'Line 12')
  assert.equal(annotationLocation(lineNote, 'zh', 'en-US'), '第 12 行')
  assert.equal(annotationLocation(lineNote, 'system', 'zh-CN'), '第 12 行')
  assert.equal(annotationLocation(lineNote, 'system', 'en-US'), 'Line 12')
  assert.equal(annotationLocation(lineNote, 'de', 'en-US'), 'Zeile 12')

  assert.equal(annotationLocation(cellNote, 'en'), 'Sheet1!Row 3 Col 4')
  assert.equal(annotationLocation(cellNote, 'zh'), 'Sheet1!3 行 4 列')

  assert.equal(annotationLocation(pageNote, 'en'), 'Page 5')
  assert.equal(annotationLocation(pageNote, 'zh'), '第 5 页')
  assert.equal(annotationLocation(pageNote, 'zh-Hant'), '第 5 頁')

  assert.equal(annotationLocation(chartFallbackNote, 'en'), 'Chart')
  assert.equal(annotationLocation(chartFallbackNote, 'zh'), '图表')
})

test('parsePreviewAnchor parses paragraph and query source anchors cleanly', () => {
  assert.deepEqual(
    parsePreviewAnchor('codync-preview:contracts%2Fmsa.docx?para=5&q=indemnity%20cap'),
    {
      relativePath: 'contracts/msa.docx',
      paragraph: 5,
      query: 'indemnity cap',
    },
  )
})
