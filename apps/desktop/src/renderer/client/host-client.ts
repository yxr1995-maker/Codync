import type { CallError, PluginHostTarget, RelayAbsence, RelayPresence, StreamData, VersionRefusal } from '@shared/ipc'
import { parseAgentSetups, type AgentSetup } from '@shared/agent-setups'
import {
  isSideAskQuote,
  normalizeBot,
  normalizeScreen,
  type AccessRequest,
  type Bot,
  type CloudStatus,
  type Entry,
  type Hello,
  type PairingRequest,
  type PluginSummary,
  type ReplyQuote,
  type ScreenState,
  type Usage,
} from '@shared/models'
import { parseAlert, type HostAlert } from '@shared/alerts'
import type { AgentModels } from '@shared/agent-models'
import type { Artifact, ArtifactChunk, LibraryItem } from '@shared/artifacts'
import type { SideContextLine, SideHistoryTurn, SideQuote } from '@shared/side-ask'
import type {
  DocLayoutCheckResult,
  DocRevisionRecord,
  DocTemplateInspectResult,
  PreviewContent,
  PreviewFile,
} from '@shared/preview'
import type { KanbanBoard } from '@shared/group-kanban'
import type { GroupMeta } from '@shared/group-meta'
import { parseCallCue, type CallCue } from '@shared/calls'
import type { NetworkView } from '@shared/network'
import { parseConcurrencyStatus, type ConcurrencyStatus } from '@shared/concurrency'
import {
  buildApproveWorkflowDraftPayload,
  parseDistillEvent,
  type DistillEvent,
  type DistillGetResponse,
  type DistillListResponse,
  type SkillProposal,
  type WorkflowDraft,
} from '@shared/distill'
import { isUnknownMethodError } from '@shared/host-error'
import type {
  LoginProfileSyncStatus,
  PushOAuthLoginProfileResult,
  SetOAuthLoginProfileOwnershipResult,
  SyncLoginProfilesEnvResult,
} from '@shared/profile-sync'
import {
  parseBotRotationStatus,
  type BotRotationStatus,
  type SetBotRotationParams,
} from '@shared/rotation'
import {
  parseRemoteShareAuditResponse,
  parseRemoteSharePolicyResponse,
  parseRemoteSharedMcpToolsResponse,
  parseRemoteSharedSkillContent,
  parseRemoteSharedSkillsResponse,
  parseSetRemoteSharePolicyResponse,
  type RemoteShareAuditResponse,
  type RemoteSharePolicyResponse,
  type RemoteSharedMcpToolsResponse,
  type RemoteSharedSkillContent,
  type RemoteSharedSkillsResponse,
  type SetRemoteSharePolicyPatch,
  type SetRemoteSharePolicyResponse,
} from '@shared/remote-share'
import type { WorkflowSummary } from '../views/workflows/workflow'
import {
  isValidBrowserSessionId,
  clampBrowserViewport,
  parseBrowserCloseResponse,
  parseBrowserFrameAckResponse,
  parseBrowserInputResponse,
  parseBrowserNavigateResponse,
  parseBrowserOpenResponse,
  parseBrowserResizeResponse,
  parseBrowserStatusResponse,
  parseBrowserStreamLine,
  parseBrowserTakeoverResponse,
  type BrowserCloseParams,
  type BrowserEmptyResponse,
  type BrowserInputEvent,
  type BrowserNavigateParams,
  type BrowserNavigateResponse,
  type BrowserOpenParams,
  type BrowserOpenResponse,
  type BrowserResizeResponse,
  type BrowserStatusResponse,
  type BrowserStreamEvent,
  type BrowserTakeoverParams,
  type BrowserTakeoverResponse,
} from '@shared/bot-browser'
import { parseThreadEntry } from '@shared/threads'
import { trNow } from '../lib/tr-now.ts'
import { inBatches } from './event-batch'

export { isUnknownMethodError }

/** How a client reaches a host API: loopback (the computer's own host or an SSH tunnel) or the relay (a cloud computer). */
export type HostRoute = 'loopback' | 'direct' | 'relay'

export class HostError extends Error {
  constructor(
    readonly status: number,
    message: string,
    /** The computer isn't connected to the relay (`RelayPresence`): asleep (the connection wakes a cloud computer) or
     * off, or a cloud computer the relay is waking. */
    readonly presence: RelayAbsence | null = null,
    /** The computer turned the channel's handshake down for this app's version or its own (`CallError.versionRefusal`). */
    readonly versionRefusal: VersionRefusal | null = null,
  ) {
    super(message)
  }

  static unreachable() {
    return new HostError(0, trNow("Can't reach your computer. Is it on and connected to the internet?"))
  }

  /** The link failed, not the request: the same call can work once the computer is reachable again. */
  get isTransient() {
    return this.status === 0
  }
}

export interface HostTransport {
  /** How it reaches the host, shown in the chat header. */
  readonly route?: HostRoute
  call(method: string, body: unknown, timeoutMs: number): Promise<unknown>
  /** Each element is one event's JSON (what SSE puts after `data:`); `sentAt`, when the main process passed it on. */
  stream(path: string, onData: StreamData, onEnd: (error: HostError | null) => void): () => void
  /** Each presence the relay tells of the computer, through the relay only. */
  onPresence?(cb: (presence: RelayPresence) => void): () => void
  /** Connection metadata for main-process plugin fetches and Bridge token isolation. */
  pluginTarget?(): PluginHostTarget
}

