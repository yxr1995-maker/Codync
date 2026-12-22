import type { Entry } from '@shared/models'

/** One canonical display string for each stop reason the host defines explicitly. */
const RECOGNIZED_REASONS = {
  cancelled: 'Stopped.',
  max_tokens: 'The agent hit its output limit.',
  max_turn_requests: 'The agent hit its step limit for this turn.',
  refusal: 'The agent declined to continue.',
  error: 'The agent failed.',
} as const

export const FAILURE_NOTICE_DEDUPE_MS = 2000

export function failureNoticeText(entry: Entry): string | undefined {
  if (entry.kind !== 'notice') return undefined
  const reason = entry.data.stopReason
  if (typeof reason !== 'string' || !Object.hasOwn(RECOGNIZED_REASONS, reason)) return undefined
  return RECOGNIZED_REASONS[reason as keyof typeof RECOGNIZED_REASONS]
}

type NoticePayload = {
  addFallback?: unknown
  connectorReconnect?: unknown
  chainStatus?: unknown
  resend?: unknown
  retry?: unknown
  conversation?: unknown
  routineId?: unknown
  runId?: unknown
}

/** Only suppress a repeat when every user-visible part of a recognized notice is the same. */
function dedupePayload(entry: Entry): string {
  const data = entry.data as NoticePayload
  return JSON.stringify({
    reason: entry.data.stopReason,
    botId: entry.botId,
    addFallback: data.addFallback ?? null,
    connectorReconnect: data.connectorReconnect ?? null,
    chainStatus: data.chainStatus ?? null,
    resend: data.resend ?? null,
    retry: data.retry ?? null,
    conversation: data.conversation ?? null,
    routineId: data.routineId ?? null,
    runId: data.runId ?? null,
  })
}

export interface FailureNoticeDedupeState {
  entries: Entry[]
  suppressed: Set<string>
}

/**
 * Equivalent recognized notices arriving within two seconds are one line. The first keeps its own text and actions;
 * unknown stop reasons, entries without one, and notices whose payload differs are never deduplicated.
 */
export function dedupeFailureNotice<T extends Entry>(entries: readonly T[], at: number): { entries: T[]; suppressed: Set<string> } {
  const seen = new Map<string, T>()
  const suppressed = new Set<string>()
  const kept: T[] = []
  for (const entry of entries) {
    const key = failureNoticeText(entry) ? dedupePayload(entry) : undefined
    if (key === undefined) {
      kept.push(entry)
      continue
    }
    const previous = seen.get(key)
    if (previous && at - previous.createdAt >= 0 && at - previous.createdAt < FAILURE_NOTICE_DEDUPE_MS) {
      suppressed.add(entry.id)
      continue
    }
    // Keep the first notice in the window rather than letting a later one restart it.
    if (!previous) seen.set(key, entry)
    kept.push(entry)
  }
  return { entries: kept, suppressed }
}
