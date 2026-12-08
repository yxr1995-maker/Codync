import { useState } from 'react'
import type { Limit } from '@shared/limits'
import { isGroup, type Bot, type RemoteWorkspaceAccess } from '@shared/models'
import { BotAvatar, BotOrGroupAvatar } from '../../components/Avatar'
import { Button, IconButton, SegmentedChoice, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Dialog, ModalHeader, Sheet, SheetPage, useDismiss } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useStore } from '../../store/context'
import { errorText, lastPathComponent } from './drafts'
import { FolderPicker } from './FolderPicker'
import { GroupLimitsSection } from './Limits'
import {
  REMOTE_WORKSPACE_ACCESS_OPTIONS,
  REMOTE_WORKSPACE_WRITE_WARNING,
  buildGroupWorkspaceDraftFields,
  initialGroupWorkspace,
  nextAccessForPickedWorkspace,
} from './group-workspace'
import { AutoTextArea } from './parts'
import { CustomIconEditor } from './CustomIconEditor'
import './bots.css'
import { remoteDirectory, resolveRemoteMember } from '../../lib/remote-members'
import { useTr } from '../../lib/use-language'
import { fill } from '@shared/fill'


/**
 * Change a group chat's name, what it's for, its shared workspace and who's in it. Local and cross-machine bots are added from a
 * search of the ones not in it yet. New groups start in `NewGroupView`.
 */