export class LoopbackTransport implements HostTransport {
  readonly route = 'loopback'

  constructor(
    readonly baseURL: string,
    private token: string,
  ) {}

  pluginTarget(): PluginHostTarget {
    return { kind: 'loopback', baseURL: this.baseURL, token: this.token }
  }

  async call(method: string, body: unknown, timeoutMs: number) {
    try {
      return await window.codync.host.call(this.baseURL, this.token, method, body, timeoutMs)
    } catch (e) {
      const error = e as CallError
      throw new HostError(error.status ?? 0, error.status === 401 ? trNow("This device isn't allowed on that computer anymore.") : error.message)
    }
  }

  stream(path: string, onData: StreamData, onEnd: (error: HostError | null) => void) {
    return window.codync.host.stream(`${this.baseURL}${path}`, this.token, onData, (error) =>
      onEnd(error ? new HostError(error.status, error.message) : null),
    )
  }
}

/** An SSH computer whose tunnel is reconnecting: there's nothing to dial, so it reads as an unreachable computer. */
export class AwayTransport implements HostTransport {
  readonly route = 'loopback'

  call(): Promise<unknown> {
    return Promise.reject(HostError.unreachable())
  }

  stream(_path: string, _onData: StreamData, onEnd: (error: HostError | null) => void) {
    const timer = setTimeout(() => onEnd(HostError.unreachable()))
    return () => clearTimeout(timer)
  }
}

/** An account computer through the relay's encrypted channel, which the main process keeps (`main/channel`). */
export class ChannelTransport implements HostTransport {
  readonly route = 'relay'

  constructor(
    readonly computerId: string,
    private signKey: string,
  ) {}

  pluginTarget(): PluginHostTarget {
    return { kind: 'channel', computerId: this.computerId, signKey: this.signKey }
  }

  async call(method: string, body: unknown, timeoutMs: number) {
    try {
      return await window.codync.channel.call(this.computerId, this.signKey, method, body, timeoutMs)
    } catch (e) {
      throw channelError(e as CallError)
    }
  }

  stream(path: string, onData: StreamData, onEnd: (error: HostError | null) => void) {
    return window.codync.channel.stream(this.computerId, this.signKey, path, onData, (error) => onEnd(error ? channelError(error) : null))
  }

  onPresence(cb: (presence: RelayPresence) => void) {
    return window.codync.channel.onPresence((p) => p.computerId === this.computerId && cb(p.presence))
  }
}

const channelError = (e: CallError) => new HostError(e.status ?? 0, e.message, e.presence ?? null, e.versionRefusal ?? null)

export type HostEvent =
  | { type: 'icons'; iconsRevision: number; icons: import('@shared/custom-icons').CustomIcons }
  /** `network` is null from hosts before the network view, `agentSetups` from hosts before background installs. `catchUp` events follow before the live ones (null from hosts before 2.32.0). `workflows` is absent on older hosts. */
  | { type: 'hello'; hostId: string; rev: number; pluginsRev?: number; pluginCapabilities?: string[]; usage: Usage; screen: ScreenState | null; network: NetworkView | null; agentSetups: AgentSetup[] | null; icons?: import('@shared/custom-icons').CustomIcons; catchUp: number | null; workflows?: boolean }
  | { type: 'pluginsSnapshot'; rev: number; plugins: PluginSummary[] }
  | { type: 'pluginsChanged'; rev: number; pluginId?: string; state?: PluginSummary['state']; plugin?: PluginSummary }
  | {
      type: 'pluginsWorkspaceChanged'
      pluginId: string
      botId: string
      watchId: string
      events: Array<{ relativePath: string; kind: 'file' | 'dir'; change: 'created' | 'modified' | 'removed'; size?: number; modifiedAtMs?: number }>
      overflow: boolean
    }
  | { type: 'bot'; bot: Bot }
  /** Live only: a bot is done, needs you or failed (never replayed in a catch-up). */
  | { type: 'alert'; alert: HostAlert }
  | { type: 'botDeleted'; id: string; rev: number }
  | { type: 'entry'; entry: Entry }
  /** One entry of a thread's transcript (never a chat's); the catch-up has none. */
  | { type: 'threadEntry'; thread: string; entry: Entry }
  | { type: 'usage'; usage: Usage }
  /** An agent's model list the computer just read (`loginProfile` null: the default login); no rev. */
  | { type: 'models'; backend: string; loginProfile: string | null; models: AgentModels }
  /** An artifact was published, updated or renamed (the catch-up replays it too). */
  | { type: 'artifact'; artifact: Artifact }
  | { type: 'screen'; screen: ScreenState }
  | { type: 'accessRequests'; requests: AccessRequest[] }
  | { type: 'pairingRequests'; requests: PairingRequest[] }
  | { type: 'cloud'; cloud: CloudStatus }
  /** The computer took a new name (a cloud computer renamed from any device): its `hello` says it from now on. */
  | { type: 'name'; name: string }
  /** The computer's automatic bot order was switched (from any device): its `hello` says it from now on. */
  | { type: 'autoOrder'; enabled: boolean }
  /** *Show bot threads' status* was switched (from any device): its `hello` says it from now on. */
  | { type: 'botThreadStatus'; enabled: boolean }
  /** *Resend when the limit resets* was switched (from any device): its `hello` says it from now on. */
  | { type: 'autoResend'; enabled: boolean }
  /** The computer's choice of when old threads are deleted changed (from any device): its `hello` says it from now on. */
  | { type: 'threadKeepDays'; days: number }
  /** This computer's network changed (members, roles, presence, offered bots) or cloud assistants were switched. */
  | { type: 'network'; network: NetworkView }
  /** Where the computer's installs stand, after any of them changed (started, asked something, ended). */
  | { type: 'agentSetups'; setups: AgentSetup[] }
  /** For the voice of a call in this app (only the computer's own apps receive this computer's calls' cues). */
  | { type: 'call'; cue: CallCue }
  | { type: 'resync' }
  /** One this app has no use for. */
  | { type: 'skipped' }
  /** A workflow change. It carries no `rev` and never means the event stream is unreadable. */
  | { type: 'workflow'; change: 'graph' | 'enabled' | 'run' | 'step' | 'deleted'; workflowId: string; runId: string | null; stepId?: string; enabled?: boolean }
  /** A distill skill proposal or workflow draft changed (`host/src/distill/mod.rs`). */
  | DistillEvent
  /** An event this app version couldn't read (host newer/older than the app). */
  | { type: 'undecodable'; kind: string }

