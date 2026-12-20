import type { Artifact } from '../../../shared/artifacts.ts'
import { groupTaskOf } from '../../../shared/group-task.ts'
import type { KanbanBoard, KanbanStatus } from '../../../shared/group-kanban.ts'
import { isGroup, isWorking, type Bot, type Entry, type PlanItem } from '../../../shared/models.ts'
import {
  asksInChat,
  cardAsk,
  contextPercent,
  groupChatLine,
  isLive,
  outsideStatus,
  phaseWords,
  waitText,
  whereLine,
  type WorkContext,
  type WorkStatus,
  type WorkTask,
} from '../../../shared/work.ts'
import { conversationEntries, conversationWork } from '../task-records.ts'
import { nestedSteps, runningTurn, traceTurns } from './trace-turns.ts'

export type SessionFlowFilter = 'all' | 'active' | 'needsYou' | 'failed' | 'stopped' | 'done'

export type SessionTaskSourceKind = 'user' | 'routine' | 'request' | 'plan' | 'kanban' | 'group'

export interface SessionFlowTaskNode {
  id: string
  taskId: string | null
  botId: string
  botName: string | null
  botColor: string | null
  title: string
  status: WorkStatus
  detail: string
  sourceKind: SessionTaskSourceKind
  sourceLabel: string | null
  folderLabel: string | null
  context: WorkContext | null
  contextPercent: number | null
  /** Artifacts and files this task produced or verified; never listed at the top level. */
  documents: SessionFlowDocumentNode[]
  hasThread: boolean
  planVersion: number | null
  needsCard: boolean
  entryId: string | null
  durationMs: number | null
}

export interface SessionFlowPeerNode {
  id: string
  kind: 'group' | 'conversation' | 'member'
  name: string
  status: 'working' | 'needsYou' | 'idle' | 'queued' | 'done' | 'failed' | 'cancelled'
  detail: string
  direction: 'incoming' | 'outgoing' | 'member'
  botId: string | null
  botColor: string | null
  conversationId: string | null
  activeTaskCount: number
  entryId: string | null
}

export interface SessionFlowStepNode {
  id: string
  entryId: string
  depth: number
  kind: 'thought' | 'narration' | 'tool' | 'plan'
  toolKind: string | null
  label: string
  detailText: string | null
  status: 'running' | 'completed' | 'failed' | 'pending' | 'info'
  subagentKind: string | null
  subagentModel: string | null
  toolUses: number | null
  tokens: number | null
  durationMs: number | null
  background: boolean
  filePath: string | null
}

export interface SessionFlowHandoffNode {
  id: string
  name: string
  color: string | null
  status: SessionFlowPeerNode['status']
  incoming: boolean
  entryId: string
}

export interface SessionFlowTurnNode {
  turn: number
  entryId: string
  prompt: string
  speaker: string | null
  speakerBotId: string | null
  speakerColor: string | null
  replyPreview: string | null
  handoffs: SessionFlowHandoffNode[]
  running: boolean
  tokens: number | null
  durationMs: number | null
  planItems: PlanItem[]
  steps: SessionFlowStepNode[]
}

export interface SessionFlowDocumentNode {
  id: string
  kind: 'artifact' | 'file' | 'template'
  title: string
  path: string
  artifactId: string | null
  entryId: string
  line: number | null
  paragraph: number | null
}

export interface SessionFlowSummary {
  totalTasks: number
  /** working + waiting: the Active filter's total. */
  activeCount: number
  needsYouCount: number
  failedCount: number
  stoppedCount: number
  doneCount: number
  stepCount: number
  peerCount: number
  groupGoal: string | null
  progressPercent: number | null
  botStatus: 'working' | 'needsYou' | 'failed' | 'idle'
  botActivity: string
  totalTokens: number
  totalDurationMs: number
  totalTurns: number
}

