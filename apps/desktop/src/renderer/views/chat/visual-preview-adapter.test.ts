import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { Entry } from '../../../shared/models.ts'
import {
  annotationLocation,
  decodeWireAnchor,
  encodeAnchorForWire,
  parsePreviewAnchor,
  anchorHref,
  type PreviewAnnotation,
} from '../../../shared/preview-annotations.ts'
import type {
  VisualCompareCard,
  VisualDiagramCard,
  VisualMetricsCard,
  VisualPickCard,
} from '../../../shared/visuals.ts'
import {
  compareCellAnchor,
  compareColumnAnchor,
  compareRowAnchor,
  countVisualTargetAnnotations,
  diagramNodeAnchor,
  htmlChartAnchor,
  imagePreviewAnchor,
  MAX_WIRE_FILE_NAME_CHARS,
  MAX_WIRE_RELATIVE_PATH_BYTES,
  metricItemAnchor,
  metricStatAnchor,
  pickOptionAnchor,
  sanitizeAnnotationFileName,
  sanitizeAnnotationRelativePath,
  findVisualCardInEntries,
  visualCardFileId,
  visualCardTypeLabelKey,
  visualCardWholeAnchor,
} from './visual-preview-adapter.ts'

const compareCard: VisualCompareCard = {
  version: 1,
  type: 'compare',
  title: 'SQL Engines',
  verdict: 'Postgres fits better',
  columns: [
    { label: 'Postgres', sub: 'v16' },
    { label: 'SQLite', sub: 'v3' },
  ],
  rows: [{ label: 'Latency', values: ['2 ms', '1 ms'], best: 1 }],
}

const diagramCard: VisualDiagramCard = {
  version: 1,
  type: 'diagram',
  title: 'Auth Flow',
  nodes: [
    { id: 'login', label: 'Login', detail: 'Verify password' },
    { id: 'issue', label: 'Issue JWT' },
  ],
  edges: [{ from: 'login', to: 'issue' }],
}

const metricsCard: VisualMetricsCard = {
  version: 1,
  type: 'metrics',
  title: 'CI Health',
  stats: [{ label: 'Tests', value: '998', sub: '100%' }],
  items: [{ label: 'Branch', value: 'main' }],
}

const pickCard: VisualPickCard = {
  version: 1,
  type: 'pick',
  title: 'Deploy Strategy',
  options: [
    { id: 'canary', label: 'Canary', sub: '10% traffic' },
    { id: 'blue', label: 'Blue/Green' },
  ],
}

test('visual-preview-adapter creates structured target anchors without raw markup', () => {
  const anchors = [
    visualCardWholeAnchor(compareCard),
    compareColumnAnchor(compareCard, 0),
    compareRowAnchor(compareCard, 0),
    compareCellAnchor(compareCard, 0, 1),
    diagramNodeAnchor(diagramCard, 'login'),
    metricStatAnchor(metricsCard, 0),
    metricItemAnchor(metricsCard, 0),
    pickOptionAnchor(pickCard, 'canary'),
    htmlChartAnchor('chart.html', 'Q4 Revenue', 'Q4 Revenue: +18%'),
    imagePreviewAnchor('diagram.png'),
  ]

  for (const anchor of anchors) {
    assert.doesNotMatch(JSON.stringify(anchor), /<svg|<html|dangerouslySetInnerHTML/)
    const fileId = visualCardFileId('bot-1', compareCard)
    const note: PreviewAnnotation = {
      id: `n-${anchor.target}`,
      fileId,
      fileName: compareCard.title,
      relativePath: fileId,
      anchor,
      body: 'Check value',
    }
    assert.ok(annotationLocation(note).length > 0)
    assert.deepEqual(decodeWireAnchor(encodeAnchorForWire(anchor)), anchor)
    const parsed = parsePreviewAnchor(anchorHref(note))
    assert.equal(parsed?.visual, anchor.visual)
    assert.equal(parsed?.target, anchor.target)
  }

  assert.equal(visualCardTypeLabelKey('compare'), 'Compare')
  assert.equal(visualCardTypeLabelKey('diagram'), 'Diagram')
  assert.equal(visualCardTypeLabelKey('metrics'), 'Metrics')
  assert.equal(visualCardTypeLabelKey('pick'), 'Pick')
})

test('countVisualTargetAnnotations and findVisualCardInEntries resolve element counts and card targets', () => {
  const fileId = visualCardFileId('bot-1', diagramCard)
  const annotations: PreviewAnnotation[] = [
    {
      id: '1',
      fileId,
      fileName: diagramCard.title,
      relativePath: fileId,
      anchor: diagramNodeAnchor(diagramCard, 'login'),
      body: 'Add rate limit',
    },
    {
      id: '2',
      fileId,
      fileName: diagramCard.title,
      relativePath: fileId,
      anchor: diagramNodeAnchor(diagramCard, 'login'),
      body: 'Also log failures',
    },
    {
      id: '3',
      fileId,
      fileName: diagramCard.title,
      relativePath: fileId,
      anchor: visualCardWholeAnchor(diagramCard),
      body: 'Rename title',
    },
  ]

  const counts = countVisualTargetAnnotations(annotations)
  assert.equal(counts.get('node:login'), 2)
  assert.equal(counts.get('card'), 1)

  const entries: Entry[] = [
    {
      id: 'e1',
      seq: 1,
      botId: 'bot-1',
      rev: 1,
      kind: 'agent',
      turn: 1,
      createdAt: 100,
      updatedAt: 100,
      data: { visuals: [compareCard, diagramCard] },
    },
  ]
  const found = findVisualCardInEntries(entries, 'bot-1', fileId)
  assert.equal(found?.entryId, 'e1')
  assert.equal(found?.index, 1)
  assert.equal(found?.card.title, 'Auth Flow')
})

