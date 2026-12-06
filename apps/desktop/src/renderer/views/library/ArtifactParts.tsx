import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { artifactFrameURL, type Artifact } from '@shared/artifacts'
import type { MenuItem } from '../../components/Menu'
import { useDark, useReduceMotion } from '../../lib/theme'
import type { BotStore } from '../../store/bot-store'
import type { ArtifactHTML } from '../../store/artifacts'
import { useTr } from '../../lib/use-language'
import { buildInlineThemePayload, prepareArtifactDisplayBytes } from '../inline-app-frame-state'
import { pluginThemeSnapshot } from '../plugin-theme'
import './library.css'

/** An artifact in a full-size frame of its own origin (`main/artifacts.ts`), synchronized with host theme and motion. */
export function ArtifactFrame({ id, html, title }: { id: string; html: ArtifactHTML; title: string }) {
  const dark = useDark()
  const reducedMotion = useReduceMotion()
  const theme = dark ? 'dark' : 'light'
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const [shown, setShown] = useState<number | null>(null)

  const readTokens = useCallback(() => {
    if (typeof document === 'undefined') return {}
    return pluginThemeSnapshot(document.documentElement, dark).tokens
  }, [dark])

  const preparedBytes = useMemo(
    () => prepareArtifactDisplayBytes(html.bytes, { theme, reducedMotion, tokens: readTokens() }),
    [html.bytes, readTokens, reducedMotion, theme],
  )

  const postTheme = useCallback(() => {
    iframeRef.current?.contentWindow?.postMessage(
      buildInlineThemePayload(theme, reducedMotion, readTokens()),
      '*',
    )
  }, [readTokens, reducedMotion, theme])

  useEffect(() => {
    let live = true
    void window.codync.artifacts.show(id, preparedBytes).then(() => live && setShown(html.updatedAt), console.error)
    return () => {
      live = false
    }
  }, [id, html.updatedAt, preparedBytes])

  useEffect(() => {
    postTheme()
  }, [postTheme])

  if (shown === null) return null
  return (
    <iframe
      ref={iframeRef}
      className="artifact-frame"
      src={artifactFrameURL(id, shown, false)}
      title={title}
      sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox allow-downloads"
      loading="lazy"
      onLoad={postTheme}
    />
  )
}

/** A title being edited in place: Return keeps it, Escape leaves it as it was. */
export function TitleField({ initial, className, done }: { initial: string; className: string; done: (title: string | null) => void }) {
  const tr = useTr()
  const [draft, setDraft] = useState(initial)
  const finished = useRef(false)
  const finish = (title: string | null) => {
    if (finished.current) return
    finished.current = true
    done(title && title !== initial ? title : null)
  }
  return (
    <input
      className={className}
      autoFocus
      value={draft}
      maxLength={200}
      aria-label={tr('Artifact title')}
      placeholder={tr('Artifact title')}
      onFocus={(e) => e.currentTarget.select()}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={() => finish(draft.trim())}
      onKeyDown={(e) => {
        if (e.key === 'Enter') finish(draft.trim())
        if (e.key === 'Escape') {
          // Escape cancels the rename, not the artifact behind it.
          e.stopPropagation()
          finish(null)
        }
      }}
    />
  )
}

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error))

/** Renames an artifact; what went wrong goes to `onError`. */
export function renameArtifact(store: BotStore, artifact: Artifact, title: string | null, onError: (message: string | null) => void) {
  if (title) store.artifacts.rename(store.client, artifact.botId, artifact.id, title).then(() => onError(null), (e: unknown) => onError(errorText(e)))
}

/** The artifact's share menu: Save as HTML (the native Save dialog) and Open in browser. */
export function artifactShareItems(store: BotStore, artifact: Artifact, onError: (message: string | null) => void): MenuItem[] {
  const run = (work: () => Promise<void>) => () => void work().then(() => onError(null), (e: unknown) => onError(errorText(e)))
  return [
    { title: 'Save as HTML', icon: 'arrow.down.to.line', action: run(() => store.artifacts.save(store.client, artifact)) },
    { title: 'Open in browser', icon: 'safari', action: run(() => store.artifacts.openInBrowser(store.client, artifact)) },
  ]
}
