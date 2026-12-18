import { composioAppOf, reconnectAction } from './installed-connector.ts'
import { needsReconnect, type ComposioApp, type ConnectionRequest, type InstalledConnector } from './market-models.ts'

/** Installed connector id referenced by a pending connection or Composio app card. */
export function requestTargetConnectorId(
  request: Pick<ConnectionRequest, 'kind' | 'connectorId' | 'toolkit' | 'custom'>,
): string | null {
  if (request.kind === 'agent' || request.kind === 'login' || request.kind === 'secret' || request.custom) {
    return null
  }
  if (request.connectorId) return request.connectorId
  if (request.kind === 'app' && request.toolkit) return `composio-${request.toolkit}`
  return null
}

/** Whether a pending authorization card should label its action button "Reconnect" instead of "Connect". */
export function shouldShowReconnect(
  request: Pick<ConnectionRequest, 'kind' | 'connectorId' | 'toolkit' | 'custom'>,
  installedConnectors: readonly InstalledConnector[],
): boolean {
  const targetId = requestTargetConnectorId(request)
  if (!targetId) return false
  const listed = installedConnectors.find((c) => c.id === targetId)
  return !!listed && needsReconnect(listed)
}

/** Action taken when the user clicks Connect / Reconnect on a `connectorId` chat authorization card. */
export type ConnectorCardAction =
  | { kind: 'signIn'; connectorId: string }
  | { kind: 'replaceKey'; connector: InstalledConnector }
  | { kind: 'composio'; app: ComposioApp }
  | { kind: 'finish'; connectorId: string }

/** Resolves whether an installed connector card must re-authenticate (OAuth, Key, Composio) before finishing. */
export function connectorCardAction(
  connectorId: string,
  connector: InstalledConnector | undefined,
): ConnectorCardAction {
  if (!connector) return { kind: 'finish', connectorId }
  if (!needsReconnect(connector)) return { kind: 'finish', connectorId }
  const action = reconnectAction(connector, null)
  switch (action) {
    case 'signIn':
      return { kind: 'signIn', connectorId }
    case 'replaceKey':
      return { kind: 'replaceKey', connector }
    case 'composio': {
      const app = composioAppOf(connector)
      return app ? { kind: 'composio', app } : { kind: 'finish', connectorId }
    }
    case 'checkAgain':
      return { kind: 'finish', connectorId }
    default: {
      const _exhaustive: never = action
      return _exhaustive
    }
  }
}
