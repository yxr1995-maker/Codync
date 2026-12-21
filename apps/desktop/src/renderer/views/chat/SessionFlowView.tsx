import { useEffect, useMemo, useState, type CSSProperties } from 'react'
import { parseKanbanBoard, type KanbanBoard } from '@shared/group-kanban'
import { isGroup, type Bot } from '@shared/models'
import { compactCount } from '@shared/compact-count'
import { BotAvatar } from '../../components/Avatar'
import { CardSection, ProgressBar, SegmentedChoice, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer } from '../../components/Stack'
import { Text } from '../../components/Text'
import { ThinkingOrb } from '../../components/ThinkingOrb'
import { botAccentClass, botAccentStyle } from '../../lib/bot-theme'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { useWorkProcess } from '../../store/work-process'
import { WORK_MARK, WorkDot, type WorkMark } from './WorkMark'
import { contextLine, type WorkTask } from '@shared/work'
import {
  buildSessionFlow,
  matchesSessionFilter,
  type SessionFlowDocumentNode,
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

function documentIcon(kind: SessionFlowDocumentNode['kind']): string {
  if (kind === 'artifact') return 'chart.bar.doc.horizontal'
  if (kind === 'template') return 'lock'
  return 'doc.text'
}

function documentBadge(kind: SessionFlowDocumentNode['kind'], tr: (s: string) => string): string {
  if (kind === 'artifact') return tr('Artifacts')
  if (kind === 'template') return tr('Locked template')
  return tr('Files')
}

function formatDurationMs(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000))
  return s < 60 ? `${s}s` : `${Math.round(s / 60)}m`
}

function stepKindIcon(step: SessionFlowStepNode): string {
  if (step.kind === 'thought') return 'sparkles'
  if (step.kind === 'plan') return 'checklist'
  if (step.kind === 'narration') return 'text.bubble'
  if (step.toolKind === 'execute' || step.toolKind === 'bash') return 'terminal'
  if (step.toolKind === 'edit' || step.toolKind === 'write') return 'pencil'
  if (step.toolKind === 'read' || step.toolKind === 'search') return 'doc.text.magnifyingglass'
  return 'wrench.and.screwdriver'
}

function summaryStatusWord(status: 'working' | 'needsYou' | 'failed' | 'idle'): string {
  switch (status) {
    case 'working':
      return 'Working'
    case 'needsYou':
      return 'Needs you'
    case 'failed':
      return 'Failed'
    default:
      return 'Idle'
  }
}

