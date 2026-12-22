import {
  isGroup,
  isWorking,
  needsYou,
  normalizeBot,
  unseen,
  type Bot,
  type BotDraft,
  type DirListing,
  type Entry,
  type GroupDraft,
  type Hello,
  type LoginProfile,
  type ModelPick,
  type ReplyQuote,
  type ScreenState,
  type SharedFile,
  type Usage,
} from '@shared/models'
import { groupMetaForSave, parseGroupMeta, type GroupMeta } from '@shared/group-meta'
import { normalizePullRequest, type PullRequest } from '@shared/pull-request'
import type { CallLine } from '@shared/calls'
import { localEntryId } from '@shared/threads'
import { OLD_MAX_THREADS, type ThreadModel, type ThreadOptions, type ThreadSetup } from '@shared/work'
import { normalizePlanText, type PlanText } from '@shared/plans'
import type { Login } from '@shared/fallbacks'
import { isUnknownMethodError, type HostClient } from '../client/host-client'
import { workflowApprovalFailure } from '@shared/analytics'
import { analytics } from './analytics'
import type { NetworkView } from '@shared/network'
import type { ConcurrencyStatus } from '@shared/concurrency'
import type { SkillProposal, WorkflowDraft } from '@shared/distill'
import { decideWorkflowStep } from '../views/workflows/api'
import type {
  LoginProfileSyncStatus,
  PushOAuthLoginProfileResult,
  SetOAuthLoginProfileOwnershipResult,
  SyncLoginProfilesEnvResult,
} from '@shared/profile-sync'
import { readSharedFile } from '../../shared/files.ts'
import { parseRemoteAddress } from '../lib/remote-members.ts'
import { errorText } from '../lib/error-text'
import { latestOnly } from '../lib/latest-only'
import { trNow } from '../lib/tr-now.ts'
import { prefs } from '../lib/prefs'
import { noteActiveDay } from '../lib/use-kofi-ask'
import { updatePayload } from './bot-draft'
import { BotExport } from './bot-import'
import { FileDownloads } from './file-downloads'
import { BotSections } from './bot-sections'
import { DevServerCommands } from './dev-servers'
import { BotSync, sleep } from './bot-sync'
import { fileSize, filesToResend, type OutgoingFile } from './outgoing-files.ts'
import { deliveryPhase } from './delivery-phase.ts'
import { canRecall, canRecallStopped, refusalText, stopNotice, type RecallAnswer } from '@shared/recall'
import { emitPluginSettingsChanged } from '../views/plugin-sandbox'
import { refilled } from '@shared/rewind'

export { builtInBackendName, type Connection } from './bot-mirror'

/** What a message carries besides its text; `replyTo` shows on the bubble until the computer's own quote replaces it. */
export interface SendOptions {
  files?: OutgoingFile[]
  nonce?: string
  pasted?: string[]
  replyTo?: ReplyQuote | null
  /** The voice call it was said in. */
  call?: string | null
  /** Explicit group member targets selected/mentioned in the message. */
  mentions?: string[]
  directed?: boolean
}

/** What became of the bot's folder in a rewind (`rewind`'s `folder`). */
export type RewindFolder = 'kept' | 'restored' | 'unavailable' | 'failed'

/** A thread, as the computer is asked about it: the bot and its task, never the thread's own id. */
export interface ThreadRef {
  botId: string
  taskId: string
}

export const QUICK_REACTIONS = ['👍', '❤️', '😂', '🎉', '👀', '✅']

/** How many older pages opening a task's card loads to find it, like the iPhone. */
const CARD_PAGES = 5

/**
 * One computer's mirror (bots, transcripts), kept by one events stream (catch-up since
 * `rev`, then live). Port of kit's `BotStore`.
 */
export class BotStore extends BotSync {
  readonly fileDownloads = new FileDownloads(() => this.changed())
  readonly sections = new BotSections(() => this.bots, () => this.changed(), (op, undo) => this.perform(op, true, undo))
  readonly devServers = new DevServerCommands((op) => this.perform(op), (op) => this.withLink(op))
  readonly botExport = new BotExport(this)
  readonly remoteBotsByHost = new Map<string, RemoteBotSummary[]>()

  override retire() { this.fileDownloads.retire(); super.retire() }

  private outgoingFiles = new Map<string, OutgoingFile[]>()
  private groupMetas = new Map<string, GroupMeta>()
  private groupMetaLoading = new Map<string, Promise<GroupMeta | null>>()
  private groupMetaSaving = new Set<string>()

  /** The message sent from here last: its row in the queue scrolls into view (`QueuedMessages`). */
  lastSentNonce: string | null = null

  /** A new MCP app's command, with the token shown only once: kept here, so leaving Computers while it's made never loses it. */
  mcpCommand: string | null = null

  setMcpCommand(command: string | null) {
    this.mcpCommand = command
    this.changed()
  }

  groupMeta(botId: string): GroupMeta | null {
    return this.groupMetas.get(botId) ?? null
  }

  isGroupMetaSaving(botId: string): boolean {
    return this.groupMetaSaving.has(botId)
  }

  loadGroupMeta(botId: string): Promise<GroupMeta | null> {
    if (this.retired) return Promise.resolve(null)
    const inflight = this.groupMetaLoading.get(botId)
    if (inflight) return inflight
    const task = (async () => {
      try {
        const res = await this.withLink((client) => client.groupMetaGet(botId))
        const parsed = parseGroupMeta(res.meta)
        this.groupMetas.set(botId, parsed)
        this.changed()
        return parsed
      } catch {
        return this.groupMetas.get(botId) ?? null
      } finally {
        this.groupMetaLoading.delete(botId)
      }
    })()
    this.groupMetaLoading.set(botId, task)
    return task
  }

  async setGroupChatPaused(botId: string, chatPaused: boolean): Promise<boolean> {
    if (this.retired || this.groupMetaSaving.has(botId)) return false
    this.groupMetaSaving.add(botId)
    this.changed()
    try {
      const saved = await this.withLink(async (client) => {
        let base = this.groupMetas.get(botId)
        if (!base) {
          base = parseGroupMeta((await client.groupMetaGet(botId)).meta)
        }
        let result = await client.groupMetaSave(botId, groupMetaForSave({ ...base, chatPaused }))
        if (result.conflict && result.current) {
          const fresh = parseGroupMeta(result.current)
          result = await client.groupMetaSave(botId, groupMetaForSave({ ...fresh, chatPaused }))
        }
        return result.meta ?? result.current ?? { ...base, chatPaused }
      }, true)
      this.groupMetas.set(botId, parseGroupMeta(saved))
      this.changed()
      return true
    } catch (error) {
      this.setError(errorText(error))
      return false
    } finally {
      this.groupMetaSaving.delete(botId)
      this.changed()
    }
  }

  async send(text: string, botId: string, { files = [], nonce = crypto.randomUUID(), pasted = [], replyTo = null, call = null, mentions, directed }: SendOptions = {}): Promise<boolean> {
    const trimmed = text.trim()
    if ((!trimmed && !files.length && !replyTo) || this.retired) return false
    this.lastSentNonce = nonce
    const data: Entry['data'] = { text: trimmed, status: 'sending', clientNonce: nonce }
    if (pasted.length) data.pasted = pasted
    if (call) data.call = call
    if (replyTo) data.replyTo = replyTo
    if (files.length) {
      data.attachments = files.map((f) => ({ id: f.id, name: f.name, size: fileSize(f) }))
      this.outgoingFiles.set(nonce, files)
    }
    this.upsert({
      id: `local-${nonce}`, seq: Number.MAX_SAFE_INTEGER, botId, rev: 0, kind: 'user',
      turn: 0, data, createdAt: Date.now(), updatedAt: 0,
    })
    this.changed()
    try {
      // Safe to repeat: the computer skips a nonce it already has.
      const e = await this.withLink(async (client) => {
        const pending = this.outgoingFiles.get(nonce)
        const ids = pending ? await uploadFiles(client, botId, pending) : null
        return client.send(botId, trimmed, nonce, ids, pasted, replyTo, call, { mentions, directed })
      }, true)
      this.outgoingFiles.delete(nonce)
      this.upsert(e)
      this.changed()
      // Only once it arrived, so a resend counts once.
      noteActiveDay()
      if (!call) prefs.promptsSent.set(prefs.promptsSent.get() + 1)
      return true
    } catch (error) {
      if (this.outgoingFiles.has(nonce)) this.lastError = `Couldn't send the files: ${error instanceof Error ? error.message : error}`
      this.markLocal(nonce, botId, 'failed')
      return false
    }
  }

  /** Asks this computer to update itself while it's behind this app (`installHostUpdate`). */
  requestHostUpdate() {
    this.hostUpdate = { kind: 'requested', at: Date.now() }
    this.changed()
    void this.withLink((c) => c.call('installHostUpdate', {})).catch((error: unknown) => {
      this.hostUpdate = { kind: 'failed', message: error instanceof Error ? error.message : String(error) }
      this.changed()
    })
  }

  deliveryPhase(entry: Entry) {
    return deliveryPhase(entry, filesToResend(entry, this.outgoingFiles) !== null)
  }

