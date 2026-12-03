import { useEffect, useId, useMemo, useRef, useState } from 'react'
import './sandboxed-html-frame.css'

export type SandboxLeaveReason = 'navigation' | 'securitypolicyviolation'

export interface SandboxedHtmlFrameProps {
  html: string
  title?: string
  className?: string
  height?: number
  onLeave?: (reason: SandboxLeaveReason, detail?: string) => void
}

const STRICT_INNER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; frame-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'"

const OUTER_SHELL_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src about:srcdoc; base-uri 'none'; form-action 'none'; connect-src 'none'"

function serializeForInlineScript(value: unknown): string {
  return JSON.stringify(value)
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
}

function injectStrictCspAndMonitor(rawHtml: string, channelId: string): string {
  const monitorScript = `<script>(function(){document.addEventListener('securitypolicyviolation',function(e){try{window.parent.postMessage({channelId:${serializeForInlineScript(channelId)},type:'csp',violatedDirective:e.violatedDirective||''},'*')}catch(_err){}},true);})();</script>`
  const headInjection = `<meta http-equiv="Content-Security-Policy" content="${STRICT_INNER_CSP}">${monitorScript}`

  if (/<head[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<head([^>]*)>/i, `<head$1>${headInjection}`)
  }
  if (/<html[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<html([^>]*)>/i, `<html$1><head>${headInjection}</head>`)
  }
  return `<!DOCTYPE html><html><head><meta charset="utf-8">${headInjection}</head><body>${rawHtml}</body></html>`
}

function buildOuterHostDoc(innerHtml: string, channelId: string, title: string): string {
  const safeTitle = title.replace(/[<>&"]/g, '')
  return `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="${OUTER_SHELL_CSP}">
<title>${safeTitle}</title>
<style>html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:transparent;}iframe{display:block;width:100%;height:100%;border:0;}</style>
</head>
<body>
<iframe id="inner" sandbox="allow-scripts" referrerpolicy="no-referrer" title="${safeTitle}"></iframe>
<script>
(function(){
  var channelId = ${serializeForInlineScript(channelId)};
  var inner = document.getElementById('inner');
  var loads = 0;
  function notifyParent(kind, detail) {
    try {
      window.parent.postMessage({ channelId: channelId, type: kind, detail: detail || '' }, '*');
    } catch (_err) {}
  }
  document.addEventListener('securitypolicyviolation', function(e) {
    notifyParent('csp', e.violatedDirective || '');
  }, true);
  window.addEventListener('message', function(ev) {
    if (ev.source === inner.contentWindow && ev.data && ev.data.channelId === channelId && ev.data.type === 'csp') {
      notifyParent('csp', ev.data.violatedDirective || '');
    }
  });
  inner.addEventListener('load', function() {
    loads += 1;
    if (loads > 1) {
      notifyParent('navigation', 'unexpected inner frame navigation');
    }
  });
  inner.srcdoc = ${serializeForInlineScript(innerHtml)};
})();
</script>
</body>
</html>`
}

/**
 * Double-sandboxed HTML viewer modeled after n8n-io/nod `SandboxedFrame`.
 * Both outer and inner iframes enforce `sandbox="allow-scripts"` without same-origin privileges.
 * Unmounts immediately and triggers `onLeave` on unexpected navigation or CSP violations.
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
  const [blocked, setBlocked] = useState<{ reason: SandboxLeaveReason; detail?: string } | null>(null)

  const outerSrcDoc = useMemo(() => {
    const innerHtml = injectStrictCspAndMonitor(html, channelId)
    return buildOuterHostDoc(innerHtml, channelId, title)
  }, [html, channelId, title])

  useEffect(() => {
    outerLoadsRef.current = 0
    setBlocked(null)
  }, [outerSrcDoc])

  useEffect(() => {
    function handleMessage(event: MessageEvent) {
      const iframeWin = outerIframeRef.current?.contentWindow
      if (!iframeWin || event.source !== iframeWin) return
      const payload = event.data as { channelId?: unknown; type?: unknown; detail?: unknown } | null
      if (!payload || typeof payload !== 'object' || payload.channelId !== channelId) return

      if (payload.type === 'navigation' || payload.type === 'csp') {
        const reason: SandboxLeaveReason = payload.type === 'csp' ? 'securitypolicyviolation' : 'navigation'
        const detail = typeof payload.detail === 'string' ? payload.detail : undefined
        setBlocked({ reason, detail })
        onLeave?.(reason, detail)
      }
    }

    window.addEventListener('message', handleMessage)
    return () => window.removeEventListener('message', handleMessage)
  }, [channelId, onLeave])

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
        srcDoc={outerSrcDoc}
        onLoad={() => {
          outerLoadsRef.current += 1
          if (outerLoadsRef.current > 1) {
            setBlocked({ reason: 'navigation', detail: 'unexpected outer frame navigation' })
            onLeave?.('navigation', 'unexpected outer frame navigation')
          }
        }}
      />
    </div>
  )
}
