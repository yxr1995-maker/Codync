import type { Artifact } from '../../../shared/artifacts.ts'
import { groupTaskOf } from '../../../shared/group-task.ts'
import type { KanbanBoard, KanbanStatus } from '../../../shared/group-kanban.ts'
import { isGroup, isWorking, type Bot, type Entry, type PlanItem } from '../../../shared/models.ts'
import {
  asksInChat,
  cardAsk,
  contextPercent,
  phaseWords,
  waitText,
  whereLine,
  type WorkStatus,
  type WorkTask,
} from '../../../shared/work.ts'
import type { DocumentRole, PreviewDocument } from './preview-workbench.ts'
import { nestedSteps, runningTurn, traceTurns } from './trace-turns.ts'

export type SessionFlowFilter = 'all' | 'active' | 'attention' | 'done'

export type SessionTaskSourceKind = 'user' | 'routine' | 'request' | 'plan' | 'kanban' | 'group'

export interface SessionFlowTaskNode {
  id: string
  taskId: string | null
  botId: string
  botName: string | null
  title: string
  status: WorkStatus
  detail: string
  sourceKind: SessionTaskSourceKind
  sourceLabel: string | null
  folderLabel: string | null
  contextPercent: number | null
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
  conversationId: string | null
  activeTaskCount: number
  entryId: string | null
}

export interface SessionFlowStepNode {
  id: string
  entryId: string
  depth: number
  kind: 'thought' | 'narration' | 'tool' | 'plan'
  label: string
  status: 'running' | 'completed' | 'failed' | 'pending' | 'info'
  subagentKind: string | null
  tokens: number | null
  durationMs: number | null
  background: boolean
  filePath: string | null
}

export interface SessionFlowTurnNode {
  turn: number
  entryId: string
  prompt: string
  speaker: string | null
  running: boolean
  planItems: PlanItem[]
  steps: SessionFlowStepNode[]
}

export interface SessionFlowContextNode {
  id: string
  kind: 'draft' | 'reference' | 'template' | 'artifact' | 'file'
  title: string
  path: string
  role: DocumentRole | null
  isOpen: boolean
  isActive: boolean
  artifactId: string | null
  entryId: string | null
  line: number | null
  paragraph: number | null
}

export interface SessionFlowSummary {
  totalTasks: number
  activeCount: number
  needsYouCount: number
  queuedCount: number
  doneCount: number
  failedCount: number
  stepCount: number
  peerCount: number
  contextCount: number
  activeDraftPath: string | null
  groupGoal: string | null
  progressPercent: number | null
}

export interface SessionFlowModel {
  isGroup: boolean
  summary: SessionFlowSummary
  tasks: SessionFlowTaskNode[]
  peers: SessionFlowPeerNode[]
  turns: SessionFlowTurnNode[]
  contexts: SessionFlowContextNode[]
}

export interface SessionFlowInput {
  bot: Bot
  entries: readonly Entry[]
  conversations: readonly Bot[]
  members: readonly Bot[]
  allBots: ReadonlyMap<string, Bot>
  artifacts: ReadonlyMap<string, Artifact>
  workbench: {
    documents: readonly PreviewDocument[]
    activeId: string | null
    roles: ReadonlyMap<string, DocumentRole>
  }
  kanban?: KanbanBoard | null
  maxTurns?: number
}

const MAX_DEFAULT_TURNS = 8
const noopTr = (s: string) => s

function workspacePathFromDocId(botId: string, docId: string): string | null {
  const prefix = `workspace:${botId}:`
  if (!docId.startsWith(prefix)) return null
  const path = docId.slice(prefix.length)
  return path || null
}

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
  if (filter === 'all') return true
  if (filter === 'active') return status === 'working' || status === 'waiting'
  if (filter === 'attention') return status === 'needsYou' || status === 'failed'
  return status === 'done' || status === 'stopped'
}

