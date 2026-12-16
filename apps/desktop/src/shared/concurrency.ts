import { fill } from './fill.ts'

export type ConcurrencyPressure = 'normal' | 'elevated' | 'high' | 'critical'
export type ConcurrencyBackpressure = 'none' | 'mild' | 'moderate' | 'severe'

export interface ConcurrencyPriorityCounts {
  p0: number
  p1: number
  p2: number
  p3: number
}

/** Read-only snapshot returned by `concurrencyStatus` (`host/src/concurrency/governor.rs`). */
export interface ConcurrencyStatus {
  hardwareCap: number
  autoBudget: number
  targetBudget: number
  activeCount: number
  activeByPriority: ConcurrencyPriorityCounts
  waitingCount: number
  activeFolderLeases: number
  pressure: ConcurrencyPressure
  backpressure: ConcurrencyBackpressure
  backpressureEvents: number
  inCooldown: boolean
  envOverride?: number
}

const PRESSURES = new Set<ConcurrencyPressure>(['normal', 'elevated', 'high', 'critical'])
const BACKPRESSURES = new Set<ConcurrencyBackpressure>(['none', 'mild', 'moderate', 'severe'])

function nonNegInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : null
}

/** Validates and normalizes a `concurrencyStatus` payload from the host. */
export function parseConcurrencyStatus(raw: unknown): ConcurrencyStatus | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const r = raw as Record<string, unknown>
  const hardwareCap = nonNegInt(r.hardwareCap)
  const autoBudget = nonNegInt(r.autoBudget)
  const targetBudget = nonNegInt(r.targetBudget)
  const activeCount = nonNegInt(r.activeCount)
  const waitingCount = nonNegInt(r.waitingCount)
  const activeFolderLeases = nonNegInt(r.activeFolderLeases)
  const backpressureEvents = nonNegInt(r.backpressureEvents)
  if (
    hardwareCap === null ||
    autoBudget === null ||
    targetBudget === null ||
    activeCount === null ||
    waitingCount === null ||
    activeFolderLeases === null ||
    backpressureEvents === null
  ) {
    return null
  }
  const prioRaw = r.activeByPriority
  if (!prioRaw || typeof prioRaw !== 'object') return null
  const p = prioRaw as Record<string, unknown>
  const p0 = nonNegInt(p.p0)
  const p1 = nonNegInt(p.p1)
  const p2 = nonNegInt(p.p2)
  const p3 = nonNegInt(p.p3)
  if (p0 === null || p1 === null || p2 === null || p3 === null) return null

  const pressure = PRESSURES.has(r.pressure as ConcurrencyPressure) ? (r.pressure as ConcurrencyPressure) : null
  const backpressure = BACKPRESSURES.has(r.backpressure as ConcurrencyBackpressure) ? (r.backpressure as ConcurrencyBackpressure) : null
  if (!pressure || !backpressure || typeof r.inCooldown !== 'boolean') return null

  const envOverride = r.envOverride === undefined || r.envOverride === null ? undefined : nonNegInt(r.envOverride) ?? undefined
  return {
    hardwareCap,
    autoBudget,
    targetBudget,
    activeCount,
    activeByPriority: { p0, p1, p2, p3 },
    waitingCount,
    activeFolderLeases,
    pressure,
    backpressure,
    backpressureEvents,
    inCooldown: r.inCooldown,
    ...(envOverride !== undefined ? { envOverride } : {}),
  }
}

/** Human-readable English key for `pressure`, ready for `tr()`. */
export function concurrencyPressureLabel(pressure: ConcurrencyPressure): string {
  switch (pressure) {
    case 'normal':
      return 'Normal'
    case 'elevated':
      return 'Elevated'
    case 'high':
      return 'High'
    case 'critical':
      return 'Critical'
  }
}

/** Human-readable English key for `backpressure`, ready for `tr()`. */
export function concurrencyBackpressureLabel(backpressure: ConcurrencyBackpressure): string {
  switch (backpressure) {
    case 'none':
      return 'None'
    case 'mild':
      return 'Mild'
    case 'moderate':
      return 'Moderate'
    case 'severe':
      return 'Severe'
  }
}

/** Visual tone for the auto-concurrency readout. */
export function concurrencyTone(status: ConcurrencyStatus): 'secondary' | 'attention' | 'danger' {
  if (status.pressure === 'critical' || status.backpressure === 'severe') return 'danger'
  if (
    status.pressure === 'high' ||
    status.pressure === 'elevated' ||
    status.backpressure === 'moderate' ||
    status.backpressure === 'mild' ||
    status.inCooldown
  ) {
    return 'attention'
  }
  return 'secondary'
}

/** Concise one-line subtitle summarizing pressure, queued waiting count, and cooldown/override if active. */
export function concurrencyDetailLine(status: ConcurrencyStatus, tr: (phrase: string) => string): string {
  const parts: string[] = [
    fill(tr('Pressure: {level}'), { level: tr(concurrencyPressureLabel(status.pressure)) }),
  ]
  if (status.waitingCount > 0) {
    parts.push(fill(tr('{count} waiting'), { count: String(status.waitingCount) }))
  }
  if (status.backpressure !== 'none') {
    parts.push(fill(tr('Backpressure: {level}'), { level: tr(concurrencyBackpressureLabel(status.backpressure)) }))
  }
  if (status.inCooldown) {
    parts.push(tr('Cooldown active'))
  }
  if (status.envOverride !== undefined) {
    parts.push(fill(tr('Env override: {cap}'), { cap: String(status.envOverride) }))
  }
  return parts.join(' · ')
}