  /** Only a still-failed local row can be recovered: a stale click must never remove a host receipt. */
  restoreFailed(entry: Entry, { draftKey, thread, restoreReply }: {
    draftKey: string; thread?: ThreadRef; restoreReply?: (quote: ReplyQuote) => void
  }): boolean {
    const list = thread ? this.threadEntriesOf(entry.botId) : this.entries.get(entry.botId) ?? []
    const current = list.find((e) => e.id === entry.id)
    if (!current || current.rev !== 0 || current.id !== localEntryId(current.data.clientNonce ?? '') || current.data.status !== 'failed') return false
    const files = filesToResend(current, this.outgoingFiles)
    const text = refilled(current.data.text ?? '', this.composerDrafts.get(draftKey))
    this.composerDrafts.set(draftKey, text)
    if (files?.length) this.draftFiles.set(draftKey, [...files, ...this.draftFiles.get(draftKey)])
    if (current.data.pasted?.length) this.recalledPasted.set(draftKey, [...current.data.pasted, ...(this.recalledPasted.get(draftKey) ?? [])])
    if (current.data.replyTo && !thread) restoreReply?.(current.data.replyTo)
    this.lastRecall = { draftKey, at: Date.now(), text, via: 'button' }
    if (thread) this.discardFromThread(current)
    else this.discard(current)
    if (files === null) this.setError(trNow('Text restored. Some attachments are unavailable on this device; attach them again before sending.'))
    analytics.track({ event: 'failed_send_restored', scope: thread ? 'thread' : 'chat', outcome: files === null ? 'missing_attachments' : 'restored' })
    this.changed()
    return true
  }

  retry(entry: Entry) {
    const files = filesToResend(entry, this.outgoingFiles)
    if (!files) return this.setError(trNow("This message's files aren't on this device anymore. Delete it and attach them again."))
    const text = entry.data.text ?? ''
    if (!text && !files.length && !entry.data.replyTo) return
    this.dropEntry(entry)
    this.send(text, entry.botId, { files, nonce: entry.data.clientNonce, replyTo: entry.data.replyTo, pasted: entry.data.pasted, call: entry.data.call })
  }

  discard(entry: Entry) {
    if (entry.data.clientNonce) this.outgoingFiles.delete(entry.data.clientNonce)
    this.dropEntry(entry)
    this.changed()
    this.scheduleSave()
  }

  private dropEntry(entry: Entry) {
    this.entries.set(entry.botId, (this.entries.get(entry.botId) ?? []).filter((e) => e.id !== entry.id))
  }

  private markLocal(nonce: string, botId: string, status: string) {
    const list = this.entries.get(botId)
    const i = list?.findIndex((e) => e.id === `local-${nonce}`) ?? -1
    if (!list || i < 0) return
    const next = [...list]
    next[i] = { ...next[i]!, data: { ...next[i]!.data, status } }
    this.entries.set(botId, next)
    this.changed()
    this.scheduleSave()
  }

  /** A sent file's bytes: cached after the first fetch (sent files never change). */
  attachmentData(fileId: string, botId: string): Promise<Uint8Array | null> {
    return this.cachedFile(fileId, (client) => client.readUpload(botId, fileId))
  }

  /** A file a bot shared, read whole and checked: cached after the first fetch (shared files never change). */
  sharedFileData(file: SharedFile, entryId: string): Promise<Uint8Array | null> {
    return this.cachedFile(file.id, (client) => readSharedFile(file, (offset) => client.readFile(entryId, file.id, offset)))
  }

  private async cachedFile(id: string, fetch: (client: HostClient) => Promise<Uint8Array>): Promise<Uint8Array | null> {
    const cached = attachmentCache.get(id)
    if (cached) return cached
    const client = this.live
    if (!client) return null
    try {
      const data = await fetch(client)
      cacheAttachment(id, data)
      return data
    } catch {
      return null
    }
  }

  /** `doubleEsc`: the user pressed Esc twice in the chat (`useDoubleEsc`), which analytics tells from a press on Stop. */
  stop(botId: string, via?: 'doubleEsc') {
    this.perform((c) => c.call('stop', via ? { botId, via } : { botId }), true)
  }

  /** Back to the head of the chain from a fallback: the bot's own agent, or with `taskId` that thread's; now if it's
   *  idle, else from its next turn. The host posts the chat line. */
  switchBack(botId: string, taskId?: string) {
    this.perform((c) => c.call('switchBack', taskId ? { botId, taskId } : { botId }), true)
  }

  /** What a bot's chat runs on, picked in its message box (`setChatModel`): it becomes the bot's own, the agent it ran
   *  on moves to the front of its fallbacks, and an idle bot moves to it now. */
  setChatModel(botId: string, login: Login, model: ModelPick): Promise<boolean> {
    return this.perform((c) => c.call('setChatModel', { botId, backend: login.backend, loginProfile: login.loginProfile ?? null, model }))
  }

  /** A turn waiting for a limit to reset stays as it is: its messages don't go out again. */
  cancelResend(botId: string, taskId?: string) {
    this.perform((c) => c.call('cancelResend', taskId ? { botId, taskId } : { botId }))
  }

  /** What rewinding to `entry` offers (`rewindPoint`): whether the bot's folder can go back too. One in a `thread` is
   *  named by its bot and task. */
  async rewindPoint(entry: Entry, thread?: ThreadRef): Promise<{ folder: boolean }> {
    const client = await this.ready()
    return client.call<{ folder: boolean }>('rewindPoint', { botId: thread?.botId ?? entry.botId, taskId: thread?.taskId, entryId: entry.id })
  }

  /** Takes the chat back to the user's `entry` (`rewind`): the computer's updates take it and what followed it out of
   *  every client, and its text goes back to the message box (`draftKey`). With `folder`, the bot's folder goes back
   *  too; when it couldn't, the dialog says so. */
  rewind(entry: Entry, { folder, thread, draftKey }: { folder: boolean; thread?: ThreadRef; draftKey: string }): Promise<boolean> {
    return this.perform(async (c) => {
      const res = await c.call<{ text: string; folder: RewindFolder }>('rewind', { botId: thread?.botId ?? entry.botId, taskId: thread?.taskId, entryId: entry.id, folder })
      this.composerDrafts.set(draftKey, refilled(res.text, this.composerDrafts.get(draftKey)))
      if (res.folder === 'unavailable') this.lastError = "The chat was rewound. The bot's folder has no saved version from then, so it stayed as it is."
      else if (res.folder === 'failed') this.lastError = "The chat was rewound, but the bot's folder couldn't go back."
      this.changed()
    })
  }

  /** The bot's agent starts over (`via`: the bot's menu, or `/new` typed in its chat); the chat gets its divider. */
  newSession(botId: string, via: 'menu' | 'command' = 'menu') {
    this.perform((c) => c.call('newSession', { botId, via }))
  }

