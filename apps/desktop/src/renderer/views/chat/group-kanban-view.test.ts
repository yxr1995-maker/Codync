import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { emptyKanbanBoard, type KanbanBoard } from '../../../shared/group-kanban.ts'
import type { PluginGroupDetailsTabEntry } from '../../../shared/plugin-slots.ts'
import {
  KANBAN_GROUP_ORDER,
  createDefaultCollapsedGroups,
  groupKanbanTasks,
  hasGroupExtensionViews,
  kanbanGoalDisplay,
  resolveKanbanOwnerName,
  showKanbanToolbar,
} from './group-kanban-view.ts'

const sampleBoard: KanbanBoard = {
  ...emptyKanbanBoard(),
  goal: '完成 v3 单流改版',
  tasks: [
    { id: 't1', title: '待办任务', description: '', status: 'todo', owner: 'b1', priority: 'normal' },
    { id: 't2', title: '已交付任务', description: '已上线', status: 'done', owner: 'b2', priority: 'low' },
    { id: 't3', title: '待拍板任务', description: '请确认 UI', status: 'review', owner: 'b1', priority: 'high' },
    { id: 't4', title: '进行中任务', description: '联调中', status: 'in_progress', owner: '', priority: 'normal' },
  ],
}

test('groupKanbanTasks orders non-empty groups as review -> in_progress -> todo -> done and folds done by default', () => {
  const collapsed = createDefaultCollapsedGroups()
  const groups = groupKanbanTasks(sampleBoard, 'all', 'all', collapsed)

  assert.deepEqual(KANBAN_GROUP_ORDER, ['review', 'in_progress', 'todo', 'done'])
  assert.deepEqual(groups.map((g) => g.status), ['review', 'in_progress', 'todo', 'done'])
  assert.deepEqual(groups.map((g) => g.showAttentionDot), [true, false, false, false])
  assert.deepEqual(groups.map((g) => g.folded), [false, false, false, true])
})

test('groupKanbanTasks omits empty groups and expands a status when explicitly filtered to it', () => {
  const collapsed = createDefaultCollapsedGroups()
  const byOwner = groupKanbanTasks(sampleBoard, 'all', 'b1', collapsed)
  assert.deepEqual(byOwner.map((g) => g.status), ['review', 'todo'])

  const doneOnly = groupKanbanTasks(sampleBoard, 'done', 'all', collapsed)
  assert.equal(doneOnly.length, 1)
  assert.equal(doneOnly[0].status, 'done')
  assert.equal(doneOnly[0].folded, false)
})

test('showKanbanToolbar hides toolbar when board has zero tasks', () => {
  assert.equal(showKanbanToolbar(emptyKanbanBoard()), false)
  assert.equal(showKanbanToolbar({ ...emptyKanbanBoard(), goal: '只设目标' }), false)
  assert.equal(showKanbanToolbar(sampleBoard), true)
})

test('kanbanGoalDisplay trims goal and detects empty placeholder state', () => {
  assert.deepEqual(kanbanGoalDisplay(''), { text: '', isPlaceholder: true })
  assert.deepEqual(kanbanGoalDisplay('   '), { text: '', isPlaceholder: true })
  assert.deepEqual(kanbanGoalDisplay('  本周完成验收  '), { text: '本周完成验收', isPlaceholder: false })
})

test('resolveKanbanOwnerName resolves assigned, unknown, and unassigned owners', () => {
  const members = [{ id: 'b1', name: '工程执行官' }]
  assert.equal(resolveKanbanOwnerName('b1', members, '未分配', '未知成员'), '工程执行官')
  assert.equal(resolveKanbanOwnerName('b9', members, '未分配', '未知成员'), '未知成员')
  assert.equal(resolveKanbanOwnerName('', members, '未分配', '未知成员'), '未分配')
})

test('hasGroupExtensionViews renders extension section only when plugin tabs exist', () => {
  assert.equal(hasGroupExtensionViews([]), false)
  const tab: PluginGroupDetailsTabEntry = {
    key: 'k1',
    id: 'board',
    computerId: 'c1',
    pluginId: 'p1',
    bundleHash: 'h1',
    entry: 'index.html',
    title: 'Board',
  }
  assert.equal(hasGroupExtensionViews([tab]), true)
})

