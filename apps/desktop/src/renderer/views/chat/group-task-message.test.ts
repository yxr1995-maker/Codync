import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

// The renderer has no DOM test environment, so the task line's layout and hover actions are held by their source.
const rows = readFileSync(new URL('./ChatRows.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('./chat.css', import.meta.url), 'utf8')
const fold = readFileSync(new URL('./GroupTaskMessage.tsx', import.meta.url), 'utf8')

test('a groupTask system row has no hover reactions, Reply or "..." actions', () => {
  assert.match(rows, /\{groupTask \? \(\s*<GroupTaskMessage task=\{groupTask\} \/>/)
  assert.match(rows, /\{reactions && !groupTask \? <MessageActions className="trailing"/)
  assert.doesNotMatch(css, /\.group-task-message/)
})

test('a single groupTask row and its fold summary keep tight vertical spacing', () => {
  assert.match(css, /\.group-task-line \{\s*display: block;[\s\S]*?margin: 2px 0;\s*padding: 2px 6px;/)
  assert.match(css, /\.group-task-line\.compact \{\s*margin: 0;\s*padding: 1px 4px;/)
  assert.match(css, /\.group-task-fold-details \{\s*display: flex;\s*flex-direction: column;\s*gap: 0;/)
})

test('the fold summary expands and collapses with Motion, highlights failures and keeps task navigation', () => {
  assert.match(fold, /useState\(false\)/)
  assert.match(fold, /onClick=\{\(\) => setExpanded\(\(open\) => !open\)\}/)
  assert.match(fold, /aria-expanded=\{expanded\}/)
  assert.match(fold, /<Reveal show=\{expanded\}>/)
  assert.match(fold, /className=\{`group-task-fold\$\{fold.failed > 0 \? ' has-failure' : ''\}`\}/)
  assert.match(fold, /fold.entries.map\(\(event\) => <GroupTaskMessage key=\{event.id\} task=\{event.task\} compact \/>\)/)
  assert.match(css, /\.group-task-fold\.has-failure \.group-task-fold-summary \{[\s\S]*?color: var\(--danger\);/)
})
