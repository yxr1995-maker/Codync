import { useEffect, useMemo, useState } from 'react'
import type { PluginSummary } from '@shared/models'
import type { SettingsField } from '@shared/plugin-slots'
import { Button, Switch } from '../../components/Controls'
import { HStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { isPluginApiV2 } from '../plugin-sandbox'
import {
  defaultsFromFields,
  fieldsFromPluginSettings,
  loadPluginSettingsForm,
  savePluginSettingsForm,
  setFieldValue,
  type PluginSettingsBridge,
} from './plugin-settings-form'

export function PluginSettingsForm({
  plugin,
  store,
}: {
  plugin: PluginSummary
  store: PluginSettingsBridge
}) {
  const tr = useTr()
  const v2 = isPluginApiV2(plugin)
  const fields = useMemo(
    () => (v2 ? fieldsFromPluginSettings(plugin.contributes?.settings) : []),
    [plugin.contributes?.settings, v2],
  )
  const [values, setValues] = useState<Record<string, unknown>>(() => defaultsFromFields(fields))
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!v2 || fields.length === 0) return
    let cancelled = false
    setError(null)
    setSaved(false)
    void loadPluginSettingsForm(store, plugin.id, fields).then((merged) => {
      if (cancelled) return
      setValues(merged)
    }).catch((err: { message?: string }) => {
      if (!cancelled) setError(err?.message ?? tr('Invalid value'))
    })
    return () => {
      cancelled = true
    }
  }, [fields, plugin.id, store, tr, v2])

  if (!v2 || fields.length === 0) return null

  const save = async () => {
    setBusy(true)
    setError(null)
    setSaved(false)
    try {
      const result = await savePluginSettingsForm(store, plugin.id, fields, values)
      if (!result.ok) {
        setError(result.error)
        return
      }
      setSaved(true)
    } catch (err) {
      setError((err as { message?: string })?.message ?? tr('Invalid value'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="plugin-settings-form">
      <Text size="caption" tone="tertiary">{tr('Plugin settings')}</Text>
      {fields.map((field) => (
        <PluginSettingsField
          key={field.key}
          field={field}
          value={values[field.key]}
          onChange={(next) => {
            setSaved(false)
            setError(null)
            setValues((current) => setFieldValue(current, field, next))
          }}
        />
      ))}
      {error ? <Text size="caption" tone="attention">{error}</Text> : null}
      <HStack gap={8} align="center" className="plugin-settings-form-actions">
        <Button kind="secondary" disabled={busy} onClick={() => void save()}>
          {tr('Save')}
        </Button>
        {saved ? <Text size="caption" tone="secondary">{tr('Saved')}</Text> : null}
      </HStack>
    </div>
  )
}

function PluginSettingsField({
  field,
  value,
  onChange,
}: {
  field: SettingsField
  value: unknown
  onChange: (value: string | boolean | number) => void
}) {
  const tr = useTr()
  const label = field.title || field.key
  if (field.type === 'boolean') {
    return (
      <div className="plugin-settings-field">
        <Switch
          on={Boolean(value)}
          label={label}
          onChange={(on) => onChange(on)}
        />
        {field.description ? <Text size="caption" tone="tertiary">{field.description}</Text> : null}
      </div>
    )
  }
  if (field.enum?.length) {
    const selectedIndex = field.enum.findIndex((option) => Object.is(option, value))
    return (
      <label className="plugin-settings-field">
        <Text size="caption" tone="secondary">{label}{field.required ? ` (${tr('Required')})` : ''}</Text>
        <select
          value={selectedIndex >= 0 ? String(selectedIndex) : ''}
          onChange={(event) => {
            const raw = event.target.value
            if (raw === '') {
              onChange('')
              return
            }
            const option = field.enum?.[Number(raw)]
            if (typeof option === 'string' || typeof option === 'number' || typeof option === 'boolean') {
              onChange(option)
            }
          }}
        >
          {!field.required ? <option value="">—</option> : null}
          {field.enum.map((option, idx) => (
            <option key={`${idx}:${String(option)}`} value={String(idx)}>
              {String(option)}
            </option>
          ))}
        </select>
        {field.description ? <Text size="caption" tone="tertiary">{field.description}</Text> : null}
      </label>
    )
  }
  if (field.type === 'number' || field.type === 'integer') {
    return (
      <label className="plugin-settings-field">
        <Text size="caption" tone="secondary">{label}{field.required ? ` (${tr('Required')})` : ''}</Text>
        <input
          type="number"
          value={typeof value === 'number' ? value : ''}
          min={field.minimum}
          max={field.maximum}
          step={field.type === 'integer' ? 1 : 'any'}
          onChange={(event) => onChange(event.target.value === '' ? '' : Number(event.target.value))}
        />
        {field.description ? <Text size="caption" tone="tertiary">{field.description}</Text> : null}
      </label>
    )
  }
  return (
    <label className="plugin-settings-field">
      <Text size="caption" tone="secondary">{label}{field.required ? ` (${tr('Required')})` : ''}</Text>
      <input
        type="text"
        value={typeof value === 'string' ? value : value == null ? '' : String(value)}
        minLength={field.minLength}
        maxLength={field.maxLength}
        onChange={(event) => onChange(event.target.value)}
      />
      {field.description ? <Text size="caption" tone="tertiary">{field.description}</Text> : null}
    </label>
  )
}