test('v3 single-flow group sidebar removes segmented tabs, grid columns, flag icon, and native selects', () => {
  const detailsTsx = readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8')
  const detailsCss = readFileSync(new URL('./details-panel.css', import.meta.url), 'utf8')
  const kanbanTsx = readFileSync(new URL('./GroupKanbanPanel.tsx', import.meta.url), 'utf8')
  const kanbanCss = readFileSync(new URL('./group-kanban.css', import.meta.url), 'utf8')

  assert.doesNotMatch(detailsTsx, /details-segmented|selectGroupTab|groupTab|groupPluginTabKey/)
  assert.match(detailsTsx, /group-details-flow/)
  assert.match(detailsTsx, /PluginSlotFrame/)
  assert.match(detailsTsx, /GroupMembersList/)
  assert.match(detailsTsx, /GroupSettingsSection/)

  assert.doesNotMatch(detailsCss, /\.details-segmented|\.group-details-members/)

  assert.doesNotMatch(kanbanTsx, /name="flag"|<select\b/)
  assert.match(kanbanTsx, /ChoicePicker/)
  assert.match(kanbanTsx, /AnchoredMenu/)
  assert.match(kanbanTsx, /Spinner/)
  assert.match(kanbanTsx, /CardSection/)

  assert.doesNotMatch(kanbanCss, /\.kanban-columns|border-left/)
  assert.match(kanbanCss, /\.kanban-review-dot/)
})

test('v3 group sidebar CSS enforces unified 4px spacing scale without negative margins', () => {
  const detailsCss = readFileSync(new URL('./details-panel.css', import.meta.url), 'utf8')
  const kanbanCss = readFileSync(new URL('./group-kanban.css', import.meta.url), 'utf8')
  const groupSectionCss = detailsCss.slice(detailsCss.indexOf('/* Group sidebar:'), detailsCss.indexOf('.group-plugin-sheet-body'))

  assert.doesNotMatch(kanbanCss, /margin[^;]*:-/)
  assert.doesNotMatch(groupSectionCss, /margin[^;]*:-/)

  assert.match(groupSectionCss, /\.details-identity\s*\{[^}]*?padding:\s*28px 16px 16px;/)
  assert.match(groupSectionCss, /\.group-details-flow\s*\{[^}]*?gap:\s*20px;[^}]*?padding:\s*0 16px;/)
  assert.match(groupSectionCss, /\.group-details-flow\s+\.card-section-title\s*\+\s*\.card-section-rows,[\s\S]*?margin-top:\s*8px;/)
  assert.match(groupSectionCss, /\.group-details-flow\s+\.card-section\.folded\s+\.card-section-title\s*\+\s*\.card-section-body\s*\{[^}]*?margin-top:\s*0;/)
  assert.match(groupSectionCss, /\.group-details-flow\s+\.hairline\.inset\s*\{[^}]*?margin:\s*0 14px;/)
  assert.match(groupSectionCss, /\.group-details-flow\s+\.card-row\s*\{[^}]*?padding:\s*12px 14px;/)
  assert.match(groupSectionCss, /\.group-details-flow\s+\.member-row\s*\{[^}]*?padding:\s*12px 14px;/)
  assert.match(groupSectionCss, /\.group-card-action-row\s*\{[^}]*?padding:\s*12px 14px;/)

  assert.match(kanbanCss, /\.kanban-section\s*>\s*\.card-section-title\s*\+\s*\*\s*\{[^}]*?margin-top:\s*8px;/)
  assert.match(kanbanCss, /\.kanban-groups\s*\{[^}]*?gap:\s*16px;/)
  assert.match(kanbanCss, /\.kanban-toolbar\s*\+\s*\.kanban-groups,[\s\S]*?margin-top:\s*12px;/)
  assert.match(kanbanCss, /\.kanban-goal-row\s*\{[^}]*?padding:\s*12px 14px;/)
  assert.match(kanbanCss, /\.kanban-task-row\s*\{[^}]*?padding:\s*12px 14px;/)
})
