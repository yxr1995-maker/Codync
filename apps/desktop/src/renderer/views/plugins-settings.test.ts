import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { PluginSummary } from '@shared/models'
import {
  pluginCapabilities,
  pluginMount,
  pluginRowFacts,
  runningPluginCount,
} from './settings/plugin-settings.ts'

const plugin: PluginSummary = {
  id: 'org-chart',
  name: 'Org Chart',
  version: '1.2.0',
  apiVersion: 'codync/plugin/v1',
  state: 'running',
  enabled: true,
  crashCount: 0,
  scopes: ['bots:read', 'plugin:rpc', 'plugin:storage:read'],
  slots: [{ slot: 'main-nav', title: 'Org Chart', icon: 'flowchart', entry: 'index.html' }],
  ui: { entry: 'index.html', bundleHash: 'abc123def456', slots: ['main-nav'] },
}

test('plugin rows show human facts only: no internal id, bundle hash or raw scopes', () => {
  const facts = pluginRowFacts(plugin)
  const visible = JSON.stringify(facts)
  assert.doesNotMatch(visible, /org-chart|abc123def456|bundleHash|ui:/)
  assert.doesNotMatch(visible, /bots:read|plugin:rpc|plugin:storage:read/)
  assert.deepEqual(facts.capabilities, ['Read bot information', 'Call plugin interfaces', 'Read plugin storage'])
  assert.equal(facts.mountLabel, 'Workbench')
  assert.equal(facts.stateLabel, 'Running')
  assert.equal(facts.running, true)
})

test('unknown scopes stay readable instead of leaking their codes', () => {
  assert.deepEqual(pluginCapabilities(['private:secret']), ['Access restricted capabilities'])
  assert.deepEqual(pluginCapabilities([]), [])
})

test('mount labels cover native slots and fall back to background work', () => {
  assert.equal(pluginMount({ ...plugin, slots: [{ slot: 'right-panel', title: 'Side', icon: 'sidebar.right', entry: 'index.html' }] }).label, 'Right workbench')
  assert.equal(pluginMount({ ...plugin, slots: [{ slot: 'group-details', title: 'Board', icon: 'view_kanban', entry: 'index.html' }] }).label, 'Group details')
  assert.equal(pluginMount({ ...plugin, slots: [{ slot: 'settings', title: 'Settings', icon: 'gearshape', entry: 'index.html' }] }).label, 'Settings page')
  assert.equal(pluginMount({ ...plugin, slots: [], ui: null }).label, 'Background')
})

test('the count is the number of running plugins', () => {
  assert.equal(runningPluginCount([plugin, { ...plugin, id: 'b', state: 'disabled' }, { ...plugin, id: 'c', state: 'running' }]), 2)
})

test('the native settings page uses Switch and keeps internals collapsed', () => {
  const source = readFileSync(new URL('./settings/PluginsSettingsView.tsx', import.meta.url), 'utf8')
  assert.match(source, /<Switch\b/)
  assert.doesNotMatch(source, /plugin\.ui|bundleHash|ui:\$\{|scopes\.map|data-plugin-row/)
  assert.match(source, /expanded \? \(/)
})
