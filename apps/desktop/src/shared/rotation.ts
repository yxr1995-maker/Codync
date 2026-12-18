import type { FallbackReason } from './models.ts'

export const DEFAULT_ROTATION_COOLDOWN_MS = 60 * 60 * 1000
export const MIN_ROTATION_COOLDOWN_MS = 60_000
export const MAX_ROTATION_COOLDOWN_MS = 24 * 60 * 60 * 1000

export const ROTATION_COOLDOWN_PRESETS = [
  { ms: 900_000, label: '15 min' },
  { ms: 1_800_000, label: '30 min' },
  { ms: 3_600_000, label: '1 hour' },
  { ms: 7_200_000, label: '2 hours' },
] as const

export type RotationProfileKind = 'default' | 'account' | 'apiKey'

export interface BotRotationConfig {
  enabled: boolean
  profiles: string[]
  cooldownMs: number
  explicit: boolean
}

export interface RotationAvailableProfile {
  id: string
  name: string
  kind: RotationProfileKind
  signedIn: boolean
  delegated: boolean
  usable: boolean
}

export interface RotationStepStatus {
  step: number
  agent: string
  loginProfile: string | null
  label: string
  sameEngine: boolean
  resting: boolean
  reason: FallbackReason | null
  until: number | null
  resetsAt: number | null
}

export interface BotRotationStatus {
  botId: string
  backend: string
  loginProfile: string | null
  config: BotRotationConfig
  availableProfiles: RotationAvailableProfile[]
  steps: RotationStepStatus[]
}

export interface SetBotRotationParams {
  botId: string
  enabled: boolean
  profiles?: string[]
  cooldownMs?: number
}

export type RotationDisplayMode = 'hidden' | 'compact' | 'full'

export interface CooldownRemainingPhrase {
  key: string
  values: Record<string, string>
}

export interface RotationTarget {
  botId: string | null
  backend: string | null
  loginProfile: string | null
}

/**
 * Resolves the saved non-group bot identity eligible for rotation controls; returns an inactive
 * target if no saved non-group bot matches the unsaved draft's backend and loginProfile.
 */
export function activeRotationTarget(
  bot: { id: string; backend: string; loginProfile?: string | null; kind?: string } | null,
  draftBackend: string,
  draftLoginProfile: string | null,
): RotationTarget {
  if (!bot || bot.kind === 'group') {
    return { botId: null, backend: null, loginProfile: null }
  }
  const savedProfile = bot.loginProfile ?? null
  const draftProfile = draftLoginProfile ?? null
  if (draftBackend !== bot.backend || draftProfile !== savedProfile) {
    return { botId: null, backend: null, loginProfile: null }
  }
  return { botId: bot.id, backend: bot.backend, loginProfile: savedProfile }
}

/** True only when `status` matches the exact active `target` (botId, backend, loginProfile). */
export function statusMatchesTarget(
  status: BotRotationStatus | null,
  target: RotationTarget,
): status is BotRotationStatus {
  if (!status || !target.botId || !target.backend) return false
  return (
    status.botId === target.botId &&
    status.backend === target.backend &&
    (status.loginProfile ?? null) === (target.loginProfile ?? null)
  )
}

