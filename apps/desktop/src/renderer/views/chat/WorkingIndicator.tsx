import { useEffect, useMemo, useRef, useState } from 'react'
import { needsYou, type Bot, type Entry, type GroupActivity } from '@shared/models'
import { Reveal } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { ThinkingOrb } from '../../components/ThinkingOrb'
import { prefs, usePref } from '../../lib/prefs'
import { useTr } from '../../lib/use-language'
import { useFollowEnd } from './follow-end'
import { Nested, TraceRow } from './TraceView'
import { nestedSteps } from './trace-turns'
import { advancePresentation, applySnapshot, emptyPresentation, nextWake, scopeActivities, type ActivityPresentation, type ActivityScope } from './activity-presentation'

/** The bot's current activity and elapsed time; with thinking details on (Settings), a click unfolds the turn's steps. */
export function WorkingIndicator({ bot, steps, scope }: { bot: Bot; steps: Entry[]; scope?: ActivityScope | null }) {
  const tr = useTr()
  const [details] = usePref(prefs.thinkingDetails)
  const waiting = needsYou(bot)
  const [expanded, setExpanded] = useState(false)
  const open = details && expanded
  if (bot.kind === 'group' && bot.activities !== null && bot.activities !== undefined) {
    return <GroupActivities activities={bot.activities} scope={scope ?? { groupId: bot.id }} />
  }
  const status = (
    <HStack as="span" gap={8} className="working-status">
      <ThinkingOrb state={waiting ? 'listening' : 'working'} size={16} color={waiting ? 'var(--warning)' : 'var(--secondary)'} />
      <Text size="subheadline" tone={waiting ? 'attention' : 'secondary'} truncate grow>{tr(bot.activity || 'Working…')}</Text>
      {bot.startedAt ? <Timer since={bot.startedAt} /> : null}
      {details ? (
        <span className={`disclosure-chevron${open ? ' open' : ''}`}>
          <Icon name="chevron.right" size={10} weight="semibold" />
        </span>
      ) : null}
    </HStack>
  )
  return (
    <VStack align="flex-start" className="agent-inset">
      <div className={open ? 'working expanded' : 'working'}>
        {details ? (
          <button className="working-toggle" onClick={() => setExpanded((x) => !x)} aria-expanded={open} title={tr(open ? 'Hide steps' : 'Show steps')}>
            {status}
          </button>
        ) : (
          status
        )}
        <Reveal show={open}>
          <WorkingSteps steps={steps} />
        </Reveal>
      </div>
    </VStack>
  )
}

/** Render the scoped Host snapshot. Each row has its stable id, and phrase/exit holds prevent flashes. */
function GroupActivities({ activities, scope }: { activities: readonly GroupActivity[]; scope: ActivityScope }) {
  const tr = useTr()
  const state = useActivityPresentation(activities, scope)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  return (
    <VStack align="flex-start" gap={6} className="agent-inset">
      {state.shown.map((item) => {
        const waiting = item.status === 'needsYou'
        const open = expanded[item.id] === true
        return (
          <div key={item.id} className={open ? 'working expanded' : 'working'}>
            <button className="working-toggle" onClick={() => setExpanded((value) => ({ ...value, [item.id]: !open }))} aria-expanded={open} title={tr(open ? 'Hide steps' : 'Show steps')}>
              <HStack as="span" gap={8} className="working-status">
                {item.status === 'queued' ? <Icon name="desktopcomputer" size={16} /> : (
                  <ThinkingOrb state={waiting ? 'listening' : 'working'} size={16} color={waiting ? 'var(--warning)' : 'var(--secondary)'} />
                )}
                <Text size="subheadline" tone={waiting ? 'attention' : 'secondary'} truncate grow>
                  {item.status === 'queued' ? `${tr('Queued')} · ` : ''}{tr(item.activity || item.title || 'Working…')}
                </Text>
                {item.startedAt ? <Timer since={item.startedAt} /> : null}
                <span className={`disclosure-chevron${open ? ' open' : ''}`}>
                  <Icon name="chevron.right" size={10} weight="semibold" />
                </span>
              </HStack>
            </button>
            <Reveal show={open}>
              <GroupActivitySteps item={item} />
            </Reveal>
          </div>
        )
      })}
    </VStack>
  )
}

function GroupActivitySteps({ item }: { item: GroupActivity }) {
  const tr = useTr()
  return (
    <div className="working-steps">
      <Text tone="tertiary">{tr(item.title || item.activity || 'Nothing yet.')}</Text>
    </div>
  )
}

function useActivityPresentation(snapshot: readonly GroupActivity[] | null, scope: ActivityScope): ActivityPresentation {
  const scoped = useMemo(() => scopeActivities(snapshot, scope), [
    snapshot,
    scope.groupId,
    scope.taskId,
    scope.memberId,
  ])
  const key = scoped === null ? 'legacy' : JSON.stringify(scoped.map((item) => [item.id, item.status, item.title, item.activity]))
  const [state, setState] = useState<ActivityPresentation>(emptyPresentation)
  const latest = useRef({ scoped, state, now: Date.now() })
  latest.current = { scoped, state, now: Date.now() }
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null
    const apply = () => {
      const next = applySnapshot(latest.current.scoped, latest.current.state, Date.now())
      latest.current.state = next
      if (next !== state) setState(next)
      const wake = nextWake(next)
      if (wake !== null) timer = setTimeout(() => {
        const advanced = advancePresentation(latest.current.state, Date.now())
        latest.current.state = advanced
        setState(advanced)
        apply()
      }, Math.max(0, wake - Date.now()))
    }
    apply()
    return () => { if (timer) clearTimeout(timer) }
  }, [key])
  return state
}

/** The turn's thinking, narration, tool calls and plan in a bounded box that follows new steps until the reader scrolls
 * up. A turn can have none yet: Claude's thinking text arrives as its thinking ends. */
function WorkingSteps({ steps }: { steps: Entry[] }) {
  const tr = useTr()
  const follow = useFollowEnd()
  return (
    <div ref={follow.ref} className="working-steps" onScroll={follow.onScroll}>
      <VStack gap={10}>
        {steps.length === 0 ? <Text tone="tertiary">{tr('Nothing yet.')}</Text> : null}
        {nestedSteps(steps).map(({ entry, depth }) => (
          <Nested key={entry.id} depth={depth}>
            <TraceRow entry={entry} unfolded />
          </Nested>
        ))}
      </VStack>
    </div>
  )
}

/** `Text(date, style: .timer)`: 0:42, 12:05, 1:02:33. `until` holds it at a time that has passed. */
export function Timer({ since, until }: { since: number; until?: number }) {
  const [now, setNow] = useState(Date.now())
  useEffect(() => {
    if (until !== undefined) return
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [until])
  const s = Math.max(0, Math.floor(((until ?? now) - since) / 1000))
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const sec = String(s % 60).padStart(2, '0')
  return <Text size="footnote" tone="tertiary" tabular>{h ? `${h}:${String(m).padStart(2, '0')}:${sec}` : `${m}:${sec}`}</Text>
}
