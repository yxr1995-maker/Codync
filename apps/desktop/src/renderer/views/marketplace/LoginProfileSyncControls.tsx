import { useState } from 'react'
import { fill } from '@shared/fill'
import type { LoginProfile } from '@shared/models'
import {
  isRemoteUnreachableError,
  isSlotOccupiedError,
  oauthOwnershipBadge,
  oauthProfileActions,
  peerTargetId,
  type LoginProfileSyncStatus,
  type OAuthProfileSyncItem,
  type ProfileSyncPeer,
} from '@shared/profile-sync'
import { Button, CardForm, CardSection, RowLabel, Spinner, Switch, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Dialog, ModalHeader, SheetPage } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { errorText } from './market-models'
import { ErrorText, FormSheet } from './pieces'

function peerSyncDetail(peer: ProfileSyncPeer, tr: (s: string) => string): string | null {
  if (!peer.lastSync) return null
  if (peer.lastSync.error) return peer.lastSync.error
  return fill(tr('Last sync: {applied} applied, {deleted} deleted'), {
    applied: String(peer.lastSync.applied),
    deleted: String(peer.lastSync.deleted),
  })
}

/** E2E sync card exclusively for API Key (`apiKey`) login profiles; OAuth (`account`) profiles never enter auto-sync. */
export function ApiKeySyncCard({
  status,
  onRefresh,
}: {
  status: LoginProfileSyncStatus
  onRefresh: () => Promise<void>
}) {
  const tr = useTr()
  const store = useStore()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const onlinePeers = status.peers.filter((peer) => peer.online)

  const toggleAutoSync = async (next: boolean) => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await store.syncLoginProfilesEnv({ autoSyncEnv: next })
      await onRefresh()
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  const syncNow = async () => {
    if (busy || onlinePeers.length === 0) return
    setBusy(true)
    setError(null)
    try {
      await store.syncLoginProfilesEnv({})
      await onRefresh()
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  const lastSyncDetail =
    status.lastEnvSyncAtMs != null
      ? fill(tr('Last synced at {time}'), { time: new Date(status.lastEnvSyncAtMs).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) })
      : fill(tr('{online} of {total} computers online'), {
          online: String(onlinePeers.length),
          total: String(status.peers.length),
        })

  return (
    <CardSection
      title="API key sync"
      footer="End-to-end encrypted across paired computers. Applies only to API key profiles; OAuth accounts never auto-sync."
    >
      <Switch
        on={status.autoSyncEnv}
        disabled={busy}
        onChange={(next) => void toggleAutoSync(next)}
      >
        <RowLabel
          label="Auto-sync API keys across computers"
          detail="Automatically converges API key login profiles across online paired computers."
        />
      </Switch>
      <ValueRow label="Sync API keys now" detail={lastSyncDetail}>
        <HStack as="span" gap={8} align="center">
          {busy ? <Spinner /> : null}
          <Button kind="secondary" disabled={busy || onlinePeers.length === 0} onClick={() => void syncNow()}>
            Sync now
          </Button>
        </HStack>
      </ValueRow>
      {status.peers.map((peer) => (
        <ValueRow
          key={`${peer.network}:${peer.endpointId}`}
          label={`${peer.computer} · ${peer.network}`}
          detail={peerSyncDetail(peer, tr)}
        >
          <Text size="caption" tone={peer.lastSync?.error ? 'danger' : peer.online ? 'secondary' : 'tertiary'}>
            {peer.online ? tr('Online') : tr('Offline')}
          </Text>
        </ValueRow>
      ))}
      {error ? <ErrorText text={error} /> : null}
    </CardSection>
  )
}

/** OAuth (`account`) profile ownership badge and one-shot push/reclaim/release actions (zero auto-sync toggle). */
export function OAuthProfileSyncActions({
  profile,
  syncItem,
  peers,
  onChanged,
}: {
  profile: LoginProfile
  syncItem: OAuthProfileSyncItem
  peers: readonly ProfileSyncPeer[]
  onChanged: () => Promise<void>
}) {
  const tr = useTr()
  const store = useStore()
  const [pushOpen, setPushOpen] = useState(false)
  const [confirmReclaim, setConfirmReclaim] = useState(false)
  const [confirmForceReclaim, setConfirmForceReclaim] = useState(false)
  const [confirmRelease, setConfirmRelease] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const badge = oauthOwnershipBadge(syncItem)
  const actions = oauthProfileActions(syncItem, peers)
  const badgeLabel =
    badge.kind === 'delegated'
      ? badge.computer
        ? fill(tr('Delegated to {computer}'), { computer: badge.computer })
        : tr('Delegated')
      : badge.kind === 'borrowed'
        ? badge.computer
          ? fill(tr('Borrowed from {computer}'), { computer: badge.computer })
          : tr('Borrowed')
        : tr('Local')

  const reclaim = async (force: boolean) => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await store.setOAuthLoginProfileOwnership({
        profileId: profile.id,
        action: 'reclaim',
        force,
      })
      await onChanged()
    } catch (e) {
      if (!force && isRemoteUnreachableError(e)) {
        setConfirmForceReclaim(true)
      } else {
        setError(errorText(e))
      }
    } finally {
      setBusy(false)
    }
  }

  const release = async () => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await store.setOAuthLoginProfileOwnership({
        profileId: profile.id,
        action: 'release',
        computerId: syncItem.ownership.sourceComputer ?? undefined,
      })
      await onChanged()
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <HStack gap={6} align="center" className="login-sync-oauth-actions">
        <span className={`login-sync-badge${badge.tone === 'attention' ? ' attention' : ''}`}>
          {badgeLabel}
        </span>
        {actions.canPush ? (
          <button
            type="button"
            className="capsule-action agent-step-action"
            disabled={busy || actions.pushDisabledNoOnlinePeer}
            title={actions.pushDisabledNoOnlinePeer ? tr('No paired online computer available') : undefined}
            onClick={() => {
              setError(null)
              setPushOpen(true)
            }}
          >
            {tr('Push to computer…')}
          </button>
        ) : null}
        {actions.canReclaim ? (
          <button
            type="button"
            className="capsule-action agent-step-action"
            disabled={busy}
            onClick={() => {
              setError(null)
              setConfirmReclaim(true)
            }}
          >
            {tr('Reclaim')}
          </button>
        ) : null}
        {actions.canRelease ? (
          <button
            type="button"
            className="capsule-action agent-step-action"
            disabled={busy}
            onClick={() => {
              setError(null)
              setConfirmRelease(true)
            }}
          >
            {tr('Release')}
          </button>
        ) : null}
        {busy ? <Spinner /> : null}
      </HStack>
      {error ? <ErrorText text={error} /> : null}

      <FormSheet
        open={pushOpen}
        onClose={() => {
          if (!busy) setPushOpen(false)
        }}
        width={480}
        height={540}
      >
        {pushOpen ? (
          <OAuthPushSheet
            key={profile.id}
            profile={profile}
            peers={peers}
            onClose={() => setPushOpen(false)}
            onPushed={async () => {
              setPushOpen(false)
              await onChanged()
            }}
          />
        ) : null}
      </FormSheet>

      <Dialog
        open={confirmReclaim}
        title={tr('Reclaim OAuth ownership?')}
        message={
          badge.computer
            ? fill(tr('Releases the active OAuth slot on {computer} and restores local use here.'), { computer: badge.computer })
            : tr('Restores local use of this OAuth profile on this computer.')
        }
        actions={[{ title: 'Reclaim', action: () => void reclaim(false) }]}
        onClose={() => setConfirmReclaim(false)}
      />

      <Dialog
        open={confirmForceReclaim}
        title={tr('Target computer is unreachable')}
        message={tr('Force reclaiming restores local ownership immediately even though the remote computer could not be notified. Avoid running the same OAuth account on both computers simultaneously.')}
        actions={[{ title: 'Force reclaim', destructive: true, action: () => void reclaim(true) }]}
        onClose={() => setConfirmForceReclaim(false)}
      />

      <Dialog
        open={confirmRelease}
        title={tr('Release borrowed OAuth slot?')}
        message={tr('Marks this borrowed OAuth slot released here so the owning computer can use it safely.')}
        actions={[{ title: 'Release', destructive: true, action: () => void release() }]}
        onClose={() => setConfirmRelease(false)}
      />
    </>
  )
}

