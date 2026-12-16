import { useMemo, useState } from 'react'
import { Button, CardForm, CardSection, IconButton, SegmentedChoice, Spinner } from '../../components/Controls'
import { Dialog, DialogButton, ModalHeader, SheetPage, useDismiss } from '../../components/Overlay'
import { useModel } from '../../lib/observable'
import { useStore } from '../../store/context'
import { errorText, needsSignIn, summarizeSkillImport, validateSkillImport, type ImportSkillsResponse } from './market-models'
import { ErrorText, Field } from './pieces'
import { usePlugins } from './plugins'
import { signInCode } from './sign-in-code'
import { useTr } from '../../lib/use-language'
import { Text } from '../../components/Text'

/** A sign-in with a code (GitHub): the code to paste on its page, before the page opens. */
export function SignInCodeDialog() {
  const tr = useTr()
  const prompt = useModel(signInCode)
  return (
    <Dialog
      open={prompt.code !== null}
      title={prompt.code ?? ''}
      message={tr('Paste this code on the sign-in page that opens next.')}
      actions={[{ title: 'Copy and open', action: () => prompt.open() }]}
      onClose={() => prompt.close()}
    />
  )
}

type Mode = 'command' | 'url' | 'config'

export function CustomConnectorSheet() {
  const store = useStore()
  const tr = useTr()
  const plugins = usePlugins(store)
  const dismiss = useDismiss()
  const [name, setName] = useState('')
  const [mode, setMode] = useState<Mode>('command')
  const [target, setTarget] = useState('')
  const [envText, setEnvText] = useState('')
  const [config, setConfig] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const ready = mode === 'config' ? config.trim() !== '' : name.trim() !== '' && target.trim() !== ''

  const onHost = (template: string) => tr(template).replaceAll('{name}', store.hostName)
  const footer = {
    command: onHost("Runs on {name} in the bot's project folder. Quotes work like in a shell."),
    url: 'A remote MCP server, streamable HTTP or SSE.',
    config: onHost('Paste the MCP config from a README or another app (Claude, Cursor, VS Code). Every server in it is added. Saved on {name} only.'),
  }[mode]

  const save = async () => {
    setSaving(true)
    setError(null)
    const remote = mode === 'url'
    const pairs: Record<string, string> = {}
    for (const line of envText.split('\n')) {
      const at = line.indexOf(remote ? ':' : '=')
      if (at < 0) continue
      const key = line.slice(0, at).trim()
      if (key) pairs[key] = line.slice(at + 1).trim()
    }
    try {
      const added = mode === 'config'
        ? await plugins.importConnectors(config)
        : [await plugins.addConnector({ name, command: remote ? null : target, url: remote ? target : null, env: remote ? {} : pairs, headers: remote ? pairs : {} })]
      for (const c of added) if (needsSignIn(c)) await plugins.signIn(c.id)
      dismiss()
    } catch (e) {
      setError(errorText(e))
    }
    setSaving(false)
  }

  return (
    <SheetPage>
      <ModalHeader icon="point.3.connected.trianglepath.dotted" title={tr(`Custom connector`)} trailing={saving ? <Spinner /> : <IconButton title="Add" icon="plus" disabled={!ready} onClick={() => void save()} />} />
      <CardForm>
        <CardSection footer={footer}>
          <SegmentedChoice selection={mode} onChange={setMode} options={[{ id: 'command', label: tr('Command') }, { id: 'url', label: tr('URL') }, { id: 'config', label: tr('Config') }]} />
          {mode === 'config' ? <Field value={config} onChange={setConfig} placeholder={'{ "mcpServers": { … } }'} lines={[6, 16]} mono /> : null}
          {mode !== 'config' ? <Field value={name} onChange={setName} placeholder="Name" /> : null}
          {mode !== 'config' ? <Field value={target} onChange={setTarget} placeholder={mode === 'url' ? 'https://example.com/mcp' : 'npx -y @scope/server'} mono /> : null}
        </CardSection>
        {mode === 'url' ? (
          <CardSection title="Headers" footer={onHost('Optional, one Name: value per line. Leave empty if the service has you sign in. Saved on {name} only.')}>
            <Field value={envText} onChange={setEnvText} placeholder="Authorization: Bearer …" lines={[2, 6]} mono />
          </CardSection>
        ) : mode === 'command' ? (
          <CardSection title="Environment" footer={onHost('One KEY=value per line. Saved on {name} only.')}>
            <Field value={envText} onChange={setEnvText} placeholder="API_KEY=…" lines={[2, 6]} mono />
          </CardSection>
        ) : null}
        {error ? <CardSection><ErrorText text={error} /></CardSection> : null}
      </CardForm>
    </SheetPage>
  )
}

