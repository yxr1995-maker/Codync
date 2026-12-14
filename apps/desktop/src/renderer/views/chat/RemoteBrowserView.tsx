import { useEffect, useRef, useState } from 'react'
import type { BrowserStatusResponse } from '@shared/bot-browser'
import type { Bot } from '@shared/models'
import { Button, IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useRemoteBrowser } from './use-remote-browser'

export interface RemoteBrowserViewProps {
  bot: Bot
  initialStatus: BrowserStatusResponse | null
  onUnavailable: () => void
}

/**
 * Renders the bot's isolated remote browser stream onto a `<canvas>` with safe URL navigation
 * and a single takeover/hand-back status bar for human login assistance.
 */
export function RemoteBrowserView({ bot, initialStatus, onUnavailable }: RemoteBrowserViewProps) {
  const tr = useTr()
  const stageRef = useRef<HTMLDivElement>(null)
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const keysRef = useRef<HTMLTextAreaElement>(null)

  const {
    phase,
    url,
    title,
    loading,
    canGoBack,
    canGoForward,
    browserState,
    hasFrame,
    takeoverBusy,
    navigate,
    goBack,
    goForward,
    reload,
    takeOver,
    handBackToBot,
    reconnect,
  } = useRemoteBrowser({
    bot,
    initialStatus,
    stageRef,
    canvasRef,
    keysRef,
    onUnavailable,
  })

  const [typedUrl, setTypedUrl] = useState(url)
  const [invalidUrl, setInvalidUrl] = useState(false)
  const addressFocusedRef = useRef(false)
  const submittedRef = useRef(false)

  useEffect(() => {
    if (!addressFocusedRef.current) {
      setTypedUrl(url)
      setInvalidUrl(false)
    }
  }, [url])

  const isLive = phase.kind === 'live'
  const isTakeover = browserState === 'humanTakeover'

  const submitAddress = (e: React.FormEvent) => {
    e.preventDefault()
    if (!isLive) return
    const normalized = navigate(typedUrl)
    if (!normalized) {
      setInvalidUrl(true)
      return
    }
    submittedRef.current = true
    setInvalidUrl(false)
    setTypedUrl(normalized)
    addressFocusedRef.current = false
    if (document.activeElement instanceof HTMLElement) {
      document.activeElement.blur()
    }
  }

  return (
    <div className="remote-browser">
      <div className="browser-bar">
        <IconButton title="Back" icon="chevron.left" size={26} disabled={!isLive || !canGoBack} onClick={goBack} />
        <IconButton title="Forward" icon="chevron.right" size={26} disabled={!isLive || !canGoForward} onClick={goForward} />
        <IconButton title="Reload" icon="arrow.clockwise" size={26} disabled={!isLive} onClick={reload} />
        <form className="browser-form" onSubmit={submitAddress}>
          <input
            className="browser-address selectable"
            value={typedUrl}
            disabled={!isLive}
            onChange={(e) => {
              setTypedUrl(e.target.value)
              if (invalidUrl) setInvalidUrl(false)
            }}
            onFocus={() => {
              addressFocusedRef.current = true
            }}
            onBlur={() => {
              addressFocusedRef.current = false
              if (!submittedRef.current) {
                setTypedUrl(url)
                setInvalidUrl(false)
              }
              submittedRef.current = false
            }}
            placeholder={tr('Web address')}
            aria-label={tr('Web address')}
            aria-invalid={invalidUrl}
            title={title || undefined}
            spellCheck={false}
            autoCapitalize="off"
          />
        </form>
        {loading ? <Spinner size={12} /> : null}
      </div>

      {invalidUrl ? (
        <Text as="div" size="caption" tone="danger" className="browser-note">
          {tr('Only http, https, or about:blank addresses are allowed')}
        </Text>
      ) : null}

      <div className="remote-browser-status" data-takeover={isTakeover ? 'true' : 'false'}>
        <div className="remote-browser-status-info">
          {isTakeover ? (
            <>
              <Icon name="hand.raised" size={13} color="var(--attention)" />
              <Text size="caption" weight="semibold" tone="attention" truncate>
                {tr('You have control')}
              </Text>
            </>
          ) : browserState === 'botActive' ? (
            <>
              <Spinner size={12} />
              <Text size="caption" tone="secondary" truncate>
                {tr('Bot is using the browser')}
              </Text>
            </>
          ) : (
            <>
              <Icon name="lock.shield" size={13} color="var(--secondary)" />
              <Text size="caption" tone="secondary" truncate>
                {tr('Isolated browser')}
              </Text>
            </>
          )}
        </div>
        {isTakeover ? (
          <Button kind="primary" className="remote-browser-action" disabled={!isLive || takeoverBusy} onClick={handBackToBot}>
            Done, hand back to bot
          </Button>
        ) : (
          <Button kind="secondary" className="remote-browser-action" disabled={!isLive || takeoverBusy} onClick={takeOver}>
            Take over to sign in
          </Button>
        )}
      </div>

      <div
        ref={stageRef}
        className="remote-browser-stage"
        data-interactive={isTakeover && isLive ? 'true' : undefined}
      >
        <canvas ref={canvasRef} className="remote-browser-canvas" hidden={!hasFrame} />
        <textarea
          ref={keysRef}
          className="remote-browser-keys"
          aria-label={tr('Keyboard for the isolated browser')}
          autoComplete="off"
          autoCorrect="off"
          spellCheck={false}
          tabIndex={-1}
          data-captures-keys={isTakeover && isLive ? '' : undefined}
        />
        {phase.kind === 'connecting' || (phase.kind === 'live' && !hasFrame) ? (
          <div className="remote-browser-overlay">
            <Spinner size={18} />
            <Text size="caption" tone="secondary">
              {tr('Starting isolated browser…')}
            </Text>
          </div>
        ) : null}
        {phase.kind === 'closed' ? (
          <div className="remote-browser-overlay">
            <Text size="body" tone="secondary">
              {tr('Browser session ended')}
            </Text>
            {phase.reason ? (
              <Text size="caption" tone="tertiary">
                {phase.reason}
              </Text>
            ) : null}
            <Button kind="secondary" onClick={reconnect}>
              Reconnect
            </Button>
          </div>
        ) : null}
        {phase.kind === 'error' ? (
          <div className="remote-browser-overlay">
            <Text size="body" tone="danger">
              {phase.message || tr('Isolated browser could not connect')}
            </Text>
            <Button kind="secondary" onClick={reconnect}>
              Retry
            </Button>
          </div>
        ) : null}
      </div>
    </div>
  )
}
