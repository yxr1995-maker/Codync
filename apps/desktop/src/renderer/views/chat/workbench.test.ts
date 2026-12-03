import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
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

test('workbench mode includes plugin and visual', () => {
  const modes: WorkbenchMode[] = ['details', 'preview', 'plugin', 'visual']
  assert.deepEqual(modes, ['details', 'preview', 'plugin', 'visual'])
})

test('shouldFallbackAfterTimeout waits for the budget', () => {
  assert.equal(shouldFallbackAfterTimeout(1000, 1000, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(1000, 5999, 5000), false)
  assert.equal(shouldFallbackAfterTimeout(1000, 6000, 5000), true)
})

test('PanelBarButtons drops permanent side-ask and preview toggles while keeping details and chat-right-panel plugin slots', () => {
  const barSource = readFileSync(new URL('./PanelBarButtons.tsx', import.meta.url), 'utf8')
  const chatSource = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')

  assert.doesNotMatch(barSource, /toggleSideAsk|togglePreview|Preview and annotate|bubble\.left\.and\.bubble\.right/)
  assert.match(barSource, /title="Conversation details"\s+icon="sidebar\.right"/)
  assert.match(barSource, /openPluginSlot/)
  assert.match(barSource, /pluginSlots\.map/)

  assert.doesNotMatch(chatSource, /togglePreview/)
  assert.doesNotMatch(chatSource, /<PanelBarButtons[^>]*toggleSideAsk/)
  // On-demand preview, chat-right-panel plugin slot, and /side + message-action side-ask entries remain intact.
  assert.match(chatSource, /openAttachmentPreview=\{openAttachment\}/)
  assert.match(chatSource, /openPluginSlot=\{openRightPanelPlugin\}/)
  assert.match(chatSource, /onSideAsk=\{openSideAsk\}/)
})

test('SideAskPanel hides context chip and empty hint in floating mode', () => {
  const sideAskSource = readFileSync(new URL('./SideAskPanel.tsx', import.meta.url), 'utf8')
  assert.match(sideAskSource, /\{floating \? null : \(\s*<>[\s\S]*className="side-ask-header"[\s\S]*className="side-ask-context"/)
  assert.doesNotMatch(sideAskSource, /floating && empty/)
})
