import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  defaultsFromFields,
  fieldsFromPluginSettings,
  loadPluginSettingsForm,
  savePluginSettingsForm,
  setFieldValue,
  validatePluginSettings,
  type PluginSettingsBridge,
} from './plugin-settings-form.ts'

test('fieldsFromPluginSettings parses all schema field types and descriptions', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    required: ['name'],
    properties: {
      name: { type: 'string', title: 'Name', description: 'Display label', minLength: 2, maxLength: 20 },
      count: { type: 'integer', title: 'Count', description: 'Items', minimum: 1, maximum: 9, default: 2 },
      ratio: { type: 'number', minimum: 0, maximum: 1, default: 0.5 },
      enabled: { type: 'boolean', description: 'Toggle feature', default: true },
      mode: { type: 'string', enum: ['a', 'b'], description: 'Execution mode' },
    },
  })
  assert.equal(fields.length, 5)
  assert.equal(fields.find((field) => field.key === 'name')?.required, true)
  assert.equal(fields.find((field) => field.key === 'name')?.description, 'Display label')
  assert.equal(fields.find((field) => field.key === 'mode')?.description, 'Execution mode')
  assert.deepEqual(defaultsFromFields(fields), { count: 2, ratio: 0.5, enabled: true })
})

test('validatePluginSettings reports required, type, and range errors', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    required: ['name'],
    properties: {
      name: { type: 'string', minLength: 2 },
      count: { type: 'integer', minimum: 1, maximum: 10 },
      level: { type: 'number', enum: [1, 2, 3] },
    },
  })
  assert.equal(validatePluginSettings(fields, {}).ok, false)
  assert.equal(validatePluginSettings(fields, { name: 'x', count: 1 }).ok, false)
  assert.equal(validatePluginSettings(fields, { name: 'xy', count: 1, level: 2 }).ok, true)
  assert.equal(validatePluginSettings(fields, { name: 'xy', count: 1.5 }).ok, false)
  assert.equal(validatePluginSettings(fields, { name: 'xy', count: 11 }).ok, false)
  assert.equal(validatePluginSettings(fields, { name: 'xy', count: 1, level: 9 }).ok, false)
})

test('setFieldValue updates typed fields and clears optional numeric/enum fields cleanly', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    properties: {
      enabled: { type: 'boolean' },
      count: { type: 'integer' },
      ratio: { type: 'number' },
      name: { type: 'string' },
      mode: { type: 'string', enum: ['fast', 'safe'] },
    },
  })
  const enabled = fields.find((field) => field.key === 'enabled')!
  const count = fields.find((field) => field.key === 'count')!
  const ratio = fields.find((field) => field.key === 'ratio')!
  const name = fields.find((field) => field.key === 'name')!
  const mode = fields.find((field) => field.key === 'mode')!

  assert.deepEqual(setFieldValue({}, enabled, true), { enabled: true })
  assert.deepEqual(setFieldValue({}, count, 3.8), { count: 3 })
  assert.deepEqual(setFieldValue({ count: 3 }, count, ''), {})
  assert.deepEqual(setFieldValue({}, ratio, 0.25), { ratio: 0.25 })
  assert.deepEqual(setFieldValue({}, name, 'hi'), { name: 'hi' })
  assert.deepEqual(setFieldValue({ mode: 'fast' }, mode, ''), {})
})

test('loadPluginSettingsForm and savePluginSettingsForm round-trip via host settings API only', async () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    required: ['limit'],
    properties: {
      limit: { type: 'integer', minimum: 1, maximum: 10, default: 5 },
      mode: { type: 'string', enum: ['auto', 'manual'], default: 'auto' },
    },
  })
  let persisted: Record<string, unknown> = { limit: 7 }
  const calls: string[] = []
  const store: PluginSettingsBridge = {
    async getPluginSettings(pluginId) {
      calls.push(`get:${pluginId}`)
      return persisted
    },
    async setPluginSettings(pluginId, value) {
      calls.push(`set:${pluginId}`)
      persisted = value
      return persisted
    },
  }

  const loaded = await loadPluginSettingsForm(store, 'demo.settings', fields)
  assert.deepEqual(loaded, { limit: 7, mode: 'auto' })

  const invalid = await savePluginSettingsForm(store, 'demo.settings', fields, { limit: 99, mode: 'auto' })
  assert.equal(invalid.ok, false)
  assert.deepEqual(calls, ['get:demo.settings'])

  const valid = await savePluginSettingsForm(store, 'demo.settings', fields, { limit: 3, mode: 'manual' })
  assert.deepEqual(valid, { ok: true, value: { limit: 3, mode: 'manual' } })
  assert.deepEqual(persisted, { limit: 3, mode: 'manual' })
  assert.deepEqual(calls, ['get:demo.settings', 'set:demo.settings'])
})
