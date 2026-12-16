import { useCallback, useContext, useEffect, useRef, useState } from 'react'
import { fastModeRefusal, fastModeShown } from '@shared/fast-mode'
import { BOT_LEVELS } from '@shared/alerts'
import { restLine, restOf, threadsOptions, withBackend, withThreadBackend, withThreadSettings } from '@shared/fallbacks'
import { draftOf, type Bot, type BotDraft, type CompactionThreshold } from '@shared/models'
import { CharacterAvatar } from '../../components/Avatar'
import { Button, CardSection, ChoicePicker, DropdownMenu, IconButton, Pill, Spinner, Switch, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { AnchoredPanel } from '../../components/Menu'
import { ModalHeader, Sheet, SheetPage, useDismiss } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { controlReady, screenAvailable } from '../../lib/screen-state'
import { isRemoteHostOnline, type RemoteBotSummary } from '../../store/bot-store'
import { useStore } from '../../store/context'
import { BotNodeBadge, resolveBotSourceMeta } from '../BotRow'
import { useAgentModels } from './agent-models'
import { ModelPicker } from './ModelPicker'
import { useModeMenu } from './mode-menu'
import { loginSeats } from './seats'
import { AgentStepBanner, FallbacksRow } from './Fallbacks'
import { AgentStepRow } from './AgentStepRow'
import { BotRotationSection, useBotRotation } from './BotRotationSection'
import { errorText, isValid, lastPathComponent, normalized, useFollowSaved, usePlugins, type Plugins } from './drafts'
import { FormSheet } from '../marketplace/pieces'
import { SkillSheet, type SkillRef } from '../marketplace/SkillSheet'
import { OpenExtensions } from '../NavRail'
import {
  assignable,
  connectorSource,
  disablePluginAssignment,
  enablePluginAssignment,
  pluginAssignment,
  pluginSelection,
  pluginTally,
  skillGroups,
  type PluginAssignment,
  type PluginTally,
} from './bot-plugin-assignment'
import { AutoTextArea, AvatarPicker, Field, SwitchRow } from './parts'
import { FolderPicker } from './FolderPicker'
import { GitStateLine } from './GitStateLine'
import { LimitsSection } from './Limits'
import { HomeFolderRow, ProjectsRow, WorktreeModeRow } from './ProjectsRows'
import { ProjectSettingsRows } from './ProjectSettingsRows'
import { withProject } from './projects'
import './bots.css'
import { useTr } from '../../lib/use-language'
import { CustomIconEditor } from './CustomIconEditor'


/** Edit a bot in a modal: the settings form plus Close / Save. New bots start in `NewBotView`. */
/** Target metadata for editing an existing bot on a paired Codync Network node. */
export interface RemoteBotEditTarget {
  targetHost: string
  botId: string
  handle?: string | null
  network?: string | null
  avatarColor?: string
  avatarShape?: string
}

/** Merges hydrated remote setup fields from `listRemoteBots` into an open remote edit draft. */
export function applyRemoteSummaryToDraft(draft: BotDraft, summary: RemoteBotSummary): BotDraft {
  return {
    ...draft,
    id: summary.id || draft.id,
    name: summary.name || draft.name,
    description: summary.description,
    backend: summary.backend || draft.backend,
    model: summary.model,
    modelOptions: summary.modelOptions,
    fallbacks: summary.fallbacks,
    avatarColor: summary.avatarColor || draft.avatarColor,
    avatarShape: summary.avatarShape || draft.avatarShape,
  }
}

export function BotEditorView({ draft: initial, remote = null }: { draft: BotDraft; remote?: RemoteBotEditTarget | null }) {
  const tr = useTr()
  const store = useStore()
  const dismiss = useDismiss()
  const plugins = usePlugins(store)
  const [draft, setDraft] = useState(initial)
  const [resolvedRemoteId, setResolvedRemoteId] = useState(remote?.botId ?? '')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const online = store.connection.kind === 'online'
  const remoteOnline = remote ? online && isRemoteHostOnline(store.network, remote.targetHost) : online

  useFollowSaved(!remote && initial.id ? store.bots.get(initial.id) : undefined, setDraft)

  useEffect(() => {
    if (!remote) return
    setResolvedRemoteId(remote.botId)
    const cached = store.getRemoteBot(remote.targetHost, remote.botId) ?? (remote.handle ? store.getRemoteBot(remote.targetHost, remote.handle) : null)
    if (cached) {
      setResolvedRemoteId(cached.id || remote.botId)
      setDraft((prev) => applyRemoteSummaryToDraft(prev, cached))
    }
    if (!online || !isRemoteHostOnline(store.network, remote.targetHost)) return
    let live = true
    void store
      .listRemoteBots(remote.targetHost)
      .then((list) => {
        if (!live) return
        const found = list.find(
          (item) =>
            item.id === remote.botId ||
            item.handle === remote.botId ||
            (remote.handle ? item.handle === remote.handle || item.id === remote.handle : false),
        )
        if (found) {
          setResolvedRemoteId(found.id || remote.botId)
          setDraft((prev) => applyRemoteSummaryToDraft(prev, found))
        }
      })
      .catch((e: unknown) => {
        if (live) setError(errorText(e))
      })
    return () => {
      live = false
    }
  }, [remote?.targetHost, remote?.botId, remote?.handle, online])

  const save = () => {
    if (!isValid(draft) || saving || !remoteOnline) return
    setSaving(true)
    setError(null)
    if (remote) {
      store
        .updateRemoteBot(remote.targetHost, resolvedRemoteId || remote.botId, normalized(draft, undefined))
        .then(() => dismiss())
        .catch((e: unknown) => setError(`${tr("Couldn't save bot")}: ${errorText(e)}`))
        .finally(() => setSaving(false))
      return
    }
    store
      .save(normalized(draft, initial.id ? store.bots.get(initial.id) : undefined))
      .then(dismiss)
      .catch((e: unknown) => setError(errorText(e)))
      .finally(() => setSaving(false))
  }

  return (
    <SheetPage>
      <ModalHeader
        title={tr(`Settings`)}
        trailing={
          remote ? (
            <HStack align="center" gap={8}>
              {saving ? <Spinner /> : null}
              <Button kind="primary" disabled={!isValid(draft) || saving || !remoteOnline} onClick={save}>
                {saving ? tr('Saving…') : tr('Save')}
              </Button>
            </HStack>
          ) : saving ? (
            <Spinner />
          ) : (
            <IconButton title="Save" icon="checkmark" disabled={!isValid(draft) || saving || !online} onClick={save} />
          )
        }
      />
      <div className="bot-editor-body">
        <BotSettingsForm draft={draft} onChange={setDraft} error={error} plugins={plugins} remote={remote} remoteOnline={remoteOnline} />
      </div>
    </SheetPage>
  )
}

/** The Settings tab of the desktop inspector next to a conversation: the same form, saved as you edit. */
export function BotSettingsPanel({ botId }: { botId: string }) {
  const store = useStore()
  const plugins = usePlugins(store)
  const [draft, setDraft] = useState<BotDraft | null>(null)
  const [error, setError] = useState<string | null>(null)
  const change = useCallback((update: (d: BotDraft) => BotDraft) => setDraft((d) => (d ? update(d) : d)), [])

  useEffect(() => {
    const bot = store.bots.get(botId)
    setDraft(bot ? draftOf(bot) : null)
    // Only a different bot reloads the form; the host's echo of a save must not undo typing.
  }, [botId])
  useFollowSaved(store.bots.get(botId), change)

  // Autosave a moment after the last change.
  useEffect(() => {
    const bot = store.bots.get(botId)
    if (!draft || !bot || JSON.stringify(draft) === JSON.stringify(draftOf(bot)) || !isValid(draft)) return
    const timer = setTimeout(() => {
      store
        .save(normalized(draft, bot))
        .then(() => setError(null))
        .catch((e: unknown) => setError(errorText(e)))
    }, 600)
    return () => clearTimeout(timer)
  }, [draft])

  return draft ? <BotSettingsForm draft={draft} onChange={change} error={error} plugins={plugins} inspector /> : null
}

/** The bot that created this one with its team tools, and when. */
function CreatedBy({ bot, creator }: { bot: Bot; creator: string }) {
  const tr = useTr()
  const store = useStore()
  const date = new Date(bot.createdAt).toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' })
  return (
    <ValueRow label="Created by">
      <Text truncate>{`${store.bots.get(creator)?.name ?? tr(`A bot`)} · ${date}`}</Text>
    </ValueRow>
  )
}

/** Bot settings, in sections in the Settings style (`CardSection`): how the bot is set up, what it is told and what
 * runs it first. In the `inspector` the Computer tab holds the Use the computer switch. */
function BotSettingsForm({ draft, onChange, error, plugins, inspector = false, remote = null, remoteOnline = true }: {
  draft: BotDraft
  onChange: (update: (d: BotDraft) => BotDraft) => void
  error: string | null
  plugins: Plugins | null
  inspector?: boolean
  remote?: RemoteBotEditTarget | null
  remoteOnline?: boolean
}) {
  const tr = useTr()
  const store = useStore()
  const [pickingAvatar, setPickingAvatar] = useState(false)
  const [pickingFolder, setPickingFolder] = useState(false)
  const [viewingSkill, setViewingSkill] = useState<SkillRef | null>(null)
  const avatarRef = useRef<HTMLButtonElement>(null)
  const set = <K extends keyof BotDraft>(key: K, value: BotDraft[K]) => onChange((d) => ({ ...d, [key]: value }))
  const setModel = useCallback((model: string | null, modelOptions: Record<string, string>) => onChange((d) => ({ ...d, model, modelOptions })), [onChange])
  const models = useAgentModels(draft.backend, draft.loginProfile, draft.id ?? remote?.botId ?? null)
  const modes = useModeMenu(draft.mode ?? null, models, (mode) => set('mode', mode))
  const saved = !remote && draft.id ? (store.bots.get(draft.id) ?? null) : null
  const rotation = useBotRotation(!remote ? saved : null, draft.backend, draft.loginProfile ?? null)
  const remoteSourceMeta = remote ? resolveBotSourceMeta({ id: draft.id ?? remote.botId }, store, { computer: remote.targetHost, network: remote.network }) : null

  const backends = store.hello?.backends ?? []
  const backend = backends.find((b) => b.id === draft.backend)
  const connectors = plugins?.connectors ?? []
  const skills = plugins?.skills ?? []
  const installed = store.plugins ?? []
  const assignments = installed.map(pluginAssignment)
  const pluginAssignments = assignments.filter(assignable)
  const groups = skillGroups(skills, assignments)
  const standaloneSkills = groups.find((group) => group.id === '')?.skills ?? []
  const pluginGroups = groups.filter((group) => group.id !== '')
  const selected = [...(draft.skills ?? []), ...(draft.connectors ?? [])]
  const [expandedPlugins, setExpandedPlugins] = useState<ReadonlySet<string>>(() => new Set())
  const openExtensions = useContext(OpenExtensions)

  const setIds = (key: 'skills' | 'connectors', ids: string[]) => onChange((d) => ({ ...d, [key]: ids }))
  const skillRow = (id: string) => {
    const skill = skills.find((candidate) => candidate.id === id)
    if (!skill) return null
    return (
      <SkillToggle
        key={id}
        skill={skill}
        on={(draft.skills ?? []).includes(id)}
        onChange={(on) => setIds('skills', [...(draft.skills ?? []).filter((value) => value !== id), ...(on ? [id] : [])])}
        onInfo={() => setViewingSkill({ id: skill.id, name: skill.name, description: skill.description })}
      />
    )
  }
  const connectorDetail = (id: string, connector: (typeof connectors)[number]) => {
    const source = connectorSource(id, assignments)
    const notes = [
      source ? tr('From {name}').replaceAll('{name}', () => source) : null,
      connector.auth === 'signedOut' ? tr('Needs sign-in') : null,
    ].filter((note): note is string => note !== null)
    return notes.join(' · ') || connector.command || connector.url || ''
  }

  const instructions = (
    <Field label="Standing instructions" detail="Rules that always apply. Put task-specific requests in the chat instead.">
      <AutoTextArea className="field-box" value={draft.description} placeholder="e.g. Reviews PRs. Never pushes without asking." minRows={3} maxRows={8} onChange={(v) => set('description', v)} />
    </Field>
  )
  const ownRest = saved ? restOf(saved, draft, Date.now()) : null
  const fastShown = (draft.backend !== 'custom' && models.catalog?.fastMode) || draft.fastMode || (saved?.backend === draft.backend && fastModeShown(saved))
  const refusal = saved ? fastModeRefusal(saved) : null
  // Every agent's logins, then a custom command.
  const seats = [
    ...loginSeats({ backends, on: draft, tr, pick: (b, loginProfile) => onChange((d) => withBackend(d, { backend: b.id, loginProfile })) }),
    { key: 'custom', backend: 'custom', name: tr('Custom command'), on: draft.backend === 'custom', pick: () => onChange((d) => withBackend(d, { backend: 'custom' })) },
  ]
  // Only where Codync summarizes the chat (its bot says), in the panel's footer as in the chat's.
  const compaction = saved && saved.compaction !== null ? {
    selection: draft.compaction ?? saved.compaction, sizes: saved.compactionTokens, own: saved.agentCompactSize,
    pick: (threshold: CompactionThreshold) => set('compaction', threshold),
  } : null
  const agent = (
    <ModelPicker key="agent" trigger="row" backend={draft.backend} models={models} seats={seats}
      model={{ id: draft.model ?? null, options: draft.modelOptions ?? {} }} set={(m) => setModel(m.id, m.options)}
      fast={fastShown ? { on: draft.fastMode ?? false, set: (on) => set('fastMode', on) } : null} modes={modes}
      compaction={compaction}>
      {ownRest && <Text size="caption" tone="secondary">{tr(restLine(ownRest, Date.now()))}</Text>}
      {backend && !backend.available && <Text size="caption" tone="attention">{backend.installHint}</Text>}
      {draft.backend === 'custom' && <input className="field-box bot-command" value={draft.command ?? ''} placeholder={tr('ACP command, e.g. my-agent --acp')} spellCheck={false} onChange={(e) => set('command', e.target.value || null)} />}
      {fastShown && refusal ? <Text size="caption" tone="attention">{refusal}</Text> : null}
      <Text size="caption" tone="secondary">{tr('Changing the model starts a new agent session. Chat history is kept.')}</Text>
    </ModelPicker>
  )
  // While the bot runs on a fallback, the Agent card starts with it.
  const step = saved?.agentStep ? <AgentStepBanner key="step" bot={saved} /> : null
  // Only from a host that has them (its bots say).
  const fallbacks = saved && saved.selfFallbacks !== null ? [
    <FallbacksRow key="fallbacks" draft={draft} bot={saved} onChange={onChange} />,
    <SwitchRow
      key="self"
      title="Let the bot change its fallbacks"
      detail="It can set this list itself, for example when you ask it to."
      on={draft.selfFallbacks ?? true}
      onChange={(on) => set('selfFallbacks', on)}
    />,
  ] : null
  // The threads' footer, as the chat's card has it, from a host that has it: their own once changed, else the chat's.
  const threads = threadsOptions(draft)
  const threadsFooter = saved && store.changesThreadOptions ? {
    mode: threads.mode,
    setMode: (mode: string) => set('threadMode', mode),
    fastMode: threads.fastMode,
    setFast: (on: boolean) => set('threadFastMode', on),
    compaction: compaction && threads.compaction !== null ? { ...compaction, selection: threads.compaction, pick: (threshold: CompactionThreshold) => set('threadCompaction', threshold) } : null,
  } : undefined
  // Thread settings, from a host that has them: its threads' agent and fallbacks show once it's on, in its row (one
  // setting, no lines inside it).
  const threadSettings = saved && saved.threadFallbacks !== null ? (
    <VStack key="thread-settings" gap={16}>
      <SwitchRow
        title="Thread settings"
        detail="Threads run on an agent, model and fallbacks of their own, apart from the chat's."
        on={!!draft.threadAgent}
        onChange={(on) => onChange((d) => withThreadSettings(d, on, backends))}
      />
      {draft.threadAgent ? <>
        <AgentStepRow
          title="Threads' agent"
          agent={draft.threadAgent}
          bot={saved}
          set={(change) => onChange((d) => (d.threadAgent ? { ...d, threadAgent: { ...d.threadAgent, ...change } } : d))}
          pick={(backend, loginProfile) => onChange((d) => withThreadBackend(d, { backend, loginProfile }))}
          footer={threadsFooter}
        />
        <FallbacksRow threads draft={draft} bot={saved} onChange={onChange} />
      </> : null}
    </VStack>
  ) : null

  return (
    <div className="bot-form scroll-edges">
      <div className="bot-form-content">
        <CardSection title="Instructions" fold="bot.instructions">{instructions}</CardSection>
        <CardSection title="Agent" fold="bot.agent">
          {step}
          {agent}
          {fallbacks}
          {rotation.mode !== 'hidden' && rotation.status ? <BotRotationSection key="rotation" rotation={rotation} /> : null}
          {threadSettings}
        </CardSection>
        <CardSection title="Profile" fold="bot.profile">
          <ValueRow label="Avatar">
            <button ref={avatarRef} className="avatar-button small" title={tr('Edit Bot avatar')} aria-label={tr('Edit Bot avatar')} onClick={() => setPickingAvatar((p) => !p)}>
              <CharacterAvatar shape={draft.avatarShape} color={draft.avatarColor} size={24} customIcon={draft.id ? store.icons[`bot:${draft.id}`] : undefined} />
            </button>
            <AnchoredPanel open={pickingAvatar} onClose={() => setPickingAvatar(false)} anchor={avatarRef}>
              <div className="avatar-picker-panel">
                <AvatarPicker shape={draft.avatarShape} color={draft.avatarColor} onShape={(s) => set('avatarShape', s)} onColor={(c) => set('avatarColor', c)} />
                {draft.id && <CustomIconEditor target={`bot:${draft.id}`} />}
              </div>
            </AnchoredPanel>
          </ValueRow>
          <Field label="Name">
            <input className="field-box" value={draft.name} placeholder={tr('Name')} onChange={(e) => set('name', e.target.value)} />
          </Field>
          {/* Only a row when a bot made it: CardSection gives every child a row. */}
          {saved?.createdBy ? <CreatedBy bot={saved} creator={saved.createdBy} /> : null}
        </CardSection>

        <CardSection title="Workspace" fold="bot.workspace">
          {remote && remoteSourceMeta ? (
            <ValueRow label="Source computer">
              <HStack align="center" gap={8}>
                <BotNodeBadge source={remoteSourceMeta} />
                {!remoteOnline ? <Text size="caption" tone="secondary">{tr('Offline')}</Text> : null}
              </HStack>
            </ValueRow>
          ) : (
            <ValueRow label="Computer">
              <Text truncate>{store.hostName}</Text>
            </ValueRow>
          )}
          {!remote && store.hasProjects ? [
            saved ? <HomeFolderRow key="home" bot={saved} /> : null,
            <ProjectsRow key="projects" draft={draft} bot={saved} sharesFolders={store.fillsWorktrees} onChange={onChange} onAdd={() => setPickingFolder(true)} />,
            // The saved default project's agent settings, from a host that has them.
            saved?.projectSettings ? <ProjectSettingsRows key="project-settings" bot={saved} settings={saved.projectSettings} /> : null,
            // Under the list, only where it matters: a project in a git repository.
            saved?.projectGitRepos.some(Boolean) ? <WorktreeModeRow key="worktrees" draft={draft} bot={saved} onChange={onChange} /> : null,
          ] : null}
          {!remote && !store.hasProjects ? (
            <VStack gap={8}>
              <ValueRow
                label="Workspace"
                detail={
                  draft.cwd
                    ? 'This project is the default starting folder. The bot can work elsewhere when you ask.'
                    : 'This bot has its own space for files. It can work in other folders when you ask.'
                }
              >
                <DropdownMenu
                  title={draft.cwd || tr('A persistent workspace allocated for this bot')}
                  items={() => [
                    { title: 'Own folder', selected: !draft.cwd, action: () => set('cwd', '') },
                    { title: 'Choose project folder…', selected: !!draft.cwd, action: () => setPickingFolder(true) },
                  ]}
                >
                  <Pill outlined className="workspace-pill">
                    <Text truncate className="workspace-pill-label">{draft.cwd ? lastPathComponent(draft.cwd) : tr('Own folder')}</Text>
                    <Icon name="chevron.down" size={10} weight="semibold" color="var(--secondary)" />
                  </Pill>
                </DropdownMenu>
              </ValueRow>
              {/* Of the saved folder, from a host that says (one with worktrees). */}
              {saved && saved.threadWorktrees !== null ? <GitStateLine bot={saved} /> : null}
            </VStack>
          ) : null}
          {/* Only where it matters (a project folder in a git repository: a bot's own folder keeps all its work in
              one place), from a host that has it and no projects. */}
          {!remote && !store.hasProjects && saved?.gitRepo && !saved.managedWorkspace && saved.threadWorktrees !== null ? (
            <SwitchRow
              title="Worktree per thread"
              detail="Threads that work at once in this repository each get their own branch."
              on={draft.threadWorktrees ?? saved.threadWorktrees}
              onChange={(on) => set('threadWorktrees', on)}
            />
          ) : null}
        </CardSection>

        {saved ? <LimitsSection draft={draft} saved={saved} set={set} /> : null}

        {!remote ? <>
        <CardSection title="Activity" fold="bot.activity">
          <SwitchRow title="Notifications" detail="Get notified when this bot finishes or needs you" on={draft.notify ?? true} onChange={(on) => set('notify', on)} />
          {(draft.notify ?? true) && store.notificationLevels ? (
            <ValueRow label="Notification level">
              <ChoicePicker
                selection={draft.notificationLevel ?? 'follow'}
                options={BOT_LEVELS}
                onChange={(level) => set('notificationLevel', level === 'follow' ? null : level)}
              />
            </ValueRow>
          ) : null}
          {store.screen && !inspector ? (
            <SwitchRow
              title="Use the computer"
              detail={
                !controlReady(store.screen)
                  ? 'Let this bot use apps. On that computer, open Codync → Settings → Computer access to set up permissions first.'
                  : screenAvailable(store.screen)
                  ? 'Let this bot see the screen and use the mouse and keyboard. You can watch and take over from your phone.'
                  : 'Let this bot see the screen and use the mouse and keyboard.'
              }
              on={draft.computer ?? false}
              onChange={(on) => set('computer', on)}
            />
          ) : null}
          {/* Only from a host that has it (its bots say). */}
          {[...store.bots.values()].some((b) => b.manageTeam !== null) ? (
            <SwitchRow
              title="Manage the team"
              detail="Let this bot create bots and change any bot's setup, its own included. The bots it creates can too."
              on={draft.manageTeam ?? false}
              onChange={(on) => set('manageTeam', on)}
            />
          ) : null}
          {/* Each only where it applies: the computer is in a network, cloud assistants are on. */}
          {draft.offeredToNetwork !== undefined && store.network?.joined ? (
            <SwitchRow
              title="Offered to the network"
              detail="Bots on your other computers can see and message this bot."
              on={draft.offeredToNetwork}
              onChange={(on) => set('offeredToNetwork', on)}
            />
          ) : null}
          {draft.reachableByAssistants !== undefined && store.network?.assistants ? (
            <SwitchRow
              title="Reachable by cloud assistants"
              detail="ChatGPT or Claude in your Codync account can see and message this bot."
              on={draft.reachableByAssistants}
              onChange={(on) => set('reachableByAssistants', on)}
            />
          ) : null}
        </CardSection>

        <CardSection title="Plugins" fold="bot.plugins">
          {installed.length === 0 ? (
            <Text tone="secondary">{tr('No plugins on this computer yet. Install from Extensions.')}</Text>
          ) : pluginAssignments.length === 0 ? (
            <Text tone="secondary">{tr('No plugin adds skills or connectors yet.')}</Text>
          ) : pluginAssignments.map((assignment) => {
            const state = pluginSelection(assignment, selected)
            const others = pluginAssignments.filter((other) => other.id !== assignment.id && pluginSelection(other, selected) !== 'off')
            const needsSignIn = assignment.connectors.some((id) => connectors.find((connector) => connector.id === id)?.auth === 'signedOut')
            return (
              <PluginToggle
                key={assignment.id}
                assignment={assignment}
                state={state}
                tally={pluginTally(assignment, selected)}
                needsSignIn={needsSignIn}
                onToggle={(on) => onChange((d) => ({
                  ...d,
                  skills: on ? enablePluginAssignment(d.skills ?? [], assignment.skills) : disablePluginAssignment(d.skills ?? [], assignment.skills, others.flatMap((other) => other.skills)),
                  connectors: on ? enablePluginAssignment(d.connectors ?? [], assignment.connectors) : disablePluginAssignment(d.connectors ?? [], assignment.connectors, others.flatMap((other) => other.connectors)),
                }))}
              />
            )
          })}
        </CardSection>
        <CardSection title="Connectors" fold="bot.connectors">
          {connectors.length === 0 ? (
            <Text tone="secondary">{tr('No connectors yet. Add GitHub, Linear, Notion and more from Extensions.')}</Text>
          ) : connectors.map((connector) => (
            <HStack gap={4} align="center" className="bot-connector-row" key={connector.id}>
              <div className="plugin-toggle">
                <SwitchRow
                  title={connector.name}
                  detail={connectorDetail(connector.id, connector)}
                  on={(draft.connectors ?? []).includes(connector.id)}
                  onChange={(on) => setIds('connectors', [...(draft.connectors ?? []).filter((value) => value !== connector.id), ...(on ? [connector.id] : [])])}
                />
              </div>
              {connector.auth === 'signedOut' && openExtensions ? (
                <Button kind="secondary" onClick={() => openExtensions(store.computer.id, { section: 'connectors' })}>{tr('Sign in')}</Button>
              ) : null}
            </HStack>
          ))}
        </CardSection>
        <CardSection title="Skills" fold="bot.skills">
          {skills.length === 0 ? (
            <Text tone="secondary">{tr('No skills yet. Get some from Extensions, or write your own.')}</Text>
          ) : [
            ...standaloneSkills.map(skillRow),
            ...pluginGroups.map((group) => (
              <div className="bot-skill-group" key={group.id}>
                <button
                  type="button"
                  className={`bot-skill-fold${expandedPlugins.has(group.id) ? ' open' : ''}`}
                  aria-expanded={expandedPlugins.has(group.id)}
                  onClick={() => setExpandedPlugins((current) => {
                    const next = new Set(current)
                    if (next.has(group.id)) next.delete(group.id)
                    else next.add(group.id)
                    return next
                  })}
                >
                  <Icon name="chevron.right" size={9} weight="semibold" color="var(--tertiary)" />
                  <Text truncate>{group.label}</Text>
                  <Text size="caption" tone="tertiary">{`${group.skills.filter((id) => (draft.skills ?? []).includes(id)).length}/${group.skills.length}`}</Text>
                </button>
                {expandedPlugins.has(group.id) ? group.skills.map(skillRow) : null}
              </div>
            )),
          ]}
        </CardSection>
        </> : null}
        {error ? <Text size="footnote" tone="danger" className="fade-in">{error}</Text> : null}
      </div>
      <FormSheet open={viewingSkill !== null} onClose={() => setViewingSkill(null)}>
        {viewingSkill ? <SkillSheet key={viewingSkill.name} skill={viewingSkill} /> : null}
      </FormSheet>
      <Sheet open={pickingFolder} onClose={() => setPickingFolder(false)} width={460} height={520}>
        <FolderPicker
          start={(store.hasProjects ? draft.projects?.at(-1) : draft.cwd) || store.hello?.home || null}
          onPick={(path) => {
            if (store.hasProjects) onChange((d) => withProject(d, path))
            else set('cwd', path)
            setPickingFolder(false)
          }}
        />
      </Sheet>
    </div>
  )
}

/** A plugin's three-state switch. Partial opens the group; the menu turns every owned item on or off. */
function PluginToggle({ assignment, state, tally, needsSignIn, onToggle }: {
  assignment: PluginAssignment
  state: 'on' | 'partial' | 'off'
  tally: PluginTally
  needsSignIn: boolean
  onToggle: (on: boolean) => void
}) {
  const tr = useTr()
  const label = state === 'on' ? tr('All on') : state === 'partial' ? tr('Some on') : tr('Off')
  const parts = [
    tally.skills > 0 ? tr('{count} skills').replaceAll('{count}', `${tally.skillsOn}/${tally.skills}`) : null,
    tally.connectors > 0 ? tr('{count} connectors').replaceAll('{count}', `${tally.connectorsOn}/${tally.connectors}`) : null,
  ].filter((part): part is string => part !== null)
  return (
    <HStack gap={8} align="center" className="bot-plugin-toggle">
      <VStack gap={4} shrink>
        <HStack gap={8} align="center">
          <Text weight="medium" tone="text" truncate>{assignment.name}</Text>
          {needsSignIn ? <Text size="caption" tone="secondary">{tr('Needs sign-in')}</Text> : null}
        </HStack>
        <Text size="caption" tone="secondary">{parts.join(' · ')}</Text>
      </VStack>
      <DropdownMenu
        className="bot-plugin-state"
        title={state === 'on' ? tr('All skills and connectors on') : state === 'partial' ? tr('Some skills and connectors on') : tr('Off for this bot')}
        items={() => [
          { title: 'Enable all', action: () => onToggle(true) },
          { title: 'Disable all', action: () => onToggle(false) },
        ]}
      >
        <Text size="caption" tone="secondary">{label}</Text>
      </DropdownMenu>
      <Switch on={state !== 'off'} label={assignment.name} onChange={onToggle} />
    </HStack>
  )
}

/** One skill's switch with the info button that opens its sheet. */
function SkillToggle({ skill, on, onChange, onInfo }: {
  skill: { id: string; name: string; description: string }
  on: boolean
  onChange: (on: boolean) => void
  onInfo: () => void
}) {
  const tr = useTr()
  return (
    <HStack gap={4}>
      <div className="plugin-toggle">
        <SwitchRow title={skill.name} detail={skill.description || null} on={on} onChange={onChange} />
      </div>
      <IconButton title={tr('About {name}').replaceAll('{name}', () => skill.name)} icon="info.circle" onClick={onInfo} />
    </HStack>
  )
}