export function parseEvent(line: string): HostEvent | null {
  let raw: Record<string, unknown>
  try {
    raw = JSON.parse(line) as Record<string, unknown>
  } catch {
    return null
  }
  const type = raw.type
  switch (type) {
    case 'icons':
      return { type, iconsRevision: Number(raw.iconsRevision ?? 0), icons: (raw.icons ?? {}) as import('@shared/custom-icons').CustomIcons }
    case 'hello':
      return {
        type,
        hostId: (raw.hostId as string) ?? '',
        rev: (raw.rev as number) ?? 0,
        pluginsRev: typeof raw.pluginsRev === 'number' ? raw.pluginsRev : undefined,
        pluginCapabilities: Array.isArray(raw.pluginCapabilities) ? (raw.pluginCapabilities as string[]) : undefined,
        usage: (raw.usage as Usage) ?? { providers: [] },
        screen: normalizeScreen(raw.screen as ScreenState | undefined),
        network: (raw.network as NetworkView | undefined) ?? null,
        agentSetups: raw.agentSetups === undefined ? null : parseAgentSetups(raw.agentSetups),
        workflows: raw.workflows === true,
        icons: raw.icons as import('@shared/custom-icons').CustomIcons | undefined,
        catchUp: typeof raw.catchUp === 'number' ? raw.catchUp : null,
      }
    case 'plugins.snapshot':
      return Array.isArray(raw.plugins)
        ? { type: 'pluginsSnapshot', rev: typeof raw.rev === 'number' ? raw.rev : 0, plugins: raw.plugins as PluginSummary[] }
        : null
    case 'plugins.changed':
      return {
        type: 'pluginsChanged',
        rev: typeof raw.rev === 'number' ? raw.rev : 0,
        pluginId: typeof raw.pluginId === 'string' ? raw.pluginId : undefined,
        state: typeof raw.state === 'string' ? (raw.state as PluginSummary['state']) : undefined,
        plugin: raw.plugin && typeof raw.plugin === 'object' ? (raw.plugin as PluginSummary) : undefined,
      }
    case 'plugins.workspaceChanged':
      return typeof raw.pluginId === 'string' && typeof raw.botId === 'string' && typeof raw.watchId === 'string' && Array.isArray(raw.events)
        ? {
            type: 'pluginsWorkspaceChanged',
            pluginId: raw.pluginId,
            botId: raw.botId,
            watchId: raw.watchId,
            events: raw.events as Array<{ relativePath: string; kind: 'file' | 'dir'; change: 'created' | 'modified' | 'removed'; size?: number; modifiedAtMs?: number }>,
            overflow: raw.overflow === true,
          }
        : null
    case 'bot': {
      const bot = raw.bot as (Bot & { deleted?: boolean }) | undefined
      if (!bot || typeof bot.id !== 'string') return { type: 'undecodable', kind: 'bot' }
      if (bot.deleted) return { type: 'botDeleted', id: bot.id, rev: bot.rev ?? 0 }
      return { type, bot: normalizeBot(bot) }
    }
    case 'entry': {
      const entry = raw.entry as Entry | undefined
      if (!entry || typeof entry.id !== 'string' || typeof entry.botId !== 'string') return { type: 'undecodable', kind: 'entry' }
      return { type, entry: { ...entry, data: entry.data ?? {} } }
    }
    case 'threadEntry': {
      const parsed = parseThreadEntry(raw)
      return parsed ? { type, ...parsed } : null
    }
    case 'usage':
      return raw.usage ? { type, usage: raw.usage as Usage } : null
    case 'models': {
      const models = raw.models as AgentModels | undefined
      if (typeof raw.backend !== 'string' || !Array.isArray(models?.models)) return null
      return { type, backend: raw.backend, loginProfile: typeof raw.loginProfile === 'string' ? raw.loginProfile : null, models }
    }
    case 'artifact': {
      const artifact = raw.artifact as Artifact | undefined
      return artifact && typeof artifact.id === 'string' && typeof artifact.botId === 'string' ? { type, artifact } : null
    }
    case 'screen': {
      const screen = normalizeScreen(raw.screen as ScreenState | undefined)
      return screen ? { type, screen } : null
    }
    case 'accessRequests':
      return { type, requests: (raw.requests as AccessRequest[]) ?? [] }
    case 'pairingRequests':
      return { type, requests: (raw.requests as PairingRequest[]) ?? [] }
    case 'cloud':
      return raw.cloud ? { type, cloud: raw.cloud as CloudStatus } : null
    case 'name':
      return typeof raw.name === 'string' ? { type, name: raw.name } : null
    case 'autoOrder':
    case 'botThreadStatus':
    case 'autoResend':
      return typeof raw.enabled === 'boolean' ? { type, enabled: raw.enabled } : null
    case 'threadKeepDays':
      return typeof raw.days === 'number' ? { type, days: raw.days } : null
    case 'network':
      return raw.network ? { type, network: raw.network as NetworkView } : null
    case 'agentSetups':
      return { type, setups: parseAgentSetups(raw.setups) }
    case 'call': {
      const cue = parseCallCue(raw)
      return cue ? { type, cue } : null
    }
    case 'alert': {
      const alert = parseAlert(raw.alert)
      return alert ? { type, alert } : null
    }
    case 'resync':
      return { type }
    case 'workflow': {
      const change = raw.change
      const workflowId = raw.workflowId
      if (typeof workflowId !== 'string') return null
      if (change !== 'graph' && change !== 'enabled' && change !== 'run' && change !== 'step' && change !== 'deleted') return null
      return {
        type,
        change,
        workflowId,
        runId: typeof raw.runId === 'string' ? raw.runId : null,
        stepId: typeof raw.stepId === 'string' ? raw.stepId : undefined,
        enabled: typeof raw.enabled === 'boolean' ? raw.enabled : undefined,
      }
    }
    case 'distill':
      return parseDistillEvent(raw)
    default:
      return null
  }
}

