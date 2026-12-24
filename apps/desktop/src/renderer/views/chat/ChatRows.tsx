import { FileDownloadCard, VoiceNotePlayer } from './FileDownloadCard'
import { ArtifactCard } from '../library/ArtifactCard'
import { memo, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { groupBotReactions, isGroup, isImageName, isReplyable, isSideAskQuote, quoteOf, voiceNoteOf, type Bot, type Entry, type ReplyQuote, type SharedFile } from '@shared/models'
import {
  detectMcpAppsUiResource,
  evaluateWhen,
  extractChatRightPanelSlots,
  extractFloatingWindowSlots,
  extractFullscreenSlots,
  extractPipSlots,
  extractMessageActions,
  type PluginUiSlotEntry,
} from '@shared/plugin-slots'
import { canOpenAttachmentPreview } from '@shared/plugin-slots'
import { BotAvatar } from '../../components/Avatar'
import { Button, IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { AnchoredMenu, useContextMenu, type MenuItem, type ReactionPick } from '../../components/Menu'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { messagePreview } from '../../lib/message-preview'
import { useTr } from '../../lib/use-language'
import { analytics } from '../../store/analytics'
import { fill } from '@shared/fill'
import { avatarColor } from '../../lib/theme'
import { botAccentClass, botAccentStyle, resolveEntrySpeakerBot } from '../../lib/bot-theme'
import { useStore as useLiveStore, useStoreRef as useStore } from '../../store/context'
import { QUICK_REACTIONS, type BotStore } from '../../store/bot-store'
import { AttachmentList } from './Attachments'
import type { AttachmentPreviewTarget } from '@shared/preview'
import { previewLinks } from './preview-panel'
import { messageCopyItems, textCopyItem, type MessageMenu } from './use-image-actions'
import { callLength, relativeTime } from './chat-items'
import { failureNoticeAttribution, failureNoticeText, hasStructuredGroupTaskFailure } from './failure-notice'
import { useFailureNoticeSuppressed } from './failure-notice-suppressed'
import { downloadItem } from './file-card'
import type { VerifiedWorkspaceFile } from '@shared/models'
import { FileChip } from './FileChip'
import {
  buildVerifiedFilePreviewTarget,
  prepareAndStartFileDrag,
  prepareWorkspaceDragSource,
  unrenderedVerifiedFiles,
} from './drag-out.ts'
import { MarkdownText } from './Markdown'
import { VisualCard } from './VisualCard'
import { pickCardKey, resolveEntryVisuals, type BubbleVisualCard, type PickSendFn } from './visual-cards'
import { useSelectedPart, useSelectionAtMenu } from './selected-part'
import { DecisionCard } from './DecisionCard'
import { WorkflowApprovalCard } from './WorkflowApprovalCard'
import { WorkflowHandoffCard } from './WorkflowHandoffCard'
import { SentText } from './CommandText'
import { ThreadAskRow } from './ThreadAskRow'
import { rewindable } from '@shared/rewind'
import { REWIND_ACTION, rewindItem } from './rewind'
import { answerLine, offerOf } from '../bots/project-settings'
import { PermissionCard, ThreadLine } from './PermissionCard'
import { ComposioConnectSheet } from '../marketplace/ComposioViews'
import { ConnectionRequestCard } from '../marketplace/ConnectionRequestCard'
import { ConnectorCredentialEditor } from '../marketplace/CredentialsView'
import { chatReconnectState, checkAgainResolved, composioAppOf, reconnectAction } from '../marketplace/installed-connector'
import { errorText, market, signInFinished, type ComposioApp, type InstalledConnector } from '../marketplace/market-models'
import { FormSheet } from '../marketplace/pieces'
import { usePlugins } from '../marketplace/plugins'
import { AgentSwitchNotice, HandoffNotice, UserSwitchNotice } from './HandoffNotice'
import { PluginChatHostContext } from '../plugin-chat-context'
import { McpAppFrame } from './McpAppFrame'
import './plugin-message-card.css'
import { ModelFallbackNotice, ResendNotice } from './FallbackNotices'
import { PlanThreadNotice } from './PlanNotice'
import { GroupTaskMessage } from './GroupTaskMessage'
import { groupTaskOf } from '@shared/group-task'

export function reactionPick(store: BotStore, entry: Entry): ReactionPick {
  return { emoji: QUICK_REACTIONS, chosen: entry.data.reactions ?? [], toggle: (e) => store.react(entry, e) }
}

/** One chat-visible entry, with what can be done to it. */
export const ChatRow = memo(function ChatRow({ entry, groupStart, chat, openTrace, onReply, onRestoreReply, onSideQuestion, onRewind, openAgent, openArtifact, openPreview, openAttachmentPreview, openPluginSlot, onComposerDraft, onSendText, onExpandVisual, onAnnotateVisual, sentPickCards, onMarkPickSent }: {
  entry: Entry
  groupStart: boolean
  chat: Bot | null
  /** Opens what the bot did for a message; absent where a card is shown outside the chat. */
  openTrace?: () => void
  /** Quotes this message in the composer, or the part of it that is selected; absent where the computer can't take replies. */
  onReply?: (quote: ReplyQuote) => void
  /** A failed send's quote fills only an empty composer quote. */
  onRestoreReply?: (quote: ReplyQuote) => void
  /** Starts a `/side` question quoting this message (or the part selected in it). */
  onSideQuestion?: (quote: ReplyQuote) => void
  /** Asks to rewind the chat to one of the user's messages; absent where the chat can't be rewound (a group, an older computer). */
  onRewind?: (entry: Entry) => void
  /** Opens a bot's Agent settings (a failure notice's "Add a fallback"). */
  openAgent?: (botId: string) => void
  /** Opens an artifact card's artifact over the chat. */
  openArtifact?: (artifactId: string) => void
  openPreview?: (path: string) => void
  openAttachmentPreview?: (target: AttachmentPreviewTarget) => void
  openPluginSlot?: (slot: PluginUiSlotEntry) => void
  onComposerDraft?: (text: string) => void
  onSendText?: PickSendFn
  onExpandVisual?: (card: BubbleVisualCard, entryId: string, index: number) => void
  onAnnotateVisual?: (card: BubbleVisualCard) => void
  sentPickCards?: ReadonlySet<string>
  onMarkPickSent?: (key: string) => void
}) {
  const store = useStore()
  const hostActions = useContext(PluginChatHostContext)
  const selected = useSelectedPart()
  const quote = () => quoteOf(entry, store.hostSupported ? selected.part() : '')
  const reply = onReply && isReplyable(entry) ? () => onReply(quote()) : undefined
  const sideQuestion = onSideQuestion && isReplyable(entry) ? () => onSideQuestion(quote()) : undefined
  // Only a link a bot wrote on purpose opens the workspace preview: a file name in the message text is just text.
  const previewTargets = previewLinks(entry.data.text ?? '')
  const pluginMenuItems = (): MenuItem[] => {
    const whenCtx = {
      chatKind: chat?.kind === 'group' ? 'group' : 'single',
      messageRole: entry.kind,
      hasSelection: Boolean(selected.part()),
      hasAttachments: Boolean(entry.data.attachments?.length || entry.data.files?.length),
      fileExt: '',
      botId: entry.botId,
      platform: 'desktop',
    }
    const actions = extractMessageActions(store.plugins).filter((row) => evaluateWhen(row.action.when, whenCtx))
    return actions.map((row) => ({
      title: row.action.title,
      icon: row.action.icon || 'puzzlepiece',
      action: () => {
        const targetSlot = row.action.targetSlot
        if ((targetSlot === 'floating-window' || targetSlot === 'fullscreen' || targetSlot === 'pip') && hostActions?.openSlot) {
          const advSlots =
            targetSlot === 'floating-window'
              ? extractFloatingWindowSlots(store.computer.id, store.plugins, whenCtx)
              : targetSlot === 'pip'
                ? extractPipSlots(store.computer.id, store.plugins, whenCtx)
                : extractFullscreenSlots(store.computer.id, store.plugins, whenCtx)
          const match = advSlots.find((s) => s.pluginId === row.pluginId)
          const pluginRow = store.plugins.find((p) => p.id === row.pluginId)
          if (match || pluginRow?.ui?.bundleHash) {
            hostActions.openSlot({
              slot: targetSlot,
              pluginId: row.pluginId,
              entry: match?.entry || pluginRow?.ui?.entry || 'index.html',
              title: match?.title || row.action.title || pluginRow?.name || row.pluginId,
              icon: match?.icon || row.action.icon,
              width: match?.width,
              height: match?.height,
              toolContext: { entryId: entry.id, botId: entry.botId, actionId: row.action.id },
            })
            return
          }
        }
        if (targetSlot && openPluginSlot) {
          const slots = extractChatRightPanelSlots(store.computer.id, store.plugins)
          const match = slots.find((slot) => slot.pluginId === row.pluginId)
          if (match) {
            openPluginSlot(match)
            return
          }
        }
        onComposerDraft?.(`/${row.action.id} ${row.action.title}`)
      },
    }))
  }
  switch (entry.kind) {
    case 'user':
      return (
        <VStack align="flex-end" gap={4} className={groupStart ? 'chat-row group-start' : 'chat-row'} onPointerDownCapture={selected.keep} onFocus={selected.keepFocused}>
          <UserBubble entry={entry} restore={() => store.restoreFailed(entry, { draftKey: chat?.id ?? entry.botId, restoreReply: onRestoreReply })} reply={reply} sideQuestion={sideQuestion} rewind={onRewind && rewindable(entry) ? () => onRewind(entry) : undefined} openAttachmentPreview={openAttachmentPreview} pluginMenuItems={pluginMenuItems} />
          {openPreview && previewTargets.length ? <div className="chat-preview-links">{previewTargets.map((item) => <button key={item.target} type="button" onClick={() => openPreview(item.target)}>{item.label}</button>)}</div> : null}
          <ReactionsRow entry={entry} />
        </VStack>
      )
    case 'agent':
      return (
        <VStack align="flex-start" gap={4} className={groupStart ? 'chat-row group-start' : 'chat-row'} onPointerDownCapture={selected.keep} onFocus={selected.keepFocused}>
          {chat && isGroup(chat) && groupStart && !groupTaskOf(entry.data.groupTask) ? <AuthorLabel botId={entry.data.author} /> : null}
          <AgentBubble entry={entry} ownerBotId={chat && !isGroup(chat) ? chat.id : undefined} openTrace={openTrace} reply={reply} sideQuestion={sideQuestion} openArtifact={openArtifact} openAttachmentPreview={openAttachmentPreview} pluginMenuItems={pluginMenuItems} openPreview={openPreview} onComposerDraft={onComposerDraft} onSendText={onSendText} onExpandVisual={onExpandVisual} onAnnotateVisual={onAnnotateVisual} sentPickCards={sentPickCards} onMarkPickSent={onMarkPickSent} />
          {openPreview && previewTargets.length ? <div className="chat-preview-links">{previewTargets.map((item) => <button key={item.target} type="button" onClick={() => openPreview(item.target)}>{item.label}</button>)}</div> : null}
          <VStack gap={4} className={chat && isGroup(chat) ? 'chat-row-indent' : undefined}>
            <ReactionsRow entry={entry} />
          </VStack>
        </VStack>
      )
    case 'permission':
      return (
        <VStack gap={4} className="chat-row group-start">
          {chat && isGroup(chat) ? <AuthorLabel botId={entry.data.author} /> : null}
          <LivePermission entry={entry} />
        </VStack>
      )
    default:
      if (entry.kind === 'notice' && entry.data.decision) return <div className="chat-row group-start"><LiveDecision entry={entry} /></div>
      if (entry.kind === 'notice' && entry.data.workflowApproval) return <div className="chat-row group-start"><LiveWorkflowApproval entry={entry} /></div>
      if (entry.kind === 'notice' && entry.data.workflowHandoff) return <div className="chat-row group-start"><WorkflowHandoffCard entry={entry} /></div>
      if (entry.data.connectionRequest) return <div className="chat-row group-start"><ConnectionRequestCard entry={entry} /></div>
      if (entry.kind === 'notice' && entry.data.threadAsk) return <div className="chat-row notice"><ThreadAskRow entry={entry} /></div>
      if (entry.data.newSession) return <div className="chat-row notice"><SessionDivider text={entry.data.text ?? 'New session'} /></div>
      if (entry.data.handoff) return <div className="chat-row notice"><HandoffNotice entry={entry} card={entry.data.handoff} /></div>
      if (entry.data.agentSwitch) {
        const change = entry.data.agentSwitch
        return <div className="chat-row notice">{change.manual ? <UserSwitchNotice change={change} /> : <AgentSwitchNotice entry={entry} carried={change.carried} />}</div>
      }
      if (entry.data.resend) return <div className="chat-row notice"><ResendNotice entry={entry} resend={entry.data.resend} /></div>
      if (entry.kind === 'notice' && entry.data.modelFallback) return <div className="chat-row notice"><ModelFallbackNotice change={entry.data.modelFallback} /></div>
      return <div className="chat-row notice"><NoticeRow entry={entry} allEntries={store.allEntries(entry.botId)} addFallback={entry.data.addFallback && openAgent ? () => openAgent(entry.data.author ?? entry.botId) : undefined} /></div>
  }
})

/** Follows the store: the card shows a spinner while its answer is on its way. */
function LivePermission({ entry }: { entry: Entry }) {
  const store = useLiveStore()
  const call = entry.data.toolCallId
  const result = call && entry.data.status !== 'pending' ? store.allEntries(entry.botId).find((e) => e.kind === 'tool' && e.data.toolCallId === call) : undefined
  return <PermissionCard entry={entry} hostName={store.hostName} answering={store.answering.get(entry.id) ?? null} respond={(o) => store.respond(entry, o)} result={result?.data} />
}

/** The user's press on a choice card, or their own words, on its way to the computer. */
function LiveDecision({ entry }: { entry: Entry }) {
  const store = useLiveStore()
  return (
    <DecisionCard
      entry={entry}
      answering={store.answering.get(entry.id) ?? null}
      respond={(option) => store.decide(entry, option)}
      reply={(text) => store.send(text, entry.botId)}
    />
  )
}

/** Inline workflow approval card in chat synchronized with workflow execution via `decideWorkflowStep`. */
function LiveWorkflowApproval({ entry }: { entry: Entry }) {
  const store = useLiveStore()
  return (
    <WorkflowApprovalCard
      entry={entry}
      answering={store.answering.get(entry.id) ?? null}
      decide={(approved) => store.decideWorkflowApproval(entry, approved)}
    />
  )
}

/** Who wrote a message: their avatar and name in their color, or remote member info / `name` for a bot on another computer. */
export function AuthorLabel({ botId, name }: { botId?: string | null; name?: string }) {
  const store = useStore()
  const bot = botId ? store.bots.get(botId) : undefined
  const remote = !bot && botId ? store.remoteMember(botId) : null
  const avatarBot = bot ?? remote?.bot
  return (
    <HStack gap={8} className={botAccentClass(avatarBot, '')} style={botAccentStyle(avatarBot)}>
      {avatarBot ? <BotAvatar bot={avatarBot} size={26} animated={false} /> : null}
      <Text
        size="subheadline"
        weight="medium"
        tone="secondary"
        className={avatarBot ? 'bot-accent-ink' : undefined}
        style={avatarBot ? { color: `var(--bot-accent-ink, ${avatarColor(avatarBot.avatarColor)})` } : undefined}
      >
        {remote ? remote.name : store.authorName(botId, name)}
      </Text>
      {remote ? <Text size="caption" tone="tertiary">{`@ ${remote.computer}`}</Text> : null}
    </HStack>
  )
}

/**
 * The message a reply quotes, as its first line without Markdown markers: at the top of its bubble, and in the composer while replying.
 * In a bubble (`jumps`) a click brings the quoted message into view.
 */
export function QuoteRow({ quote, className, jumps = false }: { quote: ReplyQuote; className?: string; jumps?: boolean }) {
  const tr = useTr()
  const jump = (from: HTMLElement) => analytics.track({ event: 'quote_opened', found: showMessage(from, quote.id) })
  const press = jumps
    ? {
        role: 'button',
        tabIndex: 0,
        title: tr('Show the quoted message'),
        onClick: (e: React.MouseEvent<HTMLDivElement>) => jump(e.currentTarget),
        onKeyDown: (e: React.KeyboardEvent<HTMLDivElement>) => {
          if (e.key !== 'Enter' && e.key !== ' ') return
          e.preventDefault()
          jump(e.currentTarget)
        },
      }
    : {}
  return (
    <HStack gap={6} className={className ?? 'bubble-quote'} {...press}>
      <Icon name="text.bubble" size={12} color="var(--secondary)" />
      <Text size="footnote" tone="secondary" truncate grow>{isSideAskQuote(quote) ? `${tr('Side question')}: ` : ''}{`“${messagePreview(quote.text)}”`}</Text>
    </HStack>
  )
}

/**
 * Scrolls the message `id` of the transcript around `from` to the middle; false when it isn't there.
 * At once, like a find match: a smooth scroll stops short when it reaches the top, where earlier messages load.
 * ponytail: only among the loaded messages, like a needs-you card; load older pages until it is found if
 * quotes of long-gone messages turn out common (`quote_opened` with `found: false`).
 */
function showMessage(from: HTMLElement, id: string): boolean {
  const row = from.closest('[data-find-root]')?.querySelector(`[data-entry-id="${CSS.escape(id)}"]`)
  row?.scrollIntoView({ block: 'center' })
  return !!row
}

/** A message's text with a right-click menu (with quick reactions on top); `items` gets the text selected in it when the menu opened, for its Copy. */
export function Bubble({ className, style, items, reactions, children }: { className: string; style?: React.CSSProperties; items: (selection: string) => MenuItem[]; reactions?: ReactionPick; children: React.ReactNode }) {
  const menu = useContextMenu()
  const selected = useSelectionAtMenu()
  return (
    <>
      <div
        className={className}
        style={style}
        onPointerDownCapture={selected.keep}
        onContextMenu={(e) => {
          selected.take(e)
          menu.onContextMenu(e)
        }}
      >
        {children}
      </div>
      <AnchoredMenu open={menu.open} onClose={menu.close} point={menu.point} items={() => items(selected.selection())} reactions={reactions} />
    </>
  )
}

/** The centered time label between runs of messages. */
export function TimeSeparator({ date }: { date: number }) {
  const tr = useTr()
  return <Text as="div" size="footnote" tone="tertiary" className="time-separator">{relativeTime.separator(date, tr)}</Text>
}

/** Where the user started a new session: the messages above it stay in sight, but the agent heard none of them. */
function SessionDivider({ text }: { text: string }) {
  const tr = useTr()
  return (
    <HStack gap={10} className="session-divider" role="separator">
      <Text size="footnote" tone="tertiary">{tr(text)}</Text>
    </HStack>
  )
}

const fullDate = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })

