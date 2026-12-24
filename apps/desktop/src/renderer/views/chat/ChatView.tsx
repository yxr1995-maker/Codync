import { memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { draftOf, isGroup, isWorking, isWorkingIn, type Bot, type BotDraft, type Entry, type ReplyQuote } from '@shared/models'
import { BotAvatar, BotOrGroupAvatar } from '../../components/Avatar'
import { Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Sheet } from '../../components/Overlay'
import { HStack, IconSlot } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { prefs, usePref } from '../../lib/prefs'
import { connectedThrough } from '../../lib/relay-copy'
import { useTr } from '../../lib/use-language'
import { analytics, useScreenViewed } from '../../store/analytics'
import { useStore } from '../../store/context'
import { UpdateNeededCard } from '../UpdateNeededCard'
import { buildChat, showingRoutineRuns, type ChatItem } from './chat-items'
import { GroupTaskFoldRow } from './GroupTaskMessage'
import { ChatLog, useDockHeight } from './ChatLog'
import { ConversationLinkRow } from './ConversationLinkRow'
import { CallConversationView, CallLineRow } from '../call/CallRows'
import { hidingCalls } from '@shared/calls'
import { devServerSummary } from '@shared/dev-servers'
import { ChatRow, TimeSeparator } from './ChatRows'
import { RequestRun } from './PermissionCard'
import { DevServerTitle } from './DevServersSection'
import { WorkingTransition } from './WorkingTransition'
import { reconnectOverlay, reconnectOverlayMs } from '../../store/reconnect-overlay'
import type { Connection } from '../../store/bot-mirror'
import type { ActivityScope } from './activity-presentation'
import { RoutineNotice } from './RoutineNotice'
import { Composer } from './Composer'
import { QueuedMessages } from './QueuedMessages'
import { WorkCapsule } from './WorkCapsule'
import { GroupTurnBanner } from './GroupTurnBanner'
import { fill } from '@shared/fill'
import { outsideQueue, waitingMessages } from './queued-messages'
import { expandSideQuote, sideContext } from '@shared/side-ask'
import { useSidePanelWidth } from './ChatSidePanel'
import { CONVERSATION_MIN } from './side-panel-width'
import { WindowBarSlots } from '../WindowBar'
import { conversationTab, PANEL_VIEWS, threadTab } from '@shared/panel-layout'
import { DetailsPanel, OpenConversation, OpenPanelThread, panelThreads, showPanelView, type DetailsTab } from './DetailsPanel'
import { PanelBarButtons } from './PanelBarButtons'
import { PanelPane, type PaneView } from './PanelPane'
import { RightWorkbenchPane } from './RightWorkbenchPane'
import { FloatingSideAskContent, FloatingSideAskWindow } from './FloatingSideAskWindow'
import { useSideAsk, type SideAskSession } from './use-side-ask'
import { PreviewPanel } from './PreviewPanel'
import { PreviewDocumentMenu } from './PreviewDocumentMenu'
import { attachmentDocumentId, newPreviewTab, usePreviewWorkbench, visualDocumentId, workspaceDocumentId } from './preview-workbench'
import type { PreviewDocument } from './preview-workbench'
import { attachmentPreviewKind } from './attachment-preview'
import { findVisualCardInEntries } from './visual-preview-adapter'
import { VisualZoomPanel } from './VisualCard'
import { pickCardKey, type BubbleVisualCard, type PickSendFn } from './visual-cards'
import type { AttachmentPreviewTarget } from '@shared/preview'
import { isPreviewableName, type PreviewFocus } from '@shared/preview'
import { addPendingReviewNotes } from './review-note-drafts'
import { parsePreviewAnchor } from '@shared/preview-annotations'
import { visualAnnotationDraft } from './visual-annotation-draft'
import { resolveEntryVisuals } from './visual-cards'
import type { GalleryItem } from './gallery-items'
import { buildVerifiedFilePreviewTarget } from './drag-out'
import { applyDocxSelectionReplacement, applyLocalTextRewrite, findMatchingDocxParagraphIndex } from './doc-workbench-utils'
import { findChatPreviewAttachment } from './preview-panel'
import {
  extractChatRightPanelSlots,
  extractFloatingWindowSlots,
  extractFullscreenSlots,
  extractPipSlots,
  pluginSupportsSlot,
  resolveAttachmentViewer,
  type AttachmentViewerChoice,
  type PluginUiSlotEntry,
} from '@shared/plugin-slots'
import { PluginFloatingHost } from './PluginFloatingHost'
import { PluginFullscreenOverlay } from './PluginFullscreenOverlay'
import {
  removeFloatingOrPipById,
  removeFloatingOrPipByPlugin,
  upsertFloatingOrPipSlot,
  type PluginFloatingWindowItem,
  type PluginFullscreenItem,
} from './plugin-floating-state'
import { PluginWorkbenchPanel } from './PluginWorkbenchPanel'
import { PluginChatHostContext, type PluginPreviewAnchor, type PluginSlotOpenTarget } from '../plugin-chat-context'
import {
  fileExtOf,
  isTabularPreviewExt,
  readAttachmentViewerPreference,
  writeAttachmentViewerPreference,
  type PluginWorkbenchTarget,
} from './plugin-workbench'
import {
  ARTIFACT_PLUGIN_TAB_ID,
  artifactPreviewTabIcon,
  effectiveWorkbenchMode as deriveWorkbenchMode,
  toggleWorkbenchMode,
  WORKBENCH_MAX,
  WORKBENCH_MIN,
  type WorkbenchMode,
} from './workbench'
import { TraceView } from './TraceView'
import { workingSteps } from './trace-turns'
import { useReading } from './reading'
import { GroupEditorView } from '../bots/GroupEditorView'
import { BotTemplateView } from '../bots/BotTemplateView'
import { BotEditorView } from '../bots/BotEditorView'
import { FormSheet } from '../marketplace/pieces'
import { CallView } from '../call/CallView'
import { ArtifactView } from '../library/ArtifactView'
import { useDoubleEsc } from './double-esc'
import { RewindDialog, type RewindTarget } from './RewindDialog'
import './chat.css'
import './composer.css'
import './chat-controls.css'

function sameSideQuote(a: ReplyQuote | null, b: ReplyQuote | null): boolean {
  return (a?.id ?? '') === (b?.id ?? '') && (a?.text ?? '') === (b?.text ?? '') && !!a?.part === !!b?.part
}

function conclusionQuote(conclusion: string): ReplyQuote {
  return {
    id: `side-ask:${crypto.randomUUID()}`,
    author: 'side-ask',
    text: conclusion,
    sideAsk: true,
  }
}

/** Brings the latest side conclusion back into the main composer as a native reply quote, or just closes with none. */
function useSideAskBack(onClose: () => void, session: SideAskSession, setReplyTo: (quote: ReplyQuote | null) => void, setComposerFocus: ((update: (value: number) => number) => void) | null) {
  return useCallback(() => {
    if (session.conclusion) {
      setReplyTo(conclusionQuote(session.conclusion))
      setComposerFocus?.((value) => value + 1)
    }
    onClose()
  }, [onClose, session.conclusion, setReplyTo, setComposerFocus])
}

/**
 * One endless conversation with a bot or a group chat. Only deliberate messages show here; tool
 * calls and thinking live in the "Full conversation" sheet. Replying to a message quotes it in the composer.
 */
export const ChatView = memo(function ChatView({ botId }: { botId: string }) {
  const tr = useTr()
  const store = useStore()
  const bot = store.bots.get(botId) ?? null
  const [showTrace, setShowTrace] = useState(false)
  const [replyTo, setReplyTo] = useState<ReplyQuote | null>(null)
  const [rewinding, setRewinding] = useState<RewindTarget | null>(null)
  const cancelReply = useCallback(() => setReplyTo(null), [])
  const restoreReply = useCallback((quote: ReplyQuote) => setReplyTo((current) => current ?? quote), [])
  // The side question the floating window asks, and a rising number that brings its caret there when it opens.
  const [sideQuote, setSideQuote] = useState<ReplyQuote | null>(null)
  const [sideFocus, setSideFocus] = useState(0)
  const allowSideQuestion = !store.mismatch && !!bot
  // A bot's own chat on a computer that rewinds: the user's messages offer going back to them.
  const rewinds = !!bot && !isGroup(bot) && store.hostSupported
  const onRewind = useMemo(() => (rewinds ? (entry: Entry) => setRewinding({ entry, draftKey: botId }) : undefined), [rewinds, botId])
  // Esc twice stops the running turn, as the stop button does.
  useDoubleEsc(!!bot && isWorkingIn(bot, botId) && !store.isOffline, () => store.stop(botId, 'doubleEsc'))
  /** The voice call whose conversation is open (its line's entry id). */
  const [callLine, setCallLine] = useState<string | null>(null)
  const [editingGroup, setEditingGroup] = useState(false)
  const [templateDraft, setTemplateDraft] = useState<BotDraft | null>(null)
  // The right workbench: details, native preview, or a plugin slot.
  // The workbench's mode and documents live in session memory, not in this view: leaving the conversation and
  // coming back keeps the panel and its tabs.
  const workbench = usePreviewWorkbench()
  const storedWorkbenchMode = workbench.getMode(botId)
  const setWorkbenchMode = useCallback((mode: WorkbenchMode | null) => workbench.setMode(botId, mode), [botId, workbench])
  const group = !!bot && isGroup(bot)
  // Opens a file in the panel's preview tabs: one tab per file. A file already open in a tab shows that tab
  // again, with its new anchor; without a file, a new empty tab opens for the user to pick one.
  const openPreviewTab = useCallback((document?: PreviewDocument, focus: PreviewFocus | null = null) => {
    const tab = (document && workbench.tabOfDocument(botId, document.id)) || newPreviewTab()
    if (document) workbench.showInTab(botId, tab, document, focus)
    else workbench.openTab(botId, tab)
    showPanelView(botId, tab)
    setWorkbenchMode('details')
  }, [botId, setWorkbenchMode, workbench])
  const previewDocuments = workbench.documentsFor(botId)
  const activeDocument = workbench.activeDocument(botId)
  const [pluginTarget, setPluginTarget] = useState<PluginWorkbenchTarget | null>(null)
  const [floatingSlots, setFloatingSlots] = useState<PluginFloatingWindowItem[]>([])
  const [fullscreenSlot, setFullscreenSlot] = useState<PluginFullscreenItem | null>(null)
  const [visualTarget, setVisualTarget] = useState<{ card: BubbleVisualCard; entryId: string; index: number } | null>(null)
  const effectiveWorkbenchMode = deriveWorkbenchMode(storedWorkbenchMode, {
    hasPreviewDocuments: previewDocuments.length > 0,
    hasPluginTarget: pluginTarget !== null,
    hasVisualTarget: visualTarget !== null,
  })
  const [sentPickCards, setSentPickCards] = useState<Set<string>>(() => new Set())
  const activityScope: ActivityScope | null = bot && isGroup(bot) ? { groupId: bot.id } : null
  const [composerFocus, setComposerFocus] = useState(0)
  const [panelFilled, setPanelFilled] = useState(false)
  const [previewChoosing, setPreviewChoosing] = useState(false)
  const [calling, setCalling] = useState(false)
  const [callSpeaking, setCallSpeaking] = useState(false)
  const interruptCall = useRef<(() => void) | null>(null)
  const [routineId, setRoutineId] = useState<string | null>(null)
  // A group member's settings, opened from its notice.
  const [editingMember, setEditingMember] = useState<string | null>(null)
  const [routineRequest, setRoutineRequest] = useState(0)
  const root = useRef<HTMLDivElement>(null)
  const dock = useRef<HTMLDivElement>(null)
  const sidePanel = useModel(store.sidePanels).get(botId)
  const artifactId = sidePanel.artifact
  const [artifactKept, setArtifactKept] = useState(() => store.sidePanels.get(botId).artifact !== null)
  const setArtifactId = useCallback((id: string | null) => {
    setArtifactKept(false)
    store.sidePanels.set(botId, { artifact: id })
  }, [botId, store.sidePanels])
  const [detailsWidth, setDetailsWidth] = usePref(prefs.detailsPanelWidth)
  // Beside the conversation whenever both fit; otherwise the conversation keeps its width and the panel sits over its
  // trailing edge, never taking the whole window.
  const panel = useSidePanelWidth(root, CONVERSATION_MIN, detailsWidth, WORKBENCH_MIN, WORKBENCH_MAX)
  const [floatingSideAsk, setFloatingSideAsk] = useState(false)
  // The chat window remounts this per conversation (`key`), so each one opened counts.
  useScreenViewed('chat')

  useDockHeight(root, dock)

  const panelOpen = effectiveWorkbenchMode !== null
  const covers = !panel.beside || ((effectiveWorkbenchMode === 'details' && panelFilled) || (effectiveWorkbenchMode === 'preview' && panelFilled))
  const covered = panelOpen && covers
  const chatEntries = store.allEntries(botId)
  const sideContextLines = useMemo(() => sideContext(chatEntries, bot?.name ?? ''), [botId, bot?.name, chatEntries])
  const sideAsk = useSideAsk(botId, sideContextLines, group)
  // Every way into a side question — a message's action, the `/` menu, a typed `/side …` — opens this one window,
  // carrying the quoted message when there is one and asking at once when the typed command had a question.
  const showSideAsk = useCallback((quote: ReplyQuote | null, question?: string): boolean => {
    const expanded = expandSideQuote(quote, chatEntries)
    if (!floatingSideAsk || !sameSideQuote(sideQuote, expanded) || (!!question && !expanded && sideAsk.turns.length > 0)) {
      sideAsk.clear()
    }
    setFloatingSideAsk(true)
    setSideFocus((focus) => focus + 1)
    if (question) {
      if (sideAsk.ask(question, expanded, { supersede: true })) {
        setSideQuote(null)
        return true
      }
      setSideQuote(expanded)
      return false
    }
    setSideQuote(expanded)
    return true
  }, [chatEntries, floatingSideAsk, sideAsk, sideQuote])
  const startSideQuestion = useCallback((quote: ReplyQuote) => { showSideAsk(quote) }, [showSideAsk])
  const openSideAsk = useCallback((question?: string, quote?: ReplyQuote | null) => showSideAsk(quote ?? null, question), [showSideAsk])
  const closeSideAsk = useCallback(() => {
    sideAsk.clear()
    setFloatingSideAsk(false)
    setSideQuote(null)
  }, [sideAsk])
  const toggleSideAsk = useCallback(() => {
    if (floatingSideAsk) closeSideAsk()
    else showSideAsk(null)
  }, [floatingSideAsk, closeSideAsk, showSideAsk])
  useEffect(() => {
    setFloatingSideAsk(false)
    setSideQuote(null)
  }, [botId])
  const bringSideAskBack = useSideAskBack(closeSideAsk, sideAsk, setReplyTo, setComposerFocus)
  // Read only while the conversation shows, and never under an open artifact.
  useReading(store, botId, panel.measured && !covered && artifactId === null)
  const bar = useContext(WindowBarSlots)
  const toggleWorkbench = useCallback((mode: WorkbenchMode) => {
    setArtifactId(null)
    setPanelFilled(false)
    setPreviewChoosing(false)
    setWorkbenchMode(toggleWorkbenchMode(storedWorkbenchMode, mode))
  }, [setWorkbenchMode, storedWorkbenchMode])
  const focusFromAnchor = (relativePath: string, anchor: PluginPreviewAnchor | null | undefined) => {
    if (!anchor) return null
    if (anchor.sheet) return { relativePath, sheet: anchor.sheet, row: anchor.row ?? 1, column: anchor.column ?? 1 }
    if (anchor.page) {
      return {
        relativePath,
        page: anchor.page,
        ...(anchor.selectionRectsPt?.length ? { selectionRectsPt: anchor.selectionRectsPt } : {}),
        ...(anchor.pageWidthPt ? { pageWidthPt: anchor.pageWidthPt } : {}),
        ...(anchor.pageHeightPt ? { pageHeightPt: anchor.pageHeightPt } : {}),
      }
    }
    if (anchor.paragraph) return { relativePath, paragraph: anchor.paragraph, ...(anchor.query ? { query: anchor.query } : {}) }
    if (anchor.line) return { relativePath, line: anchor.line, ...(anchor.query ? { query: anchor.query } : {}) }
    if (anchor.query) return { relativePath, page: 1, query: anchor.query }
    return null
  }
  const openVisual = useCallback((card: BubbleVisualCard, entryId: string, index: number, focus: PreviewFocus | null = null) => {
    const document: PreviewDocument = {
      id: visualDocumentId(botId, entryId, index),
      source: 'visual',
      path: card.title,
      visual: { botId, entryId, index, card },
    }
    setArtifactId(null)
    setPluginTarget(null)
    setVisualTarget(null)
    setPanelFilled(false)
    setPreviewChoosing(false)
    if (group) {
      workbench.openDocument(botId, document, focus)
      setWorkbenchMode('preview')
    } else openPreviewTab(document, focus)
  }, [botId, group, openPreviewTab, setWorkbenchMode, workbench])
  const markPickSent = useCallback((key: string) => {
    setSentPickCards((prev) => {
      if (prev.has(key)) return prev
      const next = new Set(prev)
      next.add(key)
      return next
    })
  }, [])
  const sendVisualPick = useCallback((text: string) => store.send(text, botId), [store, botId])
  const draftText = useCallback((text: string) => {
    store.composerDrafts.set(botId, text)
    setComposerFocus((value) => value + 1)
  }, [store, botId])
  const toggleDetails = useCallback(() => toggleWorkbench('details'), [toggleWorkbench])
  const openNativeAttachment = useCallback((target: AttachmentPreviewTarget, anchor?: PluginPreviewAnchor) => {
    const document: PreviewDocument = {
      id: attachmentDocumentId(botId, target),
      source: 'attachment',
      path: target.name,
      attachment: target,
    }
    setPluginTarget(null)
    setVisualTarget(null)
    setPanelFilled(false)
    setPreviewChoosing(false)
    if (group) {
      workbench.openDocument(botId, document, focusFromAnchor(target.name, anchor))
      setWorkbenchMode('preview')
    } else openPreviewTab(document, focusFromAnchor(target.name, anchor))
  }, [botId, group, openPreviewTab, setWorkbenchMode, workbench])
  const openPluginAttachment = useCallback(async (target: AttachmentPreviewTarget, choice: Extract<AttachmentViewerChoice, { kind: 'plugin' }>) => {
    setPanelFilled(false)
    let handleUrl: string | undefined
    try {
      const handle = await window.codync.plugins.issueAttachmentHandle(
        store.computer.id,
        choice.viewer.pluginId,
        choice.viewer.bundleHash,
        {
          botId: target.botId,
          id: target.uploadId,
          attachmentId: target.uploadId,
          entryId: target.entryId ?? target.uploadId,
          source: target.source ?? 'uploads',
        },
        target.botId,
      )
      handleUrl = handle.url
    } catch {
      // Fall back to native preview when a handle cannot be issued.
      openNativeAttachment(target)
      return
    }
    setPluginTarget({
      kind: 'attachment-viewer',
      viewer: choice.viewer,
      attachment: target,
      handleUrl,
      remountKey: Date.now(),
    })
    setWorkbenchMode('plugin')
  }, [openNativeAttachment, setWorkbenchMode, store.computer.id])
  const openAttachment = useCallback((target: AttachmentPreviewTarget, anchor?: PluginPreviewAnchor) => {
    const ext = fileExtOf(target.name)
    if (isTabularPreviewExt(ext)) {
      openNativeAttachment(target, anchor)
      return
    }
    const pref = readAttachmentViewerPreference(ext)
    const preferNative = pref === 'native'
    const resolution = resolveAttachmentViewer({
      plugins: store.plugins,
      computerId: store.computer.id,
      fileName: target.name,
      userPreferencePluginId: preferNative ? null : pref,
      preferNative,
    })
    if (resolution.kind === 'plugin' && !anchor) {
      void openPluginAttachment(target, { kind: 'plugin', viewer: resolution.viewer })
      return
    }
    if (resolution.kind === 'native' || anchor || isPreviewableName(target.name) || attachmentPreviewKind(target.name) === 'image') {
      openNativeAttachment(target, anchor)
      return
    }
    // Download-only: leave workbench alone; caller cards keep their download control.
  }, [openNativeAttachment, openPluginAttachment, store.computer.id, store.plugins])
  const openPreviewPath = useCallback((target: string, explicitAnchor?: PluginPreviewAnchor) => {
    const parsed = explicitAnchor ? null : parsePreviewAnchor(target)
    const anchor = explicitAnchor ?? parsed ?? undefined
    const relativePath = explicitAnchor ? target : (parsed?.relativePath ?? target)
    if (parsed?.visual) {
      const visualHit = findVisualCardInEntries(chatEntries, botId, relativePath)
      if (visualHit) {
        openVisual(visualHit.card, visualHit.entryId, visualHit.index, {
          relativePath,
          visual: parsed.visual,
          target: parsed.target ?? 'card',
          ...(parsed.label ? { label: parsed.label } : {}),
        })
        return
      }
    }
    const attachment = findChatPreviewAttachment(chatEntries, botId, relativePath)
    if (attachment) {
      if (attachmentPreviewKind(attachment.name) === 'image') {
        openNativeAttachment(attachment, anchor)
      } else {
        openAttachment(attachment, anchor)
      }
      return
    }
    setPluginTarget(null)
    setVisualTarget(null)
    const document: PreviewDocument = {
      id: workspaceDocumentId(botId, relativePath),
      source: 'workspace',
      path: relativePath,
    }
    setPanelFilled(false)
    setPreviewChoosing(false)
    if (group) {
      workbench.openDocument(botId, document, focusFromAnchor(relativePath, anchor))
      setWorkbenchMode('preview')
    } else openPreviewTab(document, focusFromAnchor(relativePath, anchor))
  }, [botId, chatEntries, group, openAttachment, openNativeAttachment, openPreviewTab, openVisual, setWorkbenchMode, workbench])

  const annotateVisual = useCallback((card: BubbleVisualCard) => {
    addPendingReviewNotes(botId, [visualAnnotationDraft(card, botId)])
  }, [botId])
  const openGalleryItem = useCallback((item: GalleryItem) => {
    if (item.source === 'verifiedFile' && item.relativePath) {
      openPreviewPath(buildVerifiedFilePreviewTarget({ relativePath: item.relativePath, line: item.line, page: item.page, sheet: item.sheet }))
      return
    }
    if ((item.source === 'attachment' || item.source === 'sharedFile') && item.uploadId) {
      const target: AttachmentPreviewTarget = {
        botId: item.botId,
        uploadId: item.uploadId,
        name: item.name,
        ...(item.entryId ? { entryId: item.entryId } : {}),
        ...(item.source === 'sharedFile' && item.entryId && item.sha256 && item.size !== undefined
          ? { shared: { entryId: item.entryId, size: item.size, sha256: item.sha256 } }
          : {}),
      }
      if (item.kind === 'image' || attachmentPreviewKind(item.name) === 'image') {
        openNativeAttachment(target)
      } else {
        openAttachment(target)
      }
      return
    }
    if (item.source !== 'visual' || !item.entryId) return
    const entry = chatEntries.find((candidate) => candidate.id === item.entryId)
    if (!entry) return
    const cards = resolveEntryVisuals(entry).cards
    if (typeof item.visualIndex === 'number' && item.visualIndex >= 0 && item.visualIndex < cards.length) {
      openVisual(cards[item.visualIndex]!, item.entryId, item.visualIndex)
      return
    }
    const index = cards.findIndex((candidate) => candidate.title === item.name)
    if (index >= 0) openVisual(cards[index]!, item.entryId, index)
  }, [chatEntries, botId, openAttachment, openNativeAttachment, openPreviewPath, openVisual])
  const openRightPanelPlugin = useCallback((
    slot: ReturnType<typeof extractChatRightPanelSlots>[number],
    commandContext?: { command: string; args: string; botId: string; pluginId: string; slotTarget?: string },
  ) => {
    setArtifactId(null)
    setPanelFilled(false)
    setPreviewChoosing(false)
    setPluginTarget({ kind: 'chat-right-panel', slot, remountKey: Date.now(), commandContext })
    setWorkbenchMode('plugin')
  }, [setWorkbenchMode])
  const rightPanelSlots = useMemo(
    () => extractChatRightPanelSlots(store.computer.id, store.plugins),
    [store.computer.id, store.plugins],
  )
  const expandPluginPreview = useCallback((args: { pluginId: string; entry: string; title: string; state?: unknown }) => {
    const plugin = store.plugins.find((p) => p.id === args.pluginId)
    const bundleHash = plugin?.ui?.bundleHash
    if (!bundleHash) return
    setArtifactId(null)
    setVisualTarget(null)
    setPanelFilled(false)
    setPreviewChoosing(false)
    setPluginTarget({
      kind: 'chat-right-panel',
      slot: {
        key: `plugin-preview:${store.computer.id}:${args.pluginId}:${args.entry}`,
        computerId: store.computer.id,
        pluginId: args.pluginId,
        bundleHash,
        entry: args.entry,
        title: args.title,
        icon: 'doc.text',
      },
      remountKey: Date.now(),
      ...(args.state !== undefined ? { commandContext: { command: 'expand', args: '', botId, pluginId: args.pluginId, state: args.state } as { command: string; args: string; botId: string; pluginId: string } } : {}),
    })
    setWorkbenchMode('plugin')
  }, [botId, setWorkbenchMode, store.computer.id, store.plugins])
  const devServers = devServerSummary(bot?.devServers ?? [])
  // The title's port leads to its row, whichever page the inspector was left on.
  const openFromTitle = useCallback(() => {
    if (devServers.kind !== 'none') showPanelView(botId, 'details')
    toggleDetails()
  }, [botId, devServers.kind, toggleDetails])

  useEffect(
    () =>
      window.codync.app.onCommand((c) => {
        if (c.kind === 'toggleDetails') toggleDetails()
        if (c.kind === 'toggleSideAsk') toggleSideAsk()
      }),
    [toggleDetails, toggleSideAsk],
  )

  const openTrace = useCallback(() => setShowTrace(true), [])
  const openArtifact = useCallback((id: string) => {
    setArtifactId(id)
    // The artifact takes the conversation; close a covering workbench or preview/plugin pane, while keeping a beside
    // details panel open alongside the artifact.
    if (!panel.beside || effectiveWorkbenchMode !== 'details') setWorkbenchMode(null)
    setPanelFilled(false)
  }, [effectiveWorkbenchMode, panel.beside, setArtifactId, setWorkbenchMode])

  const showDetails = useCallback((tab: DetailsTab) => {
    showPanelView(botId, tab)
    setWorkbenchMode('details')
    setPanelFilled(false)
  }, [botId, setWorkbenchMode])
  // A thread of this bot's (a `Planning · …` notice's) opens as a tab of the panel, beside the conversation.
  const openPanelThread = useCallback((taskId: string) => {
    const found = panelThreads(store.bots.get(botId)).some((t) => t.id === taskId)
    if (found) showDetails(threadTab(taskId))
    return found
  }, [store, botId, showDetails])

  // A conversation between bots opens beside the chat; a group has no panel tabs, so there it takes the window.
  const openConversation = useCallback((id: string) => (group ? store.setSelection(id) : showDetails(conversationTab(id))), [group, store, showDetails])

  const presentRoutine = useCallback((id: string | null) => {
    setRoutineId(id)
    setRoutineRequest((r) => r + 1)
    showDetails('details')
  }, [showDetails])

  // This bot's Agent card is on the Settings tab; a group member's is in its settings.
  const presentAgent = useCallback((id: string) => (id === botId ? showDetails('settings') : setEditingMember(id)), [botId, showDetails])
  // The capsule opens what the bot does.
  const openWork = useCallback(() => showDetails('details'), [showDetails])
  // The chat beside the panel at the card a task that needs the user waits on (the one its row reads).
  const [reveal, setReveal] = useState<Reveal | null>(null)
  const openCard = useCallback((taskId: string) => {
    if (!panel.beside) setWorkbenchMode(null)
    setPanelFilled(false)
    setReveal({ taskId })
  }, [panel.beside, setWorkbenchMode])
  const jumpToMessage = useCallback((messageId: string) => {
    if (!panel.beside) setWorkbenchMode(null)
    setPanelFilled(false)
    setReveal({ entryId: messageId })
  }, [panel.beside, setWorkbenchMode])
  useEffect(() => {
    setFloatingSlots([])
    setFullscreenSlot(null)
  }, [botId])

  const openPluginSlotTarget = useCallback((args: {
    slot: PluginSlotOpenTarget
    pluginId: string
    entry: string
    title: string
    icon?: string
    width?: number
    height?: number
    state?: unknown
    toolContext?: unknown
  }) => {
    const plugin = store.plugins.find((p) => p.id === args.pluginId)
    if (!plugin?.ui?.bundleHash) return
    if (args.slot === 'chat-right-panel') {
      openRightPanelPlugin(
        {
          key: `plugin:${store.computer.id}:${args.pluginId}:chat-right-panel`,
          computerId: store.computer.id,
          pluginId: args.pluginId,
          bundleHash: plugin.ui.bundleHash,
          entry: args.entry || plugin.ui?.entry || 'index.html',
          title: args.title || plugin.name || args.pluginId,
          icon: args.icon || 'puzzlepiece',
        },
        args.toolContext as { command: string; args: string; botId: string; pluginId: string; slotTarget?: string } | undefined,
      )
      return
    }
    if (args.slot === 'fullscreen') {
      setFullscreenSlot({
        id: `fullscreen:${args.pluginId}:${args.entry || 'index.html'}`,
        pluginId: args.pluginId,
        entry: args.entry || plugin.ui?.entry || 'index.html',
        title: args.title || plugin.name || args.pluginId,
        icon: args.icon || 'puzzlepiece',
        toolContext: args.toolContext,
      })
      return
    }
    setFloatingSlots((prev) =>
      upsertFloatingOrPipSlot(prev, {
        slot: args.slot === 'pip' ? 'pip' : 'floating-window',
        pluginId: args.pluginId,
        entry: args.entry || plugin.ui?.entry || 'index.html',
        title: args.title || plugin.name || args.pluginId,
        icon: args.icon || 'puzzlepiece',
        width: args.width,
        height: args.height,
        toolContext: args.toolContext,
      }),
    )
  }, [openRightPanelPlugin, store.computer.id, store.plugins])

  const closePluginSlotTarget = useCallback((args: { pluginId: string; slot?: PluginSlotOpenTarget }) => {
    if (!args.slot || args.slot === 'fullscreen') {
      setFullscreenSlot((prev) => (prev?.pluginId === args.pluginId ? null : prev))
    }
    if (!args.slot || args.slot === 'floating-window' || args.slot === 'pip') {
      setFloatingSlots((prev) =>
        removeFloatingOrPipByPlugin(
          prev,
          args.pluginId,
          args.slot === 'floating-window' || args.slot === 'pip' ? args.slot : undefined,
        ),
      )
    }
    if (!args.slot || args.slot === 'chat-right-panel') {
      setPluginTarget((prev) => {
        const prevId =
          prev?.kind === 'attachment-viewer' ? prev.viewer.pluginId : prev?.slot.pluginId
        if (prevId === args.pluginId) {
          setWorkbenchMode(storedWorkbenchMode === 'plugin' ? null : storedWorkbenchMode)
          return null
        }
        return prev
      })
    }
  }, [setWorkbenchMode, storedWorkbenchMode])

  const pluginChatHostActions = useMemo(() => ({
    botId,
    openSlot: openPluginSlotTarget,
    closeSlot: closePluginSlotTarget,
    expandToPreview: expandPluginPreview,
    openPreviewPath,
    openAttachmentTarget: openAttachment,
    jumpToMessage,
    focusComposer: () => setComposerFocus((value) => value + 1),
  }), [botId, closePluginSlotTarget, expandPluginPreview, jumpToMessage, openAttachment, openPluginSlotTarget, openPreviewPath])
  const member = editingMember ? store.bots.get(editingMember) : undefined

  const ownPanelViews = useMemo(
    () => (group ? [] : PANEL_VIEWS.filter((v) => (v.id !== 'library' && v.id !== 'terminal') || store.hostSupported)),
    [group, store.hostSupported],
  )
  const closeTempWorkbench = useCallback(() => {
    setPluginTarget(null)
    setPreviewChoosing(false)
    setWorkbenchMode(null)
  }, [setWorkbenchMode])
  const switchTempToPanelView = useCallback((id: string) => {
    showPanelView(botId, id as DetailsTab)
    setPluginTarget(null)
    setPreviewChoosing(false)
    setWorkbenchMode('details')
  }, [botId, setWorkbenchMode])

  const renderTempPanelPane = (tempView: PaneView, content: React.ReactNode) => (
    <div className="details-panel">
      <div className="details-page">
        <div className="details-panes">
          <PanelPane
            tempArtifact
            pane={{ tabs: [tempView.id], shown: previewChoosing ? null : tempView.id }}
            views={[tempView, ...ownPanelViews]}
            first
            flush
            show={(id) => {
              if (id === tempView.id) setPreviewChoosing(false)
              else switchTempToPanelView(id)
            }}
            close={() => closeTempWorkbench()}
            choose={() => setPreviewChoosing(true)}
          >
            {content}
          </PanelPane>
        </div>
      </div>
    </div>
  )

  const previewTabViews: PaneView[] = previewDocuments.map((document) => ({
    id: document.id,
    label: document.source === 'visual' ? (document.visual?.card.title ?? document.path) : (document.path.split(/[\\/]/).at(-1) ?? document.path),
    title: document.source === 'visual' ? (document.visual?.card.title ?? document.path) : document.path,
    icon: document.source === 'visual' ? 'chart.bar' : artifactPreviewTabIcon(document.path),
    verbatim: true,
  }))
  const openWorkspaceDocument = useCallback((path: string) => {
    const document: PreviewDocument = { id: workspaceDocumentId(botId, path), source: 'workspace', path }
    if (group) {
      workbench.openDocument(botId, document, null)
      setWorkbenchMode('preview')
    } else openPreviewTab(document)
  }, [botId, group, openPreviewTab, setWorkbenchMode, workbench])
  const previewMenu = (effectiveWorkbenchMode === 'preview' ? (
    <PreviewDocumentMenu
      botId={botId}
      documents={previewDocuments}
      activeId={activeDocument?.id ?? null}
      views={ownPanelViews}
      entries={chatEntries}
      openDocument={openWorkspaceDocument}
      activateDocument={(id) => workbench.activateDocument(botId, id)}
      openView={switchTempToPanelView}
      onOpenGalleryItem={openGalleryItem}
    />
  ) : undefined)
  const previewTabs = effectiveWorkbenchMode === 'preview' ? previewDocuments.map((document) => ({
    ...document,
    view: previewTabViews.find((view) => view.id === document.id)!,
  })) : []
  const pluginTabTitle = pluginTarget
    ? (pluginTarget.kind === 'attachment-viewer' ? pluginTarget.viewer.title : pluginTarget.slot.title)
    : ''
  const pluginTabIcon = pluginTarget
    ? ((pluginTarget.kind === 'attachment-viewer' ? pluginTarget.viewer.icon : pluginTarget.slot.icon) ?? 'puzzlepiece.extension')
    : 'puzzlepiece.extension'
  const pluginTabView: PaneView = {
    id: ARTIFACT_PLUGIN_TAB_ID,
    label: pluginTabTitle,
    icon: pluginTabIcon,
    verbatim: true,
  }

  const shareBot = () => {
    if (bot) setTemplateDraft(draftOf(bot))
  }
  const details = (
    <DetailsPanel
      key={routineRequest}
      botId={botId}
      routineId={routineId}
      docked={bar.end !== null}
      editGroup={() => setEditingGroup(true)}
      openArtifact={openArtifact}
      openCard={openCard}
      share={shareBot}
      close={() => setWorkbenchMode(null)}
      focusComposer={() => setComposerFocus((value) => value + 1)}
      openPreview={openPreviewPath}
      onJumpToMessage={jumpToMessage}
      onSendToSideAsk={(text) => showSideAsk({ id: 'doc-selection', author: 'Document', text, part: true })}
      onComposerDraft={draftText}
      onSendText={store.mismatch ? undefined : sendVisualPick}
      sentPickCards={sentPickCards}
      onMarkPickSent={markPickSent}
      onOpenGalleryItem={openGalleryItem}
    />
  )

  const activeDraftForSideAsk = workbench.activeDraftDocument(botId)
  const canApplySideAskToDraft = Boolean(
    !store.mismatch
    && activeDraftForSideAsk
    && activeDraftForSideAsk.source === 'workspace'
    && workbench.documentRole(botId, activeDraftForSideAsk.id) === 'draft',
  )
  const applySideAskToDraft = useCallback(async (answerText: string) => {
    const draft = workbench.activeDraftDocument(botId)
    if (!draft || draft.source !== 'workspace') {
      throw new Error(tr('Set an Active Draft first before applying.'))
    }
    const client = await store.ready()
    const current = await client.previewRead(botId, draft.path)
    const excerpt = sideQuote?.text?.trim() ?? ''
    if (current.kind === 'document') {
      const next = excerpt
        ? applyLocalTextRewrite({ content: current.content, selectedText: excerpt, replacement: answerText.trim() })
        : `${current.content.trimEnd()}\n\n${answerText.trim()}\n`
      if (next === null) {
        throw new Error(tr('Could not locate selected excerpt in draft.'))
      }
      await client.previewWrite(botId, draft.path, next, {
        ...(current.sha256 ? { baseSha256: current.sha256 } : {}),
        revisionLabel: 'Side-ask apply',
      })
      openPreviewPath(draft.path)
      window.dispatchEvent(new CustomEvent('codync:preview-reload', { detail: { botId, relativePath: draft.path } }))
      return
    }
    if (current.kind === 'docx') {
      if (!excerpt) {
        throw new Error(tr('Select a paragraph excerpt in the .docx draft before applying.'))
      }
      const pIdx = findMatchingDocxParagraphIndex(current.paragraphs ?? [], excerpt)
      if (pIdx === null) {
        throw new Error(tr('Could not locate selected excerpt in draft.'))
      }
      const targetPara = (current.paragraphs ?? []).find((p) => p.index === pIdx)
      if (!targetPara) throw new Error(tr('Paragraph not found.'))
      const nextPara = applyDocxSelectionReplacement(targetPara.text, excerpt, answerText.trim())
      await client.previewPatchDocx(
        botId,
        draft.path,
        [{ paragraphIndex: pIdx, expectedOldText: targetPara.text, newText: nextPara }],
        { ...(current.sha256 ? { baseSha256: current.sha256 } : {}), revisionLabel: 'Side-ask apply' },
      )
      openPreviewPath(draft.path)
      window.dispatchEvent(new CustomEvent('codync:preview-reload', { detail: { botId, relativePath: draft.path } }))
      return
    }
    throw new Error(tr('Active Draft must be a text or .docx workspace document.'))
  }, [botId, openPreviewPath, sideQuote?.text, store, tr, workbench])

  return (
    <PluginChatHostContext.Provider value={pluginChatHostActions}>
    <div className="chat-view" ref={root}>
      {/* The conversation is never unmounted; a maximized details panel takes it out of the keyboard's reach, while
          an open artifact only inerts the chat underlay behind it so the artifact viewer itself stays interactive. */}
      <div className="conversation" inert={covered}>
        <div className="conversation-underlay" inert={!!artifactId}>
        <div className="top-chrome">
          <div className="scroll-edge top top-fade" />
          {/* The window's bar holds the bot, what runs it, and the panel's toggle with the open panel's own buttons
              before it; nothing while another page covers the conversation. */}
          {bar.end ? createPortal(<PanelBarButtons
            botId={botId}
            open={panelOpen && !!bot}
            mode={effectiveWorkbenchMode}
            filled={covers}
            setFilled={(effectiveWorkbenchMode === 'details' || effectiveWorkbenchMode === 'preview') && panel.beside ? setPanelFilled : undefined}
            share={effectiveWorkbenchMode === 'details' && !group ? shareBot : undefined}
            toggle={toggleDetails}
            pluginSlots={rightPanelSlots}
            activePluginKey={pluginTarget?.kind === 'chat-right-panel' ? pluginTarget.slot.key : null}
            openPluginSlot={openRightPanelPlugin}
          />, bar.end) : null}
          {bar.title ? createPortal(<>
          <button className={`title-pill ${calling ? 'hidden-by-call' : ''}`} inert={calling} onClick={openFromTitle} aria-label={tr('{name}, view details').replaceAll('{name}', () => bot?.name ?? tr('Conversation'))} title={tr('View conversation details')}>
            <HStack as="span" gap={7}>
              {bot ? <BotOrGroupAvatar bot={bot} members={isGroup(bot) ? store.members(bot) : []} size={22} /> : null}
              <Text size="body" weight="medium" tone="text" truncate>{bot?.name ?? ''}</Text>
              <DevServerTitle summary={devServers} />
              {/* Grok Bot's hint on hover: the pill opens the details. */}
              <span className="title-pill-chevron">
                <Icon name="chevron.right" size={10} weight="semibold" color="var(--secondary)" />
              </span>
            </HStack>
            {store.shownConnection.kind !== 'online' || store.mismatch ? <ConnectionSubtitle /> : null}
            <ReconnectOverlay connection={store.connection} />
          </button>
          </>, bar.title) : null}
        </div>
        {/* An update card takes the composer's place, so there's nothing to reply with. */}
        <OpenConversation.Provider value={openConversation}>
          <OpenPanelThread.Provider value={openPanelThread}>
            <Transcript botId={botId} reveal={reveal} preserveScroll={panelOpen || covered} activityScope={activityScope} openTrace={openTrace} onReply={store.mismatch ? undefined : setReplyTo} onRestoreReply={restoreReply} onSideQuestion={allowSideQuestion ? startSideQuestion : undefined} onRewind={onRewind} openRoutine={presentRoutine} openAgent={presentAgent} openArtifact={openArtifact} openCall={setCallLine} openAttachmentPreview={openAttachment} openPluginSlot={openRightPanelPlugin} onComposerDraft={draftText} onSendText={store.mismatch ? undefined : sendVisualPick} onExpandVisual={openVisual} sentPickCards={sentPickCards} onMarkPickSent={markPickSent} openPreview={openPreviewPath} onAnnotateVisual={annotateVisual} />
          </OpenPanelThread.Provider>
        </OpenConversation.Provider>
        <div className="composer-dock" ref={dock}>
          <div className="scroll-edge bottom composer-fade" />
          {store.mismatch ? (
            <div className="composer-update-needed">
              <UpdateNeededCard />
            </div>
          ) : artifactId ? null : (
            // The artifact over the chat has its own box (two would both take the voice shortcut).
            <>
              <WorkCapsule botId={botId} open={openWork} />
              <GroupTurnBanner botId={botId} />
              <QueuedMessages botId={botId} restoreReply={setReplyTo} />
              <Composer
                botId={botId}
                reply={replyTo}
                cancelReply={cancelReply}
                recallLast={() => store.recallLast(waitingMessages(hidingCalls(store.allEntries(botId)), !!bot && isWorking(bot)).at(-1), { draftKey: botId, restoreReply: setReplyTo })
                  || store.recallStopped(bot, { draftKey: botId, restoreReply: setReplyTo })}
                onCall={!calling && bot ? () => setCalling(true) : null}
                onInterrupt={callSpeaking ? () => interruptCall.current?.() : null}
                onSideAsk={openSideAsk}
                focusRequest={composerFocus}
                onOpenGalleryItem={openGalleryItem}
                onPluginSlash={(invocation) => {
                  const slotTarget = invocation.slotTarget
                  if (slotTarget === 'floating-window' || slotTarget === 'pip' || slotTarget === 'fullscreen') {
                    const plugin = store.plugins.find((row) => row.id === invocation.pluginId)
                    if (pluginSupportsSlot(plugin, slotTarget)) {
                      const ctx = { chatKind: group ? 'group' : 'single', botId, platform: 'desktop' }
                      const match =
                        slotTarget === 'floating-window'
                          ? extractFloatingWindowSlots(store.computer.id, store.plugins, ctx).find((s) => s.pluginId === invocation.pluginId)
                          : slotTarget === 'pip'
                            ? extractPipSlots(store.computer.id, store.plugins, ctx).find((s) => s.pluginId === invocation.pluginId)
                            : extractFullscreenSlots(store.computer.id, store.plugins, ctx).find((s) => s.pluginId === invocation.pluginId)
                      openPluginSlotTarget({
                        slot: slotTarget,
                        pluginId: invocation.pluginId,
                        entry: match?.entry || plugin?.ui?.entry || 'index.html',
                        title: match?.title || plugin?.name || invocation.pluginId,
                        icon: match?.icon,
                        width: match?.width,
                        height: match?.height,
                        toolContext: invocation,
                      })
                      return
                    }
                  }
                  const panelSlot = rightPanelSlots.find((slot) => slot.pluginId === invocation.pluginId)
                  if (panelSlot && (!slotTarget || slotTarget === 'chat-right-panel')) {
                    openRightPanelPlugin(panelSlot, invocation)
                    return
                  }
                  if (invocation.slotTarget === 'draft') {
                    const drafted = invocation.args ? `/${invocation.command} ${invocation.args}` : `/${invocation.command} `
                    store.composerDrafts.set(botId, drafted)
                    setComposerFocus((value) => value + 1)
                    return
                  }
                  const plugin = store.plugins.find((row) => row.id === invocation.pluginId)
                  const uiHash = plugin?.ui?.bundleHash ?? ''
                  void window.codync.plugins
                    .bridgeCall(
                      store.computer.id,
                      invocation.pluginId,
                      uiHash,
                      'plugin.call',
                      {
                        method: 'command/invoke',
                        params: {
                          command: invocation.command,
                          args: invocation.args,
                          botId: invocation.botId,
                        },
                      },
                      invocation.botId,
                    )
                    .then((res) => {
                      const draft = (res as { draft?: unknown } | null)?.draft
                      if (typeof draft === 'string') {
                        store.composerDrafts.set(botId, draft)
                        setComposerFocus((value) => value + 1)
                      }
                    })
                    .catch((err: unknown) => {
                      console.warn('[plugin] command/invoke failed', err)
                    })
                }}
              />
            </>
          )}
        </div>
        {calling ? (
          <div className="call-overlay">
            <CallView botId={botId} onSpeaking={setCallSpeaking} interrupt={interruptCall} onEnd={() => setCalling(false)} />
          </div>
        ) : null}
        </div>
        {artifactId ? <ArtifactView botId={botId} artifactId={artifactId} kept={artifactKept} close={() => setArtifactId(null)} /> : null}
      </div>
      <RightWorkbenchPane
        open={panelOpen}
        filled={covers}
        width={panel.width}
        max={panel.max}
        mode={effectiveWorkbenchMode}
        onResize={(w) => setDetailsWidth(panel.dragged(w))}
      >
        {effectiveWorkbenchMode === 'preview' ? (
          previewTabs.length ? (
            <div className="details-panel">
              <div className="details-page">
                <div className="details-panes">
                  <PanelPane
                    tempArtifact
                    pane={{ tabs: previewTabs.map((tab) => tab.id), shown: activeDocument?.id ?? previewTabs[0]!.id }}
                    views={previewTabViews}
                    first
                    flush
                    show={(id) => workbench.activateDocument(botId, id)}
                    close={(id) => {
                      workbench.closeDocument(botId, id)
                      if (!workbench.documentsFor(botId).length) setWorkbenchMode(null)
                    }}
                    menu={previewMenu}
                  >
                    <PreviewPanel
                      key={activeDocument?.id ?? previewTabs[0]!.id}
                      botId={botId}
                      documentId={activeDocument?.id ?? null}
                      initialPath={activeDocument?.source === 'workspace' ? activeDocument.path : null}
                      focus={activeDocument?.focus ?? null}
                      attachment={activeDocument?.attachment ?? null}
                      visual={activeDocument?.visual ?? null}
                      onOpenPreview={openPreviewPath}
                      onSendToSideAsk={(text) => showSideAsk({ id: 'doc-selection', author: 'Document', text, part: true })}
                      onDraft={draftText}
                      onSend={store.mismatch ? undefined : sendVisualPick}
                      pickSent={activeDocument?.visual ? sentPickCards.has(pickCardKey(activeDocument.visual.entryId, activeDocument.visual.index)) : false}
                      onMarkPickSent={activeDocument?.visual ? () => markPickSent(pickCardKey(activeDocument.visual!.entryId, activeDocument.visual!.index)) : undefined}
                    />
                  </PanelPane>
                </div>
              </div>
            </div>
          ) : null
        ) : effectiveWorkbenchMode === 'plugin' && pluginTarget ? (
          renderTempPanelPane(
            pluginTabView,
            <PluginWorkbenchPanel
              botId={botId}
              target={pluginTarget}
              onUseNativePreview={() => {
                if (pluginTarget.kind === 'attachment-viewer') {
                  writeAttachmentViewerPreference(fileExtOf(pluginTarget.attachment.name), 'native')
                  openNativeAttachment(pluginTarget.attachment)
                } else {
                  setPluginTarget(null)
                  setWorkbenchMode(null)
                }
              }}
              onDownload={
                pluginTarget.kind === 'attachment-viewer'
                  ? () => {
                      const target = pluginTarget.attachment
                      const loadBytes = async () => {
                        if (pluginTarget.handleUrl) {
                          const bytes = await store.readPluginAttachmentHandle(pluginTarget.handleUrl)
                          if (bytes) return bytes
                        }
                        return store.attachmentData(target.uploadId, target.botId)
                      }
                      void loadBytes().then((data) => {
                        if (!data) return
                        const blob = new Blob([data as BlobPart])
                        const url = URL.createObjectURL(blob)
                        const anchor = document.createElement('a')
                        anchor.href = url
                        anchor.download = target.name
                        anchor.click()
                        URL.revokeObjectURL(url)
                      })
                    }
                  : undefined
              }
            />,
          )
        ) : effectiveWorkbenchMode === 'visual' && visualTarget ? (
          <VisualZoomPanel
            card={visualTarget.card}
            onClose={() => {
              setVisualTarget(null)
              setWorkbenchMode(null)
            }}
            onOpenPreview={openPreviewPath}
            onDraft={draftText}
            onSend={store.mismatch ? undefined : sendVisualPick}
            pickSent={sentPickCards.has(pickCardKey(visualTarget.entryId, visualTarget.index))}
            onMarkPickSent={() => markPickSent(pickCardKey(visualTarget.entryId, visualTarget.index))}
            onAnnotate={() => annotateVisual(visualTarget.card)}
          />
        ) : effectiveWorkbenchMode === 'details' ? details : null}
      </RightWorkbenchPane>
      <PluginFloatingHost
        computerId={store.computer.id}
        botId={botId}
        store={store}
        items={floatingSlots}
        escapeDisabled={fullscreenSlot !== null}
        onClose={(id) => setFloatingSlots((prev) => removeFloatingOrPipById(prev, id))}
        onExpandFullscreen={(item) => {
          setFullscreenSlot({
            id: `fullscreen:${item.pluginId}:${item.entry}`,
            pluginId: item.pluginId,
            entry: item.entry,
            title: item.title,
            icon: item.icon,
            toolContext: item.toolContext,
          })
          setFloatingSlots((prev) => removeFloatingOrPipById(prev, item.id))
        }}
      />
      <PluginFullscreenOverlay
        computerId={store.computer.id}
        botId={botId}
        store={store}
        item={fullscreenSlot}
        onClose={() => setFullscreenSlot(null)}
      />
      <FloatingSideAskWindow open={floatingSideAsk && !store.mismatch} name={bot?.name} onClose={closeSideAsk} onBack={bringSideAskBack}>
        <FloatingSideAskContent
          name={bot?.name ?? ''}
          contextCount={sideContextLines.length}
          session={sideAsk}
          onClose={closeSideAsk}
          quote={sideQuote}
          onClearQuote={() => setSideQuote(null)}
          onOpenPreview={openPreviewPath}
          onApplyToDraft={canApplySideAskToDraft ? applySideAskToDraft : undefined}
          focusRequest={sideFocus}
        />
      </FloatingSideAskWindow>
      <RewindDialog target={rewinding} onClose={() => setRewinding(null)} />
      <Sheet open={callLine !== null} onClose={() => setCallLine(null)} width={620} height={560}>
        {callLine ? <CallConversationView botId={botId} lineId={callLine} /> : null}
      </Sheet>
      <Sheet open={showTrace} onClose={() => setShowTrace(false)} width={620} height={560}>
        <TraceView botId={botId} />
      </Sheet>
      <Sheet open={templateDraft !== null} onClose={() => setTemplateDraft(null)}>
        {templateDraft ? <BotTemplateView draft={templateDraft} /> : null}
      </Sheet>
      <Sheet open={editingGroup} onClose={() => setEditingGroup(false)} width={420} height={560}>
        {bot ? <GroupEditorView key={bot.id} group={bot} /> : null}
      </Sheet>
      <FormSheet open={!!member} onClose={() => setEditingMember(null)} width={520} height={680} fixed>
        {member ? <BotEditorView key={member.id} draft={draftOf(member)} /> : null}
      </FormSheet>
    </div>
    </PluginChatHostContext.Provider>
  )
})

/** A delayed overlay on raw transport loss: the title's 5-second grace stays quiet while a short drop heals. */
function ReconnectOverlay({ connection }: { connection: Connection }) {
  const tr = useTr()
  const previous = useRef<Connection | null>(null)
  const [timeline, setTimeline] = useState(() => reconnectOverlay(null, connection, { shown: false, dropAt: null }))
  useEffect(() => {
    setTimeline(reconnectOverlay(previous.current, connection, timeline, Date.now()))
    previous.current = connection
  }, [connection]) // timeline is read through the render value; setting it from this effect must not retrigger it
  useEffect(() => {
    if (timeline.dropAt === null || timeline.shown) return
    const wait = Math.max(0, reconnectOverlayMs - (Date.now() - timeline.dropAt))
    const timer = setTimeout(() => setTimeline((state) => reconnectOverlay(connection, connection, state)), wait)
    return () => clearTimeout(timer)
  }, [connection, timeline.dropAt, timeline.shown])
  return timeline.shown ? (
    <span className="title-pill-subtitle reconnect-overlay" role="status" aria-live="polite">
      <IconSlot width={12}><Spinner size={12} /></IconSlot>
      <Text size="caption" weight="medium" truncate>{tr('Reconnecting…')}</Text>
    </span>
  ) : null
}

function ConnectionSubtitle() {
  const store = useStore()
  const tr = useTr()
  const connecting = store.shownConnection.kind === 'connecting'
  const symbol = store.connection.kind !== 'online' ? 'wifi.slash' : store.hostRoute === 'relay' ? 'cloud' : store.hostRoute === 'direct' ? 'wifi' : store.hostRoute === 'loopback' ? 'desktopcomputer' : 'network'
  const description = (() => {
    if (store.isWaking) return 'Waking the computer…'
    if (store.isAsleep) return 'Sleeping · wakes when you message'
    switch (store.shownConnection.kind) {
      case 'connecting':
        return 'Connecting'
      case 'computerOffline':
      case 'offline':
        return 'Offline'
      case 'unauthorized':
        return 'No access'
      case 'unpaired':
        return 'Not paired'
    }
    if (store.isCloudUpdating) return 'Updating…'
    if (store.mismatch) return 'Needs update'
    return store.hostRoute === 'relay' ? connectedThrough(store.computer.cloud) : store.hostRoute === 'direct' ? tr('Connected over Wi-Fi or Tailscale') : store.hostRoute === 'loopback' ? tr('Connected locally') : 'Connected'
  })()
  const spoken = tr(description)
  return (
    <HStack as="span" gap={6} className="title-pill-subtitle" title={`${store.hostName} · ${spoken}`} aria-label={`${store.hostName}, ${spoken}`}>
      <IconSlot width={12}>{connecting ? <Spinner size={12} /> : <Icon name={symbol} size={8} weight="medium" />}</IconSlot>
      <Text size="caption" weight="medium" truncate>{store.isAsleep ? spoken : store.connectionLabel}</Text>
    </HStack>
  )
}

/**
 * A chat in the panel: the bot's own beside one of its threads, or a conversation between two bots. Its messages and
 * its message box, with its sheets (Full conversation, a call's conversation) and its artifacts. What opens elsewhere
 * (a routine, an agent's settings) waits for the chat itself. `openArtifact`: the chat outside shows the artifact.
 */
export function SideChat({ botId, openArtifact }: { botId: string; openArtifact?: (artifactId: string) => void }) {
  const store = useStore()
  const bot = store.bots.get(botId) ?? null
  const root = useRef<HTMLDivElement>(null)
  const dock = useRef<HTMLDivElement>(null)
  useDockHeight(root, dock)
  useScreenViewed('side_chat')
  useReading(store, botId, true)
  const [replyTo, setReplyTo] = useState<ReplyQuote | null>(null)
  const [sideQuote, setSideQuote] = useState<ReplyQuote | null>(null)
  const [sideFocus, setSideFocus] = useState(0)
  const [floatingSideAsk, setFloatingSideAsk] = useState(false)
  const group = !!bot && isGroup(bot)
  const chatEntries = store.allEntries(botId)
  const sideContextLines = useMemo(() => sideContext(chatEntries, bot?.name ?? ''), [botId, bot?.name, chatEntries])
  const sideAsk = useSideAsk(botId, sideContextLines, group)
  const allowSideQuestion = !store.mismatch && !!bot
  const showSideAsk = useCallback((quote: ReplyQuote | null, question?: string): boolean => {
    const expanded = expandSideQuote(quote, chatEntries)
    if (!floatingSideAsk || !sameSideQuote(sideQuote, expanded) || (!!question && !expanded && sideAsk.turns.length > 0)) {
      sideAsk.clear()
    }
    setFloatingSideAsk(true)
    setSideFocus((focus) => focus + 1)
    if (question) {
      if (sideAsk.ask(question, expanded, { supersede: true })) {
        setSideQuote(null)
        return true
      }
      setSideQuote(expanded)
      return false
    }
    setSideQuote(expanded)
    return true
  }, [chatEntries, floatingSideAsk, sideAsk, sideQuote])
  const startSideQuestion = useCallback((quote: ReplyQuote) => { showSideAsk(quote) }, [showSideAsk])
  const openSideAsk = useCallback((question?: string, quote?: ReplyQuote | null) => showSideAsk(quote ?? null, question), [showSideAsk])
  const closeSideAsk = useCallback(() => {
    sideAsk.clear()
    setFloatingSideAsk(false)
    setSideQuote(null)
  }, [sideAsk])
  useEffect(() => {
    setFloatingSideAsk(false)
    setSideQuote(null)
  }, [botId])
  const bringSideAskBack = useSideAskBack(closeSideAsk, sideAsk, setReplyTo, null)
  const [trace, setTrace] = useState(false)
  const [line, setLine] = useState<string | null>(null)
  const [artifactId, setArtifactId] = useState<string | null>(null)
  const nothing = useCallback(() => {}, [])
  return (
    <div className="chat-view side-chat">
      <div className="conversation" ref={root}>
        <Transcript botId={botId} reveal={null} activityScope={bot && isGroup(bot) ? { groupId: bot.id } : null} openTrace={() => setTrace(true)} onReply={store.mismatch ? undefined : setReplyTo} onSideQuestion={allowSideQuestion ? startSideQuestion : undefined} openRoutine={nothing} openAgent={nothing} openArtifact={openArtifact ?? setArtifactId} openCall={setLine} />
        <div className="composer-dock" ref={dock}>
          <div className="scroll-edge bottom composer-fade" />
          {store.mismatch ? (
            <div className="composer-update-needed">
              <UpdateNeededCard />
            </div>
          ) : artifactId ? null : (
            <>
              <QueuedMessages botId={botId} restoreReply={setReplyTo} />
              <Composer botId={botId} reply={replyTo} cancelReply={() => setReplyTo(null)} onSideAsk={openSideAsk} />
            </>
          )}
        </div>
        {artifactId ? <ArtifactView botId={botId} artifactId={artifactId} close={() => setArtifactId(null)} /> : null}
      </div>
      <FloatingSideAskWindow open={floatingSideAsk && !store.mismatch} name={bot?.name} onClose={closeSideAsk} onBack={bringSideAskBack}>
        <FloatingSideAskContent
          name={bot?.name ?? ''}
          contextCount={sideContextLines.length}
          session={sideAsk}
          onClose={closeSideAsk}
          quote={sideQuote}
          onClearQuote={() => setSideQuote(null)}
          focusRequest={sideFocus}
        />
      </FloatingSideAskWindow>
      <Sheet open={trace} onClose={() => setTrace(false)} width={620} height={560}><TraceView botId={botId} /></Sheet>
      <Sheet open={line !== null} onClose={() => setLine(null)} width={620} height={560}>{line ? <CallConversationView botId={botId} lineId={line} /> : null}</Sheet>
    </div>
  )
}

/** Where the chat is brought to: a task's card or a specific entry jumped to by a plugin. */
type Reveal = { taskId: string } | { entryId: string }

/** The chat's messages: every loaded one (`ChatLog`), without what voice calls carried and what waits for the bot. */
const Transcript = memo(function Transcript({ botId, reveal, preserveScroll = false, activityScope, openTrace, onReply, onRestoreReply, onSideQuestion, onRewind, openRoutine, openAgent, openArtifact, openCall, openPreview, openAttachmentPreview, openPluginSlot, onComposerDraft, onSendText, onExpandVisual, onAnnotateVisual, sentPickCards, onMarkPickSent }: { botId: string; reveal: Reveal | null; preserveScroll?: boolean; activityScope?: ActivityScope | null; openTrace: () => void; onReply?: (quote: ReplyQuote) => void; onRestoreReply?: (quote: ReplyQuote) => void; onSideQuestion?: (quote: ReplyQuote) => void; onRewind?: (entry: Entry) => void; openRoutine: (id: string | null) => void; openAgent: (botId: string) => void; openArtifact: (artifactId: string) => void; openCall: (lineId: string) => void; openPreview?: (path: string) => void; openAttachmentPreview?: (target: AttachmentPreviewTarget) => void; openPluginSlot?: (slot: PluginUiSlotEntry) => void; onComposerDraft?: (text: string) => void; onSendText?: PickSendFn; onExpandVisual?: (card: BubbleVisualCard, entryId: string, index: number) => void; onAnnotateVisual?: (card: BubbleVisualCard) => void; sentPickCards?: ReadonlySet<string>; onMarkPickSent?: (key: string) => void }) {
  const store = useStore()
  const bot = store.bots.get(botId) ?? null
  const live = !!bot && isWorkingIn(bot, botId) && !store.isOffline
  // Rebuilt only when this chat changes: the store replaces a chat's list on every change.
  const entries = store.allEntries(botId)
  // What voice calls carried shows in each call's conversation, not in the chat; what waits for the bot, in the queue.
  const working = !!bot && isWorking(bot)
  // Routines' run lines unless Show routine runs is off.
  const [routineRuns] = usePref(prefs.routineRuns)
  const chatOf = useCallback((list: Entry[]) => buildChat(showingRoutineRuns(outsideQueue(hidingCalls(list), working), routineRuns)), [working, routineRuns])
  const all = useMemo(() => chatOf(entries), [chatOf, entries])
  const steps = useMemo(() => workingSteps(entries), [entries])
  // `reveal`: a task's card loads older pages until the chat has it.
  const [revealed, setRevealed] = useState<{ entryId: string } | null>(null)
  useEffect(() => {
    if (!reveal) return
    let current = true
    void (async () => {
      if ('entryId' in reveal) {
        let found = store.allEntries(botId).some((e) => e.id === reveal.entryId)
        for (let pages = 0; !found && pages < 20 && store.canLoadOlder(botId); pages += 1) {
          await store.loadOlder(botId)
          if (!current) return
          found = store.allEntries(botId).some((e) => e.id === reveal.entryId)
        }
        if (current && found) setRevealed({ entryId: reveal.entryId })
        return
      }
      const entryId = (await store.cardOf(botId, reveal.taskId))?.id
      analytics.track({ event: 'needs_you_opened', target: entryId ? 'card' : 'no_card' })
      if (current && entryId) setRevealed({ entryId })
    })()
    return () => {
      current = false
    }
  }, [botId, reveal, store])
  return (
    <ChatLog
      chatKey={botId}
      items={all}
      fresh={() => chatOf(store.allEntries(botId))}
      canLoadOlder={store.canLoadOlder(botId)}
      loadOlder={() => store.loadOlder(botId)}
      revealed={revealed}
      preserveScroll={preserveScroll}
      intro={!bot || bot.conversation ? null : isGroup(bot) ? <GroupIntroCard group={bot} /> : <IntroCard bot={bot} />}
      row={(item) => <Row item={item} chat={bot} openTrace={openTrace} onReply={onReply} onRestoreReply={onRestoreReply} onSideQuestion={onSideQuestion} onRewind={onRewind} openRoutine={openRoutine} openAgent={openAgent} openArtifact={openArtifact} openCall={openCall} openPreview={openPreview} openAttachmentPreview={openAttachmentPreview} openPluginSlot={openPluginSlot} onComposerDraft={onComposerDraft} onSendText={onSendText} onExpandVisual={onExpandVisual} onAnnotateVisual={onAnnotateVisual} sentPickCards={sentPickCards} onMarkPickSent={onMarkPickSent} />}
      working={bot ? <WorkingTransition bot={bot} visible={live} steps={steps} scope={activityScope} /> : null}
    />
  )
})

function Row({ item, chat, openTrace, onReply, onRestoreReply, onSideQuestion, onRewind, openRoutine, openAgent, openArtifact, openCall, openPreview, openAttachmentPreview, openPluginSlot, onComposerDraft, onSendText, onExpandVisual, onAnnotateVisual, sentPickCards, onMarkPickSent }: { item: ChatItem; chat: Bot | null; openTrace: () => void; onReply?: (quote: ReplyQuote) => void; onRestoreReply?: (quote: ReplyQuote) => void; onSideQuestion?: (quote: ReplyQuote) => void; onRewind?: (entry: Entry) => void; openRoutine: (id: string | null) => void; openAgent: (botId: string) => void; openArtifact: (artifactId: string) => void; openCall: (lineId: string) => void; openPreview?: (path: string) => void; openAttachmentPreview?: (target: AttachmentPreviewTarget) => void; openPluginSlot?: (slot: PluginUiSlotEntry) => void; onComposerDraft?: (text: string) => void; onSendText?: PickSendFn; onExpandVisual?: (card: BubbleVisualCard, entryId: string, index: number) => void; onAnnotateVisual?: (card: BubbleVisualCard) => void; sentPickCards?: ReadonlySet<string>; onMarkPickSent?: (key: string) => void }) {
  if (item.kind === 'separator') {
    return <TimeSeparator date={item.date} />
  }
  if (item.kind === 'groupTaskFold') return <GroupTaskFoldRow fold={item} />
  if (item.kind === 'requests') return <div className="chat-row group-start"><RequestRun entries={item.entries} row={(e) => <ChatRow entry={e} groupStart={false} chat={chat} />} /></div>
  if (item.kind === 'conversation') return <div className="chat-row notice"><ConversationLinkRow entries={item.entries} /></div>
  const e = item.entry
  if (e.kind === 'notice' && e.data.routineId) return <RoutineNotice entry={e} count={item.kind === 'routineRuns' ? item.count : 1} open={() => openRoutine(e.data.routineId!)} />
  if (e.kind === 'notice' && e.data.call) return <div className="chat-row notice"><CallLineRow entry={e} open={() => openCall(e.id)} /></div>

  return <ChatRow entry={e} groupStart={item.kind === 'entry' && item.groupStart} chat={chat} openTrace={openTrace} onReply={onReply} onRestoreReply={onRestoreReply} onSideQuestion={onSideQuestion} onRewind={onRewind} openAgent={openAgent} openArtifact={openArtifact} openPreview={openPreview} openAttachmentPreview={openAttachmentPreview} openPluginSlot={openPluginSlot} onComposerDraft={onComposerDraft} onSendText={onSendText} onExpandVisual={onExpandVisual} onAnnotateVisual={onAnnotateVisual} sentPickCards={sentPickCards} onMarkPickSent={onMarkPickSent} />
}

/** The start of an empty group chat: who's in it and how the room works. */
function GroupIntroCard({ group }: { group: Bot }) {
  const tr = useTr()
  const store = useStore()
  const members = store.members(group)
  const names = members.map((m) => {
    const remote = store.remoteMember(m.id)
    return remote ? `${m.name} @ ${remote.computer}` : m.name
  })
  const workspace = group.projects[0]
  return (
    <div className="intro-card">
      <BotOrGroupAvatar bot={group} members={members} size={72} />
      <Text as="div" size="title2" weight="semibold" tone="text">{group.name}</Text>
      {workspace ? (
        <HStack gap={6} justify="center" align="center" className="intro-card-path">
          <Icon name={group.projectGitRepos[0] ? 'arrow.triangle.branch' : 'folder'} size={13} color="var(--secondary)" />
          <Text as="span" size="callout" tone="secondary" className="intro-card-path">{workspace}</Text>
        </HStack>
      ) : null}
      {group.name !== names.join(', ') ? <Text as="div" size="subheadline" tone="secondary">{names.join(' · ')}</Text> : null}
      {group.description ? <Text as="div" size="subheadline" tone="secondary">{group.description}</Text> : null}
      <Text as="div" size="callout" tone="secondary" className="intro-card-hint balanced">{tr(`Everyone answers in turn. @mention a bot to ask just that one.`)}</Text>
    </div>
  )
}

function IntroCard({ bot }: { bot: Bot }) {
  const store = useStore()
  const tr = useTr()
  const where = bot.managedWorkspace
    ? `${store.backendName(bot.backend)} · ${tr('Own folder')}`
    : fill(tr('{agent} in {path}'), { agent: store.backendName(bot.backend), path: bot.cwd })
  return (
    <div className="intro-card">
      <BotAvatar bot={bot} size={72} />
      <Text as="div" size="title2" weight="semibold" tone="text">{bot.name}</Text>
      <Text as="div" size="callout" tone="secondary" className="intro-card-path">
        {where}
      </Text>
      {bot.description ? <Text as="div" size="subheadline" tone="secondary">{bot.description}</Text> : null}
      <Text as="div" size="callout" tone="secondary" className="intro-card-hint">{tr(`Tell it what you need. You'll get a notification when it's done or needs you.`)}</Text>
    </div>
  )
}
