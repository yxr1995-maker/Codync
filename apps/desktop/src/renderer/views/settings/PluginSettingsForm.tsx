import { useEffect, useMemo, useState } from 'react'
import type { PluginSummary } from '@shared/models'
import type { SettingsField } from '@shared/plugin-slots'
import { Button, Switch } from '../../components/Controls'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import type { BotStore } from '../../store/bot-store'
import {
  defaultsFromFields,
  fieldsFromPluginSettings,
  setFieldValue,
  validatePluginSettings,
} from './plugin-settings-form'

export function PluginSettingsForm({ plugin, store }: { plugin: PluginSummary; store: BotStore }) {
  const tr = useTr()
  const fields = useMemo(() => fieldsFromPluginSettings(plugin.contributes?.settings), [plugin.contributes?.settings])
  const [values, setValues] = useState<Record<string, unknown>>(() => defaultsFromFields(fields))
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    let cancelled = false
    setError(null)
    void store.getPluginSettings(plugin.id).then((loaded) => {
      if (cancelled) return
      setValues({ ...defaultsFromFields(fields), ...loaded })
    }).catch((err: { message?: string }) => {
      if (!cancelled) setError(err?.message ?? tr('Invalid value'))
    })
    return () => {
      cancelled = true
    }
  }, [fields, plugin.id, store, tr])

  if (fields.length === 0) return null

  const save = async () => {
    const validation = validatePluginSettings(fields, values)
    if (!validation.ok) {
      setError(validation.errors[0] ?? tr('Invalid value'))
      return
    }
    setBusy(true)
    setError(null)
    try {
      await store.setPluginSettings(plugin.id, values)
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
          onChange={(next) => setValues((current) => setFieldValue(current, field, next))}
        />
      ))}
      {error ? <Text size="caption" tone="attention">{error}</Text> : null}
      <Button kind="secondary" disabled={busy} onClick={() => void save()}>
        {tr('Save')}
      </Button>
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
    return (
      <label className="plugin-settings-field">
        <Text size="caption" tone="secondary">{label}{field.required ? ` (${tr('Required')})` : ''}</Text>
        <select
          value={value == null ? '' : String(value)}
          onChange={(event) => onChange(event.target.value)}
        >
          {!field.required ? <option value="">—</option> : null}
          {field.enum.map((option) => (
            <option key={String(option)} value={String(option)}>
              {String(option)}
            </option>
          ))}
        </select>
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
      </label>
    )
  }
  return (
    <label className="plugin-settings-field">
      <Text size="caption" tone="secondary">{label}{field.required ? ` (${tr('Required')})` : ''}</Text>
      <input
        type="text"
        value={typeof value === 'string' ? value : value == null ? '' : String(value)}
        onChange={(event) => onChange(event.target.value)}
      />
    </label>
  )
}
