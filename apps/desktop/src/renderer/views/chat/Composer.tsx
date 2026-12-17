import { forwardRef, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { artifactDraftKey, artifactQuote, type Artifact } from '@shared/artifacts'
import { isGroup, isWorkingIn, type Bot, type ReplyQuote } from '@shared/models'
import { fill } from '@shared/fill'
import { Icon } from '../../components/Icon'
import { IconButton } from '../../components/Controls'
import { AnchoredMenu, type MenuItem } from '../../components/Menu'
import { RecordingPill } from '../../components/RecordingPill'
import { Dialog, Sheet, usePresence } from '../../components/Overlay'
import { VoiceChatSettingsView } from '../settings/VoiceChatSettingsView'
import { HStack, VStack } from '../../components/Stack'
import { useModel } from '../../lib/observable'
import { avatarColor } from '../../lib/theme'
import type { OutgoingFile } from '../../store/outgoing-files'
import { useAppLanguage, useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { pluginsFor } from '../marketplace/plugins'
import { analytics } from '../../store/analytics'
import { ComposerField } from './ComposerField'
import { replaceOffsets, selectOffsets } from './capsule-editor'
import { BotRunOptions } from './RunOptions'
import { CommandMenu, MentionMenu, useComposerMenu } from './ComposerMenu'
import { ComposerAttachment } from './ComposerAttachment'
import { useComposerFiles } from './use-composer-files'
import { collectComposerGallery } from './composer-gallery'
import type { Entry } from '@shared/models'
import type { PreviewFile } from '@shared/preview'
import type { GalleryItem } from './gallery-items'
import { QuoteRow } from './ChatRows'
import { useDictation } from './dictation-platform'
import { DictationEngineMenu } from './DictationEngineMenu'
import {
  atSuggestionsForTrigger,
  atTrigger,
  fileMentionInsert,
  memberMentionInsert,
  removeMemberMention,
  resolveGroupMentionState,
  returnAtSuggestion,
  withAtSuggestion,
  type AtSuggestion,
  type AtTrigger,
  type GroupMentionChip,
} from './mentions'
import { workspaceFilesCache, workspaceFilesScopeKey } from './workspace-files-cache'
import { builtInCommand, capsules as capsulesOf, chatCommands, matching, offeredAt, pluginSlashCommandMatch, returnRuns, sideCommandQuestion, slashCommands, type SlashCommand } from './slash-commands'
import { commandInsert, removedCapsule, slashTrigger, type Caret } from './command-capsules'
import { clearPendingReviewNotes, removePendingReviewNote, usePendingReviewNotes, type PendingReviewNote } from './review-note-drafts'
import { annotationLocation } from '../../../shared/preview-annotations'
import { MAX_DRAFT_ATTACHMENTS, validateAndDecodeDraftAttachments } from './draft-attachments'
import { useSubmitAfterRender, useVoiceShortcut } from './voice-shortcut-keys'

type Trailing = 'interrupt' | 'stop' | 'call' | 'send'

const EMPTY_ENTRIES: readonly Entry[] = []

/** Where the box writes in place of the bot's chat: one of the bot's threads, or the one its first message starts. */
export interface ThreadBox {
  /** The draft's key: the bot's id first, so the draft goes with the bot (`removeBot`). */
  draftKey: string
  placeholder: string
  /** A turn runs there: the empty box stops it (`stop`). */
  working: boolean
  /** It takes files with a message too, as the chat does (a thread's first one too, where the host can). */
  files?: boolean
  /** The key its files are kept by, in place of `draftKey`: a new thread's box keeps them as its bot changes. */
  keepFiles?: string
  /** A promise makes the box wait, and keep the words when it fails. */
  send: (text: string, files: OutgoingFile[]) => void | Promise<unknown>
  stop?: () => void
  /** What the thread runs on, as chips in the box's row (the bot's chat shows its own). */
  controls?: ReactNode
  /** ↑ in the empty box: the thread's last queued message comes back to it; false when none waits. */
  recallLast?: () => boolean
}

/**
 * The message box under a chat: send, or stop while the bot (or the group) is working there. A leading `/` lists
 * the commands (a group's are its bots'), a `/` later in the text the skills, and a picked command shows as a capsule; in a group, typing `@` lists its bots. While `reply` is set, the
 * message it quotes sits at the top of the box and goes out with the next send. Under an artifact, `about` is the
 * artifact: the box keeps a draft of its own, and every message replies to the artifact's card. For a `thread` it is
 * the same box, writing there: text, dictation and files where the thread takes them, without what only the chat takes
 * (replies, calls).
 */
export function Composer({ botId, reply = null, about = null, thread = null, cancelReply, recallLast, onCall, onInterrupt, onSideAsk, focusRequest = 0, onPluginSlash, onOpenGalleryItem }: {
  botId: string
  reply?: ReplyQuote | null
  about?: Artifact | null
  thread?: ThreadBox | null
  cancelReply?: () => void
  /** ↑ in the empty box: the chat's last queued message comes back to it; false when none waits. */
  recallLast?: () => boolean
  /** Opens the floating side question; `question` asks it at once (`/side …`), `quote` is the message it quotes. */
  onSideAsk?: (question?: string, quote?: ReplyQuote | null) => void
  /** Starts a voice call; while the box is empty it takes the send button's place. */
  onCall?: (() => void) | null
  /** Interrupts the bot while it is speaking in a voice call. */
  onInterrupt?: (() => void) | null
  /** A rising number asks the box to take the focus (the side conversation brought a conclusion back). */
  focusRequest?: number
  /** Opens a plugin slot when a slash command names `slotTarget`. */
  onPluginSlash?: (invocation: { pluginId: string; command: string; args: string; botId: string; slotTarget?: string }) => void
  /** Opens a gallery item in the chat's existing preview stage. */
  onOpenGalleryItem?: (item: GalleryItem) => void
}) {
  const store = useStore()
  // Remount transient editor state (selection, attachments, IME) when its destination changes.
  return <DestinationComposer key={JSON.stringify([store.contextId, store.computer.id, botId, about?.id, thread?.draftKey])}
    botId={botId} reply={reply} about={about} thread={thread} cancelReply={cancelReply} recallLast={thread?.recallLast ?? recallLast} onCall={onCall} onInterrupt={onInterrupt} onSideAsk={onSideAsk} focusRequest={focusRequest} onPluginSlash={onPluginSlash} onOpenGalleryItem={onOpenGalleryItem} />
}

function DestinationComposer({ botId, reply, about, thread, cancelReply, recallLast, onCall, onInterrupt, onSideAsk, focusRequest, onPluginSlash, onOpenGalleryItem }: {
  botId: string; reply: ReplyQuote | null; about: Artifact | null; thread: ThreadBox | null; cancelReply?: () => void; recallLast?: () => boolean; onCall?: (() => void) | null; onInterrupt?: (() => void) | null; onSideAsk?: (question?: string, quote?: ReplyQuote | null) => void; focusRequest: number; onPluginSlash?: (invocation: { pluginId: string; command: string; args: string; botId: string; slotTarget?: string }) => void; onOpenGalleryItem?: (item: GalleryItem) => void
}) {
  const store = useStore()
  const tr = useTr()
  const plugins = useModel(pluginsFor(store))
  const bot = store.bots.get(botId) ?? null
  const drafts = store.composerDrafts
  const draftKey = thread?.draftKey ?? (about ? artifactDraftKey(about) : botId)
  const draft = useSyncExternalStore(drafts.subscribe, () => drafts.get(draftKey))
  const setDraft = (text: string) => drafts.set(draftKey, text)
  const [voiceSettings, setVoiceSettings] = useState(false)
  const dictation = useDictation((change) => drafts.set(draftKey, change(drafts.get(draftKey))), () => setVoiceSettings(true))
  const field = useRef<HTMLDivElement>(null)
  /** Where the caret is in the draft; null while the box isn't focused (a query then ends the draft). */
  const [caret, setCaret] = useState<Caret | null>(null)
  /** Text pasted into this draft since the last send. */
  const pasted = useRef<string[]>([])
  const working = thread ? thread.working : !!bot && isWorkingIn(bot, botId)
  // A thread says itself whether it takes files: one about to start may have no bot yet.
  const canAttach = thread ? !!thread.files : !!bot
  const attach = useComposerFiles(canAttach, thread?.keepFiles ?? draftKey, !thread && !about ? botId : undefined)
  const files = attach.files
  const pendingNotes = usePendingReviewNotes(botId)
  // Notes are staged for the main chat only: a thread or an artifact reply has its own destination and must not
  // show, send or clear what is waiting in the main composer.
  const reviewNotes = thread || about ? [] : pendingNotes
  const galleryRef = useRef<HTMLButtonElement>(null)
  const [galleryOpen, setGalleryOpen] = useState(false)
  const entries = thread || about || !onOpenGalleryItem ? EMPTY_ENTRIES : store.allEntries(botId)
  const gallerySignature = entries.map((entry) => `${entry.id}:${entry.updatedAt ?? entry.createdAt}`).join('|')
  const galleryItems = useMemo(() => collectComposerGallery(entries, botId), [entries, botId, gallerySignature])
  // Chips and a brought-back quote alone are enough to send; the typed draft stays the user's own words until a message actually goes out.
  const empty = !draft.trim() && !files.length && !reviewNotes.length && !reply
  // A thread's first message waits for the computer's answer (`ThreadBox.send`).
  const [starting, setStarting] = useState(false)
  /** Why Plan can't run here, shown once the unavailable Plan item is picked (the host's words). */
  const [planWhy, setPlanWhy] = useState<string | null>(null)
  const canSend = !empty && !starting && (store.connection.kind === 'online' || (!thread && store.canQueue && !files.length && !reviewNotes.some((note) => note.attachments.length > 0)))

  const members = bot && isGroup(bot) ? store.members(bot) : []
  const isGroupComposer = !!bot && isGroup(bot) && !thread
  const mentionState = isGroupComposer
    ? resolveGroupMentionState(draft, members)
    : { chips: [], mentions: [], directed: false }

  const removeMention = (member: Bot) => {
    const next = removeMemberMention(draft, member, members)
    if (next !== draft) setDraft(next)
    field.current?.focus()
  }

  const name = bot?.name ?? ''
  const placeholder = thread
    ? thread.placeholder
    : about
    ? tr('Message about “{title}”').replace('{title}', about.title)
    : reply
    ? tr('Reply…')
    : bot && isGroup(bot)
      ? tr('Ask everyone · @ to ask one bot')
      : working
        ? tr('Queue a message for {name}').replace('{name}', name)
        : tr('Ask {name}').replace('{name}', name)

  // The chat's sent bubbles draw its commands as capsules (CommandText), so read the skills once even before a `/` is typed.
  useEffect(() => { void plugins.load() }, [plugins])
  // Picking a message to reply to brings the caret here.
  useEffect(() => {
    if (reply) field.current?.focus()
  }, [reply])
  // A conclusion brought back from the side conversation is there to review and send.
  useEffect(() => {
    if (focusRequest) field.current?.focus()
  }, [focusRequest])
  // A thread opened or about to start is there to be written to.
  useEffect(() => {
    if (thread) field.current?.focus({ preventScroll: true })
  }, [])

  const liveAt = caret && caret.start !== caret.end ? null : atTrigger(draft, caret?.end ?? draft.length, members)
  const lastAtRef = useRef<{ draft: string; trigger: AtTrigger } | null>(null)
  if (liveAt) {
    lastAtRef.current = { draft, trigger: liveAt }
  } else if (lastAtRef.current && lastAtRef.current.draft !== draft) {
    lastAtRef.current = null
  }
  const atTarget = liveAt ?? (lastAtRef.current?.draft === draft ? lastAtRef.current.trigger : null)
  const canLoadWorkspaceFiles = !!bot && (isGroup(bot) ? bot.projects.length > 0 : !bot.plain && (bot.projects.length > 0 || Boolean(bot.cwd)))
  const fileTriggerActive = atTarget?.fileQuery !== null && canLoadWorkspaceFiles && store.connection.kind === 'online'
  const computerId = store.computer.id
  const scopeKey = workspaceFilesScopeKey(computerId, botId)
  const [workspaceFilesState, setWorkspaceFilesState] = useState<{ key: string; files: PreviewFile[] }>(() => ({
    key: scopeKey,
    files: workspaceFilesCache.peek(computerId, botId) ?? [],
  }))
  const attemptedFileFetchRef = useRef<string | null>(null)
  if (!fileTriggerActive) {
    attemptedFileFetchRef.current = null
  }
  useEffect(() => {
    if (attemptedFileFetchRef.current !== scopeKey) {
      attemptedFileFetchRef.current = null
    }
    if (!fileTriggerActive) return
    const cached = workspaceFilesCache.peek(computerId, botId)
    if (cached) {
      setWorkspaceFilesState({ key: scopeKey, files: cached })
      return
    }
    if (attemptedFileFetchRef.current === scopeKey) return
    attemptedFileFetchRef.current = scopeKey
    let active = true
    void workspaceFilesCache
      .load(computerId, botId, async () => {
        const client = await store.ready()
        return (await client.previewFiles(botId, { includeAll: true })).files
      })
      .then((loaded) => {
        if (!active) return
        setWorkspaceFilesState({ key: scopeKey, files: loaded })
      })
    return () => { active = false }
  }, [fileTriggerActive, computerId, botId, scopeKey, store])

  const workspaceFiles = canLoadWorkspaceFiles
    ? (workspaceFilesCache.peek(computerId, botId) ?? (workspaceFilesState.key === scopeKey ? workspaceFilesState.files : []))
    : []
  const suggestions = atSuggestionsForTrigger(atTarget, members, workspaceFiles)
  const pickAt = (picked: AtSuggestion) => {
    if (!atTarget) return
    if (field.current) {
      const inserted = picked.kind === 'file'
        ? fileMentionInsert(draft, atTarget, picked.file.relativePath)
        : memberMentionInsert(draft, atTarget, picked.member, members)
      const hadTrailingSpace = draft[atTarget.end] === ' '
      replaceOffsets(field.current, atTarget.start, atTarget.end, inserted)
      if (hadTrailingSpace) {
        const nextCaret = atTarget.start + inserted.length + 1
        selectOffsets(field.current, nextCaret)
        setCaret({ start: nextCaret, end: nextCaret })
      }
    } else {
      setDraft(withAtSuggestion(draft, atTarget, picked, members))
    }
    field.current?.focus()
  }
  const mentionMenu = useComposerMenu(
    draft,
    atTarget?.end ?? -1,
    suggestions,
    pickAt,
    (picked) => (atTarget ? returnAtSuggestion(picked, draft.slice(0, atTarget.end)) : true),
  )

  const trigger = caret && caret.start !== caret.end ? null : slashTrigger(draft, caret?.end ?? draft.length)
  const allCommands = slashCommands(bot, '', plugins.installedSkills, members, store.hasPlanThreads, store.plugins)
  const offered = chatCommands(allCommands, !!thread)
  const capsules = capsulesOf(offered)
  const commands = trigger === null ? [] : offeredAt(matching(offered, trigger.query), trigger.place)

  const run = (command: SlashCommand) => {
    if (!bot) return
    switch (command.action.kind) {
      case 'side':
        // The side question is its own small window, never a line in this chat's draft.
        if (onSideAsk) {
          setDraft('')
          cancelReply?.()
          onSideAsk(undefined, reply)
        } else {
          setDraft('/side ')
        }
        break
      case 'plan':
        // Listed but unavailable here: say why instead of filling in (a `/plan` typed out still goes to the host).
        if (command.unavailable) {
          analytics.track({ event: 'plan_unavailable', reason: command.unavailable.reason, at: 'command' })
          setPlanWhy(command.unavailable.text)
          return
        }
        setDraft(`/${command.name} `)
        break
      case 'new':
        store.newSession(bot.id, 'command')
        setDraft('')
        break
      case 'skill':
      case 'agent':
        // In place of the `/partial`, the way typing would, so it can be undone (an agent's command is listed only for a
        // whole-draft `/partial`, its skills later in the text too).
        if (trigger && field.current) replaceOffsets(field.current, trigger.start, trigger.end, commandInsert(draft, trigger, command.name))
        break
      case 'plugin': {
        const action = command.action
        const prefix = `/${action.command}`
        const trimmed = draft.trimStart()
        const args = trimmed.toLowerCase().startsWith(prefix.toLowerCase())
          ? trimmed.slice(prefix.length).trim()
          : ''
        onPluginSlash?.({
          pluginId: action.pluginId,
          command: action.command,
          args,
          botId,
          slotTarget: action.slotTarget,
        })
        setDraft('')
        break
      }
    }
    field.current?.focus()
  }
  const commandMenu = useComposerMenu(draft, trigger?.end ?? -1, commands, run, (c) => returnRuns(c, trigger?.query ?? ''))

  const submit = () => {
    const side = thread ? null : sideCommandQuestion(draft)
    const pluginMatch = side || files.length || thread
      ? null
      : pluginSlashCommandMatch(bot, draft, plugins.installedSkills, members, store.hasPlanThreads, store.plugins)
    const command = side || pluginMatch ? null : (files.length || thread ? null : builtInCommand(bot, draft, store.hasPlanThreads))
    if (!side && !pluginMatch && !command && !canSend) return
    // Sent once the words still on their way are in the box, with what was typed.
    if (dictation.busy) return dictation.finish(submitLater)
    // `/side …` opens the side question beside the chat; it never leaves this app as a chat message, whatever the
    // computer on the other end runs.
    if (side) {
      const quote = reply ?? null
      cancelReply?.()
      setDraft('')
      onSideAsk?.(side.question || undefined, quote)
      return
    }
    if (pluginMatch) {
      const action = pluginMatch.command.action
      if (action.kind === 'plugin') {
        onPluginSlash?.({
          pluginId: action.pluginId,
          command: action.command,
          args: pluginMatch.args,
          botId,
          slotTarget: action.slotTarget,
        })
        setDraft('')
        field.current?.focus()
      }
      return
    }
    if (command) return run(command)
    const sent = () => {
      cancelReply?.()
      pasted.current = []
      setDraft('')
      if (!thread && !about) clearPendingReviewNotes(botId)
      attach.clear()
      field.current?.focus()
    }
    const allPasted = [...store.takeRecalledPasted(draftKey), ...pasted.current]
    if (!thread) {
      const targeting = mentionState
      const lines = reviewNotes.map((note) => note.markdown)
      const message = lines.length
        ? [draft.trimEnd(), '请在当前工作区的预览中处理以下修改意见：', ...lines].filter(Boolean).join('\n\n')
        : draft
      const noteFiles = validateAndDecodeDraftAttachments(
        reviewNotes.flatMap((note) => note.attachments).slice(0, Math.max(0, MAX_DRAFT_ATTACHMENTS - files.length)),
      )
      store.send(message, botId, {
        files: [...files, ...(noteFiles.ok ? noteFiles.files.map((file) => ({ id: crypto.randomUUID(), name: file.name, data: file.data })) : [])],
        pasted: allPasted,
        replyTo: reply ?? (about && artifactQuote(about)),
        ...(targeting.mentions.length ? { mentions: targeting.mentions, directed: targeting.directed } : {}),
      })
    }
    const waits = thread?.send(draft, files)
    if (!waits) return sent()
    setStarting(true)
    void waits.then(sent, () => {}).finally(() => setStarting(false))
  }
  const submitLater = useSubmitAfterRender(submit)
  useVoiceShortcut(dictation, draft, submitLater, () => field.current?.focus())

  const trailing: Trailing = onInterrupt && empty ? 'interrupt' : working && empty ? 'stop' : onCall && empty ? 'call' : 'send'
  const [symbol, label] = ({
    interrupt: ['stop.fill', 'Interrupt'],
    stop: ['stop.fill', tr('Stop')],
    call: ['waveform', tr('Call')],
    send: ['arrow.up', 'Send'],
  } as const)[trailing]
  const enabled = trailing !== 'send' || canSend

  return (
    <VStack>
      <div className="composer" {...attach.drop}>
        {attach.dropActive ? (
          <div className="composer-drop-overlay" aria-live="polite">{tr('Drop files to attach')}</div>
        ) : null}
        <div className="composer-surface">
          <CommandMenu menu={commandMenu} agentName={(id) => store.backendName(id)} />
          <MentionMenu menu={mentionMenu} />
          <ComposerReveal open={!!reply}>
            {reply ? (
              <HStack gap={4} className="composer-reply">
                <QuoteRow quote={reply} className="composer-reply-quote" />
                <IconButton title="Cancel reply" icon="xmark" size={24} onClick={cancelReply} />
              </HStack>
            ) : null}
          </ComposerReveal>
          <RecallFlash draftKey={draftKey} />
          {isGroupComposer ? <ComposerGroupMentions chips={mentionState.chips} onRemove={removeMention} /> : null}
          <ComposerReviewNotes botId={botId} notes={reviewNotes} />
          <ComposerFiles files={files} remove={attach.remove} />
          <div className="composer-box">
            {/* The field on top; under it a row of what it sends with: files, what the bot runs on, the mic and send /
                stop / call. */}
            <ComposerField
              field={field}
              value={draft}
              placeholder={placeholder}
              label={thread ? thread.placeholder : tr(reply ? 'Reply' : 'Message')}
              capsules={capsules}
              onCaret={setCaret}
              onChange={(text, at) => {
                const removed = removedCapsule(draft, text, capsules)
                if (removed) analytics.track({ event: 'skill_chip_removed', place: removed })
                setDraft(text)
                setCaret(at)
                // Starting a command: list the computer's skills again.
                if (bot && at && slashTrigger(text, at.end)?.query === '') void plugins.refresh()
              }}
              onSend={submit}
              onKey={(e, inInputMethod, at) => {
                if (commandMenu.onKey(e, inInputMethod, at) || mentionMenu.onKey(e, inInputMethod, at)) return true
                // ↑ in the empty box, or in one the last ↑ filled and nothing changed since: the last queued message
                // comes back to edit (again: the one before it).
                const last = store.lastRecall
                const again = last?.via === 'key' && last.draftKey === draftKey && last.text === draft
                if (e.key === 'ArrowUp' && !inInputMethod && (empty || again) && recallLast?.()) {
                  e.preventDefault()
                  return true
                }
                if (e.key !== 'Escape' || !reply) return false
                e.preventDefault()
                cancelReply?.()
                return true
              }}
              onPaste={(e) => {
                // Pasted text is sent marked as pasted: memory never takes it as the user's own words.
                if (e.clipboardData.types.includes('text/plain') && !e.clipboardData.files.length) pasted.current.push(e.clipboardData.getData('text/plain'))
                attach.paste(e)
              }}
            />
            <div className="composer-toolbar">
            {canAttach ? (
              <AddFilesButton
                ref={galleryRef}
                pick={attach.pick}
                menuOpen={onOpenGalleryItem ? galleryOpen : false}
                onToggleMenu={onOpenGalleryItem ? () => setGalleryOpen((open) => !open) : undefined}
              />
            ) : null}
            {onOpenGalleryItem ? (
              <AnchoredMenu
                open={galleryOpen}
                onClose={() => setGalleryOpen(false)}
                anchor={galleryRef}
                items={(): MenuItem[] => [
                  { title: tr('Media & files'), icon: 'paperclip', action: () => { setGalleryOpen(false); attach.pick() } },
                  { title: galleryItems.length ? tr('Gallery') : tr('No media or files in this chat'), icon: 'photo', disabled: !galleryItems.length, action: () => { setGalleryOpen(false); onOpenGalleryItem(galleryItems[0]!) } },
                ]}
              />
            ) : null}
            <span className="composer-toolbar-space" />
            {thread ? thread.controls : bot && !isGroup(bot) ? <BotRunOptions bot={bot} /> : null}
            {dictation.listening || dictation.transcribing ? (
              <RecordingPill
                startedAt={dictation.startedAt}
                sample={() => dictation}
                onStop={() => dictation.finish()}
                transcribing={dictation.transcribing}
                className="composer-recording"
              />
            ) : dictation.available ? (
              <HStack as="span" gap={0} className="composer-mic-group">
                <button className="press composer-mic" aria-label={tr('Dictate')} title={tr('Dictate')} onClick={() => dictation.start(draft)}>
                  <Icon name="mic" size={13} weight="medium" />
                </button>
                <DictationEngineMenu />
              </HStack>
            ) : null}
            <button
              className={trailing === 'interrupt' ? 'press composer-send interrupt' : 'press composer-send'}
              disabled={!enabled}
              aria-label={label}
              title={label}
              onClick={() => {
                if (trailing === 'interrupt') onInterrupt?.()
                else if (trailing === 'stop' && thread) thread.stop?.()
                else if (trailing === 'stop') store.stop(botId)
                else if (trailing === 'call') onCall?.()
                else submit()
              }}
            >
              {(['stop.fill', 'waveform', 'arrow.up'] as const).map((name) => (
                <span key={name} aria-hidden="true" className={`composer-symbol ${name === symbol ? 'active' : ''}`}>
                  <Icon name={name} size={name === 'stop.fill' ? 12 : name === 'waveform' ? 15 : 14} weight="bold" />
                </span>
              ))}
            </button>
            </div>
          </div>
        </div>
      </div>
      <Sheet open={voiceSettings} onClose={() => setVoiceSettings(false)}>
        <VoiceChatSettingsView />
      </Sheet>
      <Dialog open={planWhy !== null} title={tr('Plan')} message={planWhy} actions={[]} cancel="OK" onClose={() => {
        setPlanWhy(null)
        field.current?.focus()
      }} />
    </VStack>
  )
}

/** Explicit `@Bot` recipient chips shown above the group composer field to prevent accidental room-wide sends. */
function ComposerGroupMentions({ chips, onRemove }: { chips: readonly GroupMentionChip[]; onRemove: (member: Bot) => void }) {
  const tr = useTr()
  return (
    <ComposerReveal open={chips.length > 0}>
      <div className="mention-chips-bar" aria-label={tr('Selected bots')}>
        <div className="mention-chips">
          {chips.map((chip) => {
            const label = `@${chip.handle}`
            const removeLabel = fill(tr('Remove {name}'), { name: label })
            return (
              <span key={chip.member.id} className="mention-chip" title={chip.member.name}>
                <span className="mention-chip-dot" style={{ background: avatarColor(chip.member.avatarColor) }} aria-hidden />
                <span className="mention-chip-label">{label}</span>
                <button
                  type="button"
                  className="mention-chip-remove"
                  aria-label={removeLabel}
                  title={removeLabel}
                  onClick={() => onRemove(chip.member)}
                >
                  <Icon name="xmark" size={10} weight="medium" color="currentColor" />
                </button>
              </span>
            )
          })}
        </div>
        <span className="mention-chips-hint">{tr('Only sent to selected bots')}</span>
      </div>
    </ComposerReveal>
  )
}

/** Review notes waiting above the field as small removable chips, never as raw preview URLs in the draft. */
function ComposerReviewNotes({ botId, notes }: { botId: string; notes: readonly PendingReviewNote[] }) {
  const tr = useTr()
  const language = useAppLanguage()
  return (
    <ComposerReveal open={notes.length > 0}>
      <div className="review-note-chips" aria-label={tr('Annotation')}>
        {notes.map((pending) => (
          <span key={pending.id} className="review-note-chip" title={`${pending.note.fileName} · ${pending.note.body}`}>
            <Icon name="doc.text" size={12} color="var(--secondary)" />
            <span className="review-note-chip-label">{pending.note.fileName}</span>
            <span className="review-note-chip-location">{annotationLocation(pending.note, language)}</span>
            <IconButton title={tr('Clear')} icon="xmark" size={18} onClick={() => removePendingReviewNote(botId, pending.id)} />
          </span>
        ))}
      </div>
    </ComposerReveal>
  )
}

/** The files going with the next message, each with its remove button. */
export function ComposerFiles({ files, remove }: { files: OutgoingFile[]; remove: (id: string) => void }) {
  return (
    <ComposerReveal open={files.length > 0}>
      <div className="file-chips">
        {files.map((f) => <ComposerAttachment key={f.id} file={f} remove={() => remove(f.id)} />)}
      </div>
    </ComposerReveal>
  )
}

/** The box's + : pick files to send. */
export const AddFilesButton = forwardRef<HTMLButtonElement, { pick: () => void; menuOpen?: boolean; onToggleMenu?: () => void }>(function AddFilesButton({ pick, menuOpen = false, onToggleMenu }, ref) {
  const tr = useTr()
  return (
    <button
      ref={ref}
      className="press composer-add"
      aria-label={tr('Add files')}
      title={tr('Add files')}
      aria-expanded={menuOpen}
      onClick={onToggleMenu ?? pick}
      onAuxClick={(e) => { if (e.button === 2) onToggleMenu?.() }}
    >
      <Icon name="plus" size={13} weight="medium" color="var(--text)" />
    </button>
  )
})

/** Keep the outgoing row until its height/fade transition finishes. */
export function ComposerReveal({ open, children }: { open: boolean; children: ReactNode }) {
  const { mounted, shown } = usePresence(open)
  const last = useRef(children)
  if (open) last.current = children
  return <div className={`composer-reveal ${shown ? 'shown' : ''}`} inert={!open}>
    <div>{mounted ? (open ? children : last.current) : null}</div>
  </div>
}

/** The box's outline flashes once when a queued message just came back to it (`recallQueued`). */
function RecallFlash({ draftKey }: { draftKey: string }) {
  const store = useStore()
  const recall = store.lastRecall
  // Only a fresh one: a box that mounts later doesn't flash for an old recall.
  if (recall?.draftKey !== draftKey || Date.now() - recall.at > 1000) return null
  return <span key={recall.at} className="composer-recall-flash" aria-hidden />
}