  /** A finished call's line, with the rest of its transcript; the chat then shows the call's messages behind it. */
  async endCall(botId: string, call: string, seconds: number, lines: CallLine[]) {
    try {
      // Safe to repeat: the computer ends a call once.
      const { entry } = await this.withLink((c) => c.call<{ entry: Entry | null }>('endCall', { botId, callId: call, seconds, lines }), true)
      if (entry) this.upsert(entry)
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error)
    }
  }

  /** A call's audio is live: the lead speaks first (only a host with leads marks one, so an older host never gets this). */
  callStarted(botId: string, call: string) {
    if (!this.bots.get(botId)?.lead) return
    // Its opening is the call's, like everything said on it.
    this.perform((c) => c.call('callStarted', { botId, callId: call }))
  }

  screenTakeover(on: boolean) {
    this.perform(async (c) => {
      this.screen = await c.call<ScreenState>('screenTakeover', { on })
      this.changed()
    }, true)
  }

  /** Only the computer itself may turn remote screen on. */
  async setScreenEnabled(on: boolean) {
    this.screen = await (await this.ready()).call<ScreenState>('setScreenEnabled', { enabled: on })
    this.changed()
  }

  /** Product analytics on this computer; undefined before hello. */
  get analytics() {
    return this.hello?.analytics
  }

  /** Only the computer itself may change analytics (the host accepts it from loopback). */
  async setAnalytics(enabled: boolean) {
    const res = await (await this.ready()).call<{ enabled: boolean }>('setAnalytics', { enabled })
    if (this.hello) this.hello = { ...this.hello, analytics: res.enabled }
    this.changed()
  }

  /** Whether this computer starts a thread the user asks for themselves; false before hello or on older hosts. */
  get startsThreads() {
    return this.hello?.startThread === true
  }

  /** Threads may start without a bot here (`startThread` without `botId`). */
  get startsThreadsWithoutBot() {
    return this.hello?.threadsWithoutBot === true
  }

  /** A workflow can be built by talking to a thread here (`startThread` with `setup.workflow`). */
  get buildsWorkflowsInThreads() {
    return this.hello?.workflowThreads === true
  }

  /** A thread can be started on a login of its agent here (`startThread` with `setup.loginProfile`). */
  get startsThreadsOnLogins() {
    return this.hello?.threadLogins === true
  }

  /** A thread can start with files here (`startThread` with `attachments`). */
  get startsThreadsWithFiles() {
    return this.hello?.threadFiles === true
  }

  /** Bots have a list of projects and a worktree mode here; their `cwd` is always their own folder. */
  get hasProjects() {
    return this.hello?.projects === true
  }

  /** A new thread can name its place in a git project here (`startThread` with `setup.place`). */
  get startsThreadsInPlace() {
    return this.hello?.threadPlace === true
  }

  /** Plan threads here: `/plan`, the + menu's Plan, `readPlan`. */
  get hasPlanThreads() {
    return this.hello?.planThreads === true
  }

  /** The host filters notifications by level, and a bot can set its own. */
  get notificationLevels() {
    return this.hello?.notificationLevels === true
  }

  /** A bot's threads at once may be Unlimited here (`maxThreads` null). */
  get unlimitedThreads() {
    return this.hello?.unlimitedThreads === true
  }

  /** The most a bot's threads at once may be set to here. */
  get maxThreadsLimit() {
    return this.hello?.maxThreadsLimit ?? OLD_MAX_THREADS
  }

  /** Bots have shared folders here, linked into each new worktree of a project. */
  get fillsWorktrees() {
    return this.hello?.worktreeFill === true
  }

  /** A thread without a bot sent no folder gets one of its own here (an older host: the home folder). */
  get givesThreadsOwnFolders() {
    return this.hello?.threadFolders === true
  }

  /** An existing thread's model can be switched here (`setThreadModel`; its work row names it). */
  get switchesThreadModels() {
    return this.hello?.threadModel === true
  }

  /** An existing thread's agent and login can be switched here too (`setThreadModel` with `backend`). */
  get switchesThreadAgents() {
    return this.hello?.threadAgent === true
  }

  /** A bot chat's message box picks the bot's own agent, login and model here (`setChatModel`). */
  get picksChatModels() {
    return this.hello?.chatModel === true
  }

  /** A thread picked onto its own agent can follow its bot again here (`setThreadModel` with `follow`). */
  get threadsFollowBots() {
    return this.hello?.threadFollow === true
  }

  /** A thread's permissions, Fast mode and compaction change in its model panel here (`setThreadOptions`), and Thread
   *  settings have their own. */
  get changesThreadOptions() {
    return this.hello?.threadOptions === true
  }

  /** A thread can be renamed here (`renameWork`). */
  get renamesThreads() {
    return this.hello?.renameThreads === true
  }

  /** A routine's run takes messages here like any thread (`hello.routineRunsTalk`). */
  get routineRunsTalk() {
    return this.hello?.routineRunsTalk === true
  }

  /** A routine can name the folder its runs work in here (`saveRoutine` with `folder`). */
  get routinesHaveFolders() {
    return this.hello?.routineFolder === true
  }

  /** What the last thread without a bot started on here (agent, login, model, approvals), for the next one to start
   *  on; null when there was none or it can't run now. A host before it doesn't know the call: the app's own default. */
  lastPlainThread(): Promise<ThreadSetup | null> {
    return this.ready().then((c) => c.call<{ setup: ThreadSetup | null }>('lastPlainThread', {})).then((r) => r.setup, () => null)
  }

  /** A thread the user starts with `botId` themselves (null: without a bot, on the agent `setup` names), opened by
   *  `text`, its task on `setup` where that differs from the bot's: where its task is, the bot's (or the box's) id
   *  and the task's. */
  async startThread(botId: string | null, text: string, setup: ThreadSetup = {}, files: OutgoingFile[] = []): Promise<{ botId: string; taskId: string }> {
    // Its files go to the bot first (without one, to the computer's box of threads without a bot).
    const started = await this.withLink(async (c) => {
      const attachments = files.length ? await uploadFiles(c, botId ?? '', files) : undefined
      return c.call<{ botId: string; taskId: string }>('startThread', { ...(botId ? { botId } : {}), text: text.trim(), setup, ...(attachments ? { attachments } : {}) })
    })
    noteActiveDay()
    return started
  }

  /** Whether a bot with a new message moves to the top of this computer's roster; undefined before hello or on older hosts. */
  get autoOrder() {
    return this.hello?.autoOrder
  }

  /** Shown at once, put back if the computer refuses. */
  async setAutoOrder(enabled: boolean) {
    this.showAutoOrder(enabled)
    try {
      await (await this.ready()).call('setAutoOrder', { enabled })
    } catch (e) {
      this.showAutoOrder(!enabled)
      throw e
    }
  }

  /** Shown at once, put back if the computer refuses. */
  async setAutoResend(enabled: boolean) {
    const before = this.autoResend
    this.showAutoResend(enabled)
    try {
      await (await this.ready()).call('setAutoResend', { enabled })
    } catch (e) {
      if (before !== undefined) this.showAutoResend(before)
      throw e
    }
  }

  /** Shown at once, put back if the computer refuses. */
  async setBotThreadStatus(enabled: boolean) {
    const before = this.botThreadStatus
    this.showBotThreadStatus(enabled)
    try {
      await (await this.ready()).call('setBotThreadStatus', { enabled })
    } catch (e) {
      if (before !== undefined) this.showBotThreadStatus(before)
      throw e
    }
  }

  /** Days after a thread last ended that this computer deletes it (0: never); undefined before hello or on older hosts. */
  get threadKeepDays() {
    return this.hello?.threadKeepDays
  }

  /** Shown at once, put back if the computer refuses. */
  async setThreadKeepDays(days: number) {
    const before = this.hello?.threadKeepDays
    this.showThreadKeepDays(days)
    try {
      const res = await (await this.ready()).call<{ days: number }>('setThreadKeepDays', { days })
      this.showThreadKeepDays(res.days)
    } catch (e) {
      if (before !== undefined) this.showThreadKeepDays(before)
      throw e
    }
  }

  /** The Threads list's first page of older threads on this computer, once. */
  loadFirstOlderThreads() {
    if (!this.olderThreads.started) this.loadOlderThreads()
  }

  /** The Threads list's next page of older threads, as the list reaches its end. Only while connected to a host that
   * lists them. */
  loadOlderThreads() {
    if (this.hello?.threadKeepDays === undefined || this.connection.kind !== 'online') return
    this.olderThreads
      .loadNext(async (before) => (await this.ready()).call('olderThreads', before === undefined ? {} : { before }))
      .then(() => this.scheduleSave())
      .catch((e: unknown) => this.setError(errorText(e)))
  }

  /** Whether the Threads page can show `botId`'s thread `taskId`: in the bot's work, else found among the older threads;
   * one that is gone says so. */
  async findThread(botId: string, taskId: string): Promise<boolean> {
    if (this.bots.get(botId)?.work.some((t) => t.id === taskId)) return true
    try {
      const found = this.hello?.threadKeepDays !== undefined && await this.olderThreads.find(taskId, async (before) =>
        (await this.ready()).call('olderThreads', { botId, ...(before === undefined ? {} : { before }) }))
      if (!found) this.setError(trNow('That thread is no longer here'))
      return found
    } catch (e) {
      this.setError(errorText(e))
      return false
    }
  }

  /** The user's name for this computer, empty for its hostname (a cloud computer is named in Codync Cloud). */
  async setComputerName(name: string) {
    try {
      const res = await (await this.ready()).call<{ name: string }>('setComputerName', { name })
      this.setHostName(res.name)
    } catch (e) {
      this.setError(errorText(e))
    }
  }

  /** Deletes the credentials saved on this computer, for one whose key is gone; agents' own sign-ins stay. */
  async resetCredentials() {
    try {
      const res = await (await this.ready()).call<{ backends: Hello['backends'] }>('resetCredentials', {}, 60_000)
      this.showBackends(res.backends)
    } catch (e) {
      this.setError(errorText(e))
    }
  }

  /** Toggles the user's reaction; shown at once, then replaced by the host's copy. */
  react(entry: Entry, emoji: string) {
    const list = this.entries.get(entry.botId)
    const i = list?.findIndex((e) => e.id === entry.id) ?? -1
    if (!list || i < 0) return
    const reactions = [...(list[i]!.data.reactions ?? [])]
    const at = reactions.indexOf(emoji)
    if (at >= 0) reactions.splice(at, 1)
    else reactions.push(emoji)
    const next = [...list]
    next[i] = { ...next[i]!, data: { ...next[i]!.data, reactions } }
    this.entries.set(entry.botId, next)
    this.changed()
    this.perform(async (c) => {
      const res = await c.call<{ entry: Entry }>('react', { entryId: entry.id, emoji })
      this.upsert(res.entry)
      this.changed()
    })
  }

  /** A card's button: `entry` shows `choice` as answering (its spinner) while `op` runs. */
  private answer(entry: Entry, choice: string, op: (c: HostClient) => Promise<unknown>) {
    if (this.answering.has(entry.id)) return
    this.answering.set(entry.id, choice)
    this.changed()
    void (async () => {
      try {
        await this.withLink(op, true)
      } catch (error) {
        this.lastError = error instanceof Error ? error.message : String(error)
      }
      this.answering.delete(entry.id)
      this.changed()
    })()
  }

  respond(entry: Entry, option: string | null) {
    this.answer(entry, option ?? '', async (c) => {
      await c.call('respondPermission', { entryId: entry.id, optionId: option })
      // The card's own update follows on the events stream; hold the spinner until then.
      await sleep(2000)
    })
  }

  /** Presses one of a choice card's options (`request_decision`): the choice reaches the bot (or the thread that
   *  asked) as the user's next message, from the computer. */
  decide(entry: Entry, option: string) {
    this.answer(entry, option, async (c) => {
      await c.call('respondDecision', { entryId: entry.id, option })
      // The card's own update follows on the events stream; hold the spinner until then.
      await sleep(2000)
    })
  }

  /** Approves or rejects a workflow approval card directly in chat (`decideWorkflowStep`). */
  decideWorkflowApproval(entry: Entry, approved: boolean) {
    const stepId = entry.data.workflowApproval?.stepId ?? entry.data.stepId
    if (!stepId) return
    this.answer(entry, approved ? 'approve' : 'reject', async (c) => {
      try {
        await decideWorkflowStep(c, stepId, approved)
      } catch (error) {
        analytics.track({
          event: 'workflow_approval_answered',
          approved,
          outcome: 'failed',
          error: workflowApprovalFailure(error),
        })
        throw error
      }
      analytics.track({ event: 'workflow_approval_answered', approved, outcome: 'answered' })
      // The host settles the notice entry and run state via events; keep spinner briefly until it arrives.
      await sleep(2000)
    })
  }

  /** Has a queued message handled now (`steer`): the computer's update takes it out of the queue. One in a
   *  `thread` is named by its bot and task, never by its own id. */
  steer(entry: Entry, thread?: ThreadRef) {
    if (this.isOffline || entry.data.steering) return
    this.answer(entry, 'steer', (c) => c.call('steer', { botId: thread?.botId ?? entry.botId, taskId: thread?.taskId, entryId: entry.id }))
  }

  /** Edit on a queued message (`recallQueued`): once the computer takes it out of the queue, its words go to the message
   *  box `draftKey` before what was there, its files with the box's (still on the computer, sent again by id), and
   *  what was pasted goes with the next send. Its quote comes back for the caller (`restoreReply`). Too late (the
   *  agent has it) or gone, the box stays and the reason shows. Its row's buttons wait meanwhile. */
  recallQueued(entry: Entry, { thread, draftKey, via = 'button', restoreReply }: {
    thread?: ThreadRef; draftKey: string; via?: 'button' | 'key'; restoreReply?: (quote: ReplyQuote) => void
  }) {
    const draftMerged = !!this.composerDrafts.get(draftKey).trim() || this.draftFiles.get(draftKey).length > 0
    this.answer(entry, 'edit', async (c) => {
      const res = await c.call<RecallAnswer>('recallQueued', {
        botId: thread?.botId ?? entry.botId, taskId: thread?.taskId, entryId: entry.id, via, draftMerged,
      })
      if (res.refused) {
        this.lastError = trNow(refusalText(res.refused))
        return
      }
      this.refill(res, { thread, draftKey, via, restoreReply })
    })
  }

  /** A message back from the computer goes to the box `draftKey`: its words before what was there, its files with
   *  the box's (still on the computer, sent again by id), what was pasted with the next send, and its quote to the
   *  caller (`restoreReply`). */
  private refill(res: RecallAnswer, { thread, draftKey, via, restoreReply }: {
    thread?: ThreadRef; draftKey: string; via: 'button' | 'key'; restoreReply?: (quote: ReplyQuote) => void
  }) {
    const text = refilled(res.text ?? '', this.composerDrafts.get(draftKey))
    this.composerDrafts.set(draftKey, text)
    const back: OutgoingFile[] = (res.attachments ?? []).map((a) => ({
      id: a.id, name: a.name, size: a.size, uploaded: true, data: attachmentCache.get(a.id) ?? new Uint8Array(),
    }))
    if (back.length) this.draftFiles.set(draftKey, [...back, ...this.draftFiles.get(draftKey)])
    if (res.pasted?.length) this.recalledPasted.set(draftKey, [...(this.recalledPasted.get(draftKey) ?? []), ...res.pasted])
    if (res.replyTo && !thread) restoreReply?.(res.replyTo)
    this.lastRecall = { draftKey, at: Date.now(), text, via }
  }

  /** ↑ in a box: `last`, the last message queued there, comes back to edit; false when none waits, the host can't or
   *  it is already on its way. */
  recallLast(last: Entry | undefined, opts: { thread?: ThreadRef; draftKey: string; restoreReply?: (quote: ReplyQuote) => void }): boolean {
    if (!last || !canRecall(this.hostVersion?.version) || this.answering.has(last.id) || last.data.steering) return false
    this.recallQueued(last, { ...opts, via: 'key' })
    return true
  }

  /** ↑ in the empty box of `bot`'s own chat right after a Stop (`recallStopped`): the message the Stop interrupted,
   *  with those it dropped from the queue, comes back to the box by a rewind that leaves the folder; false when the
   *  chat wasn't just stopped (anything came after the Stop), the box holds words (a ↑ again after one that filled it
   *  never takes an older stopped turn back) or the host can't. */
  recallStopped(bot: Bot | null | undefined, { draftKey, restoreReply }: { draftKey: string; restoreReply?: (quote: ReplyQuote) => void }): boolean {
    if (!bot || isGroup(bot) || isWorking(bot) || !canRecallStopped(this.hostVersion?.version)) return false
    if (this.composerDrafts.get(draftKey).trim()) return false
    const stopped = stopNotice(this.allEntries(bot.id))
    if (!stopped) return false
    const draftMerged = this.draftFiles.get(draftKey).length > 0
    this.answer(stopped, 'recall', async (c) => {
      const res = await c.call<RecallAnswer>('recallStopped', { botId: bot.id, draftMerged })
      if (res.refused) {
        this.lastError = trNow('Nothing stopped to bring back.')
        return
      }
      this.refill(res, { draftKey, via: 'key', restoreReply })
    })
    return true
  }

  /** What was pasted into recalled messages now in draft `key`, taken for its next send. */
  takeRecalledPasted(key: string): string[] {
    const pasted = this.recalledPasted.get(key) ?? []
    this.recalledPasted.delete(key)
    return pasted
  }

  /** Takes back a queued message (`unqueue`): gone at once, back if the computer refuses. */
  unqueue(entry: Entry, thread?: ThreadRef) {
    if (this.isOffline || this.answering.has(entry.id) || entry.data.steering) return
    const show = (e: Entry) => {
      if (thread) this.mergeThread(entry.botId, [e])
      else this.upsert(e)
      this.changed()
    }
    show({ ...entry, data: { ...entry.data, status: 'cancelled', removed: true } })
    this.perform((c) => c.call('unqueue', { botId: thread?.botId ?? entry.botId, taskId: thread?.taskId, entryId: entry.id }), true, () => show(entry))
  }

  /**
   * Writes to the thread of the bot's task (`send` with `taskId`): the message shows in the thread's transcript at
   * once, and the computer's own entry replaces it (queued while the thread's turn runs; the first one to an ended
   * task reopens it). A refusal leaves it as failed and says why. `nonce` again sends the same message once more.
   */
  sendToThread(thread: ThreadRef, threadId: string, text: string, { files = [], nonce = crypto.randomUUID() }: { files?: OutgoingFile[]; nonce?: string } = {}) {
    const trimmed = text.trim()
    if ((!trimmed && !files.length) || this.retired) return
    const show = (e: Entry) => {
      this.mergeThread(threadId, [e])
      this.changed()
    }
    const data: Entry['data'] = { text: trimmed, status: 'sending', clientNonce: nonce }
    if (files.length) {
      data.attachments = files.map((f) => ({ id: f.id, name: f.name, size: fileSize(f) }))
      this.outgoingFiles.set(nonce, files)
    }
    const local: Entry = {
      id: localEntryId(nonce), seq: Number.MAX_SAFE_INTEGER, botId: threadId, rev: 0, kind: 'user',
      turn: 0, data, createdAt: Date.now(), updatedAt: 0,
    }
    show(local)
    // Safe to repeat: the computer answers a nonce it already has with the same entry.
    void this.withLink(async (c) => {
      const pending = this.outgoingFiles.get(nonce)
      const attachments = pending ? await uploadFiles(c, thread.botId, pending, thread.taskId) : undefined
      return c.call<{ entry: Entry }>('send', { ...thread, text: trimmed, clientNonce: nonce, ...(attachments ? { attachments } : {}) })
    }, true).then(
      (res) => {
        noteActiveDay()
        this.outgoingFiles.delete(nonce)
        show({ ...res.entry, data: res.entry.data ?? {} })
      },
      (error: unknown) => {
        this.lastError = errorText(error)
        // Unless the computer's copy came in on the events stream after all.
        if (this.threadEntriesOf(threadId).some((e) => e.id === local.id)) show({ ...local, data: { ...local.data, status: 'failed' } })
        else this.changed()
      },
    )
  }

  /** Resend on a message that never reached the thread: the same nonce, with its files while this app still holds them. */
  resendToThread(thread: ThreadRef, entry: Entry) {
    const files = filesToResend(entry, this.outgoingFiles)
    if (!files) return this.setError(trNow("This message's files aren't on this device anymore. Delete it and attach them again."))
    this.sendToThread(thread, entry.botId, entry.data.text ?? '', { files, nonce: entry.data.clientNonce })
  }

  /** Takes a message that never reached the thread out of its transcript. */
  discardFromThread(entry: Entry) {
    if (entry.data.clientNonce) this.outgoingFiles.delete(entry.data.clientNonce)
    this.mergeThread(entry.botId, [{ ...entry, data: { ...entry.data, removed: true } }])
    this.changed()
  }

  /** Saves the user's version of a handoff that hasn't been sent; whether it did. */
  async editHandoff(entry: Entry, text: string) {
    try {
      await this.withLink((c) => c.call('editHandoff', { entryId: entry.id, text }), true)
      return true
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error)
      this.changed()
      return false
    }
  }

  /** Carries on with the bot's current conversation instead of the handoff. */
  keepConversation(entry: Entry) {
    this.answer(entry, 'handoff', (c) => c.call('keepConversation', { entryId: entry.id }))
  }

  /** Runs a failed routine run's work again, from its notice; the notice's update drops the button. */
  retryRoutineRun(entry: Entry) {
    const runId = entry.data.runId
    if (runId) this.answer(entry, 'retry', (c) => c.call('retryRoutineRun', { botId: entry.botId, runId }))
  }

  /** Continue on a chain paused near its usage limit: the bot gets "Continue" from the user; the notice's update drops the button. */
  continueChain(entry: Entry) {
    this.answer(entry, 'continue', (c) => c.call('continueChain', { entryId: entry.id }))
  }

  /** The roster's "Mark as read": cards still waiting on the user stay counted until they're answered. */
  markAllRead(botId: string) {
    const bot = this.bots.get(botId)
    if (!bot || unseen(bot) <= 0) return
    this.bots.set(botId, { ...bot, unread: bot.waiting, dot: bot.waiting > 0 ? 'needsYou' : null })
    this.changed()
    this.perform((c) => c.call('markRead', { botId }), true)
  }

  private patchBot(bot: Bot, change: Partial<BotDraft>) {
    const current = this.bots.get(bot.id)
    if (current) this.bots.set(bot.id, { ...current, ...change } as Bot)
    this.changed()
    this.perform((c) => c.call('updateBot', { ...updatePayload(bot), ...change }), true)
  }

  setPinned(bot: Bot, pinned: boolean) {
    this.patchBot(bot, { pinned })
  }

  /** Whether the bot may see and use the computer's screen. */
  setComputer(bot: Bot, computer: boolean) {
    this.patchBot(bot, { computer })
  }

  /** Whether the bot uses the memory all bots share. */
  setSharedMemory(bot: Bot, sharedMemory: boolean) {
    this.patchBot(bot, { sharedMemory })
  }

  /** Whether the bot's harness keeps its own memory on beside Codync's. */
  setHarnessMemory(bot: Bot, harnessMemory: boolean) {
    this.patchBot(bot, { harnessMemory })
  }

  /** A memory setting of the bot's: Codync's own memory, remembering the person, or how dreaming runs. */
  setMemorySetting(bot: Bot, patch: Pick<Partial<BotDraft>, 'codyncMemory' | 'rememberPerson' | 'dreamAgent' | 'dreamModelRule' | 'dreamModels' | 'dreamIdleMinutes' | 'dreamBatch'>) {
    this.patchBot(bot, patch)
  }

  /** Makes `bot` the lead, in place of the one before; a refusal gives the star back. */
  setLead(bot: Bot) {
    const before = [...this.bots.values()].find((b) => b.lead)?.id
    const show = (lead: string | undefined) => {
      for (const [id, b] of this.bots) this.bots.set(id, { ...b, lead: id === lead })
      this.changed()
    }
    show(bot.id)
    this.perform((c) => c.call('setLead', { botId: bot.id }), true, () => show(before))
  }

  /** Whether the chat uses the default project's agent settings: from its switch in settings, shown at once (a
   * refusal turns it back), or from the chat's `offer` notice, whose buttons wait on the host. */
  setProjectSettings(bot: Bot, on: boolean, offer?: Entry) {
    const op = async (c: HostClient) => {
      const res = await c.call<{ bot: Bot }>('setProjectSettings', { botId: bot.id, on, ...(offer ? { via: 'offer' } : {}) })
      this.putHostBot(normalizeBot(res.bot))
      this.changed()
    }
    if (offer) {
      this.answer(offer, on ? 'on' : 'off', op)
      return
    }
    const show = (settings: Bot['projectSettings']) => {
      const current = this.bots.get(bot.id)
      if (current) this.bots.set(bot.id, { ...current, projectSettings: settings })
      this.changed()
    }
    const before = bot.projectSettings
    if (before) show({ ...before, state: on ? 'on' : 'off' })
    this.perform(op, true, () => show(before))
  }

  setHidden(bot: Bot, hidden: boolean) {
    this.patchBot(bot, { hidden })
  }

  setFastMode(bot: Bot, fastMode: boolean) {
    this.patchBot(bot, { fastMode })
  }

  /** The roster as the user dragged it, top first: shown at once, then saved on the host. */
  reorder(ids: string[]) {
    // An order the host already has: nothing to tell it.
    const roster = this.roster
    if (ids.length === roster.length && ids.every((id, index) => id === roster[index].id)) return
    ids.forEach((id, position) => {
      const bot = this.bots.get(id)
      if (bot) this.bots.set(id, { ...bot, position })
    })
    this.changed()
    this.perform((c) => c.call('reorderBots', { ids }), true)
  }

  delete(bot: Bot) {
    this.forgetConversations(bot.id)
    this.bots.delete(bot.id)
    this.entries.delete(bot.id)
    this.onRosterChanged?.()
    this.changed()
    this.perform((c) => c.call('deleteBot', { botId: bot.id }), true)
  }

  /** Creates a group chat (or opens the one these bots already share) and selects it. */
  async createGroup(
    name: string,
    description: string,
    members: string[],
    projects?: string[],
    remoteWorkspaceAccess?: import('@shared/models').RemoteWorkspaceAccess,
  ) {
    const draft: GroupDraft = {
      kind: 'group',
      name,
      description,
      members,
      ...(projects !== undefined ? { projects } : {}),
      ...(remoteWorkspaceAccess !== undefined ? { remoteWorkspaceAccess } : {}),
    }
    const res = await (await this.ready()).call<{ bot: Bot }>('createBot', draft)
    const bot = this.putHostBot(normalizeBot(res.bot))
    this.selection = bot.id
    this.onRosterChanged?.()
    this.changed()
    return bot
  }

  async updateGroup(draft: GroupDraft) {
    const res = await (await this.ready()).call<{ bot: Bot }>('updateBot', draft)
    this.putHostBot(normalizeBot(res.bot))
    this.changed()
  }

  /** Takes one bot out of a group; an automatic "Alice, Bob" name follows the new roster. */
  removeMember(group: Bot, memberId: string) {
    const members = group.members.filter((m) => m !== memberId)
    const autoName = (ids: string[]) => ids.map((id) => this.bots.get(id)?.name).join(', ')
    const name = group.name === autoName(group.members) ? autoName(members) : group.name
    this.bots.set(group.id, { ...group, name, members })
    this.changed()
    const draft: GroupDraft = { id: group.id, kind: 'group', name, description: group.description, members, projects: group.projects, pinned: group.pinned }
    this.perform((c) => c.call('updateBot', draft), true)
  }

  /** What a voice call carried, from the computer: the loaded chat may not reach back to it. */
  async callEntries(botId: string, call: string): Promise<Entry[]> {
    return (await (await this.ready()).call<{ entries: Entry[] }>('callEntries', { botId, callId: call })).entries
  }

  /** A thread's transcript, from the computer; it also goes into the watched thread's (`threadEntriesOf`). */
  async loadThread(botId: string, threadId: string): Promise<Entry[]> {
    const res = await (await this.ready()).call<{ entries: Entry[] }>('threadEntries', { botId, threadId })
    const entries = res.entries.map((e) => ({ ...e, data: e.data ?? {} }))
    this.mergeThread(threadId, entries)
    this.changed()
    return entries
  }

  /** Plan thread `taskId`'s plan: the latest, or `version`, with every version listed. */
  async readPlan(botId: string, taskId: string, version?: number): Promise<PlanText> {
    const raw = await (await this.ready()).call('readPlan', { botId, taskId, ...(version === undefined ? {} : { version }) })
    return normalizePlanText(raw)
  }

  /** Stops one working task of the bot's box, or all of them without `taskId`. */
  stopWork(botId: string, taskId?: string, via?: 'doubleEsc') {
    this.perform((c) => c.call('stopWork', { botId, ...(taskId ? { taskId } : {}), ...(via ? { via } : {}) }))
  }

  /** Switches one task's model and its settings, and with `login` its agent and login (the bot's own setup stays): a
   *  running thread restarts its agent on it after the current turn, keeping the conversation (another agent hears a
   *  recap of it; another login of the same one reopens its session where it can). */
  setThreadModel(botId: string, taskId: string, model: ThreadModel, login?: Login): Promise<boolean> {
    const agent = login ? { backend: login.backend, loginProfile: login.loginProfile ?? null } : {}
    return this.queueThreadSave(botId, taskId, (c) => c.call('setThreadModel', { botId, taskId, model, ...agent }))
  }

  /** One thread's saves reach the host in the order picked: a model picked right after an agent goes after it. */
  private queueThreadSave(botId: string, taskId: string, op: (c: HostClient) => Promise<unknown>): Promise<boolean> {
    const key = `${botId}/${taskId}`
    const saved = (this.threadSaves.get(key) ?? Promise.resolve(true)).then(() => this.perform(op))
    this.threadSaves.set(key, saved)
    return saved
  }

  /** The thread follows its bot again: the agent, login and model picked for it go (`setThreadModel` with `follow`). */
  followBot(botId: string, taskId: string): Promise<boolean> {
    return this.queueThreadSave(botId, taskId, (c) => c.call('setThreadModel', { botId, taskId, follow: true }))
  }

  /** Changes one thread's permissions (`mode`), Fast mode or compaction, only the one named: the thread's own, or with
   *  Thread settings on the bot's threads' (the chat stays); `follow` drops what the thread keeps of its own. */
  setThreadOptions(botId: string, taskId: string, options: ThreadOptions): Promise<boolean> {
    return this.queueThreadSave(botId, taskId, (c) => c.call('setThreadOptions', { botId, taskId, ...options }))
  }

  /** The save of each thread's model sent last (`botId/taskId`), which the next one waits for. */
  private threadSaves = new Map<string, Promise<boolean>>()

  /** Moves a waiting task to the front of the box. */
  workFirst(botId: string, taskId: string) {
    this.perform((c) => c.call('workFirst', { botId, taskId }))
  }

  /** A task the usage guard holds (`waitsForUsage`) starts now beside what runs, or waits first for a seat; nothing
   * gives way to it. */
  workStartAnyway(botId: string, taskId: string) {
    this.perform((c) => c.call('workStartAnyway', { botId, taskId }))
  }

  /** Starts a waiting task now: the working task `insteadOf` gives way and starts again later (none: the host picks
   * the one that started last). */
  workCutIn(botId: string, taskId: string, insteadOf?: string) {
    this.perform((c) => c.call('workCutIn', insteadOf ? { botId, taskId, insteadOf } : { botId, taskId }))
  }

  /** Takes a waiting task, or one that ended, out of the box. */
  dropWork(botId: string, taskId: string) {
    // An older thread leaves the list at once; it comes back if the computer refuses.
    this.perform((c) => c.call('dropWork', { botId, taskId }), false, this.olderThreads.drop(botId, taskId))
  }

  /** Names a task anew; sync brings a recent row with it, and an older thread's is named here once the computer saved it. */
  renameWork(botId: string, taskId: string, title: string) {
    void this.perform((c) => c.call('renameWork', { botId, taskId, title })).then((saved) => {
      if (saved) this.olderThreads.retitle(botId, taskId, title)
    })
  }

  /** Puts a stopped or failed task back in the box, last. */
  retryWork(botId: string, taskId: string) {
    this.perform((c) => c.call('retryWork', { botId, taskId }))
  }

  /** What `backend` already has in the user's home, not the Codync skills and connectors a bot passes on. */
  async agentGear(backend: string): Promise<{ skills: AgentGearItem[]; connectors: AgentGearItem[]; rules: AgentGearItem[]; plugins: AgentGearItem[] }> {
    const client = this.client
    if (!client) throw new Error("Couldn't load what this agent brings.")
    const value = await client.call<{ skills?: AgentGearItem[]; connectors?: AgentGearItem[]; rules?: AgentGearItem[]; plugins?: AgentGearItem[] }>('agentGear', { backend })
    return { skills: value.skills ?? [], connectors: value.connectors ?? [], rules: value.rules ?? [], plugins: value.plugins ?? [] }
  }

  private mcpCache = new Map<string, AgentMcp>()

  /** The last `agentMcp` answer for a login ('' = the default one), so reopening the card shows it at once. */
  cachedMcp(backend: string, loginProfile: string): AgentMcp | undefined {
    return this.mcpCache.get(`${backend}\n${loginProfile}`)
  }

  /** The MCP servers `backend` has on one login (the host reads them with the agent itself: slow the first time, then cached there). */
  async agentMcp(backend: string, loginProfile: string, refresh = false): Promise<AgentMcp> {
    const client = this.client
    if (!client) throw new Error("Couldn't load this login's connectors.")
    const value = await client.call<AgentMcp>('agentMcp', { backend, loginProfile: loginProfile || null, refresh }, 150_000)
    this.mcpCache.set(`${backend}\n${loginProfile}`, value)
    return value
  }

  async save(draft: BotDraft) {
    const client = await this.ready()
    const res = draft.id
      ? await client.call<{ bot: Bot }>('updateBot', { ...draft, model: draft.model ?? null })
      : await client.call<{ bot: Bot }>('createBot', draft)
    const bot = this.putHostBot(normalizeBot(res.bot))
    this.onRosterChanged?.()
    this.changed()
    return bot
  }

  /** Cached remote bots returned by `listRemoteBots` for `targetHost`. */
  getRemoteBots(targetHost: string): RemoteBotSummary[] {
    return this.remoteBotsByHost.get(remoteHostKey(targetHost)) ?? []
  }

  /** Finds a cached remote bot on `targetHost` by UUID, network handle, or `handle@host` address. */
  getRemoteBot(targetHost: string, botIdOrHandle: string): RemoteBotSummary | null {
    const target = resolveRemoteBotTargetId(targetHost, botIdOrHandle)
    const list = this.getRemoteBots(targetHost)
    return list.find((b) => b.id === target || b.id === botIdOrHandle || b.handle === target || b.handle === botIdOrHandle) ?? null
  }

  /** Creates a bot on a paired online Codync Network peer through this host (`targetHost`). */
  async createRemoteBot(targetHost: string, draft: BotDraft) {
    const client = await this.ready()
    const res = await client.call<{ bot: Record<string, unknown>; targetHost: string }>('createBot', { ...draft, targetHost }, 300_000)
    const host = res.targetHost || targetHost
    const summary = normalizeRemoteBotSummary(host, res.bot)
    const key = remoteHostKey(host)
    const prev = this.remoteBotsByHost.get(key) ?? []
    this.remoteBotsByHost.set(key, [...prev.filter((b) => b.id !== summary.id), summary])
    this.changed()
    return { bot: res.bot as unknown as Bot, targetHost: host }
  }

  /** Lists all bots on a paired online Codync Network peer through this host (`targetHost`). */
  async listRemoteBots(targetHost: string): Promise<RemoteBotSummary[]> {
    const cleanHost = targetHost.trim()
    if (!cleanHost) throw new Error('targetHost is required')
    const client = await this.ready()
    const res = await client.call<{ bots?: Record<string, unknown>[]; targetHost?: string }>('listRemoteBots', { targetHost: cleanHost }, 30_000)
    const resolvedHost = res.targetHost?.trim() || cleanHost
    const list = (res.bots ?? []).map((item) => normalizeRemoteBotSummary(resolvedHost, item))
    this.remoteBotsByHost.set(remoteHostKey(cleanHost), list)
    if (remoteHostKey(resolvedHost) !== remoteHostKey(cleanHost)) {
      this.remoteBotsByHost.set(remoteHostKey(resolvedHost), list)
    }
    this.changed()
    return list
  }

  /** Updates a bot on a paired online Codync Network peer (`targetHost + botId`) without touching local `this.bots`. */
  async updateRemoteBot(targetHost: string, botId: string, draft: BotDraft): Promise<RemoteBotSummary> {
    const cleanHost = targetHost.trim()
    if (!cleanHost) throw new Error('targetHost is required')
    const cached = this.getRemoteBot(cleanHost, botId)
    const resolvedId = cached?.id ?? resolveRemoteBotTargetId(cleanHost, botId)
    const client = await this.ready()
    const res = await client.call<{ bot: Record<string, unknown>; handle?: string | null; targetHost?: string }>(
      'updateRemoteBot',
      {
        targetHost: cleanHost,
        botId: resolvedId,
        name: draft.name.trim(),
        description: draft.description,
        model: draft.model ?? null,
        modelOptions: draft.modelOptions ?? {},
        fallbacks: draft.fallbacks ?? [],
        avatarColor: draft.avatarColor,
        avatarShape: draft.avatarShape,
      },
      300_000,
    )
    const resolvedHost = res.targetHost?.trim() || cleanHost
    const summary = normalizeRemoteBotSummary(resolvedHost, res.bot, res.handle ?? cached?.handle)
    for (const key of new Set([remoteHostKey(cleanHost), remoteHostKey(resolvedHost)])) {
      const prev = this.remoteBotsByHost.get(key) ?? []
      const without = prev.filter((b) => b.id !== summary.id && b.id !== resolvedId)
      this.remoteBotsByHost.set(key, [...without, summary])
    }
    if (this.network) {
      this.network = patchNetworkAgentName(this.network, cleanHost, resolvedId, summary.handle ?? cached?.handle ?? resolvedId, summary.name)
    }
    this.changed()
    return summary
  }

  /** Deletes a bot on a paired online Codync Network peer (`targetHost + botId`); only updates caches after remote confirmation. */
  async deleteRemoteBot(targetHost: string, botId: string, reason?: string): Promise<{ deleted: boolean; botId: string; name: string; targetHost: string }> {
    const cleanHost = targetHost.trim()
    if (!cleanHost) throw new Error('targetHost is required')
    const cached = this.getRemoteBot(cleanHost, botId)
    const resolvedId = cached?.id ?? resolveRemoteBotTargetId(cleanHost, botId)
    const client = await this.ready()
    const payload: Record<string, unknown> = { targetHost: cleanHost, botId: resolvedId }
    if (reason?.trim()) payload.reason = reason.trim()
    const res = await client.call<{ deleted?: boolean; botId?: string; handle?: string | null; name?: string; targetHost?: string }>(
      'deleteRemoteBot',
      payload,
      300_000,
    )
    if (res.deleted === false) {
      throw new Error("Couldn't delete bot")
    }
    const confirmedId = res.botId?.trim() || resolvedId
    const confirmedHandle = res.handle ?? cached?.handle ?? resolveRemoteBotTargetId(cleanHost, botId)
    const resolvedHost = res.targetHost?.trim() || cleanHost
    for (const key of new Set([remoteHostKey(cleanHost), remoteHostKey(resolvedHost)])) {
      const prev = this.remoteBotsByHost.get(key)
      if (prev) {
        this.remoteBotsByHost.set(
          key,
          prev.filter((b) => b.id !== confirmedId && b.id !== resolvedId && b.handle !== confirmedHandle),
        )
      }
    }
    if (this.network) {
      this.network = removeNetworkAgent(this.network, cleanHost, confirmedId, confirmedHandle)
    }
    this.changed()
    return {
      deleted: true,
      botId: confirmedId,
      name: res.name?.trim() || cached?.name || confirmedHandle || confirmedId,
      targetHost: resolvedHost,
    }
  }

  /** Shows the agent list a call answered with. */
  private showBackends(backends: Hello['backends']) {
    if (!this.hello) return
    this.hello = { ...this.hello, backends }
    this.changed()
  }

  protected override setupFinished() {
    void this.refreshBackends()
  }

  async refreshBackends() {
    if (!this.client || !this.hello) return
    try {
      this.showBackends((await this.client.call<{ backends: Hello['backends'] }>('refreshBackends', {}, 60_000)).backends)
    } catch (error) {
      console.warn('refreshBackends failed', error)
    }
  }

  /** A new login profile for agent `backend`. An `account` one is signed out (a `login` setup with it signs it in); an `apiKey` one has no key yet. */
  async addLoginProfile(backend: string, kind: LoginProfile['kind']) {
    const added = await (await this.ready()).call<{ loginProfile: LoginProfile; backends: Hello['backends'] }>('addLoginProfile', { backend, kind })
    this.showBackends(added.backends)
    return added.loginProfile.id
  }

  /** Asks the login profile's agent whether it's signed in, and as whom. */
  async checkLoginProfile(backend: string, loginProfile: string) {
    this.showBackends((await (await this.ready()).call<{ backends: Hello['backends'] }>('agentAuth', { backend, loginProfile }, 60_000)).backends)
  }

  /** Has the login profile's agent sign it in itself, in a browser on the computer; answers once that's done. */
  async signInLoginProfile(backend: string, loginProfile: string) {
    this.showBackends((await (await this.ready()).call<{ backends: Hello['backends'] }>('agentAuthenticate', { backend, loginProfile }, 660_000)).backends)
  }

  /** Names a login profile, or with `null` the default one; an empty name clears it. */
  async renameLoginProfile(backend: string, loginProfile: string | null, name: string) {
    this.showBackends((await (await this.ready()).call<{ backends: Hello['backends'] }>('renameLoginProfile', { backend, loginProfile: loginProfile ?? undefined, name })).backends)
  }

  async removeLoginProfile(loginProfile: string) {
    this.showBackends((await (await this.ready()).call<{ backends: Hello['backends'] }>('removeLoginProfile', { loginProfile }, 60_000)).backends)
  }

  /** An API key profile's variables: `vars` as typed (an empty value removes one), and `imported` names whose values the host reads from the login shell now. */
  async setLoginProfileKeys(loginProfile: string, vars: Record<string, string>, imported: string[] = []) {
    this.showBackends((await (await this.ready()).call<{ backends: Hello['backends'] }>('setLoginProfileKeys', { loginProfile, vars, import: imported }, 60_000)).backends)
  }

  /** The names (never the values) of the login shell's variables, which a login profile can import. */
  async loginShellVariables() {
    return (await (await this.ready()).call<{ names: string[] }>('loginShellVariables', {}, 60_000)).names
  }

  async selectWorkspace(path: string) {
    return (await this.ready()).call<{ path: string }>('selectWorkspace', { path })
  }

  async listDirs(path: string | null) {
    return (await this.ready()).call<DirListing>('listDirs', { path })
  }

  /** Whether this computer lists one agent's limits. */
  async setUsageShown(id: string, shown: boolean) {
    this.usage = await (await this.ready()).call<Usage>('setUsageShown', { id, shown })
    this.changed()
  }

  /** The order this computer lists its agents in. */
  setUsageOrder = latestOnly(async (ids: string[]) => {
    this.usage = await (await this.ready()).call<Usage>('setUsageOrder', { ids })
    this.changed()
  })

  async refreshUsage() {
    if (this.retired || !this.client) return
    try {
      this.usage = await this.client.call<Usage>('usage', { refresh: true })
      this.changed()
    } catch (error) {
      console.warn('usage refresh failed', error)
    }
  }

  /** The page of entries before the loaded ones; whether it brought any (false when there was none to ask for or it
   * failed). */
  async loadOlder(botId: string): Promise<boolean> {
    // Held while everything is fetched again, like `canLoadOlder`.
    if (!this.client || this.refetched || this.historyComplete.has(botId)) return false
    const first = this.allEntries(botId).find((e) => e.seq > 0 && e.seq !== Number.MAX_SAFE_INTEGER)?.seq ?? Number.MAX_SAFE_INTEGER
    try {
      const older = await this.client.history(botId, first, 100)
      if (older.length < 100) this.historyComplete.add(botId)
      for (const e of older) this.upsert(e)
      this.changed()
      return older.length > 0
    } catch (error) {
      console.warn('history failed', error)
      return false
    }
  }

  /** Asks the host to look a shown thread's pull request up again: it comes in the bot's `work[].pr` and in the
   * answer, which an older thread (past `work`) shows. Undefined when there is no answer: offline, or a host from
   * before pull requests, which doesn't know the call. */
  async refreshThreadPr(botId: string, threadId: string): Promise<PullRequest | null | undefined> {
    if (this.retired || this.isOffline) return undefined
    const answer = await this.withLink((c) => c.call<{ pr?: unknown }>('refreshThreadPr', { botId, threadId })).catch(() => undefined)
    return answer && normalizePullRequest(answer.pr)
  }

  /** The card waiting in the bot's chat for task `taskId` (the one its host names, `work[].card`), older pages loaded
   * until it is there (`CARD_PAGES` at most). */
  async cardOf(botId: string, taskId: string): Promise<Entry | undefined> {
    const id = this.bots.get(botId)?.work.find((t) => t.id === taskId)?.card?.id
    if (!id) return undefined
    const find = () => this.allEntries(botId).find((e) => e.id === id)
    let found = find()
    for (let page = 0; !found && page < CARD_PAGES && this.canLoadOlder(botId); page++) {
      await this.loadOlder(botId)
      found = find()
    }
    return found
  }

  async enablePlugin(id: string) {
    const api = window.codync.plugins
    const target = this.client?.transport.pluginTarget?.()
    if (target) api.registerTarget(this.computer.id, target)
    await api.action(this.computer.id, id, 'enable')
    await this.syncPlugins(true)
  }

  async disablePlugin(id: string) {
    const api = window.codync.plugins
    const target = this.client?.transport.pluginTarget?.()
    if (target) api.registerTarget(this.computer.id, target)
    await api.action(this.computer.id, id, 'disable')
    await this.syncPlugins(true)
  }

  async reloadPlugin(id: string) {
    const api = window.codync.plugins
    const target = this.client?.transport.pluginTarget?.()
    if (target) api.registerTarget(this.computer.id, target)
    await api.action(this.computer.id, id, 'reload')
    await this.syncPlugins(true)
  }

  async uninstallPlugin(id: string) {
    const api = window.codync.plugins
    const target = this.client?.transport.pluginTarget?.()
    if (target) api.registerTarget(this.computer.id, target)
    const result = await api.action(this.computer.id, id, 'uninstall')
    await this.syncPlugins(true)
    return result
  }

  /** Reads a plugin's `_settings` object directly via Host `pluginGetSettings`. */
  async getPluginSettings(pluginId: string): Promise<Record<string, unknown>> {
    if (!this.client) throw new Error('Host is offline')
    const res = await this.client.pluginGetSettings(pluginId)
    const value = res?.value
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {}
  }

  /** Writes a plugin's `_settings` object via Host `pluginSetSettings` and notifies active iframes. */
  async setPluginSettings(pluginId: string, value: Record<string, unknown>): Promise<Record<string, unknown>> {
    if (!this.client) throw new Error('Host is offline')
    const res = await this.client.pluginSetSettings(pluginId, value)
    const saved = res?.value && typeof res.value === 'object' && !Array.isArray(res.value) ? res.value : value
    emitPluginSettingsChanged(this.computer.id, pluginId, saved)
    return saved
  }

  /** Fetches attachment bytes from a short-lived `codync-plugin://` handle URL on behalf of views. */
  async readPluginAttachmentHandle(handleUrl: string): Promise<Uint8Array | null> {
    const res = await fetch(handleUrl)
    if (!res.ok) return null
    return new Uint8Array(await res.arrayBuffer())
  }

  setSelection(id: string | null) {
    this.selection = id
    this.changed()
  }

  /** Refreshes the read-only global auto-concurrency snapshot; hides gracefully on older hosts. */
  async refreshConcurrencyStatus(force = false): Promise<ConcurrencyStatus | null> {
    if (this.retired || (!force && this.concurrencyUnsupported)) return null
    const client = this.live
    if (!client) return this.concurrencyStatus
    try {
      const status = await client.concurrencyStatus()
      if (this.retired) return null
      this.concurrencyUnsupported = false
      this.concurrencyStatus = status
      this.changed()
      return status
    } catch (error) {
      if (this.retired) return null
      if (isUnknownMethodError(error)) {
        this.concurrencyUnsupported = true
        this.concurrencyStatus = null
        this.changed()
        return null
      }
      return null
    }
  }

  /** Refreshes distilled skill proposals and workflow drafts; degrades silently on older hosts. */
  async refreshDistill(force = false): Promise<void> {
    await this.loadDistillLists(force)
  }

  async getDistillRecord(id: string, kind?: 'skill' | 'workflow') {
    return (await this.ready()).distillGet(id, kind)
  }

  async distillTrajectory(body: Record<string, unknown>) {
    const res = await (await this.ready()).distillTrajectory(body)
    await this.loadDistillLists(true)
    return res
  }

  private replaceSkillProposal(proposal: SkillProposal) {
    const exists = this.distillSkillProposals.some((item) => item.id === proposal.id)
    this.distillSkillProposals = exists
      ? this.distillSkillProposals.map((item) => (item.id === proposal.id ? proposal : item))
      : [...this.distillSkillProposals, proposal]
  }

  private replaceWorkflowDraft(draft: WorkflowDraft) {
    const exists = this.distillWorkflowDrafts.some((item) => item.id === draft.id)
    this.distillWorkflowDrafts = exists
      ? this.distillWorkflowDrafts.map((item) => (item.id === draft.id ? draft : item))
      : [...this.distillWorkflowDrafts, draft]
  }

  async approveSkillProposal(body: {
    id: string
    name?: string
    description?: string
    instructions?: string
    enableForBots?: string[]
  }) {
    const res = await (await this.ready()).distillApproveSkillProposal(body)
    this.replaceSkillProposal(res.proposal)
    this.changed()
    void this.loadDistillLists(true)
    return res
  }

  async dismissSkillProposal(id: string, reason?: string) {
    const res = await (await this.ready()).distillDismissSkillProposal({ id, reason })
    if (res.deleted) {
      this.distillSkillProposals = this.distillSkillProposals.filter((item) => item.id !== id)
    } else if (res.proposal) {
      this.replaceSkillProposal(res.proposal)
    }
    this.changed()
    return res
  }

  /** Approves a distilled workflow draft, saving it disabled by default unless `enable: true` is passed. */
  async approveWorkflowDraft(body: { id: string; title?: string; enable?: boolean }) {
    const res = await (await this.ready()).distillApproveWorkflowDraft({ ...body, enable: body.enable ?? false })
    this.replaceWorkflowDraft(res.draft)
    this.upsertWorkflow(res.workflow)
    this.changed()
    void this.loadDistillLists(true)
    return res
  }

  async dismissWorkflowDraft(id: string, reason?: string) {
    const res = await (await this.ready()).distillDismissWorkflowDraft({ id, reason })
    if (res.deleted) {
      this.distillWorkflowDrafts = this.distillWorkflowDrafts.filter((item) => item.id !== id)
    } else if (res.draft) {
      this.replaceWorkflowDraft(res.draft)
    }
    this.changed()
    return res
  }

  async loginProfileSyncStatus(profileId?: string): Promise<LoginProfileSyncStatus> {
    return (await this.ready()).loginProfileSyncStatus(profileId)
  }

  async syncLoginProfilesEnv(body: {
    computerId?: string
    profileIds?: string[]
    autoSyncEnv?: boolean
  }): Promise<SyncLoginProfilesEnvResult> {
    const res = await (await this.ready()).syncLoginProfilesEnv(body)
    if (res.backends) this.showBackends(res.backends)
    return res
  }

  async pushOAuthLoginProfile(body: {
    profileId: string
    computerId: string
    targetSlotId?: string
    overwrite?: boolean
  }): Promise<PushOAuthLoginProfileResult> {
    const res = await (await this.ready()).pushOAuthLoginProfile(body)
    if (res.backends) this.showBackends(res.backends)
    return res
  }

  async setOAuthLoginProfileOwnership(body: {
    profileId: string
    action: 'reclaim' | 'release'
    computerId?: string
    force?: boolean
    clearRemote?: boolean
  }): Promise<SetOAuthLoginProfileOwnershipResult> {
    const res = await (await this.ready()).setOAuthLoginProfileOwnership(body)
    if (res.backends) this.showBackends(res.backends)
    return res
  }
}

