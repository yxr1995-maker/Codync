import assert from 'node:assert/strict'
import { test } from 'node:test'
import { readFileSync } from 'node:fs'
import {
  PreviewWorkbench,
  attachmentDocumentId,
  newPreviewTab,
  workspaceDocumentId,
  type PreviewDocument,
} from './preview-workbench.ts'
import type { AttachmentPreviewTarget } from '../../../shared/preview.ts'
import { closeView, DEFAULT_PANEL, showView, storedPanelLayout, type PanelLayout } from '../../../shared/panel-layout.ts'

const attachment: AttachmentPreviewTarget = {
  botId: 'bot-1',
  uploadId: 'upload-1',
  name: 'lease.docx',
}

function documentAt(path: string, attachment?: AttachmentPreviewTarget): PreviewDocument {
  return attachment
    ? { id: attachmentDocumentId('bot-1', attachment), source: 'attachment', path: attachment.name, attachment }
    : { id: workspaceDocumentId('bot-1', path), source: 'workspace', path }
}

test('opening a second document adds a tab and shows it without closing the first', () => {
  const workbench = new PreviewWorkbench()

  const first = workbench.openDocument('bot-1', documentAt('reports/q4.pdf'))
  const second = workbench.openDocument('bot-1', documentAt('src/notes.md'))

  assert.equal(workbench.documentsFor('bot-1').length, 2)
  assert.equal(workbench.activeDocument('bot-1')?.id, second.id)
  assert.equal(workbench.activeDocument('bot-1')?.path, 'src/notes.md')
  assert.equal(workbench.documentsFor('bot-1').find((document) => document.id === first.id)?.path, 'reports/q4.pdf')
})

test('clicking an open document re-shows its tab without opening a second one', () => {
  const workbench = new PreviewWorkbench()
  workbench.openDocument('bot-1', documentAt('a.md'))
  workbench.openDocument('bot-1', documentAt('b.md'))

  const first = workbench.documentsFor('bot-1')[0]!
  workbench.activateDocument('bot-1', first.id)

  assert.equal(workbench.documentsFor('bot-1').length, 2)
  assert.equal(workbench.activeDocument('bot-1')?.id, first.id)
})

test('reopening a document with an anchor updates that tab, its focus and the active tab', () => {
  const workbench = new PreviewWorkbench()
  workbench.openDocument('bot-1', documentAt('reports/budget.xlsx'))
  workbench.openDocument('bot-1', documentAt('src/notes.md'))
  const budget = documentAt('reports/budget.xlsx', undefined)

  workbench.openDocument('bot-1', budget, {
    relativePath: 'reports/budget.xlsx',
    sheet: 'Q4',
    row: 7,
    column: 3,
  })

  const focus = workbench.activeDocument('bot-1')?.focus
  assert.equal(workbench.documentsFor('bot-1').length, 2)
  assert.ok(focus && 'sheet' in focus, 'the anchor is applied to the reopened tab')
  assert.equal(focus?.sheet, 'Q4')
  assert.equal(focus?.row, 7)
  assert.equal(workbench.documentsFor('bot-1').find((document) => document.path === 'src/notes.md')?.focus, null)
})

test('an attachment is one tab, a re-sent file with its name stays that tab', () => {
  const workbench = new PreviewWorkbench()
  const shared = { ...attachment, shared: { entryId: 'entry-1', size: 4, sha256: 'abc' } }

  workbench.openDocument('bot-1', documentAt('lease.docx', attachment))
  workbench.openDocument('bot-1', documentAt('lease.docx', shared))
  assert.equal(workbench.documentsFor('bot-1').length, 2)
  assert.notEqual(
    workbench.documentsFor('bot-1')[0]!.id,
    workbench.documentsFor('bot-1')[1]!.id,
    'a shared file and an upload of the same name are distinct documents',
  )

  workbench.openDocument('bot-1', documentAt('lease.docx', shared))
  assert.equal(workbench.documentsFor('bot-1').length, 2, 'the same shared file is one tab')
})

