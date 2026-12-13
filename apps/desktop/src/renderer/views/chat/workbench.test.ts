import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { PANEL_VIEWS } from '../../../shared/panel-layout.ts'
import {
  ARTIFACT_PLUGIN_TAB_ID,
  ARTIFACT_PREVIEW_TAB_ID,
  artifactPreviewTabIcon,
  artifactPreviewTabLabel,
  clampWorkbenchWidth,
  effectiveWorkbenchMode,
  shouldFallbackAfterTimeout,
  toggleWorkbenchMode,
  WORKBENCH_KEYBOARD_STEP,
  WORKBENCH_MAX,
  WORKBENCH_MIN,
  type WorkbenchMode,
} from './workbench.ts'

test('the workbench opens one mode, switches between modes, and closes on its own toggle', () => {
  assert.equal(toggleWorkbenchMode(null, 'details'), 'details')
  assert.equal(toggleWorkbenchMode('preview', 'preview'), null)
  assert.equal(toggleWorkbenchMode('details', 'details'), null)
  assert.equal(toggleWorkbenchMode(null, 'plugin'), 'plugin')
  assert.equal(toggleWorkbenchMode('plugin', 'plugin'), null)
  assert.equal(toggleWorkbenchMode('details', 'plugin'), 'plugin')
})

