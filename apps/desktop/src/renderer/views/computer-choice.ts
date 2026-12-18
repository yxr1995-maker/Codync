import type { NetworkView } from '@shared/network'

/** A computer menu on a page or sheet: which computer it is on, and the others it can switch to. */
export interface ComputerChoice {
  options: { id: string; label: string }[]
  selection: string
  onChange: (id: string) => void
}

interface Computer { computer: { id: string }; hostName: string }

/** Where a new bot can be deployed: a directly connected Computer store or a paired online Codync Network peer. */
export type DeploymentTarget =
  | { kind: 'store'; computerId: string }
  | { kind: 'network'; targetHost: string }

export interface DeploymentChoice {
  options: { id: string; label: string; target: DeploymentTarget }[]
  selection: string
  selectedTarget: DeploymentTarget
  onChange: (id: string) => void
}

/** The menu over `stores` with `selection` picked; null when there is no other computer to pick. */
export function computerChoice(stores: Computer[], selection: string | undefined, onChange: (id: string) => void): ComputerChoice | null {
  return selection && stores.length > 1
    ? { options: stores.map((s) => ({ id: s.computer.id, label: s.hostName })), selection, onChange }
    : null
}

/** Deployment node selector combining online stores and paired online Codync Network peers; null when only one target exists. */
export function deploymentChoice(
  stores: Computer[],
  network: NetworkView | null | undefined,
  selection: string | undefined,
  onChange: (target: DeploymentTarget) => void,
): DeploymentChoice | null {
  const storeOptions: DeploymentChoice['options'] = stores.map((s) => ({
    id: `store:${s.computer.id}`,
    label: s.hostName,
    target: { kind: 'store', computerId: s.computer.id },
  }))
  const storeNames = new Set(stores.map((s) => s.hostName.toLowerCase()))
  const networkOptions: DeploymentChoice['options'] = []
  const nets = network?.networks ?? []
  const several = nets.length > 1
  const seenHosts = new Set<string>()
  for (const net of nets) {
    for (const comp of net.computers) {
      if (comp.me || !comp.online) continue
      const targetHost = several ? `${comp.name}.${net.name}` : comp.name
      const key = targetHost.toLowerCase()
      if (seenHosts.has(key)) continue
      seenHosts.add(key)
      networkOptions.push({
        id: `network:${targetHost}`,
        label: storeNames.has(key) ? `${targetHost} (Network)` : targetHost,
        target: { kind: 'network', targetHost },
      })
    }
  }
  const options = [...storeOptions, ...networkOptions]
  if (options.length <= 1) return null
  const picked = options.find((o) => o.id === selection) ?? options[0]
  if (!picked) return null
  return {
    options,
    selection: picked.id,
    selectedTarget: picked.target,
    onChange: (id) => {
      const found = options.find((o) => o.id === id)
      if (found) onChange(found.target)
    },
  }
}

/** The first of `preferred` that is one of `stores`, else the first of `stores`. */
export function firstAmong<T>(stores: T[], preferred: (T | null | undefined)[]): T | null {
  return preferred.find((s): s is T => !!s && stores.includes(s)) ?? stores[0] ?? null
}