/** Typed host calls (host/src/api/); anything else goes through `call`. */
export class HostClient {
  readFile(entryId: string, fileId: string, offset: number): Promise<{ data: string; size: number }> {
    return this.call('readFile', { entryId, fileId, offset })
  }

  /** Workspace files that can be previewed in the right-hand workbench (or all workspace files when `includeAll` is set). */
  previewFiles(botId: string, options?: { includeAll?: boolean }): Promise<{ files: PreviewFile[]; truncated?: boolean }> {
    return this.call('previewFiles', options?.includeAll ? { botId, includeAll: true } : { botId })
  }

  /** A controlled text, spreadsheet or PDF read from the conversation's bound workspace. */
  previewRead(botId: string, relativePath: string): Promise<PreviewContent> {
    return this.call('previewRead', { botId, relativePath })
  }

  /**
   * Read a chat attachment's bytes as a controlled text, spreadsheet or PDF preview: a user's upload, or — with
   * `entryId` — a file a bot shared in that message, so a legacy `.xls` is parsed by the host rather than here.
   */
  previewAttachment(botId: string, uploadId: string, taskId?: string, entryId?: string): Promise<PreviewContent> {
    return this.call('previewAttachment', { botId, uploadId, ...(taskId ? { taskId } : {}), ...(entryId ? { entryId } : {}) }, 60_000)
  }

  /** Controlled raw file read (base64 + sha256) for native OS drag-out of verified workspace files. */
  previewRaw(botId: string, relativePath: string): Promise<{ relativePath: string; sha256: string; encoding: 'base64'; data: string }> {
    return this.call('previewRaw', { botId, relativePath }, 60_000)
  }

  /** Atomically writes UTF-8 workspace document content and captures a revision baseline. */
  previewWrite(
    botId: string,
    relativePath: string,
    content: string,
    options?: { baseSha256?: string; revisionLabel?: string },
  ): Promise<{ ok: boolean; relativePath: string; sha256: string; bytes: number }> {
    return this.call('previewWrite', { botId, relativePath, content, ...(options ?? {}) })
  }

  /** Surgically patches targeted `.docx` paragraphs while preserving styles, headers, footers, and tables. */
  previewPatchDocx(
    botId: string,
    relativePath: string,
    patches: Array<{ paragraphIndex: number; expectedOldText?: string; newText: string }>,
    options?: { baseSha256?: string; revisionLabel?: string },
  ): Promise<PreviewContent> {
    return this.call('previewPatchDocx', { botId, relativePath, patches, ...(options ?? {}) }, 60_000)
  }

  /** Lists saved revision baselines for one workspace document. */
  previewRevisions(botId: string, relativePath: string): Promise<{ relativePath: string; revisions: DocRevisionRecord[] }> {
    return this.call('previewRevisions', { botId, relativePath })
  }

  /** Saves a pinned baseline snapshot for one workspace document. */
  previewRevisionSave(botId: string, relativePath: string, label?: string): Promise<{ ok: boolean; revision: DocRevisionRecord }> {
    return this.call('previewRevisionSave', { botId, relativePath, ...(label ? { label } : {}) })
  }

  /** Restores a saved revision snapshot back into the workspace file (text or paragraph-level `.docx`). */
  previewRevisionRestore(
    botId: string,
    relativePath: string,
    revisionId: string,
  ): Promise<({ ok: boolean; relativePath: string; content: string; sha256: string } & { kind?: never }) | (PreviewContent & { ok?: boolean })> {
    return this.call('previewRevisionRestore', { botId, relativePath, revisionId })
  }