test('closing the current tab shows its right neighbour, then its left', () => {
  const workbench = new PreviewWorkbench()
  const a = documentAt('a.md')
  const b = documentAt('b.md')
  const c = documentAt('c.md')
  workbench.openDocument('bot-1', a)
  workbench.openDocument('bot-1', b)
  workbench.openDocument('bot-1', c)

  workbench.closeDocument('bot-1', c.id)
  assert.equal(workbench.activeDocument('bot-1')?.id, b.id)

  workbench.closeDocument('bot-1', b.id)
  assert.equal(workbench.activeDocument('bot-1')?.id, a.id)
})

test('closing a non-active tab keeps the active tab and drops only that document', () => {
  const workbench = new PreviewWorkbench()
  const a = documentAt('a.md')
  const b = documentAt('b.md')
  workbench.openDocument('bot-1', a)
  workbench.openDocument('bot-1', b)

  workbench.closeDocument('bot-1', a.id)
  assert.deepEqual(workbench.documentsFor('bot-1').map((document) => document.id), [b.id])
  assert.equal(workbench.activeDocument('bot-1')?.id, b.id)
})

test('closing the last tab leaves the workbench empty, ready to be dismissed', () => {
  const workbench = new PreviewWorkbench()
  const only = documentAt('only.md')
  workbench.openDocument('bot-1', only)

  workbench.closeDocument('bot-1', only.id)

  assert.deepEqual(workbench.documentsFor('bot-1'), [])
  assert.equal(workbench.activeDocument('bot-1'), null)
})

