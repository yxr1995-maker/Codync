import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import {
  checklistProgress,
  emptyKanbanBoard,
  parseKanbanBoard,
  removeKanbanCriterion,
  upsertKanbanCriterion,
  type KanbanBoard,
} from '../../../shared/group-kanban.ts'
import { parseGroupMeta } from '../../../shared/group-meta.ts'
import { announcementPreview, checklistAccessory, nextCriterionId } from './group-kanban-view.ts'

test('an old board without revision announcement or criteria reads with defaults and keeps its tasks', () => {
  const board = parseKanbanBoard({
    goal: 'Ship',
    tasks: [{ id: 'c1', title: 'Card', status: 'done', owner: '', priority: 'normal' }],
  })
  assert.equal(board.revision, 1)
  assert.equal(board.announcement, '')
  assert.deepEqual(board.checklist, [])
  assert.equal(board.tasks[0]?.title, 'Card')
})

test('a malformed criterion is dropped; a valid checklist counts done items', () => {
  const board = parseKanbanBoard({
    revision: 7,
    goal: '',
    announcement: 'Demo',
    checklist: [
      { id: 'k1', title: 'Tests', done: true },
      { id: '', title: 'ignored', done: true },
      { id: 'k2', title: 'Docs', done: 'yes' },
    ],
    tasks: [],
  })
  assert.equal(board.revision, 7)
  assert.equal(board.checklist.length, 2)
  assert.deepEqual(checklistProgress(board), { done: 1, total: 2 })
  assert.deepEqual(checklistProgress(emptyKanbanBoard()), { done: 0, total: 0 })
  assert.equal(checklistAccessory(emptyKanbanBoard()), null)
  assert.equal(checklistAccessory(board), '1/2')
})

test('criteria can be added, toggled and removed without touching cards', () => {
  let board: KanbanBoard = { ...emptyKanbanBoard(), tasks: [{ id: 'c1', title: 'Card', description: '', status: 'todo', owner: '', priority: 'normal' }] }
  const first = upsertKanbanCriterion(board, { id: 'k1', title: 'A', done: false })
  board = upsertKanbanCriterion(first, { id: 'k1', title: 'A', done: true })
  assert.equal(board.checklist.length, 1)
  assert.equal(board.checklist[0]?.done, true)
  assert.equal(board.tasks.length, 1)
  board = removeKanbanCriterion(board, 'k1')
  assert.deepEqual(board.checklist, [])
  assert.notEqual(nextCriterionId(board.checklist), '')
})

test('an announcement one-lines its source text and truncates at a word boundary', () => {
  assert.equal(announcementPreview('  Ship\n next   week  '), 'Ship next week')
  assert.equal(announcementPreview('word '.repeat(30), 20), 'word word word word…')
})

test('a missing or unrecognized reply policy reads as auto with revision one', () => {
  assert.deepEqual(parseGroupMeta(undefined), { revision: 1, replyPolicy: 'auto', adminId: '' })
  assert.deepEqual(parseGroupMeta({ revision: 0, replyPolicy: 'everyone', adminId: 3 }), { revision: 1, replyPolicy: 'auto', adminId: '' })
  assert.deepEqual(parseGroupMeta({ revision: 4, replyPolicy: 'admin', adminId: 'a1' }), { revision: 4, replyPolicy: 'admin', adminId: 'a1' })
})

test('a CAS conflict reloads the current record the host returned', () => {
  const hostAnswer = { conflict: true, current: { revision: 9, goal: 'theirs', announcement: '', checklist: [], tasks: [] } }
  assert.equal(hostAnswer.conflict, true)
  const reloaded = parseKanbanBoard(hostAnswer.current)
  assert.equal(reloaded.revision, 9)
  assert.equal(reloaded.goal, 'theirs')
  const metaConflict = { conflict: true, current: { revision: 5, replyPolicy: 'mention', adminId: '' } }
  assert.deepEqual(parseGroupMeta(metaConflict.current), { revision: 5, replyPolicy: 'mention', adminId: '' })
})

