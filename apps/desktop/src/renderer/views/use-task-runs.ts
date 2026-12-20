import { useEffect, useRef, useState } from 'react'
import { useModels } from '../lib/observable'
import type { BotStore } from '../store/bot-store'
import { errorText } from '../lib/error-text'
import { allWorkflowRuns, fetchWorkflowRun } from './workflows/api'
import { canOpenWorkflows } from './workflows/pins'
import type { RunDetail } from './workflows/workflow'
import { runRecord, type TaskRecord, type TaskRunRecord } from './task-records'

interface RunSourcePage { records: TaskRunRecord[]; hasMore: boolean }
const PAGE_SIZE = 40

const newestFirst = (a: TaskRunRecord, b: TaskRunRecord) => b.run.startedAt - a.run.startedAt || b.run.id.localeCompare(a.run.id)

/** Host-owned global run feed. Live workflow events and reconnects refresh each source's first page. */
export function useTaskRuns(stores: BotStore[]) {
  useModels(stores)
  const [pages, setPages] = useState<Record<string, RunSourcePage>>({})
  const [errors, setErrors] = useState<string[]>([])
  const [loading, setLoading] = useState(false)
  const [revision, refresh] = useState(0)
  const generation = useRef(0)
  const currentStores = useRef(stores)
  currentStores.current = stores
  const signature = JSON.stringify(stores.map((s) => [s.computer.id, canOpenWorkflows(s), s.workflows, s.workflowRunTick]))

  useEffect(() => {
    const token = ++generation.current
    const sources = currentStores.current.filter(canOpenWorkflows)
    const sourceIds = new Set(sources.map((s) => s.computer.id))
    setLoading(true)
    setErrors([])
    setPages((held) => Object.fromEntries(Object.entries(held).filter(([id]) => sourceIds.has(id))))
    void Promise.all(sources.map(async (store) => {
      try {
        const page = await allWorkflowRuns(await store.ready(), PAGE_SIZE)
        if (generation.current !== token) return
        const fresh = page.runs.map((run) => runRecord(store.computer.id, store.hostName, run.workflowId ?? '', run))
        setPages((held) => {
          const old = held[store.computer.id]?.records ?? []
          const records = new Map(old.map((record) => [record.key, record]))
          for (const record of fresh) records.set(record.key, record)
          return { ...held, [store.computer.id]: { records: [...records.values()].sort(newestFirst), hasMore: page.hasMore } }
        })
      } catch (error) {
        if (generation.current === token) setErrors((held) => [...held, `${store.hostName}: ${errorText(error)}`])
      }
    })).finally(() => { if (generation.current === token) setLoading(false) })
    return () => { generation.current++ }
  }, [signature, revision])

  const records = Object.values(pages).flatMap((page) => page.records).sort(newestFirst)
  const hasMore = Object.values(pages).some((page) => page.hasMore)

  const loadMore = async () => {
    if (loading) return
    const token = generation.current
    setLoading(true)
    setErrors([])
    try {
      const sources = currentStores.current.filter((store) => canOpenWorkflows(store) && pages[store.computer.id]?.hasMore)
      await Promise.all(sources.map(async (store) => {
        const held = pages[store.computer.id]?.records ?? []
        const last = held.at(-1)?.run
        if (!last) return
        try {
          const page = await allWorkflowRuns(await store.ready(), PAGE_SIZE, { startedAt: last.startedAt, id: last.id })
          if (generation.current !== token) return
          setPages((current) => {
            const previous = current[store.computer.id]
            if (!previous) return current
            const records = new Map(previous.records.map((record) => [record.key, record]))
            for (const run of page.runs) {
              const record = runRecord(store.computer.id, store.hostName, run.workflowId ?? '', run)
              records.set(record.key, record)
            }
            return { ...current, [store.computer.id]: { records: [...records.values()].sort(newestFirst), hasMore: page.hasMore } }
          })
        } catch (error) {
          if (generation.current === token) setErrors((heldErrors) => [...heldErrors, `${store.hostName}: ${errorText(error)}`])
        }
      }))
    } finally { if (generation.current === token) setLoading(false) }
  }
  return { records, errors, loading, hasMore, loadMore, refresh: () => refresh((n) => n + 1) }
}

/** The selected run's actual steps, independent of the workflow editor's session. */
export function useTaskRunDetail(record: TaskRecord | null, store: BotStore | undefined) {
  const [detail, setDetail] = useState<{ key: string; run: RunDetail } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const run = record?.kind === 'run' ? record.run : null
  const key = record?.key ?? null
  const tick = store?.workflowRunTick
  useEffect(() => {
    setError(null)
    if (!run || !store) return
    let active = true
    void store.ready().then((client) => fetchWorkflowRun(client, run.id)).then(({ run }) => {
      if (active && key) setDetail({ key, run })
    }).catch((err: unknown) => { if (active) setError(errorText(err)) })
    return () => { active = false }
  }, [store, key, run?.id, tick])
  return { run: detail?.key === key ? detail.run : null, error }
}
