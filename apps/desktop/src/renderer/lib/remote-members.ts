import { normalizeBot, type Bot } from '../../shared/models.ts'
import type { NetworkView } from '../../shared/network.ts'

const REMOTE_COLORS = ['blue', 'violet', 'cyan', 'green', 'orange', 'magenta', 'yellow', 'red', 'brown'] as const
const REMOTE_SHAPES = ['blob', 'pebble', 'squircle', 'tablet', 'wedge', 'hex', 'cloud', 'teardrop'] as const
const MAX_ADDRESS = 256

export interface RemoteAddress {
  agent: string
  computer: string
  network?: string
}

export interface RemoteMemberInfo {
  id: string
  name: string
  computer: string
  network?: string
  online: boolean
  kind?: string
  bot: Bot
}

/** Splits `<agent>@<computer>[.<network>]` like the host (`network::split_address`). */
export function parseRemoteAddress(id: string): RemoteAddress | null {
  const trimmed = id.trim()
  if (!trimmed || trimmed.length > MAX_ADDRESS || /\s/.test(trimmed)) return null
  const at = trimmed.lastIndexOf('@')
  if (at <= 0 || at === trimmed.length - 1) return null
  const agent = trimmed.slice(0, at)
  if (agent.includes('@')) return null
  const host = trimmed.slice(at + 1)
  const dot = host.indexOf('.')
  const computer = dot >= 0 ? host.slice(0, dot) : host
  const network = dot >= 0 ? host.slice(dot + 1) : undefined
  if (!computer || (network !== undefined && !network)) return null
  if (computer.toLowerCase() === 'cloud' && !network) return null
  return { agent, computer, network }
}

/** Canonical wire address for an agent on a peer computer (`<agent>@<computer>[.<network>]`). */
export function remoteAddress(agentId: string, computer: string, network: string, multipleNetworks: boolean): string {
  return multipleNetworks || computer.toLowerCase() === 'cloud'
    ? `${agentId}@${computer}.${network}`
    : `${agentId}@${computer}`
}

/** Deterministic avatar look for a remote bot id, stable across sessions and offline states. */
export function remoteAvatarStyle(id: string): { avatarColor: string; avatarShape: string } {
  const lower = id.trim().toLowerCase()
  let hash = 2166136261
  for (let i = 0; i < lower.length; i++) {
    hash ^= lower.charCodeAt(i)
    hash = Math.imul(hash, 16777619) >>> 0
  }
  const color = REMOTE_COLORS[hash % REMOTE_COLORS.length]!
  const shape = REMOTE_SHAPES[(hash >>> 8) % REMOTE_SHAPES.length] ?? 'blob'
  return { avatarColor: color, avatarShape: shape }
}

function remoteBot(id: string, name: string, computer: string, status: Bot['status'] = 'idle'): Bot {
  const { avatarColor, avatarShape } = remoteAvatarStyle(id)
  return normalizeBot({
    id,
    name,
    description: '',
    avatarColor,
    avatarShape,
    backend: 'codync',
    cwd: computer,
    fastModeSupport: 'unsupported',
    status,
  })
}

/** Every bot offered by peer computers in the user's networks (excluding this computer). */
export function remoteDirectory(network: NetworkView | null | undefined): RemoteMemberInfo[] {
  if (!network?.networks?.length) return []
  const multi = network.networks.length > 1
  const out: RemoteMemberInfo[] = []
  const seen = new Set<string>()
  for (const net of network.networks) {
    for (const comp of net.computers) {
      if (comp.me) continue
      const compLabel = multi ? `${comp.name}.${net.name}` : comp.name
      for (const agent of comp.agents) {
        if (agent.kind && agent.kind !== 'codync') continue
        const id = remoteAddress(agent.id, comp.name, net.name, multi)
        const key = id.toLowerCase()
        if (seen.has(key)) continue
        seen.add(key)
        const name = agent.name.trim() || agent.id
        out.push({
          id,
          name,
          computer: compLabel,
          network: net.name,
          online: comp.online,
          kind: agent.kind,
          bot: remoteBot(id, name, compLabel),
        })
      }
    }
  }
  return out
}

/** Resolves a member id on another computer from the live directory or by parsing its address. */
export function resolveRemoteMember(id: string | null | undefined, network: NetworkView | null | undefined): RemoteMemberInfo | null {
  if (!id) return null
  const parsed = parseRemoteAddress(id)
  if (!parsed) return null
  const lower = id.trim().toLowerCase()
  const directory = remoteDirectory(network)
  const exact = directory.find((entry) => entry.id.toLowerCase() === lower)
  if (exact) {
    return exact.id === id ? exact : { ...exact, id, bot: remoteBot(id, exact.name, exact.computer) }
  }
  // When in a single network, a stored `agent@computer.network` still matches the `agent@computer` directory row.
  if (network?.networks.length === 1 && parsed.network?.toLowerCase() === network.networks[0]!.name.toLowerCase()) {
    const plain = `${parsed.agent}@${parsed.computer}`.toLowerCase()
    const entry = directory.find((item) => item.id.toLowerCase() === plain)
    if (entry) {
      return { ...entry, id, bot: remoteBot(id, entry.name, entry.computer) }
    }
  }
  const computer = parsed.network ? `${parsed.computer}.${parsed.network}` : parsed.computer
  return {
    id,
    name: parsed.agent,
    computer,
    network: parsed.network,
    online: false,
    bot: remoteBot(id, parsed.agent, computer),
  }
}
