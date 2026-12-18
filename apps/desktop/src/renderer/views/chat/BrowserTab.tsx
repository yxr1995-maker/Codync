import { useCallback, useEffect, useRef, useState } from 'react'
import { resolveBrowserMode, type BrowserStatusResponse } from '@shared/bot-browser'
import { devServerAddress } from '@shared/dev-servers'
import { isGroup, type Bot } from '@shared/models'
import { previewAddress } from '@shared/panel-layout'
import { IconButton, SegmentedChoice, Spinner } from '../../components/Controls'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { analytics, useScreenViewed } from '../../store/analytics'
import { useApp, useStore } from '../../store/context'
import { RemoteBrowserView } from './RemoteBrowserView'
import './browser-tab.css'

/** The address each bot's browser tab shows, kept while the app runs: a tab left and shown again is where it was. */
const shown = new Map<string, string>()

type RemoteProbe =
  | { kind: 'pending' }
  | { kind: 'available'; status: BrowserStatusResponse }
  | { kind: 'unavailable' }

const MODE_OPTIONS: { id: 'remote' | 'local'; label: string }[] = [
  { id: 'remote', label: 'Isolated browser' },
  { id: 'local', label: 'Local preview' },
]

/**
 * A web page beside the chat: probes whether the host supports an isolated remote browser and,
 * when available, renders the Canvas stream + takeover UI (with a single switch back to local dev-server
 * preview when relevant). Falls back silently to the local sandboxed `<iframe>` on older hosts or when
 * Chromium is unavailable.
 */
// ponytail: a frame, so a site that refuses to be framed stays blank (Open in browser shows it); a view of its own
// in the main process when that matters.
export function BrowserTab({ bot, tab }: { bot: Bot; tab: string }) {
  const tr = useTr()
  const store = useStore()
  const app = useApp()
  const online = store.connection.kind === 'online'
  const isLocalComputer = store === app.local
  const groupBot = isGroup(bot)
  const scopeKey = `${store.computer.id}:${bot.id}`

  const [address, setAddress] = useState(() => shown.get(`${bot.id}/${tab}`) ?? '')
  const [typed, setTyped] = useState(address)
  const [refused, setRefused] = useState(false)
  // Refresh loads the page again in a new frame.
  const [turn, setTurn] = useState(0)

  const probeSeqRef = useRef(0)
  const [probe, setProbe] = useState<{ scope: string; state: RemoteProbe }>({
    scope: scopeKey,
    state: { kind: 'pending' },
  })
  const [userChoice, setUserChoice] = useState<{ scope: string; mode: 'remote' | 'local' | null }>({
    scope: scopeKey,
    mode: null,
  })

  useScreenViewed('bot_browser')

  useEffect(() => {
    const seq = ++probeSeqRef.current
    const client = store.client
    if (groupBot || !online || !client) {
      setProbe({ scope: scopeKey, state: { kind: 'unavailable' } })
      return
    }
    setProbe({ scope: scopeKey, state: { kind: 'pending' } })
    let cancelled = false
    void client.browserStatus(bot.id).then(
      (status) => {
        if (cancelled || probeSeqRef.current !== seq) return
        setProbe({
          scope: scopeKey,
          state: status?.available ? { kind: 'available', status } : { kind: 'unavailable' },
        })
      },
      () => {
        // Silent graceful degradation on 404 / Unknown method / unsupported host.
        if (cancelled || probeSeqRef.current !== seq) return
        setProbe({ scope: scopeKey, state: { kind: 'unavailable' } })
      },
    )
    return () => {
      cancelled = true
      probeSeqRef.current += 1
    }
  }, [scopeKey, store.client, online, bot.id, groupBot])

  const handleUnavailable = useCallback(() => {
    setProbe({ scope: scopeKey, state: { kind: 'unavailable' } })
  }, [scopeKey])

  const open = (text: string, from: 'address' | 'dev_server') => {
    const next = previewAddress(text, location.origin)
    setRefused(!next)
    if (!next) return
    shown.set(`${bot.id}/${tab}`, next)
    setAddress(next)
    setTyped(next)
    setTurn((t) => t + 1)
    analytics.track({ event: 'preview_opened', from })
  }

  const servers = bot.devServers.flatMap((server) => {
    const at = devServerAddress(server, isLocalComputer)
    return at ? [{ id: server.id, name: server.name, at }] : []
  })

  const currentProbe = probe.scope === scopeKey ? probe.state : { kind: 'pending' as const }
  const activeChoice = userChoice.scope === scopeKey ? userChoice.mode : null
  const remoteAvailable = currentProbe.kind === 'available'
  const remoteRunning = currentProbe.kind === 'available' && currentProbe.status.running

  const mode = resolveBrowserMode({
    isLocalComputer,
    hasDevServers: servers.length > 0,
    hasSavedLocalUrl: Boolean(address),
    remoteAvailable,
    remoteRunning,
    userChoice: activeChoice,
  })

  const showModeSwitch = remoteAvailable && (isLocalComputer || servers.length > 0 || Boolean(address))

  if (currentProbe.kind === 'pending') {
    return (
      <div className="browser-tab">
        <div className="browser-empty">
          <Spinner size={16} />
        </div>
      </div>
    )
  }

  return (
    <div className="browser-tab">
      {showModeSwitch ? (
        <div className="browser-mode-bar">
          <SegmentedChoice
            selection={mode}
            options={MODE_OPTIONS}
            onChange={(next) => setUserChoice({ scope: scopeKey, mode: next })}
          />
        </div>
      ) : null}

      {remoteAvailable && mode === 'remote' ? (
        <RemoteBrowserView
          key={scopeKey}
          bot={bot}
          initialStatus={currentProbe.status}
          onUnavailable={handleUnavailable}
        />
      ) : (
        <>
          <div className="browser-bar">
            <form className="browser-form" onSubmit={(e) => { e.preventDefault(); open(typed, 'address') }}>
              <input
                className="browser-address selectable"
                value={typed}
                onChange={(e) => setTyped(e.target.value)}
                placeholder={tr('Web address')}
                aria-label={tr('Web address')}
                aria-invalid={refused}
                spellCheck={false}
                autoCapitalize="off"
              />
            </form>
            <IconButton title="Refresh" icon="arrow.clockwise" size={26} disabled={!address} onClick={() => setTurn((t) => t + 1)} />
            <IconButton title="Open in browser" icon="safari" size={26} disabled={!address} onClick={() => window.codync.app.openExternal(address)} />
          </div>
          {refused ? <Text as="div" size="caption" tone="danger" className="browser-note">{tr('That is not a web address')}</Text> : null}
          {address ? (
            <iframe key={turn} className="browser-frame" src={address} title={tr('Preview')} sandbox="allow-scripts allow-same-origin allow-forms" referrerPolicy="no-referrer" />
          ) : (
            <div className="browser-empty">
              <Text as="div" size="body" tone="secondary">{tr('Enter an address to preview a page here')}</Text>
              {servers.length ? (
                <div className="browser-servers">
                  <Text as="div" size="caption" weight="semibold" tone="secondary">{tr('Dev servers')}</Text>
                  {servers.map((server) => (
                    <button key={server.id} type="button" className="panel-choice press" onClick={() => open(server.at, 'dev_server')}>
                      <Text size="body" tone="text" grow truncate>{server.name}</Text>
                      <Text size="caption" tone="secondary" tabular>{server.at.replace(/^https?:\/\//, '')}</Text>
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
          )}
        </>
      )}
    </div>
  )
}
