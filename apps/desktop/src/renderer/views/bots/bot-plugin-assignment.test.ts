import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { PluginSummary } from '@shared/models'
import {
  assignable,
  connectorSource,
  disablePluginAssignment,
  enablePluginAssignment,
  pluginAssignment,
  pluginFormatLabel,
  pluginSelection,
  pluginTally,
  skillGroups,
} from './bot-plugin-assignment.ts'

const plugin = (id: string, includedSkills: string[], includedConnectors: string[] = []): PluginSummary => ({
  id, name: id, version: '1.0.0', apiVersion: 'codync/plugin/v2', state: 'running', enabled: true, crashCount: 0,
  includedSkills, includedConnectors,
})

test('plugin selection covers full, partial and off states', () => {
  const assignment = pluginAssignment(plugin('p', ['a', 'b'], ['c']))
  assert.deepEqual(assignment, { id: 'p', name: 'p', skills: ['a', 'b'], connectors: ['c'] })
  assert.equal(pluginSelection(assignment, ['a', 'b', 'c', 'independent']), 'on')
  assert.equal(pluginSelection(assignment, ['a', 'independent']), 'partial')
  assert.equal(pluginSelection(assignment, ['independent']), 'off')
  assert.equal(pluginSelection(pluginAssignment(plugin('empty', [])), []), 'off')
})

test('a plugin tally counts skills and connectors separately', () => {
  const assignment = pluginAssignment(plugin('p', ['a', 'b'], ['c', 'd']))
  assert.deepEqual(pluginTally(assignment, ['a', 'c', 'independent']), {
    skills: 2,
    skillsOn: 1,
    connectors: 2,
    connectorsOn: 1,
    total: 4,
    on: 2,
  })
})

test('only plugins that own skills or connectors are assignable', () => {
  assert.equal(assignable(pluginAssignment(plugin('empty', [], []))), false)
  assert.equal(assignable(pluginAssignment(plugin('skills', ['a']))), true)
  assert.equal(assignable(pluginAssignment(plugin('connectors', [], ['c']))), true)
})

test('turning a plugin off keeps independent picks and ids shared with another plugin', () => {
  const first = pluginAssignment(plugin('first', ['a', 'shared'], ['c']))
  const second = pluginAssignment(plugin('second', ['shared'], ['c']))
  const selected = ['a', 'shared', 'c', 'independent']
  assert.deepEqual(disablePluginAssignment(selected, first.skills, second.skills), ['shared', 'c', 'independent'])
  assert.deepEqual(disablePluginAssignment(selected, first.connectors, second.connectors), ['a', 'shared', 'c', 'independent'])
  assert.deepEqual(disablePluginAssignment(selected, first.skills, []), ['c', 'independent'])
  assert.deepEqual(enablePluginAssignment(['independent'], first.skills), ['independent', 'a', 'shared'])
  assert.deepEqual(enablePluginAssignment(['independent'], first.connectors), ['independent', 'c'])
})

test('skills group by owning plugin, with unowned skills last', () => {
  const groups = skillGroups([{ id: 'a' }, { id: 'b' }, { id: 'own' }], [
    pluginAssignment(plugin('first', ['a', 'b'])),
    pluginAssignment(plugin('second', [])),
  ])
  assert.deepEqual(groups, [
    { id: 'first', label: 'first', skills: ['a', 'b'] },
    { id: '', label: 'Other skills', skills: ['own'] },
  ])
})

test('connector source stays absent for old hosts and independent connectors', () => {
  const assignments = [pluginAssignment(plugin('first', [], ['c']))]
  assert.equal(connectorSource('c', assignments), 'first')
  assert.equal(connectorSource('own', assignments), null)
  assert.equal(connectorSource('c', []), null)
})

test('plugin formats read as ecosystem names and stay quiet when an older host omits them', () => {
  assert.equal(pluginFormatLabel('codex'), 'Codex')
  assert.equal(pluginFormatLabel('claude'), 'Claude')
  assert.equal(pluginFormatLabel('codync'), 'Codync')
  assert.equal(pluginFormatLabel(undefined), null)
})