function OAuthPushSheet({
  profile,
  peers,
  onClose,
  onPushed,
}: {
  profile: LoginProfile
  peers: readonly ProfileSyncPeer[]
  onClose: () => void
  onPushed: () => Promise<void>
}) {
  const tr = useTr()
  const store = useStore()
  const firstOnline = peers.find((peer) => peer.online) ?? null
  const [selectedEndpoint, setSelectedEndpoint] = useState<string>(firstOnline ? peerTargetId(firstOnline) : '')
  const [confirmed, setConfirmed] = useState(false)
  const [slotOccupied, setSlotOccupied] = useState(false)
  const [overwrite, setOverwrite] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const selectedPeer = peers.find((peer) => peerTargetId(peer) === selectedEndpoint && peer.online) ?? null
  const canPush = !busy && selectedPeer !== null && confirmed && (!slotOccupied || overwrite)

  const push = async () => {
    if (!selectedPeer || !canPush) return
    setBusy(true)
    setError(null)
    try {
      await store.pushOAuthLoginProfile({
        profileId: profile.id,
        computerId: peerTargetId(selectedPeer),
        overwrite,
      })
      await onPushed()
    } catch (e) {
      if (isSlotOccupiedError(e)) {
        setSlotOccupied(true)
      }
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <SheetPage>
      <ModalHeader
        icon="arrow.triangle.2.circlepath"
        title={tr('Push OAuth account to computer')}
        trailing={busy ? <Spinner /> : undefined}
      />
      <CardForm>
        <CardSection title="Exclusive ownership">
          <Text size="subheadline" tone="secondary">
            {tr('One-shot transfer prevents two computers from refreshing the same OAuth token and invalidating each other. After pushing, this computer delegates ownership until you reclaim it.')}
          </Text>
        </CardSection>

        <CardSection title="Choose destination computer">
          {peers.length === 0 ? (
            <Text size="subheadline" tone="secondary">
              {tr('No paired computers found.')}
            </Text>
          ) : (
            peers.map((peer) => {
              const target = peerTargetId(peer)
              const active = selectedEndpoint === target && peer.online
              return (
                <button
                  key={`${peer.network}:${peer.endpointId}`}
                  type="button"
                  className="choice-row"
                  disabled={!peer.online || busy}
                  onClick={() => {
                    setSelectedEndpoint(target)
                    setSlotOccupied(false)
                    setOverwrite(false)
                    setError(null)
                  }}
                >
                  <VStack gap={2} className="choice-row-label">
                    <Text tone={peer.online ? 'text' : 'secondary'}>{peer.computer}</Text>
                    <Text size="compactSecondary" tone="tertiary">
                      {peer.online ? peer.network : `${peer.network} · ${tr('Offline')}`}
                    </Text>
                  </VStack>
                  <span className={`check-slot${active ? ' on' : ''}`}>
                    <Icon name="checkmark" size={10} weight="semibold" />
                  </span>
                </button>
              )
            })
          )}
        </CardSection>

        <CardSection title="Confirmation">
          <Switch
            on={confirmed}
            disabled={busy || !selectedPeer}
            onChange={setConfirmed}
          >
            <RowLabel
              label="Confirm one-shot handoff"
              detail={
                selectedPeer
                  ? fill(tr('Delegates exclusive ownership of {profile} to {computer}.'), {
                      profile: profile.name ?? profile.label ?? profile.id,
                      computer: selectedPeer.computer,
                    })
                  : null
              }
            />
          </Switch>
          {slotOccupied ? (
            <Switch
              on={overwrite}
              disabled={busy}
              onChange={setOverwrite}
            >
              <RowLabel
                label="Overwrite signed-in slot on destination"
                detail="Replaces the existing OAuth credentials on that computer."
              />
            </Switch>
          ) : null}
        </CardSection>

        {error ? (
          <CardSection>
            <ErrorText text={error} />
          </CardSection>
        ) : null}
      </CardForm>
      <div className="import-skills-footer">
        <Button kind="secondary" disabled={busy} onClick={onClose}>
          Cancel
        </Button>
        <Button kind="primary" disabled={!canPush} onClick={() => void push()}>
          Push once
        </Button>
      </div>
    </SheetPage>
  )
}
