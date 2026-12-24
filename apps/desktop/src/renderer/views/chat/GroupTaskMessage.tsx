import { useContext, useState } from 'react'
import type { GroupTask } from '@shared/group-task'
import { groupTaskLines, groupTaskTarget } from '@shared/group-task'
import { Reveal } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { OpenBot, OpenThread } from '../NavRail'
import { MarkdownText } from './Markdown'
import { analytics } from '../../store/analytics'
import { groupTaskFoldHead, type GroupTaskFold } from './chat-items'
import { GroupLiveHeader } from './WorkingIndicator'

/** A member's message in a group about a task it started there (`data.groupTask`): how the task stands, which opens
 * its thread (the member's chat once the task left its box), and the thread's summary under it. */
export function GroupTaskMessage({ task, compact = false }: { task: GroupTask; compact?: boolean }) {
  const tr = useTr()
  const store = useStore()
  const openThread = useContext(OpenThread)
  const openBot = useContext(OpenBot)
  const { head, summary } = groupTaskLines(task, tr)
  const member = store.bots.get(task.bot)
  const ref = { computerId: store.computer.id, botId: task.bot }
  const target = groupTaskTarget(task, member?.work)
  const go = target === 'thread' && openThread ? () => openThread(ref, task.task) : target && openBot ? () => openBot(ref) : undefined
  const open = go && (() => {
    analytics.track({ event: 'group_task_opened', found: target === 'thread' })
    go()
  })
  const line = (
    <HStack gap={6} align="baseline" className="group-task-line-content">
      <Icon name="checklist" size={11} color={task.status === 'failed' ? 'var(--danger)' : 'var(--secondary)'} />
      <Text size="footnote" tone="secondary" weight="medium">{head}</Text>
    </HStack>
  )
  return (
    <>
      {open ? <button className={compact ? 'group-task-line compact' : 'group-task-line'} onClick={open}>{line}</button> : line}
      {summary ? <MarkdownText text={summary} findable /> : null}
    </>
  )
}

/** Consecutive groupTask lifecycle lines from one bot: a compact counted summary that unfolds into compact details. */
export function GroupTaskFoldRow({ fold }: { fold: GroupTaskFold }) {
  const tr = useTr()
  const [expanded, setExpanded] = useState(false)
  const head = groupTaskFoldHead(fold, tr)
  return (
    <div className={`group-task-fold${fold.failed > 0 ? ' has-failure' : ''}`}>
      {fold.groupStart ? <GroupLiveHeader botId={fold.bot} /> : null}
      <button className="group-task-fold-summary" onClick={() => setExpanded((open) => !open)} aria-expanded={expanded} title={tr(expanded ? 'Hide task events' : 'Show task events')}>
        <Text size="footnote" tone={fold.failed > 0 ? 'danger' : 'secondary'} weight="medium">{head}</Text>
        <span className={`disclosure-chevron${expanded ? ' open' : ''}`}>
          <Icon name="chevron.right" size={10} weight="semibold" />
        </span>
      </button>
      <Reveal show={expanded}>
        <div className="group-task-fold-details">
          {fold.entries.map((event) => <GroupTaskMessage key={event.id} task={event.task} compact />)}
        </div>
      </Reveal>
    </div>
  )
}