export function UserBubble({ entry, restore, reply, sideQuestion, rewind, openAttachmentPreview, pluginMenuItems }: { entry: Entry; restore?: () => void; reply?: () => void; sideQuestion?: () => void; rewind?: () => void; openAttachmentPreview?: (target: AttachmentPreviewTarget) => void; pluginMenuItems?: () => MenuItem[] }) {
  const store = useStore()
  const [hovering, setHovering] = useState(false)
  const status = entry.data.status
  // A picture here has the same menu as the bubble: reactions and Reply, its own copy items in place of Copy.
  const menu: MessageMenu = {
    items: () => [
      ...(reply ? [{ title: 'Reply', icon: 'arrowshape.turn.up.left', action: reply }] : []),
      ...(pluginMenuItems?.() ?? []),
    ],
    reactions: reactionPick(store, entry),
  }
  return (
    <div className="message user" title={fullDate.format(entry.createdAt)} onMouseEnter={() => setHovering(true)} onMouseLeave={() => setHovering(false)}>
      <div className="message-body">
        {entry.data.attachments?.length ? <AttachmentList attachments={entry.data.attachments} botId={entry.botId} menu={menu} onPreview={openAttachmentPreview ? (file) => openAttachmentPreview({ botId: entry.botId, uploadId: file.id, name: file.name, entryId: entry.id, source: 'uploads' }) : undefined} /> : null}
        {entry.data.text || entry.data.replyTo ? (
          <Bubble
            className="bubble user selectable"
            reactions={reactionPick(store, entry)}
            items={(selection) => [
              textCopyItem(entry.data.text, selection),
              ...(reply ? [{ title: 'Reply', icon: 'arrowshape.turn.up.left', action: reply }] : []),
              ...(sideQuestion ? [{ title: 'Side question', icon: 'questionmark.circle', action: sideQuestion }] : []),
              ...(pluginMenuItems?.() ?? []),
              ...(rewind ? [rewindItem(rewind)] : []),
            ]}
          >
            {entry.data.replyTo ? <QuoteRow quote={entry.data.replyTo} jumps={!isSideAskQuote(entry.data.replyTo)} /> : null}
            <SentText entry={entry} />
          </Bubble>
        ) : null}
        <PluginMessageCard entry={entry} />
        {status && status !== 'sent' ? <UserStatus entry={entry} hovering={hovering} restore={restore} /> : null}
        {/* Beside the bubble, inside its hover region: showing them never changes the height. */}
        <MessageActions className="leading" visible={hovering} reactions={reactionPick(store, entry)} reply={reply} rewind={rewind} copy={[...messageCopyItems(store, entry), ...(pluginMenuItems?.() ?? [])]} />
      </div>
    </div>
  )
}

