import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from 'react'
import {
  KANBAN_PRIORITIES,
  emptyKanbanBoard,
  moveKanbanTask,
  parseKanbanBoard,
  quoteKanbanTask,
  removeKanbanCriterion,
  removeKanbanTask,
  upsertKanbanCriterion,
  upsertKanbanTask,
  type KanbanBoard,
  type KanbanPriority,
  type KanbanStatus,
  type KanbanTask,
} from '@shared/group-kanban'
import type { Bot } from '@shared/models'
import { Button, CardForm, CardSection, ChoicePicker, IconButton, Spinner, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { AnchoredMenu } from '../../components/Menu'
import { DialogButton, ModalHeader, Sheet, SheetPage } from '../../components/Overlay'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { analytics } from '../../store/analytics'
import { useTr } from '../../lib/use-language'
import {
  KANBAN_GROUP_ORDER,
  announcementPreview,
  checklistAccessory,
  createDefaultCollapsedGroups,
  groupKanbanTasks,
  kanbanGoalDisplay,
  nextCriterionId,
  resolveKanbanOwnerName,
  showKanbanToolbar,
} from './group-kanban-view'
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

/** Group goal, acceptance criteria, announcement and shared tasks in the single-flow group details sidebar. */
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
  const [editingGoal, setEditingGoal] = useState(false)
  const [checklistOpen, setChecklistOpen] = useState(false)
  const [addingCriterion, setAddingCriterion] = useState(false)
  const [criterionDraft, setCriterionDraft] = useState('')
  const [announcementOpen, setAnnouncementOpen] = useState(false)
  const [editingAnnouncement, setEditingAnnouncement] = useState(false)
  const [announcementDraft, setAnnouncementDraft] = useState('')
  const [conflictNotice, setConflictNotice] = useState(false)
  const [editing, setEditing] = useState<Editor | null>(null)
  const [statusFilter, setStatusFilter] = useState<KanbanStatus | 'all'>('all')
  const [ownerFilter, setOwnerFilter] = useState('all')
  const [collapsed, setCollapsed] = useState<Record<KanbanStatus, boolean>>(createDefaultCollapsedGroups)
  const [dragging, setDragging] = useState<string | null>(null)
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const pending = useRef<KanbanBoard | null>(null)
  const members = useMemo(() => store.members(group), [store, group])

  // Switching conversations remounts the panel (`key`); the group id always comes from the one open chat.
  useEffect(() => {
    let active = true
    analytics.track({ event: 'group_kanban', action: 'open' })
    setLoaded(false)
    setEditingGoal(false)
    setChecklistOpen(false)
    setAddingCriterion(false)
    setAnnouncementOpen(false)
    setEditingAnnouncement(false)
    setConflictNotice(false)
    store.ready().then((client) => client.groupKanbanGet(botId)).then((result) => {
      if (!active) return
      const next = parseKanbanBoard(result.board)
      setBoard(next)
      setGoalDraft(next.goal)
      setLoaded(true)
    }).catch(() => { if (active) setLoaded(true) })
    return () => { active = false }
  }, [store, botId])

  useEffect(() => {
    if (!conflictNotice) return
    const timer = setTimeout(() => setConflictNotice(false), 4000)
    return () => clearTimeout(timer)
  }, [conflictNotice])

  const flush = useCallback(() => {
    const next = pending.current
    pending.current = null
    if (!next) return
    analytics.track({ event: 'group_kanban', action: 'save' })
    store.ready().then((client) => client.groupKanbanSave(botId, next)).then((result) => {
      if (result.conflict && result.current) {
        analytics.track({ event: 'group_kanban', action: 'conflict' })
        const current = parseKanbanBoard(result.current)
        setBoard(current)
        setGoalDraft(current.goal)
        setConflictNotice(true)
        return
      }
      if (!result.board) return
      const saved = parseKanbanBoard(result.board)
      // Keep the revision the host stamped for the next save, but never overwrite a later local edit.
      setBoard((prev) => prev === next ? saved : prev)
    }).catch(() => undefined)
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

  const startEditGoal = () => {
    if (!loaded) return
    setGoalDraft(board.goal)
    setEditingGoal(true)
  }

  const commitGoal = () => {
    saveGoal()
    setEditingGoal(false)
  }

  const toggleCriterion = (id: string) => {
    analytics.track({ event: 'group_kanban', action: 'criterion' })
    update({
      ...board,
      checklist: board.checklist.map((item) => item.id === id ? { ...item, done: !item.done } : item),
    })
  }

  const commitCriterion = () => {
    const title = criterionDraft.trim()
    setAddingCriterion(false)
    setCriterionDraft('')
    if (!title) return
    analytics.track({ event: 'group_kanban', action: 'criterion' })
    update(upsertKanbanCriterion(board, { id: nextCriterionId(board.checklist), title, done: false }))
  }

  const removeCriterion = (id: string) => {
    analytics.track({ event: 'group_kanban', action: 'criterion' })
    update(removeKanbanCriterion(board, id))
  }

  const startEditAnnouncement = () => {
    setAnnouncementDraft(board.announcement)
    setEditingAnnouncement(true)
  }

  const startAddFirstCriterion = () => {
    setChecklistOpen(true)
    setAddingCriterion(true)
  }

  const saveAnnouncement = () => {
    const announcement = announcementDraft.trim()
    setEditingAnnouncement(false)
    if (announcement === board.announcement) return
    analytics.track({ event: 'group_kanban', action: 'announcement' })
    update({ ...board, announcement })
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

  const toggleGroup = (status: KanbanStatus) => {
    setCollapsed((prev) => ({ ...prev, [status]: !prev[status] }))
  }

  const goalDisplay = kanbanGoalDisplay(board.goal)
  const count = checklistAccessory(board)
  const announcement = board.announcement.trim()
  const effectiveOwnerFilter = ownerFilter === 'all' || members.some((member) => member.id === ownerFilter) ? ownerFilter : 'all'
  const toolbarVisible = showKanbanToolbar(board)
  const groups = groupKanbanTasks(board, statusFilter, effectiveOwnerFilter, collapsed)

  const statusFilterOptions: { id: KanbanStatus | 'all'; label: string }[] = [
    { id: 'all', label: 'All statuses' },
    ...KANBAN_GROUP_ORDER.map((status) => ({ id: status, label: `Kanban column ${status}` })),
  ]

  const ownerFilterOptions: { id: string; label: string }[] = [
    { id: 'all', label: 'All assignees' },
    ...members.map((member) => ({ id: member.id, label: member.name })),
  ]

  const statusEditorOptions: { id: KanbanStatus; label: string }[] = KANBAN_GROUP_ORDER.map((status) => ({
    id: status,
    label: `Kanban column ${status}`,
  }))

  const ownerEditorOptions: { id: string; label: string }[] = [
    { id: '', label: 'Unassigned' },
    ...members.map((member) => ({ id: member.id, label: member.name })),
  ]

  const priorityEditorOptions: { id: KanbanPriority; label: string }[] = KANBAN_PRIORITIES.map((priority) => ({
    id: priority,
    label: `Kanban priority ${priority}`,
  }))

  return (
    <>
      {conflictNotice ? (
        <div className="kanban-conflict-note" role="status">
          <Text size="caption" tone="tertiary">{tr('Conflict reloaded')}</Text>
        </div>
      ) : null}
      <CardSection
        title="Group goal"
        accessory={!editingGoal ? (
          <div className="kanban-goal-accessory">
            {count ? (
              <button
                type="button"
                className="kanban-goal-count"
                aria-expanded={checklistOpen}
                title={tr('Acceptance criteria')}
                aria-label={tr('Acceptance criteria')}
                disabled={!loaded}
                onClick={() => setChecklistOpen((open) => !open)}
              >
                <Text size="caption" tone="tertiary" tabular>{count}</Text>
              </button>
            ) : null}
            <button type="button" className="kanban-goal-edit" disabled={!loaded} onClick={startEditGoal}>
              <Text size="caption" tone="tertiary">{tr('Edit')}</Text>
            </button>
            <GoalAddMenu
              disabled={!loaded}
              onAddCriterion={startAddFirstCriterion}
              onAddAnnouncement={announcement ? undefined : startEditAnnouncement}
            />
          </div>
        ) : null}
      >
        {editingGoal ? (
          <input
            className="kanban-goal-input"
            autoFocus
            value={goalDraft}
            placeholder={tr("Set this week's goal")}
            aria-label={tr('Group goal')}
            onChange={(event) => setGoalDraft(event.target.value)}
            onBlur={commitGoal}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.nativeEvent.isComposing && event.keyCode !== 229) {
                event.preventDefault()
                event.currentTarget.blur()
              } else if (event.key === 'Escape') {
                event.preventDefault()
                setGoalDraft(board.goal)
                setEditingGoal(false)
              }
            }}
          />
        ) : (
          <button
            type="button"
            className="kanban-goal-row"
            disabled={!loaded}
            onClick={startEditGoal}
          >
            <Text
              size="body"
              tone={goalDisplay.isPlaceholder ? 'tertiary' : 'text'}
              truncate
              title={goalDisplay.isPlaceholder ? undefined : goalDisplay.text}
            >
              {goalDisplay.isPlaceholder ? tr("Set this week's goal") : goalDisplay.text}
            </Text>
          </button>
        )}
        {checklistOpen ? board.checklist.map((item) => (
          <div
            key={item.id}
            className="kanban-criterion-row"
          >
            <button
              type="button"
              className="kanban-criterion-main"
              title={tr(item.done ? 'Acceptance criteria' : 'Mark done')}
              onClick={() => toggleCriterion(item.id)}
            >
              <span className="kanban-criterion-check" aria-hidden="true">
                {item.done ? <Icon name="checkmark" size={11} weight="semibold" /> : null}
              </span>
              <Text size="body" tone={item.done ? 'secondary' : 'text'} truncate title={item.title}>
                {item.title}
              </Text>
            </button>
            <CriterionRowMenu title={item.title} onRemove={() => removeCriterion(item.id)} />
          </div>
        )) : null}
        {checklistOpen && addingCriterion ? (
          <div className="kanban-criterion-row kanban-criterion-add-row">
            <input
              className="kanban-criterion-input"
              autoFocus
              value={criterionDraft}
              placeholder={tr('Criterion title')}
              aria-label={tr('Criterion title')}
              onChange={(event) => setCriterionDraft(event.target.value)}
              onBlur={commitCriterion}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.nativeEvent.isComposing && event.keyCode !== 229) {
                  event.preventDefault()
                  commitCriterion()
                } else if (event.key === 'Escape') {
                  event.preventDefault()
                  setAddingCriterion(false)
                  setCriterionDraft('')
                }
              }}
            />
          </div>
        ) : checklistOpen ? (
          <button type="button" className="kanban-criterion-row kanban-criterion-add" onClick={() => setAddingCriterion(true)}>
            <Icon name="plus" size={11} weight="semibold" color="var(--tertiary)" />
            <Text size="body" tone="tertiary">{tr('Add criterion')}</Text>
          </button>
        ) : null}
      </CardSection>

      {announcement ? (
        <CardSection
          title="Group announcement"
          accessory={announcementOpen ? (
            <button type="button" className="kanban-goal-edit" onClick={startEditAnnouncement}>
              <Text size="caption" tone="tertiary">{tr('Edit announcement')}</Text>
            </button>
          ) : null}
        >
          {announcementOpen ? (
            <div className="kanban-announcement-full">
              <Text size="body" tone="text" className="kanban-announcement-text">{announcement}</Text>
              <button type="button" className="kanban-announcement-collapse" onClick={() => setAnnouncementOpen(false)}>
                <Text size="caption" tone="tertiary">{tr('Cancel')}</Text>
              </button>
            </div>
          ) : (
            <button type="button" className="kanban-goal-row" onClick={() => setAnnouncementOpen(true)}>
              <Text size="body" tone="text" truncate title={announcementPreview(announcement)}>
                {announcementPreview(announcement)}
              </Text>
            </button>
          )}
        </CardSection>
      ) : null}

      <section className="kanban-section">
        <div className="card-section-title">
          <Text as="h3" size="body" weight="semibold" tone="text">{tr('Shared tasks')}</Text>
        </div>

        {!loaded ? (
          <div className="card-section-rows kanban-loading">
            <Spinner />
          </div>
        ) : !toolbarVisible ? (
          <div className="card-section-rows kanban-empty">
            <Text size="callout" tone="tertiary">{tr('No tasks yet')}</Text>
            <Button kind="secondary" onClick={() => setEditing(editor('todo'))}>
              <Icon name="plus" size={12} weight="medium" />
              <span>{tr('New')}</span>
            </Button>
          </div>
        ) : (
          <>
            <div className="kanban-toolbar">
              <div className="kanban-filters">
                <ChoicePicker selection={statusFilter} options={statusFilterOptions} onChange={setStatusFilter} />
                <ChoicePicker selection={effectiveOwnerFilter} options={ownerFilterOptions} onChange={setOwnerFilter} />
              </div>
              <button type="button" className="kanban-new-btn" onClick={() => setEditing(editor('todo'))}>
                <Icon name="plus" size={11} weight="semibold" />
                <span>{tr('New')}</span>
              </button>
            </div>

            {groups.length === 0 ? (
              <div className="card-section-rows kanban-empty">
                <Text size="callout" tone="tertiary">{tr('No matches')}</Text>
              </div>
            ) : (
              <div className="kanban-groups">
                {groups.map((taskGroup) => (
                  <section
                    key={taskGroup.status}
                    className={taskGroup.folded ? 'card-section folded' : 'card-section'}
                    onDragOver={(event) => event.preventDefault()}
                    onDrop={(event) => drop(event, taskGroup.status)}
                  >
                    <div className="card-section-title">
                      <button
                        type="button"
                        className="card-section-fold kanban-group-toggle"
                        aria-expanded={!taskGroup.folded}
                        onClick={() => toggleGroup(taskGroup.status)}
                      >
                        <Text as="h3" size="body" weight="semibold" tone="text">
                          {tr(`Kanban column ${taskGroup.status}`)}
                        </Text>
                        <Text size="caption" tone="tertiary" tabular>
                          {taskGroup.tasks.length}
                        </Text>
                        {taskGroup.showAttentionDot ? <span className="kanban-review-dot" aria-hidden="true" /> : null}
                        <Icon name="chevron.down" size={9} weight="semibold" color="var(--tertiary)" className="card-section-chevron" />
                      </button>
                    </div>
                    <div className="card-section-body" inert={taskGroup.folded} aria-hidden={taskGroup.folded}>
                      <div className="card-section-inner">
                        <div className="card-section-rows">
                          {taskGroup.tasks.map((task, index) => {
                            const ownerName = resolveKanbanOwnerName(task.owner, members, tr('Unassigned'), tr('Unknown member'))
                            const description = task.description.trim()
                            return (
                              <Fragment key={task.id}>
                                <div className="card-row">
                                  <div
                                    className="kanban-task-row"
                                    draggable
                                    onDragStart={() => setDragging(task.id)}
                                    onDragEnd={() => setDragging(null)}
                                  >
                                    <button type="button" className="kanban-task-main" onClick={() => setEditing({ ...task })}>
                                      <Text size="body" tone="text" truncate title={task.title}>
                                        {task.title}
                                      </Text>
                                      {description ? (
                                        <Text size="callout" tone="secondary" truncate title={description}>
                                          {description}
                                        </Text>
                                      ) : null}
                                      <Text size="caption" tone="tertiary" truncate>
                                        {`${ownerName} · ${tr(`Kanban priority ${task.priority}`)}`}
                                      </Text>
                                    </button>
                                    <TaskRowMenu
                                      task={task}
                                      onQuote={() => quote(task)}
                                      onEdit={() => setEditing({ ...task })}
                                      onMove={(status) => move(task.id, status)}
                                      onDelete={() => update(removeKanbanTask(board, task.id))}
                                    />
                                  </div>
                                </div>
                                {index < taskGroup.tasks.length - 1 ? <div className="hairline inset" /> : null}
                              </Fragment>
                            )
                          })}
                        </div>
                      </div>
                    </div>
                  </section>
                ))}
              </div>
            )}
          </>
        )}
      </section>

      <Sheet open={editing !== null} onClose={() => setEditing(null)} width={440}>
        {editing ? (
          <SheetPage>
            <ModalHeader
              icon="list.bullet.clipboard"
              title={tr(editing.id ? 'Edit card' : 'Add card')}
            />
            <CardForm>
              <CardSection>
                <input
                  className="kanban-sheet-input"
                  data-autofocus
                  value={editing.title}
                  placeholder={tr('Card title')}
                  aria-label={tr('Card title')}
                  onChange={(event) => setEditing({ ...editing, title: event.target.value })}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && !event.nativeEvent.isComposing && event.keyCode !== 229 && editing.title.trim()) {
                      event.preventDefault()
                      saveCard()
                    }
                  }}
                />
                <textarea
                  className="kanban-sheet-textarea"
                  value={editing.description}
                  placeholder={tr('Card description')}
                  aria-label={tr('Card description')}
                  rows={3}
                  onChange={(event) => setEditing({ ...editing, description: event.target.value })}
                />
              </CardSection>
              <CardSection>
                <ValueRow label="Status">
                  <ChoicePicker
                    selection={editing.status}
                    options={statusEditorOptions}
                    onChange={(status) => setEditing({ ...editing, status })}
                  />
                </ValueRow>
                <ValueRow label="Assignee">
                  <ChoicePicker
                    selection={editing.owner}
                    options={ownerEditorOptions}
                    onChange={(owner) => setEditing({ ...editing, owner })}
                  />
                </ValueRow>
                <ValueRow label="Priority">
                  <ChoicePicker
                    selection={editing.priority}
                    options={priorityEditorOptions}
                    onChange={(priority) => setEditing({ ...editing, priority })}
                  />
                </ValueRow>
              </CardSection>
            </CardForm>
            <div className="kanban-sheet-footer">
              <DialogButton onClick={() => setEditing(null)}>{tr('Cancel')}</DialogButton>
              <DialogButton kind="prominent" disabled={!editing.title.trim()} onClick={saveCard}>
                {tr('Save')}
              </DialogButton>
            </div>
          </SheetPage>
        ) : null}
      </Sheet>

      <Sheet open={editingAnnouncement} onClose={() => setEditingAnnouncement(false)} width={440}>
        {editingAnnouncement ? (
          <SheetPage>
            <ModalHeader icon="text.bubble" title={tr('Group announcement')} />
            <CardForm>
              <CardSection>
                <textarea
                  className="kanban-sheet-textarea"
                  data-autofocus
                  value={announcementDraft}
                  placeholder={tr('Group announcement')}
                  aria-label={tr('Group announcement')}
                  rows={6}
                  onChange={(event) => setAnnouncementDraft(event.target.value)}
                />
              </CardSection>
            </CardForm>
            <div className="kanban-sheet-footer">
              <DialogButton onClick={() => setEditingAnnouncement(false)}>{tr('Cancel')}</DialogButton>
              <DialogButton kind="prominent" onClick={saveAnnouncement}>
                {tr('Save')}
              </DialogButton>
            </div>
          </SheetPage>
        ) : null}
      </Sheet>
    </>
  )
}

