import { useEffect, useState, type ReactNode } from 'react'
import { useModels } from '../lib/observable'
import { BotAvatar } from '../components/Avatar'
import { Button, ChoicePicker, IconButton, Spinner, TabChoice } from '../components/Controls'
import { Icon } from '../components/Icon'
import { HStack, VStack } from '../components/Stack'
import { Text } from '../components/Text'
import { useTr } from '../lib/use-language'
import { refKey, type BotRef } from '../lib/bot-ref'
import type { RosterItem } from '../store/app-model'
import type { BotStore } from '../store/bot-store'
import { useScreenViewed } from '../store/analytics'
import { taskLine, workStatusWord } from '@shared/work'
import { Folding } from './ListSectionHeading'
import { TASK_BUCKETS, TASK_BUCKET_TITLES, filterTaskRecords, taskBotKey, workRecord, type TaskFilter, type TaskRecord } from './task-records'
import { useTaskRunDetail, useTaskRuns } from './use-task-runs'
import { runStatusLabel, runWhen } from './workflows/workflow'
import { canOpenWorkflows } from './workflows/pins'
import './tasks-page.css'

const initialFilter: TaskFilter = { query: '', bot: null, scope: 'all', view: 'all' }

/** Global run stream. Neither selecting a row nor opening its details starts/resumes a worker. */
export function TasksPage({ roster, stores, localId, external, children, closeExternal, openThread, newThread, openWorkflow }: {
  roster: RosterItem[]; stores: BotStore[]; localId: string | null
  external: boolean; children: ReactNode; closeExternal: () => void
  openThread: (ref: BotRef, taskId: string) => void; newThread: () => void
  openWorkflow: (computerId: string, workflowId?: string) => void
}) {
  const tr = useTr()
  useScreenViewed('all_work')
  useModels(stores)
  const [filter, setFilter] = useState<TaskFilter>(initialFilter)
  useEffect(() => { setFilter(initialFilter); select(null) }, [localId])
  const [selected, select] = useState<TaskRecord | null>(null)
  const [completedOpen, setCompletedOpen] = useState(false)
  const runs = useTaskRuns(stores)
  const records = [...roster.flatMap((of) => of.bot.work.map((t) => workRecord(of.ref.computerId, of.store.hostName, of.bot, t))), ...runs.records]
  const filtered = filterTaskRecords(records, filter, localId)
  const record = selected ? records.find((r) => r.key === selected.key) ?? null : null
  const owner = record ? stores.find((s) => s.computer.id === record.computerId) : undefined
  const detail = useTaskRunDetail(record, owner)
  const set = (patch: Partial<TaskFilter>) => { setFilter((f) => ({ ...f, ...patch })); select(null); closeExternal() }
  const pick = (r: TaskRecord) => { select(r); closeExternal() }
  const bots = roster.filter((of) => !of.bot.plain)
  const definitions = stores.filter(canOpenWorkflows).flatMap((s) => s.workflows.map((w) => ({ id: JSON.stringify([s.computer.id, w.id]), label: `${w.title} · ${s.hostName}` })))
  const workflowChoice = (value: string) => {
    const [computer, workflow] = JSON.parse(value) as [string, string]
    openWorkflow(computer, workflow)
  }
  return <div className="tasks-page" data-testid="global-tasks">
    <aside className="tasks-scope scroll-edges" aria-label={tr('Task scope')}>
      <Text as="h2" size="title2" weight="semibold">{tr('Tasks')}</Text>
      <label className="tasks-search"><Icon name="magnifyingglass" size={13} /><input aria-label={tr('Search tasks')} placeholder={tr('Search tasks')} value={filter.query} onChange={(e) => set({ query: e.target.value })} /></label>
      <ChoicePicker selection={filter.scope} options={[{ id: 'all', label: 'All computers' }, { id: 'local', label: 'This computer' }, { id: 'remote', label: 'Other computers' }]} onChange={(scope) => set({ scope })} />
      <VStack gap={4}>
        {([{ id: 'all', label: 'All tasks', icon: 'checklist' }, { id: 'decision', label: 'Needs you', icon: 'hand.raised' }, { id: 'review', label: 'Awaiting review', icon: 'doc.text.magnifyingglass' }, { id: 'active', label: 'In progress', icon: 'circle.dotted' }, { id: 'routine', label: 'Routine runs', icon: 'clock' }] as const).map((v) => <button key={v.id} className={`tasks-scope-row ${filter.view === v.id && !filter.bot ? 'selected' : ''}`} onClick={() => set({ view: v.id, bot: null })}><Icon name={v.icon} size={14} /><Text grow>{tr(v.label)}</Text><Text size="caption" tone="tertiary" tabular>{filterTaskRecords(records, { ...filter, query: '', bot: null, view: v.id }, localId).length}</Text></button>)}
      </VStack>
      {(['local', 'remote'] as const).map((place) => {
        const group = bots.filter((of) => place === 'local' ? of.ref.computerId === localId : of.ref.computerId !== localId)
        return group.length ? <VStack key={place} gap={4}><Text size="caption" tone="tertiary">{tr(place === 'local' ? 'This computer' : 'Other computers')}</Text>{group.map((of) => <button key={refKey(of.ref)} className={`tasks-scope-row ${filter.bot === taskBotKey(of.ref.computerId, of.bot.id) ? 'selected' : ''}`} onClick={() => set({ bot: taskBotKey(of.ref.computerId, of.bot.id), scope: 'all', view: 'all' })}><BotAvatar bot={of.bot} size={22} animated={false} /><VStack as="span" gap={1} grow shrink><Text truncate>{of.bot.name}</Text>{place === 'remote' ? <Text size="caption" tone="tertiary" truncate>{of.store.hostName}</Text> : null}</VStack></button>)}</VStack> : null
      })}
      <ChoicePicker selection="" options={[{ id: '', label: 'Workflow definitions' }, ...definitions]} onChange={(value) => { if (value) workflowChoice(value) }} />
      <IconButton title="New thread" icon="plus" size={28} onClick={newThread} />
      {stores.filter(canOpenWorkflows).map((s) => <IconButton key={s.computer.id} title={`${tr('New workflow')} · ${s.hostName}`} icon="flowchart" size={28} onClick={() => openWorkflow(s.computer.id)} />)}
    </aside>
    <div className={`tasks-main ${external ? 'tasks-external' : ''}`}>
      <HStack className="tasks-toolbar" gap={12}>
        {record || external ? <IconButton title="Back to tasks" icon="chevron.left" size={28} onClick={() => { select(null); closeExternal() }} /> : null}
        <Text size="title2" weight="semibold" grow>{tr(record ? 'Task details' : 'Tasks')}</Text>
        <IconButton title="Refresh tasks" icon="arrow.clockwise" size={28} disabled={runs.loading} onClick={() => { runs.refresh(); stores.forEach((s) => s.loadFirstOlderThreads()) }} />
      </HStack>
      {external ? <div className="tasks-external-content">{children}</div> : record ? <div className="tasks-content scroll-edges" data-testid="task-detail">
        <Text as="h2" size="title" weight="semibold">{record.title}</Text>
        <TaskMeta record={record} />
        <div className="tasks-group tasks-detail-section"><Text weight="semibold">{statusLabel(record, tr)}</Text><Text as="div" tone="secondary">{record.kind === 'work' ? taskLine(record.task, tr) : record.run.error || tr(runStatusLabel(record.status) || record.status)}</Text></div>
        {record.kind === 'work' ? <>
          {record.task.result ? <div className="tasks-group tasks-detail-section"><Text size="headline">{tr('Result')}</Text><Text as="div" className="tasks-result">{record.task.result}</Text></div> : null}
          {record.task.card ? <div className="tasks-group tasks-detail-section"><Text>{record.task.card.title || record.task.card.tool || tr('Needs you')}</Text><Text as="div" tone="secondary">{tr('Open the bot chat to answer its request.')}</Text></div> : null}
          {record.task.background.length ? <details className="tasks-group tasks-detail-section"><summary>{tr('Background work')}</summary>{record.task.background.map((b) => <Text as="div" key={b.id}>{b.name}{b.activity ? ` · ${b.activity}` : ''}</Text>)}</details> : null}
          <details className="tasks-group tasks-detail-section"><summary>{tr('Run information')}</summary><Text as="div" mono>{record.task.folder ?? record.task.worktree?.path ?? tr('No working folder')}</Text>{record.task.worktree ? <Text as="div">{record.task.worktree.branch}</Text> : null}<Text as="div" tone="secondary">{new Date(record.task.createdAt).toLocaleString()}</Text></details>
          {record.task.thread ? <Button kind="secondary" onClick={() => openThread({ computerId: record.computerId, botId: record.botId! }, record.task.id)}>Open existing thread</Button> : null}
        </> : <>
          <details className="tasks-group tasks-detail-section"><summary>{tr('Run information')}</summary><Text as="div" mono>{tr('Workflow')} · #{record.run.number}{record.taskId ? ` · ${record.taskId}` : ''}</Text><Text as="div" tone="secondary">{new Date(record.run.startedAt).toLocaleString()}</Text></details>
          {detail.error ? <Text tone="danger" role="alert">{detail.error}</Text> : !detail.run ? <Spinner /> : <>
            {detail.run.output ? <div className="tasks-group tasks-detail-section"><Text size="headline">{tr('Output')}</Text><Text as="div" className="tasks-result">{detail.run.output}</Text></div> : null}
            <details className="tasks-group tasks-detail-section"><summary>{tr('Steps')} · {detail.run.steps.length}</summary>{detail.run.steps.map((s) => <VStack key={s.id} gap={4} className="tasks-step"><Text weight="medium">{s.title || s.kind}</Text><Text tone="secondary">{tr(runStatusLabel(s.status) || s.status)}</Text>{s.error ? <Text tone="danger">{s.error}</Text> : null}<details><summary>{tr('Input / output')}</summary><Text as="div" className="tasks-result">{s.input}</Text><Text as="div" className="tasks-result">{s.output}</Text></details></VStack>)}</details>
          </>}
          <Button kind="secondary" onClick={() => openWorkflow(record.computerId, record.workflowId)}>Open workflow</Button>
        </>}
      </div> : <div className="tasks-content scroll-edges">
        <TabChoice label="Tasks" selection={filter.view} options={[{ id: 'all', label: 'All' }, { id: 'decision', label: 'Needs you' }, { id: 'review', label: 'Awaiting review' }, { id: 'active', label: 'In progress' }, { id: 'routine', label: 'Routine runs' }]} onChange={(view) => set({ view })} />
        <div className="tasks-compact-filter"><input className="tasks-mobile-search" aria-label={tr('Search tasks')} placeholder={tr('Search tasks')} value={filter.query} onChange={(e) => set({ query: e.target.value })} /></div>
        {runs.loading ? <HStack gap={8} role="status"><Spinner /><Text tone="secondary">{tr('Loading runs…')}</Text></HStack> : null}
        {runs.errors.map((error) => <Text key={error} as="div" tone="danger" role="alert">{error}</Text>)}
        {TASK_BUCKETS.map((bucket) => {
          const rows = filtered.filter((r) => r.bucket === bucket)
          if (!rows.length) return null
          const folded = bucket === 'done' && !completedOpen
          return <section key={bucket} data-task-bucket={bucket}>
            <HStack gap={8} className="tasks-heading">{bucket === 'done' ? <button className="tasks-fold" aria-expanded={!folded} onClick={() => setCompletedOpen(!completedOpen)}><Icon name={folded ? 'chevron.right' : 'chevron.down'} size={10} /><Text size="caption" tone="secondary">{tr(TASK_BUCKET_TITLES[bucket])}</Text></button> : <Text size="caption" tone="secondary">{tr(TASK_BUCKET_TITLES[bucket])}</Text>}<Text size="caption" tone="tertiary" tabular>{rows.length}</Text></HStack>
            <Folding folded={folded}><div className="tasks-group">{rows.map((r) => <div className="tasks-row" key={r.key} data-task-record={r.key} data-task-id={r.taskId ?? undefined} data-task-status={r.status}>
              <span className={`tasks-state tasks-state-${r.bucket}`}><Icon name={r.bucket === 'decision' ? 'hand.raised' : r.bucket === 'attention' ? 'exclamationmark.circle' : r.bucket === 'done' ? 'checkmark.circle' : 'circle.dotted'} size={18} /></span>
              <VStack gap={5} grow shrink><button className="tasks-title" onClick={() => pick(r)}><Text weight="semibold" truncate>{r.title}</Text></button><Text size="callout" tone="secondary" lines={2}>{r.kind === 'work' ? taskLine(r.task, tr) : r.run.error || statusLabel(r, tr)}</Text><TaskMeta record={r} /></VStack>
              <Text size="caption" tone="tertiary" className="tasks-time">{runWhen(r.time)}</Text>
            </div>)}</div></Folding>
          </section>
        })}
        {!filtered.length && !runs.loading ? <VStack gap={8} className="tasks-empty"><Icon name="checklist" size={28} /><Text>{tr('No matching tasks')}</Text><Text size="callout" tone="secondary">{tr('Try another scope or search. Runs appear here when they exist.')}</Text></VStack> : null}
        <HStack gap={8} wrap><Button kind="secondary" disabled={runs.loading || !runs.hasMore} onClick={() => void runs.loadMore()}>Older workflow runs</Button><Button kind="secondary" onClick={() => stores.forEach((s) => s.loadOlderThreads())}>Older tasks</Button><Text size="caption" tone="tertiary">{tr('Loaded records only')}</Text></HStack>
      </div>}
    </div>
  </div>
}

function TaskMeta({ record }: { record: TaskRecord }) {
  const tr = useTr()
  return <HStack gap={8} wrap className="tasks-meta"><Text size="caption" tone="tertiary">{record.botName ?? tr(record.kind === 'run' ? 'Workflow' : 'No bot')}</Text><Text size="caption" tone="tertiary">{record.computerName}</Text><Text size="caption" tone="tertiary">{tr(record.source)}</Text></HStack>
}
function statusLabel(r: TaskRecord, tr: (s: string) => string) {
  return tr(r.kind === 'work' ? workStatusWord(r.task.status) : runStatusLabel(r.status) || r.status)
}
