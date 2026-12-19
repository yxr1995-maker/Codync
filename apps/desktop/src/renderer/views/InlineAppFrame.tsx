import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import { artifactFrameURL } from '@shared/artifacts'
import { Button, IconButton, Spinner } from '../components/Controls'
import { Icon } from '../components/Icon'
import { Text } from '../components/Text'
import { useDark, useReduceMotion } from '../lib/theme'
import { useTr } from '../lib/use-language'
import type { ArtifactHTML } from '../store/artifacts'
import { SandboxedHtmlFrame, type SandboxLeaveReason } from './chat/SandboxedHtmlFrame'
import {
  buildInlineThemePayload,
  clampInlineFrameHeight,
  inlineFramePoolKey,
  isInlineEscapeMessage,
  isInlineFrameMounted,
  parseInlineResizeMessage,
  prepareArtifactDisplayBytes,
} from './inline-app-frame-state'
import { pluginFramePool } from './plugin-frame-pool'
import { pluginThemeSnapshot, type PluginThemeMode } from './plugin-theme'
import './inline-app-frame.css'

export type InlineAppSource =
  | {
      kind: 'artifact'
      id: string
      html: ArtifactHTML
      sandbox?: string
    }
  | {
      kind: 'sandboxed-html'
      id: string
      html: string
      onLeave?: (reason: SandboxLeaveReason, detail?: string) => void
    }

export interface InlineAppFrameProps {
  source: InlineAppSource
  title: string
  theme?: PluginThemeMode
  reducedMotion?: boolean
  active?: boolean
  height?: number
  onExpand?: () => void
  className?: string
}