// ponytail: in-memory attachment cache; a disk cache (main process) if relaunches refetching hurts.
const attachmentCache = new Map<string, Uint8Array>()
/** Uploads `files` for one message (to the thread of `taskId` when given), each cached as sent; their upload ids. */
async function uploadFiles(client: HostClient, botId: string, files: OutgoingFile[], taskId?: string): Promise<string[]> {
  const ids: string[] = []
  for (const file of files) {
    // A recalled message's file is on the computer already.
    if (file.uploaded) {
      ids.push(file.id)
      continue
    }
    const id = crypto.randomUUID()
    await client.upload(botId, id, file.name, file.data, taskId)
    cacheAttachment(id, file.data)
    ids.push(id)
  }
  return ids
}

function cacheAttachment(id: string, data: Uint8Array) {
  attachmentCache.set(id, data)
}

export { isWorking, needsYou }

/** One skill or connector an agent keeps for itself (`agentGear`). */
export interface AgentGearItem {
  name: string
  description?: string
  detail?: string
}

export interface RemoteBotSummary {
  id: string
  handle?: string | null
  targetHost: string
  name: string
  description: string
  backend: string
  model: string | null
  modelOptions: Record<string, string>
  fallbacks: Bot['fallbacks']
  avatarColor: string
  avatarShape: string
  hidden: boolean
  lead: boolean
}