function GoalAddMenu({ disabled, onAddCriterion, onAddAnnouncement }: { disabled: boolean; onAddCriterion: () => void; onAddAnnouncement?: () => void }) {
  const tr = useTr()
  const [open, setOpen] = useState(false)
  const anchor = useRef<HTMLButtonElement>(null)
  return (
    <>
      <IconButton
        buttonRef={anchor}
        title={tr('Add criterion')}
        icon="ellipsis"
        size={26}
        iconSize={14}
        menuOpen={open}
        disabled={disabled}
        className="kanban-goal-menu"
        onClick={() => setOpen((value) => !value)}
      />
      <AnchoredMenu
        open={open}
        onClose={() => setOpen(false)}
        anchor={anchor}
        side="trailing"
        items={() => [
          { title: tr('Add criterion'), icon: 'plus', action: onAddCriterion },
          ...(onAddAnnouncement ? [{ title: tr('Add announcement'), icon: 'text.bubble', action: onAddAnnouncement }] : []),
        ]}
      />
    </>
  )
}

function CriterionRowMenu({ title, onRemove }: { title: string; onRemove: () => void }) {
  const tr = useTr()
  const [open, setOpen] = useState(false)
  const anchor = useRef<HTMLButtonElement>(null)
  return (
    <>
      <IconButton
        buttonRef={anchor}
        title={tr('Remove criterion')}
        icon="ellipsis"
        size={26}
        iconSize={14}
        menuOpen={open}
        className="kanban-criterion-menu"
        onClick={() => setOpen((value) => !value)}
      />
      <AnchoredMenu
        open={open}
        onClose={() => setOpen(false)}
        anchor={anchor}
        side="trailing"
        items={() => [{ title: tr('Remove criterion'), detail: title, icon: 'trash', destructive: true, action: onRemove }]}
      />
    </>
  )
}