test('VisualCard, PreviewPanel, ChatView, and DetailsPanel connect visual/chart preview & annotation cleanly', () => {
  const visualCardSrc = readFileSync(new URL('./VisualCard.tsx', import.meta.url), 'utf8')
  const previewPanelSrc = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const chatViewSrc = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  const detailsSrc = readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8')

  assert.match(visualCardSrc, /onAnnotateTarget\?:/)
  assert.match(visualCardSrc, /data-visual-target=/)
  assert.match(previewPanelSrc, /renderVisual = \(\) =>/)
  assert.match(previewPanelSrc, /renderImage = \(\) =>/)
  assert.match(previewPanelSrc, /tr\('Annotate chart'\)/)
  assert.match(previewPanelSrc, /addPendingReviewNotes\(botId, withShots\)/)
  assert.match(chatViewSrc, /visualDocumentId\(botId, entryId, index\)/)
  assert.match(chatViewSrc, /findVisualCardInEntries/)
  assert.match(chatViewSrc, /findChatPreviewAttachment/)
  assert.match(chatViewSrc, /openNativeAttachment\(attachment, anchor\)/)
  assert.match(previewPanelSrc, /highlightedVisualTarget/)
  assert.match(previewPanelSrc, /clearTimeout/)
  assert.match(previewPanelSrc, /sanitizeAnnotationFileName/)
  assert.match(previewPanelSrc, /sanitizeAnnotationRelativePath/)
  assert.match(detailsSrc, /visual=\{shownPreview\?\.visual \?\? null\}/)
})

test('visualCardFileId, sanitizeAnnotationFileName, and sanitizeAnnotationRelativePath satisfy host bridge.rs bounds', () => {
  const dottedCard: VisualMetricsCard = {
    version: 1,
    type: 'metrics',
    title: 'v1..v2',
    stats: [{ label: 'Latency', value: '12 ms' }],
  }
  const dottedId = visualCardFileId('bot-1', dottedCard)
  assert.match(dottedId, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.ok(dottedId.startsWith('b64:'))
  assert.equal(dottedId.includes('..'), false)
  assert.equal(sanitizeAnnotationRelativePath(dottedId, dottedId), dottedId)
  assert.equal(sanitizeAnnotationFileName(dottedCard.title, dottedId), 'v1..v2')

  const dottedEntries: Entry[] = [
    {
      id: 'e-dot',
      seq: 2,
      botId: 'bot-1',
      rev: 1,
      kind: 'agent',
      turn: 2,
      createdAt: 200,
      updatedAt: 200,
      data: { visuals: [dottedCard] },
    },
  ]
  const resolved = findVisualCardInEntries(dottedEntries, 'bot-1', dottedId)
  assert.equal(resolved?.card.title, 'v1..v2')

  const longTitle = `v1..v2-${'图'.repeat(300)}`
  const longCard: VisualMetricsCard = {
    version: 1,
    type: 'metrics',
    title: longTitle,
    stats: [{ label: 'Count', value: '42' }],
  }
  const longId = visualCardFileId('bot-1', longCard)
  const longName = sanitizeAnnotationFileName(longTitle, longId)
  const longRel = sanitizeAnnotationRelativePath(longTitle, longId)
  assert.match(longId, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.equal(longId.includes('..'), false)
  assert.equal([...longName].length, MAX_WIRE_FILE_NAME_CHARS)
  assert.equal(longRel, longId)
  assert.equal(longRel.includes('..'), false)
  assert.ok(new TextEncoder().encode(longRel).byteLength <= MAX_WIRE_RELATIVE_PATH_BYTES)

  const asciiLongTitle = 'a'.repeat(300)
  const asciiId = visualCardFileId('bot-1', { type: 'compare', title: asciiLongTitle })
  const asciiName = sanitizeAnnotationFileName(`${asciiLongTitle}\u0000\u001f`, asciiId)
  assert.match(asciiId, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.equal([...asciiName].length, MAX_WIRE_FILE_NAME_CHARS)
  assert.equal(asciiName.includes('\u0000'), false)

  assert.equal(sanitizeAnnotationRelativePath('../escape.md', dottedId), dottedId)
  assert.equal(sanitizeAnnotationRelativePath('bad\0path.md', dottedId), dottedId)
  assert.equal(sanitizeAnnotationRelativePath('汉'.repeat(200), dottedId), dottedId)
})
