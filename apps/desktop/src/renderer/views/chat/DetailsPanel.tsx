import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { fill } from '@shared/fill'
import { extractGroupDetailsTabs, type PluginGroupDetailsTabEntry } from '@shared/plugin-slots'
import { PluginSlotFrame } from '../PluginSlotFrame'
import { closeView, conversationTab, isConversationTab, isPlanTab, isThreadTab, multiView, nextSharedLayout, PANEL_VIEWS, panelLayout, planTab, showView, threadTab, toggleSplit, type ConversationTab, type MultiView, type PanelView, type ThreadTab } from '@shared/panel-layout'
import { isGroup, isWorking, type Bot } from '@shared/models'
import { groupChatLine, outsideStatus, workCounts } from '@shared/work'
import type { WorkTask } from '@shared/work'
import { createContext, type ReactNode } from 'react'
import { AgentIcon } from '../../components/AgentIcon'
import { BotAvatar, BotOrGroupAvatar } from '../../components/Avatar'
import { CardSection, ChoicePicker, IconButton, RowLabel, SegmentedChoice, ValueRow } from '../../components/Controls'
import { Dialog, ModalHeader, Sheet, SheetPage } from '../../components/Overlay'
import { analytics, useScreenViewed } from '../../store/analytics'
import { LeadAgentBadge } from '../../components/LeadAgentBadge'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { useWorkProcess } from '../../store/work-process'
import { ConcurrencyStatusValueRow, useConcurrencyStatus } from '../ConcurrencyStatusRow'
import { BotSettingsPanel } from '../bots/BotEditorView'
import { GroupLimitsSection } from '../bots/Limits'
import { buildGroupWorkspaceDraftFields, initialGroupWorkspace } from '../bots/group-workspace'
import { GROUP, shown, type Limit } from '@shared/limits'
import { errorText } from '../../lib/error-text'
import { MemoryCard } from '../bots/MemoryView'
import { RoutinesView } from '../routines/RoutinesView'
import { LibraryView } from '../library/LibraryView'
import { DevServersSection } from './DevServersSection'
import { closeTerminal } from './TerminalTab'
import { ComputerTab } from './ComputerTab'
import { MultiTab, multiTabViews, PanelPane, type PaneView } from './PanelPane'
import { PreviewPanel } from './PreviewPanel'
import { previewWorkbench, usePreviewWorkbench, workspaceDocumentId, type PreviewTabId } from './preview-workbench'
import { previewTabView } from './preview-tab'
import type { GalleryItem } from './gallery-items'
import { pickCardKey, type PickSendFn } from './visual-cards'
import { ThreadChat } from './ThreadChat'
import { SideChat } from './ChatView'
import { PLAN_VIEW, PlanPanel } from './PlanPanel'
import { NO_BAR_SLOTS, WindowBarSlots } from '../WindowBar'
import { WorkTimeline } from './WorkTimeline'
import '../bots/bots.css'
import './details-panel.css'
import { prefs, usePref } from '../../lib/prefs'
import { useTr } from '../../lib/use-language'
import { groupMetaForSave, parseGroupMeta, type GroupMeta } from '@shared/group-meta'
import { GroupKanbanPanel } from './GroupKanbanPanel'
import { hasGroupExtensionViews } from './group-kanban-view'
import { SessionFlowView } from './SessionFlowView'
import type { PluginPreviewAnchor } from '../plugin-chat-context'
import {
  concurrencyChoiceForMeta,
  type ConcurrencyChoice,
  groupConcurrencyOptions,
  groupConcurrencyOverCap,
  hostConcurrencyCap,
  withGroupConcurrencyChoice,
} from './group-concurrency'

/** A tab of the panel: a view, the side chat, the plan, one of the bot's threads, or a conversation with another bot. */
export type DetailsTab = PanelView | 'chat' | 'plan' | ThreadTab | ConversationTab

/** The bot's own chat, a view only beside one of its threads. */
const SIDE_CHAT = { id: 'chat', label: 'Side chat', icon: 'bubble.left.and.bubble.right', key: 'h' }

/** Every view, and the threads' and plans' tabs (the panel itself knows which are this bot's). */
const anyTab = (tab: string) => isThreadTab(tab) || isPlanTab(tab) || isConversationTab(tab) || tab === SIDE_CHAT.id || tab === PLAN_VIEW.id || PANEL_VIEWS.some((v) => v.id === tab)