  /** Lists Host-persisted document roles (`draft` / `reference` / `template`) for a bot workspace. */
  previewRoles(botId: string): Promise<{ roles: Record<string, 'draft' | 'reference' | 'template'> }> {
    return this.call('previewRoles', { botId })
  }

  /** Persists a document's workspace role on the Host (enforcing single draft and template lock). */
  previewSetRole(
    botId: string,
    relativePath: string,
    role: 'draft' | 'reference' | 'template' | null,
  ): Promise<{ ok: boolean; relativePath: string; roles: Record<string, 'draft' | 'reference' | 'template'> }> {
    return this.call('previewSetRole', { botId, relativePath, role })
  }

  /** Imports a user-selected `.docx` template into the bot's workspace and returns its preview payload. */
  previewImportDocx(botId: string, filename: string, dataBase64: string, relativePath?: string): Promise<PreviewContent> {
    return this.call('previewImportDocx', { botId, filename, dataBase64, ...(relativePath ? { relativePath } : {}) }, 60_000)
  }

  /** Inspects placeholders and structural layout of a `.docx` template. */
  previewTemplateInspect(botId: string, relativePath: string): Promise<DocTemplateInspectResult> {
    return this.call('previewTemplateInspect', { botId, relativePath })
  }

  /** Fills placeholders in a `.docx` template preserving styles, headers, footers, and tables. */
  previewTemplateFill(
    botId: string,
    templatePath: string,
    outputPath: string,
    values: Record<string, string>,
  ): Promise<{ ok: boolean; relativePath: string; replacedCount: number; unfilledPlaceholders: string[] }> {
    return this.call('previewTemplateFill', { botId, templatePath, outputPath, values }, 60_000)
  }

  /** Runs OOXML structural + LibreOffice pagination layout check on a workspace document. */
  previewLayoutCheck(botId: string, relativePath: string): Promise<DocLayoutCheckResult> {
    return this.call('previewLayoutCheck', { botId, relativePath }, 60_000)
  }

  /** Exports workspace document or Markdown text into a `.docx` binary (base64). */
  previewExportDocx(params: {
    botId?: string
    relativePath?: string
    content?: string
    title?: string
    filename?: string
  }): Promise<{ filename: string; encoding: 'base64'; data: string }> {
    return this.call('previewExportDocx', params, 60_000)
  }

  /** Converts a `.docx` into PDF on host when LibreOffice (`soffice`) is installed. */
  previewExportPdf(params: {
    botId?: string
    relativePath?: string
    dataBase64?: string
    filename?: string
  }): Promise<{ supported: false; reason: string; message?: string } | { supported: true; engine: string; filename: string; encoding: 'base64'; data: string }> {
    return this.call('previewExportPdf', params, 60_000)
  }

  /** Lists persisted preview annotations for one file in a bot conversation. */
  chatAnnotationsList(botId: string, fileId: string): Promise<{ annotations: Array<Record<string, unknown>> }> {
    return this.call('chat.annotations.list', { botId, fileId })
  }

  /** Creates or updates a persisted preview annotation for one file in a bot conversation. */
  chatAnnotationsSave(botId: string, params: {
    fileId: string
    id?: string
    fileName?: string
    relativePath?: string
    anchor?: Record<string, unknown>
    body: string
  }): Promise<{ ok: boolean; annotation: Record<string, unknown> }> {
    return this.call('chat.annotations.save', { botId, ...params })
  }

  /** Deletes one persisted preview annotation for a file in a bot conversation. */
  chatAnnotationsDelete(botId: string, fileId: string, id: string): Promise<{ ok: boolean; deleted?: boolean }> {
    return this.call('chat.annotations.delete', { botId, fileId, id })
  }

  /** The group-details board, keyed by the current group and stored in the host's kv table. */
  groupKanbanGet(groupId: string): Promise<{ board: KanbanBoard }> {
    return this.call('groupKanbanGet', { groupId })
  }

  /** A save may be a compare-and-set: the host answers `{ conflict: true, current }` when the board changed. */
  groupKanbanSave(groupId: string, board: KanbanBoard): Promise<{ board?: KanbanBoard; conflict?: boolean; current?: KanbanBoard }> {
    return this.call('groupKanbanSave', { groupId, ...board })
  }

  groupMetaGet(groupId: string): Promise<{ meta: GroupMeta }> {
    return this.call('groupMetaGet', { groupId })
  }

  groupMetaSave(groupId: string, meta: GroupMeta): Promise<{ meta?: GroupMeta; conflict?: boolean; current?: GroupMeta }> {
    return this.call('groupMetaSave', { groupId, ...meta })
  }

  library(botId: string): Promise<{ items: LibraryItem[] }> {
    return this.call('library', { botId })
  }

  readArtifact(botId: string, artifactId: string, offset: number): Promise<ArtifactChunk> {
    return this.call('readArtifact', { botId, artifactId, offset })
  }

  renameArtifact(botId: string, artifactId: string, title: string): Promise<{ artifact: Artifact }> {
    return this.call('renameArtifact', { botId, artifactId, title })
  }

  pluginGetSettings(pluginId: string): Promise<{ pluginId?: string; value: Record<string, unknown>; schema?: Record<string, unknown> }> {
    return this.call('pluginGetSettings', { pluginId })
  }

  pluginSetSettings(pluginId: string, value: Record<string, unknown>): Promise<{ ok: boolean; pluginId?: string; value: Record<string, unknown> }> {
    return this.call('pluginSetSettings', { pluginId, value })
  }

