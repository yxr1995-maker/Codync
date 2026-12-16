import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import { useDark } from '../../lib/theme'
import {
  injectStrictCspAndMonitor,
  OUTER_SHELL_CSP,
  resolveSandboxHostUrl,
  SANDBOX_HOST_PATH,
  SANDBOX_THEME_TOKENS,
  sanitizeSandboxThemeTokens,
  serializeForInlineScript,
  STRICT_INNER_CSP,
  type SandboxLeaveReason,
  type SandboxThemeOptions,
} from './sandboxed-html-state'
import './sandboxed-html-frame.css'

export {
  injectStrictCspAndMonitor,
  OUTER_SHELL_CSP,
  resolveSandboxHostUrl,
  SANDBOX_HOST_PATH,
  sanitizeSandboxThemeTokens,
  serializeForInlineScript,
  STRICT_INNER_CSP,
  type SandboxLeaveReason,
  type SandboxThemeOptions,
}

export interface SandboxedHtmlFrameProps {
  html: string
  title?: string
  className?: string
  height?: number
  onLeave?: (reason: SandboxLeaveReason, detail?: string) => void
}

function readHostSandboxThemeTokens(): Record<string, string> {
  if (typeof document === 'undefined' || typeof getComputedStyle !== 'function') return {}
  const style = getComputedStyle(document.documentElement)
  const raw: Record<string, string> = {}
  for (const name of SANDBOX_THEME_TOKENS) {
    const val = style.getPropertyValue(name).trim()
    if (val) raw[name] = val
  }
  return sanitizeSandboxThemeTokens(raw)
}

/**
 * Double-sandboxed HTML viewer modeled after n8n-io/nod `SandboxedFrame`.
 * Loads a standalone static host shell (`sandboxed-html-host.html`) inside an outer
 * `sandbox="allow-scripts"` iframe so the renderer's `default-src 'self'` CSP is not
 * inherited via `srcdoc` to block local HTML preview, while both outer and inner
 * iframes enforce `sandbox="allow-scripts"` without `allow-same-origin` and strict
 * `connect-src 'none'` / `frame-src 'none'` CSP.
 */
export function SandboxedHtmlFrame({
  html,
  title = 'Sandboxed HTML',
  className,
  height,
  onLeave,
}: SandboxedHtmlFrameProps) {
  const dark = useDark()
  const channelId = useId()
  const outerIframeRef = useRef<HTMLIFrameElement>(null)
  const outerLoadsRef = useRef(0)
  const outerReadyRef = useRef(false)
  const [blocked, setBlocked] = useState<{ reason: SandboxLeaveReason; detail?: string } | null>(null)

  const innerHtml = useMemo(
    () => injectStrictCspAndMonitor(html, channelId, { mode: dark ? 'dark' : 'light', tokens: readHostSandboxThemeTokens() }),
    [html, channelId, dark],
  )
  const hostUrl = useMemo(() => resolveSandboxHostUrl(), [])

  const postRender = useCallback(() => {
    const iframeWin = outerIframeRef.current?.contentWindow
    if (!iframeWin || !outerReadyRef.current) return
    iframeWin.postMessage({ channelId, type: 'render', title, html: innerHtml }, '*')
  }, [channelId, innerHtml, title])

  useEffect(() => {
    setBlocked(null)
  }, [innerHtml, title])

  useEffect(() => {
    if (!blocked) postRender()
  }, [blocked, postRender])

  useEffect(() => {
    function handleMessage(event: MessageEvent) {
      const iframeWin = outerIframeRef.current?.contentWindow
      if (!iframeWin || event.source !== iframeWin) return
      const payload = event.data as { channelId?: unknown; type?: unknown; detail?: unknown } | null
      if (!payload || typeof payload !== 'object') return

      if (payload.type === 'ready') {
        outerReadyRef.current = true
        postRender()
        return
      }

      if (payload.channelId !== channelId) return

      if (payload.type === 'navigation' || payload.type === 'csp') {
        const reason: SandboxLeaveReason = payload.type === 'csp' ? 'securitypolicyviolation' : 'navigation'
        const detail = typeof payload.detail === 'string' ? payload.detail : undefined
        outerReadyRef.current = false
        outerLoadsRef.current = 0
        setBlocked({ reason, detail })
        onLeave?.(reason, detail)
      }
    }

    window.addEventListener('message', handleMessage)
    return () => window.removeEventListener('message', handleMessage)
  }, [channelId, onLeave, postRender])

  if (blocked) {
    return (
      <div className={className ? `sandboxed-frame-blocked ${className}` : 'sandboxed-frame-blocked'} role="status">
        <div className="sandboxed-frame-blocked-title">
          Sandbox terminated for safety ({blocked.reason === 'securitypolicyviolation' ? 'CSP violation' : 'navigation attempt'})
        </div>
        <div className="sandboxed-frame-blocked-detail">
          {blocked.detail || 'Blocked an unexpected navigation or Content-Security-Policy violation inside the preview frame.'}
        </div>
      </div>
    )
  }

  return (
    <div
      className={className ? `sandboxed-frame-shell ${className}` : 'sandboxed-frame-shell'}
      style={height !== undefined ? { height } : undefined}
    >
      <iframe
        ref={outerIframeRef}
        className="sandboxed-frame-outer"
        title={title}
        sandbox="allow-scripts"
        referrerPolicy="no-referrer"
        src={hostUrl}
        onLoad={() => {
          outerLoadsRef.current += 1
          if (outerLoadsRef.current > 1) {
            outerReadyRef.current = false
            outerLoadsRef.current = 0
            setBlocked({ reason: 'navigation', detail: 'unexpected outer frame navigation' })
            onLeave?.('navigation', 'unexpected outer frame navigation')
          }
        }}
      />
    </div>
  )
}