function remoteHostKey(targetHost: string): string {
  return targetHost.trim().toLowerCase()
}

function splitTargetHost(targetHost: string): { computer: string; network: string | null } {
  const raw = targetHost.trim()
  const dot = raw.indexOf('.')
  return {
    computer: (dot >= 0 ? raw.slice(0, dot) : raw).toLowerCase(),
    network: dot >= 0 ? raw.slice(dot + 1).toLowerCase() : null,
  }
}

/** Whether `targetHost` resolves to an unambiguous online peer computer in `network`. */
export function isRemoteHostOnline(network: NetworkView | null | undefined, targetHost: string): boolean {
  if (!network?.networks?.length) return false
  const { computer, network: netFilter } = splitTargetHost(targetHost)
  if (!computer) return false
  const matches = network.networks.flatMap((net) =>
    netFilter && net.name.toLowerCase() !== netFilter
      ? []
      : net.computers.filter((c) => !c.me && c.name.toLowerCase() === computer),
  )
  return matches.length === 1 ? matches[0]!.online : false
}

/** Extracts the raw bot id or network handle bound to `targetHost` and rejects cross-host mismatches. */
export function resolveRemoteBotTargetId(targetHost: string, botId: string): string {
  const cleanHost = targetHost.trim()
  const cleanBot = botId.trim()
  if (!cleanHost) throw new Error('targetHost is required')
  if (!cleanBot) throw new Error('botId is required')
  const parsed = parseRemoteAddress(cleanBot)
  if (!parsed) return cleanBot
  const expected = parsed.network ? `${parsed.computer}.${parsed.network}` : parsed.computer
  const { computer: hostComp, network: hostNet } = splitTargetHost(cleanHost)
  if (parsed.computer.toLowerCase() !== hostComp || (parsed.network && hostNet && parsed.network.toLowerCase() !== hostNet)) {
    throw new Error(`Remote bot '${cleanBot}' does not belong to '${expected !== cleanHost ? cleanHost : expected}'`)
  }
  return parsed.agent
}