/** Shows `view` of the panel, in the pane that has its tab or as a new tab of the first. A preview tab is mounted in
 * this bot's session-only overlay, never in the shared preference. */
export const showPanelView = (botId: string, view: DetailsTab | `${MultiView}:${string}`) => {
  const base = panelLayout(prefs.panelLayout.get(), anyTab)
  if (view === 'preview') {
    previewWorkbench.openPreviewTab(botId, base)
    return
  }
  if (multiView(view) === 'preview') {
    previewWorkbench.showPreviewTab(botId, base, view as PreviewTabId)
    return
  }
  previewWorkbench.showBaseTab(botId, Math.max(base.findIndex((pane) => pane.tabs.includes(view)), 0))
  prefs.panelLayout.set(showView(base, view))
}

/** The bot's work that has a tab of its own in the panel: a task with a thread, but `except` (the thread the panel
 * sits beside). */
export const panelThreads = (bot: Bot | null | undefined, except?: string) => (bot?.work ?? []).filter((t) => t.thread && t.id !== except)

/** Opens one of the chat's bot's threads as a tab of the panel beside the chat (a chat's `Planning · …` notice):
 * false when the thread isn't among the bot's work, so the panel has no tab for it. */
export const OpenPanelThread = createContext<((taskId: string) => boolean) | null>(null)

/** Opens a conversation between bots: by default as a tab of the open panel. */
export const OpenConversation = createContext<(id: string) => void>((id) => showPanelView(id, conversationTab(id)))

/** Opens the plan of the plan thread shown as a tab of the panel, as a tab of its own: the latest (`version` null) or
 * one version. Without it (the thread is the window's own) the thread opens its plan in its own panel. */
export const OpenPanelPlan = createContext<((taskId: string, version: number | null) => void) | null>(null)

/** Splits the panel into two panes, or joins them, keeping this bot's preview tabs in its own overlay. */
export function splitPanel(botId: string) {
  const base = panelLayout(prefs.panelLayout.get(), anyTab)
  const next = toggleSplit(previewWorkbench.layout(botId, base))
  const nextBase = nextSharedLayout(base, next)
  previewWorkbench.applyEffectiveLayout(botId, nextBase, next)
  analytics.track({ event: 'panel_split', on: next.length > 1 })
  prefs.panelLayout.set(nextBase)
}

/**
 * The panel beside a conversation: one pane, or two with the second under the first (Split panel). A pane has the
 * bot's views as tabs (what it does in Details, its computer, library and memory, how it is set up in Settings, a web
 * page in Browser), each closing on its own, and `+` for its chooser, which is all a new panel shows. A view has one
 * tab, so opening it in a pane takes it from the other. The layout is the same for every bot on this device. Docked,
 * the window's bar holds the panel's buttons; as a sheet (`docked` false) they end its first row. A row of a task a
 * thread has opens that thread as a tab of its pane, named by the task, beside the views; it closes like them and goes
 * when its task leaves the box. A group renders as a single scrollable flow: its avatar, goal, shared tasks, members,
 * any extension views, and group settings. Beside one of the bot's threads (`thread`) the panel leaves that thread's own
 * tab out, its Terminal opens in the thread's folder, and `sideChat` (the bot's chat) is one more view; beside a plan thread, so is its plan (`plan`).
 */
