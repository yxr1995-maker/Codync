import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { Entry } from '../../../shared/models.ts'
import type { PreviewFile } from '../../../shared/preview.ts'
import {
  buildPreviewDocumentMenuItems,
  collectPreviewGalleryItems,
  galleryItemDetail,
  galleryItemIcon,
  isGalleryItemAlreadyListed,
} from './preview-document-menu.ts'
import type { GalleryItem } from './gallery-items.ts'
import {
  attachmentDocumentId,
  visualDocumentId,
  workspaceDocumentId,
  type PreviewDocument,
} from './preview-workbench.ts'

function makeEntry(id: string, kind: string, createdAt: number, data: Entry['data']): Entry {
  return { id, seq: 1, botId: 'bot-1', rev: 1, kind, turn: 1, data, createdAt, updatedAt: createdAt }
}

const sampleEntries: Entry[] = [
  makeEntry('u1', 'user', 400, {
    attachments: [
      { id: 'att-img', name: 'architecture.png', size: 1024 },
      { id: 'att-pdf', name: 'spec.pdf', size: 2048 },
      { id: 'att-zip', name: 'bundle.zip', size: 4096 },
    ],
  }),
  makeEntry('a1', 'agent', 300, {
    files: [
      { id: 'sf-1', name: 'report.docx', size: 3000, sha256: 'sha-docx' },
      { id: 'sf-2', name: 'diagram.svg', size: 900, sha256: 'sha-svg' },
      { id: 'sf-3', name: 'audio.mp3', size: 5000, sha256: 'sha-mp3' },
    ],
  }),
  makeEntry('a2', 'agent', 200, {
    verifiedFiles: [
      { raw: 'docs/plan.md', relativePath: 'docs/plan.md', name: 'plan.md', kind: 'document', size: 120, line: 10 },
      { raw: 'src/index.ts', relativePath: 'src/index.ts', name: 'index.ts', kind: 'code', size: 340 },
    ],
  }),
  makeEntry('a3', 'agent', 500, {
    text: 'Comparison',
    visuals: [
      {
        version: 1,
        type: 'compare',
        title: 'Engine Choice',
        columns: [{ label: 'A' }, { label: 'B' }],
        rows: [{ label: 'Speed', values: ['1ms', '3ms'] }],
      },
    ],
  }),
]

test('collectPreviewGalleryItems collects images, previewable attachments, shared files, verified files, and visuals while excluding raw archives/audio', () => {
  const items = collectPreviewGalleryItems(sampleEntries, 'bot-1')
  const names = items.map((item) => item.name)
  assert.deepEqual(names, [
    'Engine Choice',
    'architecture.png',
    'spec.pdf',
    'report.docx',
    'diagram.svg',
    'plan.md',
    'index.ts',
  ])
  assert.equal(galleryItemIcon(items[0]!), 'chart.bar')
  assert.equal(galleryItemDetail(items[0]!), 'Visual card')
  assert.equal(galleryItemIcon(items[1]!), 'photo')
  assert.equal(galleryItemDetail(items[1]!), 'Image')
  assert.equal(galleryItemDetail(items[3]!), 'Shared file')
  assert.equal(galleryItemDetail(items[5]!), 'docs/plan.md:10')
})