  readMcpUiResource(serverId: string, uri: string): Promise<{ contents: Array<{ uri: string; mimeType: string; text: string }> }> {
    return this.call('readMcpUiResource', { serverId, uri }, 60_000)
  }

  callMcpToolFromUi(body: {
    serverId: string
    tool: string
    arguments: Record<string, unknown>
    confirmationId: string | null
    origin: { computerId?: string; botId: string; resourceUri: string }
  }): Promise<unknown> {
    return this.call('callMcpToolFromUi', body, 60_000)
  }

  /** Read-only global auto-concurrency governor snapshot (`host/src/concurrency/governor.rs`). */
  async concurrencyStatus(): Promise<ConcurrencyStatus | null> {
    return parseConcurrencyStatus(await this.call<unknown>('concurrencyStatus', {}))
  }

  /** Lists distilled skill proposals and workflow drafts (`kind: 'all'`, omit `status` when querying both). */
  distillList(body?: { kind?: 'all' | 'skill' | 'workflow'; status?: string; botId?: string }): Promise<DistillListResponse> {
    return this.call('distillList', body ?? { kind: 'all' })
  }

  distillGet(id: string, kind?: 'skill' | 'workflow'): Promise<DistillGetResponse> {
    return this.call('distillGet', kind ? { id, kind } : { id })
  }

  distillTrajectory(body: Record<string, unknown>): Promise<unknown> {
    return this.call('distillTrajectory', body, 60_000)
  }

  distillApproveSkillProposal(body: {
    id: string
    name?: string
    description?: string
    instructions?: string
    enableForBots?: string[]
  }): Promise<{ proposal: SkillProposal; skill: { id: string; name: string } }> {
    return this.call('distillApproveSkillProposal', body, 60_000)
  }

  distillDismissSkillProposal(body: {
    id: string
    reason?: string
    delete?: boolean
  }): Promise<{ deleted: boolean; proposal?: SkillProposal; id?: string }> {
    return this.call('distillDismissSkillProposal', body)
  }

  distillApproveWorkflowDraft(body: {
    id: string
    title?: string
    enable?: boolean
  }): Promise<{ draft: WorkflowDraft; workflow: WorkflowSummary }> {
    return this.call('distillApproveWorkflowDraft', buildApproveWorkflowDraftPayload(body), 60_000)
  }

  distillDismissWorkflowDraft(body: {
    id: string
    reason?: string
    delete?: boolean
  }): Promise<{ deleted: boolean; draft?: WorkflowDraft; id?: string }> {
    return this.call('distillDismissWorkflowDraft', body)
  }

  /** Secret-free cross-machine login profile sync status & OAuth ownership (`host/src/agent/profile_sync.rs`). */
  loginProfileSyncStatus(profileId?: string): Promise<LoginProfileSyncStatus> {
    return this.call('loginProfileSyncStatus', profileId ? { profileId } : {})
  }

  /** Synchronizes API Key (`apiKey`) login profiles over E2E-encrypted Codync Network channels. */
  syncLoginProfilesEnv(body: {
    computerId?: string
    profileIds?: string[]
    autoSyncEnv?: boolean
  }): Promise<SyncLoginProfilesEnvResult> {
    return this.call('syncLoginProfilesEnv', body, 60_000)
  }

  /** One-shot transfer of an OAuth (`account`) profile to a single peer slot and local delegation lock. */
  pushOAuthLoginProfile(body: {
    profileId: string
    computerId: string
    targetSlotId?: string
    overwrite?: boolean
  }): Promise<PushOAuthLoginProfileResult> {
    return this.call('pushOAuthLoginProfile', body, 60_000)
  }

  /** Reclaims or releases exclusive OAuth login profile slot ownership. */
  setOAuthLoginProfileOwnership(body: {
    profileId: string
    action: 'reclaim' | 'release'
    computerId?: string
    force?: boolean
    clearRemote?: boolean
  }): Promise<SetOAuthLoginProfileOwnershipResult> {
    return this.call('setOAuthLoginProfileOwnership', body, 60_000)
  }

  /** Same-engine multi-profile auto-rotation status for a bot (`host/src/api/rotation.rs`). */
  async botRotationStatus(botId: string): Promise<BotRotationStatus | null> {
    return parseBotRotationStatus(await this.call<unknown>('botRotationStatus', { botId }))
  }

  /** Updates per-bot same-engine multi-profile auto-rotation config (`host/src/api/rotation.rs`). */
  async setBotRotation(params: SetBotRotationParams): Promise<BotRotationStatus | null> {
    return parseBotRotationStatus(await this.call<unknown>('setBotRotation', params))
  }

  /** Cross-machine read-only MCP & skill sharing policy, mirrors, and cached skills (`host/src/api/remote_share.rs`). */
  async remoteSharePolicy(): Promise<RemoteSharePolicyResponse | null> {
    return parseRemoteSharePolicyResponse(await this.call<unknown>('remoteSharePolicy', {}))
  }

  /** Updates this computer's cross-machine read-only MCP & skill sharing policy (`host/src/api/remote_share.rs`). */
  async setRemoteSharePolicy(patch: SetRemoteSharePolicyPatch): Promise<SetRemoteSharePolicyResponse | null> {
    return parseSetRemoteSharePolicyResponse(await this.call<unknown>('setRemoteSharePolicy', patch))
  }

