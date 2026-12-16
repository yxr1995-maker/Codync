import { useEffect, useMemo, useState, type CSSProperties } from 'react'
import { parseKanbanBoard, type KanbanBoard } from '@shared/group-kanban'
import { isGroup, type Bot } from '@shared/models'
import { compactCount } from '@shared/compact-count'
import { SegmentedChoice } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { ThinkingOrb } from '../../components/ThinkingOrb'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { usePreviewWorkbench } from './preview-workbench'
import { WORK_MARK, WorkDot, type WorkMark } from './WorkMark'
import {
  buildSessionFlow,
  matchesSessionFilter,
  type SessionFlowContextNode,
  type SessionFlowFilter,
  type SessionFlowPeerNode,
  type SessionFlowStepNode,
  type SessionFlowTaskNode,
} from './session-flow'
import type { PluginPreviewAnchor } from '../plugin-chat-context'
import './session-flow.css'

function peerMark(status: SessionFlowPeerNode['status']): WorkMark {
  if (status === 'working') return 'live'
  if (status === 'needsYou') return 'attention'
  if (status === 'failed' || status === 'cancelled') return 'failed'
  if (status === 'done') return 'done'
  return 'waiting'
}

function stepMark(status: SessionFlowStepNode['status']): WorkMark {
  if (status === 'running') return 'live'
  if (status === 'failed') return 'failed'
  if (status === 'completed') return 'done'
  return 'waiting'
}

function contextIcon(kind: SessionFlowContextNode['kind']): string {
  switch (kind) {
    case 'draft':
      return 'pencil'
    case 'reference':
      return 'book.closed'
    case 'template':
      return 'lock'
    case 'artifact':
      return 'chart.bar.doc.horizontal'
    default:
      return 'doc.text'
  }
}

function contextRoleBadge(item: SessionFlowContextNode, tr: (s: string) => string): string {
  switch (item.kind) {
    case 'draft':
      return tr('Active Draft')
    case 'reference':
      return tr('Read-only')
    case 'template':
      return tr('Locked template')
    case 'artifact':
      return tr('Artifacts')
    default:
      return tr('Files')
  }
}

function formatDurationMs(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000))
  return s < 60 ? `${s}s` : `${Math.round(s / 60)}m`
}

