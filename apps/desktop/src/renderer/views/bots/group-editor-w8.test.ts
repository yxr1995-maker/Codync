import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import { createGroupEditorState, syncGroupEditorState } from './group-editor-draft.ts'

test('W8-06: GroupLimitsSection moved to DetailsPanel and duplicate delete removed from GroupEditorView', () => {
  const groupEditor = readFileSync(new URL('./GroupEditorView.tsx', import.meta.url), 'utf8')
  const detailsPanel = readFileSync(new URL('../chat/DetailsPanel.tsx', import.meta.url), 'utf8')
  const detailsCss = readFileSync(new URL('../chat/details-panel.css', import.meta.url), 'utf8')

  assert.doesNotMatch(groupEditor, /GroupLimitsSection/)
  assert.doesNotMatch(groupEditor, /Delete group chat/)
  assert.doesNotMatch(groupEditor, /function DeleteBotDialog/)

  assert.match(detailsPanel, /<GroupSidebarLimitsSection key=\{`limits-\$\{botId\}`\} group=\{bot\} \/>/)
  assert.match(detailsPanel, /<GroupLimitsSection limits=\{pendingLimits\} saved=\{group\} set=\{updateLimit\} \/>/)
  assert.equal((detailsPanel.match(/tr\('Delete group chat'\)/g) ?? []).length, 1)
  assert.doesNotMatch(
    detailsCss.slice(detailsCss.indexOf('/* Group sidebar:'), detailsCss.indexOf('.group-plugin-sheet-body')),
    /14px/,
  )
})

test('W8-07: ChatView keys GroupEditorView by bot.id and draft state resets on switch without clobbering dirty edits', () => {
  const chatView = readFileSync(new URL('../chat/ChatView.tsx', import.meta.url), 'utf8')
  const groupEditor = readFileSync(new URL('./GroupEditorView.tsx', import.meta.url), 'utf8')
  assert.match(chatView, /<GroupEditorView key=\{bot\.id\} group=\{bot\} \/>/)
  assert.match(groupEditor, /prevGroupIdRef\.current !== shownGroup\.id[\s\S]*?setEditor\(\(prev\) => syncGroupEditorState\(prev, shownGroup\)\)/)
  const effectBlock = groupEditor.slice(groupEditor.indexOf('useEffect('), groupEditor.indexOf('const { name,'))
  assert.doesNotMatch(effectBlock, /setEditor\(\(prev\) => \{[\s\S]*?setPickingFolder/)

  const groupA = normalizeBot({
    id: 'group-a',
    kind: 'group',
    name: 'Alpha Squad',
    description: 'Initial brief',
    members: ['bot-1', 'bot-2'],
    projects: ['/repo/a'],
    remoteWorkspaceAccess: 'readOnly',
  })
  const groupB = normalizeBot({
    id: 'group-b',
    kind: 'group',
    name: 'Beta Squad',
    description: 'Other brief',
    members: ['bot-3'],
    projects: [],
    remoteWorkspaceAccess: 'off',
  })

  // Opening group A -> editing name -> switching to group B leaves zero state stickiness
  let state = createGroupEditorState(groupA)
  state = { ...state, draft: { ...state.draft, name: 'Edited Alpha' } }
  const switched = syncGroupEditorState(state, groupB)
  assert.equal(switched.draft.id, 'group-b')
  assert.equal(switched.draft.name, 'Beta Squad')
  assert.equal(switched.draft.workspace, null)
  assert.equal(switched.draft.remoteWorkspaceAccess, 'off')
  assert.deepEqual(switched.draft.members, ['bot-3'])

  // External change on clean workspace/access/members refreshes while keeping dirty name edit
  let refreshed = createGroupEditorState(groupA)
  refreshed = { ...refreshed, draft: { ...refreshed.draft, name: 'Local Unsaved Title' } }
  const externalUpdated = normalizeBot({
    ...groupA,
    description: 'Updated remotely',
    members: ['bot-1', 'bot-2', 'bot-4'],
    projects: ['/repo/shared'],
    remoteWorkspaceAccess: 'readWrite',
  })
  const merged = syncGroupEditorState(refreshed, externalUpdated)
  assert.equal(merged.draft.name, 'Local Unsaved Title')
  assert.equal(merged.draft.description, 'Updated remotely')
  assert.deepEqual(merged.draft.members, ['bot-1', 'bot-2', 'bot-4'])
  assert.equal(merged.draft.workspace, '/repo/shared')
  assert.equal(merged.draft.remoteWorkspaceAccess, 'readWrite')

  // External workspace clear resets clean remoteWorkspaceAccess to off, while dirty workspace stays intact
  const clearedRemote = normalizeBot({
    ...externalUpdated,
    projects: [],
    remoteWorkspaceAccess: 'off',
  })
  const afterClear = syncGroupEditorState(merged, clearedRemote)
  assert.equal(afterClear.draft.workspace, null)
  assert.equal(afterClear.draft.remoteWorkspaceAccess, 'off')

  const dirtyWorkspace = {
    ...createGroupEditorState(groupA),
    draft: {
      ...createGroupEditorState(groupA).draft,
      workspace: '/repo/custom',
      remoteWorkspaceAccess: 'readWrite' as const,
    },
  }
  const preserveDirtyWs = syncGroupEditorState(
    dirtyWorkspace,
    normalizeBot({ ...groupA, projects: [], remoteWorkspaceAccess: 'off', name: 'Renamed A' }),
  )
  assert.equal(preserveDirtyWs.draft.workspace, '/repo/custom')
  assert.equal(preserveDirtyWs.draft.remoteWorkspaceAccess, 'readWrite')
  assert.equal(preserveDirtyWs.draft.name, 'Renamed A')
})