export interface SessionFlowModel {
  isGroup: boolean
  summary: SessionFlowSummary
  tasks: SessionFlowTaskNode[]
  peers: SessionFlowPeerNode[]
  turns: SessionFlowTurnNode[]
}

export interface SessionFlowInput {
  bot: Bot
  entries: readonly Entry[]
  conversations: readonly Bot[]
  members: readonly Bot[]
  allBots: ReadonlyMap<string, Bot>
  artifacts: ReadonlyMap<string, Artifact>
  kanban?: KanbanBoard | null
  maxTurns?: number
  /** Explicitly scope a chat's Tasks tab, not the bot-wide Details timeline. */
  session?: { taskId?: string }
}

const MAX_DEFAULT_TURNS = 8
const noopTr = (s: string) => s

function isTemplatePath(relativePath: string): boolean {
  return /^templates\//i.test(relativePath.trim().replace(/^\.\//, '').replace(/\\/g, '/'))
}

function leafName(path: string | null | undefined): string | null {
  if (!path) return null
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path
}

function taskFolderLabel(task: WorkTask): string | null {
  const w = whereLine(task, '')
  if (!w) return null
  if (w.kind === 'folder') return leafName(w.text)
  return w.text
}

function mapKanbanStatus(status: KanbanStatus): WorkStatus {
  switch (status) {
    case 'in_progress':
      return 'working'
    case 'review':
      return 'needsYou'
    case 'done':
      return 'done'
    default:
      return 'waiting'
  }
}

function taskSourceMeta(
  task: WorkTask,
  allBots: ReadonlyMap<string, Bot>,
): { kind: SessionTaskSourceKind; label: string | null } {
  if (task.planDoc) return { kind: 'plan', label: `Plan v${task.planDoc.version}` }
  if (task.source?.kind === 'routine') return { kind: 'routine', label: 'Routine' }
  if (task.source?.kind === 'request') {
    const peer = task.source.id ? allBots.get(task.source.id)?.name ?? task.source.id : null
    return { kind: 'request', label: peer }
  }
  if (task.group) return { kind: 'group', label: task.group.name }
  return { kind: 'user', label: null }
}

function taskDetail(task: WorkTask): string {
  if (task.status === 'working') return phaseWords(task) || task.activity || 'Working'
  if (task.status === 'needsYou') {
    return (task.card ? cardAsk(task.card, noopTr) : '') || phaseWords(task) || task.activity || 'Needs you'
  }
  if (task.status === 'waiting') return waitText(task, noopTr)
  if ((task.status === 'failed' || task.status === 'stopped') && task.result) return task.result
  return task.activity || ''
}

function stepStatus(entry: Entry): SessionFlowStepNode['status'] {
  if (entry.kind !== 'tool') return 'info'
  const s = entry.data.status
  if (s === 'completed') return 'completed'
  if (s === 'failed') return 'failed'
  if (s === 'pending') return 'pending'
  return 'running'
}

function stepLabel(entry: Entry): string {
  if (entry.kind === 'thought') return (entry.data.text ?? '').trim().split('\n')[0]?.slice(0, 80) || 'Thinking'
  if (entry.kind === 'agent') return (entry.data.text ?? '').trim().split('\n')[0]?.slice(0, 80) || 'Update'
  if (entry.kind === 'plan') return `Plan (${entry.data.entries?.length ?? 0})`
  return entry.data.tool?.title || entry.data.title || entry.data.command || 'Tool call'
}

function stepDetailText(entry: Entry): string | null {
  if (entry.kind === 'thought' || entry.kind === 'agent') {
    const body = (entry.data.text ?? '').trim()
    return body.length > 80 ? body.slice(0, 320) : null
  }
  if (entry.kind === 'plan') {
    const list = entry.data.entries ?? []
    return list.length ? list.map((item) => `• ${item.content}`).join('\n').slice(0, 320) : null
  }
  const parts: string[] = []
  if (entry.data.command) parts.push(entry.data.command)
  if (entry.data.diffs?.length) {
    parts.push(entry.data.diffs.map((d) => d.path).join(', '))
  }
  const text = (entry.data.text ?? '').trim()
  if (text && !parts.includes(text)) parts.push(text)
  const combined = parts.join(' · ').trim()
  return combined ? combined.slice(0, 320) : null
}