function normalizeRemoteFallbacks(raw: unknown): Bot['fallbacks'] {
  if (!Array.isArray(raw)) return []
  return raw
    .map((item): Bot['fallbacks'][number] | null => {
      if (!item || typeof item !== 'object') return null
      const obj = item as Record<string, unknown>
      const backend = typeof obj.backend === 'string' ? obj.backend : typeof obj.agent === 'string' ? obj.agent : ''
      if (!backend) return null
      const model = typeof obj.model === 'string' && obj.model.trim() ? obj.model : null
      const command = typeof obj.command === 'string' && obj.command.trim() ? obj.command : undefined
      const loginProfile = typeof obj.loginProfile === 'string' && obj.loginProfile.trim() ? obj.loginProfile : null
      const modelOptions =
        obj.modelOptions && typeof obj.modelOptions === 'object' && !Array.isArray(obj.modelOptions)
          ? (obj.modelOptions as Record<string, string>)
          : {}
      return { backend, command, loginProfile, model, modelOptions }
    })
    .filter((item): item is Bot['fallbacks'][number] => item !== null)
}

export function normalizeRemoteBotSummary(targetHost: string, raw: Record<string, unknown>, handleOverride?: string | null): RemoteBotSummary {
  const id = typeof raw.id === 'string' ? raw.id : ''
  const handle = handleOverride ?? (typeof raw.handle === 'string' ? raw.handle : null)
  const name = typeof raw.name === 'string' ? raw.name : ''
  const description =
    typeof raw.description === 'string'
      ? raw.description
      : typeof raw.instructions === 'string'
        ? raw.instructions
        : ''
  const backend =
    typeof raw.backend === 'string'
      ? raw.backend
      : typeof raw.agent === 'string'
        ? raw.agent
        : 'claude'
  const model = typeof raw.model === 'string' && raw.model.trim() ? raw.model : null
  const modelOptions =
    raw.modelOptions && typeof raw.modelOptions === 'object' && !Array.isArray(raw.modelOptions)
      ? (raw.modelOptions as Record<string, string>)
      : {}
  const avatarColor = typeof raw.avatarColor === 'string' && raw.avatarColor ? raw.avatarColor : 'blue'
  const avatarShape = typeof raw.avatarShape === 'string' && raw.avatarShape ? raw.avatarShape : 'blob'
  return {
    id,
    handle,
    targetHost,
    name,
    description,
    backend,
    model,
    modelOptions,
    fallbacks: normalizeRemoteFallbacks(raw.fallbacks),
    avatarColor,
    avatarShape,
    hidden: Boolean(raw.hidden),
    lead: Boolean(raw.lead),
  }
}

