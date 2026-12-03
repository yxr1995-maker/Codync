import assert from 'node:assert/strict'
import { test } from 'node:test'
import { detectMcpAppsUiResource } from '../../../shared/plugin-slots.ts'
import { fileExtOf, mcpResourceFromEntryData, shouldFallbackAfterTimeout } from './plugin-workbench.ts'

test('shouldFallbackAfterTimeout mirrors the attachment viewer budget', () => {
  assert.equal(shouldFallbackAfterTimeout(0, 4999, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(0, 5000, 5000), true)
})

test('fileExtOf normalizes extensions', () => {
  assert.equal(fileExtOf('report.CSV'), 'csv')
  assert.equal(fileExtOf('noext'), '')
})

test('message-card detection uses detectMcpAppsUiResource', () => {
  const payload = { _meta: { ui: { resourceUri: 'ui://demo/card' } } }
  assert.equal(detectMcpAppsUiResource(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData(payload), 'ui://demo/card')
  assert.equal(mcpResourceFromEntryData({ toolResult: payload }), 'ui://demo/card')
})