export function DetailsPanel({ botId, routineId, editGroup, openArtifact, openCard, share, close, focusComposer, docked, thread, sideChat, plan, openPreview, onJumpToMessage, onSendToSideAsk, onComposerDraft, onSendText, sentPickCards, onMarkPickSent, onOpenGalleryItem }: {
  botId: string
  routineId: string | null
  editGroup: () => void
  openArtifact: (artifactId: string) => void
  /** Shows the chat at the approval card of a task that needs the user. */
  openCard: (taskId: string) => void
  share: () => void
  close: () => void
  /** Fills the chat composer with a quote and focuses it; the message is never sent by the board. */
  focusComposer?: () => void
  /** Beside the conversation, under the window's bar; false for the sheet of a narrow window. */
  docked: boolean
  /** The thread the panel is beside, when it is beside one. */
  thread?: WorkTask
  /** The bot's chat, as a view beside `thread`. */
  sideChat?: ReactNode
  /** The plan, as a view beside a plan thread (`PlanPanel`). */
  plan?: ReactNode
  openPreview?: (target: string, anchor?: PluginPreviewAnchor) => void
  onJumpToMessage?: (entryId: string) => void
  onSendToSideAsk?: (text: string) => void
  onComposerDraft?: (text: string) => void
  onSendText?: PickSendFn
  sentPickCards?: ReadonlySet<string>
  onMarkPickSent?: (key: string) => void
  onOpenGalleryItem?: (item: GalleryItem) => void
}) {
  const tr = useTr()
  const store = useStore()
  const preview = usePreviewWorkbench()
  const bot = store.bots.get(botId) ?? null
  const group = !!bot && isGroup(bot)
  useScreenViewed('bot_details')
  // The Library and the Terminal call the host, so they wait for its answer (and a host this app works with).
  const own = PANEL_VIEWS.filter((v) => (v.id !== 'library' && v.id !== 'terminal') || store.hostSupported)
  // The bot's threads open as tabs too, named by their task; a thread's tab goes with its task.
  const threads = panelThreads(bot, thread?.id)
  // A plan thread's plan opens as a tab too, named by its task with the plan's symbol.
  const plans = threads.filter((t) => t.planDoc)
  const conversations = bot && !group ? store.conversations.filter((c) => c.members.includes(bot.id)) : []
  const fixed: PaneView[] = [
    ...own, ...(sideChat ? [SIDE_CHAT] : []), ...(plan ? [PLAN_VIEW] : []),
    ...threads.map((t) => ({ id: threadTab(t.id), label: t.title, icon: 'arrow.triangle.branch', verbatim: true })),
    ...plans.map((t) => ({ id: planTab(t.id), label: t.title, icon: PLAN_VIEW.icon, verbatim: true })),
    ...conversations.map((c) => ({ id: conversationTab(c.id), label: c.name, icon: 'bubble.left.and.bubble.right', verbatim: true })),
  ]
  const [stored, setStored] = usePref(prefs.panelLayout)
  const [groupView, setGroupView] = useState<'overview' | 'flow'>('overview')
  const [openedPluginTab, setOpenedPluginTab] = useState<PluginGroupDetailsTabEntry | null>(null)
  const [confirmDeleteGroup, setConfirmDeleteGroup] = useState<Bot | null>(null)
  const groupPluginTabs = useMemo(
    () =>
      group
        ? extractGroupDetailsTabs(store.computer.id, store.plugins, { chatKind: 'group', botId })
        : [],
    [botId, group, store.computer.id, store.plugins],
  )
  useEffect(() => {
    setGroupView('overview')
    setOpenedPluginTab(null)
    setConfirmDeleteGroup(null)
  }, [botId])
  const base = panelLayout(stored, (tab) => fixed.some((v) => v.id === tab))
  const layout = preview.layout(botId, base)
  // The version each plan's tab shows: none for the latest.
  const [planVersions, setPlanVersions] = useState<Record<string, number | null>>({})
  const pickPlanVersion = (taskId: string, version: number | null) => setPlanVersions((v) => ({ ...v, [taskId]: version }))
  // Browsers, terminals and previews open as many tabs as are picked. Each preview tab labels itself with its file.
  const views = [...fixed, ...multiTabViews(layout.flatMap((p) => p.tabs), own, tr).map((v) => (multiView(v.id) === 'preview' ? previewTabView(v, preview.documentOfTab(botId, v.id)) : v))]
  const commit = (effective: typeof layout) => {
    const nextBase = nextSharedLayout(base, effective)
    preview.applyEffectiveLayout(botId, nextBase, effective)
    setStored(nextBase)
  }
  const showTab = (id: string, at: number) => {
    if (id === 'preview') {
      preview.openPreviewTab(botId, base, at)
      return
    }
    commit(showView(layout, id, at))
  }
  const openPlan = (taskId: string, version: number | null) => {
    const has = plans.some((t) => t.id === taskId)
    analytics.track({ event: 'plan_tab_opened', outcome: has ? 'shown' : 'no_tab' })
    if (!has) return
    pickPlanVersion(taskId, version)
    commit(showView(layout, planTab(taskId)))
  }
  const view = (id: string, at: number) =>
    !bot ? null : id === 'details' ? (
      <WorkTimeline bot={bot} openCard={openCard} openThread={(taskId) => showTab(threadTab(taskId), at)} openSettings={() => showTab('settings', at)}>
        <RoutinesView botId={botId} initialId={routineId} />
        <DevServersSection bot={bot} />
      </WorkTimeline>
    ) : id === 'flow' ? (
      <SessionFlowView
        bot={bot}
        thread={thread}
        openThread={(taskId) => showTab(threadTab(taskId), at)}
        openCard={openCard}
        openConversation={(convId) => showTab(conversationTab(convId), at)}
        openBot={(targetId) => store.setSelection(targetId)}
        openArtifact={openArtifact}
        openPreview={(target, anchor) => {
          if (openPreview) openPreview(target, anchor)
          else {
            const tab = preview.openPreviewTab(botId, base, at)
            const focus = anchor?.paragraph
              ? { relativePath: target, paragraph: anchor.paragraph, ...(anchor.query ? { query: anchor.query } : {}) }
              : anchor?.line
                ? { relativePath: target, line: anchor.line, ...(anchor.query ? { query: anchor.query } : {}) }
                : null
            preview.showInTab(botId, tab, { id: workspaceDocumentId(botId, target), source: 'workspace', path: target }, focus)
          }
        }}
        onJumpToMessage={onJumpToMessage}
      />
    ) : id === 'computer' ? (
      <ComputerTab bot={bot} />
    ) : id === 'library' ? (
      <LibraryView botId={botId} openArtifact={openArtifact} />
    ) : id === 'memory' ? (
      <MemoryCard botId={botId} />
    ) : (
      <BotSettingsPanel botId={botId} />
    )
  const tabTask = (tab: string | null) => (tab && isThreadTab(tab) ? threads.find((t) => threadTab(t.id) === tab) : undefined)
  const tabPlan = (tab: string | null) => (tab && isPlanTab(tab) ? plans.find((t) => planTab(t.id) === tab) : undefined)
  return (
    <div className="details-panel">
      <div className="details-page">
        {bot && group ? (
          <>
            {docked ? null : <div className="details-actions"><IconButton title="Close details" icon="xmark" size={26} onClick={close} /></div>}
            <div className="details-scroll scroll-edges" tabIndex={-1} data-autofocus>
              <Identity bot={bot} />
              <div className="group-details-mode">
                <SegmentedChoice
                  selection={groupView}
                  options={[
                    { id: 'overview', label: 'Overview' },
                    { id: 'flow', label: 'Tasks' },
                  ]}
                  onChange={setGroupView}
                />
              </div>
              {groupView === 'flow' ? (
                <SessionFlowView
                  bot={bot}
                  openThread={(taskId) => {
                    const owner = store.bots.get(botId)
                    if (owner) store.setSelection(botId)
                    void taskId
                  }}
                  openCard={openCard}
                  openBot={(targetId) => store.setSelection(targetId)}
                  openArtifact={openArtifact}
                  openPreview={openPreview}
                  onJumpToMessage={onJumpToMessage}
                />
              ) : (
                <div className="group-details-flow">
                  <GroupKanbanPanel key={botId} group={bot} botId={botId} onFocusComposer={focusComposer ?? (() => undefined)} />
                  <GroupMembersList
                    key={`members-${botId}`}
                    group={bot}
                    botId={botId}
                    editGroup={editGroup}
                  />
                  {hasGroupExtensionViews(groupPluginTabs) ? (
                    <GroupExtensionViews tabs={groupPluginTabs} onOpen={setOpenedPluginTab} />
                  ) : null}
                  <GroupSidebarLimitsSection key={`limits-${botId}`} group={bot} />
                  <GroupSettingsSection
                    group={bot}
                    editGroup={editGroup}
                    onRequestDelete={() => setConfirmDeleteGroup(bot)}
                  />
                </div>
              )}
            </div>
            <Sheet open={openedPluginTab !== null} onClose={() => setOpenedPluginTab(null)} width={680} height={560}>
              {openedPluginTab ? (
                <SheetPage>
                  <ModalHeader
                    icon={openedPluginTab.icon || 'puzzlepiece'}
                    title={openedPluginTab.title}
                  />
                  <div className="group-plugin-sheet-body">
                    <PluginSlotFrame
                      key={openedPluginTab.key}
                      computerId={openedPluginTab.computerId}
                      pluginId={openedPluginTab.pluginId}
                      entry={openedPluginTab.entry}
                      boundBotId={botId}
                      store={store}
                      onEscape={() => setOpenedPluginTab(null)}
                    />
                  </div>
                </SheetPage>
              ) : null}
            </Sheet>
            <Dialog
              open={confirmDeleteGroup !== null}
              title={fill(tr('Delete {name}?'), { name: confirmDeleteGroup?.name ?? 'bot' })}
              message={tr('Its bots and their own chats stay.')}
              actions={[
                {
                  title: 'Delete bot and its conversation',
                  destructive: true,
                  action: () => {
                    if (confirmDeleteGroup) store.delete(confirmDeleteGroup)
                    close()
                  },
                },
              ]}
              onClose={() => setConfirmDeleteGroup(null)}
            />
          </>
        ) : bot ? (
          <OpenConversation.Provider value={(id) => showPanelView(botId, conversationTab(id))}>
            <div className="details-panes">
              {layout.map((pane, at) => {
                const task = tabTask(pane.shown)
                const planOf = tabPlan(pane.shown)
                const multi = pane.shown ? multiView(pane.shown) : null
                const shownPreview = multi === 'preview' ? preview.documentOfTab(botId, pane.shown!) : null
                const talk = conversations.find((c) => conversationTab(c.id) === pane.shown)
                return (
                <PanelPane
                  key={at}
                  pane={pane}
                  views={views}
                  first={at === 0}
                  actions={at > 0 || docked ? undefined : <>
                    <IconButton title="Create template" icon="square.and.arrow.up" size={26} onClick={share} />
                    <IconButton title="Split panel" icon="rectangle.split.1x2" size={26} onClick={() => splitPanel(botId)} />
                    <IconButton title="Close details" icon="xmark" size={26} onClick={close} />
                  </>}
                  flush={!!multi || pane.shown === SIDE_CHAT.id || !!task || !!talk}
                  show={(id) => showTab(id, at)}
                  close={(id) => {
                    closeTerminal(store.client, id)
                    if (multiView(id) === 'preview') preview.closeTab(botId, id)
                    commit(closeView(layout, at, id))
                  }}
                  choose={() => {
                    preview.showPanelChooser(botId, at)
                  }}
                >
                  {multi === 'preview' ? (
                    <PreviewPanel
                      key={pane.shown}
                      tabId={pane.shown}
                      botId={botId}
                      documentId={shownPreview?.id ?? null}
                      initialPath={shownPreview?.source === 'workspace' ? shownPreview.path : null}
                      focus={shownPreview?.focus ?? null}
                      attachment={shownPreview?.attachment ?? null}
                      visual={shownPreview?.visual ?? null}
                      onOpenPreview={openPreview}
                      onSendToSideAsk={onSendToSideAsk}
                      onDraft={onComposerDraft}
                      onSend={onSendText}
                      pickSent={shownPreview?.visual ? sentPickCards?.has(pickCardKey(shownPreview.visual.entryId, shownPreview.visual.index)) ?? false : false}
                      onMarkPickSent={shownPreview?.visual && onMarkPickSent ? () => onMarkPickSent(pickCardKey(shownPreview.visual!.entryId, shownPreview.visual!.index)) : undefined}
                      onSelectGalleryItem={onOpenGalleryItem ? (item) => {
                        if (pane.shown) {
                          commit(closeView(layout, at, pane.shown))
                          preview.closeTab(botId, pane.shown)
                        }
                        onOpenGalleryItem(item)
                      } : undefined}
                      onSelectFile={(path) => {
                        const document = { id: workspaceDocumentId(botId, path), source: 'workspace' as const, path }
                        const existing = preview.tabOfDocument(botId, document.id)
                        if (existing && existing !== pane.shown) {
                          // The file already has a tab: show that one, and close this empty tab.
                          commit(closeView(showView(layout, existing), at, pane.shown!))
                          preview.closeTab(botId, pane.shown!)
                        } else preview.showInTab(botId, pane.shown as PreviewTabId, document)
                      }}
                    />
                  )
                    : multi ? <MultiTab bot={bot} thread={thread?.thread} tab={pane.shown!} />
                    : pane.shown === SIDE_CHAT.id ? sideChat
                    : talk ? <SideChat key={talk.id} botId={talk.id} />
                    : pane.shown === PLAN_VIEW.id ? <div key={PLAN_VIEW.id} className="fade-in">{plan}</div>
                    : planOf ? <div key={planTab(planOf.id)} className="fade-in"><PlanPanel botId={bot.id} task={planOf} version={planVersions[planOf.id] ?? null} pick={(v) => pickPlanVersion(planOf.id, v)} /></div>
                    : task ? /* No window's bar here: the thread's status shows in the tab. */ <WindowBarSlots.Provider key={task.id} value={NO_BAR_SLOTS}><OpenPanelPlan.Provider value={openPlan}><ThreadChat bot={bot} task={task} openChat={() => openCard(task.id)} /></OpenPanelPlan.Provider></WindowBarSlots.Provider>
                    : pane.shown ? <div key={pane.shown} className="details-tab fade-in">{view(pane.shown, at)}</div> : null}
                </PanelPane>
                )
              })}
            </div>
          </OpenConversation.Provider>
        ) : null}
      </div>
    </div>
  )
}

