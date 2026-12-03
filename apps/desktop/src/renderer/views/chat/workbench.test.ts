import assert from 'node:assert/strict'
import { test } from 'node:test'
import { shouldFallbackAfterTimeout, toggleWorkbenchMode, type WorkbenchMode } from './workbench.ts'

test('the workbench opens one mode, switches between modes, and closes on its own toggle', () => {
  assert.equal(toggleWorkbenchMode(null, 'details'), 'details')
  assert.equal(toggleWorkbenchMode('preview', 'preview'), null)
  assert.equal(toggleWorkbenchMode('details', 'details'), null)
  assert.equal(toggleWorkbenchMode(null, 'plugin'), 'plugin')
  assert.equal(toggleWorkbenchMode('plugin', 'plugin'), null)
  assert.equal(toggleWorkbenchMode('details', 'plugin'), 'plugin')
})

test('workbench mode includes plugin', () => {
  const modes: WorkbenchMode[] = ['details', 'preview', 'plugin']
  assert.deepEqual(modes, ['details', 'preview', 'plugin'])
})

test('shouldFallbackAfterTimeout waits for the budget', () => {
  assert.equal(shouldFallbackAfterTimeout(1000, 1000, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(1000, 5999, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(1000, 6000, 5000), true)
})