test('leaving the conversation and coming back keeps its tabs, active document and preview mode in memory', () => {
  const workbench = new PreviewWorkbench()
  const first = documentAt('a.md')
  const second = documentAt('b.md')
  workbench.openDocument('bot-1', first)
  workbench.openDocument('bot-1', second)
  workbench.setMode('bot-1', 'preview')

  // ChatView unmounts when the view switches; the workbench store does not.
  const chatView = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  assert.match(chatView, /const workbench = usePreviewWorkbench\(\)/, 'tabs must come from window memory, not ChatView')
  assert.match(chatView, /const storedWorkbenchMode = workbench\.getMode\(botId\)/, 'the open panel must come back too')
  assert.match(chatView, /const effectiveWorkbenchMode = deriveWorkbenchMode\(/)
  assert.doesNotMatch(chatView, /useState<WorkbenchMode \| null>/, 'mode must not be local view state')

  assert.equal(workbench.getMode('bot-1'), 'preview')
  assert.deepEqual(workbench.documentsFor('bot-1').map((document) => document.path), ['a.md', 'b.md'])
  assert.equal(workbench.activeDocument('bot-1')?.id, second.id)
})

test('slice B resync paths remain: plain initialPath and anchored focus keep updating the open panel', () => {
  const source = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  const plain = source.match(/useEffect\(\(\) => \{\s*if \(!initialPath\) return\s*setFocused\(null\)\s*setActivePath\(initialPath\)\s*\}, \[initialPath\]\)/)
  assert.ok(plain, 'initialPath must resynchronize an already mounted panel without an anchor')
  assert.match(plain![0], /\[initialPath\]/)
  const focus = source.match(/useEffect\(\(\) => \{\s*if \(!focus\) return\s*setFocused\(focus\)[\s\S]*?\}, \[focus\]\)/)
  assert.ok(focus, 'focus must still update the anchor and active path of the open panel')
  assert.match(focus![0], /setActivePath\(focus\.relativePath\)/)
})

test('a document list is memory only: opening documents never touches panelLayout', () => {
  const workbench = new PreviewWorkbench()
  workbench.openDocument('bot-1', documentAt('a.md'))
  workbench.openDocument('bot-1', documentAt('b.md'))

  // The model owns no stored layout, and the panel's persisted shape is unchanged.
  const panelLayout: PanelLayout = JSON.parse(JSON.stringify(DEFAULT_PANEL)) as PanelLayout
  assert.deepEqual(workbench.documentsFor('bot-1').map((document) => document.path), ['a.md', 'b.md'])
  assert.deepEqual(panelLayout, DEFAULT_PANEL)
  assert.match(
    readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8'),
    /prefs\.panelLayout\.set\(showView/,
    'the chat writes only the permanent view it shows, never a preview document',
  )
  const chatSource = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(chatSource, /panelLayout|prefs\.panelLayout/)
  assert.doesNotMatch(chatSource, /NavRail/)
})

test('each file gets its own preview panel tab and a second click focuses its tab with the new anchor', () => {
  const workbench = new PreviewWorkbench()
  const a = documentAt('reports/a.md')
  const b = documentAt('docs/b.pdf')
  const ta = newPreviewTab()
  const tb = newPreviewTab()

  workbench.showInTab('bot-1', ta, a)
  workbench.showInTab('bot-1', tb, b)
  assert.equal(workbench.tabOfDocument('bot-1', a.id), ta)
  assert.equal(workbench.tabOfDocument('bot-1', b.id), tb)
  assert.equal(workbench.documentOfTab('bot-1', ta)?.path, 'reports/a.md')
  assert.equal(workbench.documentOfTab('bot-1', tb)?.path, 'docs/b.pdf')

  const focus = { relativePath: 'reports/a.md', line: 12 }
  workbench.showInTab('bot-1', ta, a, focus)
  assert.deepEqual(workbench.documentOfTab('bot-1', ta)?.focus, focus)
  assert.equal(workbench.tabOfDocument('bot-1', a.id), ta, 'the same file stays in its one tab')
  assert.equal(workbench.documentOfTab('bot-1', tb)?.path, 'docs/b.pdf', 'the other file keeps its tab')

  const tc = newPreviewTab()
  workbench.showInTab('bot-1', tc, a)
  assert.equal(workbench.documentOfTab('bot-1', ta), null, 'a file shown in another tab leaves its old tab empty')
  assert.equal(workbench.tabOfDocument('bot-1', a.id), tc)
  assert.equal(workbench.documentOfTab('bot-1', tb)?.path, 'docs/b.pdf')

  workbench.closeTab('bot-1', tc)
  assert.equal(workbench.documentOfTab('bot-1', tc), null)
  assert.equal(workbench.documentOfTab('bot-1', tb)?.path, 'docs/b.pdf', 'closing A leaves B alone')
})

test('preview tabs are per bot, survive a round trip, and never leak through the shared layout', () => {
  const workbench = new PreviewWorkbench()
  const base = storedPanelLayout([{ tabs: ['details'], shown: 'details' }])
  const report = documentAt('report.md')
  const tab = workbench.openPreviewTab('bot-a', base)
  workbench.showInTab('bot-a', tab, report)
  workbench.showPreviewTab('bot-a', base, tab)

  const layoutA = workbench.layout('bot-a', base)
  assert.deepEqual(layoutA, [{ tabs: ['details', tab], shown: tab }])
  assert.deepEqual(workbench.layout('bot-b', base), base, 'Bot B sees only the shared Details tab')

  // Bot B closing its own empty Preview tab must not touch Bot A's tab or shown state.
  const bTab = workbench.openPreviewTab('bot-b', base)
  const bLayout = workbench.layout('bot-b', base)
  workbench.closeTab('bot-b', bTab)
  workbench.applyEffectiveLayout('bot-b', base, closeView(bLayout, 0, bTab))
  assert.deepEqual(workbench.layout('bot-a', base), layoutA)
  assert.deepEqual(workbench.layout('bot-b', base), base)

  // A restart loses the memory overlay, and a legacy stored preview is stripped instead of becoming a zombie tab.
  assert.deepEqual(storedPanelLayout([{ tabs: ['details', tab], shown: tab }]), [{ tabs: ['details'], shown: null }])
  assert.deepEqual(new PreviewWorkbench().layout('bot-a', base), base)
})

test('the shared base can change while a bot keeps its preview tabs mounted', () => {
  const workbench = new PreviewWorkbench()
  const base = storedPanelLayout([{ tabs: ['details'], shown: 'details' }])
  const tab = workbench.openPreviewTab('bot-a', base)
  workbench.showInTab('bot-a', tab, documentAt('report.md'))
  workbench.showPreviewTab('bot-a', base, tab)

  const nextBase = showView(base, 'memory')
  assert.deepEqual(workbench.layout('bot-a', nextBase), [{ tabs: ['details', 'memory', tab], shown: tab }])
})

test('a per-bot detail override only clears the pane the base tab belongs to', () => {
  const workbench = new PreviewWorkbench()
  const base = storedPanelLayout([{ tabs: ['details'], shown: 'details' }, { tabs: ['settings'], shown: 'settings' }])
  const tab = workbench.openPreviewTab('bot-a', base, 1)
  assert.deepEqual(workbench.layout('bot-a', base), [
    { tabs: ['details'], shown: 'details' },
    { tabs: ['settings', tab], shown: tab },
  ])
  workbench.showBaseTab('bot-a', 1)
  assert.deepEqual(workbench.layout('bot-a', base), [
    { tabs: ['details'], shown: 'details' },
    { tabs: ['settings', tab], shown: 'settings' },
  ], 'the preview stays mounted when a shared tab takes the pane back')
})

test('a preview tab in a second pane survives another bot unsplitting the panel', () => {
  const workbench = new PreviewWorkbench()
  const base = storedPanelLayout([{ tabs: ['details'], shown: 'details' }, { tabs: ['settings'], shown: 'settings' }])
  const tab = workbench.openPreviewTab('bot-a', base, 1)
  workbench.showInTab('bot-a', tab, documentAt('reports/a.md'))

  const merged = storedPanelLayout([{ tabs: ['details', 'settings'], shown: 'details' }])
  assert.deepEqual(workbench.layout('bot-a', merged), [{ tabs: ['details', 'settings', tab], shown: tab }])
  assert.deepEqual(workbench.layout('bot-b', merged), merged, 'the other bot never sees the preview tab')
})

test('draft vs reference isolation enforces a single active draft and read-only references', async () => {
  const { isDocumentReadOnly } = await import('./preview-workbench.ts')
  const workbench = new PreviewWorkbench()
  const draftA = documentAt('draft-a.md')
  const draftB = documentAt('draft-b.md')
  const refDoc = documentAt('reference.pdf')
  const attach = documentAt('upload.docx', attachment)

  workbench.openDocument('bot-iso', draftA)
  workbench.openDocument('bot-iso', draftB)
  workbench.openDocument('bot-iso', refDoc)

  workbench.setDocumentRole('bot-iso', draftA.id, 'draft')
  workbench.setDocumentRole('bot-iso', refDoc.id, 'reference')
  assert.equal(workbench.activeDraftId('bot-iso'), draftA.id)
  assert.deepEqual(workbench.referenceIds('bot-iso'), [refDoc.id])
  assert.equal(isDocumentReadOnly(draftA, workbench.documentRole('bot-iso', draftA.id)), false)
  assert.equal(isDocumentReadOnly(refDoc, workbench.documentRole('bot-iso', refDoc.id)), true)
  assert.equal(isDocumentReadOnly(attach, null), true)

  const tpl = documentAt('templates/red-header.docx')
  workbench.openDocument('bot-iso', tpl)
  workbench.setDocumentRole('bot-iso', tpl.id, 'template')
  assert.deepEqual(workbench.templateIds('bot-iso'), [tpl.id])
  assert.equal(isDocumentReadOnly(tpl, workbench.documentRole('bot-iso', tpl.id)), true)

  // Promoting draftB demotes draftA automatically, while keeping refDoc as reference and tpl as locked template.
  workbench.setDocumentRole('bot-iso', draftB.id, 'draft')
  assert.equal(workbench.activeDraftId('bot-iso'), draftB.id)
  assert.equal(workbench.documentRole('bot-iso', draftA.id), null)
  assert.equal(workbench.documentRole('bot-iso', refDoc.id), 'reference')
  assert.equal(workbench.documentRole('bot-iso', tpl.id), 'template')
})

test('templates directory is inherently locked and hydrateHostRoles syncs host roles', async () => {
  const { isDocumentReadOnly, isTemplateWorkspacePath } = await import('./preview-workbench.ts')
  const workbench = new PreviewWorkbench()
  const tpl = documentAt('templates/official.docx')
  workbench.openDocument('bot-1', tpl)

  assert.equal(isTemplateWorkspacePath('templates/official.docx'), true)
  assert.equal(workbench.documentRole('bot-1', tpl.id), 'template')
  assert.equal(isDocumentReadOnly(tpl, null), true)

  // Attempting to unlock or demote a templates/ document is ignored.
  workbench.setDocumentRole('bot-1', tpl.id, 'draft')
  workbench.setDocumentRole('bot-1', tpl.id, null)
  assert.equal(workbench.documentRole('bot-1', tpl.id), 'template')

  const customTpl = documentAt('contracts/locked.docx')
  const activeDraft = documentAt('drafts/letter.docx')
  workbench.hydrateHostRoles('bot-1', {
    'contracts/locked.docx': 'template',
    'drafts/letter.docx': 'draft',
  })
  assert.equal(workbench.documentRole('bot-1', customTpl.id), 'template')
  assert.equal(isDocumentReadOnly(customTpl, workbench.documentRole('bot-1', customTpl.id)), true)
  assert.equal(workbench.documentRole('bot-1', activeDraft.id), 'draft')
})

test('hydrateHostRoles authoritatively prunes stale workspace roles while keeping templates/ locked', async () => {
  const { isDocumentReadOnly } = await import('./preview-workbench.ts')
  const workbench = new PreviewWorkbench()
  const tpl = documentAt('templates/locked.docx')
  const oldDraft = documentAt('drafts/old.docx')
  const staleRef = documentAt('notes/stale-ref.md')
  const attachRef = documentAt('upload.docx', attachment)

  workbench.openDocument('bot-1', tpl)
  workbench.openDocument('bot-1', oldDraft)
  workbench.openDocument('bot-1', staleRef)
  workbench.openDocument('bot-1', attachRef)

  workbench.setDocumentRole('bot-1', tpl.id, 'template')
  workbench.setDocumentRole('bot-1', oldDraft.id, 'draft')
  workbench.setDocumentRole('bot-1', staleRef.id, 'reference')
  workbench.setDocumentRole('bot-1', attachRef.id, 'reference')

  // Host drops oldDraft & staleRef and assigns a new active draft without mentioning templates/locked.docx.
  const nextDraft = documentAt('drafts/new.docx')
  workbench.hydrateHostRoles('bot-1', {
    'drafts/new.docx': 'draft',
  })

  assert.equal(workbench.documentRole('bot-1', oldDraft.id), null)
  assert.equal(workbench.documentRole('bot-1', staleRef.id), null)
  assert.equal(workbench.documentRole('bot-1', nextDraft.id), 'draft')
  assert.equal(workbench.activeDraftId('bot-1'), nextDraft.id)
  assert.equal(workbench.documentRole('bot-1', attachRef.id), 'reference')
  assert.equal(workbench.documentRole('bot-1', tpl.id), 'template')
  assert.deepEqual(workbench.templateIds('bot-1'), [tpl.id])
  assert.equal(isDocumentReadOnly(tpl, workbench.documentRole('bot-1', tpl.id)), true)

  // Even if Host sends an empty role map, templates/ remains locked and cannot be demoted.
  workbench.hydrateHostRoles('bot-1', {})
  assert.equal(workbench.documentRole('bot-1', nextDraft.id), null)
  assert.equal(workbench.documentRole('bot-1', tpl.id), 'template')
})