function TaskRowMenu({ task, onQuote, onEdit, onMove, onDelete }: {
  task: KanbanTask
  onQuote: () => void
  onEdit: () => void
  onMove: (status: KanbanStatus) => void
  onDelete: () => void
}) {
  const [open, setOpen] = useState(false)
  const anchor = useRef<HTMLButtonElement>(null)
  return (
    <>
      <IconButton
        buttonRef={anchor}
        title="More"
        icon="ellipsis"
        size={26}
        iconSize={14}
        menuOpen={open}
        className="kanban-task-menu-btn"
        onClick={() => setOpen((value) => !value)}
      />
      <AnchoredMenu
        open={open}
        onClose={() => setOpen(false)}
        anchor={anchor}
        side="trailing"
        items={() => [
          { title: 'Edit card', icon: 'pencil', action: onEdit },
          { title: 'Quote to chat', icon: 'arrowshape.turn.up.left', action: onQuote },
          {
            title: 'Move to',
            icon: 'arrow.left.arrow.right',
            submenu: KANBAN_GROUP_ORDER.map((status) => ({
              title: `Kanban column ${status}`,
              selected: task.status === status,
              action: () => onMove(status),
            })),
          },
          { title: 'Delete card', icon: 'trash', destructive: true, divider: true, action: onDelete },
        ]}
      />
    </>
  )
}