test('preview panel avoids contradictory error and empty states and surfaces truncated list notices', () => {
  const previewSource = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const menuSource = readFileSync(new URL('./PreviewDocumentMenu.tsx', import.meta.url), 'utf8')
  const previewCss = readFileSync(new URL('./preview-panel.css', import.meta.url), 'utf8')

  assert.match(previewSource, /emptyPreviewBodyState\(/)
  assert.match(previewSource, /useState\(\(\) => initialPreviewFilesLoading\(\{\s*attachment,\s*initialPath\s*\}\)\)/)
  assert.match(previewSource, /filesTruncated/)
  assert.match(previewSource, /preview-picker-notice/)
  assert.match(previewSource, /Showing first \{count\} previewable files\./)
  assert.match(previewSource, /emptyBody === 'empty' \? \(\s*<div className="preview-empty">\{tr\('No previewable files in this workspace'\)\}<\/div>/)
  assert.match(menuSource, /result\.truncated/)
  assert.match(menuSource, /sanitizePreviewError/)
  const noticeRule = previewCss.match(/\.preview-picker-notice\s*\{([^}]*)\}/)?.[1]
  assert.ok(noticeRule, '.preview-picker-notice rule expected')
  assert.doesNotMatch(noticeRule, /margin(?:-[a-z]+)?\s*:[^;]*-\d/)
  const spacingDecls = noticeRule.match(/\b(?:margin|margin-[a-z]+|padding|padding-[a-z]+|gap)\s*:[^;]*/g) ?? []
  assert.ok(spacingDecls.some((decl) => /^margin\b/.test(decl)), 'notice margin declaration expected')
  assert.ok(spacingDecls.some((decl) => /^padding\b/.test(decl)), 'notice padding declaration expected')
  const allowedGridPx = new Set([0, 2, 4, 8, 12, 16, 24, 32])
  for (const decl of spacingDecls) {
    for (const px of decl.match(/\b\d+px\b/g) ?? []) {
      assert.equal(allowedGridPx.has(Number.parseInt(px, 10)), true, `out-of-grid spacing in .preview-picker-notice: ${decl}`)
    }
  }
  assert.match(noticeRule, /margin:\s*0 0 8px;/)
  assert.match(noticeRule, /padding:\s*8px 12px;/)
  assert.match(previewCss, /\.preview-empty\s*\{\s*padding:\s*16px 0;/)
  assert.match(previewCss, /\.preview-error-strip\s*\+\s*\.preview-scroll:not\(\.preview-scroll-stage\)\s*\{/)
})

test('workbench mode includes plugin and visual', () => {
  const modes: WorkbenchMode[] = ['details', 'preview', 'plugin', 'visual']
  assert.deepEqual(modes, ['details', 'preview', 'plugin', 'visual'])
})

test('a rebuilt chat cannot show an empty plugin, visual or preview pane', () => {
  const backed = { hasPreviewDocuments: true, hasPluginTarget: true, hasVisualTarget: true }
  assert.equal(effectiveWorkbenchMode('plugin', { ...backed, hasPluginTarget: false }), null)
  assert.equal(effectiveWorkbenchMode('visual', { ...backed, hasVisualTarget: false }), null)
  assert.equal(effectiveWorkbenchMode('preview', { ...backed, hasPreviewDocuments: false }), null)
  assert.equal(effectiveWorkbenchMode('details', backed), 'details')
  assert.equal(effectiveWorkbenchMode(null, backed), null)
  assert.equal(effectiveWorkbenchMode('plugin', backed), 'plugin')
  assert.equal(effectiveWorkbenchMode('visual', backed), 'visual')
  assert.equal(effectiveWorkbenchMode('preview', backed), 'preview')

  const chat = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  assert.match(chat, /const panelOpen = effectiveWorkbenchMode !== null/)
  assert.match(chat, /mode={effectiveWorkbenchMode}/)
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

test('clampWorkbenchWidth strictly enforces 420-760px bounds', () => {
  assert.equal(WORKBENCH_MIN, 420)
  assert.equal(WORKBENCH_MAX, 760)
  assert.equal(WORKBENCH_KEYBOARD_STEP, 24)
  assert.deepEqual(clampWorkbenchWidth(200), { limit: 760, width: 420 })
  assert.deepEqual(clampWorkbenchWidth(400), { limit: 760, width: 420 })
  assert.deepEqual(clampWorkbenchWidth(560), { limit: 760, width: 560 })
  assert.deepEqual(clampWorkbenchWidth(980), { limit: 760, width: 760 })
  assert.deepEqual(clampWorkbenchWidth(700, 610), { limit: 610, width: 610 })
  assert.deepEqual(clampWorkbenchWidth(500, 380), { limit: 420, width: 420 })
})

test('temporary Artifact Tab helpers keep PANEL_VIEWS untouched and resolve labels/icons', () => {
  const ids: string[] = PANEL_VIEWS.map((v) => v.id)
  assert.equal(ids.includes('preview'), true)
  assert.equal(ids.includes(ARTIFACT_PREVIEW_TAB_ID), false)
  assert.equal(ids.includes(ARTIFACT_PLUGIN_TAB_ID), false)

  assert.equal(artifactPreviewTabLabel('reports/q4-budget.xlsx', null, null), 'q4-budget.xlsx')
  assert.equal(
    artifactPreviewTabLabel(null, { botId: 'b1', uploadId: 'u1', name: 'lease.docx', entryId: 'e1' }, null),
    'lease.docx',
  )
  assert.equal(artifactPreviewTabIcon('table.xls'), 'tablecells')
  assert.equal(artifactPreviewTabIcon('data.csv'), 'tablecells')
  assert.equal(artifactPreviewTabIcon('report.html'), 'globe')
  assert.equal(artifactPreviewTabIcon('lease.docx'), 'doc.text')
})

test('a plain workspace preview link switches an already open pane through initialPath', () => {
  const previewSource = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const effect = previewSource.match(/useEffect\(\(\) => \{\s*if \(!initialPath\) return\s*setFocused\(null\)\s*setActivePath\(initialPath\)\s*\}, \[initialPath\]\)/)
  assert.ok(effect, 'initialPath must resynchronize activePath when the panel is already mounted')
  assert.match(effect![0], /\[initialPath\]/)
})

test('UI-1 removes preview-tabs-row and Plugin view bar while keeping PreviewPanel inside PanelPane without duplicate close', () => {
  const chatSource = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  const previewSource = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const pluginSource = readFileSync(new URL('./PluginWorkbenchPanel.tsx', import.meta.url), 'utf8')
  const paneSource = readFileSync(new URL('./PanelPane.tsx', import.meta.url), 'utf8')
  const rightSource = readFileSync(new URL('./RightWorkbenchPane.tsx', import.meta.url), 'utf8')

  assert.doesNotMatch(previewSource, /preview-tabs-row|preview-gallery-toggle/)
  assert.doesNotMatch(pluginSource, /plugin-workbench-bar|Plugin view|plugin-workbench-viewer/)
  assert.match(chatSource, /renderTempPanelPane\(/)
  assert.match(chatSource, /isTabularPreviewExt\(ext\)/)
  const previewMatch = chatSource.match(/<PreviewPanel[\s\S]*?\/>/)
  assert.ok(previewMatch, 'PreviewPanel JSX expected')
  assert.doesNotMatch(previewMatch[0], /\bonClose=/)
  assert.match(chatSource, /const openPreviewTab = useCallback/)
  assert.match(chatSource, /workbench\.openTab\(botId, tab\)/)
  assert.match(paneSource, /choices = views\.filter\(\(v\) => v\.key\)/)
  assert.match(rightSource, /WORKBENCH_MIN/)
  assert.match(rightSource, /WORKBENCH_KEYBOARD_STEP/)
})

test('preview is a DetailsPanel tab entry for normal chats and a mode fallback for groups and plugins', () => {
  const chatSource = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  const detailsSource = readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8')
  const layoutSource = readFileSync(new URL('../../../shared/panel-layout.ts', import.meta.url), 'utf8')
  const previewSource = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const barSource = readFileSync(new URL('./PanelBarButtons.tsx', import.meta.url), 'utf8')

  assert.match(chatSource, /const group = !!bot && isGroup\(bot\)/)
  assert.match(chatSource, /const openPreviewTab = useCallback\(\(document\?: PreviewDocument[\s\S]*?workbench\.showInTab\(botId, tab, document, focus\)[\s\S]*?showPanelView\(botId, tab\)/)
  assert.match(chatSource, /setWorkbenchMode\('preview'\)\s*\} else openPreviewTab\(document, /)
  assert.match(chatSource, /openPreview=\{openPreviewPath\}/)
  assert.match(chatSource, /openAttachmentPreview=\{openAttachment\}/)
  assert.match(chatSource, /onUseNativePreview=\{\(\) => \{[\s\S]*?openNativeAttachment\(pluginTarget\.attachment\)/)
  assert.match(detailsSource, /multi === 'preview' \? \(\s*<PreviewPanel/)
  assert.match(detailsSource, /usePreviewWorkbench\(\)/)
  assert.match(detailsSource, /previewTabView\(v, preview\.documentOfTab\(botId, v\.id\)\)/)
  assert.match(detailsSource, /nextSharedLayout\(base, effective\)/, 'preview tabs are never written to the persisted layout')
  assert.match(layoutSource, /storedPanelLayout/, 'nextSharedLayout strips preview tabs via storedPanelLayout')
  assert.match(detailsSource, /preview\.tabOfDocument\(botId, document\.id\)/, 'choosing an already open file focuses its tab')
  assert.match(detailsSource, /closeView\(showView\(layout, existing\), at, pane\.shown!\)/, 'choosing an already open file closes the empty tab')
  assert.match(barSource, /const detailsOpen = open && \(mode === null \|\| mode === 'details'\)/, 'details buttons follow the panel mode only')
  assert.match(barSource, /mode !== 'plugin' && mode !== 'visual'/, 'maximize stays available in group preview mode')
  assert.match(barSource, /selected=\{open && \(mode === 'details' \|\| mode === null\)\}/, 'details is selected in details mode, not in preview mode')
  const detailsPreview = detailsSource.match(/<PreviewPanel[\s\S]*?\/>/)
  assert.ok(detailsPreview, 'embedded PreviewPanel JSX expected')
  assert.doesNotMatch(detailsPreview[0], /\bonClose=/)
  assert.match(previewSource, /if \(!initialPath\) return\s*setFocused\(null\)\s*setActivePath\(initialPath\)/)
  assert.match(previewSource, /preview-file-picker/, 'an empty preview tab offers the workspace file list')
  assert.doesNotMatch(previewSource, /onSelectFile\(result\.files\[0\]/, 'it does not silently pick the first file')
  assert.doesNotMatch(barSource, /usePref\(prefs\.panelLayout\)/, 'panel bar does not read the global layout')
})

test('the panel bar keeps preview mode as a drawer with maximize, without plugin or visual spillover', () => {
  const barSource = readFileSync(new URL('./PanelBarButtons.tsx', import.meta.url), 'utf8')
  assert.match(barSource, /const detailsOpen = open && \(mode === null \|\| mode === 'details'\)/)
  assert.match(barSource, /open && maximize && mode !== 'plugin' && mode !== 'visual'/)
  assert.match(barSource, /selected=\{open && \(mode === 'details' \|\| mode === null\)\}/)
  assert.doesNotMatch(barSource, /multiView|previewTabs|previewShown|panelLayout|usePref/)
})
