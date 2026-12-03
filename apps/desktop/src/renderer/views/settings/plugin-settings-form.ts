import {
  parseSettingsSchema,
  validateSettingsValue,
  type SettingsField,
  type SettingsValidationResult,
} from '../../../shared/plugin-slots.ts'

export function fieldsFromPluginSettings(schema: unknown): SettingsField[] {
  return parseSettingsSchema(schema)
}

export function defaultsFromFields(fields: readonly SettingsField[]): Record<string, unknown> {
  const out: Record<string, unknown> = {}
  for (const field of fields) {
    if ('default' in field) out[field.key] = field.default
  }
  return out
}

export function validatePluginSettings(
  fields: readonly SettingsField[],
  value: unknown,
): SettingsValidationResult {
  return validateSettingsValue(fields, value)
}

export function setFieldValue(
  current: Record<string, unknown>,
  field: SettingsField,
  raw: string | boolean | number,
): Record<string, unknown> {
  const next = { ...current }
  if (field.type === 'boolean') {
    next[field.key] = Boolean(raw)
    return next
  }
  if (field.type === 'number' || field.type === 'integer') {
    const num = typeof raw === 'number' ? raw : Number(raw)
    next[field.key] = field.type === 'integer' ? Math.trunc(num) : num
    return next
  }
  next[field.key] = String(raw)
  return next
}
