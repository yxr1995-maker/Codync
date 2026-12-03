import {
  parseSettingsSchema,
  validateSettingsValue,
  type SettingsField,
  type SettingsValidationResult,
} from '../../../shared/plugin-slots.ts'

export interface PluginSettingsBridge {
  getPluginSettings(pluginId: string): Promise<Record<string, unknown>>
  setPluginSettings(pluginId: string, value: Record<string, unknown>): Promise<Record<string, unknown>>
}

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
  if (field.enum?.length && raw === '') {
    delete next[field.key]
    return next
  }
  if (field.type === 'boolean') {
    next[field.key] = Boolean(raw)
    return next
  }
  if (field.type === 'number' || field.type === 'integer') {
    if (raw === '') {
      delete next[field.key]
      return next
    }
    const num = typeof raw === 'number' ? raw : Number(raw)
    if (!Number.isFinite(num)) {
      delete next[field.key]
      return next
    }
    next[field.key] = field.type === 'integer' ? Math.trunc(num) : num
    return next
  }
  next[field.key] = String(raw)
  return next
}

export async function loadPluginSettingsForm(
  store: Pick<PluginSettingsBridge, 'getPluginSettings'>,
  pluginId: string,
  fields: readonly SettingsField[],
): Promise<Record<string, unknown>> {
  const loaded = await store.getPluginSettings(pluginId)
  return { ...defaultsFromFields(fields), ...loaded }
}

export async function savePluginSettingsForm(
  store: Pick<PluginSettingsBridge, 'setPluginSettings'>,
  pluginId: string,
  fields: readonly SettingsField[],
  values: Record<string, unknown>,
): Promise<{ ok: true; value: Record<string, unknown> } | { ok: false; error: string }> {
  const validation = validatePluginSettings(fields, values)
  if (!validation.ok) {
    return { ok: false, error: validation.errors[0] ?? 'Invalid value' }
  }
  const saved = await store.setPluginSettings(pluginId, values)
  return { ok: true, value: saved }
}