function UserStatus({ entry, hovering, restore }: { entry: Entry; hovering: boolean; restore?: () => void }) {
  const tr = useTr()
  const store = useStore()
  const phase = store.deliveryPhase(entry)
  switch (phase ?? entry.data.status) {
    case 'sending':
      return <Text size="caption2" tone="tertiary">{tr(`Sending…`)}</Text>
    case 'unconfirmed':
      return <Text size="caption2" tone="tertiary">{tr('Delivery unconfirmed')}</Text>
    case 'missingAttachments':
    case 'failed':
      return (
        <HStack as="span" gap={2}>
          <Text size="caption2" weight="semibold" tone="danger" className="user-status-error">{tr(phase === 'missingAttachments' ? 'Attachments unavailable — restore and attach again' : 'Failed to send')}</Text>
          <IconButton title="Resend" icon="arrow.clockwise" size={24} disabled={phase === 'missingAttachments'} onClick={() => store.retry(entry)} />
          {restore ? <IconButton title="Restore to draft" icon="arrow.uturn.backward" size={24} onClick={restore} /> : null}
          <IconButton title="Dismiss" icon="xmark" size={24} onClick={() => store.discard(entry)} />
        </HStack>
      )
    case 'cancelled':
      return <Text size="caption2" tone="tertiary">{tr(`Not sent — stopped`)}</Text>
    default:
      return <Text size="caption" tone="tertiary" className={hovering ? 'user-status-time shown' : 'user-status-time'}>{relativeTime.time(entry.createdAt)}</Text>
  }
}