export function defaultRotationConfig(): BotRotationConfig {
  return {
    enabled: true,
    profiles: [],
    cooldownMs: DEFAULT_ROTATION_COOLDOWN_MS,
    explicit: false,
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function parseProfileKind(value: unknown): RotationProfileKind | null {
  if (value === 'default' || value === 'account' || value === 'apiKey') return value
  return null
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function optionalString(value: unknown): string | null | undefined {
  if (value === undefined || value === null) return null
  return typeof value === 'string' ? value : undefined
}

function optionalNumber(value: unknown): number | null | undefined {
  if (value === undefined || value === null) return null
  return finiteNumber(value) ?? undefined
}

function parseAvailableProfile(raw: unknown): RotationAvailableProfile | null {
  if (!isRecord(raw)) return null
  const kind = parseProfileKind(raw.kind)
  if (
    typeof raw.id !== 'string' ||
    typeof raw.name !== 'string' ||
    kind === null ||
    typeof raw.signedIn !== 'boolean' ||
    typeof raw.delegated !== 'boolean' ||
    typeof raw.usable !== 'boolean'
  ) {
    return null
  }
  return {
    id: raw.id,
    name: raw.name,
    kind,
    signedIn: raw.signedIn,
    delegated: raw.delegated,
    usable: raw.usable,
  }
}

function parseStepStatus(raw: unknown): RotationStepStatus | null {
  if (!isRecord(raw)) return null
  const step = finiteNumber(raw.step)
  const loginProfile = optionalString(raw.loginProfile)
  const reason = optionalString(raw.reason)
  const until = optionalNumber(raw.until)
  const resetsAt = optionalNumber(raw.resetsAt)
  if (
    step === null ||
    typeof raw.agent !== 'string' ||
    loginProfile === undefined ||
    typeof raw.label !== 'string' ||
    typeof raw.sameEngine !== 'boolean' ||
    typeof raw.resting !== 'boolean' ||
    reason === undefined ||
    until === undefined ||
    resetsAt === undefined
  ) {
    return null
  }
  return {
    step: Math.trunc(step),
    agent: raw.agent,
    loginProfile,
    label: raw.label,
    sameEngine: raw.sameEngine,
    resting: raw.resting,
    reason,
    until,
    resetsAt,
  }
}

/** Validates and normalizes a `botRotationStatus` / `setBotRotation` payload from the host. */
export function parseBotRotationStatus(raw: unknown): BotRotationStatus | null {
  if (!isRecord(raw)) return null
  const loginProfile = optionalString(raw.loginProfile)
  if (typeof raw.botId !== 'string' || typeof raw.backend !== 'string' || loginProfile === undefined) {
    return null
  }
  if (!isRecord(raw.config) || !Array.isArray(raw.config.profiles)) return null
  const cooldownMs = finiteNumber(raw.config.cooldownMs)
  if (typeof raw.config.enabled !== 'boolean' || cooldownMs === null || typeof raw.config.explicit !== 'boolean') {
    return null
  }
  const profiles: string[] = []
  for (const entry of raw.config.profiles) {
    if (typeof entry !== 'string') return null
    if (!profiles.includes(entry)) profiles.push(entry)
  }
  if (!Array.isArray(raw.availableProfiles) || !Array.isArray(raw.steps)) return null
  const availableProfiles: RotationAvailableProfile[] = []
  for (const item of raw.availableProfiles) {
    const parsed = parseAvailableProfile(item)
    if (!parsed) return null
    availableProfiles.push(parsed)
  }
  const steps: RotationStepStatus[] = []
  for (const item of raw.steps) {
    const parsed = parseStepStatus(item)
    if (!parsed) return null
    steps.push(parsed)
  }
  return {
    botId: raw.botId,
    backend: raw.backend,
    loginProfile,
    config: {
      enabled: raw.config.enabled,
      profiles,
      cooldownMs: Math.trunc(cooldownMs),
      explicit: raw.config.explicit,
    },
    availableProfiles,
    steps,
  }
}

/** Moves the profile at `index` by `delta` places, clamped to list bounds. */
export function moveRotationProfile(profiles: readonly string[], index: number, delta: number): string[] {
  if (index < 0 || index >= profiles.length) return [...profiles]
  const target = Math.max(0, Math.min(profiles.length - 1, index + delta))
  if (target === index) return [...profiles]
  const next = [...profiles]
  const [item] = next.splice(index, 1)
  if (item !== undefined) next.splice(target, 0, item)
  return next
}

/** Appends `id` to the custom rotation order if not already present. */
export function addRotationProfile(profiles: readonly string[], id: string): string[] {
  return profiles.includes(id) ? [...profiles] : [...profiles, id]
}

/** Removes `id` from the custom rotation order. */
export function removeRotationProfile(profiles: readonly string[], id: string): string[] {
  return profiles.filter((entry) => entry !== id)
}

/**
 * Resolves the displayed profile priority order:
 * explicit custom order (filtered to known available profiles, deduplicated) or auto-discovery order
 * directly matching backend `sameEngineSteps` (`pool::same_engine_steps`).
 */
export function effectiveRotationOrder(status: BotRotationStatus): string[] {
  const availableIds = new Set(status.availableProfiles.map((p) => p.id))
  if (status.config.explicit && status.config.profiles.length > 0) {
    const out: string[] = []
    for (const id of status.config.profiles) {
      if (availableIds.has(id) && !out.includes(id)) out.push(id)
    }
    return out
  }
  const out: string[] = []
  for (const step of sameEngineSteps(status)) {
    const id = step.loginProfile ?? ''
    if (availableIds.has(id) && !out.includes(id)) out.push(id)
  }
  return out
}

/** Profiles that cannot currently participate in rotation and are not already listed in custom order. */
export function unavailableRotationProfiles(status: BotRotationStatus): RotationAvailableProfile[] {
  const isCustom = status.config.explicit && status.config.profiles.length > 0
  const selected = isCustom ? new Set(status.config.profiles) : null
  return status.availableProfiles.filter((p) => !p.usable && !(selected?.has(p.id) ?? false))
}

/** Known profiles not yet in the custom rotation order (empty while in auto-discovery mode). */
export function unselectedRotationProfiles(status: BotRotationStatus): RotationAvailableProfile[] {
  if (!status.config.explicit || status.config.profiles.length === 0) return []
  const selected = new Set(status.config.profiles)
  return status.availableProfiles.filter((p) => !selected.has(p.id))
}

/** Visibility mode for the bot settings rotation section. */
export function shouldShowRotationControls(status: BotRotationStatus | null): RotationDisplayMode {
  if (!status) return 'hidden'
  if (status.availableProfiles.length === 0 && !status.config.explicit) return 'hidden'
  const usableCount = status.availableProfiles.filter((p) => p.usable).length
  if (usableCount <= 1 && !status.config.explicit) return 'compact'
  return 'full'
}

/** Same-engine steps from `status.steps`, preserving resolved chain order. */
export function sameEngineSteps(status: BotRotationStatus): RotationStepStatus[] {
  return status.steps.filter((step) => step.sameEngine)
}

/** Formats remaining cooldown until `untilMs` as a localized phrase key and values. */
export function formatRemainingCooldown(untilMs: number, nowMs: number): CooldownRemainingPhrase {
  const remaining = untilMs - nowMs
  if (remaining < 60_000) {
    return { key: 'Under 1 min left', values: {} }
  }
  const totalMins = Math.ceil(remaining / 60_000)
  if (totalMins < 60) {
    return { key: '{minutes}m left', values: { minutes: String(totalMins) } }
  }
  const hours = Math.floor(totalMins / 60)
  const mins = totalMins % 60
  if (mins === 0) {
    return { key: '{hours}h left', values: { hours: String(hours) } }
  }
  return { key: '{hours}h {minutes}m left', values: { hours: String(hours), minutes: String(mins) } }
}

/** Maps a backend `Reason` value to its localized label key. */
export function rotationReasonLabel(reason: FallbackReason | null): string {
  switch (reason) {
    case 'usageLimit':
      return 'Usage limit'
    case 'rateLimited':
      return 'Rate limited'
    case 'overloaded':
      return 'Overloaded'
    case 'outOfCredits':
      return 'Out of credits'
    case 'signedOut':
      return 'Signed out'
    case 'notStarting':
      return 'Not starting'
    case 'modelMissing':
      return 'Model missing'
    case 'modeMissing':
      return 'Mode missing'
    case 'emptyReply':
      return 'Empty reply'
    default:
      return 'Cooling down'
  }
}

/** Picker options for `cooldownMs`: the 4 presets plus any custom non-preset value, sorted ascending. */
export function cooldownPickerOptions(
  currentMs: number,
  formatMinutes: (count: number) => string,
): { id: number; label: string }[] {
  const options: { id: number; label: string }[] = ROTATION_COOLDOWN_PRESETS.map((preset) => ({
    id: preset.ms,
    label: preset.label,
  }))
  if (Number.isFinite(currentMs) && currentMs > 0 && !options.some((o) => o.id === currentMs)) {
    const minutes = Math.max(1, Math.round(currentMs / 60_000))
    options.push({ id: currentMs, label: formatMinutes(minutes) })
  }
  return options.sort((a, b) => a.id - b.id)
}