export function buildSessionFlow(input: SessionFlowInput): SessionFlowModel {
  const { bot, entries, conversations, members, allBots, artifacts, workbench, kanban } = input
  const group = isGroup(bot)
  const tasks: SessionFlowTaskNode[] = []
  const seenTaskKeys = new Set<string>()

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
        title: task.title || task.id,
        status: task.status,
        detail: taskDetail(task),
        sourceKind: src.kind,
        sourceLabel: src.label,
        folderLabel: taskFolderLabel(task),
        contextPercent: task.context ? contextPercent(task.context) : null,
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
        title: liveWork?.title || gt.title,
        status,
        detail: liveWork ? taskDetail(liveWork) : (gt.summary ?? ''),
        sourceKind: 'group',
        sourceLabel: owner?.name ?? null,
        folderLabel: liveWork ? taskFolderLabel(liveWork) : null,
        contextPercent: liveWork?.context ? contextPercent(liveWork.context) : null,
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
      const ownerName = kt.owner ? (allBots.get(kt.owner)?.name ?? members.find((m) => m.id === kt.owner)?.name ?? kt.owner) : null
      tasks.push({
        id: `kanban:${kt.id}`,
        taskId: null,
        botId: kt.owner || bot.id,
        botName: ownerName,
        title: kt.title,
        status: mapKanbanStatus(kt.status),
        detail: kt.description || kt.priority,
        sourceKind: 'kanban',
        sourceLabel: 'Kanban',
        folderLabel: null,
        contextPercent: null,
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
      const workingInGroup = isWorking(member)
      const activeTaskCount = tasks.filter((t) => t.botId === member.id && (t.status === 'working' || t.status === 'needsYou')).length
      peers.push({
        id: `member:${member.id}`,
        kind: 'member',
        name: member.name,
        status: workingInGroup ? (member.status === 'needsYou' ? 'needsYou' : 'working') : 'idle',
        detail: workingInGroup ? (member.activity || 'Working…') : (member.model || member.backend),
        direction: 'member',
        botId: member.id,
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
        conversationId: g?.conversation ? chat.group : null,
        activeTaskCount: 1,
        entryId: null,
      })
    }
    for (const conv of conversations) {
      if (seenPeerIds.has(conv.id)) continue
      seenPeerIds.add(conv.id)
      peers.push({
        id: `conv:${conv.id}`,
        kind: 'conversation',
        name: conv.name,
        status: isWorking(conv) ? (conv.status === 'needsYou' ? 'needsYou' : 'working') : 'idle',
        detail: conv.activity || conv.conversation?.peer?.name || '',
        direction: 'outgoing',
        botId: conv.id,
        conversationId: conv.id,
        activeTaskCount: isWorking(conv) ? 1 : 0,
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
      peers.push({
        id: `convlink:${link.id}`,
        kind: 'conversation',
        name: link.name,
        status: normalizeStatusToPeer(link.status),
        detail: link.status,
        direction: link.incoming ? 'incoming' : 'outgoing',
        botId: link.id,
        conversationId: conversations.some((c) => c.id === link.id) ? link.id : null,
        activeTaskCount: link.status === 'sent' || link.status === 'queued' ? 1 : 0,
        entryId: entry.id,
      })
    }
  }

  // Turn step & subagent breakdown (newest turns first, capped cleanly).
  const mutableEntries = [...entries]
  const activeTurn = runningTurn(mutableEntries, isWorking(bot))
  const sortedTurns = traceTurns(mutableEntries)
  const turnLimit = input.maxTurns ?? MAX_DEFAULT_TURNS
  const recentTurns = sortedTurns.slice(-turnLimit).reverse()
  let totalSteps = 0
  const turns: SessionFlowTurnNode[] = recentTurns.map(([turn, turnEntries]) => {
    const userEntry = turnEntries.find((e) => e.kind === 'user')
    const anchorEntry = userEntry ?? turnEntries[0]!
    const planItems: PlanItem[] = []
    for (const entry of turnEntries) {
      if (entry.kind === 'plan' && Array.isArray(entry.data.entries)) {
        planItems.push(...entry.data.entries)
      }
    }
    const steps: SessionFlowStepNode[] = nestedSteps(turnEntries)
      .filter(({ entry }) => entry.kind === 'tool' || entry.kind === 'thought' || entry.kind === 'plan' || (entry.kind === 'agent' && !entry.data.final))
      .map(({ entry, depth }) => ({
        id: `step:${entry.id}`,
        entryId: entry.id,
        depth,
        kind: entry.kind === 'agent' ? 'narration' : (entry.kind as 'thought' | 'tool' | 'plan'),
        label: stepLabel(entry),
        status: stepStatus(entry),
        subagentKind: entry.data.subagent?.kind ?? null,
        tokens: typeof entry.data.subagent?.tokens === 'number' ? entry.data.subagent.tokens : null,
        durationMs: typeof entry.data.subagent?.durationMs === 'number' ? entry.data.subagent.durationMs : null,
        background: entry.data.subagent?.background === true,
        filePath: stepFilePath(entry),
      }))
    totalSteps += steps.length
    const speaker = group
      ? (turnEntries.find((e) => e.data.author && e.data.author !== 'user')?.data.author ?? null)
      : null
    return {
      turn,
      entryId: anchorEntry.id,
      prompt: (userEntry?.data.text ?? '').trim().split('\n')[0]?.slice(0, 96) || `Turn ${turn}`,
      speaker,
      running: turn === activeTurn,
      planItems,
      steps,
    }
  })

  // Document Workbench roles, Artifacts, and verified files bound to this session.
  const contexts: SessionFlowContextNode[] = []
  const seenDocIds = new Set<string>()
  const openDocById = new Map(workbench.documents.map((doc) => [doc.id, doc]))
  const roleOrder: Record<DocumentRole, number> = { draft: 0, reference: 1, template: 2 }

  const roleEntries = [...workbench.roles.entries()]
    .map(([docId, role]) => {
      const openDoc = openDocById.get(docId)
      const relPath = openDoc?.path ?? workspacePathFromDocId(bot.id, docId)
      if (!relPath) return null
      const effectiveRole: DocumentRole = isTemplatePath(relPath) ? 'template' : role
      return { docId, relPath, role: effectiveRole, openDoc }
    })
    .filter((item): item is NonNullable<typeof item> => item !== null)
    .sort((a, b) => roleOrder[a.role] - roleOrder[b.role] || a.relPath.localeCompare(b.relPath))

  let activeDraftPath: string | null = null
  for (const item of roleEntries) {
    if (item.role === 'draft' && !activeDraftPath) activeDraftPath = item.relPath
    seenDocIds.add(item.docId)
    contexts.push({
      id: item.docId,
      kind: item.role,
      title: leafName(item.relPath) ?? item.relPath,
      path: item.relPath,
      role: item.role,
      isOpen: Boolean(item.openDoc),
      isActive: item.docId === workbench.activeId,
      artifactId: null,
      entryId: null,
      line: item.openDoc?.focus && 'line' in item.openDoc.focus ? item.openDoc.focus.line : null,
      paragraph: item.openDoc?.focus && 'paragraph' in item.openDoc.focus ? item.openDoc.focus.paragraph : null,
    })
  }

  for (const doc of workbench.documents) {
    if (seenDocIds.has(doc.id)) continue
    seenDocIds.add(doc.id)
    const effectiveRole: DocumentRole | null = doc.source === 'workspace' && isTemplatePath(doc.path)
      ? 'template'
      : (doc.role ?? null)
    contexts.push({
      id: doc.id,
      kind: effectiveRole ?? 'file',
      title: leafName(doc.path) ?? doc.path,
      path: doc.path,
      role: effectiveRole,
      isOpen: true,
      isActive: doc.id === workbench.activeId,
      artifactId: null,
      entryId: null,
      line: doc.focus && 'line' in doc.focus ? doc.focus.line : null,
      paragraph: doc.focus && 'paragraph' in doc.focus ? doc.focus.paragraph : null,
    })
  }

  const seenArtifacts = new Set<string>()
  const seenFiles = new Set<string>()
  for (const entry of [...entries].reverse()) {
    const art = entry.data.artifact
    if (art && !seenArtifacts.has(art.id)) {
      seenArtifacts.add(art.id)
      const latest = artifacts.get(art.id) ?? art
      contexts.push({
        id: `artifact:${art.id}`,
        kind: 'artifact',
        title: latest.title || 'Artifact',
        path: latest.title || art.id,
        role: null,
        isOpen: false,
        isActive: false,
        artifactId: art.id,
        entryId: entry.id,
        line: null,
        paragraph: null,
      })
    }
    for (const vf of entry.data.verifiedFiles ?? []) {
      const docId = `workspace:${bot.id}:${vf.relativePath}`
      if (seenDocIds.has(docId) || seenFiles.has(vf.relativePath)) continue
      seenFiles.add(vf.relativePath)
      contexts.push({
        id: `vfile:${vf.relativePath}`,
        kind: isTemplatePath(vf.relativePath) ? 'template' : 'file',
        title: vf.name || leafName(vf.relativePath) || vf.relativePath,
        path: vf.relativePath,
        role: isTemplatePath(vf.relativePath) ? 'template' : null,
        isOpen: false,
        isActive: false,
        artifactId: null,
        entryId: entry.id,
        line: vf.line ?? null,
        paragraph: vf.paragraph ?? null,
      })
    }
  }

  const activeCount = tasks.filter((t) => t.status === 'working').length
  const needsYouCount = tasks.filter((t) => t.status === 'needsYou').length
  const queuedCount = tasks.filter((t) => t.status === 'waiting').length
  const doneCount = tasks.filter((t) => t.status === 'done').length
  const failedCount = tasks.filter((t) => t.status === 'failed' || t.status === 'stopped').length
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
      queuedCount,
      doneCount,
      failedCount,
      stepCount: totalSteps,
      peerCount: peers.length,
      contextCount: contexts.length,
      activeDraftPath,
      groupGoal: kanban?.goal.trim() || null,
      progressPercent,
    },
    tasks,
    peers,
    turns,
    contexts,
  }
}