function resolveEffectiveBotStatus(bot: Bot): 'working' | 'needsYou' | 'failed' | 'idle' {
  const outside = outsideStatus(bot)
  if (
    outside === 'needsYou'
    || bot.status === 'needsYou'
    || bot.work.some((t) => t.status === 'needsYou')
    || bot.groupChats.some((c) => c.status === 'needsYou')
  ) {
    return 'needsYou'
  }
  if (
    outside === 'working'
    || bot.status === 'working'
    || bot.work.some(isLive)
    || bot.groupChats.some((c) => c.status === 'working')
  ) {
    return 'working'
  }
  if (bot.status === 'failed') return 'failed'
  return 'idle'
}

function resolveEffectiveBotActivity(bot: Bot, groupId?: string): string {
  if (groupId) {
    const gc = bot.groupChats.find((chat) => chat.group === groupId)
    if (gc) return groupChatLine(gc, noopTr)
  }
  if (isWorking(bot) && bot.activity) return bot.activity
  const liveTask = bot.work.find((t) => t.status === 'needsYou') ?? bot.work.find(isLive)
  if (liveTask) return phaseWords(liveTask) ?? liveTask.activity ?? liveTask.title
  const liveGroup = bot.groupChats.find((c) => c.status === 'needsYou') ?? bot.groupChats.find((c) => c.status === 'working')
  if (liveGroup) return groupChatLine(liveGroup, noopTr)
  return bot.activity || ''
}

function stepFilePath(entry: Entry): string | null {
  const diffPath = entry.data.diffs?.[0]?.path
  if (diffPath) return diffPath
  const locPath = entry.data.locations?.[0]?.path
  return locPath || null
}

function normalizeStatusToPeer(status: string | undefined): SessionFlowPeerNode['status'] {
  if (status === 'sent' || status === 'working') return 'working'
  if (status === 'needsYou') return 'needsYou'
  if (status === 'queued') return 'queued'
  if (status === 'completed' || status === 'done') return 'done'
  if (status === 'failed') return 'failed'
  if (status === 'cancelled' || status === 'stopped') return 'cancelled'
  return 'idle'
}

export function matchesSessionFilter(status: WorkStatus, filter: SessionFlowFilter): boolean {
  switch (filter) {
    case 'all':
      return true
    case 'active':
      return status === 'working' || status === 'waiting'
    case 'needsYou':
      return status === 'needsYou'
    case 'failed':
      return status === 'failed'
    case 'stopped':
      return status === 'stopped'
    case 'done':
      return status === 'done'
  }
}

