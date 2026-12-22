import { useEffect, useMemo, useState } from 'react'
import type { Entry } from '@shared/models'
import { dedupeFailureNotice, FAILURE_NOTICE_DEDUPE_MS } from './failure-notice.ts'

const EMPTY: ReadonlySet<string> = new Set()

/**
 * Suppresses equivalent recognized notices for two seconds, but never removes the already-persisted line from history.
 * The source list is replaced on every store update, so the signature keeps the effect tied to actual additions.
 */
export function useFailureNoticeSuppressed(entries: readonly Entry[]): ReadonlySet<string> {
  const [suppressed, setSuppressed] = useState<ReadonlySet<string>>(EMPTY)
  // The store replaces this array on every update; only these identity fields change the suppression set.
  const signature = useMemo(() => entries.map((e) => `${e.id}:${e.createdAt}:${e.seq}`).join('\n'), [entries])
  useEffect(() => {
    const next = dedupeFailureNotice(entries, Date.now()).suppressed
    setSuppressed(next.size ? next : EMPTY)
    if (!next.size) return
    const timer = window.setTimeout(() => setSuppressed(EMPTY), FAILURE_NOTICE_DEDUPE_MS)
    return () => window.clearTimeout(timer)
  }, [entries, signature])
  return suppressed
}
