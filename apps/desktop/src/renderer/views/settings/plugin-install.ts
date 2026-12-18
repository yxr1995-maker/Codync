import type { HostClient } from '../../client/host-client'
import type { BotStore } from '../../store/bot-store'

export interface PluginBundleSkillPreview {
  id: string
  name: string
  description?: string
}

export interface PluginBundleMcpPreview {
  id: string
  name: string
  kind: string
  needsSignIn: boolean
}

export interface PluginInstallPreviewResponse {
  preview: true
  plugins: number
  skills: number
  skillItems?: PluginBundleSkillPreview[]
  mcpServers: PluginBundleMcpPreview[]
}

export interface PluginInstallResponse {
  preview?: false
  plugins?: unknown[]
  [key: string]: unknown
}

export interface PluginUninstallResponse {
  bundle?: {
    retainedSkills: string[]
    removedConnectors: string[]
    promptMcpCredentialCleanup: boolean
  }
  [key: string]: unknown
}

export interface PluginInstallValues {
  source: string
  subpath: string
}

export type PluginInstallValidation =
  | { ok: true; source: string; subpath: string }
  | { ok: false; reason: 'sourceRequired' }

export type PluginBundleInstallState = 'idle' | 'previewing' | 'previewed' | 'installing' | 'installed' | 'error'

export interface PluginInstallTarget {
  source: string
  subpath: string
}

/** Installing stays closed until a preview exists for the exact source now in the form. */
export function canInstallBundle(
  phase: PluginBundleInstallState,
  preview: PluginInstallPreviewResponse | null,
  validation: PluginInstallValidation,
  previewTarget: PluginInstallTarget | null,
): boolean {
  return phase === 'previewed'
    && preview !== null
    && validation.ok
    && previewTarget !== null
    && previewTarget.source === validation.source
    && previewTarget.subpath === validation.subpath
}

/** The host decides whether `source` is a git URL or a local path; the form only trims it. */
export function validatePluginInstall(values: PluginInstallValues): PluginInstallValidation {
  const source = values.source.trim()
  if (!source) return { ok: false, reason: 'sourceRequired' }
  return { ok: true, source, subpath: values.subpath.trim() }
}

function count(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0
}

function text(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** Only the fields the preview card shows cross this boundary. Tokens and other manifest data stay out. */
export function normalizePluginInstallPreview(value: PluginInstallPreviewResponse): PluginInstallPreviewResponse {
  const mcpServers = Array.isArray(value.mcpServers)
    ? value.mcpServers.map((s) => ({
      id: text(s?.id),
      name: text(s?.name),
      kind: text(s?.kind),
      needsSignIn: s?.needsSignIn === true,
    }))
    : []
  const skillItems = Array.isArray(value.skillItems)
    ? value.skillItems.map((s) => ({
      id: text(s?.id),
      name: text(s?.name),
      ...(typeof s?.description === 'string' ? { description: s.description } : {}),
    }))
    : undefined
  return {
    preview: true,
    plugins: count(value.plugins),
    skills: count(value.skills),
    ...(skillItems ? { skillItems } : {}),
    mcpServers,
  }
}

/** Never sends an install body while previewing: the host writes nothing for `action: 'preview'`. */
export function previewPluginInstall(client: HostClient, source: string, subpath: string): Promise<PluginInstallPreviewResponse> {
  return client.call<PluginInstallPreviewResponse>('pluginInstall', { source, subpath, action: 'preview' }, 60_000)
    .then(normalizePluginInstallPreview)
}

export function installPluginBundle(client: HostClient, source: string, subpath: string, overwrite: boolean, enable: boolean): Promise<PluginInstallResponse> {
  return client.call<PluginInstallResponse>('pluginInstall', { source, subpath, overwrite, enable, action: 'install' }, 60_000)
}

/** Keeps the existing uninstall action; the bundle summary is optional on older hosts. */
export async function uninstallPlugin(store: BotStore, id: string): Promise<PluginUninstallResponse> {
  return await store.uninstallPlugin(id) as PluginUninstallResponse
}

export function pluginUninstallSummary(value: PluginUninstallResponse) {
  return {
    retainedSkills: count(value.bundle?.retainedSkills?.length),
    removedConnectors: count(value.bundle?.removedConnectors?.length),
    promptMcpCredentialCleanup: value.bundle?.promptMcpCredentialCleanup === true,
  }
}
