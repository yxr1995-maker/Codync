import { useCallback, useEffect, useRef, useState } from 'react'
import { clockTime } from '@shared/clock-time'
import { fill } from '@shared/fill'
import type { Bot } from '@shared/models'
import {
  activeRotationTarget,
  addRotationProfile,
  cooldownPickerOptions,
  effectiveRotationOrder,
  formatRemainingCooldown,
  moveRotationProfile,
  removeRotationProfile,
  rotationReasonLabel,
  sameEngineSteps,
  shouldShowRotationControls,
  statusMatchesTarget,
  unavailableRotationProfiles,
  unselectedRotationProfiles,
  type BotRotationStatus,
  type RotationAvailableProfile,
  type RotationDisplayMode,
  type RotationTarget,
} from '@shared/rotation'
import { isUnknownMethodError } from '../../client/host-client'
import { Button, ChoicePicker, Disclosure, DropdownMenu, IconButton, Reveal, Spinner, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import type { MenuItem } from '../../components/Menu'
import { HStack, IconSlot, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { errorText } from './drafts'
import { SwitchRow } from './parts'
import './bots.css'

export interface BotRotationController {
  status: BotRotationStatus | null
  mode: RotationDisplayMode
  busy: boolean
  refreshing: boolean
  error: string | null
  online: boolean
  refresh: () => Promise<void>
  update: (patch: { enabled?: boolean; profiles?: string[]; cooldownMs?: number }) => Promise<void>
}

export function useBotRotation(bot: Bot | null, draftBackend: string, draftLoginProfile: string | null): BotRotationController {
  const store = useStore()
  const target = activeRotationTarget(bot, draftBackend, draftLoginProfile)
  const targetBotId = target.botId
  const targetBackend = target.backend
  const targetLoginProfile = target.loginProfile
  const active = targetBotId !== null
  const botRev = active && bot ? bot.rev : 0
  const online = store.connection.kind === 'online'

  const [status, setStatus] = useState<BotRotationStatus | null>(null)
  const [unsupported, setUnsupported] = useState(false)
  const [busy, setBusy] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const mountedRef = useRef(true)
  const seqRef = useRef(0)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  useEffect(() => {
    setUnsupported(false)
  }, [store.client, store.computer.id])

  // Immediately invalidate cached state when switching bots or editing unsaved backend/loginProfile.
  useEffect(() => {
    seqRef.current += 1
    setStatus(null)
    setError(null)
    setRefreshing(false)
    setBusy(false)
  }, [targetBotId, targetBackend, targetLoginProfile])

  const load = useCallback(async (expected: RotationTarget, isRefresh: boolean) => {
    const client = store.client
    if (!client || !online || unsupported || !expected.botId) return
    const seq = ++seqRef.current
    if (isRefresh && mountedRef.current) setRefreshing(true)
    try {
      const next = await client.botRotationStatus(expected.botId)
      if (!mountedRef.current || seqRef.current !== seq) return
      if (next && !statusMatchesTarget(next, expected)) return
      setStatus(next)
      setError(null)
    } catch (e: unknown) {
      if (!mountedRef.current || seqRef.current !== seq) return
      if (isUnknownMethodError(e)) {
        setUnsupported(true)
        setStatus(null)
        setError(null)
      } else {
        setError(errorText(e))
      }
    } finally {
      if (isRefresh && mountedRef.current) setRefreshing(false)
    }
  }, [store.client, online, unsupported])

  useEffect(() => {
    if (!targetBotId || !targetBackend || !online || unsupported) return
    void load({ botId: targetBotId, backend: targetBackend, loginProfile: targetLoginProfile }, false)
  }, [targetBotId, targetBackend, targetLoginProfile, botRev, online, unsupported, store.hello?.backends, load])

  const refresh = useCallback(async () => {
    if (!targetBotId || !targetBackend || refreshing) return
    await load({ botId: targetBotId, backend: targetBackend, loginProfile: targetLoginProfile }, true)
  }, [targetBotId, targetBackend, targetLoginProfile, refreshing, load])

  const matchedStatus = active && !unsupported && statusMatchesTarget(status, target) ? status : null

  const update = useCallback(async (patch: { enabled?: boolean; profiles?: string[]; cooldownMs?: number }) => {
    const client = store.client
    const currentTarget: RotationTarget = {
      botId: targetBotId,
      backend: targetBackend,
      loginProfile: targetLoginProfile,
    }
    if (busy || !matchedStatus || !statusMatchesTarget(matchedStatus, currentTarget) || !client || !online) return
    const seq = ++seqRef.current
    setBusy(true)
    setError(null)
    try {
      const next = await client.setBotRotation({
        botId: matchedStatus.botId,
        enabled: patch.enabled ?? matchedStatus.config.enabled,
        ...(patch.profiles !== undefined ? { profiles: patch.profiles } : {}),
        ...(patch.cooldownMs !== undefined ? { cooldownMs: patch.cooldownMs } : {}),
      })
      if (!mountedRef.current || seqRef.current !== seq) return
      if (next && statusMatchesTarget(next, currentTarget)) {
        setStatus(next)
      }
    } catch (e: unknown) {
      if (!mountedRef.current || seqRef.current !== seq) return
      if (isUnknownMethodError(e)) {
        setUnsupported(true)
        setStatus(null)
        setError(null)
      } else {
        setError(errorText(e))
      }
    } finally {
      if (mountedRef.current) setBusy(false)
    }
  }, [busy, matchedStatus, targetBotId, targetBackend, targetLoginProfile, store.client, online])

  const visibleStatus = matchedStatus
  const mode = shouldShowRotationControls(visibleStatus)

  return {
    status: visibleStatus,
    mode,
    busy,
    refreshing,
    error,
    online,
    refresh,
    update,
  }
}

function profileDisplayName(profile: RotationAvailableProfile, tr: (text: string) => string): string {
  if (profile.id === '' && profile.name === 'Default') return tr('Default login profile')
  return profile.name
}

function ProfileStatusBadges({ profile, isPrimary }: { profile: RotationAvailableProfile; isPrimary: boolean }) {
  const tr = useTr()
  return (
    <>
      {isPrimary ? <Text size="caption" tone="secondary" className="bot-rotation-badge">{tr('Primary')}</Text> : null}
      {profile.kind === 'apiKey' ? <Text size="caption" tone="secondary" className="bot-rotation-badge">{tr('API key')}</Text> : null}
      {profile.delegated ? <Text size="caption" tone="attention" className="bot-rotation-badge attention">{tr('Delegated')}</Text> : null}
      {!profile.signedIn ? <Text size="caption" tone="attention" className="bot-rotation-badge attention">{tr('Signed out')}</Text> : null}
    </>
  )
}

export function BotRotationSection({ rotation }: { rotation: BotRotationController }) {
  const tr = useTr()
  const [compactOpen, setCompactOpen] = useState(false)
  const { status, mode, busy, refreshing, error, online } = rotation

  if (mode === 'hidden' || !status) return null

  const byId = new Map(status.availableProfiles.map((p) => [p.id, p]))
  const usableCount = status.availableProfiles.filter((p) => p.usable).length
  const unavailable = unavailableRotationProfiles(status)
  const primaryId = status.loginProfile ?? ''

  if (mode === 'compact') {
    const summaryKey = usableCount === 0 ? 'No usable profiles' : 'Single profile'
    return (
      <VStack gap={8} className="bot-rotation-section">
        <Disclosure
          expanded={compactOpen}
          onToggle={() => setCompactOpen((open) => !open)}
          label={<Text tone="text">{tr('Auto-rotate login profiles')}</Text>}
          accessory={<Text size="caption" tone="secondary">{tr(summaryKey)}</Text>}
        >
          <Text size="caption" tone="secondary">
            {tr('Add another signed-in login profile for this agent to rotate automatically when limits hit.')}
          </Text>
          <SwitchRow
            title="Auto-rotate login profiles"
            on={status.config.enabled}
            disabled={busy || !online}
            onChange={(enabled) => void rotation.update({ enabled })}
          />
          {unavailable.length > 0 ? (
            <VStack gap={4} className="bot-rotation-group">
              <Text size="caption" tone="secondary">{tr('Unavailable profiles')}</Text>
              {unavailable.map((profile) => (
                <HStack key={profile.id || '__default__'} gap={6} align="center" className="bot-rotation-row unavailable">
                  <Text size="callout" tone="secondary" truncate grow>{profileDisplayName(profile, tr)}</Text>
                  <ProfileStatusBadges profile={profile} isPrimary={primaryId === profile.id} />
                </HStack>
              ))}
            </VStack>
          ) : null}
          {error ? <Text size="caption" tone="danger">{error}</Text> : null}
        </Disclosure>
      </VStack>
    )
  }

  const order = effectiveRotationOrder(status)
  const isCustom = status.config.explicit && status.config.profiles.length > 0
  const controlsDisabled = busy || !online
  const unselected = unselectedRotationProfiles(status)
  const engineSteps = sameEngineSteps(status)
  const now = Date.now()
  const cooldownOptions = cooldownPickerOptions(
    status.config.cooldownMs,
    (count) => fill(tr('{count} min'), { count: String(count) }),
  )

  const addItems = (): MenuItem[] => unselected.map((profile) => ({
    title: profileDisplayName(profile, tr),
    verbatim: true,
    ...(profile.delegated
      ? { detail: 'Delegated', detailBeside: true }
      : !profile.signedIn
        ? { detail: 'Signed out', detailBeside: true }
        : profile.kind === 'apiKey'
          ? { detail: 'API key', detailBeside: true }
          : {}),
    action: () => void rotation.update({ profiles: addRotationProfile(order, profile.id) }),
  }))

  return (
    <VStack gap={12} className="bot-rotation-section">
      <SwitchRow
        title="Auto-rotate login profiles"
        detail="Automatically rotate between same-agent login profiles when quota or rate limits hit, before cross-agent fallbacks."
        on={status.config.enabled}
        disabled={busy || !online}
        onChange={(enabled) => void rotation.update({ enabled })}
      />

      <Reveal show={status.config.enabled}>
        <VStack gap={14}>
          <ValueRow
            label="Cooldown duration"
            detail="Fallback wait when a provider does not report a reset time."
          >
            <span
              className={controlsDisabled ? 'bot-rotation-control-disabled' : undefined}
              inert={controlsDisabled}
              aria-disabled={controlsDisabled || undefined}
            >
              <ChoicePicker
                selection={status.config.cooldownMs}
                options={cooldownOptions}
                onChange={(cooldownMs) => {
                  if (!controlsDisabled) void rotation.update({ cooldownMs })
                }}
              />
            </span>
          </ValueRow>

          {status.availableProfiles.length > 1 || status.config.profiles.length > 0 ? (
            <VStack gap={6} className="bot-rotation-group">
              <HStack gap={6} align="center">
                <Text size="footnote" weight="medium" tone="text">{tr('Profile priority')}</Text>
                <Text size="caption" tone="tertiary">{tr(isCustom ? 'Custom order' : 'Auto order')}</Text>
                <Spacer />
                {isCustom && unselected.length > 0 ? (
                  <DropdownMenu
                    items={addItems}
                    title={tr('Add profile')}
                    disabled={busy || !online}
                    className="icon-button bot-rotation-action"
                  >
                    <Icon name="plus" size={12} weight="medium" />
                  </DropdownMenu>
                ) : null}
                {isCustom ? (
                  <Button
                    kind="secondary"
                    className="bot-rotation-reset"
                    disabled={busy || !online}
                    onClick={() => void rotation.update({ profiles: [] })}
                  >
                    Reset to auto
                  </Button>
                ) : null}
              </HStack>

              {order.map((id, index) => {
                const profile = byId.get(id)
                if (!profile) return null
                return (
                  <HStack
                    key={id || '__default__'}
                    gap={6}
                    align="center"
                    className={`bot-rotation-row${profile.usable ? '' : ' unavailable'}`}
                  >
                    <IconSlot width={14} tone="secondary">
                      <Text size="caption" tabular>{index + 1}</Text>
                    </IconSlot>
                    <Text size="callout" tone={profile.usable ? 'text' : 'secondary'} truncate grow>
                      {profileDisplayName(profile, tr)}
                    </Text>
                    <ProfileStatusBadges profile={profile} isPrimary={primaryId === profile.id} />
                    <IconButton
                      title="Move up"
                      icon="arrow.up"
                      size={22}
                      disabled={busy || !online || index === 0}
                      onClick={() => void rotation.update({ profiles: moveRotationProfile(order, index, -1) })}
                    />
                    <IconButton
                      title="Move down"
                      icon="arrow.down"
                      size={22}
                      disabled={busy || !online || index === order.length - 1}
                      onClick={() => void rotation.update({ profiles: moveRotationProfile(order, index, 1) })}
                    />
                    {isCustom && order.length > 1 ? (
                      <IconButton
                        title="Remove"
                        icon="xmark"
                        size={22}
                        disabled={busy || !online}
                        onClick={() => void rotation.update({ profiles: removeRotationProfile(order, id) })}
                      />
                    ) : null}
                  </HStack>
                )
              })}

              {!isCustom && unavailable.length > 0 ? (
                <VStack gap={4} className="bot-rotation-group">
                  <Text size="caption" tone="secondary">{tr('Unavailable profiles')}</Text>
                  {unavailable.map((profile) => (
                    <HStack key={profile.id || '__default__'} gap={6} align="center" className="bot-rotation-row unavailable">
                      <Text size="callout" tone="secondary" truncate grow>{profileDisplayName(profile, tr)}</Text>
                      <ProfileStatusBadges profile={profile} isPrimary={primaryId === profile.id} />
                    </HStack>
                  ))}
                </VStack>
              ) : null}
            </VStack>
          ) : null}

          {engineSteps.length > 0 ? (
            <VStack gap={6} className="bot-rotation-group">
              <HStack gap={6} align="center">
                <Text size="footnote" weight="medium" tone="text">{tr('Cooldown status')}</Text>
                <Spacer />
                {refreshing ? (
                  <Spinner size={12} />
                ) : (
                  <IconButton
                    title="Refresh"
                    icon="arrow.clockwise"
                    size={22}
                    disabled={!online}
                    onClick={() => void rotation.refresh()}
                  />
                )}
              </HStack>

              {engineSteps.map((step) => {
                const reasonText = tr(rotationReasonLabel(step.reason))
                const remaining = step.until !== null ? formatRemainingCooldown(step.until, now) : null
                const remainingText = remaining ? fill(tr(remaining.key), remaining.values) : null
                const statusText = !step.resting
                  ? tr('Ready')
                  : step.until !== null && remainingText
                    ? `${reasonText} · ${remainingText} (${clockTime(step.until, now)})`
                    : reasonText
                return (
                  <HStack key={`${step.step}:${step.loginProfile ?? ''}`} gap={8} align="center" className="bot-rotation-status-row">
                    <Text size="caption" tone="text" truncate grow>{step.label}</Text>
                    <Text size="caption" tone={step.resting ? 'attention' : 'secondary'} tabular>
                      {statusText}
                    </Text>
                  </HStack>
                )
              })}
            </VStack>
          ) : null}
        </VStack>
      </Reveal>

      {busy ? (
        <HStack gap={6} align="center">
          <Spinner size={12} />
          <Text size="caption" tone="secondary">{tr('Saving…')}</Text>
        </HStack>
      ) : null}
      {error ? <Text size="caption" tone="danger">{error}</Text> : null}
    </VStack>
  )
}
