import { useEffect, useMemo, useState } from 'react'
import type { BotStore } from '../../store/bot-store'
import { Button, CardForm, CardSection, Spinner } from '../../components/Controls'
import { DialogButton, ModalHeader, SheetPage, useDismiss } from '../../components/Overlay'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { Field } from '../marketplace/pieces'
import { BundleManifestCard } from './BundleManifestCard'
import {
  canInstallBundle,
  installPluginBundle,
  previewPluginInstall,
  validatePluginInstall,
  type PluginBundleInstallState,
  type PluginInstallPreviewResponse,
} from './plugin-install'
import { errorText } from './parts'

/** Two-step install: the host writes nothing until a preview has been read and confirmed. */
export function PluginInstallSheet({ store }: { store: BotStore }) {
  const tr = useTr()
  const dismiss = useDismiss()
  const [source, setSource] = useState('')
  const [subpath, setSubpath] = useState('')
  const [overwrite, setOverwrite] = useState(false)
  const [enable, setEnable] = useState(true)
  const [phase, setPhase] = useState<PluginBundleInstallState>('idle')
  const [preview, setPreview] = useState<PluginInstallPreviewResponse | null>(null)
  const [error, setError] = useState<string | null>(null)
  const validation = useMemo(() => validatePluginInstall({ source, subpath }), [source, subpath])
  const busy = phase === 'previewing' || phase === 'installing'

  // A different source is a different bundle: never let an old manifest be installed.
  useEffect(() => {
    setPhase('idle')
    setPreview(null)
    setError(null)
  }, [source, subpath])

  const previewBundle = async () => {
    if (!validation.ok || busy) return
    setPhase('previewing')
    setError(null)
    setPreview(null)
    try {
      const client = await store.ready()
      setPreview(await previewPluginInstall(client, validation.source, validation.subpath))
      setPhase('previewed')
    } catch (e) {
      setError(`${tr("Couldn't read bundle")}: ${errorText(e)}`)
      setPhase('error')
    }
  }

  const installBundle = async () => {
    if (!canInstallBundle(phase, preview, validation) || !validation.ok) return
    setPhase('installing')
    setError(null)
    try {
      const client = await store.ready()
      await installPluginBundle(client, validation.source, validation.subpath, overwrite, enable)
      await store.syncPlugins(true)
      setPhase('installed')
    } catch (e) {
      setError(`${tr("Couldn't install bundle")}: ${errorText(e)}`)
      setPhase('error')
    }
  }

  const reset = () => {
    setSource('')
    setSubpath('')
    setOverwrite(false)
    setEnable(true)
    setPreview(null)
    setError(null)
    setPhase('idle')
  }

  return (
    <SheetPage>
      <ModalHeader icon="puzzlepiece" title={tr('Install plugin')} trailing={busy ? <Spinner /> : undefined} />
      <CardForm>
        <CardSection footer={tr('Paste a GitHub repository URL or a local folder path. Preview the bundle before installing.')}>
          <Field value={source} onChange={setSource} placeholder="GitHub repository URL or local folder path" label="Source" />
          <Field value={subpath} onChange={setSubpath} placeholder="Optional subpath" label="Subpath" />
        </CardSection>
        {phase === 'previewed' && preview ? (
          <BundleManifestCard
            preview={preview}
            overwrite={overwrite}
            enable={enable}
            onOverwrite={setOverwrite}
            onEnable={setEnable}
          />
        ) : null}
        {phase === 'installed' ? (
          <CardSection>
            <Text size="body" tone="text">{tr('Bundle installed.')}</Text>
          </CardSection>
        ) : null}
        {error ? (
          <CardSection>
            <Text size="caption" tone="danger">{error}</Text>
          </CardSection>
        ) : null}
      </CardForm>
      <div className="bundle-install-footer">
        <DialogButton onClick={dismiss}>{tr('Close')}</DialogButton>
        {phase === 'installed' ? <DialogButton onClick={reset}>{tr('Install another')}</DialogButton> : null}
        {phase === 'installed' ? null : phase !== 'previewed' ? (
          <Button kind="secondary" disabled={!validation.ok || busy} onClick={() => void previewBundle()}>
            {phase === 'previewing' ? tr('Previewing…') : tr('Preview bundle')}
          </Button>
        ) : (
          <Button
            kind="primary"
            disabled={!canInstallBundle(phase, preview, validation)}
            onClick={() => void installBundle()}
          >
            {tr('Install bundle')}
          </Button>
        )}
      </div>
    </SheetPage>
  )
}
