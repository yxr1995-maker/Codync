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
import { AuthorLabel } from './ChatRows'
import { useStore } from '../../store/context'
import { botAccentClass, botAccentStyle } from '../../lib/bot-theme'
import { activitySteps, groupSpeaker, speakerBody } from './group-speaker'

/** The bot's current activity and elapsed time; with thinking details on (Settings), a click unfolds the turn's steps. */
export function WorkingIndicator({ bot, steps, scope }: { bot: Bot; steps: Entry[]; scope?: ActivityScope | null }) {
  const tr = useTr()
  const [details] = usePref(prefs.thinkingDetails)
  const waiting = needsYou(bot)
  const [expanded, setExpanded] = useState(false)
  const open = details && expanded
  if (bot.kind === 'group' && bot.activities !== null && bot.activities !== undefined) {
    return <GroupActivities activities={bot.activities} scope={scope ?? { groupId: bot.id }} steps={steps} />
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
function GroupActivities({ activities, scope, steps }: { activities: readonly GroupActivity[]; scope: ActivityScope; steps: Entry[] }) {
  const tr = useTr()
  const store = useStore()
  const state = useActivityPresentation(activities, scope)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const last = store.allEntries(scope.groupId).filter((entry) => entry.kind === 'agent' || entry.kind === 'user' || entry.kind === 'notice').at(-1)
  return (
    <VStack align="flex-start" gap={6} className="agent-inset">
      {state.shown.map((item, index) => {
        const waiting = item.status === 'needsYou'
        const open = expanded[item.id] === true
        const member = store.bots.get(item.botId) ?? store.remoteMember(item.botId)?.bot
        const previous = index > 0 ? state.shown[index - 1]!.botId : groupSpeaker(last)
        const activityName = store.authorName(item.botId, member?.name)
        return (
          <VStack key={item.id} gap={4} align="flex-start" className="group-live-row">
          {previous !== item.botId ? <GroupLiveHeader botId={item.botId} name={member?.name} /> : null}
          <div className={`${botAccentClass(member, 'working group-live-bubble')}${open ? ' expanded' : ''}`} style={botAccentStyle(member)} data-group-live-bubble="true">
          <button className="working-toggle" onClick={() => setExpanded((value) => ({ ...value, [item.id]: !open }))} aria-expanded={open} title={tr(open ? 'Hide steps' : 'Show steps')}>
          <HStack as="span" gap={8} className="working-status">
            {item.status === 'queued' ? <Icon name="desktopcomputer" size={16} /> : (
              <ThinkingOrb state={waiting ? 'listening' : 'working'} size={16} color={waiting ? 'var(--warning)' : 'var(--secondary)'} />
            )}
            <Text size="subheadline" tone={waiting ? 'attention' : 'secondary'} truncate grow>
              {item.status === 'queued' ? `${tr('Queued')} · ` : ''}{speakerBody(item.activity || item.title || 'Working…', activityName, tr)}
            </Text>
            {item.startedAt ? <Timer since={item.startedAt} /> : null}
            <span className={`disclosure-chevron${open ? ' open' : ''}`}>
              <Icon name="chevron.right" size={10} weight="semibold" />
            </span>
          </HStack>
          </button>
          <Reveal show={open}><WorkingSteps steps={activitySteps(steps, item)} /></Reveal>
          </div>
          </VStack>
        )
      })}
    </VStack>
  )
}

/** The live bubble's own avatar + name header: one header per run of the same bot's live rows. */
export function GroupLiveHeader({ botId, name }: { botId: string; name?: string }) {
  return <div className="group-live-header" data-group-live-header={botId}><AuthorLabel botId={botId} name={name} /></div>
}

/** One timer per visible group: deadlines are absolute, so a render delay can't restart an 800 ms hold. */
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
