import { useState, type ReactNode } from 'react'
import { isGroup, type Bot } from '@shared/models'
import { BotAvatar, CharacterAvatar, GroupAvatar } from '../../components/Avatar'
import { Button, ChoicePicker, IconButton, Spinner } from '../../components/Controls'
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
    await store.createGroup(name.trim() || defaultName, '', members, workspace ? [workspace] : [])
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
        <div className="create-workspace">
          {workspace ? (
            <HStack gap={8} align="center" className="create-workspace-row">
              <button type="button" className="member-open press" title={workspace} onClick={() => setPickingFolder(true)}>
                <Icon name="folder" size={15} color="var(--secondary)" />
                <VStack gap={1} align="flex-start" grow shrink>
                  <Text size="callout" truncate>{lastPathComponent(workspace)}</Text>
                  <Text size="caption" tone="secondary" truncate title={workspace}>{workspace}</Text>
                </VStack>
              </button>
              <IconButton title="Remove" icon="xmark" size={24} onClick={() => setWorkspace(null)} />
            </HStack>
          ) : (
            <button type="button" className="press create-workspace-pick" onClick={() => setPickingFolder(true)}>
              <Icon name="folder" size={14} color="var(--secondary)" />
              <Text size="callout" tone="secondary" truncate>{tr('Choose workspace')}</Text>
              <Text size="caption" tone="tertiary">{tr('Optional')}</Text>
            </button>
          )}
        </div>
        <Text as="div" size="caption" tone="tertiary">{tr(`Everyone answers in turn unless you @mention someone.`)}</Text>
      </CreateLayout>
      <Sheet open={pickingFolder} onClose={() => setPickingFolder(false)} width={460} height={520}>
        <FolderPicker
          start={workspace ?? store.hello?.home ?? null}
          onPick={(path) => {
            setWorkspace(path)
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
      <VStack align="center" gap={20} className="create-body">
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
        <Button onClick={submit} disabled={!ready}>{saving ? <Spinner /> : 'Create'}</Button>
      </HStack>
    </VStack>
  )
}