/** The bot's avatar and name, and what runs it (a group: how many bots it has). */
function Identity({ bot }: { bot: Bot }) {
  const store = useStore()
  const group = isGroup(bot)
  return (
    <div className="details-identity">
      {group ? <BotOrGroupAvatar bot={bot} members={store.members(bot)} size={48} /> : <div className="avatar-frame"><BotAvatar bot={bot} size={48} />{bot.lead ? <LeadAgentBadge size={24} interactive /> : null}</div>}
      <span className="details-name">{bot.name}</span>
      <span className="details-subtitle">
        {group ? (
          `${bot.members.length} ${bot.members.length === 1 ? 'bot' : 'bots'}`
        ) : (
          <>
            <AgentIcon registry={store.agentRegistry(bot.backend)} size={12} />
            {store.backendName(bot.backend)}
            {bot.model ? ` · ${bot.model}` : null}
          </>
        )}
      </span>
    </div>
  )
}

/** A group's bots (Grok Bot's member list), preceded by who answers the room; clicking a local member opens its own chat. */
function GroupMembersList({ group, botId, editGroup }: { group: Bot; botId: string; editGroup: () => void }) {
  const tr = useTr()
  const store = useStore()
  const process = useWorkProcess(store.process)
  const [meta, setMeta] = useState<GroupMeta | null>(null)
  const [conflictNotice, setConflictNotice] = useState(false)
  const pending = useRef<GroupMeta | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const members = useMemo(() => store.members(group), [store, group])
  const concurrency = useConcurrencyStatus(store, store.connection.kind === 'online')

  useEffect(() => {
    let active = true
    analytics.track({ event: 'group_meta', action: 'open' })
    store.ready().then((client) => client.groupMetaGet(botId)).then((result) => {
      if (!active) return
      setMeta(parseGroupMeta(result.meta))
      setConflictNotice(false)
    }).catch(() => { if (active) setMeta(null) })
    return () => { active = false }
  }, [store, botId])

  useEffect(() => {
    if (!conflictNotice) return
    const notice = setTimeout(() => setConflictNotice(false), 4000)
    return () => clearTimeout(notice)
  }, [conflictNotice])

  const flush = useCallback(() => {
    const next = pending.current
    pending.current = null
    if (!next) return
    analytics.track({ event: 'group_meta', action: 'save' })
    store.ready().then((client) => client.groupMetaSave(botId, groupMetaForSave(next))).then((result) => {
      if (result.conflict && result.current) {
        analytics.track({ event: 'group_meta', action: 'conflict' })
        setMeta(parseGroupMeta(result.current))
        setConflictNotice(true)
        return
      }
      if (result.meta) setMeta((prev) => prev === next ? parseGroupMeta(result.meta) : prev)
    }).catch(() => undefined)
  }, [store, botId])

  const update = (next: GroupMeta) => {
    setMeta(next)
    pending.current = next
    if (timer.current) clearTimeout(timer.current)
    timer.current = setTimeout(flush, 350)
  }

  useEffect(() => () => {
    if (timer.current) clearTimeout(timer.current)
    flush()
  }, [flush])

  const policy = meta?.replyPolicy ?? 'auto'
  const policyOptions = [
    { id: 'auto', label: 'Auto route' },
    { id: 'admin', label: 'Admin moderates' },
    { id: 'mention', label: 'Mentions only' },
  ]
  const concurrencyOptions = groupConcurrencyOptions(hostConcurrencyCap(meta), tr)
  const overCap = groupConcurrencyOverCap(meta)
  const adminOptions: { id: string; label: string }[] = [
    { id: '', label: 'Unassigned' },
    ...members.map((member) => ({ id: member.id, label: member.name })),
  ]
  return (
    <CardSection title="Members">
      {conflictNotice ? (
        <div className="group-meta-conflict" role="status">
          <Text size="caption" tone="tertiary">{tr('Conflict reloaded')}</Text>
        </div>
      ) : null}
      {meta ? (
        <ValueRow label="Who answers">
          <ChoicePicker
            fits
            selection={policy}
            options={policyOptions}
            onChange={(replyPolicy) => update({ ...meta, replyPolicy: replyPolicy as GroupMeta['replyPolicy'] })}
          />
        </ValueRow>
      ) : null}
      {meta ? (
        <ValueRow label="Group concurrency limit" detail={overCap ? 'Limited by this computer' : null}>
          <ChoicePicker
            fits
            selection={concurrencyChoiceForMeta(meta)}
            options={concurrencyOptions}
            onChange={(choice: ConcurrencyChoice) => update(withGroupConcurrencyChoice(meta, choice))}
          />
        </ValueRow>
      ) : null}
      {concurrency ? <ConcurrencyStatusValueRow store={store} status={concurrency} /> : null}
      {policy === 'admin' && meta ? (
        <ValueRow label="Admin">
          <ChoicePicker
            fits
            selection={meta.adminId}
            options={adminOptions}
            onChange={(adminId) => update({ ...meta, adminId })}
          />
        </ValueRow>
      ) : null}
      {members.map((bot) => {
        const remote = store.remoteMember(bot.id)
        const groupChat = bot.groupChats.find((chat) => chat.group === group.id)
        const out = outsideStatus(bot)
        const activeCounts = workCounts(bot.work, tr)
        const fresh = process.get(bot.id)
        const activity = fresh?.activities
          ? fresh.activities.find((item) => item.botId === bot.id && item.activity)?.activity ?? fresh.activity
          : fresh?.activity ?? bot.activity
        const working = isWorking(bot) || (fresh?.activities?.length ?? 0) > 0
        const memberBusyText = groupChat
          ? groupChatLine(groupChat, tr)
          : working && activity
            ? tr(activity || 'Working…')
            : out === 'needsYou'
              ? tr('Needs you')
              : out === 'working'
                ? (activeCounts || tr('Working…'))
                : null
        const content = (
          <>
            <BotAvatar bot={bot} size={32} animated={!remote} />
            <VStack as="span" gap={1} grow>
              <span className="member-name">{bot.name}</span>
              {remote ? (
                <Text size="compactSecondary" tone="secondary" className="member-name">
                  {remote.online ? `@ ${remote.computer}` : `@ ${remote.computer} · ${tr('Offline')}`}
                </Text>
              ) : memberBusyText ? (
                <Text
                  size="compactSecondary"
                  tone={groupChat?.status === 'needsYou' || bot.status === 'needsYou' || out === 'needsYou' ? 'attention' : 'secondary'}
                  className="member-name"
                >
                  {memberBusyText}
                </Text>
              ) : null}
            </VStack>
          </>
        )
        return (
          <div key={bot.id} className="member-row removable group-member-row">
            {remote ? (
              <div className="member-open">{content}</div>
            ) : (
              <button type="button" className="member-open press" title={tr("Open {name}'s own chat").replaceAll('{name}', () => bot.name)} onClick={() => store.setSelection(bot.id)}>
                {content}
              </button>
            )}
            {group.members.length > 1 && !group.conversation ? <IconButton title={tr('Remove {name} from the group').replaceAll('{name}', () => bot.name)} icon="xmark" onClick={() => store.removeMember(group, bot.id)} /> : null}
          </div>
        )
      })}
      {group.conversation ? null : (
        <button type="button" className="member-row press group-member-row group-member-add" onClick={editGroup}>
          <span className="member-add-icon">
            <Icon name="plus" size={16} color="var(--secondary)" />
          </span>
          <Text tone="secondary" className="member-name">{tr('Add Member')}</Text>
        </button>
      )}
    </CardSection>
  )
}