export function InlineAppFrame({
  source,
  title,
  theme,
  reducedMotion,
  active = true,
  height,
  onExpand,
  className,
}: InlineAppFrameProps) {
  const tr = useTr()
  const hostDark = useDark()
  const hostReduceMotion = useReduceMotion()
  const resolvedTheme: PluginThemeMode = theme ?? (hostDark ? 'dark' : 'light')
  const resolvedReducedMotion = reducedMotion ?? hostReduceMotion

  const instanceId = useId()
  const poolKey = inlineFramePoolKey(source.id, instanceId)
  const containerRef = useRef<HTMLDivElement>(null)
  const viewportRef = useRef<HTMLDivElement>(null)
  const iframeRef = useRef<HTMLIFrameElement>(null)

  const [inView, setInView] = useState(() => typeof IntersectionObserver === 'undefined')
  const [evicted, setEvicted] = useState(false)
  const [interacting, setInteracting] = useState(false)
  const [reportedHeight, setReportedHeight] = useState<number | null>(null)
  const [shown, setShown] = useState<{ id: string; version: number } | null>(null)

  const frameHeight = clampInlineFrameHeight(reportedHeight ?? height)
  const mounted = isInlineFrameMounted({ active, inView, evicted, interacting })

  const artifactVersion = source.kind === 'artifact' ? source.html.updatedAt : null
  const artifactBytes = source.kind === 'artifact' ? source.html.bytes : null

  useEffect(() => {
    setReportedHeight(null)
  }, [source.id, artifactVersion])

  useEffect(() => {
    const node = containerRef.current
    if (!node || typeof IntersectionObserver === 'undefined') return
    const observer = new IntersectionObserver(
      (entries) => {
        const entry = entries[0]
        if (!entry) return
        setInView(entry.isIntersecting)
      },
      { rootMargin: '120px 0px', threshold: 0.01 },
    )
    observer.observe(node)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    return pluginFramePool.onEvict(poolKey, () => {
      setEvicted(true)
      setInteracting(false)
    })
  }, [poolKey])

  useEffect(() => {
    if (!active || !inView) {
      pluginFramePool.release(poolKey)
      setInteracting(false)
      if (!inView) setEvicted(false)
      return
    }
    if (!evicted) {
      pluginFramePool.acquire(poolKey)
    }
  }, [active, evicted, inView, poolKey])

  useEffect(() => () => pluginFramePool.release(poolKey), [poolKey])

  const readThemeTokens = useCallback((): Record<string, string> => {
    if (typeof document === 'undefined') return {}
    return pluginThemeSnapshot(document.documentElement, resolvedTheme === 'dark').tokens
  }, [resolvedTheme])

  const postThemeToFrame = useCallback(() => {
    const frameWin = iframeRef.current?.contentWindow
    if (!frameWin) return
    frameWin.postMessage(
      buildInlineThemePayload(resolvedTheme, resolvedReducedMotion, readThemeTokens()),
      '*',
    )
  }, [readThemeTokens, resolvedReducedMotion, resolvedTheme])

  const preparedArtifactBytes = useMemo(() => {
    if (!artifactBytes) return null
    return prepareArtifactDisplayBytes(artifactBytes, {
      theme: resolvedTheme,
      reducedMotion: resolvedReducedMotion,
      tokens: readThemeTokens(),
    })
  }, [artifactBytes, readThemeTokens, resolvedReducedMotion, resolvedTheme])

  useEffect(() => {
    if (!mounted || source.kind !== 'artifact' || !preparedArtifactBytes || artifactVersion === null) return
    let live = true
    void window.codync.artifacts
      .show(source.id, preparedArtifactBytes)
      .then(() => {
        if (live) setShown({ id: source.id, version: artifactVersion })
      }, console.error)
    return () => {
      live = false
    }
  }, [artifactVersion, mounted, preparedArtifactBytes, source.id, source.kind])

  useEffect(() => {
    if (!mounted || source.kind !== 'artifact') return
    postThemeToFrame()
  }, [mounted, postThemeToFrame, source.kind])

  const deactivate = useCallback(() => {
    setInteracting(false)
  }, [])

  const activate = useCallback(() => {
    if (!mounted) return
    pluginFramePool.touch(poolKey)
    setInteracting(true)
  }, [mounted, poolKey])

  const handleResume = useCallback(() => {
    if (!active || !inView) return
    setEvicted(false)
    pluginFramePool.acquire(poolKey)
    setInteracting(true)
  }, [active, inView, poolKey])

  useEffect(() => {
    if (!mounted) return
    const onMessage = (event: MessageEvent) => {
      const frameWin = iframeRef.current?.contentWindow
      if (!frameWin || event.source !== frameWin) return
      const nextHeight = parseInlineResizeMessage(event.data)
      if (nextHeight !== null) {
        setReportedHeight(nextHeight)
        return
      }
      if (isInlineEscapeMessage(event.data)) {
        setInteracting(false)
        iframeRef.current?.blur()
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [mounted])

  useEffect(() => {
    if (!interacting) return
    const onOutsidePointer = (event: PointerEvent) => {
      if (viewportRef.current && event.target instanceof Node && !viewportRef.current.contains(event.target)) {
        setInteracting(false)
      }
    }
    window.addEventListener('pointerdown', onOutsidePointer, true)
    return () => window.removeEventListener('pointerdown', onOutsidePointer, true)
  }, [interacting])

  const artifactReady =
    source.kind === 'artifact' &&
    shown !== null &&
    shown.id === source.id &&
    shown.version === source.html.updatedAt

  return (
    <div
      ref={containerRef}
      className={className ? `inline-app-frame ${className}` : 'inline-app-frame'}
      style={{ height: frameHeight }}
      aria-label={tr('Interactive preview')}
    >
      {/* Its own bar above the viewport: the iframe and its resting guard never cover the button. */}
      {onExpand ? (
        <div className="inline-app-frame-actions">
          <IconButton
            size={28}
            icon="arrow.up.left.and.arrow.down.right"
            title="Expand in right panel"
            className="inline-app-frame-expand"
            onClick={onExpand}
          />
        </div>
      ) : null}

      {!mounted ? (
        <div className="inline-app-frame-paused" role="status">
          <Icon name="pause.circle" size={20} color="var(--tertiary)" />
          <Text size="caption" tone="secondary">{tr('Preview paused')}</Text>
          <Button kind="secondary" onClick={handleResume}>Resume interaction</Button>
        </div>
      ) : (
        <div
          ref={viewportRef}
          className={`inline-app-frame-viewport ${interacting ? 'interactive' : 'resting'}`}
          tabIndex={0}
          onFocus={() => activate()}
          onBlurCapture={() => {
            requestAnimationFrame(() => {
              const current = viewportRef.current
              if (!current) return
              if (!current.contains(document.activeElement)) deactivate()
            })
          }}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              e.stopPropagation()
              deactivate()
            }
          }}
        >
          {source.kind === 'artifact' ? (
            artifactReady ? (
              <iframe
                ref={iframeRef}
                className={`inline-app-frame-iframe ${interacting ? 'interactive' : 'resting'}`}
                src={artifactFrameURL(source.id, shown.version, true)}
                title={title}
                sandbox={source.sandbox ?? 'allow-scripts allow-same-origin allow-forms'}
                onLoad={postThemeToFrame}
              />
            ) : (
              <div className="inline-app-frame-state">
                <Spinner size={16} />
              </div>
            )
          ) : (
            <SandboxedHtmlFrame
              html={source.html}
              title={title}
              onLeave={source.onLeave}
            />
          )}

          {!interacting ? (
            <div
              className="inline-app-frame-guard"
              aria-hidden
              onPointerDown={() => activate()}
            />
          ) : null}
        </div>
      )}
    </div>
  )
}
