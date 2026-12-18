import { useEffect, useState } from 'react'
import { concurrencyDetailLine, concurrencyTone, type ConcurrencyStatus } from '@shared/concurrency'
import { IconButton, ValueRow } from '../components/Controls'
import { HStack } from '../components/Stack'
import { Text } from '../components/Text'
import { useModel } from '../lib/observable'
import { useTr } from '../lib/use-language'
import type { BotStore } from '../store/bot-store'

/** Fetches and subscribes to the host's read-only global auto-concurrency snapshot; returns null on older hosts. */
export function useConcurrencyStatus(store: BotStore, enabled: boolean): ConcurrencyStatus | null {
  useModel(store)
  useEffect(() => {
    if (!enabled || store.concurrencyUnsupported) return
    void store.refreshConcurrencyStatus()
  }, [store, enabled])
  return store.concurrencyUnsupported ? null : store.concurrencyStatus
}

/** Minimal read-only row displaying global auto-concurrency slots, pressure level, queue count, and manual refresh. */
export function ConcurrencyStatusValueRow({ store, status }: { store: BotStore; status: ConcurrencyStatus }) {
  const tr = useTr()
  const [refreshing, setRefreshing] = useState(false)
  const refresh = async () => {
    if (refreshing) return
    setRefreshing(true)
    try {
      await store.refreshConcurrencyStatus(true)
    } finally {
      setRefreshing(false)
    }
  }
  return (
    <ValueRow label="Auto concurrency" detail={concurrencyDetailLine(status, tr)}>
      <HStack as="span" gap={8} align="center">
        <Text tabular tone={concurrencyTone(status)}>
          {`${status.activeCount} / ${status.targetBudget}`}
        </Text>
        <IconButton
          title="Refresh"
          icon="arrow.clockwise"
          size={24}
          disabled={refreshing}
          onClick={() => void refresh()}
        />
      </HStack>
    </ValueRow>
  )
}