/** `plain` is a message read outside its chat (a reply in a thread): only Copy and a file's own actions, no
 * reactions, Reply or what it did. */
export function AgentBubble({ entry, ownerBotId, openTrace, reply, sideQuestion, openArtifact, openAttachmentPreview, pluginMenuItems, openPreview, onComposerDraft, onSendText, onExpandVisual, onAnnotateVisual, sentPickCards, onMarkPickSent, plain = false }: { entry: Entry; ownerBotId?: string; openTrace?: () => void; reply?: () => void; sideQuestion?: () => void; openArtifact?: (artifactId: string) => void; openAttachmentPreview?: (target: AttachmentPreviewTarget) => void; pluginMenuItems?: () => MenuItem[]; openPreview?: (path: string) => void; onComposerDraft?: (text: string) => void; onSendText?: PickSendFn; onExpandVisual?: (card: BubbleVisualCard, entryId: string, index: number) => void; onAnnotateVisual?: (card: BubbleVisualCard) => void; sentPickCards?: ReadonlySet<string>; onMarkPickSent?: (key: string) => void; plain?: boolean }) {
  const store = useStore()
  const [hovering, setHovering] = useState(false)
  const voiceNote = voiceNoteOf(entry.data)
  const { cards: visualCards, displayText } = useMemo(
    () => resolveEntryVisuals(entry),
    [entry.data.text, entry.data.visuals, entry.data.visualFallbackOnly],
  )
  const speakerBot = resolveEntrySpeakerBot(store.bots, (id) => store.remoteMember(id), entry, undefined, ownerBotId)
  const mentionBots = useMemo(() => store.roster.filter((candidate) => !candidate.plain), [store.roster])
  const isFileMessage = Boolean(!voiceNote && (entry.data.files?.length || entry.data.artifact || (!displayText && visualCards.length > 0)))
  const reactions = plain ? undefined : reactionPick(store, entry)
  const rest = (): MenuItem[] => [
    ...(reply ? [{ title: 'Reply', icon: 'arrowshape.turn.up.left', action: reply }] : []),
    ...(openTrace ? [{ title: 'Show what it did', icon: 'list.bullet', action: openTrace }] : []),
    ...(pluginMenuItems?.() ?? []),
  ]
  // A shared picture has the same menu as the bubble: reactions, Reply and what it did, its own items in place of Copy.
  // A voice note's player keeps the message's Copy (its text), as on the phones.
  const menu: MessageMenu = { items: rest, reactions }
  const download = (file: SharedFile) => downloadItem(store.fileDownloads.states.get(file.id), () => store.fileDownloads.toggle(store.client, entry.id, file))
  // The message's right-click items: its Copy, then what it can do. Its bubble and its task line (which stands outside
  // the bubble) open the same menu, so right-clicking either still offers Reply and Show what it did.
  const menuItems = (selection: string): MenuItem[] => [
    ...messageCopyItems(store, entry, selection),
    ...(voiceNote ? [download(voiceNote)] : []),
    ...(reply ? [{ title: 'Reply', icon: 'arrowshape.turn.up.left', action: reply }] : []),
    ...(sideQuestion ? [{ title: 'Side question', icon: 'questionmark.circle', action: sideQuestion }] : []),
    ...(openTrace ? [{ title: 'Show what it did', icon: 'list.bullet', action: openTrace }] : []),
    ...(pluginMenuItems?.() ?? []),
  ]
  const previewFile = (file: SharedFile) => {
    openAttachmentPreview?.({
      botId: entry.botId,
      uploadId: file.id,
      name: file.name,
      // The message that shared it: its bytes come over this message's own `readFile` channel, so a file on a remote
      // computer reads the same way as a local one.
      shared: { entryId: entry.id, size: file.size, sha256: file.sha256 },
      entryId: entry.id,
      source: 'shared-files',
    })
  }
  const verifiedFiles = entry.data.verifiedFiles
  const leftoverFiles = useMemo(
    () => unrenderedVerifiedFiles(displayText, verifiedFiles),
    [displayText, verifiedFiles],
  )
  const openVerifiedFile = (file: VerifiedWorkspaceFile) => {
    openPreview?.(buildVerifiedFilePreviewTarget(file))
  }
  const dragVerifiedFile = (file: VerifiedWorkspaceFile, event: React.DragEvent<HTMLElement>) => {
    event.preventDefault()
    event.dataTransfer.effectAllowed = 'copy'
    const targetBotId = entry.data.author || entry.botId
    void prepareAndStartFileDrag(`ws:${targetBotId}:${file.relativePath}`, async () => {
      const client = await store.ready()
      return prepareWorkspaceDragSource(
        (bId, rel) => client.previewRaw(bId, rel),
        targetBotId,
        file.relativePath,
        file.name,
      )
    }).catch(() => undefined)
  }
  const groupTask = groupTaskOf(entry.data.groupTask)
  return (
    <div
      className="message agent"
      data-group-task={groupTask ? groupTask.status : undefined}
      data-author={entry.data.author ?? entry.botId}
      title={fullDate.format(entry.createdAt)}
      onMouseEnter={() => setHovering(true)}
      onMouseLeave={() => setHovering(false)}
    >
      {/* The message the bot answers (`reply_to`), above its bubble. */}
      {entry.data.replyTo ? <QuoteRow quote={entry.data.replyTo} className="bubble-quote agent-quote" jumps /> : null}
      <div className="message-body">
        {groupTask ? (
          <GroupTaskMessage task={groupTask} />
        ) : (
          <Bubble
            className={isFileMessage ? 'file-message' : botAccentClass(speakerBot, 'bubble agent')}
            style={isFileMessage ? undefined : botAccentStyle(speakerBot)}
            reactions={reactions}
            items={menuItems}
          >
            {entry.data.artifact ? (
              <ArtifactCard botId={entry.botId} card={entry.data.artifact} open={() => openArtifact?.(entry.data.artifact!.id)} />
            ) : voiceNote ? (
              <>
                <VoiceNotePlayer entry={entry} file={voiceNote} menu={{ ...menu, items: () => [...messageCopyItems(store, entry), ...rest()] }} />
                <MarkdownText text={entry.data.text ?? ''} findable />
              </>
            ) : entry.data.files?.length ? (
              <div className="file-message-cards">{entry.data.files.map((file) => (
                <FileDownloadCard
                  key={file.id}
                  entry={entry}
                  file={file}
                  menu={menu}
                  onPreview={openAttachmentPreview && (isImageName(file.name) || canOpenAttachmentPreview({ plugins: store.plugins, computerId: store.computer.id, fileName: file.name })) ? previewFile : undefined}
                />
              ))}</div>
            ) : (
              <>
                {displayText ? (
                  <MarkdownText
                    text={displayText}
                    findable
                    verifiedFiles={verifiedFiles}
                    mentionBots={mentionBots}
                    onOpenPreview={openPreview}
                    onOpenVerifiedFile={openPreview ? openVerifiedFile : undefined}
                    onDragVerifiedFile={dragVerifiedFile}
                  />
                ) : null}
                {leftoverFiles.length ? (
                  <div className="agent-verified-files">
                    {leftoverFiles.map((file) => (
                      <FileChip
                        key={`${file.relativePath}:${file.line ?? file.page ?? file.sheet ?? ""}`}
                        file={file}
                        draggable
                        onOpen={() => openVerifiedFile(file)}
                        onDragStart={(_f, event) => dragVerifiedFile(file, event)}
                      />
                    ))}
                  </div>
                ) : null}
                {visualCards.length ? (
                  <div className="visual-card-stack">
                    {visualCards.map((card, index) => {
                      const cardKey = pickCardKey(entry.id, index)
                      return (
                        <VisualCard
                          key={cardKey}
                          card={card}
                          onExpand={onExpandVisual ? () => onExpandVisual(card, entry.id, index) : undefined}
                          onAnnotate={onAnnotateVisual ? () => onAnnotateVisual(card) : undefined}
                          onOpenPreview={openPreview}
                          onDraft={onComposerDraft}
                          onSend={onSendText}
                          pickSent={sentPickCards?.has(cardKey) ?? false}
                          onMarkPickSent={onMarkPickSent ? () => onMarkPickSent(cardKey) : undefined}
                        />
                      )
                    })}
                  </div>
                ) : null}
              </>
            )}
          </Bubble>
        )}
        <PluginMessageCard entry={entry} />
        {reactions && !groupTask ? <MessageActions className="trailing" visible={hovering} reactions={reactions} reply={reply} trace={openTrace} copy={[...messageCopyItems(store, entry), ...(pluginMenuItems?.() ?? [])]} /> : null}
      </div>
      <ThreadLine entry={entry} />
    </div>
  )
}

