import { useEffect, useState } from 'react'
import type { Backend, Entry } from '@shared/models'
import { Button, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { AgentSheet, AgentTile } from './AgentSheet'
import { ComposioConnectSheet } from './ComposioViews'
import { ConnectorDetailSheet } from './ConnectorDetail'
import { ConnectorCredentialEditor } from './CredentialsView'
import { connectorCardAction, requestTargetConnectorId, shouldShowReconnect } from './connection-request'
import {
  errorText, market,
  type ComposioApp, type ConnectionRequest, type InstalledConnector, type MarketConnector,
} from './market-models'
import { AppLogo, Field, FormSheet, ServiceLogo } from './pieces'
import { pluginsFor, usePlugins } from './plugins'
import { useTr } from '../../lib/use-language'
import { ThreadLine } from '../chat/PermissionCard'


/** Credentials go through the setup API; only the request's state is a chat entry. */
export function ConnectionRequestCard({ entry }: { entry: Entry }) {
  const tr = useTr()
  const store = useStore()
  const plugins = usePlugins(store)
  const request = entry.data.connectionRequest as unknown as ConnectionRequest
  const [app, setApp] = useState<ComposioApp | null>(null)
  const [item, setItem] = useState<MarketConnector | null>(null)
  const [agent, setAgent] = useState<Backend | null>(null)
  const [replacingKey, setReplacingKey] = useState<InstalledConnector | null>(null)
  const [value, setValue] = useState('')
  const [username, setUsername] = useState('')
  const [headers, setHeaders] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const isLogin = request.kind === 'login'
  const isSecret = request.kind === 'secret'
  const isAgent = request.kind === 'agent'
  const custom = request.custom
  const customHeaders = custom?.auth === 'header' ? custom.headerNames ?? [] : []
  const missingHeader = customHeaders.some((name) => !headers[name]?.trim())
  const targetConnectorId = requestTargetConnectorId(request)
  const pending = request.status === 'pending'

  useEffect(() => {
    if (pending && targetConnectorId && store.client) {
      void plugins.refreshPassive()
    }
  }, [plugins, pending, targetConnectorId, store.client])

  const showReconnect = shouldShowReconnect(request, plugins.installedConnectors)

  const completeAfterCredentialUpdate = async (id: string) => {
    const client = store.client
    if (!client) return
    setBusy(true)
    setError(null)
    try {
      await pluginsFor(store).refresh()
      await market.finishConnectionRequest(client, entry.id, { connectorId: id })
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  const connect = async () => {
    const client = store.client
    if (!client) return
    setBusy(true)
    setError(null)
    try {
      if (isAgent) {
        // The host completes the card and resends the messages once the sheet finds it signed in.
        const backend = store.hello?.backends.find((b) => b.id === request.backend)
        if (backend) setAgent(backend)
        else setError(tr('Open {name} in Extensions to sign in.').replaceAll('{name}', () => request.title))
      } else if (request.kind === 'app' && request.toolkit) {
        setApp({ slug: request.toolkit, name: request.title })
      } else if (isLogin) {
        await market.finishConnectionRequest(client, entry.id, { value, username })
        setValue('')
      } else if (isSecret) {
        await market.finishConnectionRequest(client, entry.id, { value })
        setValue('')
      } else if (custom) {
        await market.finishConnectionRequest(client, entry.id, { headers })
      } else if (request.connectorId) {
        const id = request.connectorId
        const connector = (await market.connectors(client)).find((c) => c.id === id)
        const action = connectorCardAction(id, connector)
        switch (action.kind) {
          case 'signIn': {
            // Cancelled: the card stays pending.
            const signedIn = await pluginsFor(store).signIn(action.connectorId)
            if (signedIn) await market.finishConnectionRequest(client, entry.id, { connectorId: id })
            break
          }
          case 'replaceKey':
            setReplacingKey(action.connector)
            break
          case 'composio':
            setApp(action.app)
            break
          case 'finish':
            await market.finishConnectionRequest(client, entry.id, { connectorId: id })
            break
        }
      } else if (request.registryName) {
        setItem(await market.connectorInfo(client, request.registryName))
      }
    } catch (e) {
      setError(errorText(e))
    }
    setBusy(false)
  }

  return (
    // A thread's sign-in card: the task's row on the bot's Details finds it by this.
    <VStack gap={12} className="request-card">
      <HStack gap={14}>
        <RequestLogo request={request} />
        <VStack gap={2} grow>
          <Text size="body" weight="semibold" tone="text" truncate>{request.title}</Text>
          {entry.data.text ? <Text size="subheadline" tone="secondary" lines={2} title={entry.data.text}>{entry.data.text}</Text> : null}
        </VStack>
        {pending ? (
          <HStack gap={6} className="request-card-trailing">
            {busy ? <Spinner /> : null}
            <Button disabled={busy || ((isSecret || isLogin) && !value) || (!!custom && missingHeader)} onClick={() => void connect()}>
              {tr(isAgent ? 'Sign in' : isLogin ? 'Save' : showReconnect ? 'Reconnect' : 'Connect')}
            </Button>
          </HStack>
        ) : (
          <HStack as="span" gap={6} className="request-card-trailing request-card-status">
            {request.status === 'ready' ? <Icon name="checkmark" size={11} weight="semibold" /> : null}
            {tr(request.status === 'ready' ? (isAgent ? 'Signed in' : isLogin ? 'Saved' : 'Connected') : request.status === 'expired' ? 'Expired' : 'Cancelled')}
          </HStack>
        )}
      </HStack>
      {custom?.url ? <Text size="caption" tone="secondary" truncate title={custom.url}>{custom.url}</Text> : null}
      <ThreadLine entry={entry} />
      {pending && isLogin ? (
        <>
          <Field value={username} onChange={setUsername} placeholder="Username or email" />
          <Field value={value} onChange={setValue} placeholder="Password or op:// reference" secret />
          <Text size="caption" tone="secondary">{tr(`Saved securely on this computer. The bot types it into the sign-in page but never sees it.`)}</Text>
        </>
      ) : pending && isSecret ? (
        <>
          <Text size="caption" tone="secondary">{`${request.field ?? tr(`Credential`)} · ${request.location ?? ''}`}</Text>
          <Field value={value} onChange={setValue} placeholder="Credential or op:// reference" secret />
          <Text size="caption" tone="secondary">{tr(`Saved securely on this computer. Never added to the conversation.`)}</Text>
        </>
      ) : pending && customHeaders.length ? (
        <>
          {customHeaders.map((name) => (
            <Field key={name} value={headers[name] ?? ''} secret
              placeholder={name} onChange={(next) => setHeaders((all) => ({ ...all, [name]: next }))} />
          ))}
          <Text size="caption" tone="secondary">{tr(`Saved securely on this computer. Never added to the conversation.`)}</Text>
        </>
      ) : null}
      {error ? <Text size="footnote" tone="danger">{tr(error)}</Text> : null}
      <FormSheet open={item !== null} onClose={() => setItem(null)}>
        {item ? <ConnectorDetailSheet item={item} from="chat" requestId={entry.id} /> : null}
      </FormSheet>
      <FormSheet open={app !== null} onClose={() => setApp(null)}>
        {app ? <ComposioConnectSheet app={app} requestId={entry.id} done={() => { setApp(null); void pluginsFor(store).refresh() }} /> : null}
      </FormSheet>
      <FormSheet open={replacingKey !== null} onClose={() => setReplacingKey(null)}>
        {replacingKey ? <ConnectorCredentialEditor key={replacingKey.id} connector={replacingKey} onSaved={() => void completeAfterCredentialUpdate(replacingKey.id)} /> : null}
      </FormSheet>
      <FormSheet open={agent !== null} onClose={() => setAgent(null)} width={560} height={560} fixed>
        {agent ? <AgentSheet key={agent.id} initial={agent} recheck={!request.loginProfile} signInProfile={request.loginProfile} /> : null}
      </FormSheet>
    </VStack>
  )
}

/** The agent, website or service a request is for. */
function RequestLogo({ request }: { request: ConnectionRequest }) {
  const store = useStore()
  if (request.kind === 'agent') {
    const backend = store.hello?.backends.find((b) => b.id === request.backend)
    return <AgentTile registry={backend?.registry ?? request.backend} icon={26} tile={46} radius={12} />
  }
  if (request.kind === 'app') return <AppLogo url={request.logo} name={request.title} />
  // A login's site is a domain, or an app's name (no logo to find for that).
  if (request.kind === 'login') return <ServiceLogo site={request.site?.includes('.') ? request.site : null} name={request.title} />
  return <ServiceLogo name={request.title} registryName={request.registryName} />
}