  /** Discovers strictly read-only MCP tools shared by paired online computers (`host/src/api/remote_share.rs`). */
  async remoteSharedMcpTools(params?: { computer?: string; serverId?: string }): Promise<RemoteSharedMcpToolsResponse | null> {
    const body: Record<string, string> = {}
    const computer = params?.computer?.trim()
    const serverId = params?.serverId?.trim()
    if (computer) body.computer = computer
    if (serverId) body.serverId = serverId
    return parseRemoteSharedMcpToolsResponse(await this.call<unknown>('remoteSharedMcpTools', body, 60_000))
  }

  /** Lists read-only skills shared by paired online computers (`host/src/api/remote_share.rs`). */
  async remoteSharedSkills(params?: { computer?: string }): Promise<RemoteSharedSkillsResponse | null> {
    const body: Record<string, string> = {}
    const computer = params?.computer?.trim()
    if (computer) body.computer = computer
    return parseRemoteSharedSkillsResponse(await this.call<unknown>('remoteSharedSkills', body, 60_000))
  }

  /** Reads a shared remote skill's `SKILL.md` in read-only mode without touching local skills (`host/src/api/remote_share.rs`). */
  async remoteSharedSkillRead(params: { computer: string; skillId: string; cache?: boolean }): Promise<RemoteSharedSkillContent | null> {
    const body: Record<string, unknown> = {
      computer: params.computer.trim(),
      skillId: params.skillId.trim(),
    }
    if (params.cache !== undefined) body.cache = params.cache
    return parseRemoteSharedSkillContent(await this.call<unknown>('remoteSharedSkillRead', body, 30_000))
  }

  /** Local-only redacted audit trail of inbound cross-machine share calls (`host/src/api/remote_share.rs`). */
  async remoteShareAudit(): Promise<RemoteShareAuditResponse | null> {
    return parseRemoteShareAuditResponse(await this.call<unknown>('remoteShareAudit', {}))
  }

  /** Probes whether an isolated remote browser is available and its current session status for `botId`. */
  async browserStatus(botId: string): Promise<BrowserStatusResponse | null> {
    return parseBrowserStatusResponse(await this.call<unknown>('browserStatus', { botId }))
  }

  /** Opens or attaches to an isolated remote browser session for `botId`. */
  async browserOpen(params: BrowserOpenParams): Promise<BrowserOpenResponse | null> {
    const viewport = clampBrowserViewport(params.width ?? 1280, params.height ?? 800)
    const body: Record<string, unknown> = { botId: params.botId, width: viewport.width, height: viewport.height }
    if (params.url !== undefined) body.url = params.url
    return parseBrowserOpenResponse(await this.call<unknown>('browserOpen', body, 60_000))
  }

  /** Navigates an isolated remote browser session to a URL or runs a history/reload action. */
  async browserNavigate(params: BrowserNavigateParams): Promise<BrowserNavigateResponse | null> {
    const body: Record<string, unknown> = { sessionId: params.sessionId }
    if (params.url !== undefined) body.url = params.url
    if (params.action !== undefined) body.action = params.action
    return parseBrowserNavigateResponse(await this.call<unknown>('browserNavigate', body, 30_000))
  }

  /** Sends a mouse, wheel, key, text, or paste input event to an isolated remote browser session. */
  async browserInput(sessionId: string, event: BrowserInputEvent): Promise<BrowserEmptyResponse | null> {
    return parseBrowserInputResponse(await this.call<unknown>('browserInput', { sessionId, event }, 10_000))
  }

  /** Resizes the isolated remote browser viewport. */
  async browserResize(sessionId: string, width: number, height: number): Promise<BrowserResizeResponse | null> {
    const viewport = clampBrowserViewport(width, height)
    return parseBrowserResizeResponse(await this.call<unknown>(
      'browserResize',
      { sessionId, width: viewport.width, height: viewport.height },
      10_000,
    ))
  }

  /** Acknowledges receipt/rendering of a frame sequence number for backend flow control. */
  async browserFrameAck(sessionId: string, seq: number): Promise<BrowserEmptyResponse | null> {
    return parseBrowserFrameAckResponse(await this.call<unknown>('browserFrameAck', { sessionId, seq }, 10_000))
  }

  /** Starts or ends human takeover of an isolated remote browser session, optionally resuming the bot. */
  async browserTakeover(params: BrowserTakeoverParams): Promise<BrowserTakeoverResponse | null> {
    const body: Record<string, unknown> = {
      botId: params.botId,
      sessionId: params.sessionId,
      on: params.on,
    }
    if (params.resumeBot !== undefined) body.resumeBot = params.resumeBot
    return parseBrowserTakeoverResponse(await this.call<unknown>('browserTakeover', body, 20_000))
  }

  /** Closes an isolated remote browser session (and optionally stops the browser process). */
  async browserClose(params: BrowserCloseParams): Promise<BrowserEmptyResponse | null> {
    const body: Record<string, unknown> = { sessionId: params.sessionId }
    if (params.stopBrowser !== undefined) body.stopBrowser = params.stopBrowser
    return parseBrowserCloseResponse(await this.call<unknown>('browserClose', body, 15_000))
  }

