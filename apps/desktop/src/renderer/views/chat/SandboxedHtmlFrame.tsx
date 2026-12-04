import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import './sandboxed-html-frame.css'

export type SandboxLeaveReason = 'navigation' | 'securitypolicyviolation'

export interface SandboxedHtmlFrameProps {
  html: string
  title?: string
  className?: string
  height?: number
  onLeave?: (reason: SandboxLeaveReason, detail?: string) => void
}

export const STRICT_INNER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; frame-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'"

export const OUTER_SHELL_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'"

export const SANDBOX_HOST_PATH = './sandboxed-html-host.html'

export function resolveSandboxHostUrl(baseHref?: string): string {
  const ref = baseHref ?? (typeof window !== 'undefined' ? window.location.href : undefined)
  if (!ref) return SANDBOX_HOST_PATH
  try {
    return new URL('sandboxed-html-host.html', ref).href
  } catch {
    return SANDBOX_HOST_PATH
  }
}

export function serializeForInlineScript(value: unknown): string {
  return JSON.stringify(value)
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
}

export function injectStrictCspAndMonitor(rawHtml: string, channelId: string): string {
  const monitorScript = `<script>(function(){document.addEventListener('securitypolicyviolation',function(e){try{window.parent.postMessage({channelId:${serializeForInlineScript(channelId)},type:'csp',violatedDirective:e.violatedDirective||''},'*')}catch(_err){}},true);})();<\/script>`
  const headInjection = `<meta http-equiv="Content-Security-Policy" content="${STRICT_INNER_CSP}">${monitorScript}`

  if (/<head[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<head([^>]*)>/i, `<head$1>${headInjection}`)
  }
  if (/<html[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<html([^>]*)>/i, `<html$1><head>${headInjection}</head>`)
  }
  return `<!DOCTYPE html><html><head><meta charset="utf-8">${headInjection}</head><body>${rawHtml}</body></html>`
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
  const channelId = useId()
  const outerIframeRef = useRef<HTMLIFrameElement>(null)
  const outerLoadsRef = useRef(0)
  const outerReadyRef = useRef(false)
  const [blocked, setBlocked] = useState<{ reason: SandboxLeaveReason; detail?: string } | null>(null)

  const innerHtml = useMemo(() => injectStrictCspAndMonitor(html, channelId), [html, channelId])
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