function detectMcpAppServerId(value: unknown, seen = new Set<object>()): string | null {
  if (!value || typeof value !== 'object' || seen.has(value as object)) return null
  seen.add(value as object)
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = detectMcpAppServerId(item, seen)
      if (found) return found
    }
    return null
  }
  const obj = value as Record<string, unknown>
  const meta = obj._meta
  if (meta && typeof meta === 'object' && !Array.isArray(meta)) {
    const ui = (meta as Record<string, unknown>).ui
    if (ui && typeof ui === 'object' && !Array.isArray(ui)) {
      const serverId = (ui as Record<string, unknown>).serverId
      if (typeof serverId === 'string' && serverId.length > 0) return serverId
    }
  }
  for (const nested of Object.values(obj)) {
    const found = detectMcpAppServerId(nested, seen)
    if (found) return found
  }
  return null
}

function PluginMessageCard({ entry }: { entry: Entry }) {
  const tr = useTr()
  const store = useLiveStore()
  const resourceUri = detectMcpAppsUiResource(entry.data) ?? detectMcpAppsUiResource((entry.data as { toolResult?: unknown }).toolResult)
  const serverId = detectMcpAppServerId(entry.data) ?? detectMcpAppServerId((entry.data as { toolResult?: unknown }).toolResult)
  const [expanded, setExpanded] = useState(false)
  if (!resourceUri) return null
  return (
    <div className="plugin-message-card" data-resource-uri={resourceUri}>
      <button
        type="button"
        className="plugin-message-card-toggle"
        aria-expanded={expanded}
        onClick={() => setExpanded((value) => !value)}
      >
        <Icon name="puzzlepiece" size={12} />
        <Text size="caption" tone="secondary">{tr(expanded ? 'Hide plugin card' : 'Show plugin card')}</Text>
      </button>
      {expanded ? (
        <McpAppFrame
          computerId={store.computer.id}
          botId={entry.botId}
          entryId={entry.id}
          serverId={serverId}
          resourceUri={resourceUri}
          className="plugin-message-card-frame"
        />
      ) : null}
    </div>
  )
}