export function buildSessionFlow(input: SessionFlowInput): SessionFlowModel {
  const { members, allBots, artifacts, kanban } = input
  const group = isGroup(input.bot)
  const scoped = !group && input.session !== undefined
  const entries = scoped ? conversationEntries(input.entries) : input.entries
  const work = scoped ? conversationWork(input.bot.work, entries, input.session?.taskId) : input.bot.work
  const links = new Set(entries.flatMap((e) => e.data.conversation ? [e.data.conversation.id] : []))
  const bot = scoped ? { ...input.bot, work, groupChats: input.bot.groupChats.filter((c) => work.some((t) => t.group?.id === c.group)) } : input.bot
  const conversations = scoped ? input.conversations.filter((c) => links.has(c.id)) : input.conversations
  const tasks: SessionFlowTaskNode[] = []
  const seenTaskKeys = new Set<string>()
  const reversedEntries = [...entries].reverse()

  const documentsForTask = (taskId: string | null, threadId?: string | null): SessionFlowDocumentNode[] => {
    if (!taskId) return []
    const docs: SessionFlowDocumentNode[] = []
    const seenArtifacts = new Set<string>()
    const seenFiles = new Set<string>()
    for (const entry of reversedEntries) {
      const thread = entry.data.thread
      if (entry.data.task !== taskId && (!threadId || thread?.id !== threadId)) continue
      const art = entry.data.artifact
      if (art && !seenArtifacts.has(art.id)) {
        seenArtifacts.add(art.id)
        const latest = artifacts.get(art.id) ?? art
        docs.push({
          id: `artifact:${art.id}`,
          kind: 'artifact',
          title: latest.title || 'Artifact',
          path: latest.title || art.id,
          artifactId: art.id,
          entryId: entry.id,
          line: null,
          paragraph: null,
        })
      }
      for (const vf of entry.data.verifiedFiles ?? []) {
        if (seenFiles.has(vf.relativePath)) continue
        seenFiles.add(vf.relativePath)
        docs.push({
          id: `vfile:${vf.relativePath}`,
          kind: isTemplatePath(vf.relativePath) ? 'template' : 'file',
          title: vf.name || leafName(vf.relativePath) || vf.relativePath,
          path: vf.relativePath,
          artifactId: null,
          entryId: entry.id,
          line: vf.line ?? null,
          paragraph: vf.paragraph ?? null,
        })
      }
    }
    return docs
  }

  if (!group) {
    for (const task of bot.work) {
      const src = taskSourceMeta(task, allBots)
      const durationMs =
        task.startedAt !== null && task.endedAt !== null && task.endedAt >= task.startedAt
          ? task.endedAt - task.startedAt
          : null
      seenTaskKeys.add(task.id)
      tasks.push({
        id: `work:${task.id}`,
        taskId: task.id,
        botId: bot.id,
        botName: null,
        botColor: bot.avatarColor ?? null,
        title: task.title || task.id,
        status: task.status,
        detail: taskDetail(task),
        sourceKind: src.kind,
        sourceLabel: src.label,
        folderLabel: taskFolderLabel(task),
        context: task.context ?? null,
        contextPercent: task.context ? contextPercent(task.context) : null,
        documents: documentsForTask(task.id, task.thread),
        hasThread: Boolean(task.thread),
        planVersion: task.planDoc?.version ?? null,
        needsCard: asksInChat(task),
        entryId: null,
        durationMs,
      })
    }
  } else {
    // Group chat: combine spawned member GroupTask messages (latest status wins) with optional Kanban tasks.
    const spawned = new Map<string, { entryId: string; task: NonNullable<ReturnType<typeof groupTaskOf>> }>()
    for (const entry of entries) {
      const gt = groupTaskOf(entry.data.groupTask)
      if (!gt) continue
      spawned.set(gt.task, { entryId: entry.id, task: gt })
    }
    for (const { entryId, task: gt } of spawned.values()) {
      const owner = allBots.get(gt.bot)
      const liveWork = owner?.work.find((w) => w.id === gt.task)
      const status: WorkStatus = liveWork
        ? liveWork.status
        : gt.status === 'started'
          ? 'working'
          : gt.status
      seenTaskKeys.add(gt.task)
      tasks.push({
        id: `grouptask:${gt.task}`,
        taskId: liveWork ? liveWork.id : null,
        botId: gt.bot,
        botName: owner?.name ?? gt.bot,
        botColor: owner?.avatarColor ?? null,
        title: liveWork?.title || gt.title,
        status,
        detail: liveWork ? taskDetail(liveWork) : (gt.summary ?? ''),
        sourceKind: 'group',
        sourceLabel: owner?.name ?? null,
        folderLabel: liveWork ? taskFolderLabel(liveWork) : null,
        context: liveWork?.context ?? null,
        contextPercent: liveWork?.context ? contextPercent(liveWork.context) : null,
        documents: documentsForTask(gt.task, liveWork?.thread),
        hasThread: Boolean(liveWork?.thread),
        planVersion: liveWork?.planDoc?.version ?? null,
        needsCard: liveWork ? asksInChat(liveWork) : false,
        entryId,
        durationMs:
          liveWork?.startedAt != null && liveWork.endedAt != null && liveWork.endedAt >= liveWork.startedAt
            ? liveWork.endedAt - liveWork.startedAt
            : null,
      })
    }
    for (const kt of kanban?.tasks ?? []) {
      if (seenTaskKeys.has(kt.id)) continue
      seenTaskKeys.add(kt.id)
      const owner = kt.owner ? (allBots.get(kt.owner) ?? members.find((m) => m.id === kt.owner)) : undefined
      const ownerName = owner ? owner.name : (kt.owner || null)
      tasks.push({
        id: `kanban:${kt.id}`,
        taskId: null,
        botId: kt.owner || bot.id,
        botName: ownerName,
        botColor: owner?.avatarColor ?? null,
        title: kt.title,
        status: mapKanbanStatus(kt.status),
        detail: kt.description || kt.priority,
        sourceKind: 'kanban',
        sourceLabel: 'Kanban',
        folderLabel: null,
        context: null,
        contextPercent: null,
        documents: documentsForTask(kt.id),
        hasThread: false,
        planVersion: null,
        needsCard: false,
        entryId: null,
        durationMs: null,
      })
    }
  }

  // Peers: group members, bot's group chats, and bot-to-bot conversations / message_bot links.
  const peers: SessionFlowPeerNode[] = []
  const seenPeerIds = new Set<string>()
  if (group) {
    for (const member of members) {
      const groupChat = member.groupChats.find((c) => c.group === bot.id)
      const activeTaskCount = tasks.filter((t) => t.botId === member.id && (t.status === 'working' || t.status === 'needsYou')).length
      const hasNeedsYouTask = tasks.some((t) => t.botId === member.id && t.status === 'needsYou')
      const memberStatus = resolveEffectiveBotStatus(member)
      const workingInGroup =
        Boolean(groupChat)
        || memberStatus === 'working'
        || memberStatus === 'needsYou'
        || activeTaskCount > 0
      const peerStatus: SessionFlowPeerNode['status'] =
        groupChat?.status === 'needsYou' || memberStatus === 'needsYou' || hasNeedsYouTask
          ? 'needsYou'
          : workingInGroup
            ? 'working'
            : 'idle'
      peers.push({
        id: `member:${member.id}`,
        kind: 'member',
        name: member.name,
        status: peerStatus,
        detail: workingInGroup
          ? (resolveEffectiveBotActivity(member, bot.id) || (activeTaskCount > 0 ? `${activeTaskCount} active` : 'Working…'))
          : (member.model || member.backend),
        direction: 'member',
        botId: member.id,
        botColor: member.avatarColor ?? null,
        conversationId: null,
        activeTaskCount,
        entryId: null,
      })
    }
  } else {
    for (const chat of bot.groupChats) {
      const g = allBots.get(chat.group)
      seenPeerIds.add(chat.group)
      peers.push({
        id: `group:${chat.group}`,
        kind: 'group',
        name: g?.name ?? chat.group,
        status: chat.status === 'needsYou' ? 'needsYou' : 'working',
        detail: chat.activity || 'Working in group',
        direction: 'member',
        botId: chat.group,
        botColor: g?.avatarColor ?? null,
        conversationId: g?.conversation ? chat.group : null,
        activeTaskCount: 1,
        entryId: null,
      })
    }
    for (const conv of conversations) {
      if (seenPeerIds.has(conv.id)) continue
      seenPeerIds.add(conv.id)
      const convStatus = resolveEffectiveBotStatus(conv)
      const convWorking = convStatus === 'working' || convStatus === 'needsYou'
      peers.push({
        id: `conv:${conv.id}`,
        kind: 'conversation',
        name: conv.name,
        status: convWorking ? (convStatus === 'needsYou' ? 'needsYou' : 'working') : 'idle',
        detail: (convWorking ? resolveEffectiveBotActivity(conv) : '') || conv.conversation?.peer?.name || '',
        direction: 'outgoing',
        botId: conv.id,
        botColor: conv.avatarColor ?? null,
        conversationId: conv.id,
        activeTaskCount: convWorking ? 1 : 0,
        entryId: null,
      })
    }
    const convLinks = new Map<string, { entry: Entry; link: NonNullable<Entry['data']['conversation']> }>()
    for (const entry of entries) {
      const link = entry.data.conversation
      if (!link) continue
      convLinks.set(link.id, { entry, link })
    }
    for (const { entry, link } of convLinks.values()) {
      if (seenPeerIds.has(link.id)) continue
      seenPeerIds.add(link.id)
      const peerBot = allBots.get(link.id)
      peers.push({
        id: `convlink:${link.id}`,
        kind: 'conversation',
        name: link.name,
        status: normalizeStatusToPeer(link.status),
        detail: link.status,
        direction: link.incoming ? 'incoming' : 'outgoing',
        botId: link.id,
        botColor: peerBot?.avatarColor ?? null,
        conversationId: conversations.some((c) => c.id === link.id) ? link.id : null,
        activeTaskCount: link.status === 'sent' || link.status === 'queued' ? 1 : 0,
        entryId: entry.id,
      })
    }
  }

  // Turn step & subagent breakdown (newest turns first, capped cleanly).
  const mutableEntries = [...entries]
  const baseStatus = resolveEffectiveBotStatus(bot)
  const botStatus = baseStatus !== 'idle'
    ? baseStatus
    : tasks.some((t) => t.status === 'needsYou') || peers.some((p) => p.status === 'needsYou')
      ? 'needsYou'
      : tasks.some((t) => t.status === 'working') || peers.some((p) => p.status === 'working')
        ? 'working'
        : baseStatus
  const botActivity = resolveEffectiveBotActivity(bot)
  const activeTurn = runningTurn(mutableEntries, botStatus === 'working' || botStatus === 'needsYou')
  const sortedTurns = traceTurns(mutableEntries)
  const turnLimit = input.maxTurns ?? MAX_DEFAULT_TURNS
  const recentTurns = sortedTurns.slice(-turnLimit).reverse()
  let totalSteps = 0
  let totalTokens = 0
  let totalDurationMs = 0
  const turns: SessionFlowTurnNode[] = recentTurns.map(([turn, turnEntries]) => {
    const userEntry = turnEntries.find((e) => e.kind === 'user')
    const anchorEntry = userEntry ?? turnEntries[0]!
    const planItems: PlanItem[] = []
    const handoffs: SessionFlowHandoffNode[] = []
    for (const entry of turnEntries) {
      if (entry.kind === 'plan' && Array.isArray(entry.data.entries)) {
        planItems.push(...entry.data.entries)
      }
      if (entry.data.conversation) {
        const conv = entry.data.conversation
        const linked = allBots.get(conv.id)
        const convBot = linked?.conversation?.peer ? allBots.get(linked.conversation.peer.id) : linked
        handoffs.push({
          id: conv.id,
          name: conv.name,
          color: convBot?.avatarColor ?? null,
          status: normalizeStatusToPeer(conv.status),
          incoming: Boolean(conv.incoming),
          entryId: entry.id,
        })
      }
    }
    const steps: SessionFlowStepNode[] = nestedSteps(turnEntries)
      .filter(({ entry }) => entry.kind === 'tool' || entry.kind === 'thought' || entry.kind === 'plan' || (entry.kind === 'agent' && !entry.data.final))
      .map(({ entry, depth }) => ({
        id: `step:${entry.id}`,
        entryId: entry.id,
        depth,
        kind: entry.kind === 'agent' ? 'narration' : (entry.kind as 'thought' | 'tool' | 'plan'),
        toolKind: entry.data.toolKind ?? entry.data.tool?.icon ?? null,
        label: stepLabel(entry),
        detailText: stepDetailText(entry),
        status: stepStatus(entry),
        subagentKind: entry.data.subagent?.kind ?? null,
        subagentModel: entry.data.subagent?.model ?? null,
        toolUses: typeof entry.data.subagent?.toolUses === 'number' ? entry.data.subagent.toolUses : null,
        tokens: typeof entry.data.subagent?.tokens === 'number' ? entry.data.subagent.tokens : null,
        durationMs: typeof entry.data.subagent?.durationMs === 'number' ? entry.data.subagent.durationMs : null,
        background: entry.data.subagent?.background === true,
        filePath: stepFilePath(entry),
      }))
    totalSteps += steps.length
    let turnTokens = 0
    let turnDurationMs = 0
    for (const s of steps) {
      if (s.tokens !== null) turnTokens += s.tokens
      if (s.durationMs !== null) turnDurationMs += s.durationMs
    }
    totalTokens += turnTokens
    totalDurationMs += turnDurationMs
    const speakerEntry = turnEntries.find((e) => e.data.author && e.data.author !== 'user')
    const rawAuthor = speakerEntry?.data.author ?? null
    const resolvedSpeaker = rawAuthor
      ? (allBots.get(rawAuthor) ?? [...allBots.values()].find((b) => b.name === rawAuthor) ?? null)
      : (!group ? bot : null)
    const finalAgent = [...turnEntries].reverse().find((e) => e.kind === 'agent' && e.data.final) ?? [...turnEntries].reverse().find((e) => e.kind === 'agent')
    const replyRaw = (finalAgent?.data.text ?? '').trim()
    const replyPreview = replyRaw ? (replyRaw.length > 140 ? `${replyRaw.slice(0, 140)}…` : replyRaw) : null
    return {
      turn,
      entryId: anchorEntry.id,
      prompt: (userEntry?.data.text ?? '').trim().split('\n')[0]?.slice(0, 96) || `Turn ${turn}`,
      speaker: group ? (resolvedSpeaker?.name ?? rawAuthor) : null,
      speakerBotId: resolvedSpeaker?.id ?? (group ? rawAuthor : bot.id),
      speakerColor: resolvedSpeaker?.avatarColor ?? null,
      replyPreview,
      handoffs,
      running: turn === activeTurn,
      tokens: turnTokens > 0 ? turnTokens : null,
      durationMs: turnDurationMs > 0 ? turnDurationMs : null,
      planItems,
      steps,
    }
  })

  const activeCount = tasks.filter((t) => t.status === 'working' || t.status === 'waiting').length
  const needsYouCount = tasks.filter((t) => t.status === 'needsYou').length
  const failedCount = tasks.filter((t) => t.status === 'failed').length
  const stoppedCount = tasks.filter((t) => t.status === 'stopped').length
  const doneCount = tasks.filter((t) => t.status === 'done').length
  const completedChecklist = kanban?.checklist.filter((c) => c.done).length ?? 0
  const totalChecklist = kanban?.checklist.length ?? 0
  const denom = tasks.length + totalChecklist
  const progressPercent = denom > 0 ? Math.round(((doneCount + completedChecklist) * 100) / denom) : null

  return {
    isGroup: group,
    summary: {
      totalTasks: tasks.length,
      activeCount,
      needsYouCount,
      failedCount,
      stoppedCount,
      doneCount,
      stepCount: totalSteps,
      peerCount: peers.length,
      groupGoal: kanban?.goal.trim() || null,
      progressPercent,
      botStatus,
      botActivity,
      totalTokens,
      totalDurationMs,
      totalTurns: sortedTurns.length,
    },
    tasks,
    peers,
    turns,
  }
}