export function SessionFlowView({
  bot,
  openThread,
  openCard,
  openConversation,
  openBot,
  openArtifact,
  openPreview,
  onJumpToMessage,
}: {
  bot: Bot
  openThread: (taskId: string) => void
  openCard: (taskId: string) => void
  openConversation?: (conversationId: string) => void
  openBot?: (botId: string) => void
  openArtifact: (artifactId: string) => void
  openPreview?: (target: string, anchor?: PluginPreviewAnchor) => void
  onJumpToMessage?: (entryId: string) => void
}) {
  const tr = useTr()
  const store = useStore()
  const preview = usePreviewWorkbench()
  const [filter, setFilter] = useState<SessionFlowFilter>('all')
  const [kanban, setKanban] = useState<KanbanBoard | null>(null)
  const group = isGroup(bot)

  useEffect(() => {
    setFilter('all')
    if (!group) {
      setKanban(null)
      return
    }
    let active = true
    void store
      .ready()
      .then((client) => client.groupKanbanGet(bot.id))
      .then((result) => {
        if (!active) return
        setKanban(parseKanbanBoard(result.board))
      })
      .catch((err) => {
        if (active) setKanban(null)
        console.warn('SessionFlowView: failed to load group kanban', err)
      })
    return () => {
      active = false
    }
  }, [bot.id, group, store])

  const entries = store.allEntries(bot.id)
  const members = useMemo(() => (group ? store.members(bot) : []), [bot, group, store])
  const conversations = useMemo(
    () => (group ? [] : store.conversations.filter((c) => c.members.includes(bot.id))),
    [bot.id, group, store.conversations],
  )
  const workbenchDocs = preview.documentsFor(bot.id)
  const activeDocId = preview.activeDocument(bot.id)?.id ?? null
  const roleMap = useMemo(() => {
    const map = new Map(preview.roles.get(bot.id) ?? [])
    for (const doc of workbenchDocs) {
      const role = preview.documentRole(bot.id, doc.id)
      if (role) map.set(doc.id, role)
    }
    return map
  }, [bot.id, preview, workbenchDocs])

  const model = useMemo(
    () =>
      buildSessionFlow({
        bot,
        entries,
        conversations,
        members,
        allBots: store.bots,
        artifacts: store.artifacts.byId,
        workbench: {
          documents: workbenchDocs,
          activeId: activeDocId,
          roles: roleMap,
        },
        kanban,
      }),
    [activeDocId, bot, conversations, entries, kanban, members, roleMap, store.artifacts.byId, store.bots, workbenchDocs],
  )

  const filteredTasks = useMemo(
    () => model.tasks.filter((task) => matchesSessionFilter(task.status, filter)),
    [filter, model.tasks],
  )

  const handleTaskActivate = (node: SessionFlowTaskNode) => {
    if (node.hasThread && node.taskId) {
      if (node.botId === bot.id) openThread(node.taskId)
      else openBot?.(node.botId)
      return
    }
    if (node.needsCard && node.taskId) {
      openCard(node.taskId)
      return
    }
    if (node.entryId && onJumpToMessage) {
      onJumpToMessage(node.entryId)
      return
    }
    if (node.botId !== bot.id) openBot?.(node.botId)
  }

  const handlePeerActivate = (peer: SessionFlowPeerNode) => {
    if (peer.conversationId && openConversation) {
      openConversation(peer.conversationId)
      return
    }
    if (peer.botId && peer.kind !== 'conversation' && openBot) {
      openBot(peer.botId)
      return
    }
    if (peer.entryId && onJumpToMessage) onJumpToMessage(peer.entryId)
  }

  const handleContextActivate = (item: SessionFlowContextNode) => {
    if (item.kind === 'artifact' && item.artifactId) {
      openArtifact(item.artifactId)
      return
    }
    if (openPreview) {
      const anchor = item.paragraph
        ? { paragraph: item.paragraph }
        : item.line
          ? { line: item.line }
          : undefined
      openPreview(item.path, anchor)
      return
    }
    if (item.entryId && onJumpToMessage) onJumpToMessage(item.entryId)
  }

  const { summary } = model
  const empty =
    model.tasks.length === 0
    && model.peers.length === 0
    && model.turns.length === 0
    && model.contexts.length === 0

  return (
    <div className="session-flow" data-testid="session-flow-view">
      <div className="session-flow-summary">
        <div className="session-flow-summary-head">
          <HStack gap={8} align="center">
            <Icon name="flowchart" size={14} color="var(--secondary)" />
            <Text size="body" weight="semibold" tone="text">{tr('Session map')}</Text>
          </HStack>
          {summary.progressPercent !== null ? (
            <Text size="caption" tone="secondary" tabular>
              {`${tr('Progress')} ${summary.progressPercent}%`}
            </Text>
          ) : null}
        </div>

        <div className="session-flow-stats">
          <div className="session-flow-stat">
            <Text size="caption2" tone="tertiary">{tr('Active')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.activeCount}</Text>
          </div>
          <div className="session-flow-stat">
            <Text size="caption2" tone="tertiary">{tr('Needs you')}</Text>
            <Text size="headline" weight="semibold" tone={summary.needsYouCount > 0 ? 'attention' : 'text'} tabular>
              {summary.needsYouCount}
            </Text>
          </div>
          <div className="session-flow-stat">
            <Text size="caption2" tone="tertiary">{tr('Queued')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.queuedCount}</Text>
          </div>
          <div className="session-flow-stat">
            <Text size="caption2" tone="tertiary">{tr('Done')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.doneCount}</Text>
          </div>
        </div>

        {summary.progressPercent !== null ? (
          <div className="session-flow-meter" aria-label={tr('Progress')}>
            <div className="session-flow-meter-fill" style={{ width: `${summary.progressPercent}%` }} />
          </div>
        ) : null}

        {summary.groupGoal ? (
          <div className="session-flow-goal">
            <Icon name="checklist" size={12} color="var(--secondary)" />
            <Text size="caption" tone="text" grow lines={2}>{summary.groupGoal}</Text>
          </div>
        ) : null}

        {model.tasks.length > 0 ? (
          <div className="session-flow-filters">
            <SegmentedChoice
              selection={filter}
              options={[
                { id: 'all', label: 'All' },
                { id: 'active', label: 'Active' },
                { id: 'attention', label: 'Attention' },
                { id: 'done', label: 'Done' },
              ]}
              onChange={setFilter}
            />
          </div>
        ) : null}
      </div>

      {empty ? (
        <div className="session-flow-empty">
          <Text size="callout" tone="secondary">
            {tr('No tasks or steps recorded in this session yet.')}
          </Text>
        </div>
      ) : null}

      {filteredTasks.length > 0 ? (
        <section className="session-flow-section" data-testid="session-flow-tasks">
          <div className="session-flow-section-head">
            <Text className="details-section-title">{tr('Tasks')}</Text>
            <Text size="caption" tone="tertiary" tabular>{filteredTasks.length}</Text>
          </div>
          <div className="session-flow-card">
            <div className="session-flow-chain">
              {filteredTasks.map((task) => {
                const interactive = Boolean(
                  (task.hasThread && task.taskId)
                  || (task.needsCard && task.taskId)
                  || (task.entryId && onJumpToMessage)
                  || (task.botId !== bot.id && openBot),
                )
                const body = (
                  <>
                    <div className="session-flow-node-track">
                      <WorkDot mark={WORK_MARK[task.status]} />
                    </div>
                    <div className="session-flow-node-body">
                      <div className="session-flow-node-top">
                        <Text size="body" weight="medium" tone="text" truncate grow>{task.title}</Text>
                        {task.durationMs !== null ? (
                          <Text size="caption2" tone="tertiary" tabular>{formatDurationMs(task.durationMs)}</Text>
                        ) : null}
                      </div>
                      {task.detail ? (
                        <Text size="caption" tone={task.status === 'needsYou' ? 'attention' : 'secondary'} truncate>
                          {tr(task.detail)}
                        </Text>
                      ) : null}
                      <div className="session-flow-meta-row">
                        {task.botName ? <span className="session-flow-badge">{task.botName}</span> : null}
                        {task.sourceKind === 'routine' ? (
                          <span className="session-flow-badge">{tr('Routine')}</span>
                        ) : task.sourceKind === 'kanban' ? (
                          <span className="session-flow-badge">{tr('Kanban')}</span>
                        ) : task.sourceLabel ? (
                          <span className="session-flow-badge">{task.sourceLabel}</span>
                        ) : null}
                        {task.folderLabel ? <span className="session-flow-badge">{task.folderLabel}</span> : null}
                        {task.contextPercent !== null ? (
                          <span className="session-flow-badge">{`${task.contextPercent}%`}</span>
                        ) : null}
                      </div>
                    </div>
                    {interactive ? <Icon name="chevron.right" size={10} color="var(--tertiary)" /> : null}
                  </>
                )
                return interactive ? (
                  <button
                    key={task.id}
                    type="button"
                    className="session-flow-node press"
                    onClick={() => handleTaskActivate(task)}
                  >
                    {body}
                  </button>
                ) : (
                  <div key={task.id} className="session-flow-node">
                    {body}
                  </div>
                )
              })}
            </div>
          </div>
        </section>
      ) : null}

      {model.peers.length > 0 ? (
        <section className="session-flow-section" data-testid="session-flow-peers">
          <div className="session-flow-section-head">
            <Text className="details-section-title">{tr('Bot relations')}</Text>
            <Text size="caption" tone="tertiary" tabular>{model.peers.length}</Text>
          </div>
          <div className="session-flow-card">
            <div className="session-flow-peer-grid">
              {model.peers.map((peer) => {
                const interactive = Boolean(
                  (peer.conversationId && openConversation)
                  || (peer.botId && peer.kind !== 'conversation' && openBot)
                  || (peer.entryId && onJumpToMessage),
                )
                const content = (
                  <>
                    <div className="session-flow-node-track">
                      <WorkDot mark={peerMark(peer.status)} />
                    </div>
                    <div className="session-flow-node-body">
                      <div className="session-flow-node-top">
                        <Text size="body" weight="medium" tone="text" truncate grow>{peer.name}</Text>
                        <span className="session-flow-badge">
                          {peer.kind === 'group'
                            ? tr('Group chat')
                            : peer.direction === 'incoming'
                              ? tr('Incoming')
                              : peer.direction === 'outgoing'
                                ? tr('Outgoing')
                                : tr('Member')}
                        </span>
                      </div>
                      {peer.detail ? (
                        <Text size="caption" tone="secondary" truncate>{tr(peer.detail)}</Text>
                      ) : null}
                    </div>
                    {interactive ? <Icon name="chevron.right" size={10} color="var(--tertiary)" /> : null}
                  </>
                )
                return interactive ? (
                  <button
                    key={peer.id}
                    type="button"
                    className="session-flow-node press"
                    onClick={() => handlePeerActivate(peer)}
                  >
                    {content}
                  </button>
                ) : (
                  <div key={peer.id} className="session-flow-node">
                    {content}
                  </div>
                )
              })}
            </div>
          </div>
        </section>
      ) : null}

      {model.contexts.length > 0 ? (
        <section className="session-flow-section" data-testid="session-flow-context">
          <div className="session-flow-section-head">
            <Text className="details-section-title">{tr('Document context')}</Text>
            <Text size="caption" tone="tertiary" tabular>{model.contexts.length}</Text>
          </div>
          <div className="session-flow-card">
            <div className="session-flow-chain">
              {model.contexts.map((item) => {
                const interactive = Boolean(
                  (item.kind === 'artifact' && item.artifactId)
                  || openPreview
                  || (item.entryId && onJumpToMessage),
                )
                const content = (
                  <>
                    <div className="session-flow-node-track">
                      <Icon name={contextIcon(item.kind)} size={13} color="var(--secondary)" />
                    </div>
                    <div className="session-flow-node-body">
                      <div className="session-flow-node-top">
                        <Text size="body" weight="medium" tone="text" truncate grow>{item.title}</Text>
                        <span className={`session-flow-badge ${item.kind}`}>{contextRoleBadge(item, tr)}</span>
                      </div>
                      <Text size="caption" tone="secondary" truncate>{item.path}</Text>
                    </div>
                    {interactive ? <Icon name="arrow.up.right.square" size={12} color="var(--tertiary)" /> : null}
                  </>
                )
                return interactive ? (
                  <button
                    key={item.id}
                    type="button"
                    className="session-flow-node press"
                    title={item.kind === 'artifact' ? tr('Open artifact') : tr('Open in workbench')}
                    onClick={() => handleContextActivate(item)}
                  >
                    {content}
                  </button>
                ) : (
                  <div key={item.id} className="session-flow-node">
                    {content}
                  </div>
                )
              })}
            </div>
          </div>
        </section>
      ) : null}

      {model.turns.length > 0 ? (
        <section className="session-flow-section" data-testid="session-flow-steps">
          <div className="session-flow-section-head">
            <Text className="details-section-title">{tr('Execution steps')}</Text>
            <Text size="caption" tone="tertiary" tabular>{model.turns.length}</Text>
          </div>
          <div className="session-flow-card">
            <VStack gap={8} align="stretch">
              {model.turns.map((turn) => (
                <div key={turn.turn} className="session-flow-turn-card">
                  {onJumpToMessage ? (
                    <button
                      type="button"
                      className="session-flow-turn-head press"
                      title={tr('Jump to message')}
                      onClick={() => onJumpToMessage(turn.entryId)}
                    >
                      {turn.running ? <ThinkingOrb size={13} color="var(--secondary)" /> : <WorkDot mark="done" />}
                      <Text size="callout" weight="semibold" tone="text" truncate grow>{turn.prompt}</Text>
                      {turn.speaker ? <span className="session-flow-badge">{turn.speaker}</span> : null}
                      <Text size="caption2" tone="tertiary" tabular>{`#${turn.turn}`}</Text>
                    </button>
                  ) : (
                    <div className="session-flow-turn-head">
                      {turn.running ? <ThinkingOrb size={13} color="var(--secondary)" /> : <WorkDot mark="done" />}
                      <Text size="callout" weight="semibold" tone="text" truncate grow>{turn.prompt}</Text>
                      {turn.speaker ? <span className="session-flow-badge">{turn.speaker}</span> : null}
                      <Text size="caption2" tone="tertiary" tabular>{`#${turn.turn}`}</Text>
                    </div>
                  )}

                  {turn.planItems.length > 0 ? (
                    <div className="session-flow-plan-list">
                      {turn.planItems.map((item, idx) => (
                        <div key={`${turn.turn}-plan-${idx}`} className="session-flow-plan-item">
                          <WorkDot mark={item.status === 'completed' ? 'done' : item.status === 'in_progress' ? 'live' : 'waiting'} />
                          <Text size="caption" tone="text" truncate grow>{item.content}</Text>
                        </div>
                      ))}
                    </div>
                  ) : null}

                  {turn.steps.length > 0 ? (
                    <div className="session-flow-steps">
                      {turn.steps.map((step) => {
                        const stepStyle = { '--flow-depth': step.depth } as CSSProperties
                        const rowBody = (
                          <>
                            <WorkDot mark={stepMark(step.status)} />
                            <Text size="caption" tone="text" truncate grow>{step.label}</Text>
                            {step.subagentKind ? (
                              <span className="session-flow-badge">{`${tr('Subagent')}: ${step.subagentKind}`}</span>
                            ) : null}
                            {step.tokens !== null ? (
                              <Text size="caption2" tone="tertiary" tabular>{compactCount(step.tokens)}</Text>
                            ) : null}
                            {step.durationMs !== null ? (
                              <Text size="caption2" tone="tertiary" tabular>{formatDurationMs(step.durationMs)}</Text>
                            ) : null}
                            <Spacer />
                          </>
                        )
                        return onJumpToMessage || (step.filePath && openPreview) ? (
                          <button
                            key={step.id}
                            type="button"
                            className="session-flow-step-row press"
                            style={stepStyle}
                            onClick={() => {
                              if (step.filePath && openPreview) openPreview(step.filePath)
                              else onJumpToMessage?.(step.entryId)
                            }}
                          >
                            {rowBody}
                          </button>
                        ) : (
                          <div key={step.id} className="session-flow-step-row" style={stepStyle}>
                            {rowBody}
                          </div>
                        )
                      })}
                    </div>
                  ) : null}
                </div>
              ))}
            </VStack>
          </div>
        </section>
      ) : null}
    </div>
  )
}
