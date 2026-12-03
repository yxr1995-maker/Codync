import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  defaultsFromFields,
  fieldsFromPluginSettings,
  setFieldValue,
  validatePluginSettings,
} from './plugin-settings-form.ts'

test('fieldsFromPluginSettings parses schema fields', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    required: ['name'],
    properties: {
      name: { type: 'string', title: 'Name' },
      count: { type: 'integer', minimum: 1, maximum: 9, default: 2 },
      enabled: { type: 'boolean', default: true },
      mode: { type: 'string', enum: ['a', 'b'] },
    },
  })
  assert.equal(fields.length, 4)
  assert.equal(fields.find((field) => field.key === 'name')?.required, true)
  assert.deepEqual(defaultsFromFields(fields), { count: 2, enabled: true })
})

test('validatePluginSettings reports required and type errors', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    required: ['name'],
    properties: {
      name: { type: 'string' },
      count: { type: 'integer' },
    },
  })
  assert.equal(validatePluginSettings(fields, {}).ok, false)
  assert.equal(validatePluginSettings(fields, { name: 'x', count: 1 }).ok, true)
  assert.equal(validatePluginSettings(fields, { name: 'x', count: 1.5 }).ok, false)
})

test('setFieldValue updates typed fields', () => {
  const fields = fieldsFromPluginSettings({
    type: 'object',
    properties: {
      enabled: { type: 'boolean' },
      count: { type: 'integer' },
      name: { type: 'string' },
    },
  })
  const enabled = fields.find((field) => field.key === 'enabled')!
  const count = fields.find((field) => field.key === 'count')!
  const name = fields.find((field) => field.key === 'name')!
  assert.deepEqual(setFieldValue({}, enabled, true), { enabled: true })
  assert.deepEqual(setFieldValue({}, count, 3.8), { count: 3 })
  assert.deepEqual(setFieldValue({}, name, 'hi'), { name: 'hi' })
})
