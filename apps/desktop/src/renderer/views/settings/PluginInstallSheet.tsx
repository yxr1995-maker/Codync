import { useEffect, useMemo, useRef, useState } from 'react'
import type { BotStore } from '../../store/bot-store'
import { Button, CardForm, CardSection, Spinner } from '../../components/Controls'
import { ModalHeader, SheetPage } from '../../components/Overlay'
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
  type PluginInstallTarget,
} from './plugin-install'
import { errorText } from './parts'

/** Two-step install: the host writes nothing until a preview has been read and confirmed. */
export function PluginInstallSheet({ store }: { store: BotStore }) {
  const tr = useTr()
  const [source, setSource] = useState('')
  const [subpath, setSubpath] = useState('')
  const [overwrite, setOverwrite] = useState(false)
  const [enable, setEnable] = useState(true)
  const [phase, setPhase] = useState<PluginBundleInstallState>('idle')
  const [preview, setPreview] = useState<PluginInstallPreviewResponse | null>(null)
  const [previewTarget, setPreviewTarget] = useState<PluginInstallTarget | null>(null)
  const [error, setError] = useState<string | null>(null)
  const requestIdRef = useRef(0)
  const validation = useMemo(() => validatePluginInstall({ source, subpath }), [source, subpath])
  const busy = phase === 'previewing' || phase === 'installing'

  // A different source is a different bundle: never let an old manifest be installed.
  useEffect(() => {
    requestIdRef.current += 1
    setPhase('idle')
    setPreview(null)
    setPreviewTarget(null)
    setError(null)
  }, [source, subpath])

  const previewBundle = async () => {
    if (!validation.ok || busy) return
    const requestId = ++requestIdRef.current
    setPhase('previewing')
    setError(null)
    setPreview(null)
    setPreviewTarget(null)
    try {
      const client = await store.ready()
      const answer = await previewPluginInstall(client, validation.source, validation.subpath)
      if (requestId !== requestIdRef.current) return
      setPreview(answer)
      setPreviewTarget({ source: validation.source, subpath: validation.subpath })
      setPhase('previewed')
    } catch (e) {
      if (requestId !== requestIdRef.current) return
      setError(`${tr("Couldn't read bundle")}: ${errorText(e)}`)
      setPhase('error')
    }
  }

  const installBundle = async () => {
    const target = previewTarget
    if (!canInstallBundle(phase, preview, validation, target) || !validation.ok || !target) return
    const requestId = ++requestIdRef.current
    setPhase('installing')
    setError(null)
    try {
      const client = await store.ready()
      await installPluginBundle(client, target.source, target.subpath, overwrite, enable)
      await store.syncPlugins(true)
      if (requestId !== requestIdRef.current) return
      setPhase('installed')
    } catch (e) {
      if (requestId !== requestIdRef.current) return
      setError(`${tr("Couldn't install bundle")}: ${errorText(e)}`)
      setPhase('error')
    }
  }

  const reset = () => {
    requestIdRef.current += 1
    setSource('')
    setSubpath('')
    setOverwrite(false)
    setEnable(true)
    setPreview(null)
    setPreviewTarget(null)
    setError(null)
    setPhase('idle')
  }

  return (
    <SheetPage className="plugin-install-sheet">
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
        {phase === 'installed' ? <Button kind="secondary" onClick={reset}>{tr('Install another')}</Button> : null}
        {phase === 'installed' ? null : phase !== 'previewed' ? (
          <Button kind="secondary" disabled={!validation.ok || busy} onClick={() => void previewBundle()}>
            {phase === 'previewing' ? tr('Previewing…') : tr('Preview bundle')}
          </Button>
        ) : (
          <Button
            kind="primary"
            disabled={!canInstallBundle(phase, preview, validation, previewTarget)}
            onClick={() => void installBundle()}
          >
            {tr('Install bundle')}
          </Button>
        )}
      </div>
    </SheetPage>
  )
}
