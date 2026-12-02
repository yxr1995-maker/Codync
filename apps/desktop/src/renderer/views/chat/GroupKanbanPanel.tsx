import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from 'react'
import { KANBAN_COLUMNS, KANBAN_PRIORITIES, emptyKanbanBoard, filterKanbanTasks, moveKanbanTask, parseKanbanBoard, quoteKanbanTask, removeKanbanTask, upsertKanbanTask, type KanbanBoard, type KanbanPriority, type KanbanStatus, type KanbanTask } from '@shared/group-kanban'
import type { Bot } from '@shared/models'
import { Button, IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { analytics } from '../../store/analytics'
import { useTr } from '../../lib/use-language'
import './group-kanban.css'

interface Editor {
  id: string | null
  title: string
  description: string
  status: KanbanStatus
  owner: string
  priority: KanbanPriority
}

const editor = (status: KanbanStatus): Editor => ({
  id: null, title: '', description: '', status, owner: '', priority: 'normal',
})

/** The group's own board, bound to the conversation's id. No group picker, no iframe, no rail icon. */
export function GroupKanbanPanel({ group, botId, onFocusComposer }: {
  group: Bot
  botId: string
  onFocusComposer: () => void
}) {
  const tr = useTr()
  const store = useStore()
  const [board, setBoard] = useState<KanbanBoard>(emptyKanbanBoard)
  const [loaded, setLoaded] = useState(false)
  const [goalDraft, setGoalDraft] = useState('')
  const [editing, setEditing] = useState<Editor | null>(null)
  const [statusFilter, setStatusFilter] = useState<KanbanStatus | 'all'>('all')
  const [ownerFilter, setOwnerFilter] = useState('all')
  const [dragging, setDragging] = useState<string | null>(null)
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const pending = useRef<KanbanBoard | null>(null)
  const members = useMemo(() => store.members(group), [store, group])

  // Switching conversations remounts the panel (`key`); the group id always comes from the one open chat.
  useEffect(() => {
    let active = true
    analytics.track({ event: 'group_kanban', action: 'open' })
    setLoaded(false)
    store.ready().then((client) => client.groupKanbanGet(botId)).then((result) => {
      if (!active) return
      const next = parseKanbanBoard(result.board)
      setBoard(next)
      setGoalDraft(next.goal)
      setLoaded(true)
    }).catch(() => { if (active) setLoaded(true) })
    return () => { active = false }
  }, [store, botId])

  const flush = useCallback(() => {
    const next = pending.current
    pending.current = null
    if (!next) return
    analytics.track({ event: 'group_kanban', action: 'save' })
    store.ready().then((client) => client.groupKanbanSave(botId, next)).catch(() => undefined)
  }, [store, botId])

  const update = useCallback((next: KanbanBoard) => {
    setBoard(next)
    pending.current = next
    if (saveTimer.current) clearTimeout(saveTimer.current)
    saveTimer.current = setTimeout(flush, 350)
  }, [flush])

  useEffect(() => () => {
    if (saveTimer.current) clearTimeout(saveTimer.current)
    flush()
  }, [flush])

  const saveGoal = () => {
    if (goalDraft === board.goal) return
    update({ ...board, goal: goalDraft })
  }

  const saveCard = () => {
    if (!editing) return
    const title = editing.title.trim()
    if (!title) return
    const task: KanbanTask = {
      id: editing.id ?? `card-${Date.now().toString(36)}`,
      title,
      description: editing.description.trim(),
      status: editing.status,
      owner: editing.owner,
      priority: editing.priority,
    }
    update(upsertKanbanTask(board, task))
    setEditing(null)
  }

  const move = (id: string, status: KanbanStatus) => {
    update(moveKanbanTask(board, id, status))
  }

  const drop = (event: DragEvent, status: KanbanStatus) => {
    event.preventDefault()
    if (dragging) move(dragging, status)
    setDragging(null)
  }

  const quote = (task: KanbanTask) => {
    analytics.track({ event: 'group_kanban', action: 'quote' })
    const statusLabel = tr(`Kanban column ${task.status}`)
    store.composerDrafts.set(botId, quoteKanbanTask(store.composerDrafts.get(botId) ?? '', task, statusLabel))
    onFocusComposer()
  }

  const shown = filterKanbanTasks(board, statusFilter, ownerFilter)

  return (
    <div className="group-kanban">
      <div className="kanban-goal">
        <Icon name="flag" size={14} color="var(--tertiary)" />
        <input
          className="kanban-goal-input"
          value={goalDraft}
          placeholder={tr('Set a goal for this group…')}
          aria-label={tr('Group goal')}
          onChange={(event) => setGoalDraft(event.target.value)}
          onBlur={saveGoal}
          onKeyDown={(event) => { if (event.key === 'Enter') event.currentTarget.blur() }}
        />
      </div>
      <div className="kanban-filters">
        <label className="kanban-select">
          <span>{tr('Status')}</span>
          <select value={statusFilter} onChange={(event) => setStatusFilter(event.target.value as KanbanStatus | 'all')}>
            <option value="all">{tr('All statuses')}</option>
            {KANBAN_COLUMNS.map((status) => <option key={status} value={status}>{tr(`Kanban column ${status}`)}</option>)}
          </select>
        </label>
        <label className="kanban-select">
          <span>{tr('Owner')}</span>
          <select value={ownerFilter} onChange={(event) => setOwnerFilter(event.target.value)}>
            <option value="all">{tr('All members')}</option>
            {members.map((member) => <option key={member.id} value={member.id}>{member.name}</option>)}
          </select>
        </label>
      </div>
      <div className="kanban-columns" data-loading={!loaded}>
        {KANBAN_COLUMNS.map((status) => {
          const tasks = shown.filter((task) => task.status === status)
          return (
            <section
              key={status}
              className={`kanban-column kanban-${status}`}
              onDragOver={(event) => event.preventDefault()}
              onDrop={(event) => drop(event, status)}
            >
              <header className="kanban-column-head">
                <Text size="caption" tone="secondary" truncate>{tr(`Kanban column ${status}`)}</Text>
                <Text size="caption" tone="tertiary" mono>{tasks.length}</Text>
              </header>
              <div className="kanban-cards">
                {tasks.map((task) => (
                  <article
                    key={task.id}
                    className="kanban-card"
                    draggable
                    onDragStart={() => setDragging(task.id)}
                    onDragEnd={() => setDragging(null)}
                  >
                    <Text size="callout" lines={2} title={task.title}>{task.title}</Text>
                    {task.description ? <Text size="caption" tone="tertiary" lines={2}>{task.description}</Text> : null}
                    <div className="kanban-card-foot">
                      <span className="kanban-owner">
                        {task.owner ? members.find((member) => member.id === task.owner)?.name || tr('Unknown member') : tr('Unassigned')}
                      </span>
                      <span className="kanban-actions">
                        <IconButton title="Quote to chat" icon="arrow.turn.up.left" size={22} iconSize={13} onClick={() => quote(task)} />
                        <IconButton title="Edit card" icon="pencil" size={22} iconSize={13} onClick={() => setEditing({ ...task })} />
                        <IconButton title="Delete card" icon="trash" size={22} iconSize={13} onClick={() => update(removeKanbanTask(board, task.id))} />
                      </span>
                    </div>
                    <div className="kanban-card-foot">
                      <span className="kanban-priority" data-priority={task.priority}>{tr(`Kanban priority ${task.priority}`)}</span>
                      <select
                        className="kanban-move"
                        value={task.status}
                        aria-label={tr('Move card to column')}
                        onChange={(event) => move(task.id, event.target.value as KanbanStatus)}
                      >
                        {KANBAN_COLUMNS.map((column) => <option key={column} value={column}>{tr(`Kanban column ${column}`)}</option>)}
                      </select>
                    </div>
                  </article>
                ))}
                <button className="kanban-add" onClick={() => setEditing(editor(status))}>+ {tr('Add card')}</button>
              </div>
            </section>
          )
        })}
      </div>
      {editing ? (
        <div className="kanban-editor" role="dialog" aria-label={editing.id ? tr('Edit card') : tr('Add card')}>
          <div className="kanban-editor-head">
            <Text size="title3">{editing.id ? tr('Edit card') : tr('Add card')}</Text>
            <IconButton title="Close" icon="xmark" size={24} onClick={() => setEditing(null)} />
          </div>
          <input className="kanban-field" value={editing.title} placeholder={tr('Card title')} aria-label={tr('Card title')} onChange={(event) => setEditing({ ...editing, title: event.target.value })} />
          <textarea className="kanban-field" value={editing.description} placeholder={tr('Card description')} aria-label={tr('Card description')} rows={3} onChange={(event) => setEditing({ ...editing, description: event.target.value })} />
          <div className="kanban-editor-row">
            <label className="kanban-select"><span>{tr('Column')}</span>
              <select value={editing.status} onChange={(event) => setEditing({ ...editing, status: event.target.value as KanbanStatus })}>
                {KANBAN_COLUMNS.map((status) => <option key={status} value={status}>{tr(`Kanban column ${status}`)}</option>)}
              </select>
            </label>
            <label className="kanban-select"><span>{tr('Owner')}</span>
              <select value={editing.owner} onChange={(event) => setEditing({ ...editing, owner: event.target.value })}>
                <option value="">{tr('Unassigned')}</option>
                {members.map((member) => <option key={member.id} value={member.id}>{member.name}</option>)}
              </select>
            </label>
            <label className="kanban-select"><span>{tr('Priority')}</span>
              <select value={editing.priority} onChange={(event) => setEditing({ ...editing, priority: event.target.value as KanbanPriority })}>
                {KANBAN_PRIORITIES.map((priority) => <option key={priority} value={priority}>{tr(`Kanban priority ${priority}`)}</option>)}
              </select>
            </label>
          </div>
          <div className="kanban-editor-foot">
            <Button kind="secondary" onClick={() => setEditing(null)}>{tr('Cancel')}</Button>
            <Button onClick={saveCard} disabled={!editing.title.trim()}>{tr('Save')}</Button>
          </div>
        </div>
      ) : null}
    </div>
  )
}