function patchNetworkAgentName(network: NetworkView, targetHost: string, botId: string, handle: string, nextName: string): NetworkView {
  const { computer, network: netFilter } = splitTargetHost(targetHost)
  const matchesId = (agentId: string) =>
    agentId.toLowerCase() === botId.toLowerCase() || (handle ? agentId.toLowerCase() === handle.toLowerCase() : false)
  let changed = false
  const networks = network.networks.map((net) => {
    if (netFilter && net.name.toLowerCase() !== netFilter) return net
    const computers = net.computers.map((comp) => {
      if (comp.me || comp.name.toLowerCase() !== computer) return comp
      const agents = comp.agents.map((agent) => {
        if (!matchesId(agent.id) || agent.name === nextName) return agent
        changed = true
        return { ...agent, name: nextName }
      })
      return agents === comp.agents ? comp : { ...comp, agents }
    })
    return { ...net, computers }
  })
  return changed ? { ...network, networks } : network
}

function removeNetworkAgent(network: NetworkView, targetHost: string, botId: string, handle?: string | null): NetworkView {
  const { computer, network: netFilter } = splitTargetHost(targetHost)
  const matchesId = (agentId: string) =>
    agentId.toLowerCase() === botId.toLowerCase() || (handle ? agentId.toLowerCase() === handle.toLowerCase() : false)
  let changed = false
  const networks = network.networks.map((net) => {
    if (netFilter && net.name.toLowerCase() !== netFilter) return net
    const computers = net.computers.map((comp) => {
      if (comp.me || comp.name.toLowerCase() !== computer) return comp
      const nextAgents = comp.agents.filter((agent) => !matchesId(agent.id))
      if (nextAgents.length === comp.agents.length) return comp
      changed = true
      return { ...comp, agents: nextAgents }
    })
    return { ...net, computers }
  })
  return changed ? { ...network, networks } : network
}

/** One MCP server an agent has on a login (`agentMcp`): `account` ones come with the login, `shared` ones from the computer's setup. */
export interface AgentMcpServer {
  name: string
  group: 'account' | 'shared'
  state: 'connected' | 'needsAuth' | 'failed' | 'unchecked' | 'disabled'
  detail: string
  reason?: string
}

export interface AgentMcp {
  supported: boolean
  /** Epoch milliseconds. */
  checkedAt: number
  servers: AgentMcpServer[]
}