test('buildPreviewDocumentMenuItems lists conversation files first, folds workspace files into a secondary submenu, and deduplicates open documents', () => {
  const galleryItems = collectPreviewGalleryItems(sampleEntries, 'bot-1')
  const openDocWorkspace: PreviewDocument = {
    id: workspaceDocumentId('bot-1', 'docs/plan.md'),
    source: 'workspace',
    path: 'docs/plan.md',
  }
  const openDocVisual: PreviewDocument = {
    id: visualDocumentId('bot-1', 'a3', 0),
    source: 'visual',
    path: 'Engine Choice',
    visual: {
      botId: 'bot-1',
      entryId: 'a3',
      index: 0,
      card: {
        version: 1,
        type: 'compare',
        title: 'Engine Choice',
        columns: [{ label: 'A' }, { label: 'B' }],
        rows: [{ label: 'Speed', values: ['1ms', '3ms'] }],
      },
    },
  }
  const openDocAttachment: PreviewDocument = {
    id: attachmentDocumentId('bot-1', { botId: 'bot-1', uploadId: 'att-pdf', name: 'spec.pdf' }),
    source: 'attachment',
    path: 'spec.pdf',
    attachment: { botId: 'bot-1', uploadId: 'att-pdf', name: 'spec.pdf' },
  }

  const workspaceFiles: PreviewFile[] = [
    { name: 'plan.md', relativePath: 'docs/plan.md', kind: 'document', size: 120 },
    { name: 'index.ts', relativePath: 'src/index.ts', kind: 'code', size: 340 },
    { name: 'readme.md', relativePath: 'README.md', kind: 'document', size: 80 },
  ]

  const openedGallery: GalleryItem[] = []
  const menu = buildPreviewDocumentMenuItems({
    documents: [openDocWorkspace, openDocVisual, openDocAttachment],
    activeId: openDocVisual.id,
    files: workspaceFiles,
    galleryItems,
    views: [{ id: 'details', label: 'Details', icon: 'sidebar.right' }],
    loading: false,
    error: '',
    truncated: true,
    activateDocument: () => {},
    openDocument: () => {},
    openGalleryItem: (item) => openedGallery.push(item),
    openView: () => {},
  })

  // Open documents (3): plan.md, Engine Choice (selected), spec.pdf
  assert.equal(menu[0]?.heading, 'Open documents')
  assert.equal(menu[1]?.selected, true)
  assert.equal(menu[1]?.title, 'Engine Choice')

  // Chat gallery comes before workspace files: already-open items are deduped, conversation verified files stay here.
  const galleryHeadingIdx = menu.findIndex((item) => item.heading === 'Chat gallery')
  assert.ok(galleryHeadingIdx > 0)
  const workspaceIdx = menu.findIndex((item) => item.title === 'Workspace files')
  assert.ok(workspaceIdx > galleryHeadingIdx)
  const galleryRows = menu.slice(galleryHeadingIdx, workspaceIdx)
  assert.deepEqual(
    galleryRows.map((item) => item.title),
    ['architecture.png', 'report.docx', 'diagram.svg', 'index.ts'],
  )

  // Workspace files are folded into a secondary submenu; plan.md is an open document and index.ts is in the chat gallery.
  const workspaceRow = menu[workspaceIdx]!
  assert.equal(workspaceRow.divider, true)
  assert.equal(workspaceRow.submenu?.map((item) => item.title).join(','), 'readme.md,Showing first {count} previewable files.')
  assert.equal(workspaceRow.action, undefined)
  assert.equal(menu.some((item) => item.title === 'readme.md'), false, 'workspace files are not top-level rows')

  // Clicking a chat gallery item invokes onOpenGalleryItem with that item.
  galleryRows[0]!.action?.()
  assert.equal(openedGallery.length, 1)
  assert.equal(openedGallery[0]?.name, 'architecture.png')

  // Last item is permanent view with divider
  const last = menu[menu.length - 1]!
  assert.equal(last.title, 'Details')
  assert.equal(last.divider, true)

  // Shared file dedup by sha256 works even when uploadId differs
  const sharedDoc: PreviewDocument = {
    id: attachmentDocumentId('bot-1', {
      botId: 'bot-1',
      uploadId: 'other-id',
      name: 'report.docx',
      shared: { entryId: 'a1', size: 3000, sha256: 'sha-docx' },
    }),
    source: 'attachment',
    path: 'report.docx',
    attachment: {
      botId: 'bot-1',
      uploadId: 'other-id',
      name: 'report.docx',
      shared: { entryId: 'a1', size: 3000, sha256: 'sha-docx' },
    },
  }
  const sharedItem = galleryItems.find((item) => item.name === 'report.docx')!
  assert.equal(isGalleryItemAlreadyListed(sharedItem, [sharedDoc], []), true)
})

test('buildPreviewDocumentMenuItems preserves workspace error banner when workspace read fails alongside gallery items', () => {
  const galleryItems = collectPreviewGalleryItems(sampleEntries, 'bot-1')
  const menu = buildPreviewDocumentMenuItems({
    documents: [],
    activeId: null,
    files: [],
    galleryItems,
    views: [],
    loading: false,
    error: 'Error: workspace unavailable',
    truncated: false,
    activateDocument: () => {},
    openDocument: () => {},
    openGalleryItem: () => {},
    openView: () => {},
  })

  assert.equal(menu[0]?.heading, 'Chat gallery')
  const errorRow = menu.find((item) => item.disabled && /workspace unavailable/.test(item.title))
  assert.ok(errorRow, 'workspace error notice expected')
  assert.ok(menu.indexOf(errorRow) > menu.findIndex((item) => item.heading === 'Chat gallery'))
})

test('PreviewDocumentMenu.tsx integrates collectPreviewGalleryItems and ChatView passes entries & onOpenGalleryItem', () => {
  const menuSrc = readFileSync(new URL('./PreviewDocumentMenu.tsx', import.meta.url), 'utf8')
  const chatSrc = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  assert.match(menuSrc, /collectPreviewGalleryItems/)
  assert.match(menuSrc, /buildPreviewDocumentMenuItems/)
  assert.match(chatSrc, /<PreviewDocumentMenu[\s\S]*entries=\{chatEntries\}[\s\S]*onOpenGalleryItem=\{openGalleryItem\}/)
})

test('PreviewPanel picker lists conversation files first, folds workspace files by default, and never auto-opens the first workspace file', () => {
  const previewSrc = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(previewSrc, /result\.files\[0\]/)
  assert.doesNotMatch(previewSrc, /setActivePath\(\(current\) => current \?\?/)
  assert.doesNotMatch(previewSrc, /setActivePath\(result\.files/)
  assert.match(previewSrc, /const \[workspaceExpanded, setWorkspaceExpanded\] = useState\(false\)/)
  assert.match(previewSrc, /aria-expanded=\{workspaceExpanded\}/)
  assert.match(previewSrc, /preview-picker-toggle/)
  const galleryIdx = previewSrc.indexOf("preview-picker-section\">{tr('Chat gallery')}")
  const workspaceToggleIdx = previewSrc.indexOf('preview-picker-toggle')
  assert.ok(galleryIdx > 0 && workspaceToggleIdx > galleryIdx, 'Chat gallery renders before the folded workspace files section')
  assert.match(previewSrc, /\{workspaceExpanded \? \(/)
  assert.match(previewSrc, /\{pickerWorkspaceFiles\.length > 0 && onSelectFile \?/)
  assert.match(previewSrc, /\{tr\('Workspace files'\)\} \(\{pickerWorkspaceFiles\.length\}\)/)
  assert.doesNotMatch(previewSrc, /\{tr\('Workspace files'\)\} \(\{files\.length\}\)/)
})