export function NoticeRow({ entry, addFallback, allEntries }: { entry: Entry; addFallback?: () => void; allEntries?: readonly Entry[] }) {
  const tr = useTr()
  const entries = allEntries ?? [entry]
  const suppressed = useFailureNoticeSuppressed(entries)
  if (suppressed.has(entry.id) || hasStructuredGroupTaskFailure(entry, entries)) return null
  const canonical = failureNoticeText(entry)
  const text = tr(canonical ?? entry.data.text ?? '')
  const store = useLiveStore()
  const attribution = failureNoticeAttribution(entry, tr, resolveEntrySpeakerBot(store.bots, (id) => store.remoteMember(id), entry)?.name)
  if (entry.data.callSeconds !== undefined) {
    return (
      <HStack justify="center" gap={6}>
        <Icon name="waveform" size={10} color="var(--secondary)" />
        <Text size="footnote" tone="secondary" tabular>{text + callLength(entry.data.callSeconds)}</Text>
      </HStack>
    )
  }
  switch (entry.data.style) {
    case 'error':
      return (
        <HStack align="flex-start" gap={8} className="chat-notice-error">
          <Icon name="exclamationmark.triangle.fill" size={10} color="var(--danger)" />
          <VStack gap={10} align="flex-start">
            <Text size="footnote" tone="text" className="selectable">{attribution ? `${attribution} · ${text}` : text}</Text>
            <ThreadLine entry={entry} />
            {addFallback ? <Button kind="secondary" onClick={addFallback}>{tr('Add a fallback')}</Button> : null}
            {entry.data.connectorReconnect ? <ConnectorReconnectAction reconnect={entry.data.connectorReconnect} /> : null}
          </VStack>
        </HStack>
      )
    default:
      if (entry.data.continueChain) return <ContinueChainNotice entry={entry} text={text} />
      if (entry.data.projectSettings) return <ProjectSettingsOffer entry={entry} text={text} />
      if (entry.data.planThread) return <PlanThreadNotice entry={entry} text={text} />
      return <Text as="div" size="footnote" tone="secondary" className="chat-notice">{text}</Text>
  }
}

