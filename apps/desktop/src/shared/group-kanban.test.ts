import assert from 'node:assert/strict'
import { test } from 'node:test'
import { emptyKanbanBoard, filterKanbanTasks, moveKanbanTask, parseKanbanBoard, quoteKanbanTask, removeKanbanTask, selectGroupTab, upsertKanbanTask, type KanbanTask } from './group-kanban.ts'

const task: KanbanTask = { id: 'c1', title: '联调', description: '等联调环境', status: 'todo', owner: 'a1', priority: 'normal' }

test('a board from another group never leaks into this one', () => {
  const boards = new Map<string, ReturnType<typeof emptyKanbanBoard>>()
  boards.set('g1', { ...emptyKanbanBoard(), goal: 'Ship', tasks: [task] })
  assert.equal(boards.get('g2'), undefined)
  assert.deepEqual(parseKanbanBoard(boards.get('g1')), { ...emptyKanbanBoard(), goal: 'Ship', tasks: [task] })
})

test('a malformed host answer cannot render unknown columns or priorities', () => {
  const board = parseKanbanBoard({
    goal: 'g',
    tasks: [
      { id: 'ok', title: 't', status: 'unknown', priority: 'urgent', owner: 'a1' },
      { id: '', title: 'bad' },
      null,
    ],
  })
  assert.deepEqual(board.tasks, [{ id: 'ok', title: 't', description: '', status: 'todo', owner: 'a1', priority: 'normal' }])
})

test('the group details tabs are mutually exclusive', () => {
  assert.equal(selectGroupTab('members', 'board'), 'board')
  assert.equal(selectGroupTab('board', 'members'), 'members')
  assert.equal(selectGroupTab('members', 'unknown'), 'members')
})

test('a card moves between columns without losing the rest of the board', () => {
  const board = upsertKanbanTask(upsertKanbanTask({ ...emptyKanbanBoard(), goal: 'g' }, task), { ...task, id: 'c2' })
  const moved = moveKanbanTask(board, 'c1', 'review')
  assert.deepEqual(moved.tasks.map((t) => t.status), ['review', 'todo'])
  assert.equal(moved.goal, 'g')
  assert.deepEqual(removeKanbanTask(moved, 'c1').tasks.map((t) => t.id), ['c2'])
  assert.equal(filterKanbanTasks(moved, 'review', 'all').length, 1)
  assert.equal(filterKanbanTasks(moved, 'all', 'a1').length, 2)
  assert.equal(filterKanbanTasks(moved, 'todo', 'all').length, 1)
  assert.equal(upsertKanbanTask(board, { ...task, title: '新标题' }).tasks.length, 2)
  assert.equal(upsertKanbanTask(board, { ...task, title: '新标题' }).tasks[0].title, '新标题')
})

test('quoting a card appends to an existing draft and never sends it', () => {
  const quoted = quoteKanbanTask('请看', task, '待办')
  assert.equal(quoted, '请看\n【项目看板】联调\n状态：待办\n等联调环境')
  assert.equal(quoteKanbanTask('', task, '待办').startsWith('【项目看板】'), true)
})