  /** Subscribes to `/browser/{sessionId}` frames, metadata updates, and closed notifications. */
  browserStream(
    sessionId: string,
    onEvent: (event: BrowserStreamEvent) => void,
    onEnd: (error: HostError | null) => void,
  ): () => void {
    if (!isValidBrowserSessionId(sessionId)) {
      let stopped = false
      queueMicrotask(() => {
        if (!stopped) onEnd(new HostError(400, 'Invalid browser session id'))
      })
      return () => {
        stopped = true
      }
    }
    return this.transport.stream(
      `/browser/${encodeURIComponent(sessionId)}`,
      (line) => {
        const event = parseBrowserStreamLine(line)
        if (event) onEvent(event)
      },
      onEnd,
    )
  }

  /** `hostVersion`: the host's version, once `hello` said it; a new connection to the same computer starts from the last one's. */
  constructor(readonly transport: HostTransport, readonly hostVersion?: string) {}

  call<T>(method: string, body: unknown = {}, timeoutMs = 20_000): Promise<T> {
    return this.transport.call(method, body, timeoutMs) as Promise<T>
  }

  /** Catch-up since `since`, then live updates; `late`, how long the event waited for the window (ms). */
  events(since: number, client: string, onEvent: (e: HostEvent, late: number) => void, onEnd: (error: HostError | null) => void) {
    const query = new URLSearchParams({ since: String(since), client })
    const batch = inBatches(({ line, sentAt }: { line: string; sentAt: number }) => {
      // One this app has no use for still counts toward the catch-up `hello` announced.
      onEvent(parseEvent(line) ?? { type: 'skipped' }, Date.now() - sentAt)
    })
    const close = this.transport.stream(`/events?${query}`, (line, sentAt = Date.now()) => batch.push({ line, sentAt }), (error) => {
      try {
        batch.flush()
      } finally {
        batch.close()
        onEnd(error)
      }
    })
    return () => {
      batch.close()
      close()
    }
  }

  hello() {
    return this.call<Hello>('hello').then((h) => {
      return { ...h, backends: h.backends ?? [], screen: normalizeScreen(h.screen) ?? undefined, workflows: h.workflows === true }
    })
  }

  async history(botId: string, beforeSeq: number, limit = 100) {
    return (await this.call<{ entries: Entry[] }>('history', { botId, beforeSeq, limit })).entries
  }

  /** `pasted`: what the user pasted rather than typed, which memory never takes as their own words. `replyTo`: the
   * chat message this one replies to, or the part of it the user selected (`replyPart`). */
  /** `call`: the voice call it was said in (on-device or speech to text). */
  async send(
    botId: string,
    text: string,
    clientNonce: string,
    attachments: string[] | null,
    pasted: string[] = [],
    replyTo: ReplyQuote | null = null,
    call: string | null = null,
    targeting: { mentions?: string[]; directed?: boolean } = {},
  ) {
    const sideAsk = replyTo ? isSideAskQuote(replyTo) : false
    const reply = replyTo
      ? sideAsk
        ? { replyTo: replyTo.id, sideAsk: true, sideConclusion: replyTo.text }
        : { replyTo: replyTo.id, ...(replyTo.part ? { replyPart: replyTo.text } : {}) }
      : {}
    const target = targeting.mentions?.length
      ? { mentions: targeting.mentions, ...(targeting.directed ? { directed: true } : {}) }
      : {}
    return (await this.call<{ entry: Entry }>('send', {
      botId,
      text,
      clientNonce,
      attachments,
      ...(pasted.length ? { pasted } : {}),
      ...reply,
      ...(call ? { call } : {}),
      ...target,
    })).entry
  }

  /** One question beside the chat, asked from a snapshot of the main conversation and this side conversation's
   * answered turns; the host writes no entry. */
  sideAsk(botId: string, question: string, context: SideContextLine[], history: SideHistoryTurn[], quote?: SideQuote | null, mode?: 'rewrite') {
    // The host may spend a minute opening the agent and up to three more answering; wait as long as it does.
    return this.call<{ answer: string }>('sideAsk', { botId, question, context, history, ...(quote ? { quote } : {}), ...(mode ? { mode } : {}) }, 240_000)
  }

  /** Bytes per `upload` call: base64 of it stays well under the channel's 1 MiB message. */
  static uploadChunk = 384 * 1024

  /** One file for a message, in chunks: to `botId`'s chat, or with `taskId` to the thread of that task of the bot's;
   *  with no `botId` (''), for a thread starting without a bot. */
  async upload(botId: string, uploadId: string, name: string, data: Uint8Array, taskId?: string) {
    let offset = 0
    do {
      const end = Math.min(offset + HostClient.uploadChunk, data.length)
      await this.call('upload', { ...(botId ? { botId } : {}), ...(taskId ? { taskId } : {}), uploadId, name, data: toBase64(data.subarray(offset, end)), offset, done: end === data.length }, 60_000)
      offset = end
    } while (offset < data.length)
  }

  async readUpload(botId: string, uploadId: string) {
    const parts: Uint8Array[] = []
    let size = 0
    for (;;) {
      const res = await this.call<{ data: string; size: number }>('readUpload', { botId, uploadId, offset: size }, 60_000)
      const chunk = fromBase64(res.data)
      if (!chunk.length) break
      parts.push(chunk)
      size += chunk.length
      if (size >= res.size) break
    }
    const out = new Uint8Array(size)
    let at = 0
    for (const p of parts) {
      out.set(p, at)
      at += p.length
    }
    return out
  }
}

export function toBase64(bytes: Uint8Array) {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(binary)
}

export function fromBase64(text: string) {
  const binary = atob(text)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}