export function NewSkillSheet() {
  const tr = useTr()
  const store = useStore()
  const plugins = usePlugins(store)
  const dismiss = useDismiss()
  const [name, setName] = useState('')
  const [summary, setSummary] = useState('')
  const [instructions, setInstructions] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const save = async () => {
    setSaving(true)
    try {
      await plugins.addSkill(name, summary, instructions)
      dismiss()
    } catch (e) {
      setError(errorText(e))
    }
    setSaving(false)
  }

  return (
    <SheetPage>
      <ModalHeader
        icon="square.and.pencil"
        title={tr(`New skill`)}
        trailing={saving ? <Spinner /> : <IconButton title="Save" icon="checkmark" disabled={!name.trim() || !instructions.trim()} onClick={() => void save()} />}
      />
      <CardForm>
        <CardSection footer="The bot sees the name and when to use it, and reads the instructions only when a task fits.">
          <Field value={name} onChange={setName} placeholder="Name" />
          <Field value={summary} onChange={setSummary} placeholder="When to use it" lines={[2, 4]} />
        </CardSection>
        <CardSection title="Instructions">
          <Field value={instructions} onChange={setInstructions} placeholder="Step by step, in plain words…" lines={[6, 20]} />
        </CardSection>
        {error ? <CardSection><ErrorText text={error} /></CardSection> : null}
      </CardForm>
    </SheetPage>
  )
}

/** Imports a GitHub repo or local folder into the skill library. Bots keep their skills off. */
export function ImportSkillPackSheet() {
  const tr = useTr()
  const store = useStore()
  const plugins = usePlugins(store)
  const dismiss = useDismiss()
  const [source, setSource] = useState('')
  const [subpath, setSubpath] = useState('')
  const [importing, setImporting] = useState(false)
  const [result, setResult] = useState<ImportSkillsResponse | null>(null)
  const [error, setError] = useState<string | null>(null)
  const validation = useMemo(() => validateSkillImport({ source, subpath }), [source, subpath])
  const summary = useMemo(() => result ? summarizeSkillImport(result) : null, [result])

  const importPack = async () => {
    if (!validation.ok || importing) return
    setImporting(true)
    setError(null)
    setResult(null)
    try {
      setResult(await plugins.importSkills(validation.source, validation.subpath))
    } catch (e) {
      setError(errorText(e))
    }
    setImporting(false)
  }

  const reset = () => {
    setSource('')
    setSubpath('')
    setResult(null)
    setError(null)
  }

  return (
    <SheetPage>
      <ModalHeader
        icon="square.and.arrow.down"
        title={tr('Import skill pack')}
        trailing={importing ? <Spinner /> : undefined}
      />
      <CardForm>
        <CardSection footer={tr('Skills are added to your library and stay off for existing bots until you turn them on.')}>
          <Field
            value={source}
            onChange={setSource}
            placeholder="GitHub repository URL or local folder path"
            label="Source"
          />
          <Field value={subpath} onChange={setSubpath} placeholder="Optional subpath" label="Subpath" />
        </CardSection>
        {summary ? (
          <CardSection title={tr('Import result')}>
            <div className="import-skills-summary">
              <Text tabular>{tr('Added {count}').replaceAll('{count}', String(summary.added))}</Text>
              <Text tabular>{tr('Skipped {count}').replaceAll('{count}', String(summary.skipped))}</Text>
              <Text tabular>{tr('Failed {count}').replaceAll('{count}', String(summary.failed))}</Text>
            </div>
            {result?.skipped.length || result?.errors.length ? (
              <div className="import-skills-details">
                {result?.skipped.map((item) => (
                  <div className="import-skills-detail" key={`${item.name}-${item.id ?? ''}`}>
                    <Text size="body" tone="secondary">{item.name}</Text>
                    <Text size="caption" tone="tertiary">{item.reason}</Text>
                  </div>
                ))}
                {result?.errors.map((item, index) => (
                  <div className="import-skills-detail" key={`${item.path}-${index}`}>
                    <Text size="body" tone="secondary">{item.path}</Text>
                    <Text size="caption" tone="tertiary">{item.error}</Text>
                  </div>
                ))}
              </div>
            ) : null}
          </CardSection>
        ) : null}
        {error ? <CardSection><ErrorText text={error} /></CardSection> : null}
      </CardForm>
      <div className="import-skills-footer">
        <DialogButton onClick={dismiss}>{tr('Close')}</DialogButton>
        {result ? <DialogButton onClick={reset}>{tr('Import another')}</DialogButton> : null}
        <Button kind="primary" disabled={!validation.ok || importing} onClick={() => void importPack()}>
          {importing ? tr('Importing…') : tr('Import')}
        </Button>
      </div>
    </SheetPage>
  )
}
