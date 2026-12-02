import assert from 'node:assert/strict'
import { test } from 'node:test'
import { toggleWorkbenchMode } from './workbench.ts'

test('the workbench opens one mode, switches between modes, and closes on its own toggle', () => {
  assert.equal(toggleWorkbenchMode(null, 'details'), 'details')
  assert.equal(toggleWorkbenchMode('details', 'side-ask'), 'side-ask')
  assert.equal(toggleWorkbenchMode('side-ask', 'preview'), 'preview')
  assert.equal(toggleWorkbenchMode('preview', 'preview'), null)
  assert.equal(toggleWorkbenchMode('side-ask', 'details'), 'details')
  assert.equal(toggleWorkbenchMode('side-ask', 'side-ask'), null)
  assert.equal(toggleWorkbenchMode('details', 'details'), null)
})
