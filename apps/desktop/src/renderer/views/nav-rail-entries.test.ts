import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { railEntries } from './nav-rail-entries.ts'

test('the left rail holds only Codync destinations, never a plugin slot', () => {
  const entries = railEntries(true)
  assert.deepEqual(entries.map((entry) => entry.id), ['bots', 'threads', 'workflows', 'computers', 'network', 'extensions', 'usage'])
  assert.ok(entries.every((entry) => !String(entry.id).startsWith('plugin:')))
  assert.ok(railEntries(false).every((entry) => entry.id !== 'workflows'))
})

test('NavRail no longer accepts or renders plugin instances', () => {
  const source = readFileSync(new URL('./NavRail.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(source, /pluginSlots|PluginNavSlotEntry|data-plugin-id|PluginPageKey/)
})
