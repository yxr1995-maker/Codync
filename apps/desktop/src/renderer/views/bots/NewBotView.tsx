import { useState, type ReactNode } from 'react'
import { isGroup, type Bot } from '@shared/models'
import { BotAvatar, CharacterAvatar, GroupAvatar } from '../../components/Avatar'
import { Button, ChoicePicker, IconButton, SegmentedChoice, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { ModalHeader, Sheet, useDismiss } from '../../components/Overlay'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { remoteDirectory, resolveRemoteMember } from '../../lib/remote-members'
import { useTr } from '../../lib/use-language'
import type { ComputerChoice, DeploymentChoice } from '../computer-choice'
import { errorText, fillDefaults, lastPathComponent, newDraft } from './drafts'
import { FolderPicker } from './FolderPicker'
import {
  REMOTE_WORKSPACE_ACCESS_OPTIONS,
  REMOTE_WORKSPACE_WRITE_WARNING,
  buildGroupWorkspaceDraftFields,
  nextAccessForPickedWorkspace,
} from './group-workspace'
import type { RemoteWorkspaceAccess } from '@shared/models'
import { AvatarPicker } from './parts'
import './bots.css'

/**
 * A new bot from its looks and an optional name (Grok Bot's "Create New Bot"); the rest starts on
 * the defaults and changes in its Settings. Unnamed, the host names it after its first conversations.
 */
export function NewBotView({ computer, deployment }: { computer: ComputerChoice | null; deployment?: DeploymentChoice | null }) {
  const store = useStore()
  const tr = useTr()
  const [draft, setDraft] = useState(newDraft)

  const create = async () => {
    if (deployment?.selectedTarget.kind === 'network') {
      await store.createRemoteBot(deployment.selectedTarget.targetHost, {
        ...draft,
        name: draft.name.trim(),
        backend: '',
        cwd: '',
      })
      return
    }
    const bot = await store.save(fillDefaults(store, { ...draft, name: draft.name.trim() }))
    store.setSelection(bot.id)
  }

  return (
    <CreateLayout
      title="New bot"
      preview={<CharacterAvatar shape={draft.avatarShape} color={draft.avatarColor} size={96} />}
      name={draft.name}
      placeholder="Name your bot"
      onName={(name) => setDraft((d) => ({ ...d, name }))}
      canCreate
      computer={deployment ? null : computer}
      create={create}
    >
      <AvatarPicker
        shape={draft.avatarShape}
        color={draft.avatarColor}
        onShape={(avatarShape) => setDraft((d) => ({ ...d, avatarShape }))}
        onColor={(avatarColor) => setDraft((d) => ({ ...d, avatarColor }))}
      />
      {deployment ? (
        <HStack gap={8} justify="center" align="center" className="create-node-row">
          <Text size="footnote" tone="secondary">{tr('Deployment Node')}</Text>
          <ChoicePicker selection={deployment.selection} options={deployment.options} onChange={deployment.onChange} />
        </HStack>
      ) : null}
    </CreateLayout>
  )
}

/** A new group chat, laid out like a new bot: its face, an optional name, then local and cross-machine bots to put in it. */
export function NewGroupView({ computer }: { computer: ComputerChoice | null }) {
  const tr = useTr()
  const store = useStore()
  const [name, setName] = useState('')
  const [members, setMembers] = useState<string[]>([])
  const [workspace, setWorkspace] = useState<string | null>(null)
  const [remoteWorkspaceAccess, setRemoteWorkspaceAccess] = useState<RemoteWorkspaceAccess>('off')
  const [pickingFolder, setPickingFolder] = useState(false)
  const bots = store.roster.filter((b) => !isGroup(b))
  const remoteBots = remoteDirectory(store.network)
  const picked = members
    .map((id) => store.bots.get(id) ?? resolveRemoteMember(id, store.network)?.bot)
    .filter((b): b is Bot => !!b)
  // "Alice, Bob" when no name is typed.
  const defaultName = picked.map((b) => b.name).join(', ')

  const toggle = (id: string) => setMembers((list) => (list.includes(id) ? list.filter((m) => m !== id) : [...list, id]))
  const create = async () => {
    const wsFields = buildGroupWorkspaceDraftFields(workspace, remoteWorkspaceAccess)
    await store.createGroup(name.trim() || defaultName, '', members, wsFields.projects, wsFields.remoteWorkspaceAccess)
  }

  return (
    <>
      <CreateLayout
        title="New group chat"
        preview={<GroupAvatar members={picked} size={96} />}
        name={name}
        placeholder={defaultName || 'Name your group'}
        onName={setName}
        canCreate={members.length > 0}
        computer={computer}
        create={create}
      >
        {bots.length || remoteBots.length ? (
          <VStack align="center" gap={12} className="create-members">
            {bots.length ? (
              <HStack wrap justify="center" align="flex-start" gap={4} className="create-members">
                {bots.map((bot) => {
                  const on = members.includes(bot.id)
                  return (
                    <button key={bot.id} className="press create-member" aria-pressed={on} onClick={() => toggle(bot.id)}>
                      <span className={`swatch ${on ? 'on' : ''}`}>
                        <BotAvatar bot={bot} size={44} animated={false} />
                      </span>
                      <Text size="caption" tone={on ? 'text' : 'secondary'} truncate className="create-member-name">{bot.name}</Text>
                    </button>
                  )
                })}
              </HStack>
            ) : null}
            {remoteBots.length ? (
              <VStack align="center" gap={6} className="create-members">
                <Text size="caption" weight="semibold" tone="tertiary">{tr('Network')}</Text>
                <HStack wrap justify="center" align="flex-start" gap={4} className="create-members">
                  {remoteBots.map((remote) => {
                    const on = members.includes(remote.id)
                    return (
                      <button key={remote.id} className="press create-member" aria-pressed={on} title={`${remote.name} @ ${remote.computer}`} onClick={() => toggle(remote.id)}>
                        <span className={`swatch ${on ? 'on' : ''}`}>
                          <BotAvatar bot={remote.bot} size={44} animated={false} />
                        </span>
                        <Text size="caption" tone={on ? 'text' : 'secondary'} truncate className="create-member-name">{remote.name}</Text>
                        <Text size="caption2" tone="tertiary" truncate className="create-member-name">{remote.computer}</Text>
                      </button>
                    )
                  })}
                </HStack>
              </VStack>
            ) : null}
          </VStack>
        ) : (
          <Text tone="secondary">{tr(`No bots yet. Create a bot first.`)}</Text>
        )}
        <div className="group-workspace-card">
          <HStack gap={8} align="center">
            <Icon name="folder" size={14} color="var(--secondary)" />
            {workspace ? (
              <VStack gap={2} grow shrink>
                <Text size="callout" weight="medium" truncate>{lastPathComponent(workspace)}</Text>
                <Text size="caption" tone="secondary" truncate title={workspace}>{workspace}</Text>
              </VStack>
            ) : (
              <Text size="callout" tone="secondary" grow>{tr('Workspace folder (optional)')}</Text>
            )}
            <Button kind="secondary" onClick={() => setPickingFolder(true)}>
              {tr(workspace ? 'Change' : 'Choose folder')}
            </Button>
            {workspace ? (
              <IconButton
                title={tr('Clear workspace')}
                icon="xmark"
                onClick={() => {
                  setWorkspace(null)
                  setRemoteWorkspaceAccess('off')
                }}
              />
            ) : null}
          </HStack>
          {workspace ? (
            <VStack gap={6} className="group-workspace-access">
              <Text size="caption" tone="secondary">{tr('Remote workspace access')}</Text>
              <SegmentedChoice
                selection={remoteWorkspaceAccess}
                options={REMOTE_WORKSPACE_ACCESS_OPTIONS.map((o) => ({ id: o.id, label: o.label }))}
                onChange={setRemoteWorkspaceAccess}
              />
              {remoteWorkspaceAccess === 'readWrite' ? (
                <Text size="caption" tone="attention" className="group-workspace-warning">
                  {tr(REMOTE_WORKSPACE_WRITE_WARNING)}
                </Text>
              ) : null}
            </VStack>
          ) : null}
        </div>
        <Text as="div" size="caption" tone="tertiary">{tr(`Everyone answers in turn unless you @mention someone.`)}</Text>
      </CreateLayout>
      <Sheet open={pickingFolder} onClose={() => setPickingFolder(false)} width={460} height={520}>
        <FolderPicker
          start={workspace ?? store.hello?.home ?? null}
          onPick={(path) => {
            setWorkspace(path)
            setRemoteWorkspaceAccess(nextAccessForPickedWorkspace)
            setPickingFolder(false)
          }}
        />
      </Sheet>
    </>
  )
}

/** The create sheet both share: the face, a centered name field, the choices, then Cancel / Create. */
function CreateLayout({ title, preview, name, placeholder, onName, canCreate, computer, create, children }: {
  title: string
  preview: ReactNode
  name: string
  placeholder: string
  onName: (name: string) => void
  canCreate: boolean
  computer: ComputerChoice | null
  create: () => Promise<void>
  children: ReactNode
}) {
  const store = useStore()
  const tr = useTr()
  const dismiss = useDismiss()
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const ready = canCreate && !saving && store.connection.kind === 'online'

  const submit = () => {
    if (!ready) return
    setSaving(true)
    setError(null)
    create()
      .then(dismiss)
      .catch((e: unknown) => setError(errorText(e)))
      .finally(() => setSaving(false))
  }

  return (
    <VStack className="create-sheet">
      <ModalHeader title={tr(title)} />
      <VStack align="center" gap={20} className="create-body scroll-edges">
        {preview}
        <input
          className="field-box create-name"
          autoFocus
          value={name}
          placeholder={tr(placeholder)}
          aria-label={tr('Name')}
          onChange={(e) => onName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing && e.keyCode !== 229) submit()
          }}
        />
        {children}
        {error ? <Text size="footnote" tone="danger" className="fade-in">{error}</Text> : null}
      </VStack>
      <HStack gap={8} className="create-footer">
        {computer ? (
          <HStack gap={8} shrink>
            <Text tone="secondary">{tr(`On`)}</Text>
            <ChoicePicker selection={computer.selection} options={computer.options} onChange={computer.onChange} />
          </HStack>
        ) : null}
        <Spacer />
        <Button kind="secondary" onClick={dismiss}>Cancel</Button>
        <Button onClick={submit} disabled={!ready}>{saving ? <Spinner color="currentColor" /> : 'Create'}</Button>
      </HStack>
    </VStack>
  )
}