/** Inline one-click Reconnect action for a sanitized connector auth refusal notice inside a chat. */
function ConnectorReconnectAction({ reconnect }: { reconnect: NonNullable<Entry['data']['connectorReconnect']> }) {
  const tr = useTr()
  const store = useLiveStore()
  const plugins = usePlugins(store)
  const mountedAtSeq = useRef(plugins.refreshSeq)
  const inFlightRef = useRef(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [locallyReconnected, setLocallyReconnected] = useState(false)
  const [replacingKey, setReplacingKey] = useState<InstalledConnector | null>(null)
  const [composioApp, setComposioApp] = useState<ComposioApp | null>(null)

  useEffect(() => {
    if (store.client) void plugins.refreshPassive()
  }, [plugins, store.client])

  const liveConnector = plugins.installedConnectors.find((c) => c.id === reconnect.connectorId)
  const state = chatReconnectState({
    connector: liveConnector,
    refreshedSinceMount: plugins.refreshSeq > mountedAtSeq.current,
    locallyReconnected,
  })

  if (state === 'removed') return null
  if (state === 'connected') {
    return (
      <HStack as="span" gap={6} className="request-card-status">
        <Icon name="checkmark" size={11} weight="semibold" />
        <Text size="footnote" tone="secondary">{tr('Connected')}</Text>
      </HStack>
    )
  }

  const handleReconnect = async () => {
    const client = store.client
    if (!client || inFlightRef.current || replacingKey || composioApp) return
    inFlightRef.current = true
    setBusy(true)
    setError(null)
    try {
      const connector = (await market.connectors(client)).find((c) => c.id === reconnect.connectorId)
      if (!connector) {
        await plugins.refresh()
        return
      }
      const action = reconnectAction(connector, null)
      switch (action) {
        case 'signIn': {
          const ok = await plugins.signIn(connector.id)
          if (ok) {
            await plugins.refresh()
            if (signInFinished(plugins.installedConnectors.find((c) => c.id === connector.id))) {
              setLocallyReconnected(true)
            }
          }
          break
        }
        case 'replaceKey':
          setReplacingKey(connector)
          break
        case 'composio': {
          const app = composioAppOf(connector)
          if (app) setComposioApp(app)
          break
        }
        case 'checkAgain': {
          const verified = await market.verifyConnector(client, connector.id)
          await plugins.refresh()
          const refreshed = plugins.installedConnectors.find((c) => c.id === connector.id)
          if (checkAgainResolved(verified.status, refreshed)) setLocallyReconnected(true)
          break
        }
      }
    } catch (e) {
      setError(errorText(e))
    } finally {
      inFlightRef.current = false
      setBusy(false)
    }
  }

  return (
    <>
      <HStack gap={8}>
        {busy ? <Spinner size={14} /> : null}
        <Button kind="secondary" disabled={busy} onClick={() => void handleReconnect()}>
          {tr('Reconnect')}
        </Button>
      </HStack>
      {error ? <Text size="footnote" tone="danger">{error}</Text> : null}
      <FormSheet open={replacingKey !== null} onClose={() => setReplacingKey(null)}>
        {replacingKey ? (
          <ConnectorCredentialEditor
            key={replacingKey.id}
            connector={replacingKey}
            onSaved={() => {
              setLocallyReconnected(true)
              void plugins.refresh()
            }}
          />
        ) : null}
      </FormSheet>
      <FormSheet open={composioApp !== null} onClose={() => setComposioApp(null)}>
        {composioApp ? (
          <ComposioConnectSheet
            key={composioApp.slug}
            app={composioApp}
            done={() => {
              setComposioApp(null)
              setLocallyReconnected(true)
              void plugins.refresh()
            }}
          />
        ) : null}
      </FormSheet>
    </>
  )
}

/** A chain paused near its usage limit, with Continue to let it go on. */
function ContinueChainNotice({ entry, text }: { entry: Entry; text: string }) {
  const tr = useTr()
  const store = useLiveStore()
  return (
    <VStack gap={8} align="center">
      <Text as="div" size="footnote" tone="secondary" className="chat-notice">{text}</Text>
      {store.answering.has(entry.id) ? <Spinner size={14} /> : <Button kind="secondary" onClick={() => store.continueChain(entry)}>{tr('Continue')}</Button>}
    </VStack>
  )
}

/** An offer of the default project's agent settings: Use project settings / Not now while the bot is still asked,
 * then the answer. */
function ProjectSettingsOffer({ entry, text }: { entry: Entry; text: string }) {
  const tr = useTr()
  const store = useLiveStore()
  const bot = store.bots.get(entry.botId)
  const offer = offerOf(entry.data, bot)
  const actions = store.answering.has(entry.id) ? <Spinner size={14} /> : bot && offer === 'ask' ? (
    <HStack gap={8}>
      <Button onClick={() => store.setProjectSettings(bot, true, entry)}>{tr('Use project settings')}</Button>
      <Button kind="secondary" onClick={() => store.setProjectSettings(bot, false, entry)}>{tr('Not now')}</Button>
    </HStack>
  ) : offer === 'on' || offer === 'off' ? <Text size="caption" tone="tertiary">{tr(answerLine(offer))}</Text> : null
  return (
    <VStack gap={8} align="center">
      <Text as="div" size="footnote" tone="secondary" className="chat-notice selectable">{text}</Text>
      {actions}
    </VStack>
  )
}

/** A message's reactions: the user's (clicking one takes it back), then the bots', each emoji with the avatars of the
 * bots that chose it. */
export function ReactionsRow({ entry }: { entry: Entry }) {
  const store = useStore()
  const tr = useTr()
  const mine = entry.data.reactions ?? []
  const theirs = groupBotReactions(entry.data.botReactions ?? [])
    .map(({ emoji, bots }) => ({ emoji, bots: bots.map((id) => store.bots.get(id)).filter((b): b is Bot => !!b) }))
    .filter((g) => g.bots.length)
  if (!mine.length && !theirs.length) return null
  return (
    <HStack align="stretch" gap={4}>
      {mine.map((emoji) => (
        <button key={emoji} className="press reaction-chip" title={fill(tr('Remove {emoji}'), { emoji })} aria-label={fill(tr('Remove reaction {emoji}'), { emoji })} onClick={() => store.react(entry, emoji)}>
          <Text size="body">{emoji}</Text>
        </button>
      ))}
      {theirs.map(({ emoji, bots }) => {
        const label = `${bots.map((b) => b.name).join(', ')} reacted ${emoji}`
        return (
          <HStack key={`bots-${emoji}`} gap={4} className="reaction-chip" title={label} aria-label={label} role="img">
            <Text size="body">{emoji}</Text>
            <HStack as="span" className="reaction-chip-bots">
              {bots.slice(0, 3).map((b) => (
                <span key={b.id}>
                  <BotAvatar bot={b} size={16} animated={false} />
                </span>
              ))}
            </HStack>
          </HStack>
        )
      })}
    </HStack>
  )
}

/** Compact actions beside the bubble: a reaction strip, reply, rewind (the user's own), and more (copy, what it did). */
function MessageActions({ visible, className, reactions, reply, rewind, trace, copy }: {
  visible: boolean
  className: string
  reactions: ReactionPick
  reply?: () => void
  rewind?: () => void
  trace?: () => void
  /** What its Copy is (`copyItems`). */
  copy: MenuItem[]
}) {
  const tr = useTr()
  const [menu, setMenu] = useState<'reactions' | 'more' | null>(null)
  const smile = useRef<HTMLButtonElement>(null)
  const more = useRef<HTMLButtonElement>(null)
  const shown = visible || menu !== null
  return (
    <div className={`message-actions ${className} ${shown ? 'shown' : ''}`} aria-hidden={!shown}>
      <button ref={smile} className="message-action" title={tr('Add reaction')} aria-label={tr('Add reaction')} onClick={() => setMenu('reactions')}>
        <Icon name="face.smiling" size={14} />
      </button>
      {reply ? <IconButton title="Reply" icon="arrowshape.turn.up.left" size={26} onClick={reply} /> : null}
      {rewind ? <IconButton {...REWIND_ACTION} size={26} onClick={rewind} /> : null}
      <button ref={more} className="message-action" title={tr('More message actions')} aria-label={tr('More message actions')} onClick={() => setMenu('more')}>
        <Icon name="ellipsis" size={14} />
      </button>
      <AnchoredMenu open={menu === 'reactions'} onClose={() => setMenu(null)} anchor={smile} items={() => []} reactions={reactions} />
      <AnchoredMenu
        open={menu === 'more'}
        onClose={() => setMenu(null)}
        anchor={more}
        items={() => [...copy, ...(trace ? [{ title: 'Show what it did', icon: 'list.bullet', action: trace }] : [])]}
      />
    </div>
  )
}
