import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

// The renderer has no DOM test environment, so the task line's menu is held by its source: the line moved out of the
// bubble, and its wrapper must still open the message's menu (Reply, Show what it did) rather than a bare fragment
// that loses it.
const rows = readFileSync(new URL('./ChatRows.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('./chat.css', import.meta.url), 'utf8')

test("the task line opens the message's own right-click menu, not a bare line", () => {
  assert.match(rows, /\{groupTask \? \(\s*<Bubble className="group-task-message" reactions=\{reactions\} items=\{menuItems\}>/)
  // The bubble and the task line share one item builder, so the two can't drift apart.
  assert.equal(rows.match(/items=\{menuItems\}/g)?.length, 2)
  const items = rows.match(/const menuItems = \(selection: string\): MenuItem\[\] => \[([\s\S]*?)\n {2}\]/)
  assert.ok(items, 'the shared menu items are built in one place')
  assert.match(items[1], /title: 'Reply'/)
  assert.match(items[1], /title: 'Show what it did'/)
})

test('the menu wrapper adds no box, so the task row keeps its layout', () => {
  assert.match(css, /\.group-task-message \{\s*display: contents;\s*\}/)
})