export function GroupEditorView({ group }: { group: Bot }) {
  const tr = useTr()
  const store = useStore()
  const dismiss = useDismiss()
  const initialWs = initialGroupWorkspace(group)
  const [name, setName] = useState(group.name)
  const [about, setAbout] = useState(group.description)
  const [members, setMembers] = useState<string[]>(group.members)
  const [workspace, setWorkspace] = useState<string | null>(initialWs.workspace)
  const [remoteWorkspaceAccess, setRemoteWorkspaceAccess] = useState<RemoteWorkspaceAccess>(initialWs.access)
  const [pickingFolder, setPickingFolder] = useState(false)
  const [query, setQuery] = useState('')
  const [adding, setAdding] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [confirmDelete, setConfirmDelete] = useState<Bot | null>(null)
  // Only the limits changed here: the host keeps the others as they are.
  const [limits, setLimits] = useState<Record<string, Limit> | undefined>(undefined)

  const pickedRows = members
    .map((id) => {
      const local = store.bots.get(id)
      if (local) return { id, bot: local, computer: null as string | null, online: true }
      const remote = resolveRemoteMember(id, store.network)
      return remote ? { id, bot: remote.bot, computer: remote.computer, online: remote.online } : null
    })
    .filter((row): row is NonNullable<typeof row> => row !== null)
  const picked = pickedRows.map((r) => r.bot)
  const hasMember = (id: string) => members.some((m) => m.toLowerCase() === id.toLowerCase())
  // Local and cross-machine bots that can still join, filtered by name, computer, or address.
  const q = query.trim().toLowerCase()
  const allCandidates = [
    ...store.roster
      .filter((b) => !isGroup(b))
      .map((bot) => ({ id: bot.id, bot, computer: null as string | null, online: true })),
    ...remoteDirectory(store.network).map((r) => ({ id: r.id, bot: r.bot, computer: r.computer as string | null, online: r.online })),
  ]
  const candidates = allCandidates.filter(
    (c) =>
      !hasMember(c.id)
      && (!q || c.bot.name.toLowerCase().includes(q) || c.id.toLowerCase().includes(q) || (c.computer?.toLowerCase().includes(q) ?? false)),
  )
  const canSave = members.length > 0 && !saving
  // "Alice, Bob" when no name is typed.
  const defaultName = picked.length ? picked.map((b) => b.name).join(', ') : 'Name'
  const current = store.bots.get(group.id)
  const shownGroup = current ?? group
  const selectedAccessOption = REMOTE_WORKSPACE_ACCESS_OPTIONS.find((o) => o.id === remoteWorkspaceAccess)

  const toggle = (id: string) => {
    setMembers((list) =>
      list.some((m) => m.toLowerCase() === id.toLowerCase())
        ? list.filter((m) => m.toLowerCase() !== id.toLowerCase())
        : [...list, id],
    )
    setQuery('')
  }

  const save = () => {
    setSaving(true)
    setError(null)
    store
      .updateGroup({
        id: group.id,
        kind: 'group',
        name: name.trim() || defaultName,
        description: about.trim(),
        members,
        pinned: current?.pinned,
        limits,
        ...buildGroupWorkspaceDraftFields(workspace, remoteWorkspaceAccess),
      })
      .then(dismiss)
      .catch((e: unknown) => setError(errorText(e)))
      .finally(() => setSaving(false))
  }

  return (
    <SheetPage>
      <ModalHeader icon="person.2" title={tr(`Group chat`)} trailing={saving ? <Spinner /> : <IconButton title="Save" icon="checkmark" disabled={!canSave} onClick={save} />} />
      <div className="group-scroll scroll-edges">
        <div className="group-form">
          <div className="group-identity">
            <BotOrGroupAvatar bot={shownGroup} members={picked} size={84} />
            {store.hello?.icons ? <CustomIconEditor target={`bot:${group.id}`} /> : null}
            <input className="group-name" value={name} placeholder={defaultName} aria-label={tr('Name')} onChange={(e) => setName(e.target.value)} />
            <AutoTextArea className="group-about" value={about} placeholder="What this group works on" minRows={1} maxRows={4} onChange={setAbout} />
          </div>
          <VStack gap={10}>
            <div className="group-section-title">{tr('Workspace')}</div>
            <div className="group-workspace-card">
              <HStack gap={10} align="center">
                <Icon name="folder" size={16} color="var(--secondary)" />
                {workspace ? (
                  <VStack gap={2} grow shrink>
                    <Text weight="medium" truncate>{lastPathComponent(workspace)}</Text>
                    <Text size="caption" tone="secondary" truncate title={workspace}>{workspace}</Text>
                  </VStack>
                ) : (
                  <Text tone="secondary" grow>{tr('No workspace folder selected')}</Text>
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
                <VStack gap={8} className="group-workspace-access">
                  <Text size="caption" tone="secondary">{tr('Remote workspace access')}</Text>
                  <SegmentedChoice
                    selection={remoteWorkspaceAccess}
                    options={REMOTE_WORKSPACE_ACCESS_OPTIONS.map((o) => ({ id: o.id, label: o.label }))}
                    onChange={setRemoteWorkspaceAccess}
                  />
                  {selectedAccessOption ? (
                    <Text size="caption" tone="tertiary">{tr(selectedAccessOption.detail)}</Text>
                  ) : null}
                  {remoteWorkspaceAccess === 'readWrite' ? (
                    <Text size="caption" tone="attention" className="group-workspace-warning">
                      {tr(REMOTE_WORKSPACE_WRITE_WARNING)}
                    </Text>
                  ) : null}
                </VStack>
              ) : (
                <Text size="caption" tone="tertiary">
                  {tr('Bind one folder on this computer so remote agents in this group can access it through controlled RPC.')}
                </Text>
              )}
            </div>
          </VStack>
          <VStack>
            <div className="group-section-title">{tr('Members')}</div>
            {pickedRows.map(({ id, bot, computer, online }) => (
              <div key={id} className="member-row fade-in">
                <BotAvatar bot={bot} size={32} animated={false} />
                <VStack gap={1} grow>
                  <span className="member-name">{bot.name}</span>
                  {computer ? (
                    <Text size="compactSecondary" tone="secondary" className="member-name">
                      {online ? `@ ${computer}` : `@ ${computer} · ${tr('Offline')}`}
                    </Text>
                  ) : null}
                </VStack>
                <IconButton title={tr('Remove {name}').replaceAll('{name}', () => bot.name)} icon="xmark" onClick={() => toggle(id)} />
              </div>
            ))}
            {adding ? (
              <>
                <input
                  className="field-box fade-in group-search"
                  autoFocus
                  value={query}
                  placeholder={tr('Search bots')}
                  onChange={(e) => setQuery(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.nativeEvent.isComposing && candidates[0]) toggle(candidates[0].id)
                    if (e.key === 'Escape') setAdding(false)
                  }}
                />
                {candidates.map(({ id, bot, computer, online }) => (
                  <button key={id} className="member-row press fade-in" aria-label={tr('Add {name}').replaceAll('{name}', () => bot.name)} onClick={() => toggle(id)}>
                    <BotAvatar bot={bot} size={32} animated={false} />
                    <VStack as="span" gap={1} grow>
                      <Text tone="secondary" className="member-name">{bot.name}</Text>
                      {computer ? (
                        <Text size="compactSecondary" tone="tertiary" className="member-name">
                          {online ? `@ ${computer}` : `@ ${computer} · ${tr('Offline')}`}
                        </Text>
                      ) : null}
                    </VStack>
                    <Icon name="plus.circle" size={18} color="var(--secondary)" />
                  </button>
                ))}
              </>
            ) : candidates.length ? (
              <button className="member-row press" onClick={() => setAdding(true)}>
                <span className="member-add-icon">
                  <Icon name="plus" size={16} color="var(--secondary)" />
                </span>
                <Text tone="secondary" className="member-name">{tr(`Add Member`)}</Text>
              </button>
            ) : null}
            <Text as="div" size="caption" tone="tertiary" className="group-note">{tr(`Everyone answers in turn unless you @mention someone.`)}</Text>
          </VStack>
          {current ? <GroupLimitsSection limits={limits} saved={current} set={(key, limit) => setLimits((l) => ({ ...l, [key]: limit }))} /> : null}
          {error ? <Text size="footnote" tone="danger" className="fade-in">{error}</Text> : null}
          {current ? (
            <button className="press group-delete" onClick={() => setConfirmDelete(current)}>
              {tr('Delete group chat')}
            </button>
          ) : null}
        </div>
      </div>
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
      <DeleteBotDialog bot={confirmDelete} onClose={() => setConfirmDelete(null)} onDeleted={dismiss} />
    </SheetPage>
  )
}

/** The one "Delete <bot>?" confirmation (kit `deleteBotConfirmation`). */
function DeleteBotDialog({ bot, onClose, onDeleted }: { bot: Bot | null; onClose: () => void; onDeleted: () => void }) {
  const store = useStore()
  const tr = useTr()
  return (
    <Dialog
      open={bot !== null}
      title={fill(tr('Delete {name}?'), { name: bot?.name ?? 'bot' })}
      message={tr(bot && isGroup(bot) ? 'Its bots and their own chats stay.' : 'Files it changed on your computer stay as they are.')}
      actions={[
        {
          title: 'Delete bot and its conversation',
          destructive: true,
          action: () => {
            if (bot) store.delete(bot)
            onDeleted()
          },
        },
      ]}
      onClose={onClose}
    />
  )
}