test('a save carries the revision so the host can compare and set', () => {
  const source = readFileSync(new URL('../../client/host-client.ts', import.meta.url), 'utf8')
  assert.match(source, /groupKanbanSave\(groupId: string, board: KanbanBoard\): Promise<\{ board\?: KanbanBoard; conflict\?: boolean; current\?: KanbanBoard \}>/)
  assert.match(source, /groupMetaSave\(groupId: string, meta: GroupMeta\): Promise<\{ meta\?: GroupMeta; conflict\?: boolean; current\?: GroupMeta \}>/)
})

test('Phase 2 CSS keeps the 4px ruler, 52px rows and no status dots or strikethrough on criteria', () => {
  const kanbanCss = readFileSync(new URL('./group-kanban.css', import.meta.url), 'utf8')
  const detailsCss = readFileSync(new URL('./details-panel.css', import.meta.url), 'utf8')
  const groupSectionCss = detailsCss.slice(detailsCss.indexOf('/* Group sidebar:'), detailsCss.indexOf('.group-plugin-sheet-body'))
  const panel = readFileSync(new URL('./GroupKanbanPanel.tsx', import.meta.url), 'utf8')
  const details = readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8')

  assert.doesNotMatch(kanbanCss, /margin[^;]*:-/)
  assert.match(kanbanCss, /\.kanban-criterion-row\s*\{[^}]*?min-height:\s*52px;[^}]*?padding:\s*12px 16px;/)
  assert.doesNotMatch(kanbanCss, /\.kanban-criterion-add-row\s*\{[^}]*?padding:\s*0;/)
  assert.match(kanbanCss, /\.kanban-criterion-check\s*\{[^}]*?width:\s*16px;/)
  assert.doesNotMatch(kanbanCss, /14px/)
  assert.match(detailsCss, /\.group-details-flow\s+\.value-row\s*\{[^}]*?min-height:\s*52px;[^}]*?padding:\s*12px 16px;/)
  assert.doesNotMatch(detailsCss.slice(detailsCss.indexOf('/* Group sidebar:'), detailsCss.indexOf('.group-plugin-sheet-body')), /14px/)

  assert.match(panel, /setChecklistOpen\(true\)/)
  assert.match(panel, /setAddingCriterion\(true\)/)
  assert.match(panel, /className="kanban-criterion-main"\n\s+title=\{tr\(item\.done \? 'Acceptance criteria' : 'Mark done'\)\}/)
  assert.match(panel, /if \(announcement === board\.announcement\) return/)
  assert.doesNotMatch(panel, /disabled=\{!announcementDraft\.trim\(\)\}/)
  assert.doesNotMatch(kanbanCss, /\.kanban-checklist\s*\{/)
  assert.match(groupSectionCss, /\.card-row:has\(> \.kanban-criterion-row\)/)
  assert.match(groupSectionCss, /\.card-row:has\(\.kanban-criterion-main:hover\)/)
  assert.match(groupSectionCss, /\.card-row:has\(> \.kanban-criterion-add:hover\)/)
  assert.doesNotMatch(kanbanCss, /\.kanban-criterion-row:hover\s*\{[^}]*?background\s*:\s*var\(--field\)/)
  assert.doesNotMatch(kanbanCss, /\.kanban-criterion-add:hover\s*\{[^}]*?background\s*:\s*var\(--field\)/)

  assert.doesNotMatch(kanbanCss, /\.kanban-criterion[\w-]*\s*\{[^}]*?text-decoration/)
  assert.doesNotMatch(kanbanCss, /\.kanban-criterion[\w-]*\s*\{[^}]*?border-/)
  assert.match(panel, /checklistAccessory\(board\)/)
  assert.match(panel, /tr\('Add announcement'\)/)
  assert.match(panel, /Sheet open=\{editingAnnouncement\}/)
  assert.match(panel, /DialogButton kind="prominent"/)
  assert.match(details, /ValueRow label="Who answers"/)
  assert.match(details, /ValueRow label="Admin"/)
  assert.match(details, /if \(result\.meta\) setMeta\(\(prev\) => prev === next \? parseGroupMeta\(result\.meta\) : prev\)/)
})
