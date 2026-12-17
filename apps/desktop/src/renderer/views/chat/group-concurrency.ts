import type { GroupMeta } from '@shared/group-meta'

export const GROUP_CONCURRENCY_LEVELS = [1, 2, 4, 6, 8, 12, 16] as const
export const GROUP_CONCURRENCY_AUTO = 'auto'

export type ConcurrencyChoice = typeof GROUP_CONCURRENCY_AUTO | '1' | '2' | '4' | '6' | '8' | '12' | '16'

export interface ConcurrencyOption {
  id: ConcurrencyChoice
  label: string
}

/** The host's static ceiling; absent, zero and invalid hints degrade to no ceiling. */
export function hostConcurrencyCap(meta: Pick<GroupMeta, 'hostMaxConcurrency'> | null): number | null {
  const cap = meta?.hostMaxConcurrency
  return typeof cap === 'number' && Number.isSafeInteger(cap) && cap > 0 ? cap : null
}

/** Keeps the picker to levels this computer can actually run. */
export function groupConcurrencyOptions(cap: number | null, translate: (text: string) => string): ConcurrencyOption[] {
  const auto = cap === null ? translate('Auto') : translate('Auto (up to {cap})').replaceAll('{cap}', () => String(cap))
  return [
    { id: GROUP_CONCURRENCY_AUTO, label: auto },
    ...GROUP_CONCURRENCY_LEVELS
      .filter((level) => cap === null || level <= cap)
      .map((level) => ({ id: String(level) as ConcurrencyChoice, label: String(level) })),
  ]
}

/**
 * A cross-machine value above the local ceiling is shown as Auto without being
 * written back: the stored choice stays untouched until the user picks one.
 */
export function concurrencyChoiceForMeta(meta: GroupMeta | null): ConcurrencyChoice {
  const cap = hostConcurrencyCap(meta)
  const value = meta?.maxConcurrency
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1) return GROUP_CONCURRENCY_AUTO
  if (cap !== null && value > cap) return GROUP_CONCURRENCY_AUTO
  return String(value) as ConcurrencyChoice
}

export function groupConcurrencyOverCap(meta: GroupMeta | null): boolean {
  const cap = hostConcurrencyCap(meta)
  const value = meta?.maxConcurrency
  return cap !== null && typeof value === 'number' && value > cap
}

export function withGroupConcurrencyChoice(meta: GroupMeta, choice: ConcurrencyChoice): GroupMeta {
  return {
    ...meta,
    maxConcurrency: choice === GROUP_CONCURRENCY_AUTO ? null : Number(choice),
  }
}
