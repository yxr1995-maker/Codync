import assert from 'node:assert/strict'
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
    ['attachmentViewer:xlsx', 'removed-plugin'],
    ['attachmentViewer:json', 'custom-charts'],
    ['attachmentViewer:pdf', 'custom-pdf'],
  ])
  ;(globalThis as { localStorage?: unknown }).localStorage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => { store.set(k, v) },
  }
  try {
    assert.equal(readAttachmentViewerPreference('xlsx'), null)
    assert.equal(readAttachmentViewerPreference('csv'), null)
    assert.equal(readAttachmentViewerPreference('json'), 'custom-charts')
    assert.equal(readAttachmentViewerPreference('pdf'), 'custom-pdf')
    writeAttachmentViewerPreference('xls', 'removed-plugin')
    assert.equal(store.get('attachmentViewer:xls'), undefined)
  } finally {
    ;(globalThis as { localStorage?: Storage }).localStorage = prev
  }
})

test('message-card detection uses detectMcpAppsUiResource', () => {
  const payload = { _meta: { ui: { resourceUri: 'ui://demo/card' } } }
  assert.equal(detectMcpAppsUiResource(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData({ toolResult: payload }), 'ui://demo/card')
})