export function SessionFlowView({
  bot,
  thread,
  openThread,
  openCard,
  openConversation,
  openBot,
  openArtifact,
  openPreview,
  onJumpToMessage,
}: {
  bot: Bot
  thread?: WorkTask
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
  // Bot snapshots arrive at stream speed; this map changes once per frame instead of on every store notification.
  const allBots = useWorkProcess(store.process)
  const [filter, setFilter] = useState<SessionFlowFilter>('all')
  const [expandedSteps, setExpandedSteps] = useState<ReadonlySet<string>>(() => new Set())
  const [expandedTasks, setExpandedTasks] = useState<ReadonlySet<string>>(() => new Set())
  const [showRoutines, setShowRoutines] = useState(false)
  const [showAllTurns, setShowAllTurns] = useState(false)
  const [kanban, setKanban] = useState<KanbanBoard | null>(null)
  const group = isGroup(bot)

  const toggleStepExpanded = (id: string) => {
    setExpandedSteps((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const toggleTaskExpanded = (id: string) => {
    setExpandedTasks((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  useEffect(() => {
    setFilter('all')
    setExpandedSteps(new Set())
    setExpandedTasks(new Set())
    setShowRoutines(false)
    setShowAllTurns(false)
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

  const entries = thread?.thread ? store.threadEntriesOf(thread.thread) : store.allEntries(bot.id)
  const members = useMemo(() => (group ? store.members(bot) : []), [bot, group, store])
  const conversations = useMemo(
    () => (group ? [] : store.conversations.filter((c) => c.members.includes(bot.id))),
    [bot.id, group, store.conversations],
  )
  const model = useMemo(
    () =>
      buildSessionFlow({
        bot,
        entries,
        conversations,
        members,
        allBots,
        artifacts: store.artifacts.byId,
        kanban,
        maxTurns: showAllTurns ? 48 : undefined,
        session: group ? undefined : { taskId: thread?.id },
      }),
    [bot, conversations, entries, group, kanban, members, showAllTurns, store.artifacts.byId, allBots, thread?.id],
  )

  const filteredTasks = useMemo(
    () => model.tasks.filter((task) => matchesSessionFilter(task.status, filter)),
    [filter, model.tasks],
  )
  const mainTasks = filteredTasks.filter((task) => task.sourceKind !== 'routine')
  const routineTasks = filteredTasks.filter((task) => task.sourceKind === 'routine')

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

  const handleDocumentActivate = (item: SessionFlowDocumentNode) => {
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

  const renderTask = (task: SessionFlowTaskNode) => {
    const interactive = Boolean(
      (task.hasThread && task.taskId)
      || (task.needsCard && task.taskId)
      || (task.entryId && onJumpToMessage)
      || (task.botId !== bot.id && openBot),
    )
    const hasDetails = task.documents.length > 0 || Boolean(task.folderLabel) || task.context !== null
    const detailsOpen = expandedTasks.has(task.id)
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
            {task.botName ? (
              <span
                className={botAccentClass(task.botColor, 'session-flow-badge session-flow-bot-pill bot-accent-ink')}
                style={botAccentStyle(task.botColor)}
              >
                {task.botName}
              </span>
            ) : null}
            {task.sourceKind === 'routine' ? (
              <span className="session-flow-badge">{tr('Routine')}</span>
            ) : task.sourceKind === 'kanban' ? (
              <span className="session-flow-badge">{tr('Kanban')}</span>
            ) : task.sourceLabel && task.sourceLabel !== task.botName ? (
              <span className="session-flow-badge">{task.sourceLabel}</span>
            ) : null}
            {task.context && task.contextPercent !== null ? (
              <span className="session-flow-context" title={contextLine(task.context, tr)}>
                {`${tr('Context')} ${task.contextPercent}%`}
              </span>
            ) : null}
          </div>
        </div>
        {!hasDetails && interactive ? <Icon name="chevron.right" size={10} color="var(--tertiary)" /> : null}
      </>
    )
    return (
      <div key={task.id} className="session-flow-task-wrap">
        <div className="session-flow-task-row">
          {interactive ? (
            <button
              type="button"
              className="session-flow-node press"
              onClick={() => handleTaskActivate(task)}
            >
              {body}
            </button>
          ) : (
            <div className="session-flow-node">{body}</div>
          )}
          {hasDetails ? (
            <button
              type="button"
              className="session-flow-task-toggle press"
              title={tr('Details')}
              aria-label={tr('Details')}
              aria-expanded={detailsOpen}
              onClick={() => toggleTaskExpanded(task.id)}
            >
              <Icon name={detailsOpen ? 'chevron.down' : 'chevron.right'} size={10} color="var(--tertiary)" />
            </button>
          ) : null}
        </div>
        {detailsOpen && hasDetails ? (
          <div className="session-flow-task-detail" data-testid="session-flow-task-detail">
            {task.folderLabel ? (
              <div className="session-flow-task-folder">
                <Icon name="folder" size={11} color="var(--secondary)" />
                <Text size="caption" tone="secondary" truncate>{task.folderLabel}</Text>
              </div>
            ) : null}
            {task.context ? (
              <Text size="caption" tone="secondary" className="session-flow-context-line">
                {contextLine(task.context, tr)}
              </Text>
            ) : null}
            {task.documents.length > 0 ? (
              <div className="session-flow-task-docs">
                {task.documents.map((doc) => {
                  const docInteractive = Boolean(
                    (doc.kind === 'artifact' && doc.artifactId) || openPreview || (doc.entryId && onJumpToMessage),
                  )
                  const docContent = (
                    <>
                      <Icon name={documentIcon(doc.kind)} size={12} color="var(--secondary)" />
                      <Text size="caption" weight="medium" tone="text" truncate grow>{doc.title}</Text>
                      <span className="session-flow-badge">{documentBadge(doc.kind, tr)}</span>
                    </>
                  )
                  return docInteractive ? (
                    <button
                      key={doc.id}
                      type="button"
                      className="session-flow-task-doc press"
                      title={doc.kind === 'artifact' ? tr('Open artifact') : tr('Open in workbench')}
                      onClick={() => handleDocumentActivate(doc)}
                    >
                      {docContent}
                    </button>
                  ) : (
                    <div key={doc.id} className="session-flow-task-doc">{docContent}</div>
                  )
                })}
              </div>
            ) : null}
          </div>
        ) : null}
      </div>
    )
  }

  const { summary } = model
  const empty =
    model.tasks.length === 0
    && model.peers.length === 0
    && model.turns.length === 0

  return (
    <div className="session-flow" data-testid="session-flow-view">
      <div className="session-flow-summary">
        <div className="session-flow-summary-head">
          <HStack gap={8} align="center">
            <Icon name="checklist" size={14} color="var(--secondary)" />
            <Text size="body" weight="semibold" tone="text">{tr('Tasks')}</Text>
            <span className={`session-flow-status-pill status-${summary.botStatus}`} data-testid="session-flow-bot-status">
              {summary.botStatus === 'working' ? (
                <ThinkingOrb size={12} color="var(--secondary)" />
              ) : summary.botStatus === 'needsYou' ? (
                <ThinkingOrb state="listening" size={12} color="var(--warning)" />
              ) : (
                <WorkDot mark={summary.botStatus === 'failed' ? 'failed' : 'waiting'} />
              )}
              <span>{tr(summaryStatusWord(summary.botStatus))}</span>
            </span>
          </HStack>
          <HStack gap={8} align="center">
            {summary.totalTokens > 0 ? (
              <Text size="caption2" tone="tertiary" tabular>{compactCount(summary.totalTokens)}</Text>
            ) : null}
            {summary.totalDurationMs > 0 ? (
              <Text size="caption2" tone="tertiary" tabular>{formatDurationMs(summary.totalDurationMs)}</Text>
            ) : null}
            {summary.progressPercent !== null ? (
              <Text size="caption" tone="secondary" tabular>
                {`${tr('Progress')} ${summary.progressPercent}%`}
              </Text>
            ) : null}
          </HStack>
        </div>
        {summary.botActivity && summary.botStatus !== 'idle' ? (
          <Text size="caption" tone={summary.botStatus === 'needsYou' ? 'attention' : 'secondary'} truncate>
            {tr(summary.botActivity)}
          </Text>
        ) : null}

        <div className="session-flow-stats">
          <div className="session-flow-stat" data-testid="session-flow-stat-active">
            <Text size="caption2" tone="tertiary">{tr('Active')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.activeCount}</Text>
          </div>
          <div className="session-flow-stat" data-testid="session-flow-stat-needsYou">
            <Text size="caption2" tone="tertiary">{tr('Needs you')}</Text>
            <Text size="headline" weight="semibold" tone={summary.needsYouCount > 0 ? 'attention' : 'text'} tabular>
              {summary.needsYouCount}
            </Text>
          </div>
          <div className="session-flow-stat" data-testid="session-flow-stat-failed">
            <Text size="caption2" tone="tertiary">{tr('Failed')}</Text>
            <Text size="headline" weight="semibold" tone={summary.failedCount > 0 ? 'danger' : 'text'} tabular>
              {summary.failedCount}
            </Text>
          </div>
          <div className="session-flow-stat" data-testid="session-flow-stat-stopped">
            <Text size="caption2" tone="tertiary">{tr('Stopped')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.stoppedCount}</Text>
          </div>
          <div className="session-flow-stat" data-testid="session-flow-stat-done">
            <Text size="caption2" tone="tertiary">{tr('Done')}</Text>
            <Text size="headline" weight="semibold" tone="text" tabular>{summary.doneCount}</Text>
          </div>
        </div>

        {summary.progressPercent !== null ? (
          <ProgressBar value={summary.progressPercent / 100} label={tr('Progress')} />
        ) : null}

        {summary.groupGoal ? (
          <div className="session-flow-goal">
            <Icon name="checklist" size={12} color="var(--secondary)" />
            <ValueRow label={tr('Group goal')}>
              <Text size="caption" tone="text" lines={2}>{summary.groupGoal}</Text>
            </ValueRow>
          </div>
        ) : null}

        {model.tasks.length > 0 ? (
          <div className="session-flow-filters">
            <SegmentedChoice
              selection={filter}
              options={[
                { id: 'all', label: 'All' },
                { id: 'active', label: 'Active' },
                { id: 'needsYou', label: 'Needs you' },
                { id: 'failed', label: 'Failed' },
                { id: 'stopped', label: 'Stopped' },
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
        <div data-testid="session-flow-tasks">
          <CardSection
            title={tr('Tasks')}
            accessory={<Text size="caption" tone="tertiary" tabular>{filteredTasks.length}</Text>}
          >
            {mainTasks.map(renderTask)}
            {routineTasks.length > 0 ? (
              <div className="session-flow-routines">
                <button
                  type="button"
                  className="session-flow-routine-toggle press"
                  aria-expanded={showRoutines}
                  onClick={() => setShowRoutines((prev) => !prev)}
                >
                  <Icon name={showRoutines ? 'chevron.down' : 'chevron.right'} size={10} color="var(--tertiary)" />
                  <Text size="caption" weight="medium" tone="secondary" grow>
                    {`${tr('Routine')} (${routineTasks.length})`}
                  </Text>
                </button>
                {showRoutines ? routineTasks.map(renderTask) : null}
              </div>
            ) : null}
          </CardSection>
        </div>
      ) : null}


      {model.peers.length > 0 ? (
        <div data-testid="session-flow-peers">
          <CardSection
            title="Bot relations"
            accessory={<Text size="caption" tone="tertiary" tabular>{model.peers.length}</Text>}
          >
            {model.peers.map((peer) => {
              const peerBot = peer.botId ? allBots.get(peer.botId) : undefined
              const interactive = Boolean(
                (peer.conversationId && openConversation)
                || (peer.botId && peer.kind !== 'conversation' && openBot)
                || (peer.entryId && onJumpToMessage),
              )
              const content = (
                <>
                  <div className="session-flow-node-track">
                    {peerBot && peer.kind !== 'group' ? (
                      <BotAvatar bot={peerBot} size={18} animated={false} />
                    ) : (
                      <WorkDot mark={peerMark(peer.status)} />
                    )}
                  </div>
                  <div className="session-flow-node-body">
                    <div className="session-flow-node-top">
                      <WorkDot mark={peerMark(peer.status)} />
                      <Text
                        size="body"
                        weight="medium"
                        tone="text"
                        className={peer.botColor ? 'bot-accent-ink' : undefined}
                        truncate
                        grow
                      >
                        {peer.name}
                      </Text>
                      {peer.activeTaskCount > 0 ? (
                        <span className="session-flow-badge">{peer.activeTaskCount}</span>
                      ) : null}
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
                      <Text size="caption" tone={peer.status === 'needsYou' ? 'attention' : 'secondary'} truncate>{tr(peer.detail)}</Text>
                    ) : null}
                  </div>
                  {interactive ? <Icon name="chevron.right" size={10} color="var(--tertiary)" /> : null}
                </>
              )
              return interactive ? (
                <button
                  key={peer.id}
                  type="button"
                  className={botAccentClass(peer.botColor, 'session-flow-node press')}
                  style={botAccentStyle(peer.botColor)}
                  onClick={() => handlePeerActivate(peer)}
                >
                  {content}
                </button>
              ) : (
                <div
                  key={peer.id}
                  className={botAccentClass(peer.botColor, 'session-flow-node')}
                  style={botAccentStyle(peer.botColor)}
                >
                  {content}
                </div>
              )
            })}
          </CardSection>
        </div>
      ) : null}

      {model.turns.length > 0 ? (
        <div data-testid="session-flow-steps">
          <CardSection
            title="Execution steps"
            accessory={(
              <HStack gap={8} align="center">
                <Text size="caption" tone="tertiary" tabular>{`${model.turns.length}/${summary.totalTurns}`}</Text>
                {summary.totalTurns > model.turns.length || showAllTurns ? (
                  <button
                    type="button"
                    className="session-flow-badge press"
                    onClick={() => setShowAllTurns((prev) => !prev)}
                  >
                    {tr(showAllTurns ? 'Show less' : 'Show more')}
                  </button>
                ) : null}
              </HStack>
            )}
          >
            {model.turns.map((turn) => {
              const speakerBot = turn.speakerBotId ? allBots.get(turn.speakerBotId) : undefined
              return (
                <div
                  key={turn.turn}
                  className={botAccentClass(turn.speakerColor, 'session-flow-turn-card')}
                  style={botAccentStyle(turn.speakerColor)}
                  data-testid="session-flow-turn-card"
                >
                  {onJumpToMessage ? (
                    <button
                      type="button"
                      className="session-flow-turn-head press"
                      title={tr('Jump to message')}
                      onClick={() => onJumpToMessage(turn.entryId)}
                    >
                      {turn.running ? <ThinkingOrb size={13} color="var(--secondary)" /> : <WorkDot mark="done" />}
                      <Text size="callout" weight="semibold" tone="text" truncate grow>{turn.prompt}</Text>
                      {speakerBot ? (
                        <span className="session-flow-bot-pill bot-accent-ink">
                          <BotAvatar bot={speakerBot} size={14} animated={false} />
                          <span>{speakerBot.name}</span>
                        </span>
                      ) : turn.speaker ? (
                        <span className="session-flow-badge bot-accent-ink">{turn.speaker}</span>
                      ) : null}
                      {turn.tokens !== null ? (
                        <Text size="caption2" tone="tertiary" tabular>{compactCount(turn.tokens)}</Text>
                      ) : null}
                      {turn.durationMs !== null ? (
                        <Text size="caption2" tone="tertiary" tabular>{formatDurationMs(turn.durationMs)}</Text>
                      ) : null}
                      <Text size="caption2" tone="tertiary" tabular>{`#${turn.turn}`}</Text>
                    </button>
                  ) : (
                    <div className="session-flow-turn-head">
                      {turn.running ? <ThinkingOrb size={13} color="var(--secondary)" /> : <WorkDot mark="done" />}
                      <Text size="callout" weight="semibold" tone="text" truncate grow>{turn.prompt}</Text>
                      {speakerBot ? (
                        <span className="session-flow-bot-pill bot-accent-ink">
                          <BotAvatar bot={speakerBot} size={14} animated={false} />
                          <span>{speakerBot.name}</span>
                        </span>
                      ) : turn.speaker ? (
                        <span className="session-flow-badge bot-accent-ink">{turn.speaker}</span>
                      ) : null}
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
                        const isExpanded = expandedSteps.has(step.id)
                        const hasInspector = Boolean(step.detailText || step.subagentModel || step.toolUses !== null)
                        const rowBody = (
                          <div className="session-flow-step-main">
                            <WorkDot mark={stepMark(step.status)} />
                            <Icon name={stepKindIcon(step)} size={11} color="var(--secondary)" />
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
                            {hasInspector ? (
                              <Icon name={isExpanded ? 'chevron.down' : 'chevron.right'} size={9} color="var(--tertiary)" />
                            ) : <Spacer />}
                          </div>
                        )
                        return (
                          <div key={step.id} className="session-flow-step-wrap" style={stepStyle}>
                            {onJumpToMessage || (step.filePath && openPreview) || hasInspector ? (
                              <button
                                type="button"
                                className="session-flow-step-row press"
                                onClick={() => {
                                  if (step.filePath && openPreview) {
                                    openPreview(step.filePath)
                                  } else if (hasInspector) {
                                    toggleStepExpanded(step.id)
                                  } else {
                                    onJumpToMessage?.(step.entryId)
                                  }
                                }}
                              >
                                {rowBody}
                              </button>
                            ) : (
                              <div className="session-flow-step-row">
                                {rowBody}
                              </div>
                            )}
                            {isExpanded && hasInspector ? (
                              <div className="session-flow-step-inspector">
                                {step.subagentModel || step.toolUses !== null ? (
                                  <div className="session-flow-meta-row">
                                    {step.subagentModel ? <span className="session-flow-badge">{step.subagentModel}</span> : null}
                                    {step.toolUses !== null ? <span className="session-flow-badge">{`${step.toolUses} calls`}</span> : null}
                                    {step.background ? <span className="session-flow-badge">background</span> : null}
                                  </div>
                                ) : null}
                                {step.detailText ? (
                                  <Text size="caption" tone="secondary" className="session-flow-step-detail">
                                    {step.detailText}
                                  </Text>
                                ) : null}
                              </div>
                            ) : null}
                          </div>
                        )
                      })}
                    </div>
                  ) : null}

                  {turn.handoffs.length > 0 ? (
                    <div className="session-flow-handoffs">
                      {turn.handoffs.map((h) => {
                        const linkedBot = allBots.get(h.id)
                        return (
                          <button
                            key={`${turn.turn}-${h.entryId}`}
                            type="button"
                            className={botAccentClass(h.color, 'session-flow-handoff press')}
                            style={botAccentStyle(h.color)}
                            onClick={() => (onJumpToMessage ? onJumpToMessage(h.entryId) : openBot?.(h.id))}
                          >
                            <WorkDot mark={peerMark(h.status)} />
                            <Text size="caption2" tone="secondary">{tr(h.incoming ? 'Message from' : 'Messaged')}</Text>
                            {linkedBot ? <BotAvatar bot={linkedBot} size={13} animated={false} /> : null}
                            <Text size="caption2" weight="semibold" className="bot-accent-ink">{h.name}</Text>
                          </button>
                        )
                      })}
                    </div>
                  ) : null}

                  {turn.replyPreview ? (
                    <div className="session-flow-reply-preview">
                      <Text size="caption" tone="text" lines={2}>{turn.replyPreview}</Text>
                    </div>
                  ) : null}
                </div>
              )
            })}
          </CardSection>
        </div>
      ) : null}
    </div>
  )
}
