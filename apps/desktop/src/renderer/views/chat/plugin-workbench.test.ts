import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { detectMcpAppsUiResource } from '../../../shared/plugin-slots.ts'
import {
  fileExtOf,
  isTabularPreviewExt,
  mcpResourceFromEntryData,
  readAttachmentViewerPreference,
  shouldFallbackAfterTimeout,
  writeAttachmentViewerPreference,
} from './plugin-workbench.ts'

test('shouldFallbackAfterTimeout mirrors the attachment viewer budget', () => {
  assert.equal(shouldFallbackAfterTimeout(0, 4999, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(0, 5000, 5000), true)
})

test('fileExtOf normalizes extensions', () => {
  assert.equal(fileExtOf('report.CSV'), 'csv')
  assert.equal(fileExtOf('noext'), '')
})

test('isTabularPreviewExt matches csv/tsv/xlsx/xls and ignores viewer prefs for them', () => {
  for (const ext of ['csv', 'tsv', 'xlsx', 'xls', '.XLSX']) {
    assert.equal(isTabularPreviewExt(ext), true)
  }
  for (const ext of ['pdf', 'docx', 'txt', 'html']) {
    assert.equal(isTabularPreviewExt(ext), false)
  }

  const prev = (globalThis as { localStorage?: Storage }).localStorage
  const store = new Map<string, string>([
    ['attachmentViewer:xlsx', 'data-charts'],
    ['attachmentViewer:json', 'data-charts'],
    ['attachmentViewer:pdf', 'custom-pdf'],
  ])
  ;(globalThis as { localStorage?: unknown }).localStorage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => { store.set(k, v) },
  }
  try {
    assert.equal(readAttachmentViewerPreference('xlsx'), null)
    assert.equal(readAttachmentViewerPreference('csv'), null)
    assert.equal(readAttachmentViewerPreference('json'), null)
    assert.equal(readAttachmentViewerPreference('pdf'), 'custom-pdf')
    writeAttachmentViewerPreference('xls', 'data-charts')
    assert.equal(store.get('attachmentViewer:xls'), undefined)
  } finally {
    ;(globalThis as { localStorage?: Storage }).localStorage = prev
  }
})

test('data-charts plugin manifest no longer declares attachmentEditors or attachment-viewer slot', () => {
  const raw = readFileSync(new URL('../../../../../../plugins/data-charts/plugin.json', import.meta.url), 'utf8')
  const manifest = JSON.parse(raw) as {
    slots?: { slot: string }[]
    ui?: { entry?: string; slots?: string[] }
    activationEvents?: string[]
    contributes?: Record<string, unknown>
  }
  assert.equal(manifest.slots?.some((s) => s.slot === 'attachment-viewer'), false)
  assert.equal(manifest.ui?.slots?.includes('attachment-viewer'), false)
  assert.equal(manifest.ui?.entry, 'card.html')
  assert.equal((manifest.activationEvents ?? []).some((e) => e.startsWith('onAttachment:') || e === 'onSlot:attachment-viewer'), false)
  assert.equal(manifest.contributes?.attachmentEditors, undefined)
})

test('message-card detection uses detectMcpAppsUiResource', () => {
  const payload = { _meta: { ui: { resourceUri: 'ui://demo/card' } } }
  assert.equal(detectMcpAppsUiResource(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData({ toolResult: payload }), 'ui://demo/card')
})
