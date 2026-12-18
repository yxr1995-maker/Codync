import assert from 'node:assert/strict'
import ts from 'typescript'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import type { AnalyticsEvent } from '@shared/analytics'
import type { Entry } from '@shared/models'
import type { HostTransport } from '../client/host-client'

registerHooks({ resolve(specifier, context, nextResolve) {
  if (specifier.startsWith('@shared/')) return nextResolve(new URL(`../../shared/${specifier.slice(8)}.ts`, import.meta.url).href, context)
  if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
    const url = new URL(`${specifier}.ts`, context.parentURL)
    if (existsSync(url)) return nextResolve(url.href, context)
  }
  return nextResolve(specifier, context)
}, load(url, context, nextLoad) {
  if (url.endsWith('.ts')) return { format: 'module', shortCircuit: true, source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext } }).outputText }
  return nextLoad(url, context)
} })

const storage = new Map<string, string>()
Object.assign(globalThis, {
  localStorage: { getItem: (k: string) => storage.get(k) ?? null, setItem: (k: string, v: string) => void storage.set(k, v), removeItem: (k: string) => void storage.delete(k) },
  window: { addEventListener() {}, removeEventListener() {}, matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) },
})

const { HostClient, HostError } = await import('../client/host-client.ts')
const { BotStore } = await import('./bot-store.ts')
const { analytics } = await import('./analytics.ts')

function approvalEntry(stepId = 'step-1'): Entry {
  return {
    id: `workflow-approval-${stepId}`,
    seq: 1,
    botId: 'bot-1',
    rev: 1,
    kind: 'notice',
    turn: 1,
    data: {
      notice: 'workflow-approval',
      workflowApproval: {
        workflowId: 'wf-1',
        workflowTitle: 'Deploy Check',
        runId: 'run-1',
        stepId,
        question: 'Deploy release?',
        status: 'pending',
      },
    },
    createdAt: 1,
    updatedAt: 1,
  }
}

test('BotStore.decideWorkflowApproval emits workflow_approval_answered on success and categorized failure', async () => {
  const tracked: AnalyticsEvent[] = []
  let onEvent: (() => void) | null = null
  analytics.connect(async (event) => {
    tracked.push(event)
    onEvent?.()
  })

  const waitTracked = () => new Promise<void>((resolve) => {
    onEvent = () => {
      onEvent = null
      resolve()
    }
  })

  try {
    // Failure path: deleted step (404 / not found) settles immediately with lastError + failed analytics.
    const failTransport: HostTransport = {
      call: async () => { throw new HostError(404, 'This step was deleted') },
      stream: () => () => {},
    }
    const failClient = new HostClient(failTransport, '2.64.0')
    const store = new BotStore({ id: 'c1', name: 'Mac', signKey: '', urls: [] }, true, () => failTransport, '2.64.0')
    Object.assign(store, { connection: { kind: 'online' }, client: failClient, paused: false })
    ;(store as unknown as { ready: () => Promise<unknown> }).ready = async () => failClient

    const failPromise = waitTracked()
    store.decideWorkflowApproval(approvalEntry('step-missing'), false)
    await failPromise
    await new Promise((resolve) => setTimeout(resolve, 10))
    assert.equal(store.answering.has('workflow-approval-step-missing'), false)
    assert.equal(store.lastError, 'This step was deleted')
    assert.deepEqual(tracked.pop(), {
      event: 'workflow_approval_answered',
      approved: false,
      outcome: 'failed',
      error: 'not_found',
    })

    // Success path: emits answered immediately, holds answering spinner briefly, then clears cleanly.
    const calls: Array<{ method: string; body: unknown }> = []
    const okTransport: HostTransport = {
      call: async (method, body) => { calls.push({ method, body }); return {} },
      stream: () => () => {},
    }
    const okClient = new HostClient(okTransport, '2.64.0')
    Object.assign(store, { client: okClient })
    ;(store as unknown as { ready: () => Promise<unknown> }).ready = async () => okClient

    const okPromise = waitTracked()
    store.decideWorkflowApproval(approvalEntry('step-ok'), true)
    await okPromise
    assert.deepEqual(calls, [{ method: 'decideWorkflowStep', body: { stepId: 'step-ok', approved: true } }])
    assert.equal(store.answering.get('workflow-approval-step-ok'), 'approve')
    assert.deepEqual(tracked.pop(), {
      event: 'workflow_approval_answered',
      approved: true,
      outcome: 'answered',
    })
    await new Promise((resolve) => setTimeout(resolve, 2050))
    assert.equal(store.answering.has('workflow-approval-step-ok'), false)
  } finally {
    analytics.connect(null)
  }
})