function GroupExtensionViews({ tabs, onOpen }: {
  tabs: readonly PluginGroupDetailsTabEntry[]
  onOpen: (tab: PluginGroupDetailsTabEntry) => void
}) {
  return (
    <CardSection title="Extension views">
      {tabs.map((tab) => (
        <button key={tab.key} type="button" className="group-card-action-row" onClick={() => onOpen(tab)}>
          <Icon name={tab.icon || 'puzzlepiece'} size={15} color="var(--secondary)" />
          <Text size="body" tone="text" truncate grow>{tab.title}</Text>
          <Icon name="chevron.right" size={10} weight="semibold" color="var(--tertiary)" />
        </button>
      ))}
    </CardSection>
  )
}

function GroupSidebarLimitsSection({ group }: { group: Bot }) {
  const store = useStore()
  const tr = useTr()
  const [pendingLimits, setPendingLimits] = useState<Record<string, Limit> | undefined>(undefined)
  const [error, setError] = useState<string | null>(null)
  const saveChain = useRef(Promise.resolve())
  const latestGen = useRef<Record<string, number>>({})
  const specs = shown(GROUP, group.limits)
  if (specs.length === 0) return null

  const updateLimit = (key: string, limit: Limit) => {
    const gen = (latestGen.current[key] ?? 0) + 1
    latestGen.current[key] = gen
    setError(null)
    setPendingLimits((prev) => ({ ...prev, [key]: limit }))
    saveChain.current = saveChain.current.then(async () => {
      const latest = store.bots.get(group.id) ?? group
      const ws = initialGroupWorkspace(latest)
      try {
        await store.updateGroup({
          id: latest.id,
          kind: 'group',
          name: latest.name,
          description: latest.description,
          members: latest.members,
          pinned: latest.pinned,
          limits: { [key]: limit },
          ...buildGroupWorkspaceDraftFields(ws.workspace, ws.access),
        })
      } catch (e) {
        setError(errorText(e))
      } finally {
        if (latestGen.current[key] === gen) {
          setPendingLimits((prev) => {
            if (!prev) return prev
            const rest = { ...prev }
            delete rest[key]
            return Object.keys(rest).length ? rest : undefined
          })
        }
      }
    })
  }

  return (
    <div className="group-limits-section">
      <GroupLimitsSection limits={pendingLimits} saved={group} set={updateLimit} />
      {error ? (
        <Text size="footnote" tone="danger" className="group-limits-error">
          {tr(error)}
        </Text>
      ) : null}
    </div>
  )
}

function GroupSettingsSection({ group, editGroup, onRequestDelete }: {
  group: Bot
  editGroup: () => void
  onRequestDelete: () => void
}) {
  const tr = useTr()
  return (
    <CardSection title="Group settings">
      <button type="button" className="group-card-action-row" onClick={editGroup}>
        <HStack as="span" gap={12} align="center" grow shrink>
          <Text size="body" tone="text">{tr('Name')}</Text>
          <Spacer min={12} />
          <Text size="body" tone="secondary" truncate>{group.name}</Text>
        </HStack>
        <Icon name="chevron.right" size={10} weight="semibold" color="var(--tertiary)" />
      </button>
      {group.projects[0] ? (
        <button type="button" className="group-card-action-row" title={group.projects[0]} onClick={editGroup}>
          <RowLabel label="Workspace" detail={group.projects[0]} grow />
          <Icon name="chevron.right" size={10} weight="semibold" color="var(--tertiary)" />
        </button>
      ) : null}
      <button type="button" className="group-card-action-row" onClick={onRequestDelete}>
        <Text size="body" tone="attention">{tr('Delete group chat')}</Text>
      </button>
    </CardSection>
  )
}
